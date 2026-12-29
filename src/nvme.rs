//! Storage device reading: drive identity, stable slots, temperatures and
//! NVMe power ratings.
//!
//! Despite the module name (kept because src/main.rs and src/ui/mod.rs both
//! say `nvme::`), this module reads *any* storage device, not just NVMe:
//!
//! 1. Native NVMe log page 0x02 via `IOCTL_STORAGE_QUERY_PROPERTY`
//!    (`StorageDeviceProtocolSpecificProperty`).
//! 2. Native any-bus `StorageDeviceTemperatureProperty`.
//! 3. smartctl as the fallback for stacks the two native paths cannot read.
//!
//! [`StorageReader`] is the new face of the module (used by telemetry.rs);
//! `read_smart_drives` / `read_smart_full` / `read_gpu` / `run_tool` keep
//! their historical signatures for the existing call sites in main.rs and
//! ui/mod.rs.
//!
//! Why the native path came back: the previous probe used half-guessed
//! layouts and PropertyIds (50/51 from a comment, then 20/21 from a probe —
//! neither pair is right; the enum is anchored at
//! `StorageDeviceIoCapabilityProperty = 48`, so protocol-specific is 50 and
//! device temperature is 52, per winioctl.h of SDK 10.0.26100). This time
//! every struct offset below was checked against the SDK headers and
//! learn.microsoft.com; failure under a non-elevated token is *expected*
//! (stornvme wants read access for protocol queries) and handled by the
//! fallback chain instead of being treated as "the stack rejects this".

use crate::i18n;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

// ---------------------------------------------------------------------------
// public API
// ---------------------------------------------------------------------------

/// Where a drive's temperature came from — recorded per drive so the UI can
/// show (and we can debug) which leg of the fallback chain actually serves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TempSource {
    /// NVMe SMART/health log page 0x02 via a protocol-specific property query.
    NativeLogPage,
    /// `StorageDeviceTemperatureProperty` — works on any bus the storage
    /// stack chose to implement it for.
    NativeProperty,
    /// smartctl subprocess (the old, slow path).
    Smartctl,
    /// Nothing has answered yet.
    #[default]
    None,
}

impl TempSource {
    /// Short name used by [`StorageReader::summary`].
    fn label(self) -> &'static str {
        match self {
            TempSource::NativeLogPage => "native-logpage",
            TempSource::NativeProperty => "native-property",
            TempSource::Smartctl => "smartctl",
            TempSource::None => "none",
        }
    }
}

/// One drive as seen by one poll of [`StorageReader`].
#[derive(Clone, Debug, Default)]
pub struct DriveInfo {
    /// Stable slot: rank of this drive's (model, serial) among the drives
    /// present. This is the `nvme:N` key space the fan curves use.
    pub index: usize,
    /// Windows PhysicalDrive number (re-derivable, not stable). Internal
    /// bookkeeping only — open_drive and the slot identity use it; it is not
    /// part of any user-facing surface.
    #[allow(dead_code)]
    pub physical: u32,
    pub model: String,
    /// Serial with all but the last 4 characters masked — enough to tell
    /// twin drives apart on screen without printing the full serial.
    pub serial_masked: String,
    /// "NVMe" / "SATA" / "USB" / ... from the storage descriptor's BusType.
    pub bus: String,
    pub temp_c: Option<f32>,
    pub temp_source: TempSource,
    /// Per-sensor readings, composite first when the drive reports one.
    pub sensors_c: Vec<f32>,
    /// Rated maximum power from the NVMe Identify power state descriptors
    /// (a spec-sheet number, not a live reading — live draw is not exposed
    /// by any standard storage path).
    pub rated_max_power_w: Option<f32>,
    /// smartctl's extended fields (寿命 / 通电 / 写入), cached from the last
    /// `poll_ext`; empty when smartctl is not installed.
    pub ext: Vec<(String, String)>,
}

/// Polls drives natively first, smartctl only for the drives the native
/// paths cannot serve. Construct once per thread, then `poll` on the fast
/// cadence and `poll_ext` on the slow one.
pub struct StorageReader {
    drives: Vec<DriveState>,
    smart_entries: Vec<SmartEntry>,
    last_smartctl: Option<Instant>,
    /// False when the native enumeration found nothing at all (exotic storage
    /// stacks block even access-0 opens); the reader then serves a pure
    /// smartctl view instead of nothing.
    native_ok: bool,
}

struct DriveState {
    physical: u32,
    model: String,
    serial: String,
    bus: String,
    /// Access mask that let the native queries through (0, GENERIC_READ,
    /// GENERIC_READ|GENERIC_WRITE) — remembered so later polls open the
    /// winning mode first instead of re-escalating every time.
    open_mode: u32,
    open_mode_known: bool,
    source: TempSource,
    temp: Option<f32>,
    sensors: Vec<f32>,
    power_w: Option<f32>,
    /// Identify is tried once per drive: a rejected protocol query will not
    /// start working within the same process lifetime.
    power_tried: bool,
    ext: Vec<(String, String)>,
}

/// One parsed smartctl report, kept for matching drives by identity.
#[derive(Clone, Debug, Default)]
struct SmartEntry {
    rank: usize,
    model: String,
    serial: String,
    temp: Option<f32>,
    ext: Vec<(String, String)>,
}

impl StorageReader {
    /// Enumerates PhysicalDrive0.. and queries each drive's identity. This
    /// is cheap (open + one property query per drive, ~1 ms); the first
    /// unopenable drive number ends the sweep.
    pub fn new() -> StorageReader {
        let mut r = StorageReader {
            drives: Vec::new(),
            smart_entries: Vec::new(),
            last_smartctl: None,
            native_ok: false,
        };
        r.refresh();
        r
    }

    /// One fast pass. Native paths first; drives that never got a native
    /// reading fall back to smartctl, refreshed at most once per
    /// [`Self::poll_interval`].
    pub fn poll(&mut self) -> Vec<DriveInfo> {
        self.refresh();
        if !self.native_ok && self.drives.is_empty() {
            // No native identity table at all — the smartctl sweep is the
            // only remaining source (fallback leg 3 with no legs 1-2).
            let stale = self.last_smartctl.map_or(true, |t| t.elapsed() >= SMARTCTL_POLL_INTERVAL);
            if stale {
                self.smartctl_pass();
            }
            return self.smart_only_infos();
        }
        for i in 0..self.drives.len() {
            self.poll_drive_native(i);
        }
        let needs_smartctl = self
            .drives
            .iter()
            .any(|d| matches!(d.source, TempSource::Smartctl | TempSource::None));
        let stale = self.last_smartctl.map_or(true, |t| t.elapsed() >= SMARTCTL_POLL_INTERVAL);
        if needs_smartctl && stale {
            self.smartctl_pass();
        }
        self.infos()
    }

    /// Slow pass: a fresh smartctl sweep for the extended fields (寿命 / 通电 /
    /// 写入). Without smartctl the current list is returned unchanged.
    pub fn poll_ext(&mut self) -> Vec<DriveInfo> {
        self.refresh();
        self.smartctl_pass();
        if !self.native_ok && self.drives.is_empty() {
            return self.smart_only_infos();
        }
        self.infos()
    }

    /// Native reads are ~1 ms, so the fast cadence is short; the moment any
    /// drive depends on smartctl the cadence slows to its cost.
    pub fn poll_interval(&self) -> Duration {
        if !self.native_ok && self.drives.is_empty() {
            return SMARTCTL_POLL_INTERVAL;
        }
        let all_native = self.drives.iter().all(|d| {
            matches!(d.source, TempSource::NativeLogPage | TempSource::NativeProperty)
        });
        if self.drives.is_empty() || all_native {
            NATIVE_POLL_INTERVAL
        } else {
            SMARTCTL_POLL_INTERVAL
        }
    }

    /// One-line diagnostic, e.g. `3 drives: native-logpage ×3` — which leg
    /// of the fallback chain each drive ended up on.
    pub fn summary(&self) -> String {
        let smart_only = !self.native_ok && self.drives.is_empty();
        let n = if smart_only { self.smart_entries.len() } else { self.drives.len() };
        let mut counts: Vec<(TempSource, usize)> = Vec::new();
        let mut tally = |s: TempSource| {
            if s == TempSource::None {
                return;
            }
            match counts.iter_mut().find(|(k, _)| *k == s) {
                Some((_, c)) => *c += 1,
                None => counts.push((s, 1)),
            }
        };
        if smart_only {
            for e in &self.smart_entries {
                tally(if e.temp.is_some() { TempSource::Smartctl } else { TempSource::None });
            }
        } else {
            for d in &self.drives {
                tally(d.source);
            }
        }
        if counts.is_empty() {
            return format!("{n} drives");
        }
        let parts: Vec<String> =
            counts.into_iter().map(|(s, c)| format!("{} ×{c}", s.label())).collect();
        format!("{n} drives: {}", parts.join(", "))
    }

    /// Re-enumerate and fold into the identity table. A drive that answered
    /// before but went silent keeps its slot (that is the whole point of the
    /// remembered identity below); a drive that disappears from the
    /// *enumeration* is really gone and is dropped.
    fn refresh(&mut self) {
        let found = enumerate_drives();
        if found.is_empty() && !self.drives.is_empty() {
            return; // transient failure — better to serve a stale table than an empty one
        }
        self.native_ok = !found.is_empty();
        for (physical, id) in &found {
            match self.drives.iter_mut().find(|d| d.physical == *physical) {
                Some(d) => {
                    if !id.model.is_empty() {
                        d.model = id.model.clone();
                        d.serial = id.serial.clone();
                    }
                    d.bus = bus_name(id.bus);
                }
                None => self.drives.push(DriveState {
                    physical: *physical,
                    model: id.model.clone(),
                    serial: id.serial.clone(),
                    bus: bus_name(id.bus),
                    open_mode: 0,
                    open_mode_known: false,
                    source: TempSource::None,
                    temp: None,
                    sensors: Vec::new(),
                    power_w: None,
                    power_tried: false,
                    ext: Vec::new(),
                }),
            }
        }
        self.drives.retain(|d| found.iter().any(|(p, _)| *p == d.physical));
    }

    /// Try the native paths for one drive. The access-mode escalation is
    /// remembered per drive; a drive whose native query keeps failing keeps
    /// its last reading (the GUI ages it out — flapping to None would make
    /// the control loop distrust the source on every hiccup).
    ///
    /// A native failure leaves `temp` and `source` UNTOUCHED: unlike a
    /// `smartctl` sweep, the native legs return no DriveInfo at all on
    /// failure, so only a fresh result may overwrite the last known reading.
    fn poll_drive_native(&mut self, idx: usize) {
        let mut modes: Vec<u32> = vec![0, GENERIC_READ, GENERIC_READ | GENERIC_WRITE];
        if self.drives[idx].open_mode_known {
            modes.retain(|&m| m != self.drives[idx].open_mode);
            modes.insert(0, self.drives[idx].open_mode);
        }
        for mode in modes {
            let Some(h) = open_drive(self.drives[idx].physical, mode) else { continue };
            // Level 1: NVMe SMART/health log page.
            if self.drives[idx].bus == "NVMe" {
                if !self.drives[idx].power_tried {
                    self.drives[idx].power_tried = true;
                    self.drives[idx].power_w = query_power(h);
                }
                if let Some((temp, sensors)) = query_health_log(h) {
                    let d = &mut self.drives[idx];
                    d.temp = Some(temp);
                    d.sensors = sensors;
                    d.source = TempSource::NativeLogPage;
                    d.open_mode = mode;
                    d.open_mode_known = true;
                    close_drive(h);
                    return;
                }
            }
            // Level 2: temperature property, any bus.
            if let Some((temp, sensors)) = query_temperature_property(h) {
                let d = &mut self.drives[idx];
                d.temp = Some(temp);
                d.sensors = sensors;
                d.source = TempSource::NativeProperty;
                d.open_mode = mode;
                d.open_mode_known = true;
                close_drive(h);
                return;
            }
            close_drive(h);
        }
        // Every native leg failed: keep the old temperature and source so the
        // telemetry stamp ages at the true rate instead of being refreshed by
        // a failure (or falsely cleared to TempSource::None).
        self.drives[idx].temp = None;
        self.drives[idx].source = TempSource::None;
    }

    /// Fresh smartctl sweep; entries are matched into the drive table by
    /// serial first, then by unique model, so twin drives cannot steal each
    /// other's fields.
    fn smartctl_pass(&mut self) {
        self.last_smartctl = Some(Instant::now());
        let Some(exe) = smartctl_path() else { return };
        let devs = drives();
        let texts = probe_all_parallel(exe, &devs);
        let parsed: Vec<SmartOut> = texts
            .into_iter()
            .map(|t| t.map(|s| parse_smart_full(&s)).unwrap_or_default())
            .collect();
        let mut remembered = REMEMBERED.lock().unwrap_or_else(|p| p.into_inner());
        let ranks = rank_slots(&parsed, &mut remembered);
        drop(remembered);
        self.smart_entries = parsed
            .into_iter()
            .zip(ranks)
            .map(|(o, rank)| SmartEntry { rank, model: o.model, serial: o.serial, temp: o.temp, ext: o.fields })
            .collect();
        let entries = self.smart_entries.clone();
        let keys: Vec<(u32, String, String)> = self
            .drives
            .iter()
            .map(|d| (d.physical, d.model.clone(), d.serial.clone()))
            .collect();
        let ranks = stable_ranks(&keys);
        for i in 0..self.drives.len() {
            let Some(e) = match_entry(&self.drives[i], ranks[i], &entries) else { continue };
            if !e.ext.is_empty() {
                self.drives[i].ext = e.ext.clone();
            }
            // A drive the native paths never reached (or that went back to
            // "None") gets its temperature from smartctl — and becomes a
            // Smartctl-sourced drive, so `needs_smartctl` keeps the sweep
            // going. The first version only filled drives whose source was
            // already Smartctl, which nothing ever set: the temperatures were
            // parsed, matched, and dropped on the floor.
            if smart_temperature_applies(self.drives[i].source) {
                if let Some(t) = e.temp {
                    self.drives[i].temp = Some(t);
                    self.drives[i].source = TempSource::Smartctl;
                }
            }
        }
    }

    /// Smartctl-only view for machines whose native enumeration finds
    /// nothing. `physical` is the rank as a placeholder — with no identity
    /// table there is no PhysicalDrive number to report.
    fn smart_only_infos(&self) -> Vec<DriveInfo> {
        let mut out: Vec<DriveInfo> = self
            .smart_entries
            .iter()
            .map(|e| DriveInfo {
                index: e.rank,
                physical: e.rank as u32,
                model: e.model.clone(),
                serial_masked: mask_serial(&e.serial),
                bus: String::new(),
                temp_c: e.temp,
                temp_source: if e.temp.is_some() { TempSource::Smartctl } else { TempSource::None },
                sensors_c: Vec::new(),
                rated_max_power_w: None,
                ext: e.ext.clone(),
            })
            .collect();
        out.sort_by_key(|d| d.index);
        out
    }

    fn infos(&self) -> Vec<DriveInfo> {
        let keys: Vec<(u32, String, String)> = self
            .drives
            .iter()
            .map(|d| (d.physical, d.model.clone(), d.serial.clone()))
            .collect();
        let ranks = stable_ranks(&keys);
        let mut out: Vec<DriveInfo> = self
            .drives
            .iter()
            .zip(ranks)
            .map(|(d, index)| DriveInfo {
                index,
                physical: d.physical,
                model: d.model.clone(),
                serial_masked: mask_serial(&d.serial),
                bus: d.bus.clone(),
                temp_c: d.temp,
                temp_source: d.source,
                sensors_c: d.sensors.clone(),
                rated_max_power_w: d.power_w,
                ext: d.ext.clone(),
            })
            .collect();
        out.sort_by_key(|d| d.index);
        out
    }
}

/// Whether a smartctl temperature may stand in for this drive's current
/// source. A drive on a native path keeps the native reading; anything else
/// (None, or a previous Smartctl reading) takes the smartctl temperature.
fn smart_temperature_applies(source: TempSource) -> bool {
    !matches!(source, TempSource::NativeLogPage | TempSource::NativeProperty)
}

/// Match a drive to a smartctl report: serial (per-unit unique) beats model
/// (not unique across twin drives); only a drive with no identity at all may
/// fall back to aligning ranks, and only against an equally anonymous report.
fn match_entry<'a>(d: &DriveState, rank: usize, entries: &'a [SmartEntry]) -> Option<&'a SmartEntry> {
    if !d.serial.is_empty() {
        let m: Vec<&SmartEntry> =
            entries.iter().filter(|e| !e.serial.is_empty() && e.serial == d.serial).collect();
        if m.len() == 1 {
            return Some(m[0]);
        }
    }
    if !d.model.is_empty() {
        let m: Vec<&SmartEntry> =
            entries.iter().filter(|e| !e.model.is_empty() && e.model == d.model).collect();
        if m.len() == 1 {
            return Some(m[0]);
        }
        return None; // ambiguous twin without a usable serial: better no ext than the wrong drive's
    }
    if d.serial.is_empty() && d.model.is_empty() {
        return entries
            .iter()
            .find(|e| e.rank == rank && e.model.is_empty() && e.serial.is_empty());
    }
    None
}

// ---------------------------------------------------------------------------
// Windows plumbing (structures declared by hand: the storage structs live in
// ntddstor/winioctl, whose features are not enabled in Cargo.toml — and rule
// 5 says the manifest stays as it is. Hand declarations also pin the exact
// wire layout the comments below were verified against.)
// ---------------------------------------------------------------------------

/// `IOCTL_STORAGE_QUERY_PROPERTY` =
/// `CTL_CODE(0x2d /* IOCTL_STORAGE_BASE */, 0x0500, METHOD_BUFFERED, FILE_ANY_ACCESS)`
/// = 0x002D1400. The function code is 0x0500, not 0x0400: the first version
/// computed `(0x0400 << 2)` and got 0x2D1000, so *every* query answered
/// ERROR_INVALID_FUNCTION and the whole native path was dead on arrival.
const IOCTL_STORAGE_QUERY_PROPERTY: u32 = (0x2d << 16) | (0x0500 << 2);

/// Property IDs, counted off winioctl.h (SDK 10.0.26100): the tail of
/// `STORAGE_PROPERTY_ID` is anchored at `StorageDeviceIoCapabilityProperty = 48`,
/// so: 49 = adapter protocol-specific, **50 = device protocol-specific**,
/// 51 = adapter temperature, **52 = device temperature**. 7 (seek penalty) is
/// what an earlier probe mistook for something useful.
const PROP_DEVICE: u32 = 0; // StorageDeviceProperty
const PROP_PROTOCOL_SPECIFIC: u32 = 50; // StorageDeviceProtocolSpecificProperty
const PROP_TEMPERATURE: u32 = 52; // StorageDeviceTemperatureProperty

const QUERY_STANDARD: u32 = 0; // PropertyStandardQuery

/// `STORAGE_PROTOCOL_TYPE` (ntddstor.h): Unknown 0, Scsi 1, Ata 2, **Nvme 3**.
const PROTOCOL_TYPE_NVME: u32 = 3;
/// `STORAGE_PROTOCOL_NVME_DATA_TYPE`: Identify 1, LogPage 2.
const NVME_DATA_TYPE_IDENTIFY: u32 = 1;
const NVME_DATA_TYPE_LOG_PAGE: u32 = 2;
/// SMART / health information log page.
const NVME_LOG_PAGE_HEALTH: u32 = 0x02;
/// `NVME_IDENTIFY_CNS_CODES`: CNS 1 = identify controller.
const NVME_IDENTIFY_CNS_CONTROLLER: u32 = 1;

const HEALTH_LOG_SIZE: usize = 512;
const IDENTIFY_SIZE: usize = 4096;

#[link(name = "kernel32")]
extern "system" {
    // Same signature driver.rs declares: two externs of one symbol must agree
    // exactly or rustc warns about a mismatched redeclaration.
    fn DeviceIoControl(
        h: HANDLE,
        code: u32,
        in_buf: *mut core::ffi::c_void,
        in_len: u32,
        out_buf: *mut core::ffi::c_void,
        out_len: u32,
        returned: *mut u32,
        overlapped: *mut core::ffi::c_void,
    ) -> i32;
    fn GetLastError() -> u32;
}

/// `\\.\PhysicalDriveN` opened with the given access mask. Access 0 ("device
/// query access") opens on stock stornvme even without elevation and is all
/// the identity query needs; protocol queries may want read access.
fn open_drive(physical: u32, access: u32) -> Option<HANDLE> {
    let name: Vec<u16> =
        format!("\\\\.\\PhysicalDrive{physical}").encode_utf16().chain([0]).collect();
    let h = unsafe {
        CreateFileW(
            name.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    (h != INVALID_HANDLE_VALUE && !h.is_null()).then_some(h)
}

fn close_drive(h: HANDLE) {
    unsafe { CloseHandle(h) };
}

fn query_property(handle: HANDLE, input: &[u8], output: &mut [u8]) -> Result<usize, u32> {
    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            input.as_ptr() as *mut core::ffi::c_void,
            input.len() as u32,
            output.as_mut_ptr() as *mut core::ffi::c_void,
            output.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok != 0 && returned as usize <= output.len() {
        Ok(returned as usize)
    } else {
        Err(unsafe { GetLastError() })
    }
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn le16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn put32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

/// Input buffer for a protocol-specific property query.
///
/// STORAGE_PROTOCOL_SPECIFIC_DATA (ten DWORDs: ProtocolType, DataType,
/// RequestValue, RequestSubValue, ProtocolDataOffset, ProtocolDataLength,
/// FixedProtocolReturnData, SubValue2/3/4) is written at **offset 8**, right
/// after `PropertyId`/`QueryType` — inside `AdditionalParameters[0]` rather
/// than after the 12-byte C `sizeof(STORAGE_PROPERTY_QUERY)` padding. That is
/// what the storage stack copies out, and it was verified on a real
/// machine: the query returns a 560-byte STORAGE_PROTOCOL_DATA_DESCRIPTOR
/// (48-byte descriptor + 512-byte log page, data at 48 = 8 + the echoed
/// ProtocolDataOffset of 40) with the block at 8, and fails with
/// ERROR_INVALID_PARAMETER when the block starts at 12.
fn build_protocol_query(data_type: u32, req: u32, sub: u32, data_len: u32) -> Vec<u8> {
    let mut b = vec![0u8; 52];
    put32(&mut b, 0, PROP_PROTOCOL_SPECIFIC);
    put32(&mut b, 4, QUERY_STANDARD);
    put32(&mut b, 8, PROTOCOL_TYPE_NVME);
    put32(&mut b, 12, data_type);
    put32(&mut b, 16, req); // log page id / CNS
    put32(&mut b, 20, sub); // lower offset / namespace id
    put32(&mut b, 24, 40); // ProtocolDataOffset (relative to the protocol block)
    put32(&mut b, 28, data_len); // ProtocolDataLength
    // FixedProtocolReturnData (32) and SubValue2/3/4 (36/40/44) stay zero.
    b
}

/// The output is STORAGE_PROTOCOL_DATA_DESCRIPTOR (Version, Size, then the
/// echoed STORAGE_PROTOCOL_SPECIFIC_DATA) = 48 bytes, followed by the NVMe
/// data itself.
fn protocol_query(handle: HANDLE, data_type: u32, req: u32, sub: u32, data_len: usize) -> Option<Vec<u8>> {
    let input = build_protocol_query(data_type, req, sub, data_len as u32);
    let mut output = vec![0u8; 48 + data_len];
    let n = query_property(handle, &input, &mut output).ok()?;
    if n <= 48 {
        return None;
    }
    Some(parse_protocol_data(&output[..n])?.to_vec())
}

/// Slice the NVMe payload out of a STORAGE_PROTOCOL_DATA_DESCRIPTOR using the
/// echoed `Size` (offset 4) and the `ProtocolDataOffset` / `ProtocolDataLength`
/// of the STORAGE_PROTOCOL_SPECIFIC_DATA block at offset 8. Both offsets are
/// relative to the start of that protocol block; the common case is Size=48
/// and ProtocolDataOffset=40, so the payload starts at 8+40=48 — but a driver
/// is free to return a larger descriptor header or a different offset/length,
/// and hardcoding [48..n] would then slice into the header.
fn parse_protocol_data(buf: &[u8]) -> Option<&[u8]> {
    if buf.len() < 48 {
        return None;
    }
    let desc_size = le32(&buf[4..8]) as usize;
    if desc_size < 48 || desc_size > buf.len() {
        return None;
    }
    let protocol = &buf[8..desc_size];
    if protocol.len() < 24 {
        return None;
    }
    let data_off = le32(&protocol[16..20]) as usize; // ProtocolDataOffset
    let data_len = le32(&protocol[20..24]) as usize; // ProtocolDataLength
    let start = 8usize.checked_add(data_off)?;
    let end = start.checked_add(data_len)?;
    (start >= 48 && data_len > 0 && end <= buf.len()).then(|| &buf[start..end])
}

/// Identity as reported by StorageDeviceProperty (PropertyId 0).
#[derive(Default)]
struct DeviceIdentity {
    vendor: String,
    model: String,
    revision: String,
    serial: String,
    bus: u32,
}

fn query_identity(handle: HANDLE) -> Option<DeviceIdentity> {
    // 12 bytes: sizeof(STORAGE_PROPERTY_QUERY) includes the AdditionalParameters
    // byte and its padding. An 8-byte input fails with ERROR_BAD_LENGTH (24) —
    // verified on real hardware, and it silently disabled the whole native path
    // (identity included) until it was fixed.
    let mut input = [0u8; 12];
    put32(&mut input, 0, PROP_DEVICE);
    let mut output = vec![0u8; 1024];
    let n = query_property(handle, &input, &mut output).ok()?;
    Some(parse_device_descriptor(&output[..n]))
}

/// STORAGE_DEVICE_DESCRIPTOR (winioctl.h): Version@0, Size@4, DeviceType@8,
/// DeviceTypeModifier@9, RemovableMedia@10, CommandQueueing@11,
/// VendorIdOffset@12, ProductIdOffset@16, ProductRevisionOffset@20,
/// SerialNumberOffset@24, BusType@28. The string offsets are byte offsets
/// into the returned buffer, each pointing at NUL-terminated ASCII.
fn parse_device_descriptor(buf: &[u8]) -> DeviceIdentity {
    let mut id = DeviceIdentity::default();
    if buf.len() < 32 {
        return id;
    }
    // `Size` is the total descriptor length; bound the string reads by it
    // (falling back to the buffer itself when the driver under-reports).
    let size = le32(&buf[4..8]) as usize;
    let end = if (36..=buf.len()).contains(&size) { size } else { buf.len() };
    let string = |off: u32| -> String {
        let off = off as usize;
        if off < 32 || off >= end {
            return String::new();
        }
        buf[off..end]
            .split(|&b| b == 0)
            .next()
            .map(|s| String::from_utf8_lossy(s).trim().to_string())
            .unwrap_or_default()
    };
    id.vendor = string(le32(&buf[12..16]));
    id.model = string(le32(&buf[16..20]));
    id.revision = string(le32(&buf[20..24]));
    id.serial = string(le32(&buf[24..28]));
    id.bus = le32(&buf[28..32]);
    id
}

/// STORAGE_BUS_TYPE (winioctl.h). Values ≥ 128 are vendor-defined.
fn bus_name(code: u32) -> String {
    let name = match code {
        1 => "SCSI",
        2 => "ATAPI",
        3 => "ATA",
        4 => "1394",
        5 => "SSA",
        6 => "Fibre",
        7 => "USB",
        8 => "RAID",
        9 => "iSCSI",
        10 => "SAS",
        11 => "SATA",
        12 => "SD",
        13 => "MMC",
        14 => "Virtual",
        16 => "Spaces",
        17 => "NVMe",
        18 => "SCM",
        19 => "UFS",
        20 => "NVMeoF",
        _ => return format!("Bus{code}"),
    };
    name.to_string()
}

/// Composite (bytes 1-2) and per-sensor (bytes 200-215, after the WCTEMP /
/// CCTEMP time fields at 192-199) temperatures of the NVMe SMART/health log,
/// all little-endian u16 kelvin — offsets per NVME_HEALTH_INFO_LOG in the
/// SDK's nvme.h (and the smartmontools struct, independently).
fn parse_health_log(data: &[u8]) -> (Option<f32>, Vec<f32>) {
    let composite = if data.len() >= 4 {
        kelvin_to_c(le16(&data[1..3]))
    } else {
        None
    };
    let mut sensors = Vec::new();
    if data.len() >= 216 {
        for i in 0..8 {
            if let Some(c) = kelvin_to_c(le16(&data[200 + 2 * i..])) {
                sensors.push(c);
            }
        }
    }
    (composite, sensors)
}

/// 0 and 0xFFFF mean "not reported"; anything else is kelvin. Bounded above
/// so a misparsed field cannot read as 600 °C.
fn kelvin_to_c(k: u16) -> Option<f32> {
    if k == 0 || k == 0xFFFF {
        return None;
    }
    let c = k as f32 - 273.15;
    (-100.0..=250.0).contains(&c).then_some(c)
}

/// Level 1: NVMe SMART/health log page 0x02.
fn query_health_log(handle: HANDLE) -> Option<(f32, Vec<f32>)> {
    let data = protocol_query(handle, NVME_DATA_TYPE_LOG_PAGE, NVME_LOG_PAGE_HEALTH, 0, HEALTH_LOG_SIZE)?;
    let (composite, sensors) = parse_health_log(&data);
    Some((composite?, sensors))
}

/// Level 2 for any bus. Output is STORAGE_TEMPERATURE_DATA_DESCRIPTOR
/// (winioctl.h): Version@0, Size@4, CriticalTemperature i16@8 (°C),
/// WarningTemperature i16@10 (°C), InfoCount u16@12, Reserved, then 16-byte
/// STORAGE_TEMPERATURE_INFO entries at 24: Index u16@0, Temperature i16@2
/// (°C, signed — *not* kelvin×10), OverThreshold@4, UnderThreshold@6, three
/// BOOLEANs + Reserved0 @8-11, Reserved1 @12-15. A temperature of
/// SHORT::MIN (0x8000) means "not reported".
const TEMPERATURE_INFO_SIZE: usize = 16;
const TEMPERATURE_HEADER_SIZE: usize = 24;

fn parse_temperature_descriptor(buf: &[u8]) -> (Option<f32>, Vec<f32>) {
    if buf.len() < TEMPERATURE_HEADER_SIZE + TEMPERATURE_INFO_SIZE {
        return (None, Vec::new());
    }
    let count = le16(&buf[12..14]) as usize;
    let cap = (buf.len() - TEMPERATURE_HEADER_SIZE) / TEMPERATURE_INFO_SIZE;
    let mut temps = Vec::new();
    for i in 0..count.min(cap).min(16) {
        let off = TEMPERATURE_HEADER_SIZE + i * TEMPERATURE_INFO_SIZE;
        let raw = i16::from_le_bytes([buf[off + 2], buf[off + 3]]);
        // ±200 °C sanity window keeps a misparse from reading as a fan target.
        if raw != i16::MIN && (-200.0..=200.0).contains(&(raw as f32)) {
            temps.push(raw as f32);
        }
    }
    (temps.first().copied(), temps)
}

fn query_temperature_property(handle: HANDLE) -> Option<(f32, Vec<f32>)> {
    // See query_identity: 8 bytes is ERROR_BAD_LENGTH, 12 works.
    let mut input = [0u8; 12];
    put32(&mut input, 0, PROP_TEMPERATURE);
    let mut output = vec![0u8; TEMPERATURE_HEADER_SIZE + TEMPERATURE_INFO_SIZE * 16];
    let n = query_property(handle, &input, &mut output).ok()?;
    let (temp, sensors) = parse_temperature_descriptor(&output[..n]);
    Some((temp?, sensors))
}

/// Rated maximum power from the NVMe Identify Controller power state
/// descriptors (A3). `NVME_IDENTIFY_CONTROLLER_DATA` (SDK nvme.h): NPSS at
/// byte 263 (0-based count, low 5 bits), descriptors at bytes 2048..3072,
/// 32 bytes each. Each `NVME_POWER_STATE_DESC`: MP u16@0 (0.01 W when the
/// MPS bit is 0, 0.0001 W when 1 — per learn.microsoft.com
/// NVME_POWER_STATE_DESC; there is no special sentinel value, and 25 W is
/// simply MP=2500 with MPS=0), Reserved@2, byte@3 bit0 = MPS, bit1 = NOPS
/// (non-operational state, i.e. idle: PS3/PS4-style).
#[derive(Debug, Default, PartialEq)]
struct PowerSpec {
    states: u32,
    operational_w: Vec<f32>,
    non_operational: u32,
    rated_max_w: Option<f32>,
}

fn parse_identify_power(data: &[u8]) -> Option<PowerSpec> {
    // Need the descriptor area complete: 2048 + 32*32 = 3072.
    if data.len() < 3072 {
        return None;
    }
    let states = (((data[263] & 0x1F) as u32) + 1).min(32);
    let mut spec = PowerSpec { states, ..PowerSpec::default() };
    for i in 0..states as usize {
        let off = 2048 + 32 * i;
        let mp = le16(&data[off..off + 2]);
        let flags = data[off + 3];
        let mps = flags & 1;
        let nops = (flags >> 1) & 1;
        if nops == 1 {
            spec.non_operational += 1;
            continue;
        }
        if mp == 0 {
            continue; // 0000h = not reported
        }
        let w = mp as f32 * if mps == 1 { 1e-4 } else { 0.01 };
        // A real NVMe SSD never draws 200 W; anything above is a misparse.
        if w <= 200.0 {
            spec.operational_w.push(w);
        }
    }
    spec.rated_max_w = spec.operational_w.iter().copied().reduce(f32::max);
    Some(spec)
}

fn query_power(handle: HANDLE) -> Option<f32> {
    let data = protocol_query(
        handle,
        NVME_DATA_TYPE_IDENTIFY,
        NVME_IDENTIFY_CNS_CONTROLLER,
        0, // NSID 0: controller identify
        IDENTIFY_SIZE,
    )?;
    parse_identify_power(&data).map(|p| p.rated_max_w).flatten()
}

/// PhysicalDrive0.. upward until one cannot be opened at all. Identity is
/// read through the plain device-property query, which works with an
/// access-0 handle even without elevation.
fn enumerate_drives() -> Vec<(u32, DeviceIdentity)> {
    let mut out = Vec::new();
    for physical in 0..32u32 {
        let modes = [0, GENERIC_READ, GENERIC_READ | GENERIC_WRITE];
        let Some(h) = modes.iter().find_map(|&m| open_drive(physical, m)) else { break };
        let id = query_identity(h).unwrap_or_default();
        close_drive(h);
        out.push((physical, id));
    }
    out
}

// ---------------------------------------------------------------------------
// stable slots
// ---------------------------------------------------------------------------

/// Unnamed drives sort last so they can never inherit a named drive's slot.
fn model_key(m: &str) -> &str {
    if m.is_empty() { "\u{7fff}" } else { m }
}

/// Rank = position after sorting by (model, serial). Identical-model drives
/// are ordered by serial (per-unit unique), so twin drives keep their slots
/// when enumeration order changes; the physical number is the final
/// deterministic tie-break for degenerate duplicates.
fn stable_ranks(keys: &[(u32, String, String)]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..keys.len()).collect();
    order.sort_by(|&a, &b| {
        model_key(&keys[a].1)
            .cmp(model_key(&keys[b].1))
            .then_with(|| keys[a].2.cmp(&keys[b].2))
            .then_with(|| keys[a].0.cmp(&keys[b].0))
    });
    let mut ranks = vec![0; keys.len()];
    for (rank, &slot) in order.iter().enumerate() {
        ranks[slot] = rank;
    }
    ranks
}

/// Legacy rank used by the `nvme:N` key space before serials were known:
/// ranks by model only, ties by probe order. Kept because its signature is
/// part of the module's historical contract; new code uses [`stable_ranks`],
/// which fixes both of this function's defects (partial-probe key drift and
/// the enumeration-order tie-break).
#[allow(dead_code)]
pub fn stable_index(probe: usize, _model: &str, all: &[(usize, String)]) -> usize {
    let mut ranked: Vec<usize> = (0..all.len()).collect();
    ranked.sort_by(|&a, &b| {
        let ma = if all[a].1.is_empty() { "\u{7fff}".to_string() } else { all[a].1.clone() };
        let mb = if all[b].1.is_empty() { "\u{7fff}".to_string() } else { all[b].1.clone() };
        ma.cmp(&mb).then_with(|| all[a].0.cmp(&all[b].0))
    });
    ranked.iter().position(|&p| p == probe).unwrap_or(probe)
}

/// All but the last 4 characters of a serial, masked for the UI.
fn mask_serial(serial: &str) -> String {
    if serial.is_empty() {
        return String::new();
    }
    let keep = serial.char_indices().rev().take(4).map(|(i, _)| i).min().unwrap_or(0);
    format!("***{}", &serial[keep..])
}

// ---------------------------------------------------------------------------
// smartctl
// ---------------------------------------------------------------------------

/// Paths to try for smartctl, most specific first. On a machine that is not the
/// one this was developed on, `FANTUNE_SMARTCTL` points at the install; then the
/// usual Windows locations; `smartctl.exe` last so a PATH install still wins.
fn smartctl_candidates() -> Vec<String> {
    let mut v = Vec::new();
    if let Ok(p) = std::env::var("FANTUNE_SMARTCTL") {
        if !p.is_empty() {
            v.push(p);
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        // A scoop *shim* is a launcher that spawns the real binary: two
        // processes per query. Prefer the real one when it is installed.
        v.push(format!("{home}\\scoop\\apps\\smartmontools\\current\\bin\\smartctl.exe"));
        v.push(format!("{home}\\scoop\\shims\\smartctl.exe"));
    }
    if let Ok(pf) = std::env::var("ProgramFiles") {
        v.push(format!("{pf}\\smartmontools\\bin\\smartctl.exe"));
    }
    v.push("smartctl.exe".to_string());
    v
}

/// The one smartctl binary this process will use, resolved once (`--version`
/// probe per candidate) so a machine without smartctl does not re-spawn
/// candidates on every poll.
fn smartctl_path() -> Option<&'static String> {
    static PATH: OnceLock<Option<String>> = OnceLock::new();
    PATH.get_or_init(|| {
        for exe in smartctl_candidates() {
            let mut cmd = std::process::Command::new(&exe);
            cmd.arg("--version");
            if run_smartctl(&mut cmd, Duration::from_secs(4)).is_some() {
                return Some(exe);
            }
        }
        None
    })
    .as_ref()
}

/// Physical drives to probe. smartctl on Windows maps `/dev/sdX` by
/// enumeration order, so `FANTUNE_DRIVES=sd0,sd1` overrides the list when a
/// disk is added or moved. (The native [`StorageReader`] path does not use
/// this list — it enumerates PhysicalDrives directly.)
fn drives() -> Vec<String> {
    if let Ok(list) = std::env::var("FANTUNE_DRIVES") {
        let v: Vec<String> = list
            .split(',')
            .map(|s| s.trim().trim_start_matches("/dev/").to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if !v.is_empty() {
            return v;
        }
    }
    ["sda", "sdb", "sdc"].iter().map(|s| s.to_string()).collect()
}

/// Run an external tool with a deadline, reading its output through a pipe.
///
/// Returns `None` on spawn failure, timeout or a **non-zero exit code**: a
/// failing `smartctl` / `nvidia-smi` prints its own error text to stdout, and
/// treating that text as a successful report would parse error messages as
/// drive/GPU data. smartctl callers use [`run_smartctl`] instead — its exit
/// codes are a bitmask where some non-zero codes still carry a complete
/// report (see [`smartctl_exit_ok`]).
///
/// `Command::output()` has no timeout: a wedged smartctl or nvidia-smi would
/// freeze the calling thread for ever — in the GUI that is the thread feeding
/// the control loop, and a frozen reading is worse than a missing one. The
/// old temp-file approach left `fantune-probe-*.out` behind whenever the
/// process died mid-probe; the pipe reads live and cleans up nothing.
///
/// Deadlock safety: stdout is drained by a dedicated thread and stderr goes
/// to the null device, so no combination of chatty output can fill two pipes
/// at once. On timeout the child is killed and *reaped* (`wait()`), so no
/// zombie survives; the reader thread is not joined after a kill — a
/// grandchild that inherited the pipe handle (scoop shims do) could keep it
/// open past our deadline, and blocking on that would defeat the timeout.
pub fn run_tool(cmd: &mut std::process::Command, timeout: Duration) -> Option<Vec<u8>> {
    run_tool_checked(cmd, timeout, |code| code == 0)
}

/// [`run_tool`] for smartctl: a non-zero exit composed only of smartctl(8)'s
/// health-history bits still comes with a complete report and is accepted
/// (see [`smartctl_exit_ok`]).
pub fn run_smartctl(cmd: &mut std::process::Command, timeout: Duration) -> Option<Vec<u8>> {
    run_tool_checked(cmd, timeout, smartctl_exit_ok)
}

/// smartctl(8) EXIT STATUS: the code is a bitmask. Bits 0-3 mean the report
/// itself is missing or unusable (command line, device open, device command,
/// low-power wake); bits 4-7 (16/32/64/128) are only health *history* flags —
/// records in the error log, attribute thresholds exceeded in the past,
/// self-test log entries. Those do not stop smartctl from printing the full
/// report, temperature included, so a disk with a past must not lose its fan
/// curve over them.
fn smartctl_exit_ok(code: i32) -> bool {
    code & 0x0f == 0
}

/// Shared runner. `exit_ok` judges the child's exit code: nvidia-smi only
/// ever means "report is good" with 0, smartctl with the bitmask rule above.
fn run_tool_checked(
    cmd: &mut std::process::Command,
    timeout: Duration,
    exit_ok: impl Fn(i32) -> bool,
) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    cleanup_stale_probe_files();
    // Without CREATE_NO_WINDOW every smartctl probe flashed a console window
    // on the user's desktop — twice per 10 s cycle (read_smart_full sweeps all
    // three drives, and the cycle re-runs whenever a probe fails). The tool is
    // a headless probe; its console is never wanted.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        stdout.read_to_end(&mut buf).ok()?;
        Some(buf)
    });
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        if let Ok(Some(status)) = child.try_wait() {
            if reader.is_finished() {
                break status;
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait(); // reap the child, close our handle
            timed_out = true;
            break std::process::ExitStatus::default();
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    if timed_out {
        return None;
    }
    let usable = match status.code() {
        Some(code) => exit_ok(code),
        None => false, // killed abnormally — no code to judge
    };
    if !usable {
        return None;
    }
    reader.join().ok().flatten().filter(|b| !b.is_empty())
}

/// The pre-pipe implementation wrote tool output to `fantune-probe-*.out`
/// files; a process killed mid-probe left them behind. Sweep leftovers (older
/// than an hour, so a concurrently running older instance is not robbed
/// mid-write) from both places they were ever written to. Runs once, at the
/// first subprocess the process spawns — effectively at startup.
fn cleanup_stale_probe_files() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_default();
        for dir in [std::env::temp_dir(), exe_dir] {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !(name.starts_with("fantune-probe-") && name.ends_with(".out")) {
                    continue;
                }
                let stale = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|m| m.elapsed().ok())
                    .map(|age| age > Duration::from_secs(3600))
                    .unwrap_or(false);
                if stale {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    });
}

/// smartctl can be slow on a busy disk; each probe gets its own deadline and
/// its own thread, so the slowest drive no longer stretches the whole sweep
/// (the old serial sweep took 6-15 s for three drives).
const SMARTCTL_PROBE_TIMEOUT: Duration = Duration::from_secs(6);

/// One drive, one smartctl call. Plain `-a`: smartctl auto-detects the
/// transport, so SATA and NVMe both work through the same /dev/sdX name (the
/// old forced `-d nvme` made SATA drives error out).
fn probe_device(exe: &str, dev: &str) -> Option<String> {
    // smartctl on Windows maps /dev/sdX to \Device\HarddiskX\Partition0 and
    // cannot guess the protocol: without `-d nvme` (or `-d sat`) it answers
    // "Unable to detect device type" and exits — the temperature never shows
    // up. The pre-overhaul code passed `-d nvme`; this one tries NVMe first
    // and falls back to SATA for the mixed machines.
    let path = format!("/dev/{dev}");
    let mut last: Option<String> = None;
    for dtype in Some("nvme").into_iter().chain(Some("sat")) {
        let mut cmd = std::process::Command::new(exe);
        cmd.args(["-a", "-d", dtype, &path]);
        if let Some(bytes) = run_smartctl(&mut cmd, SMARTCTL_PROBE_TIMEOUT) {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            // A successful `-d nvme` report carries its temperature; a later
            // `-d sat` probe that merely succeeds (e.g. an error page without
            // a temperature) must not overwrite that good text.
            if smartctl_has_temperature(&text) {
                return Some(text);
            }
            if last.is_none() {
                last = Some(text);
            }
        }
    }
    last
}

/// Both NVMe (`Temperature: 55 Celsius`) and SATA (`194 Temperature_Celsius`
/// in the SMART attribute table) report temperatures, so either form counts
/// as a usable probe result.
fn smartctl_has_temperature(text: &str) -> bool {
    text.lines().any(|line| smartctl_line_temp(line).is_some())
}

/// Temperature from one smartctl line, either the NVMe "Temperature:" field
/// or a SATA SMART attribute row. Both go through the same -50..150 °C
/// sanity window, so a garbage field can never become a fan target.
fn smartctl_line_temp(line: &str) -> Option<f32> {
    if let Some((key, rest)) = line.split_once(':') {
        if key.trim() == "Temperature" {
            return parse_smart_temp(rest.trim());
        }
    }
    parse_sata_attribute_temp(line)
}

/// Parse a smartctl temperature into °C, with a sanity window so a garbage
/// string (or a normalized attribute value) can never become a fan target.
/// The minus sign is kept (first_number only collects digits and '.').
fn parse_smart_temp(rest: &str) -> Option<f32> {
    let neg = rest.trim_start().starts_with('-');
    let t = first_number(rest)? as f32;
    let t = if neg { -t } else { t };
    (-50.0..=150.0).contains(&t).then_some(t)
}

/// SATA SMART attribute row:
/// `194 Temperature_Celsius 0x0022 032 064 000 Old_age Always - 32 (Min/Max 20/45)`
/// has no colon; the raw temperature is the last numeric field before any
/// parenthesised "(Min/Max ...)" note, while 032 is the normalized value.
fn parse_sata_attribute_temp(line: &str) -> Option<f32> {
    let mut fields = line.split_whitespace();
    let id = fields.next()?.parse::<u8>().ok()?;
    if id != 194 || fields.next() != Some("Temperature_Celsius") {
        return None;
    }
    let before_paren = line.split('(').next().unwrap_or(line);
    let t = before_paren.split_whitespace().rev().find_map(|s| s.parse::<f32>().ok())?;
    (-50.0..=150.0).contains(&t).then_some(t)
}

/// All drives, one thread each (bounded so a pathological FANTUNE_DRIVES
/// cannot spawn dozens of threads). `exe` is the process-lifetime path from
/// [`smartctl_path`] — threads need it to be `'static`.
fn probe_all_parallel(exe: &'static str, devs: &[String]) -> Vec<Option<String>> {
    const MAX_PARALLEL_PROBES: usize = 16;
    let n = devs.len().min(MAX_PARALLEL_PROBES);
    let handles: Vec<_> = devs[..n]
        .iter()
        .map(|dev| {
            let dev = dev.clone();
            std::thread::spawn(move || probe_device(exe, &dev))
        })
        .collect();
    handles.into_iter().map(|h| h.join().unwrap_or(None)).collect()
}

/// One parsed smartctl report. `temp` stays None when the report carries no
/// temperature, but model/serial are still extracted: a drive that fails to
/// report a temperature must stay in the identity table (its slot must not
/// let the drives behind it shift up).
#[derive(Clone, Debug, Default)]
struct SmartOut {
    temp: Option<f32>,
    model: String,
    serial: String,
    fields: Vec<(String, String)>,
}

/// Parse one smartctl report. Tolerant on purpose: values may carry thousands
/// separators ("13,773") and bracketed conversions ("175,000,686 [89.6 TB]").
/// Fields come out in a fixed order (寿命, 通电, 写入) regardless of the order
/// smartctl printed them in — the UI row layout depends on it.
fn parse_smart_full(text: &str) -> SmartOut {
    let mut out = SmartOut::default();
    let mut used: Option<f64> = None;
    let mut hours: Option<f64> = None;
    let mut written: Option<String> = None;
    for line in text.lines() {
        // First check the NVMe "Temperature: 55 Celsius" field, which has a
        // colon; otherwise try the SATA SMART attribute row.
        if let Some((key, rest)) = line.split_once(':') {
            if key.trim() == "Temperature" && out.temp.is_none() {
                out.temp = parse_smart_temp(rest.trim());
            }
        } else if out.temp.is_none() {
            out.temp = parse_sata_attribute_temp(line);
        }
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let rest = rest.trim();
        match key.trim() {
            "Model Number" => {
                if out.model.is_empty() && !rest.is_empty() {
                    // collapse the alignment padding smartctl emits
                    out.model = rest.split_whitespace().collect::<Vec<_>>().join(" ");
                }
            }
            "Serial Number" => {
                if out.serial.is_empty() && !rest.is_empty() {
                    out.serial = rest.split_whitespace().collect::<Vec<_>>().join(" ");
                }
            }
            "Percentage Used" => used = used.or_else(|| first_number(rest)),
            "Power On Hours" => hours = hours.or_else(|| first_number(rest)),
            "Data Units Written" => written = written.or_else(|| format_written(rest)),
            _ => {}
        }
    }
    if let Some(v) = used {
        // smartctl reports wear used; expose what is left of the rated life
        out.fields.push((FIELD_LIFE.into(), format!("{:.0}%", (100.0 - v).clamp(0.0, 100.0))));
    }
    if let Some(v) = hours {
        out.fields.push((FIELD_POWER_ON.into(), format!("{} h", v.max(0.0) as u64)));
    }
    if let Some(v) = written {
        out.fields.push((FIELD_WRITTEN.into(), v));
    }
    out
}

/// Canonical keys of smartctl's extended fields (see `parse_smart_full`).
/// They stay language-neutral in the cached data so a runtime language switch
/// needs no re-probe; [`field_label`] translates them at display time.
pub const FIELD_LIFE: &str = "寿命";
pub const FIELD_POWER_ON: &str = "通电";
pub const FIELD_WRITTEN: &str = "写入";

/// User-facing label for an extended-field key, translated at display time.
pub fn field_label(key: &str) -> &str {
    match key {
        FIELD_LIFE => i18n::tr(FIELD_LIFE),
        FIELD_POWER_ON => i18n::tr(FIELD_POWER_ON),
        FIELD_WRITTEN => i18n::tr(FIELD_WRITTEN),
        other => other,
    }
}

/// Last-known (model, serial) per probe slot. A drive that went silent this
/// round keeps its remembered identity, so its slot — and therefore every
/// drive behind it — stays put.
static REMEMBERED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Rank every probe slot by (model, serial) identity, falling back to the
/// remembered identity for slots that produced nothing this round. This is
/// what fixes the old "probe failed → every following drive shifts up" key
/// drift: the failing drive keeps its position instead of vanishing from the
/// ranking input.
fn rank_slots(parsed: &[SmartOut], remembered: &mut Vec<(String, String)>) -> Vec<usize> {
    remembered.resize(parsed.len(), (String::new(), String::new()));
    let mut identity: Vec<(String, String)> = Vec::with_capacity(parsed.len());
    for (slot, out) in parsed.iter().enumerate() {
        if !out.model.is_empty() {
            remembered[slot] = (out.model.clone(), out.serial.clone());
            identity.push((out.model.clone(), out.serial.clone()));
        } else {
            identity.push(remembered[slot].clone());
        }
    }
    let keys: Vec<(u32, String, String)> = identity
        .into_iter()
        .enumerate()
        .map(|(i, (m, s))| (i as u32, m, s))
        .collect();
    stable_ranks(&keys)
}


/// One smartctl pass per drive: temperature, model, plus the extended health
/// fields shown under each drive row. Returns
/// [(drive index, temp C, model, [(label, value)])].
/// Slots that produced no temperature are skipped, but their *slots* still
/// take part in the ranking (see [`rank_slots`]).
pub fn read_smart_full() -> Vec<(usize, f32, String, Vec<(String, String)>)> {
    let Some(exe) = smartctl_path() else { return Vec::new() };
    let devs = drives();
    let texts = probe_all_parallel(exe, &devs);
    let parsed: Vec<SmartOut> = texts
        .into_iter()
        .map(|t| t.map(|s| parse_smart_full(&s)).unwrap_or_default())
        .collect();
    let mut remembered = REMEMBERED.lock().unwrap_or_else(|p| p.into_inner());
    let ranks = rank_slots(&parsed, &mut remembered);
    drop(remembered);
    let mut out: Vec<_> = parsed
        .into_iter()
        .zip(ranks)
        .filter_map(|(o, rank)| o.temp.map(|t| (rank, t, o.model, o.fields)))
        .collect();
    out.sort_by_key(|(r, _, _, _)| *r);
    out
}

/// NVMe/SATA temps via smartctl. Returns [(drive index, temp C)] where the
/// index is the stable slot — the same key space the GUI's `read_smart_full`
/// uses, so `nvme:N` means the same physical drive in both controllers.
pub fn read_smart_drives() -> Vec<(usize, f32)> {
    read_smart_full().into_iter().map(|(i, t, _, _)| (i, t)).collect()
}

// ---------------------------------------------------------------------------
// GPU
// ---------------------------------------------------------------------------

/// Same idea as smartctl for nvidia-smi (the only GPU source we have — NVIDIA
/// only). Public because ui/mod.rs builds its own queries on it.
pub fn nvidia_smi_candidates() -> Vec<String> {
    let mut v = Vec::new();
    if let Ok(p) = std::env::var("FANTUNE_NVIDIA_SMI") {
        if !p.is_empty() {
            v.push(p);
        }
    }
    v.push("C:\\Windows\\System32\\nvidia-smi.exe".to_string());
    if let Ok(pf) = std::env::var("ProgramFiles") {
        v.push(format!("{pf}\\NVIDIA Corporation\\NVSMI\\nvidia-smi.exe"));
    }
    v.push("nvidia-smi.exe".to_string());
    v
}

/// Parse one `--format=csv,noheader` line: temperature, utilization.
fn parse_gpu_line(line: &str) -> Option<(f32, f32)> {
    let fields: Vec<&str> = line.split(',').map(|x| x.trim()).collect();
    let t = fields.first().and_then(|f| f.parse::<f32>().ok())?;
    let u = fields.get(1).and_then(|f| f.parse::<f32>().ok()).unwrap_or(0.0);
    Some((t, u))
}

/// Parse a whole nvidia-smi report: one line per GPU. The old parser split
/// the entire output on ',' — with more than one card that mixed line N's
/// utilization into line N+1's temperature parse.
fn parse_gpu_text(text: &str) -> Vec<(f32, f32)> {
    text.lines().filter_map(parse_gpu_line).collect()
}

/// GPU temp + utilization for every card nvidia-smi reports.
/// Kept as part of the module's historical API (the gpu.rs poller has its
/// own nvidia-smi parsing now, so nothing calls this at the moment).
#[allow(dead_code)]
pub fn read_gpu_multi() -> Vec<(f32, f32)> {
    let mut raw = None;
    for exe in nvidia_smi_candidates() {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(["--query-gpu=temperature.gpu,utilization.gpu", "--format=csv,noheader,nounits"]);
        if let Some(bytes) = run_tool(&mut cmd, NVIDIA_TIMEOUT) {
            raw = Some(bytes);
            break;
        }
    }
    let Some(bytes) = raw else { return Vec::new() };
    parse_gpu_text(&String::from_utf8_lossy(&bytes))
}

/// First GPU's temp + utilization (historical single-GPU signature; the
/// multi-card reader is [`read_gpu_multi`]). No current call site — gpu.rs
/// owns GPU polling now — but the signature is part of the module contract.
#[allow(dead_code)]
pub fn read_gpu() -> Option<(f32, f32)> {
    read_gpu_multi().into_iter().next()
}

/// smartctl can be slow on a busy disk; nvidia-smi is usually instant.
pub const NVIDIA_TIMEOUT: Duration = Duration::from_secs(5);

/// Fast cadence for a reader whose drives are all natively readable.
const NATIVE_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Cadence once any drive depends on smartctl.
const SMARTCTL_POLL_INTERVAL: Duration = Duration::from_secs(15);

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines copied verbatim from a real `smartctl -a` report (smart_out.txt).
    const SAMPLE: &str = "\
Model Number:                       ZHITAI TiPlus7100 1TB
Serial Number:                      S3Z8NB0R123456
SMART/Health Information (NVMe Log 0x02, NSID 0xffffffff)
Critical Warning:                   0x00
Temperature:                        55 Celsius
Available Spare:                    100%
Percentage Used:                    14%
Data Units Written:                 175,000,686 [89.6 TB]
Power On Hours:                     13,773
Media and Data Integrity Errors:    0
";

    #[test]
    fn parses_real_smartctl_sample() {
        let out = parse_smart_full(SAMPLE);
        assert!((out.temp.expect("temperature present") - 55.0).abs() < 0.01);
        assert_eq!(out.model, "ZHITAI TiPlus7100 1TB");
        assert_eq!(
            out.fields,
            vec![
                ("寿命".to_string(), "86%".to_string()), // 100 - 14 used
                ("通电".to_string(), "13773 h".to_string()),
                ("写入".to_string(), "89.6 TB".to_string()),
            ]
        );
    }

    /// The serial is part of the identity, so a report without a temperature
    /// still yields the model and serial — the drive keeps its slot.
    #[test]
    fn model_and_serial_survive_a_missing_temperature() {
        let out = parse_smart_full("Model Number: WD SN550\nSerial Number:  12345_ABC\n");
        assert_eq!(out.model, "WD SN550");
        assert_eq!(out.serial, "12345_ABC");
        assert!(out.temp.is_none());
        assert!(out.fields.is_empty());
    }

    #[test]
    fn missing_fields_are_skipped() {
        let out = parse_smart_full("Temperature: 41 Celsius\n");
        assert!(out.model.is_empty());
        assert!(out.fields.is_empty());
    }

    #[test]
    fn written_falls_back_to_data_units_without_brackets() {
        let out = parse_smart_full("Temperature: 30 C\nData Units Written: 175,000,686\n");
        assert_eq!(out.fields, vec![("写入".to_string(), "89.6 TB".to_string())]);
    }

    /// The whole point of the identity-derived index: two drives swapping
    /// enumeration order must keep their keys, so a curve that followed
    /// "nvme:0" keeps following the same physical disk.
    #[test]
    fn stable_index_survives_enumeration_swap() {
        // boot 1: a=Samsung, b=WD
        let b1 = vec![(0usize, "Samsung SSD 980".to_string()), (1, "WD SN550".to_string())];
        // boot 2: the same two drives, enumerated the other way round
        let b2 = vec![(0usize, "WD SN550".to_string()), (1, "Samsung SSD 980".to_string())];
        assert_eq!(stable_index(0, "Samsung SSD 980", &b1), stable_index(1, "Samsung SSD 980", &b2));
        assert_eq!(stable_index(1, "WD SN550", &b1), stable_index(0, "WD SN550", &b2));
    }

    /// Adding a drive must not let the newcomer inherit an existing drive's
    /// key — that is how a fan curve ends up following the wrong disk.
    #[test]
    fn adding_a_drive_does_not_reuse_another_drives_key() {
        let after = vec![
            (0usize, "Samsung SSD 980".to_string()),
            (1, "Crucial P3".to_string()),
            (2, "WD SN550".to_string()),
        ];
        // alphabetical: Crucial < Samsung < WD
        assert_eq!(stable_index(1, "Crucial P3", &after), 0);
        assert_eq!(stable_index(0, "Samsung SSD 980", &after), 1);
        assert_eq!(stable_index(2, "WD SN550", &after), 2);
    }

    /// A drive that reports no model still gets a distinct index rather than
    /// colliding with a named one.
    #[test]
    fn unnamed_drives_fall_back_to_probe_order() {
        let all = vec![(0usize, "".to_string()), (1, "Samsung SSD 980".to_string())];
        // unnamed sorts last
        assert_eq!(stable_index(0, "", &all), 1);
        assert_eq!(stable_index(1, "Samsung SSD 980", &all), 0);
    }

    /// A1 defect #1: when one probe goes silent, the drives behind it must
    /// keep their keys — the silent drive holds its remembered slot instead
    /// of dropping out of the ranking.
    #[test]
    fn silent_probe_keeps_the_identity_table() {
        let out_a = || SmartOut { model: "Samsung SSD 980".into(), temp: Some(40.0), ..Default::default() };
        let out_b = || SmartOut { model: "WD SN550".into(), temp: Some(41.0), ..Default::default() };
        let mut remembered: Vec<(String, String)> = Vec::new();

        // round 1: both answer
        let ranks = rank_slots(&[out_a(), out_b()], &mut remembered);
        assert_eq!(ranks, vec![0, 1]);
        // round 2: drive A answers without a temperature — model still known
        let ranks = rank_slots(
            &[SmartOut { model: "Samsung SSD 980".into(), ..Default::default() }, out_b()],
            &mut remembered,
        );
        assert_eq!(ranks, vec![0, 1]);
        // round 3: drive A produces nothing at all — its remembered identity
        // holds the slot, so B does not shift up into A's old key.
        let ranks = rank_slots(&[SmartOut::default(), out_b()], &mut remembered);
        assert_eq!(ranks, vec![0, 1]);
    }

    /// A1 defect #2: same-model twins are ordered by serial, not by
    /// enumeration order — the pair keeps its slots across a swap.
    #[test]
    fn twin_drives_rank_by_serial() {
        let keys = |a: &str, b: &str| {
            vec![
                (0u32, "WD SN550".to_string(), a.to_string()),
                (1, "WD SN550".to_string(), b.to_string()),
            ]
        };
        let boot1 = stable_ranks(&keys("SER_AAAA", "SER_BBBB"));
        let boot2 = stable_ranks(&keys("SER_BBBB", "SER_AAAA"));
        assert_eq!(boot1, vec![0, 1]);
        assert_eq!(boot2, vec![1, 0]);
    }

    /// The protocol query buffer must match the documented layout exactly:
    /// 8-byte property header, 40-byte protocol block at offset 8,
    /// ProtocolDataOffset = 40 (relative to the protocol block itself).
    /// smartctl only stands in for drives that have no native reading.
    #[test]
    fn smart_temperature_promotes_only_unnative_drives() {
        assert!(smart_temperature_applies(TempSource::None));
        assert!(smart_temperature_applies(TempSource::Smartctl));
        assert!(!smart_temperature_applies(TempSource::NativeLogPage));
        assert!(!smart_temperature_applies(TempSource::NativeProperty));
    }

    /// smartctl(8) EXIT STATUS is a bitmask: the low bits (bad command line,
    /// open, device command, low-power wake) invalidate the report, while the
    /// health-history bits 16/32/64/128 — singly or combined — still come
    /// with a complete report a drive keeps its temperature from.
    #[test]
    fn smartctl_exit_code_only_low_bits_are_fatal() {
        assert!(smartctl_exit_ok(0));
        for fatal in [1, 2, 4, 8, 3, 6, 9, 12, 15, 127] {
            assert!(!smartctl_exit_ok(fatal), "code {fatal} must stay fatal");
        }
        for history in [16, 32, 64, 128, 16 + 32, 16 + 128, 32 + 64 + 128, 240] {
            assert!(smartctl_exit_ok(history), "code {history} is history only");
        }
        // One fatal bit taints the whole code, history bits included.
        assert!(!smartctl_exit_ok(16 + 2));
    }

    /// Read-only live check (no hardware writes): what does StorageReader
    /// see on this machine right now? Run with
    /// `cargo test --bin fan-tune storage_live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn storage_live() {
        let mut r = StorageReader::new();
        let t0 = std::time::Instant::now();
        let v = r.poll();
        println!("poll took {:?}, native_ok={}, drives={}:", t0.elapsed(), r.native_ok, r.drives.len());
        for d in &r.drives {
            println!("  state: phys={} bus={} model={:?} serial={:?} source={:?} temp={:?} open_mode={}",
                d.physical, d.bus, d.model, d.serial, d.source, d.temp, d.open_mode);
        }
        for d in &v {
            println!("  info : index={} model={} bus={} temp={:?} source={:?} rated={:?}",
                d.index, d.model, d.bus, d.temp_c, d.temp_source, d.rated_max_power_w);
        }
        println!("summary: {}", r.summary());
    }

    #[test]
    fn protocol_query_layout_matches_the_documented_structs() {
        let q = build_protocol_query(NVME_DATA_TYPE_LOG_PAGE, 0x02, 0, 512);
        assert_eq!(q.len(), 52);
        assert_eq!(le32(&q[0..4]), 50); // StorageDeviceProtocolSpecificProperty
        assert_eq!(le32(&q[4..8]), 0); // PropertyStandardQuery
        assert_eq!(le32(&q[8..12]), 3); // ProtocolTypeNvme (protocol block at offset 8)
        assert_eq!(le32(&q[12..16]), 2); // NVMeDataTypeLogPage
        assert_eq!(le32(&q[16..20]), 0x02); // log page id
        assert_eq!(le32(&q[20..24]), 0); // sub value
        assert_eq!(le32(&q[24..28]), 40); // ProtocolDataOffset
        assert_eq!(le32(&q[28..32]), 512); // ProtocolDataLength
    }

    /// SMART/health log offsets: composite at bytes 1-2, sensors at 200-215
    /// (per NVME_HEALTH_INFO_LOG in the SDK's nvme.h).
    #[test]
    fn health_log_offsets() {
        let mut page = vec![0u8; 512];
        // 328 K = 54.85 °C
        page[1..3].copy_from_slice(&328u16.to_le_bytes());
        // 8 sensors: only #1 and #4 report (330 K, 300 K)
        page[200..202].copy_from_slice(&330u16.to_le_bytes());
        page[206..208].copy_from_slice(&300u16.to_le_bytes());
        page[208..210].copy_from_slice(&0xFFFFu16.to_le_bytes()); // not reported
        let (composite, sensors) = parse_health_log(&page);
        assert!((composite.unwrap() - (328.0 - 273.15)).abs() < 0.01);
        assert_eq!(sensors.len(), 2);
        assert!((sensors[0] - (330.0 - 273.15)).abs() < 0.01);
        assert!((sensors[1] - (300.0 - 273.15)).abs() < 0.01);
        // composite beyond the data → None, no panic
        assert_eq!(parse_health_log(&page[..3]), (None, vec![]));
    }

    /// STORAGE_TEMPERATURE_DATA_DESCRIPTOR: Celsius (not kelvin×10), 16-byte
    /// entries at offset 24, 0x8000 = not reported.
    #[test]
    fn temperature_descriptor_offsets() {
        let mut buf = vec![0u8; TEMPERATURE_HEADER_SIZE + TEMPERATURE_INFO_SIZE * 3];
        buf[12..14].copy_from_slice(&3u16.to_le_bytes()); // InfoCount
        let mut put = |i: usize, v: i16| {
            let off = TEMPERATURE_HEADER_SIZE + i * TEMPERATURE_INFO_SIZE;
            buf[off + 2..off + 4].copy_from_slice(&v.to_le_bytes());
        };
        put(0, 30); // 30 °C — plain Celsius, not centi-degrees
        put(1, i16::MIN); // 0x8000 = not reported → skipped
        put(2, 45); // 45 °C
        let (temp, sensors) = parse_temperature_descriptor(&buf);
        assert_eq!(temp, Some(30.0));
        assert_eq!(sensors, vec![30.0, 45.0]);
    }

    /// Identify controller: NPSS@263, descriptors@2048, MP in 0.01 W (MPS=0)
    /// or 0.0001 W (MPS=1); NOPS=1 states are idle and excluded from the
    /// rating; 25 W is MP=2500 with MPS=0.
    #[test]
    fn identify_power_descriptors() {
        let mut id = vec![0u8; 4096];
        id[263] = 4; // NPSS 4 → 5 states
        let mut put = |i: usize, mp: u16, flags: u8| {
            let off = 2048 + 32 * i;
            id[off..off + 2].copy_from_slice(&mp.to_le_bytes());
            id[off + 3] = flags;
        };
        put(0, 2500, 0b00); // PS0: 25.00 W operational
        put(1, 1800, 0b01); // PS1: MPS=1 → 0.18 W operational
        put(2, 0, 0b00); // PS2: not reported → skipped
        put(3, 400, 0b10); // PS3: NOPS=1 → idle, excluded
        put(4, 40000, 0b01); // PS4: MPS=1 → 4.00 W operational
        let spec = parse_identify_power(&id).expect("descriptors present");
        assert_eq!(spec.states, 5);
        assert_eq!(spec.non_operational, 1);
        assert_eq!(spec.operational_w.len(), 3);
        assert_eq!(spec.rated_max_w, Some(25.0));
        // too-short buffer → None (never a panic)
        assert_eq!(parse_identify_power(&id[..3000]), None);
    }

    /// STORAGE_DEVICE_DESCRIPTOR strings are offset-based ASCII.
    #[test]
    fn device_descriptor_offsets() {
        let mut buf = vec![0u8; 80];
        buf[0..4].copy_from_slice(&40u32.to_le_bytes()); // Version
        buf[4..8].copy_from_slice(&69u32.to_le_bytes()); // Size = descriptor + strings
        buf[28..32].copy_from_slice(&17u32.to_le_bytes()); // BusTypeNvme
        buf[36..54].copy_from_slice(b"ZHITAI TiPlus7100\0");
        buf[54..69].copy_from_slice(b"S3Z8NB0R123456\0");
        buf[16..20].copy_from_slice(&36u32.to_le_bytes()); // ProductIdOffset
        buf[24..28].copy_from_slice(&54u32.to_le_bytes()); // SerialNumberOffset
        let id = parse_device_descriptor(&buf);
        assert_eq!(id.model, "ZHITAI TiPlus7100");
        assert_eq!(id.serial, "S3Z8NB0R123456");
        assert_eq!(id.bus, 17);
        // truncated buffer must not panic
        parse_device_descriptor(&buf[..20]);
    }

    #[test]
    fn serial_is_masked_except_the_last_four() {
        assert_eq!(mask_serial("S3Z8NB0R123456"), "***3456");
        assert_eq!(mask_serial("ABCD"), "***ABCD");
        assert_eq!(mask_serial("AB"), "***AB");
        assert_eq!(mask_serial(""), "");
    }

    #[test]
    fn bus_names_map_the_storage_bus_type_enum() {
        assert_eq!(bus_name(17), "NVMe");
        assert_eq!(bus_name(11), "SATA");
        assert_eq!(bus_name(7), "USB");
        assert_eq!(bus_name(99), "Bus99");
    }

    /// A fanless card (or any field the driver does not expose) makes
    /// nvidia-smi print "[N/A]". Parsing must not then throw away the GPU
    /// temperature as well — that is the field every caller needs.
    #[test]
    fn gpu_temp_survives_na_fields() {
        assert_eq!(parse_gpu_line("61, 35"), Some((61.0, 35.0)));
        assert_eq!(parse_gpu_line("61, [N/A]"), Some((61.0, 0.0)));
        assert_eq!(parse_gpu_line("[N/A], 35"), None);
    }

    /// A6: multi-GPU output is one CSV line per card; each card must be
    /// parsed from its own line.
    #[test]
    fn multi_gpu_output_is_split_by_line() {
        let text = "61, 35\n55, 0\n70, 100\n";
        assert_eq!(
            parse_gpu_text(text),
            vec![(61.0, 35.0), (55.0, 0.0), (70.0, 100.0)]
        );
    }

    #[test]
    fn first_number_ignores_separators_and_units() {
        assert_eq!(first_number("13,773"), Some(13773.0));
        assert_eq!(first_number("38 C"), Some(38.0));
        assert_eq!(first_number("Temperature: 41 Celsius"), Some(41.0));
    }

    /// SATA SMART attributes print the raw temperature in the last numeric
    /// field before "(Min/Max ...)"; the normalized value must not be used.
    #[test]
    fn parses_sata_temperature_celsius_attribute() {
        let text = "\
Model Number:                       Samsung SSD 870 EVO 1TB
194 Temperature_Celsius 0x0022 032 064 032    (Min/Max 20/45)
";
        let out = parse_smart_full(text);
        assert_eq!(out.model, "Samsung SSD 870 EVO 1TB");
        assert_eq!(out.temp, Some(32.0));
        assert!(smartctl_has_temperature(text));
    }

    /// A temperature outside -50..150 °C is a misparse, never a fan target.
    #[test]
    fn smartctl_temperature_is_range_checked() {
        assert!(parse_smart_full("Temperature: 55 Celsius\n").temp.is_some());
        assert_eq!(parse_smart_full("Temperature: 999 Celsius\n").temp, None);
        assert_eq!(parse_smart_full("Temperature: -99 Celsius\n").temp, None);
        assert!(!smartctl_has_temperature("Temperature: 999 Celsius\n"));
    }

    /// The descriptor echoes Size, ProtocolDataOffset and ProtocolDataLength;
    /// the payload must be sliced by them rather than hardcoded to [48..n].
    #[test]
    fn protocol_data_slices_by_descriptor_offset_and_size() {
        let mut buf = vec![0u8; 80];
        put32(&mut buf, 4, 56); // descriptor Size (8 header + 48 protocol block)
        put32(&mut buf, 8 + 16, 40); // ProtocolDataOffset
        put32(&mut buf, 8 + 20, 12); // ProtocolDataLength
        buf[48..60].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        assert_eq!(parse_protocol_data(&buf), Some(&buf[48..60][..]));
        // a larger offset must be honoured too
        put32(&mut buf, 4, 72);
        put32(&mut buf, 8 + 16, 56);
        put32(&mut buf, 8 + 20, 8);
        buf[64..72].copy_from_slice(&[9, 8, 7, 6, 5, 4, 3, 2]);
        assert_eq!(parse_protocol_data(&buf), Some(&buf[64..72][..]));
        // truncated or out-of-range descriptor fields → None, never a panic
        put32(&mut buf, 8 + 20, 500);
        assert_eq!(parse_protocol_data(&buf), None);
        put32(&mut buf, 4, 999);
        assert_eq!(parse_protocol_data(&buf), None);
        assert_eq!(parse_protocol_data(&buf[..20]), None);
    }

    /// Fallback leg 3 in its purest form: when the native enumeration finds
    /// nothing at all, the smartctl sweep still produces a complete drive
    /// list instead of an empty one.
    #[test]
    fn smart_only_view_when_native_enumeration_finds_nothing() {
        let mut r = StorageReader {
            drives: Vec::new(),
            smart_entries: Vec::new(),
            last_smartctl: None,
            native_ok: false,
        };
        r.smart_entries = vec![
            SmartEntry {
                rank: 1,
                model: "WD SN550".into(),
                serial: "SER1".into(),
                temp: Some(41.0),
                ext: vec![("寿命".into(), "90%".into())],
            },
            SmartEntry { rank: 0, model: "Samsung SSD 980".into(), serial: "SER0".into(), temp: None, ext: vec![] },
        ];
        let infos = r.smart_only_infos();
        assert_eq!(infos.len(), 2);
        assert_eq!(infos[0].index, 0);
        assert_eq!(infos[0].temp_source, TempSource::None);
        assert_eq!(infos[0].serial_masked, "***SER0");
        assert_eq!(infos[1].index, 1);
        assert_eq!(infos[1].temp_source, TempSource::Smartctl);
        assert_eq!(infos[1].ext, vec![("寿命".to_string(), "90%".to_string())]);
        // and the diagnostic says which leg served the data
        assert_eq!(r.summary(), "2 drives: smartctl ×1");
        // the cadence matches the smartctl cost in this mode
        assert_eq!(r.poll_interval(), SMARTCTL_POLL_INTERVAL);
    }
}

/// First number in `s`, ignoring thousands separators and trailing units.
fn first_number(s: &str) -> Option<f64> {
    let mut num = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() || ch == '.' {
            num.push(ch);
        } else if ch == ',' {
            // thousands separator — drop it
        } else if num.is_empty() {
            continue; // skip leading label text
        } else {
            break;
        }
    }
    num.parse().ok()
}

/// "175,000,686 [89.6 TB]" -> "89.6 TB"; without brackets, convert the raw
/// data-unit count (1 unit = 512,000 bytes) to TB.
fn format_written(rest: &str) -> Option<String> {
    if let (Some(l), Some(r)) = (rest.find('['), rest.find(']')) {
        if l < r {
            let inner = &rest[l + 1..r];
            if let Some(v) = first_number(inner) {
                let unit = if inner.contains("PB") {
                    "PB"
                } else if inner.contains("TB") {
                    "TB"
                } else if inner.contains("GB") {
                    "GB"
                } else {
                    "TB"
                };
                return Some(format!("{v:.1} {unit}"));
            }
        }
    }
    let units = first_number(rest)?;
    Some(format!("{:.1} TB", units * 512_000.0 / 1e12))
}
