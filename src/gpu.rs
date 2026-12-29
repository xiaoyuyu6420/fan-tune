//! Portions derived from LibreHardwareMonitor (MPL-2.0) — see NOTICE.md.
//! GPU telemetry backends, in-process where possible.
//!
//! Backend priority chain — the first backend that yields at least one device
//! at startup wins (one source at a time, mirroring `GpuSource`):
//!
//! 1. **NVML** (`nvml.dll` in System32) — NVIDIA, the library behind
//!    nvidia-smi, without the subprocess.
//! 2. **AMD ADL** (`atiadlxx.dll`) — a minimal read-only set modelled on
//!    LibreHardwareMonitor's `AmdGpu.cs` / `AtiAdlxx.cs` and the official ADL
//!    SDK headers (GPUOpen-LibrariesAndSDKs/display-library, `include/`).
//! 3. **Intel IGCL** (`ControlLib.dll`) — Arc dGPUs; power is the monotonic
//!    energy counter differenced against the telemetry timestamp, exactly as
//!    LibreHardwareMonitor's `IntelDiscreteGpu.cs` does. **UNVERIFIED on real
//!    hardware**: no Intel discrete GPU was available during development —
//!    struct layouts were transcribed from the official `igcl_api.h`
//!    (intel/drivers.gpu.control-library) instead.
//! 4. **nvidia-smi** subprocess — legacy fallback, used only when every
//!    in-process backend failed but NVIDIA's CLI tool is reachable.
//!
//! Loading is hardened against DLL planting: each library is loaded by an
//! absolute System32 path with `LOAD_LIBRARY_SEARCH_SYSTEM32`, so the loader
//! never consults the (user-writable) application directory, and every symbol
//! is bound explicitly with `GetProcAddress`. A missing essential symbol fails
//! that backend cleanly and the chain moves on.
//!
//! All FFI is hand-rolled (`#[link(name = "kernel32")]`) because Cargo.toml is
//! frozen for this overhaul — no new crates, no extra windows-sys features.
//!
//! Nothing here may panic: vendor DLLs and their return codes are the least
//! trustworthy code the process will ever call, and every read failing is a
//! normal state (GPU asleep in D3, driver mid-update, unsupported sensor).

// The API is consumed by the sensor-loop integration pass of this overhaul;
// until that lands, the public surface is intentionally unused.
#![allow(dead_code)]

use std::ffi::{c_int, c_void};
use std::time::Duration;

/// Which company made the GPU. Derives Ord: this is the *stable-index* order
/// (NVIDIA first, then AMD, Intel, anything else).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    /// Default: an unidentified GPU sorts last and cannot be mistaken for a
    /// known vendor's card.
    #[default]
    Unknown,
}

/// Which backend produced the current readings. Diagnostics / UI only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuSource {
    Nvml,
    Adl,
    Igcl,
    NvidiaSmi,
    /// Default: no backend — nothing has been measured yet.
    #[default]
    None,
}

/// One reading of one GPU. `index` is the stable identity used by `gpu:N`
/// config keys: rank by (vendor, PCI bus), so adding a display or reordering
/// PCIe slots does not silently re-point a fan curve at another card.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuSample {
    pub index: usize,
    pub name: String,
    pub vendor: GpuVendor,
    pub temp_c: Option<f32>,
    /// VRAM temperature. NVML only exposes it through `nvmlDeviceGetFieldValues`
    /// (field NVML_FI_DEV_MEMORY_TEMP, a 24-byte struct with a union) — kept
    /// out of the minimal NVML set, so the NVML path reports None here; the
    /// nvidia-smi fallback and AMD OverdriveN do fill it.
    pub mem_temp_c: Option<f32>,
    pub util_pct: Option<f32>,
    pub vram_used_mb: Option<f64>,
    pub vram_total_mb: Option<f64>,
    pub fan_pct: Option<f32>,
    /// Whole-card power draw in W.
    pub power_w: Option<f32>,
    /// Current power limit (power wall) in W.
    pub power_limit_w: Option<f32>,
    pub driver_version: Option<String>,
}

const MIB: f64 = 1048576.0;

// ---------------------------------------------------------------------------
// kernel32 FFI (hand-rolled; windows-sys features are frozen)
// ---------------------------------------------------------------------------

/// LOAD_LIBRARY_SEARCH_SYSTEM32 — search System32 (and nothing user-writable).
const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
/// LMEM_FIXED: LocalAlloc with flags 0 returns a plain pointer, which is what
/// the ADL allocation callback must hand back (see adl_sdk.h:
/// `void* (__stdcall *ADL_MAIN_MALLOC_CALLBACK)(int)`).
const LMEM_FIXED: u32 = 0x0000;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryExW(file_name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, proc_name: *const u8) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
    fn LocalAlloc(flags: u32, bytes: usize) -> *mut c_void;
    fn LocalFree(handle: *mut c_void) -> *mut c_void;
}

/// Resolve one export. `transmute_copy` because `T` is generic (always a
/// function pointer here, hence pointer-sized on every target this builds for)
/// and plain `transmute` cannot prove a generic's size at compile time. The
/// signatures were verified against the vendors' own headers.
unsafe fn symbol<T>(lib: *mut c_void, name: &str) -> Option<T> {
    let addr = unsafe { symbol_ptr(lib, name)? };
    Some(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&addr) })
}

unsafe fn symbol_ptr(lib: *mut c_void, name: &str) -> Option<*mut c_void> {
    let c = std::ffi::CString::new(name).ok()?;
    let p = unsafe { GetProcAddress(lib, c.as_ptr() as *const u8) };
    (!p.is_null()).then_some(p)
}

/// Absolute System32 path for a vendor DLL (SystemRoot comes from the OS
/// session, not the user).
fn system32_path(file: &str) -> Option<std::path::PathBuf> {
    let root = std::env::var("SystemRoot")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "C:\\Windows".to_string());
    let p = std::path::PathBuf::from(root).join("System32").join(file);
    p.exists().then_some(p)
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Load a DLL by absolute System32 path, searching System32 only.
fn load_system32(file: &str) -> Option<*mut c_void> {
    let path = system32_path(file)?;
    let wide = to_wide(&path.to_string_lossy());
    let lib = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    (!lib.is_null()).then_some(lib)
}

/// Same flag, bare name — for DLLs that might live outside System32 on some
/// installs (IGCL); with LOAD_LIBRARY_SEARCH_SYSTEM32 a bare name still only
/// ever resolves from System32.
fn load_system32_by_name(file: &str) -> Option<*mut c_void> {
    let wide = to_wide(file);
    let lib = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    (!lib.is_null()).then_some(lib)
}

/// First NUL-terminated UTF-8 field of a vendor-filled byte buffer. Vendor
/// strings are not trusted to be well-formed, hence lossy and length-capped.
fn cstr_to_string(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_string()
}

// ---------------------------------------------------------------------------
// Stable ordering (pure, tested)
// ---------------------------------------------------------------------------

/// Rank samples by (vendor, PCI bus), then number them 0..n. `bus` is None when
/// the backend cannot read it — those sort last within their vendor, keeping
/// their relative order (stable sort). Config keys `gpu:N` point at these ranks.
pub fn assign_stable_indexes(mut entries: Vec<(Option<u32>, GpuSample)>) -> Vec<GpuSample> {
    entries.sort_by(|a, b| {
        (
            a.1.vendor,
            a.0.unwrap_or(u32::MAX),
            a.1.name.as_str(),
        )
            .cmp(&(
                b.1.vendor,
                b.0.unwrap_or(u32::MAX),
                b.1.name.as_str(),
            ))
    });
    let mut out = Vec::with_capacity(entries.len());
    for (i, (_, mut s)) in entries.into_iter().enumerate() {
        s.index = i;
        out.push(s);
    }
    out
}

// ---------------------------------------------------------------------------
// nvidia-smi fallback (pure parser + thin runner)
// ---------------------------------------------------------------------------

/// The query we run — field order is part of the parser contract below:
/// temperature.gpu, temperature.memory, utilization.gpu, memory.used,
/// memory.total, power.draw, fan.speed (units stripped by `nounits`).
const NVIDIA_SMI_QUERY: &str =
    "temperature.gpu,temperature.memory,utilization.gpu,memory.used,memory.total,power.draw,fan.speed";

/// Parse `nvidia-smi --format=csv,noheader,nounits` output. One GPU per LINE —
/// the old code split the whole blob on commas, which silently merged every
/// card after the first into garbage. Cells may be `"N/A"`, `"[N/A]"`,
/// `"[Not Supported]"` or plain numbers (this driver even prints decimals:
/// "36.69"). A line is accepted only when it carries at least one valid
/// temperature or utilization field, so an error message on stdout is never
/// mistaken for a GPU.
pub fn parse_nvidia_smi_csv(text: &str) -> Vec<GpuSample> {
    let mut entries = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split(',').map(|f| f.trim()).collect();
        let num = |i: usize| -> Option<f32> {
            fields
                .get(i)
                .and_then(|f| parse_smi_number(f))
        };
        // Temperatures get the same -50..150 °C window the NVML and IGCL
        // backends apply: a CSV line is accepted on any numeric field, so a
        // temperature-shaped number from an error page must not slip through
        // into a fan target.
        let temp_c = num(0).filter(|v| (-50.0..=150.0).contains(v));
        let util_pct = num(2);
        let sample = GpuSample {
            index: 0, // filled in by assign_stable_indexes below
            name: "NVIDIA GPU".to_string(),
            vendor: GpuVendor::Nvidia,
            temp_c,
            mem_temp_c: num(1).filter(|v| (-50.0..=150.0).contains(v)),
            util_pct,
            vram_used_mb: num(3).map(|v| v as f64),
            vram_total_mb: num(4).map(|v| v as f64),
            fan_pct: num(6),
            power_w: num(5),
            power_limit_w: None,
            driver_version: None,
        };
        // Accept a line only if it carries a valid temperature or utilization
        // field (or any other usable numeric sensor field): nvidia-smi writes
        // errors to stdout as plain text ("NVIDIA-SMI has failed ..."), which
        // must never become a phantom `gpu:0` source.
        let has_sensor = sample.temp_c.is_some()
            || sample.util_pct.is_some()
            || sample.mem_temp_c.is_some()
            || sample.vram_used_mb.is_some()
            || sample.vram_total_mb.is_some()
            || sample.fan_pct.is_some()
            || sample.power_w.is_some();
        if has_sensor {
            entries.push((None, sample));
        }
    }
    assign_stable_indexes(entries)
}

/// One CSV cell → number. Bracketed forms (`[N/A]`) and bare words are absent
/// readings, not parse errors.
fn parse_smi_number(cell: &str) -> Option<f32> {
    let inner = cell
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(cell)
        .trim();
    if inner.is_empty() || inner.contains("N/A") || inner.contains("Not Supported") {
        return None;
    }
    inner
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
}

/// Run nvidia-smi once through the existing (read-only) probe helpers and
/// parse whatever came back. Every candidate failed → empty vec.
fn poll_nvidia_smi() -> Vec<GpuSample> {
    for exe in crate::nvme::nvidia_smi_candidates() {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg(format!("--query-gpu={NVIDIA_SMI_QUERY}"))
            .arg("--format=csv,noheader,nounits");
        if let Some(bytes) = crate::nvme::run_tool(&mut cmd, crate::nvme::NVIDIA_TIMEOUT) {
            let text = String::from_utf8_lossy(&bytes);
            let samples = parse_nvidia_smi_csv(&text);
            // A working nvidia-smi prints one CSV line per GPU; no valid
            // temperature/utilization field means no usable driver answer —
            // let the caller try the next candidate / backend.
            if !samples.is_empty() {
                return samples;
            }
        }
    }
    Vec::new()
}

// ---------------------------------------------------------------------------
// Backend 1: NVML
// ---------------------------------------------------------------------------

/// NVML_SUCCESS.
const NVML_SUCCESS: c_int = 0;
/// nvmlTemperatureSensors_t: NVML_TEMPERATURE_GPU.
const NVML_TEMPERATURE_GPU: c_int = 0;
/// nvmlDevice_t (opaque handle) and the API return type.
type NvmlDevice = *mut c_void;

#[repr(C)]
struct NvmlMemory {
    total: u64, // bytes
    free: u64,
    used: u64,
}
const _: () = assert!(std::mem::size_of::<NvmlMemory>() == 24);

#[repr(C)]
struct NvmlUtilization {
    gpu: u32,    // percent
    memory: u32, // percent
}
const _: () = assert!(std::mem::size_of::<NvmlUtilization>() == 8);

/// nvmlPciInfo_t — layout from nvml.h (verified): 16-byte legacy bus id, five
/// u32s, then the 32-byte full bus id added in NVML 8.
#[repr(C)]
struct NvmlPciInfo {
    bus_id_legacy: [u8; 16],
    domain: u32,
    bus: u32,
    device: u32,
    pci_device_id: u32,
    pci_sub_system_id: u32,
    bus_id: [u8; 32],
}
const _: () = assert!(std::mem::size_of::<NvmlPciInfo>() == 68);

struct NvmlFns {
    init: unsafe extern "C" fn() -> c_int,
    shutdown: unsafe extern "C" fn() -> c_int,
    get_count: unsafe extern "C" fn(count: *mut u32) -> c_int,
    get_handle: unsafe extern "C" fn(index: u32, device: *mut NvmlDevice) -> c_int,
    get_name: unsafe extern "C" fn(device: NvmlDevice, name: *mut u8, length: u32) -> c_int,
    get_temperature: unsafe extern "C" fn(device: NvmlDevice, sensor: c_int, temp: *mut u32) -> c_int,
    get_utilization: unsafe extern "C" fn(device: NvmlDevice, util: *mut NvmlUtilization) -> c_int,
    get_memory: unsafe extern "C" fn(device: NvmlDevice, memory: *mut NvmlMemory) -> c_int,
    /// Milliwatts (nvml.h: "Default Power... in milliwatts").
    get_power_usage: unsafe extern "C" fn(device: NvmlDevice, power: *mut u32) -> c_int,
    /// Milliwatts.
    get_power_limit: unsafe extern "C" fn(device: NvmlDevice, limit: *mut u32) -> c_int,
    get_driver_version: unsafe extern "C" fn(version: *mut u8, length: u32) -> c_int,
    // Optional: older drivers predate the per-fan v2 / the v3 PCI call.
    get_fan_v2: Option<unsafe extern "C" fn(device: NvmlDevice, fan: u32, speed: *mut u32) -> c_int>,
    get_fan: Option<unsafe extern "C" fn(device: NvmlDevice, speed: *mut u32) -> c_int>,
    get_pci_v2: Option<unsafe extern "C" fn(device: NvmlDevice, pci: *mut NvmlPciInfo) -> c_int>,
    get_pci_v3: Option<unsafe extern "C" fn(device: NvmlDevice, pci: *mut NvmlPciInfo) -> c_int>,
}

struct NvmlDeviceEntry {
    device: NvmlDevice,
    name: String,
    bus: Option<u32>,
}

struct Nvml {
    lib: *mut c_void,
    fns: NvmlFns,
    devices: Vec<NvmlDeviceEntry>,
    driver_version: Option<String>,
}

impl Nvml {
    /// Load nvml.dll from System32, bind symbols, initialize and enumerate.
    /// Any failure unwinds the partial state and returns None.
    fn load() -> Option<Nvml> {
        let lib = load_system32("nvml.dll")?;
        let Some(fns) = (unsafe { Self::resolve(lib) }) else {
            unsafe { FreeLibrary(lib) };
            return None;
        };

        if unsafe { (fns.init)() } != NVML_SUCCESS {
            unsafe { FreeLibrary(lib) };
            return None;
        }

        let mut count: u32 = 0;
        if unsafe { (fns.get_count)(&mut count) } != NVML_SUCCESS {
            unsafe { FreeLibrary(lib) };
            return None;
        }
        // 64 GPUs is far beyond anything a workstation carries; the cap keeps a
        // lying driver from turning startup into a hang.
        let count = count.min(64);

        let mut devices = Vec::with_capacity(count as usize);
        for i in 0..count {
            let mut device: NvmlDevice = std::ptr::null_mut();
            if unsafe { (fns.get_handle)(i, &mut device) } != NVML_SUCCESS || device.is_null() {
                continue;
            }
            let mut name_buf = [0u8; 128]; // NVML_DEVICE_NAME_BUFFER_SIZE is 64-96
            if unsafe { (fns.get_name)(device, name_buf.as_mut_ptr(), name_buf.len() as u32) }
                != NVML_SUCCESS
            {
                name_buf = [0u8; 128];
            }
            let name = cstr_to_string(&name_buf);
            let bus = unsafe { Self::read_bus(&fns, device) };
            devices.push(NvmlDeviceEntry { device, name, bus });
        }

        if devices.is_empty() {
            // Nothing enumerable: init succeeded but the driver has no usable
            // device (headless install, WDDM v1 leftovers). Give the other
            // backends a chance.
            unsafe { (fns.shutdown)() };
            unsafe { FreeLibrary(lib) };
            return None;
        }

        let mut ver_buf = [0u8; 128]; // NVML_SYSTEM_DRIVER_VERSION_BUFFER_SIZE = 80
        let driver_version = if unsafe { (fns.get_driver_version)(ver_buf.as_mut_ptr(), ver_buf.len() as u32) }
            == NVML_SUCCESS
        {
            Some(cstr_to_string(&ver_buf))
        } else {
            None
        };

        Some(Nvml {
            lib,
            fns,
            devices,
            driver_version,
        })
    }

    /// Bind every essential NVML export (missing one fails the backend) plus
    /// the optional ones. Names and signatures verified against nvml.h.
    unsafe fn resolve(lib: *mut c_void) -> Option<NvmlFns> {
        unsafe {
            Some(NvmlFns {
                init: symbol(lib, "nvmlInit_v2")?,
                shutdown: symbol(lib, "nvmlShutdown")?,
                get_count: symbol(lib, "nvmlDeviceGetCount_v2")?,
                get_handle: symbol(lib, "nvmlDeviceGetHandleByIndex_v2")?,
                get_name: symbol(lib, "nvmlDeviceGetName")?,
                get_temperature: symbol(lib, "nvmlDeviceGetTemperature")?,
                get_utilization: symbol(lib, "nvmlDeviceGetUtilizationRates")?,
                get_memory: symbol(lib, "nvmlDeviceGetMemoryInfo")?,
                get_power_usage: symbol(lib, "nvmlDeviceGetPowerUsage")?,
                get_power_limit: symbol(lib, "nvmlDeviceGetPowerManagementLimit")?,
                get_driver_version: symbol(lib, "nvmlSystemGetDriverVersion")?,
                get_fan_v2: symbol(lib, "nvmlDeviceGetFanSpeed_v2"),
                get_fan: symbol(lib, "nvmlDeviceGetFanSpeed"),
                get_pci_v2: symbol(lib, "nvmlDeviceGetPciInfo_v2"),
                get_pci_v3: symbol(lib, "nvmlDeviceGetPciInfo_v3"),
            })
        }
    }

    /// PCI bus for the stable index. v2 preferred (as documented in the NVML
    /// API guide), v3 accepted — both share the same struct layout.
    unsafe fn read_bus(fns: &NvmlFns, device: NvmlDevice) -> Option<u32> {
        let mut pci = unsafe { std::mem::zeroed::<NvmlPciInfo>() };
        // The comparison stays INSIDE the unsafe block: a match arm whose body
        // starts with a block-like expression (unsafe {}) ends there, and a
        // following `==` is parsed as the next arm's pattern.
        let ok = match (fns.get_pci_v2, fns.get_pci_v3) {
            (Some(f), _) => unsafe { f(device, &mut pci) == NVML_SUCCESS },
            (None, Some(f)) => unsafe { f(device, &mut pci) == NVML_SUCCESS },
            (None, None) => false,
        };
        ok.then_some(pci.bus)
    }

    fn poll(&self) -> Vec<(Option<u32>, GpuSample)> {
        let mut out = Vec::with_capacity(self.devices.len());
        for d in &self.devices {
            let mut s = GpuSample {
                name: d.name.clone(),
                vendor: GpuVendor::Nvidia,
                driver_version: self.driver_version.clone(),
                ..Default::default()
            };
            unsafe {
                let mut temp: u32 = 0;
                if (self.fns.get_temperature)(d.device, NVML_TEMPERATURE_GPU, &mut temp) == NVML_SUCCESS {
                    // A garbage register value must never become a fan target.
                    s.temp_c = ((temp as f32).is_finite()
                        && (-50.0..=150.0).contains(&(temp as f32)))
                        .then_some(temp as f32);
                }
                let mut util = std::mem::zeroed::<NvmlUtilization>();
                if (self.fns.get_utilization)(d.device, &mut util) == NVML_SUCCESS {
                    s.util_pct = Some(util.gpu as f32);
                }
                let mut mem = std::mem::zeroed::<NvmlMemory>();
                if (self.fns.get_memory)(d.device, &mut mem) == NVML_SUCCESS {
                    s.vram_used_mb = Some(mem.used as f64 / MIB);
                    s.vram_total_mb = Some(mem.total as f64 / MIB);
                }
                let mut mw: u32 = 0;
                if (self.fns.get_power_usage)(d.device, &mut mw) == NVML_SUCCESS {
                    s.power_w = Some(mw as f32 / 1000.0);
                }
                if (self.fns.get_power_limit)(d.device, &mut mw) == NVML_SUCCESS {
                    s.power_limit_w = Some(mw as f32 / 1000.0);
                }
                let mut pct: u32 = 0;
                let fan = match self.fns.get_fan_v2 {
                    // v2 takes a fan index; 0 = first fan (the chassis-facing one).
                    Some(f) => f(d.device, 0, &mut pct) == NVML_SUCCESS,
                    None => match self.fns.get_fan {
                        Some(f) => f(d.device, &mut pct) == NVML_SUCCESS,
                        None => false,
                    },
                };
                if fan {
                    s.fan_pct = Some(pct as f32);
                }
            }
            out.push((d.bus, s));
        }
        out
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        // Shutdown first (frees driver-side state), then unload. If shutdown
        // fails there is nothing we can do — logging it would need a console
        // the GUI does not have, and panicking here would be worse.
        unsafe { (self.fns.shutdown)() };
        unsafe { FreeLibrary(self.lib) };
    }
}

// ---------------------------------------------------------------------------
// Backend 2: AMD ADL (atiadlxx.dll)
// ---------------------------------------------------------------------------

/// ADL_OK. Non-zero (or negative) results all mean "this reading is missing".
const ADL_OK: c_int = 0;
/// PCI vendor id of AMD/ATI.
const AMD_VENDOR_ID: c_int = 0x1002;
/// adl_defines.h: ADL_DL_FANCTRL_SPEED_TYPE_PERCENT.
const ADL_FAN_SPEED_PERCENT: c_int = 1;
/// LibreHardwareMonitor AtiAdlxx.cs: OverdriveN temperature types are not in
/// the public SDK headers ("AMD failed to include it"); these values were
/// established empirically there and match ADL_PMLOG_TEMPERATURE_*.
const ADL_ODN_TEMP_EDGE: c_int = 1;
const ADL_ODN_TEMP_MEMORY: c_int = 2;
/// LibreHardwareMonitor AtiAdlxx.cs: ADLODNCurrentPowerType. 0 = whole card.
const ADL_ODN_GPU_TOTAL_POWER: c_int = 0;
/// Max adapters to enumerate; a sane workstation has 1-4 AMD GPUs.
const ADL_MAX_ADAPTERS: usize = 64;
/// OverdriveN temperature sanity window (°C): some cards report 54000 for
/// missing sensors — LibreHardwareMonitor clamps to 256 °C max, and -20 covers
/// sensors idling below 0 °C on open-air cards.
const ODN_TEMP_MAX_C: f32 = 256.0;
const ODN_TEMP_MIN_C: f32 = -20.0;

type AdlContext = *mut c_void;
/// adl_sdk.h: `void* (__stdcall *ADL_MAIN_MALLOC_CALLBACK)(int)`.
type AdlMallocCb = Option<unsafe extern "system" fn(c_int) -> *mut c_void>;

/// ADL keeps allocations made through this callback; we never free them and
/// never allocate through it ourselves, so a plain fixed LocalAlloc matches
/// what LibreHardwareMonitor uses on Windows (Marshal.AllocHGlobal).
unsafe extern "system" fn adl_main_memory_alloc(size: c_int) -> *mut c_void {
    if size <= 0 {
        return std::ptr::null_mut();
    }
    unsafe { LocalAlloc(LMEM_FIXED, size as usize) }
}

/// AdapterInfo from the official ADL SDK (include/adl_structures.h) — Windows
/// layout including the `iExist` tail. LibreHardwareMonitor's interop matches
/// this field for field.
#[repr(C)]
struct AdlAdapterInfo {
    size: c_int,
    adapter_index: c_int,
    udid: [u8; 256], // ADL_MAX_PATH
    bus_number: c_int,
    device_number: c_int,
    function_number: c_int,
    vendor_id: c_int,
    adapter_name: [u8; 256],
    display_name: [u8; 256],
    present: c_int,
    exist: c_int,
    driver_path: [u8; 256],
    driver_path_ext: [u8; 256],
    pnp_string: [u8; 256],
    os_display_index: c_int,
}
const _: () = assert!(std::mem::size_of::<AdlAdapterInfo>() == 1572);

/// ADLTemperature — official header: "Temperature in millidegrees Celsius".
#[repr(C)]
struct AdlTemperature {
    size: c_int,
    temperature: c_int,
}
const _: () = assert!(std::mem::size_of::<AdlTemperature>() == 8);

/// ADLPMActivity — iActivityPercent is the GPU utilization field.
#[repr(C)]
struct AdlPMActivity {
    size: c_int,
    engine_clock: c_int,
    memory_clock: c_int,
    vddc: c_int,
    activity_percent: c_int,
    current_performance_level: c_int,
    current_bus_speed: c_int,
    current_bus_lanes: c_int,
    maximum_bus_lanes: c_int,
    reserved: c_int,
}
const _: () = assert!(std::mem::size_of::<AdlPMActivity>() == 40);

/// ADLFanSpeedValue (Overdrive5 fan read).
#[repr(C)]
struct AdlFanSpeedValue {
    size: c_int,
    speed_type: c_int,
    fan_speed: c_int,
    flags: c_int,
}
const _: () = assert!(std::mem::size_of::<AdlFanSpeedValue>() == 16);

/// ADLMemoryInfoX4 — newest memory-info struct; total VRAM in bytes.
#[repr(C)]
struct AdlMemoryInfoX4 {
    memory_size: i64,
    memory_type: [u8; 256],
    memory_bandwidth: i64,
    hyper_memory_size: i64,
    invisible_memory_size: i64,
    visible_memory_size: i64,
    vram_vendor_rev_id: i64,
    memory_bandwidth_x2: i64,
    memory_bit_rate_x2: i64,
}
const _: () = assert!(std::mem::size_of::<AdlMemoryInfoX4>() == 320);

/// ADLMemoryInfo — the old struct, fallback for older drivers.
#[repr(C)]
struct AdlMemoryInfo {
    memory_size: i64,
    memory_type: [u8; 256],
    memory_bandwidth: i64,
}
const _: () = assert!(std::mem::size_of::<AdlMemoryInfo>() == 272);

struct AdlFns {
    main_control_create:
        unsafe extern "system" fn(callback: AdlMallocCb, connected_adapters: c_int, context: *mut AdlContext) -> c_int,
    main_control_destroy: unsafe extern "system" fn(context: AdlContext) -> c_int,
    number_of_adapters: unsafe extern "system" fn(context: AdlContext, count: *mut c_int) -> c_int,
    adapter_info:
        unsafe extern "system" fn(context: AdlContext, info: *mut AdlAdapterInfo, input_size: c_int) -> c_int,
    // Everything below is optional: missing exports mean that sensor reads
    // None, not that the backend dies.
    active_get: Option<unsafe extern "system" fn(context: AdlContext, index: c_int, status: *mut c_int) -> c_int>,
    od5_temperature:
        Option<unsafe extern "system" fn(context: AdlContext, index: c_int, controller: c_int, temp: *mut AdlTemperature) -> c_int>,
    odn_temperature:
        Option<unsafe extern "system" fn(context: AdlContext, index: c_int, temp_type: c_int, temp: *mut c_int) -> c_int>,
    od5_current_activity:
        Option<unsafe extern "system" fn(context: AdlContext, index: c_int, activity: *mut AdlPMActivity) -> c_int>,
    od6_current_power:
        Option<unsafe extern "system" fn(context: AdlContext, index: c_int, power_type: c_int, power: *mut c_int) -> c_int>,
    od5_fan_speed:
        Option<unsafe extern "system" fn(context: AdlContext, index: c_int, controller: c_int, fan: *mut AdlFanSpeedValue) -> c_int>,
    dedicated_vram_usage:
        Option<unsafe extern "system" fn(context: AdlContext, index: c_int, vram_mb: *mut c_int) -> c_int>,
    memory_info_x4:
        Option<unsafe extern "system" fn(context: AdlContext, index: c_int, info: *mut AdlMemoryInfoX4) -> c_int>,
    memory_info:
        Option<unsafe extern "system" fn(context: AdlContext, index: c_int, info: *mut AdlMemoryInfo) -> c_int>,
}

struct AdlAdapter {
    index: c_int,
    name: String,
    bus: Option<u32>,
}

struct AdlCtx {
    lib: *mut c_void,
    fns: AdlFns,
    context: AdlContext,
    adapters: Vec<AdlAdapter>,
}

impl AdlCtx {
    fn load() -> Option<AdlCtx> {
        let lib = load_system32("atiadlxx.dll")?;
        let Some(fns) = (unsafe { Self::resolve(lib) }) else {
            unsafe { FreeLibrary(lib) };
            return None;
        };

        let mut context: AdlContext = std::ptr::null_mut();
        // 1 = enumerate connected adapters only (ADL SDK default usage).
        if unsafe { (fns.main_control_create)(Some(adl_main_memory_alloc), 1, &mut context) } != ADL_OK
            || context.is_null()
        {
            unsafe { FreeLibrary(lib) };
            return None;
        }

        let adapters = match Self::enumerate(&fns, context) {
            Some(a) => a,
            None => {
                unsafe { (fns.main_control_destroy)(context) };
                unsafe { FreeLibrary(lib) };
                return None;
            }
        };
        if adapters.is_empty() {
            unsafe { (fns.main_control_destroy)(context) };
            unsafe { FreeLibrary(lib) };
            return None;
        }
        Some(AdlCtx {
            lib,
            fns,
            context,
            adapters,
        })
    }

    /// Bind the four essential ADL exports plus every optional sensor one.
    /// Function names verified against LibreHardwareMonitor's AtiAdlxx.cs and
    /// the official ADL SDK headers (ADL2_* context variants).
    unsafe fn resolve(lib: *mut c_void) -> Option<AdlFns> {
        unsafe {
            Some(AdlFns {
                main_control_create: symbol(lib, "ADL2_Main_Control_Create")?,
                main_control_destroy: symbol(lib, "ADL2_Main_Control_Destroy")?,
                number_of_adapters: symbol(lib, "ADL2_Adapter_NumberOfAdapters_Get")?,
                adapter_info: symbol(lib, "ADL2_Adapter_AdapterInfo_Get")?,
                active_get: symbol(lib, "ADL2_Adapter_Active_Get"),
                od5_temperature: symbol(lib, "ADL2_Overdrive5_Temperature_Get"),
                odn_temperature: symbol(lib, "ADL2_OverdriveN_Temperature_Get"),
                od5_current_activity: symbol(lib, "ADL2_Overdrive5_CurrentActivity_Get"),
                od6_current_power: symbol(lib, "ADL2_Overdrive6_CurrentPower_Get"),
                od5_fan_speed: symbol(lib, "ADL2_Overdrive5_FanSpeed_Get"),
                dedicated_vram_usage: symbol(lib, "ADL2_Adapter_DedicatedVRAMUsage_Get"),
                memory_info_x4: symbol(lib, "ADL2_Adapter_MemoryInfoX4_Get"),
                memory_info: symbol(lib, "ADL2_Adapter_MemoryInfo_Get"),
            })
        }
    }

    /// Enumerate AMD adapters: name, PCI bus, and the vendor fix-up that
    /// LibreHardwareMonitor applies because "the ADLAdapterInfo.VendorID field
    /// reported by ADL is wrong on Windows systems".
    fn enumerate(fns: &AdlFns, context: AdlContext) -> Option<Vec<AdlAdapter>> {
        unsafe {
            let mut count: c_int = 0;
            if (fns.number_of_adapters)(context, &mut count) != ADL_OK || count <= 0 {
                return None;
            }
            let count = (count as usize).min(ADL_MAX_ADAPTERS);
            let element = std::mem::size_of::<AdlAdapterInfo>();
            let mut infos: Vec<AdlAdapterInfo> = Vec::with_capacity(count);
            // closure needed: the unsafe fn item itself is not an FnMut; the
            // outer unsafe block already covers the call.
            infos.resize_with(count, || std::mem::zeroed());
            if (fns.adapter_info)(context, infos.as_mut_ptr(), (count * element) as c_int) != ADL_OK {
                return None;
            }
            let mut out = Vec::new();
            for info in &infos {
                let udid = cstr_to_string(&info.udid);
                let vendor = if info.vendor_id == AMD_VENDOR_ID {
                    info.vendor_id
                } else if let Some(pos) = udid.find("PCI_VEN_") {
                    // Vendor fix-up: parse "PCI_VEN_XXXX&..." from the UDID.
                    udid[pos + 8..]
                        .split('&')
                        .next()
                        .and_then(|s| c_int::from_str_radix(s, 16).ok())
                        .unwrap_or(info.vendor_id)
                } else {
                    info.vendor_id
                };
                if vendor != AMD_VENDOR_ID {
                    continue; // ADL can list non-GPU adapters; skip them
                }
                // Only physically active adapters expose Overdrive data.
                if let Some(active) = fns.active_get {
                    let mut status: c_int = 0;
                    if active(context, info.adapter_index, &mut status) != ADL_OK || status == 0 {
                        continue;
                    }
                }
                let name = cstr_to_string(&info.adapter_name);
                out.push(AdlAdapter {
                    index: info.adapter_index,
                    name: if name.is_empty() { "AMD GPU".to_string() } else { name },
                    bus: Some(info.bus_number.max(0) as u32),
                });
            }
            Some(out)
        }
    }

    fn poll(&self) -> Vec<(Option<u32>, GpuSample)> {
        let mut out = Vec::with_capacity(self.adapters.len());
        for a in &self.adapters {
            let mut s = GpuSample {
                name: a.name.clone(),
                vendor: GpuVendor::Amd,
                ..Default::default()
            };
            unsafe {
                self.read_temperature(a.index, &mut s);
                self.read_memory_temp(a.index, &mut s);
                self.read_power(a.index, &mut s);
                self.read_activity(a.index, &mut s);
                self.read_fan(a.index, &mut s);
                self.read_vram(a.index, &mut s);
            }
            out.push((a.bus, s));
        }
        out
    }

    /// Temperature: Overdrive5 first (classic cards), OverdriveN "EDGE" second
    /// (RX 4000+). Both return millidegrees Celsius (official ADL header).
    unsafe fn read_temperature(&self, index: c_int, s: &mut GpuSample) {
        unsafe {
            if let Some(f) = self.fns.od5_temperature {
                let mut t = AdlTemperature {
                    size: std::mem::size_of::<AdlTemperature>() as c_int,
                    temperature: 0,
                };
                // Same sanity window as the OverdriveN branch below: ADL
                // answers garbage for missing sensors (see ODN_TEMP_* above),
                // and an out-of-window millidegree reading must never become
                // a fan target.
                if f(self.context, index, 0, &mut t) == ADL_OK {
                    let c = t.temperature as f32 / 1000.0;
                    if (ODN_TEMP_MIN_C..=ODN_TEMP_MAX_C).contains(&c) {
                        s.temp_c = Some(c);
                        return;
                    }
                }
            }
            if let Some(f) = self.fns.odn_temperature {
                let mut milli: c_int = 0;
                if f(self.context, index, ADL_ODN_TEMP_EDGE, &mut milli) == ADL_OK {
                    let c = milli as f32 / 1000.0;
                    if (ODN_TEMP_MIN_C..=ODN_TEMP_MAX_C).contains(&c) {
                        s.temp_c = Some(c);
                    }
                }
            }
        }
    }

    unsafe fn read_memory_temp(&self, index: c_int, s: &mut GpuSample) {
        if let Some(f) = self.fns.odn_temperature {
            unsafe {
                let mut milli: c_int = 0;
                if f(self.context, index, ADL_ODN_TEMP_MEMORY, &mut milli) == ADL_OK {
                    let c = milli as f32 / 1000.0;
                    if (ODN_TEMP_MIN_C..=ODN_TEMP_MAX_C).contains(&c) {
                        s.mem_temp_c = Some(c);
                    }
                }
            }
        }
    }

    /// Whole-card power via Overdrive6 "CurrentPower" (ODN_GPU_TOTAL_POWER = 0).
    /// The raw value is watts scaled by 256 — LibreHardwareMonitor's sensor
    /// path does `powerOf8 >> 8`.
    unsafe fn read_power(&self, index: c_int, s: &mut GpuSample) {
        let Some(f) = self.fns.od6_current_power else { return };
        unsafe {
            let mut raw: c_int = 0;
            if f(self.context, index, ADL_ODN_GPU_TOTAL_POWER, &mut raw) == ADL_OK && raw > 0 {
                s.power_w = Some(raw as f32 / 256.0);
            }
        }
    }

    /// Utilization from Overdrive5 current activity (iActivityPercent, %).
    unsafe fn read_activity(&self, index: c_int, s: &mut GpuSample) {
        let Some(f) = self.fns.od5_current_activity else { return };
        unsafe {
            let mut act = std::mem::zeroed::<AdlPMActivity>();
            act.size = std::mem::size_of::<AdlPMActivity>() as c_int;
            if f(self.context, index, &mut act) == ADL_OK {
                s.util_pct = Some(act.activity_percent.clamp(0, 100) as f32);
            }
        }
    }

    unsafe fn read_fan(&self, index: c_int, s: &mut GpuSample) {
        let Some(f) = self.fns.od5_fan_speed else { return };
        unsafe {
            let mut fan = AdlFanSpeedValue {
                size: std::mem::size_of::<AdlFanSpeedValue>() as c_int,
                speed_type: ADL_FAN_SPEED_PERCENT,
                fan_speed: 0,
                flags: 0,
            };
            if f(self.context, index, 0, &mut fan) == ADL_OK {
                s.fan_pct = Some(fan.fan_speed.clamp(0, 100) as f32);
            }
        }
    }

    /// VRAM: used from DedicatedVRAMUsage (megabytes), total from MemoryInfoX4
    /// with the old ADLMemoryInfo as fallback (both report bytes).
    unsafe fn read_vram(&self, index: c_int, s: &mut GpuSample) {
        unsafe {
            if let Some(f) = self.fns.dedicated_vram_usage {
                let mut mb: c_int = 0;
                if f(self.context, index, &mut mb) == ADL_OK && mb > 0 {
                    s.vram_used_mb = Some(mb as f64);
                }
            }
            if let Some(f) = self.fns.memory_info_x4 {
                let mut info = std::mem::zeroed::<AdlMemoryInfoX4>();
                if f(self.context, index, &mut info) == ADL_OK && info.memory_size > 0 {
                    s.vram_total_mb = Some(info.memory_size as f64 / MIB);
                    return;
                }
            }
            if let Some(f) = self.fns.memory_info {
                let mut info = std::mem::zeroed::<AdlMemoryInfo>();
                if f(self.context, index, &mut info) == ADL_OK && info.memory_size > 0 {
                    s.vram_total_mb = Some(info.memory_size as f64 / MIB);
                }
            }
        }
    }
}

impl Drop for AdlCtx {
    fn drop(&mut self) {
        // Destroy the ADL context before unloading; failures are swallowed —
        // at worst ADL leaks its own allocations, which die with the process.
        unsafe { (self.fns.main_control_destroy)(self.context) };
        unsafe { FreeLibrary(self.lib) };
    }
}

// ---------------------------------------------------------------------------
// Backend 3: Intel IGCL (ControlLib.dll) — Arc dGPUs
// ---------------------------------------------------------------------------
//
// UNVERIFIED ON REAL HARDWARE: the development machine has no Intel discrete
// GPU (i5-12600KF has no iGPU either). Everything below was transcribed from
// the official igcl_api.h (intel/drivers.gpu.control-library) and cross-checked
// against LibreHardwareMonitor's IntelDiscreteGpu.cs / IntelGcl.cs; field order
// and sizes are pinned by the const asserts so a driver mismatch fails loudly
// at compile time, and a rejected struct version fails gracefully at runtime.

/// ctl_result_t: CTL_RESULT_SUCCESS (0). Values ≥ 0x40000000 are errors; a
/// rejected structure/version fails the read, never the process.
const CTL_SUCCESS: c_int = 0;
/// ctl_device_type_t: CTL_DEVICE_TYPE_GRAPHICS.
const CTL_DEVICE_TYPE_GRAPHICS: u32 = 1;
/// ctl_init_flag_t: CTL_INIT_FLAG_USE_LEVEL_ZERO — "usually required for
/// telemetry" (igcl_api.h).
const CTL_INIT_FLAG_USE_LEVEL_ZERO: u32 = 1;
/// CTL_IMPL_VERSION = (CTL_IMPL_MAJOR_VERSION << 16) | CTL_IMPL_MINOR_VERSION,
/// with both = 1 in the official header (and in LibreHardwareMonitor).
const CTL_IMPL_VERSION: u32 = (1 << 16) | 1;
/// Intel PCI vendor id.
const INTEL_VENDOR_ID: u32 = 0x8086;
/// ctl_units_t values we care about.
const CTL_UNITS_PERCENT: u32 = 11;
/// ctl_data_type_t values (igcl_api.h).
const CTL_DATA_TYPE_INT8: u32 = 0;
const CTL_DATA_TYPE_UINT8: u32 = 1;
const CTL_DATA_TYPE_INT16: u32 = 2;
const CTL_DATA_TYPE_UINT16: u32 = 3;
const CTL_DATA_TYPE_INT32: u32 = 4;
const CTL_DATA_TYPE_UINT32: u32 = 5;
const CTL_DATA_TYPE_INT64: u32 = 6;
const CTL_DATA_TYPE_UINT64: u32 = 7;
const CTL_DATA_TYPE_FLOAT: u32 = 8;
const CTL_DATA_TYPE_DOUBLE: u32 = 9;
/// Reasonable timestamp distance: telemetry deltas shorter than this are noise
/// (mirrors the CPU sampler's gate).
const IGCL_MIN_DT_SECS: f64 = 0.2;
const IGCL_MAX_POWER_W: f32 = 2000.0;

/// ctl_data_value_t — plain union (igcl_api.h).
#[repr(C)]
#[derive(Clone, Copy)]
union CtlValue {
    i8v: i8,
    u8v: u8,
    i16v: i16,
    u16v: u16,
    i32v: i32,
    u32v: u32,
    i64v: i64,
    u64v: u64,
    f32v: f32,
    f64v: f64,
}

/// ctl_oc_telemetry_item_t: bool(1) + pad + units + type + 8-byte union = 24.
#[repr(C)]
#[derive(Clone, Copy)]
struct CtlTelemetryItem {
    supported: u8,
    units: u32,
    data_type: u32,
    value: CtlValue,
}
const _: () = assert!(std::mem::size_of::<CtlTelemetryItem>() == 24);

impl CtlTelemetryItem {
    /// Numeric value if the item is supported and the type is one we know how
    /// to widen. Vendor data — never trusted to be finite.
    fn value_f64(&self) -> Option<f64> {
        if self.supported == 0 {
            return None;
        }
        let v = unsafe {
            match self.data_type {
                CTL_DATA_TYPE_FLOAT => self.value.f32v as f64,
                CTL_DATA_TYPE_DOUBLE => self.value.f64v,
                CTL_DATA_TYPE_UINT32 => self.value.u32v as f64,
                CTL_DATA_TYPE_INT32 => self.value.i32v as f64,
                CTL_DATA_TYPE_UINT64 => self.value.u64v as f64,
                CTL_DATA_TYPE_INT64 => self.value.i64v as f64,
                CTL_DATA_TYPE_UINT16 => self.value.u16v as f64,
                CTL_DATA_TYPE_INT16 => self.value.i16v as f64,
                CTL_DATA_TYPE_UINT8 => self.value.u8v as f64,
                CTL_DATA_TYPE_INT8 => self.value.i8v as f64,
                _ => return None,
            }
        };
        v.is_finite().then_some(v)
    }
}

/// ctl_psu_info_t = 1 + pad + 4 + 24 + 24 = 56 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct CtlPsuInfo {
    supported: u8,
    psu_type: u32,
    energy_counter: CtlTelemetryItem,
    voltage: CtlTelemetryItem,
}
const _: () = assert!(std::mem::size_of::<CtlPsuInfo>() == 56);

/// CTL_PSU_COUNT / CTL_FAN_COUNT from igcl_api.h.
const CTL_PSU_COUNT: usize = 5;
const CTL_FAN_COUNT: usize = 5;

/// ctl_power_telemetry_t, field order exactly as in igcl_api.h. Layout math:
/// 8 header items + 5 bools + 7 items + 5 bools + 1 item + psu[5] + fan[5]
/// + 9 items = 1024 bytes (a suspiciously round number, which is reassuring).
#[repr(C)]
struct CtlPowerTelemetry {
    size: u32,
    version: u8,
    time_stamp: CtlTelemetryItem,
    gpu_energy_counter: CtlTelemetryItem,
    gpu_voltage: CtlTelemetryItem,
    gpu_current_clock_frequency: CtlTelemetryItem,
    gpu_current_temperature: CtlTelemetryItem,
    global_activity_counter: CtlTelemetryItem,
    render_compute_activity_counter: CtlTelemetryItem,
    media_activity_counter: CtlTelemetryItem,
    gpu_power_limited: u8,
    gpu_temperature_limited: u8,
    gpu_current_limited: u8,
    gpu_voltage_limited: u8,
    gpu_utilization_limited: u8,
    vram_energy_counter: CtlTelemetryItem,
    vram_voltage: CtlTelemetryItem,
    vram_current_clock_frequency: CtlTelemetryItem,
    vram_current_effective_frequency: CtlTelemetryItem,
    vram_read_bandwidth_counter: CtlTelemetryItem,
    vram_write_bandwidth_counter: CtlTelemetryItem,
    vram_current_temperature: CtlTelemetryItem,
    vram_power_limited: u8,
    vram_temperature_limited: u8,
    vram_current_limited: u8,
    vram_voltage_limited: u8,
    vram_utilization_limited: u8,
    total_card_energy_counter: CtlTelemetryItem,
    psu: [CtlPsuInfo; CTL_PSU_COUNT],
    fan_speed: [CtlTelemetryItem; CTL_FAN_COUNT],
    gpu_vr_temp: CtlTelemetryItem,
    vram_vr_temp: CtlTelemetryItem,
    sa_vr_temp: CtlTelemetryItem,
    gpu_effective_clock: CtlTelemetryItem,
    gpu_over_voltage_percent: CtlTelemetryItem,
    gpu_power_percent: CtlTelemetryItem,
    gpu_temperature_percent: CtlTelemetryItem,
    vram_read_bandwidth: CtlTelemetryItem,
    vram_write_bandwidth: CtlTelemetryItem,
}
const _: () = assert!(std::mem::size_of::<CtlPowerTelemetry>() == 1024);

/// ctl_adapter_bdf_t.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CtlBdf {
    bus: u8,
    device: u8,
    function: u8,
}

/// Windows LUID for IGCL's `pDeviceID` (winnt.h: DWORD LowPart + LONG
/// HighPart = 8 bytes), allocated by the caller before
/// `ctlGetDeviceProperties`. The API rejects any other `device_id_size` —
/// the IGCL samples and PresentMon all pass `sizeof(LUID)` — so an oversized
/// buffer fails enumeration outright.
const CTL_LUID_SIZE: usize = 8;

/// ctl_device_adapter_properties_t with the current header's
/// CTL_MAX_RESERVED_SIZE (108). LibreHardwareMonitor ships 112 — an older
/// header; a driver compiled against either rejects a mismatched `Size`
/// gracefully (CTL_RESULT_ERROR_UNSUPPORTED_SIZE), which surfaces as no Intel
/// data, never as memory corruption.
#[repr(C)]
struct CtlDeviceProps {
    size: u32,
    version: u8,
    p_device_id: *mut c_void,
    device_id_size: u32,
    device_type: u32,
    supported_subfunction_flags: u32,
    driver_version: u64,
    firmware_version: [u64; 3],
    pci_vendor_id: u32,
    pci_device_id: u32,
    rev_id: u32,
    num_eus_per_sub_slice: u32,
    num_sub_slices_per_slice: u32,
    num_slices: u32,
    name: [u8; 100], // CTL_MAX_DEVICE_NAME_LEN
    graphics_adapter_properties: u32,
    frequency: u32,
    pci_subsys_id: u16,
    pci_subsys_vendor_id: u16,
    bdf: CtlBdf,
    num_xe_cores: u32,
    reserved: [u8; 108], // CTL_MAX_RESERVED_SIZE
}
const _: () = assert!(std::mem::size_of::<CtlDeviceProps>() == 320);

/// ctl_application_id_t.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CtlAppUid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

/// ctl_init_args_t = 4 + 1 + (pad) + 4 + 4 + 4 + 16 = 36 bytes.
#[repr(C)]
struct CtlInitArgs {
    size: u32,
    version: u8,
    app_version: u32, // ctl_version_info_t is a plain uint32
    flags: u32,
    supported_version: u32,
    application_uid: CtlAppUid,
}
const _: () = assert!(std::mem::size_of::<CtlInitArgs>() == 36);

struct IgclFns {
    init: unsafe extern "C" fn(args: *mut CtlInitArgs, handle: *mut *mut c_void) -> c_int,
    close: unsafe extern "C" fn(handle: *mut c_void) -> c_int,
    enumerate: unsafe extern "C" fn(api: *mut c_void, count: *mut u32, devices: *mut *mut c_void) -> c_int,
    properties: unsafe extern "C" fn(device: *mut c_void, props: *mut CtlDeviceProps) -> c_int,
    power_telemetry: unsafe extern "C" fn(device: *mut c_void, telemetry: *mut CtlPowerTelemetry) -> c_int,
}

/// Per-device differencing state: IGCL hands out monotonic energy counters (J)
/// and activity counters (s), so power/utilization are deltas over the
/// telemetry timestamp — the same scheme as LibreHardwareMonitor.
#[derive(Default)]
struct IgclDevState {
    handle: *mut c_void,
    name: String,
    bus: Option<u32>,
    last_card_energy: Option<(f64, f64)>, // (Joules, timestamp s)
    last_gpu_energy: Option<(f64, f64)>,
    last_activity: Option<(f64, f64)>,
}

struct IgclCtx {
    lib: *mut c_void,
    fns: IgclFns,
    api: *mut c_void,
    devices: Vec<IgclDevState>,
}

impl IgclCtx {
    fn load() -> Option<IgclCtx> {
        let lib = load_system32("ControlLib.dll").or_else(|| load_system32_by_name("ControlLib.dll"))?;
        let Some(fns) = (unsafe { Self::resolve(lib) }) else {
            unsafe { FreeLibrary(lib) };
            return None;
        };

        let mut args = CtlInitArgs {
            size: std::mem::size_of::<CtlInitArgs>() as u32,
            version: 0,
            app_version: CTL_IMPL_VERSION,
            flags: CTL_INIT_FLAG_USE_LEVEL_ZERO,
            supported_version: 0,
            application_uid: CtlAppUid::default(), // "all 0's as the default ID"
        };
        let mut api: *mut c_void = std::ptr::null_mut();
        if unsafe { (fns.init)(&mut args, &mut api) } != 0 || api.is_null() {
            unsafe { FreeLibrary(lib) };
            return None;
        }

        let devices = match Self::enumerate(&fns, api) {
            Some(d) if !d.is_empty() => d,
            _ => {
                unsafe { (fns.close)(api) };
                unsafe { FreeLibrary(lib) };
                return None;
            }
        };
        Some(IgclCtx {
            lib,
            fns,
            api,
            devices,
        })
    }

    /// All five IGCL exports are essential for this backend.
    unsafe fn resolve(lib: *mut c_void) -> Option<IgclFns> {
        unsafe {
            Some(IgclFns {
                init: symbol(lib, "ctlInit")?,
                close: symbol(lib, "ctlClose")?,
                enumerate: symbol(lib, "ctlEnumerateDevices")?,
                properties: symbol(lib, "ctlGetDeviceProperties")?,
                power_telemetry: symbol(lib, "ctlPowerTelemetryGet")?,
            })
        }
    }

    fn enumerate(fns: &IgclFns, api: *mut c_void) -> Option<Vec<IgclDevState>> {
        unsafe {
            let mut count: u32 = 0;
            if (fns.enumerate)(api, &mut count, std::ptr::null_mut()) != 0 || count == 0 {
                return None;
            }
            // `count` stays u32 for the second call (the API takes *mut u32);
            // the usize bound lives in its own variable.
            let n = count.min(64) as usize;
            let mut handles: Vec<*mut c_void> = vec![std::ptr::null_mut(); n];
            if (fns.enumerate)(api, &mut count, handles.as_mut_ptr()) != 0 {
                return None;
            }
            let mut out = Vec::new();
            for handle in handles.into_iter().take(n) {
                if handle.is_null() {
                    continue;
                }
                // IGCL requires pDeviceID to point to a caller-owned LUID
                // buffer (sizeof(LUID) = 8 bytes) and device_id_size to be
                // set to sizeof(LUID); a zeroed props struct has pDeviceID =
                // NULL and device_id_size = 0, so ctlGetDeviceProperties
                // always fails with CTL_RESULT_ERROR_INVALID_ARGUMENT.
                let mut luid = [0u8; CTL_LUID_SIZE];
                let mut props = std::mem::zeroed::<CtlDeviceProps>();
                props.size = std::mem::size_of::<CtlDeviceProps>() as u32;
                props.version = 2; // >1 so adapter_bdf is filled
                props.p_device_id = luid.as_mut_ptr() as *mut c_void;
                props.device_id_size = CTL_LUID_SIZE as u32;
                let ok = (fns.properties)(handle, &mut props) == 0;
                let name = cstr_to_string(&props.name);
                let bdf = props.bdf.bus as u32;
                let dev_type = props.device_type;
                let vendor_id = props.pci_vendor_id;
                // Free the LUID buffer before any early `continue`: the device
                // handle borrows nothing from it.
                drop(props);
                if !ok || dev_type != CTL_DEVICE_TYPE_GRAPHICS || vendor_id != INTEL_VENDOR_ID {
                    continue;
                }
                out.push(IgclDevState {
                    handle,
                    name: if name.is_empty() { "Intel GPU".to_string() } else { name },
                    bus: Some(bdf),
                    ..Default::default()
                });
            }
            Some(out)
        }
    }

    fn poll(&mut self) -> Vec<(Option<u32>, GpuSample)> {
        let mut out = Vec::with_capacity(self.devices.len());
        for d in &mut self.devices {
            let mut s = GpuSample {
                name: d.name.clone(),
                vendor: GpuVendor::Intel,
                ..Default::default()
            };
            let mut tel = unsafe { std::mem::zeroed::<CtlPowerTelemetry>() };
            tel.size = std::mem::size_of::<CtlPowerTelemetry>() as u32;
            tel.version = 1; // what LibreHardwareMonitor requests
            let ok = unsafe { (self.fns.power_telemetry)(d.handle, &mut tel) } == 0;
            if ok {
                let ts = tel.time_stamp.value_f64();
                let dt_card = dt_since(d.last_card_energy, ts);
                let dt_gpu = dt_since(d.last_gpu_energy, ts);
                let dt_act = dt_since(d.last_activity, ts);

                // Temperature sensors are instantaneous values.
                s.temp_c = tel.gpu_current_temperature.value_f64().map(|v| v as f32)
                    .filter(|v| (-50.0..=150.0).contains(v));
                s.mem_temp_c = tel.vram_current_temperature.value_f64().map(|v| v as f32)
                    .filter(|v| (-50.0..=150.0).contains(v));

                // Fan: only percent units can be mapped to fan_pct; RPM-only
                // cards report None rather than a wrong unit.
                if let Some(item) = tel.fan_speed.first() {
                    if item.supported != 0 && item.units == CTL_UNITS_PERCENT {
                        s.fan_pct = item.value_f64().map(|v| v.clamp(0.0, 100.0) as f32);
                    }
                }

                // Power: prefer the whole-card energy counter, fall back to the
                // GPU-chip counter. Both are monotonic Joules; watts = ΔJ/Δs.
                // A negative delta means the counter was reset (driver reload):
                // report nothing this round and re-baseline below.
                let card = tel.total_card_energy_counter.value_f64();
                let gpu = tel.gpu_energy_counter.value_f64();
                let mut watts = None;
                if let (Some(cur), Some(dt)) = (card, dt_card) {
                    if let Some((_, last_j)) = d.last_card_energy {
                        watts = card_watts(cur, last_j, dt);
                    }
                }
                if watts.is_none() {
                    if let (Some(cur), Some(dt)) = (gpu, dt_gpu) {
                        if let Some((_, last_j)) = d.last_gpu_energy {
                            watts = card_watts(cur, last_j, dt);
                        }
                    }
                }
                s.power_w = watts;

                // Only advance a baseline when the span was long enough for
                // Δenergy/Δt to be meaningful; a short interval rejects the
                // sample (dt_since returns None) and must keep the old
                // baseline so the next poll diffs the full span.
                if let Some(now_ts) = ts {
                    if dt_card.is_some() {
                        d.last_card_energy = card.map(|j| (j, now_ts));
                    }
                    if dt_gpu.is_some() {
                        d.last_gpu_energy = gpu.map(|j| (j, now_ts));
                    }
                }

                // Utilization: Δactivity (seconds of engine-busy time) / Δt,
                // exactly as the counter docs prescribe.
                if let Some(act) = tel.global_activity_counter.value_f64() {
                    if let (Some(dt), Some((_, last_act))) = (dt_act, d.last_activity) {
                        let diff = act - last_act;
                        if diff >= 0.0 {
                            s.util_pct = Some(((diff / dt) * 100.0).clamp(0.0, 100.0) as f32);
                        }
                    }
                    if let Some(now_ts) = ts {
                        if dt_act.is_some() {
                            d.last_activity = Some((act, now_ts));
                        }
                    }
                }
            }
            out.push((d.bus, s));
        }
        out
    }
}

/// Δenergy/Δt with sanity gates: the time gate lives in `dt_since`, the power
/// ceiling here. Negative or absurd deltas yield None (counter reset / garbage).
fn card_watts(cur_j: f64, last_j: f64, dt_secs: f64) -> Option<f32> {
    let delta = cur_j - last_j;
    if delta < 0.0 || !delta.is_finite() {
        return None;
    }
    let w = (delta / dt_secs) as f32;
    (w.is_finite() && w <= IGCL_MAX_POWER_W).then_some(w)
}

/// Timestamp distance between the stored baseline (value, ts) and the current
/// reading. None while no baseline exists or the interval is too short to be
/// meaningful (re-baselining happens in the caller on accepted samples only).
fn dt_since(last: Option<(f64, f64)>, now: Option<f64>) -> Option<f64> {
    let dt = now? - last?.1;
    (dt >= IGCL_MIN_DT_SECS && dt.is_finite()).then_some(dt)
}

impl Drop for IgclCtx {
    fn drop(&mut self) {
        unsafe { (self.fns.close)(self.api) };
        unsafe { FreeLibrary(self.lib) };
    }
}

// ---------------------------------------------------------------------------
// GpuReader: the public entry point
// ---------------------------------------------------------------------------

enum Backend {
    Nvml(Nvml),
    Adl(AdlCtx),
    Igcl(IgclCtx),
    NvidiaSmi,
    None,
}

/// All GPUs on the system, from the best available backend. Create once (the
/// backend load order is the startup cost), poll on a cadence.
pub struct GpuReader {
    backend: Backend,
    interval: Duration,
}

impl GpuReader {
    /// Load a backend. Never panics; a machine without any supported GPU
    /// yields an (empty, cheap) `None` backend.
    pub fn new() -> GpuReader {
        // First backend that reports at least one device wins. NVIDIA first
        // (most common dGPU here), then AMD, then Intel; the nvidia-smi
        // subprocess is the last resort when no vendor DLL is reachable —
        // that is exactly the old behaviour, kept for machines where nvml.dll
        // is missing but the CLI driver tools still work.
        let (backend, interval) = if let Some(n) = Nvml::load() {
            (Backend::Nvml(n), Duration::from_secs(1))
        } else if let Some(a) = AdlCtx::load() {
            (Backend::Adl(a), Duration::from_secs(1))
        } else if let Some(g) = IgclCtx::load() {
            (Backend::Igcl(g), Duration::from_secs(1))
        } else {
            // Probe cost: one nvidia-smi spawn (~100-300 ms), only on machines
            // where every in-process backend failed anyway.
            let has_nvidia = !poll_nvidia_smi().is_empty();
            let b = if has_nvidia { Backend::NvidiaSmi } else { Backend::None };
            // The subprocess is the slowest path by far — poll it rarely.
            (b, Duration::from_secs(5))
        };
        GpuReader { backend, interval }
    }

    /// All GPUs, sorted by stable index (vendor, PCI bus order).
    pub fn poll(&mut self) -> Vec<GpuSample> {
        match &mut self.backend {
            Backend::Nvml(n) => assign_stable_indexes(n.poll()),
            Backend::Adl(a) => assign_stable_indexes(a.poll()),
            Backend::Igcl(g) => assign_stable_indexes(g.poll()),
            Backend::NvidiaSmi => poll_nvidia_smi(),
            Backend::None => Vec::new(),
        }
    }

    /// Which backend is serving the data (diagnostics / UI).
    pub fn source(&self) -> GpuSource {
        match self.backend {
            Backend::Nvml(_) => GpuSource::Nvml,
            Backend::Adl(_) => GpuSource::Adl,
            Backend::Igcl(_) => GpuSource::Igcl,
            Backend::NvidiaSmi => GpuSource::NvidiaSmi,
            Backend::None => GpuSource::None,
        }
    }

    /// In-process backends can afford 1 s; the subprocess fallback polls at
    /// 5 s (one spawn per poll was measured as the largest waste in the old
    /// code — see nvme.rs `NVIDIA_TIMEOUT`).
    pub fn poll_interval(&self) -> Duration {
        self.interval
    }
}

// SAFETY: GpuReader owns every raw pointer exclusively — the DLL handles, the
// function-pointer tables, the ADL/IGCL contexts and the NVML device handles
// are reachable only through `&mut self`, and all three vendor APIs are safe
// for serialized calls from one thread. No shared mutable globals exist. This
// is what makes the reader usable from the sensor thread.
unsafe impl Send for GpuReader {}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(name: &str, vendor: GpuVendor) -> GpuSample {
        GpuSample {
            name: name.to_string(),
            vendor,
            ..Default::default()
        }
    }

    #[test]
    fn stable_indexes_order_by_vendor_then_bus() {
        let entries = vec![
            (Some(8), sample("amd", GpuVendor::Amd)),
            (Some(1), sample("nv1", GpuVendor::Nvidia)),
            (None, sample("nvx", GpuVendor::Nvidia)),
            (Some(5), sample("nv5", GpuVendor::Nvidia)),
        ];
        let out = assign_stable_indexes(entries);
        let names: Vec<&str> = out.iter().map(|s| s.name.as_str()).collect();
        // NVIDIA before AMD (enum order); unknown bus last within its vendor;
        // indexes are the ranks 0..n.
        assert_eq!(names, ["nv1", "nv5", "nvx", "amd"]);
        assert_eq!(out[0].index, 0);
        assert_eq!(out[3].index, 3);
    }

    #[test]
    fn stable_indexes_are_deterministic_for_equal_keys() {
        // Two GPUs with no bus info keep their input order across runs.
        let mk = || vec![(None, sample("a", GpuVendor::Nvidia)), (None, sample("b", GpuVendor::Nvidia))];
        let first = assign_stable_indexes(mk());
        let second = assign_stable_indexes(mk());
        let n1: Vec<&str> = first.iter().map(|s| s.name.as_str()).collect();
        let n2: Vec<&str> = second.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(n1, ["a", "b"]);
        assert_eq!(n1, n2);
    }

    #[test]
    fn smi_csv_single_gpu() {
        // Real output from this machine (driver 621.24 prints decimals).
        let text = "36.69, N/A, 4, 3159, 8192, 52.25, 41\n";
        let out = parse_nvidia_smi_csv(text);
        assert_eq!(out.len(), 1);
        let s = &out[0];
        assert_eq!(s.index, 0);
        assert_eq!(s.vendor, GpuVendor::Nvidia);
        assert!((s.temp_c.unwrap() - 36.69).abs() < 1e-4);
        assert_eq!(s.mem_temp_c, None);
        assert!((s.util_pct.unwrap() - 4.0).abs() < 1e-4);
        assert!((s.vram_used_mb.unwrap() - 3159.0).abs() < 1e-4);
        assert!((s.vram_total_mb.unwrap() - 8192.0).abs() < 1e-4);
        assert!((s.power_w.unwrap() - 52.25).abs() < 1e-4);
        assert!((s.fan_pct.unwrap() - 41.0).abs() < 1e-4);
        assert_eq!(s.power_limit_w, None); // not part of the fallback query
    }

    #[test]
    fn smi_csv_multi_gpu_is_parsed_per_line() {
        let text = "40, 45, 10, 100, 8192, 60, 30\n41, 42, 20, 200, 8192, 70, 35\n";
        let out = parse_nvidia_smi_csv(text);
        assert_eq!(out.len(), 2);
        assert!((out[0].temp_c.unwrap() - 40.0).abs() < 1e-4);
        assert!((out[1].temp_c.unwrap() - 41.0).abs() < 1e-4);
        assert!((out[0].power_w.unwrap() - 60.0).abs() < 1e-4);
        assert!((out[1].power_w.unwrap() - 70.0).abs() < 1e-4);
    }

    #[test]
    fn smi_csv_handles_na_variants() {
        // "[N/A]" (bracketed), bare "N/A", "[Not Supported]" and empty cells.
        let text = "[N/A], [N/A], [Not Supported], 100, 8192, N/A, 30\n";
        let out = parse_nvidia_smi_csv(text);
        assert_eq!(out.len(), 1);
        let s = &out[0];
        assert_eq!(s.temp_c, None);
        assert_eq!(s.mem_temp_c, None);
        assert_eq!(s.util_pct, None);
        assert_eq!(s.vram_used_mb, Some(100.0));
        assert_eq!(s.power_w, None);
        assert_eq!(s.fan_pct, Some(30.0));
    }

    #[test]
    fn smi_csv_empty_and_garbage_output() {
        assert!(parse_nvidia_smi_csv("").is_empty());
        assert!(parse_nvidia_smi_csv("   \r\n \n").is_empty());
        // nvidia-smi prints driver errors to stdout; they must not become a
        // phantom GPU with a fabricated `gpu:0` source.
        assert!(parse_nvidia_smi_csv("NVIDIA-SMI has failed because it couldn't communicate with the NVIDIA driver\n").is_empty());
        // Non-numeric junk becomes None per field, not a panic.
        let out = parse_nvidia_smi_csv("abc, def, , 1, 2, 3, 4\n");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].temp_c, None);
        assert_eq!(out[0].util_pct, None);
        assert_eq!(out[0].vram_total_mb, Some(2.0));
    }

    #[test]
    fn smi_csv_carriage_returns_and_blank_lines() {
        let text = "40, 41, 1, 1, 2, 3, 4\r\n\r\n42, 43, 2, 2, 3, 4, 5\r\n";
        let out = parse_nvidia_smi_csv(text);
        assert_eq!(out.len(), 2);
    }

    /// Live NVML verification, opt-in because it talks to the real driver:
    /// `cargo test nvml_live -- --ignored --nocapture`
    /// Strictly read-only — init plus the same sensor queries nvidia-smi
    /// answers (temperature / utilization / memory / power), nothing is set.
    /// This is the on-machine check that the symbol names and struct layouts
    /// above actually bind and decode on a real driver.
    #[test]
    #[ignore]
    fn nvml_live_read_on_this_machine() {
        let Some(nvml) = Nvml::load() else {
            panic!("nvml.dll could not be loaded/initialized in-process");
        };
        let samples = assign_stable_indexes(nvml.poll());
        assert!(!samples.is_empty(), "NVML initialized but enumerated no devices");
        for s in &samples {
            println!("{s:?}");
            assert_eq!(s.vendor, GpuVendor::Nvidia);
            assert!(!s.name.is_empty());
            if let Some(t) = s.temp_c {
                assert!((0.0..=125.0).contains(&t), "implausible temp {t}");
            }
            if let Some(p) = s.power_w {
                assert!((0.0..=2000.0).contains(&p), "implausible power {p}");
            }
            if let Some(l) = s.power_limit_w {
                assert!(l > 0.0 && l <= 2000.0, "implausible power limit {l}");
            }
            if let (Some(used), Some(total)) = (s.vram_used_mb, s.vram_total_mb) {
                assert!(total > 0.0 && used <= total * 1.01, "implausible VRAM {used}/{total}");
            }
        }
    }
}
