//! USB transport for the board's ARGB controller.
//!
//! The controller is the ENE 6k7750 that Maxsun boards ship (`USB\VID_0CF2&PID_7750`).
//! Its `MI_00` function is bound to the Microsoft WinUSB driver through the
//! firmware's MS OS descriptors, so no vendor driver and no ring-0 access are
//! needed — only a handle with `FILE_FLAG_OVERLAPPED`, without which
//! `WinUsb_Initialize` fails with ERROR_INVALID_HANDLE (6).
//!
//! Protocol (transcribed from the community SignalRGB plugin, see
//! `refs/signalrgb-maxsun/`): raw USB control transfers on the default pipe,
//! addressed by register in `wIndex`, `wValue` always 0 —
//! read `bmRequestType 0xC0 / bRequest 0x81`, write `0x40 / 0x80`.
//!
//! Declared by hand rather than through a crate: the project already talks to
//! kernel32 this way, and it keeps the dependency list empty.

use crate::i18n;
use std::ffi::c_void;

type Handle = *mut c_void;

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const OPEN_EXISTING: u32 = 3;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
/// Same numeric value as GENERIC_WRITE, but a different parameter: this one
/// is `dwFlagsAndAttributes`, not the access mask.
const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
const INVALID_HANDLE_VALUE: isize = -1;

const DIGCF_PRESENT: u32 = 0x02;
const DIGCF_DEVICEINTERFACE: u32 = 0x10;

/// `USB\VID_0CF2` — the vendor id the controller enumerates with.
pub const VENDOR_ID: u16 = 0x0cf2;
/// Product ids seen on Maxsun boards — the same list the reference plugin
/// enumerates (`refs/vendor/Maxsun_ENE_Chip_6k7750.js`: `ProductId()`).
pub const PRODUCT_IDS: [u16; 2] = [0x7750, 0x7758];

/// How long one control transfer may take before it is cancelled. The
/// reference implementation allows 1000 ms per packet; a firmware that never
/// answers must not wedge the render thread forever.
pub const TRANSFER_TIMEOUT_MS: u32 = 1000;

const ERROR_IO_PENDING: u32 = 997;
const ERROR_IO_INCOMPLETE: u32 = 996;
/// ERROR_ACCESS_DENIED — the WinUSB interface is claimed (one handle per
/// interface), almost always by the GUI process.
const ERROR_ACCESS_DENIED: u32 = 5;
/// ERROR_SHARING_VIOLATION — same meaning as access denied for an open.
const ERROR_SHARING_VIOLATION: u32 = 32;
/// ERROR_SEM_TIMEOUT — used here as the "transfer timed out" code; it is what
/// the USB stack usually surfaces for a stalled endpoint.
const ERROR_SEM_TIMEOUT: u32 = 121;
const WAIT_TIMEOUT: u32 = 0x102;
const WAIT_FAILED: u32 = u32::MAX;

/// Why a device open failed, keeping the Win32 code next to the human text so
/// callers can react to "in use" without matching message strings (which only
/// work on a Chinese-locale Windows — `contains("拒绝访问")` breaks elsewhere).
#[derive(Debug, Clone)]
pub struct OpenError {
    pub message: String,
    /// Win32 error code when the failure came from a Win32 call.
    pub code: Option<u32>,
}

impl OpenError {
    /// A failure that has no Win32 code behind it (not found, wrong device…).
    pub fn msg(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: None }
    }
    /// A failure from a Win32 call: the code travels with the message.
    pub fn win32(message: impl Into<String>, code: u32) -> Self {
        Self { message: message.into(), code: Some(code) }
    }
    /// Another process holds the single WinUSB handle for this interface, so
    /// opening it fails with access denied or a sharing violation.
    pub fn is_busy(&self) -> bool {
        matches!(self.code, Some(ERROR_ACCESS_DENIED) | Some(ERROR_SHARING_VIOLATION))
    }
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for OpenError {}

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

/// Device interface GUID the firmware registers for `MI_00` (found in
/// `HKLM\SYSTEM\CurrentControlSet\Control\DeviceClasses`). A second GUID is
/// registered for the same function; both are tried.
const GUID_IFACE_A: Guid = Guid {
    data1: 0x6987_b675,
    data2: 0x8cbc,
    data3: 0x4bd3,
    data4: [0xa5, 0x57, 0xc6, 0x27, 0xce, 0xa2, 0x23, 0xdc],
};
const GUID_IFACE_B: Guid = Guid {
    data1: 0xdee8_24ef,
    data2: 0x729b,
    data3: 0x4a0e,
    data4: [0x9c, 0x14, 0xb7, 0x11, 0x7d, 0x33, 0xa8, 0x17],
};

#[repr(C)]
struct SpDeviceInterfaceData {
    cb_size: u32,
    interface_class_guid: Guid,
    flags: u32,
    reserved: usize,
}
// SP_DEVICE_INTERFACE_DATA: `Reserved` is UINT_PTR, so the size is
// pointer-width. A wrong size makes SetupDi calls fail in ways that look like
// "no such device" rather than "wrong struct".
const _: () = assert!(std::mem::size_of::<SpDeviceInterfaceData>() == std::mem::size_of::<usize>() + 24);

#[repr(C)]
#[derive(Clone, Copy)]
struct WinusbSetupPacket {
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
}

/// The Windows OVERLAPPED: `Offset`/`OffsetHigh` is a union with `Pointer`,
/// same size and alignment either way, which the assert below pins down.
#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    /// Win32 names this field `hEvent`.
    h_event: Handle,
}
const _: () = assert!(std::mem::size_of::<Overlapped>() == 4 * std::mem::size_of::<usize>());

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(
        path: *const u16,
        access: u32,
        share: u32,
        sa: *mut c_void,
        disposition: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
    fn CloseHandle(h: Handle) -> i32;
    fn GetLastError() -> u32;
    fn CreateEventW(
        sa: *mut c_void,
        manual_reset: i32,
        initial_state: i32,
        name: *const u16,
    ) -> Handle;
    fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
    fn GetOverlappedResult(
        file: Handle,
        overlapped: *mut c_void,
        transferred: *mut u32,
        wait: i32,
    ) -> i32;
    fn CancelIoEx(file: Handle, overlapped: *mut c_void) -> i32;
}

#[link(name = "winusb")]
extern "system" {
    fn WinUsb_Initialize(device: Handle, interface: *mut Handle) -> i32;
    fn WinUsb_Free(interface: Handle) -> i32;
    fn WinUsb_ControlTransfer(
        interface: Handle,
        setup: WinusbSetupPacket,
        buffer: *mut u8,
        length: u32,
        transferred: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    /// Cancels everything still queued on one pipe; pipe 0 is the default
    /// (control) pipe.
    fn WinUsb_AbortPipe(interface: Handle, pipe: u8) -> i32;
}

#[link(name = "setupapi")]
extern "system" {
    fn SetupDiGetClassDevsW(
        class_guid: *const Guid,
        enumerator: *const u16,
        hwnd: Handle,
        flags: u32,
    ) -> Handle;
    fn SetupDiEnumDeviceInterfaces(
        devices: Handle,
        dev_info: *mut c_void,
        class_guid: *const Guid,
        index: u32,
        data: *mut SpDeviceInterfaceData,
    ) -> i32;
    fn SetupDiGetDeviceInterfaceDetailW(
        devices: Handle,
        data: *mut SpDeviceInterfaceData,
        detail: *mut u8,
        detail_size: u32,
        required: *mut u32,
        dev_info: *mut c_void,
    ) -> i32;
    fn SetupDiDestroyDeviceInfoList(devices: Handle) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The `vid_xxxx` token in a device-interface path, or `None` when absent.
fn vid_from_path(path: &str) -> Option<u16> {
    let lower = path.to_ascii_lowercase();
    let at = lower.find("vid_")? + 4;
    u16::from_str_radix(lower.get(at..at + 4)?, 16).ok()
}

/// The product id a device-interface path carries (`...&pid_7750&...`), or
/// `None` when the path does not name one in four hex digits. Pure so the
/// whitelist rule is testable without hardware.
fn pid_from_path(path: &str) -> Option<u16> {
    let lower = path.to_ascii_lowercase();
    let at = lower.find("pid_")? + 4;
    u16::from_str_radix(lower.get(at..at + 4)?, 16).ok()
}

/// True when the path names the one controller we are allowed to poke
/// (`VID_0CF2` with PID 7750/7758). Pure so the whitelist is testable.
fn is_our_controller(path: &str) -> bool {
    vid_from_path(path) == Some(VENDOR_ID)
        && pid_from_path(path).is_some_and(|pid| PRODUCT_IDS.contains(&pid))
}

/// `SP_DEVICE_INTERFACE_DETAIL_DATA_W.cbSize`: 4 + 2 bytes padded to the
/// pointer alignment — 8 on x64, 6 on x86. This is only the value we must
/// write *into* the first DWORD; it is not where the path starts.
const DETAIL_CB_SIZE: u32 = if std::mem::size_of::<usize>() == 8 { 8 } else { 6 };
/// The UTF-16 `DevicePath` begins immediately after the 4-byte `cbSize`
/// field, at byte 4 on every architecture (verified against real
/// SetupDiGetDeviceInterfaceDetailW output: `08 00 00 00 5C 00 5C 00 ...` =
/// cbSize 8 followed by `\\?\...`). Reading from `cbSize` instead loses the
/// leading `\\` and `CreateFileW` fails with Win32 123.
const DETAIL_PATH_OFFSET: usize = 4;
/// The get-detail call returns the path length in bytes via `RequiredSize`;
/// cap it so a corrupted API result cannot make us allocate gigabytes.
const MAX_DETAIL_BYTES: u32 = 64 * 1024;

/// Decode the NUL-terminated path from a filled `SP_DEVICE_INTERFACE_DETAIL_DATA_W`
/// buffer. The scan is bounded by the buffer itself, never an unguarded pointer
/// walk — the API does not guarantee a terminator when the buffer is short.
fn path_from_detail(buf: &[u8]) -> Option<String> {
    let at = DETAIL_PATH_OFFSET;
    if buf.len() < at + 2 {
        return None;
    }
    let words = buf[at..].len() / 2;
    let units: Vec<u16> = (0..words)
        .map(|i| u16::from_ne_bytes([buf[at + i * 2], buf[at + i * 2 + 1]]))
        .take_while(|&u| u != 0)
        .collect();
    if units.is_empty() {
        None
    } else {
        Some(String::from_utf16_lossy(&units))
    }
}

/// Symbolic paths of every present function registered under `guid`.
fn interface_paths(guid: &Guid) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let devices = SetupDiGetClassDevsW(
            guid,
            std::ptr::null(),
            std::ptr::null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        );
        if devices as isize == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut index = 0u32;
        loop {
            let mut data = SpDeviceInterfaceData {
                cb_size: std::mem::size_of::<SpDeviceInterfaceData>() as u32,
                interface_class_guid: Guid { data1: 0, data2: 0, data3: 0, data4: [0; 8] },
                flags: 0,
                reserved: 0,
            };
            if SetupDiEnumDeviceInterfaces(devices, std::ptr::null_mut(), guid, index, &mut data) == 0
            {
                break;
            }
            index += 1;
            // Size probe first: a fixed buffer silently truncates longer paths
            // (SetupDi fails with ERROR_INSUFFICIENT_BUFFER and reports the
            // needed size in `required`), and a short buffer risks an unterminated
            // path. Passing NULL/0 is the documented way to ask for the size.
            let mut required = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(
                devices,
                &mut data,
                std::ptr::null_mut(),
                0,
                &mut required,
                std::ptr::null_mut(),
            );
            if required < DETAIL_CB_SIZE + 2 || required > MAX_DETAIL_BYTES {
                continue;
            }
            let mut buf = vec![0u8; required as usize];
            buf[0..4].copy_from_slice(&DETAIL_CB_SIZE.to_ne_bytes());
            let mut needed = 0u32;
            if SetupDiGetDeviceInterfaceDetailW(
                devices,
                &mut data,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut needed,
                std::ptr::null_mut(),
            ) != 0
            {
                if let Some(path) = path_from_detail(&buf) {
                    out.push(path);
                }
            }
        }
        SetupDiDestroyDeviceInfoList(devices);
    }
    out
}

/// One ARGB controller, opened through WinUSB.
///
/// Two handles, two owners: `WinUsb_Initialize` keeps the *file* handle as its
/// own — it does not adopt it — so both must be released, or the interface stays
/// claimed (WinUSB grants one handle per interface) and nobody else can open it
/// until this process exits.
pub struct Device {
    handle: Handle,
    iface: Handle,
    path: String,
}

impl Device {
    /// Find the controller and open it. `Err` carries a human-readable reason
    /// (no controller present / access denied / driver mismatch).
    pub fn open() -> Result<Device, OpenError> {
        let mut paths = interface_paths(&GUID_IFACE_A);
        for p in interface_paths(&GUID_IFACE_B) {
            if !paths.contains(&p) {
                paths.push(p);
            }
        }
        let path = paths
            .into_iter()
            .find(|p| is_our_controller(p))
            .ok_or_else(|| {
                OpenError::msg(i18n::tr(
                    "没找到 ARGB 控制器（VID_0CF2 / PID_7750）——设备不在或驱动没起来",
                ))
            })?;
        Device::open_path(&path)
    }

    pub fn open_path(path: &str) -> Result<Device, OpenError> {
        // The path identifies the function; the vendor/product check keeps a
        // wrong device from being poked if the GUID ever collides. The product
        // ids are the ones the reference plugin enumerates (7750 / 7758).
        let wanted_vid = format!("vid_{VENDOR_ID:04x}");
        if vid_from_path(path) != Some(VENDOR_ID) {
            return Err(OpenError::msg(i18n::trf(
                "{} 不是 ARGB 控制器（缺少 {}）",
                &[&path, &wanted_vid],
            )));
        }
        let pid = pid_from_path(path)
            .ok_or_else(|| OpenError::msg(i18n::trf("{} 不是 ARGB 控制器（路径里没有 PID）", &[&path])))?;
        if !PRODUCT_IDS.contains(&pid) {
            let wanted = PRODUCT_IDS
                .iter()
                .map(|p| format!("PID_{p:04X}"))
                .collect::<Vec<_>>()
                .join(" / ");
            return Err(OpenError::msg(i18n::trf(
                "{} 不是已知 ARGB 控制器（{} 之一才行，实际 PID_{}）",
                &[&path, &wanted, &format!("{pid:04X}")],
            )));
        }
        unsafe {
            let handle = CreateFileW(
                wide(path).as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            );
            if handle as isize == INVALID_HANDLE_VALUE {
                let e = GetLastError();
                return Err(OpenError::win32(
                    match e {
                        ERROR_ACCESS_DENIED => i18n::trf(
                            "打不开 ARGB 控制器：拒绝访问（Win32 {}）",
                            &[&e],
                        ),
                        _ => i18n::trf("CreateFile 失败（Win32 {}）", &[&e]),
                    },
                    e,
                ));
            }
            let mut iface: Handle = std::ptr::null_mut();
            if WinUsb_Initialize(handle, &mut iface) == 0 {
                let e = GetLastError();
                CloseHandle(handle);
                return Err(OpenError::win32(
                    i18n::trf(
                        "WinUsb_Initialize 失败（Win32 {}）——句柄必须带 FILE_FLAG_OVERLAPPED，且该接口要由 WinUSB 驱动接管",
                        &[&e],
                    ),
                    e,
                ));
            }
            Ok(Device { handle, iface, path: path.to_string() })
        }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// One vendor control transfer: `write` selects direction, `reg` is the
    /// register carried in `wIndex`.
    ///
    /// The transfer is issued with an OVERLAPPED and bounded by
    /// [`TRANSFER_TIMEOUT_MS`]. With a NULL overlapped `WinUsb_ControlTransfer`
    /// runs synchronously and has no timeout parameter at all, so a firmware
    /// that stops answering used to block the calling thread forever — and the
    /// `PIPE_TRANSFER_TIMEOUT` policy cannot help here because its documented
    /// applicability is bulk/interrupt pipes only, not the control endpoint.
    /// On timeout the request is cancelled (`CancelIoEx` for this exact
    /// overlapped, `WinUsb_AbortPipe` for anything still queued on the default
    /// pipe) so the next transfer can start clean.
    fn transfer(&self, write: bool, reg: u16, data: &mut [u8]) -> Result<usize, u32> {
        let event = unsafe { CreateEventW(std::ptr::null_mut(), 1, 0, std::ptr::null()) };
        if event as isize == INVALID_HANDLE_VALUE {
            return Err(unsafe { GetLastError() });
        }
        let mut ov =
            Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, h_event: event };
        let ov_ptr = &mut ov as *mut Overlapped as *mut c_void;
        let setup = WinusbSetupPacket {
            request_type: if write { 0x40 } else { 0xC0 },
            request: if write { 0x80 } else { 0x81 },
            value: 0,
            index: reg,
            length: data.len() as u16,
        };
        // The byte count is read back through GetOverlappedResult, which is
        // valid for both completions. A real pointer is still handed to the
        // call: `Transferred` is documented optional for asynchronous calls,
        // and passing one costs nothing and cannot be wrong for a transfer
        // that completes synchronously.
        let mut reported = 0u32;
        let ok = unsafe {
            WinUsb_ControlTransfer(
                self.iface,
                setup,
                data.as_mut_ptr(),
                data.len() as u32,
                &mut reported,
                ov_ptr,
            )
        };
        if ok == 0 {
            let e = unsafe { GetLastError() };
            if e != ERROR_IO_PENDING {
                unsafe { CloseHandle(event) };
                return Err(e);
            }
            let wait = unsafe { WaitForSingleObject(event, TRANSFER_TIMEOUT_MS) };
            if wait == WAIT_TIMEOUT {
                // Both cancels are best-effort; the reap below is what makes
                // it safe to close the event while a request was outstanding.
                // A single blocking wait is not enough: CancelIoEx returns
                // immediately while the IRP may still be completing, so loop
                // until the kernel actually owns the OVERLAPPED no more.
                unsafe {
                    let _ = CancelIoEx(self.handle, ov_ptr);
                    let _ = WinUsb_AbortPipe(self.iface, 0);
                    let mut got = 0u32;
                    loop {
                        if GetOverlappedResult(self.handle, ov_ptr, &mut got, 1) != 0 {
                            break;
                        }
                        // ERROR_IO_INCOMPLETE (996) means the IRP has not
                        // completed yet; anything else means it is no longer
                        // pending (cancelled, or completed with an error).
                        if GetLastError() != ERROR_IO_INCOMPLETE {
                            break;
                        }
                        let _ = CancelIoEx(self.handle, ov_ptr);
                    }
                    CloseHandle(event);
                }
                return Err(ERROR_SEM_TIMEOUT);
            }
            if wait == WAIT_FAILED {
                let e = unsafe { GetLastError() };
                unsafe {
                    let _ = CancelIoEx(self.handle, ov_ptr);
                    let mut got = 0u32;
                    let _ = GetOverlappedResult(self.handle, ov_ptr, &mut got, 1);
                    CloseHandle(event);
                }
                return Err(e);
            }
        }
        let mut transferred = 0u32;
        let done =
            unsafe { GetOverlappedResult(self.handle, ov_ptr, &mut transferred, 1) };
        unsafe { CloseHandle(event) };
        if done == 0 {
            Err(unsafe { GetLastError() })
        } else {
            Ok(transferred as usize)
        }
    }

    /// Read `len` bytes from register `reg`.
    pub fn read(&self, reg: u16, len: usize) -> Result<Vec<u8>, u32> {
        let mut buf = vec![0u8; len];
        let n = self.transfer(false, reg, &mut buf)?;
        buf.truncate(n);
        Ok(buf)
    }

    /// Write `data` to register `reg`. Returns bytes transferred.
    pub fn write(&self, reg: u16, data: &[u8]) -> Result<usize, u32> {
        let mut buf = data.to_vec();
        self.transfer(true, reg, &mut buf)
    }

    /// Read and write in one call — the shape every controller write uses.
    pub fn write_then_read(&self, reg: u16, data: &[u8], back: usize) -> Result<Vec<u8>, u32> {
        self.write(reg, data)?;
        self.read(reg, back)
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            if !self.iface.is_null() {
                WinUsb_Free(self.iface);
            }
            if !self.handle.is_null() && self.handle as isize != INVALID_HANDLE_VALUE {
                CloseHandle(self.handle);
            }
        }
    }
}

// The WinUSB interface handle is a process-wide handle and WinUSB itself
// serialises transfers per pipe; the owner always keeps it behind a mutex, so
// the only thing this assertion adds over the raw pointer is the ability to
// hold it in a `Mutex<Option<RgbEngine>>` shared with the render thread.
unsafe impl Send for Device {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detail_path_is_bounded_by_the_buffer() {
        // Shaped like real SetupDiGetDeviceInterfaceDetailW output: the cbSize
        // DWORD sits at 0 and the UTF-16 DevicePath starts right after it at
        // byte 4 — the `\\?\` prefix must survive the decode (decoding from
        // cbSize instead drops the leading `\\` and CreateFileW fails 123).
        let mut buf = vec![0u8; DETAIL_CB_SIZE as usize + 16];
        buf[0..4].copy_from_slice(&DETAIL_CB_SIZE.to_ne_bytes());
        for (i, u) in r"\\?\abc".encode_utf16().enumerate() {
            buf[DETAIL_PATH_OFFSET + i * 2..DETAIL_PATH_OFFSET + i * 2 + 2]
                .copy_from_slice(&u.to_ne_bytes());
        }
        assert_eq!(path_from_detail(&buf), Some(r"\\?\abc".to_string()));
        // no NUL terminator: the scan must stop at the end of the buffer
        assert_eq!(
            path_from_detail(&buf[..DETAIL_PATH_OFFSET + 13]),
            Some(r"\\?\ab".to_string())
        );
        assert_eq!(path_from_detail(&buf[..DETAIL_PATH_OFFSET + 3]), Some(r"\".to_string()));
        assert_eq!(path_from_detail(&[]), None);
        assert_eq!(path_from_detail(&buf[..DETAIL_PATH_OFFSET]), None);
    }

    #[test]
    fn pid_is_read_from_the_device_path() {
        let p = r"\\?\usb#vid_0cf2&pid_7750&mi_00#6&2c4afbc6&0&0000#{6987b675-8cbc-4bd3-a557-c627cea223dc}";
        assert_eq!(pid_from_path(p), Some(0x7750));
        let upper = r"\\?\usb#VID_0CF2&PID_7758&MI_00#6&2c4afbc6&0&0000#{DEE824EF-729B-4A0E-9C14-B7117D33A817}";
        assert_eq!(pid_from_path(upper), Some(0x7758));
    }

    #[test]
    fn open_enumerates_only_whitelisted_vid_pid_paths() {
        let good = r"\?\usb#vid_0cf2&pid_7750&mi_00#6&2c4afbc6&0&0000#{6987b675-8cbc-4bd3-a557-c627cea223dc}";
        let good_b = r"\?\usb#VID_0CF2&PID_7758&MI_00#6&2c4afbc6&0&0000#{DEE824EF-729B-4A0E-9C14-B7117D33A817}";
        let wrong_vid = r"\?\usb#vid_1234&pid_7750&mi_00#x";
        let wrong_pid = r"\?\usb#vid_0cf2&pid_1234&mi_00#x";
        assert!(is_our_controller(good));
        assert!(is_our_controller(good_b));
        assert!(!is_our_controller(wrong_vid));
        assert!(!is_our_controller(wrong_pid));
        assert!(!is_our_controller(r"\?\usb#pid_7750&mi_00#x"));
    }

    #[test]
    fn pid_is_none_for_paths_without_one() {
        assert_eq!(pid_from_path(r"\\?\hid#abc"), None);
        assert_eq!(pid_from_path(r"\\?\usb#vid_0cf2&pid_zzzz"), None);
        // a pid cut short by the end of the path must not panic
        assert_eq!(pid_from_path(r"\\?\usb#pid_77"), None);
    }

    #[test]
    fn open_error_busy_matches_codes_not_text() {
        // locale-independent: the code decides, never the message text
        assert!(OpenError::win32("打不开", ERROR_ACCESS_DENIED).is_busy());
        assert!(OpenError::win32("打不开", ERROR_SHARING_VIOLATION).is_busy());
        assert!(!OpenError::win32("CreateFile 失败", 2).is_busy());
        assert!(!OpenError::msg("没找到").is_busy());
    }

    #[test]
    fn open_error_displays_the_message_only() {
        let e = OpenError::win32("打不开（Win32 5）", 5);
        assert_eq!(e.to_string(), "打不开（Win32 5）");
    }
}
