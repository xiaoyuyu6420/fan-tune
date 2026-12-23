//! Portions derived from LibreHardwareMonitor (MPL-2.0) — see NOTICE.md.
//! Ring-0 access for the fan/sensor chip: I/O port access (the SuperIO
//! protocol), MSR reads and AMD SMN reads. Two backends behind one API:
//!
//! * **PawnIO** (preferred whenever it can load): a signed kernel driver plus
//!   signed modules loaded per device handle — no service of ours, nothing on
//!   the vulnerable-driver blocklist. Protocol and module list taken from
//!   LibreHardwareMonitor's `PawnIo/` sources (see `refs/`). On AMD CPUs the
//!   MSR slot carries `AMDFamily17.bin` (which also exposes `ioctl_read_smn`)
//!   instead of `IntelMSR.bin` — same `ioctl_read_msr` name, per LHM's
//!   `KernelDriver/PawnIo/AmdFamily17.cs`.
//! * **WinRing0x64.sys** (fallback): our own service on the OpenLibSys 1.2.0
//!   binary extracted from the local LibreHardwareMonitorLib.dll resource.
//!   Refused by Windows when HVCI / Smart App Control enforce the
//!   vulnerable-driver list.
//!
//! `Cargo.toml`/the UI only ever see `read_io_port` / `write_io_port` /
//! `read_msr` (plus the AMD/PCI accessors), so the choice of backend is
//! invisible above this file.

use crate::i18n;
use std::ffi::c_void;
use std::sync::Arc;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_NONE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_ALWAYS, OPEN_EXISTING,
};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, CreateServiceW, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
    StartServiceW, ControlService, DeleteService,
    SC_MANAGER_ALL_ACCESS, SERVICE_ALL_ACCESS, SERVICE_CONTROL_STOP, SERVICE_DEMAND_START,
    SERVICE_ERROR_NORMAL, SERVICE_KERNEL_DRIVER, SERVICE_STATUS, SERVICE_STOPPED,
};

const DEVICE_PATH: &str = "\\\\.\\WinRing0_1_2_0";
/// Our service names (same signed WinRing0 binary — it is Authenticode-signed,
/// so the binary must NOT be patched; a second service name is the only safe
/// diversification).
pub const SERVICE_NAME: &str = "FtuneR0";
/// Second service name for the same driver binary — used when the primary
/// service is wedged by a force-killed process.
const SERVICE_NAME_ALT: &str = "FtuneR0B";
/// Service names from experimental builds — stopped/cleaned during recovery.
const SERVICE_NAME_LEGACY: [&str; 2] = ["FtuneFan", "FtuneFanB"];
const DRIVER_FILE: &str = "WinRing0x64.sys";
/// Sentinel file: when present, the daemon exits cleanly (graceful handover).
pub const STOP_SENTINEL: &str = "fan-tune-daemon-stop.req";
/// Exclusive-ownership lock file (see [`HardwareLock`]).
const HARDWARE_LOCK_FILE: &str = "fan-tune-hardware.lock";

/// Absolute path of the handover sentinel (next to the exe, independent of cwd).
pub fn stop_sentinel_path() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(STOP_SENTINEL)))
        .unwrap_or_else(|| std::path::PathBuf::from(STOP_SENTINEL))
}

// CTL_CODE(DeviceType=40000, Func, Access, METHOD_BUFFERED)
const fn ctl_code(device: u32, func: u32, access: u32) -> u32 {
    (device << 16) | (access << 14) | (func << 2)
}
const OLS_TYPE: u32 = 40000;
const FILE_ANY_ACCESS: u32 = 0;
const FILE_READ_ACCESS: u32 = 1;
const FILE_WRITE_ACCESS: u32 = 2;

pub const IOCTL_READ_MSR: u32 = ctl_code(OLS_TYPE, 0x821, FILE_ANY_ACCESS);
pub const IOCTL_READ_IO_PORT_BYTE: u32 = ctl_code(OLS_TYPE, 0x833, FILE_READ_ACCESS);
pub const IOCTL_WRITE_IO_PORT_BYTE: u32 = ctl_code(OLS_TYPE, 0x836, FILE_WRITE_ACCESS);
/// OlsIoctl.h: `CTL_CODE(OLS_TYPE, 0x851, METHOD_BUFFERED, FILE_READ_ACCESS)`.
/// Input `OLS_READ_PCI_CONFIG_INPUT { PciAddress, PciOffset }` (two u32s),
/// output one u32 (LibreHardwareMonitor Ring0.cs `ReadPciConfigInput`).
pub const IOCTL_READ_PCI_CONFIG: u32 = ctl_code(OLS_TYPE, 0x851, FILE_READ_ACCESS);
/// OlsIoctl.h: `CTL_CODE(OLS_TYPE, 0x852, METHOD_BUFFERED, FILE_WRITE_ACCESS)`.
pub const IOCTL_WRITE_PCI_CONFIG: u32 = ctl_code(OLS_TYPE, 0x852, FILE_WRITE_ACCESS);

/// OLS "PCI address" — the PCI_SLOT_NUMBER layout the OLS driver and
/// LibreHardwareMonitor's `Ring0.GetPciAddress` use (OlsIoctl.h
/// `PciBusDevFunc(Bus, Dev, Func)`).
const fn pci_address(bus: u8, device: u8, function: u8) -> u32 {
    (((bus & 0xFF) as u32) << 8) | (((device & 0x1F) as u32) << 3) | (function & 7) as u32
}

// ---------- PawnIO (github.com/namazso/PawnIO) ----------
// A signed kernel driver that runs signed modules; a module is loaded into a
// device handle and then called by name. Protocol and module choice mirror
// LibreHardwareMonitor 0.9.5 (PawnIo/PawnIo.cs, PawnIo/LpcIO.cs, PawnIo/IntelMsr.cs).
const PAWNIO_DEVICE: &str = "\\\\.\\PawnIO";
/// PawnIO uses buffered IOCTLs with no access bits (PawnIo.cs:17-20).
const PAWNIO_DEVICE_TYPE: u32 = 41394;
const PAWNIO_IOCTL_LOAD_BINARY: u32 = (PAWNIO_DEVICE_TYPE << 16) | (0x821 << 2);
const PAWNIO_IOCTL_EXECUTE: u32 = (PAWNIO_DEVICE_TYPE << 16) | (0x841 << 2);
/// Function names travel as 32 ASCII bytes, then the arguments as i64s.
const PAWNIO_FN_NAME_LEN: usize = 32;
/// Module files (LGPL-2.1, from the PawnIO.Modules release): raw port I/O plus
/// MSR reads. They live next to the exe, like the .sys.
const LPCIO_MODULE: &str = "LpcIO.bin";
const INTELMSR_MODULE: &str = "IntelMSR.bin";
/// AMD MSR module (PawnIO.Modules, LGPL-2.1; LHM resource `AMDFamily17.bin`).
/// Exports `ioctl_read_msr` (same name as IntelMSR — LibreHardwareMonitor's
/// `KernelDriver/PawnIo/AmdFamily17.cs` uses the two modules interchangeably
/// through that name) plus `ioctl_read_smn`, which is how Zen temperature is
/// read without our own PCI access. The module refuses to run on non-AMD
/// parts, so it must only be loaded when the CPU really is AMD.
const AMDMSR_MODULE: &str = "AMDFamily17.bin";

/// Which ring-0 path is in use. Everything above this file is backend-agnostic.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Backend {
    /// PawnIO: nothing of ours to install, not on any blocklist.
    PawnIo,
    /// Our own service on WinRing0x64.sys.
    WinRing0,
}

/// Exclusive ownership of the fan hardware, held for the whole process life.
///
/// With WinRing0 this came for free — the device is opened `FILE_SHARE_NONE`,
/// so a second process cannot reach the chip at all. PawnIO opens *with*
/// sharing (PawnIo.cs:68-71), which would silently allow two controllers. So
/// ownership is now explicit: an exclusively-opened lock file next to the exe,
/// taken by both backends. Whoever holds it is the single controller; the
/// successor's retry loop waits for the predecessor to exit, exactly as it
/// used to wait for the device handle.
struct HardwareLock {
    handle: HANDLE,
}

impl HardwareLock {
    fn acquire() -> Option<HardwareLock> {
        let exe = std::env::current_exe().ok()?;
        let path = exe.parent()?.join(HARDWARE_LOCK_FILE);
        let wide = to_wide(&path.to_string_lossy());
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0xC0000000u32, // GENERIC_READ | GENERIC_WRITE
                FILE_SHARE_NONE, // the whole point: a second opener fails
                std::ptr::null(),
                OPEN_ALWAYS, // create if missing, keep the file
                0x80,        // FILE_ATTRIBUTE_NORMAL
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            None
        } else {
            Some(HardwareLock { handle })
        }
    }
}

impl Drop for HardwareLock {
    fn drop(&mut self) {
        // Close the handle so the lock can be taken again.
        //
        // There used to be no Drop here, on the grounds that closing it might
        // release ownership while clones of `Driver` were still writing. That
        // danger does not exist: `Driver` holds `Arc<HardwareLock>`, so the
        // handle outlives every clone by construction.
        //
        // Without a Drop the lock leaks for the process lifetime, and
        // `install_and_open` re-acquires on every one of its retries — so a
        // first failed attempt left every later attempt unable to ever take
        // ownership. Measured: after one acquire+drop, acquire never succeeds
        // again (see the test below).
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

/// Read a module file: next to the exe first, then the repo's `driver/` dir so
/// a source-tree build works without deploying.
fn module_bytes(file: &str) -> Option<Vec<u8>> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if let Ok(bytes) = std::fs::read(dir.join(file)) {
                return Some(bytes);
            }
        }
    }
    std::fs::read(std::path::Path::new("driver").join(file)).ok()
}

/// Open `\\.\PawnIO` and load one module into that handle. Each handle carries
/// exactly one module, so ports and MSRs need one handle each (as LHM does).
fn pawnio_load(file: &str) -> Result<HANDLE, String> {
    let bytes = module_bytes(file)
        .ok_or_else(|| format!("{file} not found (next to the exe or in driver/)"))?;
    let wide = to_wide(PAWNIO_DEVICE);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0xC0000000u32,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(format!("PawnIO device not available (err={})", last_error()));
    }
    let mut ret = 0u32;
    let ok = unsafe {
        device_io_control(
            handle,
            PAWNIO_IOCTL_LOAD_BINARY,
            bytes.as_ptr() as *mut c_void,
            bytes.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut ret,
        )
    };
    if ok {
        Ok(handle)
    } else {
        let err = last_error();
        unsafe { CloseHandle(handle) };
        Err(format!("loading {file} failed (err={err})"))
    }
}

/// Call a module function: `[32-byte ASCII name][i64 args...]` in, at most one
/// i64 out. Every function we use returns either nothing or a single value, so
/// this needs no heap buffers (it runs hundreds of times a second).
fn pawnio_execute(handle: HANDLE, name: &str, args: &[i64], want_value: bool) -> Option<i64> {
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    // all of the functions we call take 0..2 arguments
    if args.len() > 2 {
        return None;
    }
    let mut in_buf = [0u8; PAWNIO_FN_NAME_LEN + 16];
    let n = name.len().min(PAWNIO_FN_NAME_LEN - 1);
    in_buf[..n].copy_from_slice(&name.as_bytes()[..n]);
    for (i, a) in args.iter().enumerate() {
        let at = PAWNIO_FN_NAME_LEN + i * 8;
        in_buf[at..at + 8].copy_from_slice(&a.to_le_bytes());
    }
    let in_len = (PAWNIO_FN_NAME_LEN + args.len() * 8) as u32;
    let mut out_buf = [0u8; 8];
    let out_len = if want_value { 8u32 } else { 0 };
    let mut ret = 0u32;
    let ok = unsafe {
        device_io_control(
            handle,
            PAWNIO_IOCTL_EXECUTE,
            in_buf.as_mut_ptr() as *mut c_void,
            in_len,
            out_buf.as_mut_ptr() as *mut c_void,
            out_len,
            &mut ret,
        )
    };
    if !ok {
        return None;
    }
    if !want_value {
        return Some(0);
    }
    Some(i64::from_le_bytes(out_buf))
}

/// The MSR module this machine needs: `AMDFamily17.bin` on AMD (family 17h+),
/// `IntelMSR.bin` everywhere else. Mirrors LibreHardwareMonitor, which ships
/// both and loads the matching one.
fn msr_module_for_cpu() -> &'static str {
    if crate::cpu::cpu_vendor_is_amd() {
        AMDMSR_MODULE
    } else {
        INTELMSR_MODULE
    }
}

/// Is PawnIO usable (driver reachable, port-I/O module present)? Used both as
/// the `auto` backend gate and for the diagnostics shown when nothing works.
///
/// The MSR module is required on Intel but OPTIONAL on AMD: fan control needs
/// only the LpcIO module, and `open_pawnio` degrades to a dead MSR handle when
/// AMDFamily17.bin is missing (losing CPU temperature beats losing PawnIO to a
/// WinRing0 fallback that Windows may refuse to load).
pub fn pawnio_available() -> bool {
    module_bytes(LPCIO_MODULE).is_some()
        && (crate::cpu::cpu_vendor_is_amd() || module_bytes(INTELMSR_MODULE).is_some())
        && {
            let wide = to_wide(PAWNIO_DEVICE);
            let h = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    0xC0000000u32,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                )
            };
            let ok = h != INVALID_HANDLE_VALUE && !h.is_null();
            if ok {
                unsafe { CloseHandle(h) };
            }
            ok
        }
}

/// Open both PawnIO modules (ports + MSR).
///
/// On AMD the MSR slot carries AMDFamily17.bin; if that file is missing we
/// degrade to a dead MSR handle instead of failing the whole driver — fan
/// control only needs the LpcIO module, and the missing module is loudly
/// reported (also by `environment_hint`) so it can be fetched.
fn open_pawnio() -> Result<(HANDLE, HANDLE), String> {
    let lpc = pawnio_load(LPCIO_MODULE)?;
    let module = msr_module_for_cpu();
    let msr = match pawnio_load(module) {
        Ok(h) => h,
        Err(e) if module == AMDMSR_MODULE => {
            // Graceful degradation for the AMD module only: without it no MSR
            // and no SMN read works (cpu temperature is lost), but the fans
            // are still drivable. Falling back to IntelMSR.bin would be
            // pointless — its allowlist holds Intel MSR indexes.
            dlog(&format!(
                "pawnio: {e} — MSR/SMN reads disabled, fan control continues"
            ));
            INVALID_HANDLE_VALUE
        }
        Err(e) => {
            unsafe { CloseHandle(lpc) };
            return Err(e);
        }
    };
    // LHM selects the slot matching its config port (0x2E -> 0, 0x4E -> 1,
    // LpcPort.cs:18). Our raw port I/O does not depend on it, but doing it
    // keeps the module state identical to the reference implementation.
    let _ = pawnio_execute(lpc, "ioctl_select_slot", &[0], false);
    dlog(&format!(
        "pawnio: LpcIO + {} loaded",
        module.trim_end_matches(".bin")
    ));
    Ok((lpc, msr))
}

pub struct Driver {
    backend: Backend,
    /// WinRing0 device handle (WinRing0 backend only)
    handle: HANDLE,
    /// PawnIO: one handle per loaded module — a handle carries its module, so
    /// ports and MSRs need one each.
    pawn_lpc: HANDLE,
    pawn_msr: HANDLE,
    /// Exclusive ownership of the chip; held until the process exits.
    _lock: Arc<HardwareLock>,
}

impl Clone for Driver {
    fn clone(&self) -> Self {
        Driver {
            backend: self.backend,
            handle: self.handle,
            pawn_lpc: self.pawn_lpc,
            pawn_msr: self.pawn_msr,
            _lock: self._lock.clone(),
        }
    }
}

// SAFETY: the raw HANDLE is only used for synchronous DeviceIoControl calls
// which are thread-safe at the OS level; we never free it (Drop is a no-op).
unsafe impl Send for Driver {}
unsafe impl Sync for Driver {}

impl Driver {
    /// Install (if needed), start and open a ring-0 backend. Requires admin.
    ///
    /// `pref` picks the *order*: both backends are always attempted, so a
    /// machine where one cannot load still works with the other — `auto` and
    /// `pawnio` try PawnIO first (see below), `winring0` tries our service
    /// first. Retries for up to ~30s — right after a force-killed process the
    /// WinRing0 device may still be unloading, and a successor waits for the
    /// hardware lock.
    pub fn install_and_open(pref: crate::config::DriverBackend) -> Result<Driver, String> {
        let wide: Vec<u16> = DEVICE_PATH.encode_utf16().collect();
        let mut last_err = String::from("unknown");
        // Probing PawnIO costs file reads; the machine either has it or not.
        let pawnio = pawnio_available();
        // `auto` prefers PawnIO whenever it can actually load: it needs no
        // service of ours, nothing is blocklisted, and on machines where
        // Windows refuses WinRing0 the failed start sweep cost 400+
        // StartService/CreateFile errors per session before the fallback
        // landed. WinRing0 goes first only when explicitly configured
        // (`winring0`), and is otherwise the fallback when PawnIO is absent.
        let pawnio_first = match pref {
            crate::config::DriverBackend::Pawnio => true,
            crate::config::DriverBackend::Winring0 => false,
            crate::config::DriverBackend::Auto => pawnio,
        };
        dlog(&format!(
            "backend preference {pref:?}: {} first (pawnio available: {pawnio})",
            if pawnio_first { "PawnIO" } else { "WinRing0" }
        ));
        for attempt in 0..20 {
            // Ownership first, backend second: whoever holds the lock is the
            // single controller, so a successor waits here instead of racing
            // the predecessor for the chip.
            let Some(lock) = HardwareLock::acquire() else {
                last_err = i18n::tr("风扇硬件正被另一个实例占用（等它退出）").to_string();
                if attempt == 0 {
                    dlog("hardware lock held by another controller — waiting");
                }
                std::thread::sleep(std::time::Duration::from_millis(1500));
                continue;
            };

            for want_pawnio in [pawnio_first, !pawnio_first] {
                if want_pawnio {
                    if !pawnio {
                        continue;
                    }
                    match open_pawnio() {
                        Ok((lpc, msr)) => {
                            if attempt > 0 {
                                eprintln!("[driver] PawnIO available on attempt {attempt}");
                            }
                            dlog("backend: PawnIO");
                            // Our WinRing0 service is deliberately left alone
                            // here: with PawnIO driving the chip the service is
                            // inert (never started by us, no device handle), and
                            // uninstalling a kernel service on a path that runs
                            // every startup is exactly the kind of side effect
                            // that turns into an error 1072 later. Use
                            // `uninstall_service()` explicitly if cleanup is
                            // ever wanted.
                            return Ok(Driver {
                                backend: Backend::PawnIo,
                                handle: INVALID_HANDLE_VALUE,
                                pawn_lpc: lpc,
                                pawn_msr: msr,
                                _lock: Arc::new(lock),
                            });
                        }
                        Err(e) => last_err = format!("PawnIO: {e}"),
                    }
                } else {
                    // Device first: when the service is already running and
                    // healthy this opens instantly, and only a failure pays for
                    // the stop/start round trip below.
                    if let Some(handle) = try_open_device(&wide) {
                        if attempt > 0 {
                            eprintln!("[driver] device available on attempt {attempt}");
                            dlog(&format!("device opened on attempt {attempt}"));
                        }
                        dlog("backend: WinRing0 (our own service)");
                        return Ok(Driver {
                            backend: Backend::WinRing0,
                            handle,
                            pawn_lpc: INVALID_HANDLE_VALUE,
                            pawn_msr: INVALID_HANDLE_VALUE,
                            _lock: Arc::new(lock),
                        });
                    }
                    // Device absent (service stopped, never registered, or
                    // uninstalled by an explicit cleanup): start it and wait
                    // for the device object, which appears a moment after the
                    // driver loads. Giving up here would hand the chip to the
                    // fallback while this service is mid-start — the two
                    // backends would fight over the chip at every startup.
                    let name = if attempt < 8 { SERVICE_NAME } else { SERVICE_NAME_ALT };
                    match ensure_service(name) {
                        Ok(()) => {
                            let mut opened = None;
                            for _ in 0..6 {
                                std::thread::sleep(std::time::Duration::from_millis(500));
                                if let Some(handle) = try_open_device(&wide) {
                                    opened = Some(handle);
                                    break;
                                }
                            }
                            if let Some(handle) = opened {
                                dlog(&format!("backend: WinRing0 (service '{name}' (re)started)"));
                                return Ok(Driver {
                                    backend: Backend::WinRing0,
                                    handle,
                                    pawn_lpc: INVALID_HANDLE_VALUE,
                                    pawn_msr: INVALID_HANDLE_VALUE,
                                    _lock: Arc::new(lock),
                                });
                            }
                            last_err = format!("service '{name}' started but the device never appeared");
                        }
                        Err(e) => {
                            dlog(&format!("attempt {attempt}: {e}"));
                            last_err = e;
                        }
                    }
                }
            }
            if attempt == 3 {
                // device absent + ours won't load ⇒ some foreign WinRing0
                // instance (e.g. FanControl's leftover R0FanControl) is a
                // zombie holding the kernel object names — evict it once
                stop_foreign_winring0();
            }
            // The service dance already happened inside the WinRing0 branch;
            // here we only wait out a driver that is still unloading (the
            // ERROR_ALREADY_EXISTS / service-starting window).
            std::thread::sleep(std::time::Duration::from_millis(1500));
        }
        dlog(&format!("giving up this sweep: {last_err}"));
        Err(last_err)
    }
   
    fn ioctl(&self, code: u32, in_buf: &mut [u8], out_buf: &mut [u8]) -> bool {
        let mut ret = 0u32;
        let ok = unsafe {
            device_io_control(
                self.handle,
                code,
                in_buf.as_mut_ptr() as *mut c_void,
                in_buf.len() as u32,
                out_buf.as_mut_ptr() as *mut c_void,
                out_buf.len() as u32,
                &mut ret,
            )
        };
        ok
    }

    /// Read one byte from an I/O port. Returns 0 on failure — the historical
    /// contract every poller is built around — so callers that must tell
    /// "the chip answered 0" from "the transaction failed" use
    /// [`Driver::read_io_port_checked`] instead.
    pub fn read_io_port(&self, port: u16) -> u8 {
        self.read_io_port_checked(port).unwrap_or(0)
    }

    /// Read one byte from an I/O port, distinguishing a failed transaction
    /// (`None`) from a genuine 0x00. A failed read is what a dead driver
    /// backend, an unloaded device or an EC whose bus has wedged looks like;
    /// treating it as a real reading made 0 °C a valid temperature.
    pub fn read_io_port_checked(&self, port: u16) -> Option<u8> {
        match self.backend {
            Backend::PawnIo => {
                pawnio_execute(self.pawn_lpc, "ioctl_pio_inb", &[port as i64], true)
                    .map(|v| v as u8)
            }
            Backend::WinRing0 => {
                let mut in_buf = [0u8; 4];
                in_buf[0..4].copy_from_slice(&(port as u32).to_le_bytes());
                let mut out_buf = [0u8; 4];
                if self.ioctl(IOCTL_READ_IO_PORT_BYTE, &mut in_buf, &mut out_buf) {
                    Some(out_buf[0])
                } else {
                    None
                }
            }
        }
    }

    /// Write one byte to an I/O port. Errors must propagate: this is the
    /// bottom of the duty-write chain, and a write the kernel refused (device
    /// gone, module unloaded) must surface as a `set_duty_pct` failure, not as
    /// a silently uncontrolled fan.
    pub fn write_io_port(&self, port: u16, value: u8) -> Result<(), String> {
        match self.backend {
            Backend::PawnIo => {
                if pawnio_execute(self.pawn_lpc, "ioctl_pio_outb", &[port as i64, value as i64], false)
                    .is_some()
                {
                    Ok(())
                } else {
                    Err(format!("PawnIO port write 0x{port:04X} <- 0x{value:02X} failed"))
                }
            }
            Backend::WinRing0 => {
                // struct { u32 port; u8 value; } pack=1 -> 5 bytes
                let mut in_buf = [0u8; 5];
                in_buf[0..4].copy_from_slice(&(port as u32).to_le_bytes());
                in_buf[4] = value;
                let mut out_buf = [];
                if self.ioctl(IOCTL_WRITE_IO_PORT_BYTE, &mut in_buf, &mut out_buf) {
                    Ok(())
                } else {
                    Err(format!(
                        "WinRing0 port write 0x{port:04X} <- 0x{value:02X} failed, err={}",
                        last_error()
                    ))
                }
            }
        }
    }

    pub fn read_msr(&self, index: u32) -> Option<u64> {
        match self.backend {
            // The PawnIO MSR handle carries IntelMSR.bin on Intel/other CPUs
            // and AMDFamily17.bin on AMD — both export `ioctl_read_msr`, so no
            // routing beyond the module choice made at open time.
            Backend::PawnIo => pawnio_execute(self.pawn_msr, "ioctl_read_msr", &[index as i64], true)
                .map(|v| v as u64),
            Backend::WinRing0 => {
                let mut in_buf = [0u8; 4];
                in_buf[0..4].copy_from_slice(&index.to_le_bytes());
                let mut out_buf = [0u8; 8];
                if self.ioctl(IOCTL_READ_MSR, &mut in_buf, &mut out_buf) {
                    Some(u64::from_le_bytes(out_buf))
                } else {
                    None
                }
            }
        }
    }

    /// Read one 32-bit word of PCI configuration space (must be 4-byte
    /// aligned, like LibreHardwareMonitor's `Ring0.ReadPciConfig`).
    ///
    /// WinRing0 only. PawnIO has no module for this in our set — the AMD SMN
    /// module performs its own PCI access inside `ioctl_read_smn`, and we do
    /// not ship a generic PCI module — so it answers `None` there (see
    /// [`Driver::read_amd_smn`] for the SMN path this feeds).
    pub fn read_pci_config(&self, bus: u8, device: u8, function: u8, offset: u16) -> Option<u32> {
        if self.backend != Backend::WinRing0 || offset % 4 != 0 {
            return None;
        }
        let mut in_buf = [0u8; 8];
        in_buf[0..4].copy_from_slice(&pci_address(bus, device, function).to_le_bytes());
        in_buf[4..8].copy_from_slice(&(offset as u32).to_le_bytes());
        let mut out_buf = [0u8; 4];
        if self.ioctl(IOCTL_READ_PCI_CONFIG, &mut in_buf, &mut out_buf) {
            Some(u32::from_le_bytes(out_buf))
        } else {
            None
        }
    }

    /// Write one 32-bit word of PCI configuration space (4-byte aligned).
    /// Used only for the AMD SMN index/data dance on the WinRing0 backend.
    fn write_pci_config(&self, bus: u8, device: u8, function: u8, offset: u16, value: u32) -> bool {
        if self.backend != Backend::WinRing0 || offset % 4 != 0 {
            return false;
        }
        let mut in_buf = [0u8; 12];
        in_buf[0..4].copy_from_slice(&pci_address(bus, device, function).to_le_bytes());
        in_buf[4..8].copy_from_slice(&(offset as u32).to_le_bytes());
        in_buf[8..12].copy_from_slice(&value.to_le_bytes());
        let mut out_buf = [];
        self.ioctl(IOCTL_WRITE_PCI_CONFIG, &mut in_buf, &mut out_buf)
    }

    /// Read one 32-bit word from AMD's System Management Network — the fabric
    /// that carries, among other things, Zen's temperature register. Access is
    /// an index/data pair in PCI config space at bus 0, device 0, function 0
    /// (offsets 0x60/0x64) — the same route LibreHardwareMonitor uses
    /// (`Ring0.WritePciConfig(0x00, FAMILY_17H_PCI_CONTROL_REGISTER, addr)`)
    /// and PawnIO's AMDFamily17 module (`SMN_INDEX_OFFSET`/`SMN_DATA_OFFSET`).
    pub fn read_amd_smn(&self, address: u32) -> Option<u32> {
        match self.backend {
            Backend::PawnIo => {
                // AMDFamily17.bin exports ioctl_read_smn(offset) -> value; a
                // missing module degrades to an invalid handle (None here).
                pawnio_execute(self.pawn_msr, "ioctl_read_smn", &[address as i64], true)
                    .map(|v| v as u32)
            }
            Backend::WinRing0 => {
                if self.write_pci_config(0, 0, 0, 0x60, address) {
                    self.read_pci_config(0, 0, 0, 0x64)
                } else {
                    None
                }
            }
        }
    }

    /// Tell the PawnIO LpcIO module which SuperIO config port pair we are
    /// talking to: slot 0 = 0x2E/0x2F, slot 1 = 0x4E/0x4F. Must be called
    /// before that port's config-mode entry, and it *resets* the module
    /// (including the BAR allow-list), so never call it after `pawnio_find_bars`
    /// in the same detection pass. No-op for the WinRing0 backend.
    pub fn pawnio_select_slot(&self, slot: i64) {
        if self.backend == Backend::PawnIo {
            let r = pawnio_execute(self.pawn_lpc, "ioctl_select_slot", &[slot], false);
            dlog(&format!("pawnio select_slot({slot}) -> {}", r.is_some()));
        }
    }

    /// Let the LpcIO module discover the chip's I/O BARs.
    ///
    /// The module refuses every port access outside its allow-list, and that
    /// list only contains the config port pair plus the BARs it has *found*
    /// (`is_port_allowed`, LpcIO.p). Without this call every EC register read
    /// returns ACCESS_DENIED — which the raw read path reports as 0, so the
    /// chip looks dead. The module's own documentation requires configuration
    /// mode to be entered and the chip ID to be valid first.
    ///
    /// No-op for the WinRing0 backend, which has no such list.
    pub fn pawnio_find_bars(&self) {
        if self.backend == Backend::PawnIo {
            let r = pawnio_execute(self.pawn_lpc, "ioctl_find_bars", &[], false);
            dlog(&format!("pawnio find_bars -> {}", r.is_some()));
        }
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        // NOTE: Clone produces shallow handle copies; we skip CloseHandle
        // to avoid double-free. The OS reclaims the handle at process exit.
    }
}

unsafe fn device_io_control(
    handle: HANDLE,
    code: u32,
    in_ptr: *mut c_void,
    in_len: u32,
    out_ptr: *mut c_void,
    out_len: u32,
    ret: &mut u32,
) -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn DeviceIoControl(
            h: HANDLE,
            code: u32,
            in_buf: *mut c_void,
            in_len: u32,
            out_buf: *mut c_void,
            out_len: u32,
            ret: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }
    DeviceIoControl(handle, code, in_ptr, in_len, out_ptr, out_len, ret, std::ptr::null_mut()) != 0
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Diagnose the environment when ring-0 access fails.
///
/// Windows security features that enforce the vulnerable-driver blocklist, and
/// antivirus quarantine of our `.sys`, all surface as the same bare Win32 error
/// code. Name the real cause instead, with the one action that fixes it.
pub fn environment_hint() -> Option<String> {
    let mut notes: Vec<String> = Vec::new();
    if !pawnio_available() {
        let modules = if crate::cpu::cpu_vendor_is_amd() {
            "LpcIO.bin / AMDFamily17.bin"
        } else {
            "LpcIO.bin / IntelMSR.bin"
        };
        notes.push(i18n::trf(
            "没有可用的 PawnIO（驱动没装，或 exe 旁边缺 {}）。装上它（pawnio.eu，约 5 MB）可以让本程序彻底绕开 WinRing0：微软签名驱动 + 签名模块，不在易受攻击驱动名单里，也不会被 Defender 报 HackTool。",
            &[&modules],
        ));
    }
    // HVCI status key: code integrity writes `Enabled = 1` under Scenarios\
    // HypervisorEnforcedCodeIntegrity when memory integrity is actually
    // running (policy is a separate key). This path is unchanged on Windows
    // 11 25H2 (verified: the key exists and answers 0 with HVCI off); the
    // authoritative alternative — the Win32_DeviceGuard
    // `SecurityServicesRunning` WMI field — would need a COM/WMI dependency
    // for no gain on a diagnostic-only path.
    if reg_dword(
        r"HKLM\SYSTEM\CurrentControlSet\Control\DeviceGuard\Scenarios\HypervisorEnforcedCodeIntegrity",
        "Enabled",
    )
    .unwrap_or(0)
        != 0
    {
        notes.push(
            i18n::tr(
                "「内核隔离 / 内存完整性（HVCI）」开着：Windows 会拒绝加载 WinRing0x64.sys。\n关掉它（Windows 安全中心 → 设备安全性 → 内核隔离 → 内存完整性）再重启。",
            )
            .to_string(),
        );
    }
    // AMD machines can run without the MSR module (fan control keeps working,
    // only the CPU temperature is lost) — say so instead of staying silent.
    if crate::cpu::cpu_vendor_is_amd()
        && module_bytes(LPCIO_MODULE).is_some()
        && module_bytes(AMDMSR_MODULE).is_none()
    {
        notes.push(
            i18n::tr(
                "exe 旁边缺 AMDFamily17.bin：风扇控制不受影响，但读不到 CPU 温度。用 tools/fetch-driver-assets.ps1 补齐它。",
            )
            .to_string(),
        );
    }
    // Smart App Control state (MS Learn, App Control for Business:
    // VerifiedAndReputablePolicyState under HKLM\SYSTEM\...\Control\CI\Policy
    // — 0 = Off, 1 = Enforce, 2 = Evaluation). Only *Enforce* actually blocks
    // unsigned drivers; Evaluation is audit-only, so it must not be reported
    // as a reason the driver cannot load.
    if reg_dword(
        r"HKLM\SYSTEM\CurrentControlSet\Control\CI\Policy",
        "VerifiedAndReputablePolicyState",
    )
    .unwrap_or(0)
        == 1
    {
        notes.push(
            i18n::tr(
                "「智能应用控制」处于开启（强制）状态：Windows 会拦截像 WinRing0x64.sys 这样的驱动。\n关闭它（Windows 安全中心 → 应用和浏览器控制 → 智能应用控制设置）。「评估」模式只记录不拦截，不会导致加载失败。",
            )
            .to_string(),
        );
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sys = dir.join(DRIVER_FILE);
            if !sys.exists() {
                notes.push(i18n::trf(
                    "驱动文件不见了：{}\n多半被杀毒软件当成 HackTool 隔离了——在 Defender 的「保护历史记录」里恢复，并给它加排除项。",
                    &[&sys.display()],
                ));
            }
        }
    }
    if notes.is_empty() {
        None
    } else {
        Some(notes.join("\n\n"))
    }
}

/// Read a REG_DWORD via `reg query`. Only ever called on a failure path, so the
/// extra process does not matter and no registry dependency is needed.
fn reg_dword(key: &str, value: &str) -> Option<u32> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("reg")
        .args(["query", key, "/v", value])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().find(|l| l.contains("REG_DWORD"))?;
    let hex = line.split_whitespace().last()?;
    u32::from_str_radix(hex.trim_start_matches("0x"), 16).ok()
}

/// Append a diagnostic line to fan-tune-driver.log (next to the other logs).
/// The GUI has no console — this is the durable trace of driver bring-up,
/// which matters because boot-time failures are transient. Anchored next to
/// the exe: a relative path would follow the cwd, which is *not* the exe
/// directory when the daemon is started from a service/scheduler context.
fn dlog(msg: &str) {
    use std::io::Write;
    let path = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("fan-tune-driver.log")))
        .unwrap_or_else(|| std::path::PathBuf::from("fan-tune-driver.log"));
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "[driver] {msg}");
    }
}

/// Try opening the driver device; None if it is not (yet) available.
fn try_open_device(wide: &[u16]) -> Option<HANDLE> {
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0xC0000000u32, // GENERIC_READ | GENERIC_WRITE
            FILE_SHARE_NONE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
        Some(handle)
    } else {
        None
    }
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> u32;
}

#[inline]
fn last_error() -> u32 {
    unsafe { GetLastError() }
}

/// RAII handle for SCM/service handles. `ensure_service` used to leak one SCM
/// handle on every failure branch — a sweep that fails 400 times leaked 400
/// handles — so closing is now the type's job, not every branch's.
struct ScmGuard(HANDLE);

impl Drop for ScmGuard {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe { CloseServiceHandle(self.0) };
        }
    }
}

/// Wait until `service` reports SERVICE_STOPPED (up to ~6 s). Returns the
/// final observed state so the caller can tell "stopped" from "still busy".
fn wait_service_stopped(service: HANDLE) -> u32 {
    let mut status: SERVICE_STATUS = unsafe { std::mem::zeroed() };
    for _ in 0..12 {
        unsafe { QueryServiceStatus(service, &mut status) };
        if status.dwCurrentState == SERVICE_STOPPED {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    status.dwCurrentState
}

fn ensure_service(service_name: &str) -> Result<(), String> {
    unsafe {
        let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ALL_ACCESS);
        if manager.is_null() {
            return Err(format!("OpenSCManager failed, err={}", last_error()));
        }
        let _manager = ScmGuard(manager);
        let name_w = to_wide(service_name);
        let service = OpenServiceW(manager, name_w.as_ptr(), SERVICE_ALL_ACCESS);
        if service.is_null() {
            // create it, pointing at the driver file next to our exe
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let bin = exe
                .parent()
                .ok_or("no parent dir")?
                .join(DRIVER_FILE);
            if !bin.exists() {
                // also look next to cwd (dev runs)
                let alt = std::path::Path::new("driver").join(DRIVER_FILE);
                if alt.exists() {
                    let full = std::fs::canonicalize(alt).map_err(|e| e.to_string())?;
                    return create_and_start(manager, &full, service_name);
                }
                return Err(format!("driver file not found at {}", bin.display()));
            }
            create_and_start(manager, &bin, service_name)
        } else {
            let _service = ScmGuard(service);
            // service exists: force a clean STOPPED state, then start it.
            // (After a forced daemon kill the SCM/driver can be stuck — the last
            // start recorded ERROR_ALREADY_EXISTS while the previous instance was
            // still unloading. A STOP round-trip clears that bookkeeping.)
            let mut status: SERVICE_STATUS = std::mem::zeroed();
            QueryServiceStatus(service, &mut status);
            if status.dwCurrentState != SERVICE_STOPPED {
                let _ = ControlService(service, SERVICE_CONTROL_STOP, &mut status);
                wait_service_stopped(service);
            }
            if StartServiceW(service, 0, std::ptr::null()) == 0 {
                let err = last_error();
                // 1055 ERROR_SERVICE_REQUEST_FAILED (starting), 1056 already running,
                // 183 ERROR_ALREADY_EXISTS (previous instance still unloading) —
                // none are fatal here; the CreateFile retry loop decides.
                if !matches!(err, 1055 | 1056 | 183) {
                    return Err(format!("StartService failed, err={err}"));
                }
            }
            Ok(())
        }
    }
}

unsafe fn create_and_start(
    manager: *mut c_void,
    bin: &std::path::Path,
    service_name: &str,
) -> Result<(), String> {
    let name_w = to_wide(service_name);
    let bin_str = bin.to_string_lossy();
    let bin_w = to_wide(&bin_str);
    let service = CreateServiceW(
        manager,
        name_w.as_ptr(),
        name_w.as_ptr(),
        SERVICE_ALL_ACCESS,
        SERVICE_KERNEL_DRIVER,
        SERVICE_DEMAND_START,
        SERVICE_ERROR_NORMAL,
        bin_w.as_ptr(),
        std::ptr::null(),
        std::ptr::null_mut(),
        std::ptr::null(),
        std::ptr::null(),
        std::ptr::null(),
    );
    let service = if service.is_null() {
        let err = last_error();
        if err == 1073 {
            // ERROR_SERVICE_EXISTS — the dedicated code CreateServiceW returns
            // when the name is taken (183/ERROR_ALREADY_EXISTS is what
            // StartServiceW reports, not CreateServiceW). Another process (or
            // previous run) created it: open what is already there.
            OpenServiceW(manager, name_w.as_ptr(), SERVICE_ALL_ACCESS)
        } else {
            return Err(format!("CreateService failed, err={err}"));
        }
    } else {
        service
    };
    if service.is_null() {
        return Err(format!(
            "service exists but cannot be opened, err={}",
            last_error()
        ));
    }
    let _service = ScmGuard(service);
    let start_err = if StartServiceW(service, 0, std::ptr::null()) == 0 {
        Some(last_error())
    } else {
        None
    };
    match start_err {
        None => Ok(()),
        // 1055/1056 service (being) started, 183 previous instance unloading —
        // tolerated; the device-open retry loop is the real gate
        Some(1055) | Some(1056) | Some(183) => Ok(()),
        Some(e) => Err(format!("StartService failed, err={e}")),
    }
}

/// Best-effort: stop leftover WinRing0 kernel-driver services from other
/// tools and from our own earlier builds. Only called when our own driver
/// repeatedly fails to load. We are the machine's single fan controller at
/// that point, so evicting a dead driver is safe.
fn stop_foreign_winring0() {
    const FOREIGN: [&str; 6] = [
        "R0FanControl",
        "WinRing0",
        "WinRing0x64",
        "R0LibreHwMonitor",
        SERVICE_NAME_LEGACY[0],
        SERVICE_NAME_LEGACY[1],
    ];
    unsafe {
        let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ALL_ACCESS);
        if manager.is_null() {
            return;
        }
        for name in FOREIGN {
            if name == SERVICE_NAME || name == SERVICE_NAME_ALT {
                continue;
            }
            let name_w = to_wide(name);
            let service = OpenServiceW(manager, name_w.as_ptr(), SERVICE_ALL_ACCESS);
            if service.is_null() {
                continue;
            }
            let mut status: SERVICE_STATUS = std::mem::zeroed();
            if ControlService(service, SERVICE_CONTROL_STOP, &mut status) != 0 {
                eprintln!("[driver] stopped zombie foreign service '{name}'");
                std::thread::sleep(std::time::Duration::from_millis(2000));
            }
            if name.starts_with("Ftune") {
                // our own experimental leftovers — retire them for good
                DeleteService(service);
            }
            CloseServiceHandle(service);
        }
        CloseServiceHandle(manager);
    }
}

/// Best-effort uninstall (stop, wait for STOPPED, then delete).
///
/// The wait matters: `DeleteService` on a running service only marks it for
/// deletion, and a marked-for-delete service makes the next `StartServiceW`
/// fail with 1072 (ERROR_SERVICE_MARKED_FOR_DELETE), which the start path
/// rightly does not tolerate. Waiting for SERVICE_STOPPED first keeps the
/// service cleanly deletable. 1072 from `DeleteService` itself (already
/// marked, e.g. by a racing uninstall) is reported but not an error — the
/// service disappears at reboot regardless.
pub fn uninstall_service() {
    let mut names: Vec<&str> = vec![SERVICE_NAME, SERVICE_NAME_ALT];
    names.extend(SERVICE_NAME_LEGACY);
    unsafe {
        let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ALL_ACCESS);
        if manager.is_null() {
            return;
        }
        let _manager = ScmGuard(manager);
        for name in names {
            let name_w = to_wide(name);
            let service = OpenServiceW(manager, name_w.as_ptr(), SERVICE_ALL_ACCESS);
            if service.is_null() {
                continue;
            }
            let _service = ScmGuard(service);
            let mut status: SERVICE_STATUS = std::mem::zeroed();
            if ControlService(service, SERVICE_CONTROL_STOP, &mut status) != 0
                && status.dwCurrentState != SERVICE_STOPPED
            {
                wait_service_stopped(service);
            }
            if DeleteService(service) == 0 {
                let err = last_error();
                // 1072 already marked for delete (concurrent uninstaller or a
                // previous run) — nothing left to do; it is going away.
                if err != 1072 {
                    eprintln!("[driver] DeleteService '{name}' failed, err={err}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `HardwareLock` is what enforces the single-controller guarantee for the
    /// PawnIO backend (WinRing0 gets it from `FILE_SHARE_NONE` on the device,
    /// PawnIO does not). So it must be exclusive while held — and it must be
    /// released once nobody holds it, because `install_and_open` re-acquires on
    /// every one of its 20 retries.
    #[test]
    fn hardware_lock_is_exclusive_and_released_on_drop() {
        let first = HardwareLock::acquire();
        assert!(first.is_some(), "first acquire must succeed");

        // exclusive: a second opener must fail while the first is held
        assert!(HardwareLock::acquire().is_none(), "a second live lock must be refused");
        drop(first);

        // and it must become available again — install_and_open re-acquires on
        // every one of its retries, so a lock that leaks would leave every
        // later attempt unable to take ownership.
        let second = HardwareLock::acquire();
        assert!(second.is_some(), "the lock must be released on drop");
        drop(second);
        assert!(
            HardwareLock::acquire().is_some(),
            "still releasable after a second round trip"
        );

    }

    /// The PCI configuration IOCTLs and the packed bus/dev/func address must
    /// match OlsIoctl.h byte for byte — the driver on the other side of the
    /// IOCTL is fixed, and a wrong packing reads the wrong device (this is
    /// what feeds the AMD SMN temperature, where bus 0 device 0 function 0
    /// must come out as exactly 0x000).
    #[test]
    fn pci_ioctl_codes_and_address_packing_match_ols() {
        // CTL_CODE(40000, 0x851, METHOD_BUFFERED(0), FILE_READ_ACCESS(1))
        assert_eq!(IOCTL_READ_PCI_CONFIG, 0x9C40_6144);
        // CTL_CODE(40000, 0x852, METHOD_BUFFERED(0), FILE_WRITE_ACCESS(2))
        assert_eq!(IOCTL_WRITE_PCI_CONFIG, 0x9C40_A148);
        // PciBusDevFunc(Bus, Dev, Func) = ((Bus&0xFF)<<8) | ((Dev&0x1F)<<3) | (Func&7)
        assert_eq!(pci_address(0, 0, 0), 0x000); // AMD SMN index/data device
        assert_eq!(pci_address(0, 0x18, 0), 0x0C0); // Zen DF device
        assert_eq!(pci_address(0xFF, 0x1F, 0x7), 0xFFFF);
        // out-of-range inputs clamp exactly like the C macro does
        // (device 0x20 & 0x1F == 0)
        assert_eq!(pci_address(0x12, 0x20, 0x2), 0x1202);
    }
}
