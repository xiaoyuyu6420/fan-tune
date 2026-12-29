//! Portions derived from LibreHardwareMonitor (MPL-2.0) — see NOTICE.md.
//! Source: LibreHardwareMonitor master @ 7da52322f125211eb1a0f2a57b09dcb73333a1b1,
//! `LibreHardwareMonitorLib/Hardware/Motherboard/Lpc/Nct677X.cs`,
//! `.../Lpc/LpcIO.cs` and `.../KernelDriver/RawSuperIoRegister.cs`.
//!
//! Nuvoton NCT6779D..NCT6799D SuperIO: detection (LPC PnP space) + hardware
//! monitor register access through the banked index/data window.
//! NCT6683D / NCT6686D / NCT6687D: the same SuperIO detection, with monitor
//! registers reached through the Nuvoton ESIO page window (base+4 page,
//! base+5 index, base+6 data) — see [`AccessKind::Ec`].

use crate::driver::Driver;
use crate::i18n;

/// The application's channel count — the UI, the config and the control engine
/// are built around 7 channels, while NCT668x has 8 writable controls. State
/// arrays are sized to the larger of the two so channel 7 cannot be indexed
/// out of bounds; channels above [`Nct::fan_count`] still have no hardware and
/// writes there are refused (see `set_control_raw`).
pub const FAN_COUNT: usize = 7;
/// Largest writable control count of any supported chip (NCT668x has 8).
pub const MAX_CONTROL_CHANNELS: usize = 8;

/// Largest tachometer slot count of any supported profile (NCT668x exposes
/// 17 fan slots while only 8 of them have a PWM control channel). The
/// per-instance `initial` array is sized from this rather than from
/// [`FAN_COUNT`], which is the application's fixed channel width.
pub const MAX_FAN_SLOTS: usize = 17;

/// How a chip's runtime monitor registers are reached.
///
/// The two families share the SuperIO configuration space but not their
/// runtime window: the LPC family switches a 256-byte bank by writing 0x4E
/// through the index port, while the NCT668x family opens one 256-byte ESIO
/// "page" at base+4 and must release it back to 0xFF after every access.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AccessKind {
    /// NCT6779D..NCT6799D: banked index/data (bank select 0x4E at base+5).
    Lpc,
    /// NCT6683D / NCT6686D / NCT6687D: Nuvoton ESIO page window
    /// (page at base+4, index at base+5, data at base+6).
    Ec,
}

/// NCT668x-only register table. Kept next to [`ChipSpec`] instead of adding
/// columns to every LPC chip.
pub struct EcSpec {
    /// Fixed temperature pairs (no source routing): the integer is at `r`,
    /// bit 7 of `r+1` is the 0.5 °C bit.
    temps: &'static [u16],
    /// Fan registers that use the 13-bit counter formula; all remaining fan
    /// slots read `(high << 8) | low` directly as RPM.
    fan_count: &'static [u16],
    /// Per-control PWM request register (the shared 0xA01 on this family).
    request: &'static [u16],
    /// 14 voltage pairs (high at `r`, low nibble at `r+1`).
    voltages: &'static [u16],
    /// NCT6687D: a 0xFF/0xF8 reading on a count slot means "no fan" -> 0 rpm.
    zero_if_absent: bool,
}

/// One chip's register map. Adding a motherboard means adding data here, not
/// code: every access in this file goes through the spec.
pub struct ChipSpec {
    pub name: &'static str,
    /// false = recognised but must not be driven: either the fan registers are
    /// unknown/different (writing them could poke something else entirely) or
    /// two chips share the same id/revision and cannot be told apart.
    pub usable: bool,
    /// Why it is not usable — shown to the user verbatim.
    pub note: &'static str,
    /// Which runtime access path this chip needs.
    pub access: AccessKind,
    pub fans: usize,
    /// Writable control (PWM) channels. `fans` counts tachometer slots;
    /// NCT668x has 17 fan slots but only 8 controls, so writes and reads of
    /// the PWM registers are bounded by this, not by `fans`.
    pub controls: usize,
    /// 13-bit tach counters (bank 4)
    rpm: &'static [u16],
    /// current PWM output duty, read back (mirror register)
    pwm_out: &'static [u16],
    /// PWM duty command while in manual mode
    pwm_cmd: &'static [u16],
    /// fan control mode register (write 0 = manual/software)
    mode: &'static [u16],
    /// temperature slots: (value_reg, half_reg, half_bit, source_reg);
    /// half_bit < 0 = the register is whole-degree only
    temps: &'static [(u16, u16, i32, u16)],
    /// voltage registers, V = 0.008 x raw
    voltages: &'static [u16],
    /// NCT668x ESIO-only tables; `None` for the LPC family.
    ec: Option<&'static EcSpec>,
}

// ---------- shared by the whole NCT6779D..6799D family ----------
// LHM Nct677X.cs:175-184 (rpm/command/mode/voltage) and :78-80 (pwm mirrors).
static FAM_RPM: [u16; 7] = [0x4B0, 0x4B2, 0x4B4, 0x4B6, 0x4B8, 0x4BA, 0x4CC];
static FAM_CMD: [u16; 7] = [0x109, 0x209, 0x309, 0x809, 0x909, 0xA09, 0xB09];
static FAM_MODE: [u16; 7] = [0x102, 0x202, 0x302, 0x802, 0x902, 0xA02, 0xB02];
/// PWM-output mirrors, older layout (6779D..6796DR, 6701D)
static PWM_OUT_A: [u16; 7] = [0x001, 0x003, 0x011, 0x013, 0x015, 0x017, 0x029];
/// PWM-output mirrors, newer layout (6796DS, 6797D, 6798D, 6799D, 5585D)
static PWM_OUT_B: [u16; 7] = [0x001, 0x003, 0x011, 0x013, 0x015, 0xA09, 0xB09];
static FAM_VOLT: [u16; 16] = [
    0x480, 0x481, 0x482, 0x483, 0x484, 0x485, 0x486, 0x487, 0x488, 0x489, 0x48A, 0x48B, 0x48C,
    0x48D, 0x48E, 0x48F,
];

// ---------- temperature tables ----------
// A slot's real probe is resolved at runtime from its SOURCE register (slots
// are routable — the probe behind a slot is not fixed).
/// Groups A/B: 6791D/6792D/6793D/6795D/6796D/6796DR/6797D/6701D.
/// LHM Nct677X.cs:196-235 (A) and :242-277 (B) — identical for our purposes.
static TEMPS_8: [(u16, u16, i32, u16); 8] = [
    (0x073, 0x074, 7, 0x100),
    (0x075, 0x076, 7, 0x200),
    (0x077, 0x078, 7, 0x300),
    (0x079, 0x07A, 7, 0x800),
    (0x07B, 0x07C, 7, 0x900),
    (0x07D, 0x07E, 7, 0xA00),
    (0x4A0, 0x49E, 6, 0xB00),
    (0x027, 0x000, -1, 0x621),
];
/// Group D adds TSENSOR: 6798D/6799D. LHM Nct677X.cs:283-320.
static TEMPS_9: [(u16, u16, i32, u16); 9] = [
    (0x073, 0x074, 7, 0x100),
    (0x075, 0x076, 7, 0x200),
    (0x077, 0x078, 7, 0x300),
    (0x079, 0x07A, 7, 0x800),
    (0x07B, 0x07C, 7, 0x900),
    (0x07D, 0x07E, 7, 0xA00),
    (0x4A0, 0x49E, 6, 0xB00),
    (0x027, 0x000, -1, 0x621),
    (0x4A2, 0x4A1, 7, 0xC00),
];
/// The `default` group — NCT6779D and NCT6792D-A. Slot order AND source
/// registers differ from the 6796 table (PECI sits in 0x027 here, CPUTIN takes
/// the PECI slot), so they cannot share it. LHM Nct677X.cs:353-365.
static TEMPS_6779: [(u16, u16, i32, u16); 7] = [
    (0x027, 0x000, -1, 0x621),
    (0x073, 0x074, 7, 0x100),
    (0x075, 0x076, 7, 0x200),
    (0x077, 0x078, 7, 0x300),
    (0x079, 0x07A, 7, 0x800),
    (0x07B, 0x07C, 7, 0x900),
    (0x150, 0x151, 7, 0x622),
];

// ---------- NCT6683D / NCT6686D / NCT6687D (EC / ESIO family) ----------
// LHM Nct677X.cs:506-507 (Fans=17, Controls=8), :522-535 (11 temperature
// pairs), :550-571 (fan slots; only 0x852 is a 13-bit count), :95-102 (PWM
// tables), :537-551 (voltage pairs).
static EC_TEMPS: [u16; 11] = [
    0x100, 0x102, 0x104, 0x106, 0x108, 0x10A, 0x10C, 0x10E, 0x110, 0x112, 0x114,
];
static EC_FANS: [u16; 17] = [
    0x140, 0x142, 0x144, 0x146, 0x148, 0x14A, 0x14C, 0x14E, 0x150, 0x152, 0x154, 0x156, 0x158,
    0x15A, 0x15C, 0x15E, 0x852,
];
static EC_PWM_OUT: [u16; 8] = [
    0x160, 0x161, 0x162, 0x163, 0x164, 0x165, 0x166, 0x167,
];
static EC_PWM_CMD: [u16; 8] = [
    0xA28, 0xA29, 0xA2A, 0xA2B, 0xA2C, 0xA2D, 0xA2E, 0xA2F,
];
static EC_MODE: [u16; 8] = [0xA00; 8];
static EC_REQUEST: [u16; 8] = [0xA01; 8];
static EC_VOLT: [u16; 14] = [
    0x120, 0x122, 0x124, 0x126, 0x128, 0x12A, 0x12C, 0x12E, 0x130, 0x13A, 0x13E, 0x136, 0x138,
    0x13C,
];
static EC_FAN_COUNT: [u16; 1] = [0x852];

static EC_668X: EcSpec = EcSpec {
    temps: &EC_TEMPS,
    fan_count: &EC_FAN_COUNT,
    request: &EC_REQUEST,
    voltages: &EC_VOLT,
    zero_if_absent: false,
};
static EC_6687D: EcSpec = EcSpec {
    temps: &EC_TEMPS,
    fan_count: &EC_FAN_COUNT,
    request: &EC_REQUEST,
    voltages: &EC_VOLT,
    zero_if_absent: true,
};

// ---------- chips we can drive ----------
macro_rules! spec {
    ($name:expr, $fans:expr, $pwm:expr, $temps:expr) => {
        ChipSpec {
            name: $name,
            usable: true,
            note: "",
            access: AccessKind::Lpc,
            fans: $fans,
            controls: $fans,
            rpm: &FAM_RPM,
            pwm_out: $pwm,
            pwm_cmd: &FAM_CMD,
            mode: &FAM_MODE,
            temps: $temps,
            voltages: &FAM_VOLT,
            ec: None,
        }
    };
}

macro_rules! ec_spec {
    ($name:expr, $ec:expr) => {
        ChipSpec {
            name: $name,
            usable: true,
            note: "",
            access: AccessKind::Ec,
            fans: 17,
            controls: 8,
            rpm: &EC_FANS,
            pwm_out: &EC_PWM_OUT,
            pwm_cmd: &EC_PWM_CMD,
            mode: &EC_MODE,
            temps: &[],
            voltages: &[],
            ec: Some($ec),
        }
    };
}

static SP_6779D: ChipSpec = spec!("NCT6779D", 5, &PWM_OUT_A, &TEMPS_6779);
static SP_6791D: ChipSpec = spec!("NCT6791D", 6, &PWM_OUT_A, &TEMPS_8);
static SP_6792D: ChipSpec = spec!("NCT6792D", 6, &PWM_OUT_A, &TEMPS_8);
static SP_6792DA: ChipSpec = spec!("NCT6792D-A", 6, &PWM_OUT_A, &TEMPS_6779);
static SP_6793D: ChipSpec = spec!("NCT6793D", 6, &PWM_OUT_A, &TEMPS_8);
static SP_6795D: ChipSpec = spec!("NCT6795D", 6, &PWM_OUT_A, &TEMPS_8);
static SP_6796D: ChipSpec = spec!("NCT6796D", 6, &PWM_OUT_A, &TEMPS_8);
static SP_6796DR: ChipSpec = spec!("NCT6796D-R", 7, &PWM_OUT_A, &TEMPS_8);
static SP_6797D: ChipSpec = spec!("NCT6797D", 7, &PWM_OUT_B, &TEMPS_8);
static SP_6798D: ChipSpec = spec!("NCT6798D", 7, &PWM_OUT_B, &TEMPS_9);
static SP_6701D: ChipSpec = spec!("NCT6701D", 7, &PWM_OUT_A, &TEMPS_8);
static SP_6683D: ChipSpec = ec_spec!("NCT6683D", &EC_668X);
static SP_6686D: ChipSpec = ec_spec!("NCT6686D", &EC_668X);
static SP_6687D: ChipSpec = ec_spec!("NCT6687D", &EC_6687D);

// ---------- recognised, but not drivable ----------
/// Two chips answer the same id/revision and only the motherboard model tells
/// them apart (LHM matches on a hard-coded board list, LpcIO.cs:374-486).
static SP_AMBIGUOUS: ChipSpec = ChipSpec {
    name: "未知型号（与其他芯片同 id/rev）",
    usable: false,
    note: "这颗芯片的 id/版本与另一颗不同芯片完全相同，只凭寄存器无法区分（需要主板型号白名单）。\
           两者风扇寄存器不同，写错可能戳到别的功能，所以这里不驱动。",
    access: AccessKind::Lpc,
    fans: 0,
    controls: 0,
    rpm: &FAM_RPM,
    pwm_out: &PWM_OUT_A,
    pwm_cmd: &FAM_CMD,
    mode: &FAM_MODE,
    temps: &TEMPS_8,
    voltages: &FAM_VOLT,
    ec: None,
};
static SP_READONLY: ChipSpec = ChipSpec {
    name: "无风扇控制寄存器的老芯片",
    usable: false,
    note: "这颗芯片没有可写的风扇控制寄存器（只能读转速），本程序是控速工具，因此不驱动它。",
    access: AccessKind::Lpc,
    fans: 0,
    controls: 0,
    rpm: &FAM_RPM,
    pwm_out: &PWM_OUT_A,
    pwm_cmd: &FAM_CMD,
    mode: &FAM_MODE,
    temps: &TEMPS_8,
    voltages: &FAM_VOLT,
    ec: None,
};

/// (device id at config reg 0x20, revision at 0x21) -> spec.
/// `rev_mask` 0xFF = exact revision, otherwise `rev & mask == rev`.
/// Table taken from LHM LpcIO.cs:100-487 (`DetectWinbondFintek`).
struct ChipMatch {
    id: u8,
    rev: u8,
    rev_mask: u8,
    spec: &'static ChipSpec,
}

static CHIPS: &[ChipMatch] = &[
    ChipMatch { id: 0xB4, rev: 0x70, rev_mask: 0xF0, spec: &SP_READONLY }, // NCT6771F
    ChipMatch { id: 0xC3, rev: 0x30, rev_mask: 0xF0, spec: &SP_READONLY }, // NCT6776F
    ChipMatch { id: 0xC4, rev: 0x50, rev_mask: 0xF0, spec: &SP_READONLY }, // NCT610XD
    ChipMatch { id: 0xC5, rev: 0x60, rev_mask: 0xF0, spec: &SP_6779D },
    ChipMatch { id: 0xC7, rev: 0x32, rev_mask: 0xFF, spec: &SP_6683D }, // NCT6683D
    ChipMatch { id: 0xC8, rev: 0x03, rev_mask: 0xFF, spec: &SP_6791D },
    ChipMatch { id: 0xC9, rev: 0x11, rev_mask: 0xFF, spec: &SP_6792D },
    ChipMatch { id: 0xC9, rev: 0x13, rev_mask: 0xFF, spec: &SP_6792DA },
    ChipMatch { id: 0xD1, rev: 0x21, rev_mask: 0xFF, spec: &SP_6793D },
    ChipMatch { id: 0xD3, rev: 0x52, rev_mask: 0xFF, spec: &SP_6795D },
    ChipMatch { id: 0xD4, rev: 0x23, rev_mask: 0xFF, spec: &SP_6796D },
    ChipMatch { id: 0xD4, rev: 0x2A, rev_mask: 0xFF, spec: &SP_6796DR },
    ChipMatch { id: 0xD4, rev: 0x2B, rev_mask: 0xFF, spec: &SP_6798D },
    ChipMatch { id: 0xD4, rev: 0x51, rev_mask: 0xFF, spec: &SP_6797D },
    ChipMatch { id: 0xD4, rev: 0x40, rev_mask: 0xFF, spec: &SP_6686D }, // NCT6686D
    ChipMatch { id: 0xD4, rev: 0x41, rev_mask: 0xFF, spec: &SP_6686D }, // NCT6686D
    ChipMatch { id: 0xD5, rev: 0x92, rev_mask: 0xFF, spec: &SP_6687D },  // NCT6687D (not the MSI 6687DR)
    ChipMatch { id: 0xD8, rev: 0x02, rev_mask: 0xFF, spec: &SP_AMBIGUOUS }, // 6799D / 6796DS
    ChipMatch { id: 0xD8, rev: 0x06, rev_mask: 0xFF, spec: &SP_6701D },
];

fn lookup_chip(id: u8, rev: u8) -> Option<&'static ChipSpec> {
    CHIPS
        .iter()
        .find(|c| c.id == id && (c.rev_mask == 0xFF && c.rev == rev || c.rev_mask != 0xFF && rev & c.rev_mask == c.rev))
        .map(|c| c.spec)
}

/// Vendor ID registers: the same pair answers on every 6779D..6799D chip.
/// The older 610XD and the NCT668x family use different checks — NCT668x is
/// identified by its chip id above and `IsNuvotonVendor()` returns true by
/// chip enum (Nct677X.cs:1320-1326), so these registers are never read for it.
const VENDOR_ID_HIGH: u16 = 0x804F;
const VENDOR_ID_LOW: u16 = 0x004F;
const NUVOTON_VENDOR_ID: u16 = 0x5CA3;

/// Map a source-register value (low 5 bits) to the real probe name.
/// Applies to the whole 6779D..6799D family (LHM `SourceNct67Xxd`).
fn source_name(v: u8) -> Option<&'static str> {
    Some(match v & 0x1F {
        1 => "SYSTIN",
        2 => "CPUTIN",
        3 => "AUXTIN0",
        4 => "AUXTIN1",
        5 => "AUXTIN2",
        6 => "AUXTIN3",
        7 => "AUXTIN4",
        10 => "TSENSOR",
        16 => "PECI_0 (CPU)",
        17 => "PECI_1",
        20 => "PCH_CPU",
        31 => "VIRTUAL",
        _ => return None,
    })
}

/// Probes mounted on the CPU side of the socket. Their readings have a hard
/// physical floor at 0 °C — see `read_temp_block` for the provenance.
fn is_cpu_probe(name: &str) -> bool {
    name.starts_with("PECI") || name == "CPUTIN" || name == "PCH_CPU"
}

/// Raw ISA port access — the only thing `Nct` needs from ring 0.
///
/// `driver::Driver` implements this on real hardware (through WinRing0 or
/// PawnIO). Tests implement it over a 256-byte-per-bank array, which is what
/// finally makes the register logic testable: before this, `Nct` held a
/// concrete `Driver`, so nothing below `detect()` could be exercised without
/// a kernel driver and administrator rights.
///
/// Write failures are `Result` because this is the bottom of the duty-write
/// chain: a refused write must surface in `set_duty_pct`, not vanish. Reads
/// go through `read_io_port_checked` (`None` on failure), so the temperature
/// path can tell a dead transaction from a genuine 0x00. The chip probe in
/// `detect()` uses the driver's plain `read_io_port` directly, where
/// 0-on-failure is fine.
pub trait PortIo {
    fn read_io_port_checked(&self, port: u16) -> Option<u8>;
    fn write_io_port(&self, port: u16, value: u8) -> Result<(), String>;
}

impl PortIo for Driver {
    fn read_io_port_checked(&self, port: u16) -> Option<u8> {
        Driver::read_io_port_checked(self, port)
    }
    fn write_io_port(&self, port: u16, value: u8) -> Result<(), String> {
        Driver::write_io_port(self, port, value)
    }
}
pub struct Nct<D: PortIo + Clone = Driver> {
    driver: D,
    /// EC base address (e.g. 0x290); index = base+5, data = base+6
    port: u16,
    /// Register map of the chip that answered detection.
    spec: &'static ChipSpec,
    /// Original (mode, pwm duty) per channel, captured before first override —
    /// used to hand control back to the BIOS. Sized for the widest profile
    /// (NCT668x: 8 controls, 17 fan slots) rather than the app's 7 channels.
    initial: std::sync::Mutex<[Option<(u8, u8)>; MAX_FAN_SLOTS]>,
    /// The sidecar (`originals_path()`) is read exactly once per instance:
    /// after the first `load_originals` the in-memory `initial` is the source
    /// of truth, and re-reading the file on every duty write would put a disk
    /// hit inside the io lock hundreds of times a minute.
    originals_loaded: std::sync::Once,
    /// Serializes whole register transactions: reads and writes both switch
    /// EC banks, so the poller thread and the control loop must not interleave.
    io: std::sync::Arc<std::sync::Mutex<()>>,
    /// Boot-static routing and slow display values (see [`SlowCache`]).
    slow: std::sync::Mutex<SlowCache>,
    /// Where this instance keeps its captured BIOS originals (see
    /// [`Nct::originals_path`]). An instance field rather than a global so
    /// tests can each use their own file — with one shared path, `boot_stamp()`
    /// is constant within a run and one test's captured originals would be
    /// picked up by the next, making the suite order-dependent.
    originals: std::path::PathBuf,
}

/// Everything that does not need re-reading every second.
///
/// The EC exposes one 256-byte page at a time through the same two ports, so
/// every register access costs "select bank + select register + read". The
/// temperature *source* registers live in banks 1..C on purpose (one per probe
/// route) — resolving them once instead of per pass removes eight bank switches
/// and eight reads from every temperature read.
#[derive(Default)]
struct SlowCache {
    /// Per slot: `None` = not resolved yet, `Some(None)` = routed to nothing.
    routes: Vec<Option<Option<&'static str>>>,
    /// Last voltage block, for the ticks that skip it.
    voltages: Vec<(String, f32)>,
}

/// One temperature slot as read this pass — including readings the `temps`
/// filter throws away, so the UI can show them greyed out.
#[derive(Clone, Debug)]
pub struct TempReading {
    pub name: String,
    pub celsius: f32,
    /// true = discarded by the filters in `read_all` (slot routed to no known
    /// probe, value out of range, or AUX/SYSTIN reading >90C).
    pub floating: bool,
}

/// A fixed slot array whose read index is total: out-of-range reads return
/// `None` instead of panicking. `controls_pct` has only `ChipSpec::controls`
/// entries on NCT668x (8) while callers such as the CLI's `read` walk the
/// 17-entry `fans_rpm` list and index both by the same `i`; a missing control
/// is "no duty reading", not a crash.
#[derive(Clone, Debug)]
pub struct ChannelSlots(Vec<Option<f32>>);

impl ChannelSlots {
    fn filled(n: usize) -> Self {
        Self(vec![None; n])
    }
}

impl Default for ChannelSlots {
    fn default() -> Self {
        Self::filled(FAN_COUNT)
    }
}

impl std::ops::Deref for ChannelSlots {
    type Target = [Option<f32>];
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for ChannelSlots {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl std::ops::Index<usize> for ChannelSlots {
    type Output = Option<f32>;
    fn index(&self, index: usize) -> &Self::Output {
        static NONE: Option<f32> = None;
        self.0.get(index).unwrap_or(&NONE)
    }
}

impl std::ops::IndexMut<usize> for ChannelSlots {
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        &mut self.0[index]
    }
}

#[derive(Clone)]
pub struct NctReading {
    /// One entry per tachometer slot. Sized `max(chip fans, FAN_COUNT)` so
    /// existing chips still expose the fixed 7-slot shape while NCT668x can
    /// report all 17 slots.
    pub fans_rpm: ChannelSlots,
    /// One entry per writable control channel (`ChipSpec::controls`), again
    /// at least `FAN_COUNT` wide.
    pub controls_pct: ChannelSlots,
    pub temps: Vec<(String, f32)>,
    pub voltages: Vec<(String, f32)>,
    /// every temperature slot, floating (filtered-out) readings included
    pub detailed_temps: Vec<TempReading>,
}

impl Default for NctReading {
    /// The original fixed-width shape: other chip families (and the UI's
    /// pre-first-reading seed) rely on `default()` being indexable for the
    /// app's seven channels.
    fn default() -> Self {
        NctReading {
            fans_rpm: ChannelSlots::filled(FAN_COUNT),
            controls_pct: ChannelSlots::filled(FAN_COUNT),
            temps: Vec::new(),
            voltages: Vec::new(),
            detailed_temps: Vec::new(),
        }
    }
}

impl Nct<Driver> {
    /// Probe both LPC entry ports (0x2E primary, 0x4E secondary) for a Nuvoton
    /// SuperIO chip we have a register map for, and return the configured
    /// instance. A chip we recognise but cannot drive is reported by name and
    /// reason instead of being poked with the wrong registers.
    pub fn detect(driver: Driver) -> Result<Nct<Driver>, String> {
        let mut seen: Vec<String> = Vec::new();
        // A recognised-but-unusable chip explains itself, but must not stop
        // detection on the other config port (dual-SuperIO boards): keep the
        // refusal and only return it if no drivable chip was found.
        let mut refusal: Option<String> = None;
        for reg_port in [0x2Eu16, 0x4E] {
            let driver = driver.clone();
            let val_port = reg_port + 1;
            // PawnIO's LpcIO module has to be told which config port pair we
            // talk to (0x2E -> slot 0, 0x4E -> slot 1). It resets the module,
            // so it belongs before this port's config-mode entry.
            driver.pawnio_select_slot(if reg_port == 0x2E { 0 } else { 1 });
            // enter configuration mode (Winbond/Nuvoton 0x87 x2)
            let _ = driver.write_io_port(reg_port, 0x87);
            let _ = driver.write_io_port(reg_port, 0x87);

            // read chip id + revision from config space (LDN-independent)
            let _ = driver.write_io_port(reg_port, 0x20);
            let id = driver.read_io_port(val_port);
            let _ = driver.write_io_port(reg_port, 0x21);
            let rev = driver.read_io_port(val_port);

            let Some(spec) = lookup_chip(id, rev) else {
                let _ = driver.write_io_port(reg_port, 0xAA); // exit config mode
                seen.push(format!("id 0x{id:02X} rev 0x{rev:02X}"));
                continue;
            };
            if !spec.usable {
                let _ = driver.write_io_port(reg_port, 0xAA);
                if refusal.is_none() {
                    refusal = Some(i18n::trf(
                        "检测到 {}（id 0x{} rev 0x{}），但本程序不能驱动它：\n{}",
                        &[
                            &i18n::tr(spec.name),
                            &format!("{id:02X}"),
                            &format!("{rev:02X}"),
                            &i18n::tr(spec.note),
                        ],
                    ));
                }
                seen.push(format!("id 0x{id:02X} rev 0x{rev:02X}"));
                continue;
            }
            // The chip answered and we have a map for it: let the PawnIO module
            // discover the I/O BARs. Until it has, the module denies every
            // access outside the config port pair — including the EC register
            // window we are about to use (no-op on the WinRing0 backend).
            driver.pawnio_find_bars();
            // select logical device 0x0B (environment controller)
            let _ = driver.write_io_port(reg_port, 0x07);
            let _ = driver.write_io_port(val_port, 0x0B);
            // activate the logical device (register 0x30 bit0 = 1)
            let _ = driver.write_io_port(reg_port, 0x30);
            let activate = driver.read_io_port(val_port);
            if activate & 1 == 0 {
                let _ = driver.write_io_port(val_port, activate | 0x01);
            }
            // read base address (BAR) twice and compare
            let _ = driver.write_io_port(reg_port, 0x60);
            let _ = driver.read_io_port(val_port);
            let _ = driver.write_io_port(reg_port, 0x61);
            let _ = driver.read_io_port(val_port);
            // also try alternate BAR registers 0x62/0x63
            let _ = driver.write_io_port(reg_port, 0x62);
            let bar2_lo = driver.read_io_port(val_port);
            let _ = driver.write_io_port(reg_port, 0x63);
            let bar2_hi = driver.read_io_port(val_port);
            let bar2 = ((bar2_hi as u16) << 8) | bar2_lo as u16;
            let _ = driver.write_io_port(reg_port, 0x60);
            let bar_lo = driver.read_io_port(val_port);
            let _ = driver.write_io_port(reg_port, 0x61);
            let bar_hi = driver.read_io_port(val_port);
            let bar = ((bar_hi as u16) << 8) | bar_lo as u16;
            std::thread::sleep(std::time::Duration::from_millis(1));
            let _ = driver.write_io_port(reg_port, 0x60);
            let bar_lo2 = driver.read_io_port(val_port);
            let _ = driver.write_io_port(reg_port, 0x61);
            let bar_hi2 = driver.read_io_port(val_port);
            let verify = ((bar_hi2 as u16) << 8) | bar_lo2 as u16;
            // disable the IO space lock (register 0x28 bit 4). LHM only does
            // this for the NCT679x family — the NCT668x path never touches 0x28.
            if spec.access == AccessKind::Lpc {
                let _ = driver.write_io_port(reg_port, 0x28);
                let options = driver.read_io_port(val_port);
                if options & 0x10 != 0 {
                    let _ = driver.write_io_port(val_port, options & !0x10);
                }
            }
            // exit configuration mode
            let _ = driver.write_io_port(reg_port, 0xAA);

            if bar != verify {
                seen.push(format!("BAR verification failed: 0x{bar:04X} != 0x{verify:04X}"));
                continue;
            }
            // The runtime window (base+4..=base+6 for ESIO, base+5/+6 for LPC)
            // must fit in u16; otherwise port+5/+6 wraps around and hits an
            // unrelated port. Reject and keep probing the other config port.
            if bar > 0xFFF9 {
                seen.push(format!("BAR out of range: 0x{bar:04X}"));
                continue;
            }
            let port = if bar & 0x07 == 0x05 { bar & 0xFFF8 } else { bar };
            if spec.access == AccessKind::Ec {
                // LpcIO.cs:528-537 IsInvalidRuntimeBase: an NCT668x with an
                // invalid window is rejected outright. This also gates the
                // one-time constructor writes below — no probe candidate, no
                // config-space-only probe ever reaches them.
                if port < 0x100 || (port & 0xF007) != 0 || port > 0xFFF9 {
                    seen.push(i18n::trf(
                        "检测到 {} 但运行时基址非法：0x{:04X}",
                        &[&i18n::tr(spec.name), &format!("{:04X}", port)],
                    ));
                    continue;
                }
                let nct = Nct { driver: driver.clone(), port, spec, initial: std::sync::Mutex::new(std::array::from_fn(|_| None)), originals_loaded: std::sync::Once::new(), io: std::sync::Arc::new(std::sync::Mutex::new(())), slow: Default::default(), originals: std::path::PathBuf::new() };
                // id + base confirmed: the only place the NCT668x init
                // sequence (0x180 bit7, 0x1BB..0x1BF voltage enable) runs.
                nct.init_ec_registers();
                return Ok(nct);
            }
            // LpcIO.cs:531-537 applies this same IsInvalidRuntimeBase check to
            // every Nuvoton chip: a pseudo-BAR (0x0000, stray low bits) would
            // make the vendor check below write bank selects to an unrelated
            // port. (The NCT668x branch above gates its own window the same
            // way before its one-time constructor writes.)
            if port < 0x100 || (port & 0xF007) != 0 {
                seen.push(format!("BAR unusable as a runtime window: 0x{bar:04X}"));
                continue;
            }
            let nct = Nct { driver: driver.clone(), port, spec, initial: std::sync::Mutex::new(std::array::from_fn(|_| None)), originals_loaded: std::sync::Once::new(), io: std::sync::Arc::new(std::sync::Mutex::new(())), slow: Default::default(), originals: std::path::PathBuf::new() };
            if nct.vendor_ok() {
                return Ok(nct);
            }
            // BAR didn't answer with the vendor ID — try the canonical Nuvoton
            // EC base addresses. This is the only place that writes to ports
            // the chip has not proven to be ours, so it is gated as tightly as
            // an index/data interface allows:
            // 1. It only runs AFTER the BAR passed the read-twice verification
            //    and then failed the vendor check — the chip already answered
            //    as a Nuvoton SuperIO whose EC window is somewhere else.
            // 2. Each candidate is probed read-only first: bare reads of the
            //    index/data ports address no register of their own, so they
            //    are side-effect free. A pair floating at 0xFF (nothing
            //    decoding the address) or failing to read at all is skipped
            //    before a single byte is written to it.
            // A fully write-free probe does not exist here — even a register
            // read needs its index written first — so candidates that decode
            // reads still get the bank-select + vendor-ID read written to
            // them. That residual risk is the same one the reference
            // implementations accept (LHM LpcIO.cs probes fixed base lists
            // the same way); the list consists of classic SuperIO decode
            // ranges whose registers are read-mostly monitor registers.
            for try_port in [0x290u16, 0xA00, 0x800, 0x500, 0x250, 0xA20, 0x228, 0xFF00] {
                if try_port > 0xFFF9 {
                    continue; // port+5/+6 would overflow u16
                }
                let (idx_probe, dat_probe) = (
                    driver.read_io_port_checked(try_port + 5),
                    driver.read_io_port_checked(try_port + 6),
                );
                if idx_probe.is_none() || dat_probe.is_none() {
                    continue; // port unreadable: do not write anywhere near it
                }
                if idx_probe == Some(0xFF) && dat_probe == Some(0xFF) {
                    continue; // idle-bus pattern: nothing decodes this address
                }
                let nct2 = Nct { driver: driver.clone(), port: try_port, spec, initial: std::sync::Mutex::new(std::array::from_fn(|_| None)), originals_loaded: std::sync::Once::new(), io: std::sync::Arc::new(std::sync::Mutex::new(())), slow: Default::default(), originals: std::path::PathBuf::new() };
                let vid_hi = nct2.read_reg(VENDOR_ID_HIGH);
                let vid_lo = nct2.read_reg(VENDOR_ID_LOW);
                let vid = (vid_hi as u16) << 8 | vid_lo as u16;
                if vid == NUVOTON_VENDOR_ID {
                    return Ok(nct2);
                }
            }
            // try bar2 too
            let port2 = if bar2 & 0x07 == 0x05 { bar2 & 0xFFF8 } else { bar2 };
            if port2 != port && port2 != 0 {
                // Same runtime-window gate as the primary BAR: a pseudo-BAR2
                // must not turn the vendor check into writes to an unrelated
                // port.
                if port2 < 0x100 || (port2 & 0xF007) != 0 || port2 > 0xFFF9 {
                    seen.push(format!("BAR2 out of range: 0x{bar2:04X}"));
                    continue;
                }
                let nct3 = Nct { driver, port: port2, spec, initial: std::sync::Mutex::new(std::array::from_fn(|_| None)), originals_loaded: std::sync::Once::new(), io: std::sync::Arc::new(std::sync::Mutex::new(())), slow: Default::default(), originals: std::path::PathBuf::new() };
                if nct3.vendor_ok() {
                    return Ok(nct3);
                }
            }
        }
        if let Some(msg) = refusal {
            return Err(msg);
        }
        Err(i18n::trf(
            "0x2E/0x4E 上都没有找到支持的 Nuvoton 芯片。读到的 id/rev：{}",
            &[&if seen.is_empty() {
                i18n::tr("无响应").to_string()
            } else {
                seen.join(" / ")
            }],
        ))
    }

}

impl<D: PortIo + Clone> Nct<D> {
    /// Register read — dispatches on the chip's access kind.
    ///
    /// LPC chips: banked read with a bank cache. Selecting the bank is half of
    /// what one register costs, so callers that touch many registers keep a
    /// cache and walk their accesses in bank order (see `read_all`).
    ///
    /// EC chips (NCT668x): the ESIO page window. It cannot reuse the bank
    /// cache — the page is released to 0xFF after every single access, and a
    /// cached "current page" would read the wrong page.
    ///
    /// `None` = the transaction failed (a port write was refused or the data
    /// read failed). A bank select that fails poisons everything after it, so
    /// the failure propagates instead of surfacing as a plausible-looking 0.
    #[inline]
    fn read_reg_cached(&self, addr: u16, bank: &mut Option<u8>) -> Option<u8> {
        match self.spec.access {
            AccessKind::Lpc => self.read_lpc_reg_cached(addr, bank),
            AccessKind::Ec => self.read_ec_reg(addr),
        }
    }

    #[inline]
    fn write_reg_cached(&self, addr: u16, value: u8, bank: &mut Option<u8>) -> Result<(), String> {
        match self.spec.access {
            AccessKind::Lpc => self.write_lpc_reg_cached(addr, value, bank),
            AccessKind::Ec => self.write_ec_reg(addr, value),
        }
    }

    /// LPC (NCT677x) banked read — the original path, unchanged.
    #[inline]
    fn read_lpc_reg_cached(&self, addr: u16, bank: &mut Option<u8>) -> Option<u8> {
        debug_assert_eq!(self.spec.access, AccessKind::Lpc);
        let idx = self.port + 5;
        let dat = self.port + 6;
        let want = (addr >> 8) as u8;
        if *bank != Some(want) {
            self.driver.write_io_port(idx, 0x4E).ok()?;
            self.driver.write_io_port(dat, want).ok()?;
            *bank = Some(want);
        }
        self.driver.write_io_port(idx, (addr & 0xFF) as u8).ok()?;
        self.driver.read_io_port_checked(dat)
    }

    #[inline]
    fn write_lpc_reg_cached(&self, addr: u16, value: u8, bank: &mut Option<u8>) -> Result<(), String> {
        debug_assert_eq!(self.spec.access, AccessKind::Lpc);
        let idx = self.port + 5;
        let dat = self.port + 6;
        let want = (addr >> 8) as u8;
        if *bank != Some(want) {
            self.driver.write_io_port(idx, 0x4E)?;
            self.driver.write_io_port(dat, want)?;
            *bank = Some(want);
        }
        self.driver.write_io_port(idx, (addr & 0xFF) as u8)?;
        self.driver.write_io_port(dat, value)
    }

    /// NCT668x ESIO page access (RawSuperIoRegister.cs:152-203):
    /// poll base+4 until the previous page is released (0xFF); after 500 ms
    /// force-release it, then select the page, access index/data, and always
    /// write 0xFF back to base+4 in a finally-style step.
    #[inline]
    fn wait_ec_page_release(&self) -> bool {
        debug_assert_eq!(self.spec.access, AccessKind::Ec);
        let start = std::time::Instant::now();
        loop {
            match self.driver.read_io_port_checked(self.port + 4) {
                None => return false, // a failed read is a failed transaction
                Some(0xFF) => return true,
                Some(_) => {
                    if start.elapsed() >= std::time::Duration::from_millis(500) {
                        // Timed out: force the page free, like LHM does.
                        return self.driver.write_io_port(self.port + 4, 0xFF).is_ok();
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
        }
    }

    #[inline]
    fn read_ec_reg(&self, addr: u16) -> Option<u8> {
        debug_assert_eq!(self.spec.access, AccessKind::Ec);
        if !self.wait_ec_page_release() {
            return None;
        }
        if self.driver.write_io_port(self.port + 4, (addr >> 8) as u8).is_err() {
            return None;
        }
        let value = (|| {
            self.driver.write_io_port(self.port + 5, (addr & 0xFF) as u8).ok()?;
            self.driver.read_io_port_checked(self.port + 6)
        })();
        // "finally": give the page back even when the transaction failed.
        // A refused release makes the whole transaction a failure.
        let released = self.driver.write_io_port(self.port + 4, 0xFF).is_ok();
        if released {
            value
        } else {
            None
        }
    }

    #[inline]
    fn write_ec_reg(&self, addr: u16, value: u8) -> Result<(), String> {
        debug_assert_eq!(self.spec.access, AccessKind::Ec);
        if !self.wait_ec_page_release() {
            return Err(i18n::trf(
                "ESIO 页端口 0x{:04X} 未释放",
                &[&format!("{:04X}", self.port + 4)],
            ));
        }
        self.driver.write_io_port(self.port + 4, (addr >> 8) as u8)?;
        let mut result = self.driver.write_io_port(self.port + 5, (addr & 0xFF) as u8);
        if result.is_ok() {
            result = self.driver.write_io_port(self.port + 6, value);
        }
        let released = self.driver.write_io_port(self.port + 4, 0xFF);
        result.and(released)
    }

    /// The NCT668x constructor-time initialisation (Nct677X.cs:583-595):
    /// 0x180 bit7 and the five SIO voltage enable registers. Deliberately not
    /// called from `detect()`'s candidates — only once, after id + base are
    /// confirmed (see `Nct::detect`).
    fn init_ec_registers(&self) {
        debug_assert_eq!(self.spec.access, AccessKind::Ec);
        let _io = self.io.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(data) = self.read_ec_reg(0x180) {
            if data & 0x80 == 0 {
                let _ = self.write_ec_reg(0x180, data | 0x80);
            }
        }
        for (reg, value) in [
            (0x1BBu16, 0x61u8),
            (0x1BC, 0x62),
            (0x1BD, 0x63),
            (0x1BE, 0x64),
            (0x1BF, 0x65),
        ] {
            let _ = self.write_ec_reg(reg, value);
        }
    }

    /// Unchecked single read — 0 on failure. Only for probe/detection paths
    /// where "no answer" and "answered 0" are equally unpromising; the
    /// temperature path uses the checked variant.
    #[inline]
    fn read_reg(&self, addr: u16) -> u8 {
        self.read_reg_cached(addr, &mut None).unwrap_or(0)
    }

    #[inline]
    fn write_reg(&self, addr: u16, value: u8) -> Result<(), String> {
        self.write_reg_cached(addr, value, &mut None)
    }

    /// Probe behind a temperature slot, cached after the first read: the route
    /// registers are set by the BIOS at boot and never change while we run.
    ///
    /// Only *successful* reads are cached — including "routed to an unknown
    /// source", which is a real answer. A failed transaction used to be cached
    /// too: a dead read of 0xFF lands on source code 31, permanently branding
    /// the slot "VIRTUAL" for the whole process even after the bus recovers.
    fn probe_of(&self, slot: usize, src_reg: u16, bank: &mut Option<u8>) -> Option<&'static str> {
        if let Ok(c) = self.slow.lock() {
            if let Some(known) = c.routes.get(slot).copied().flatten() {
                return known;
            }
        }
        match self.read_reg_cached(src_reg, bank) {
            Some(raw) => {
                let resolved = source_name(raw);
                if let Ok(mut c) = self.slow.lock() {
                    if c.routes.len() <= slot {
                        c.routes.resize(slot + 1, None);
                    }
                    c.routes[slot] = Some(resolved);
                }
                resolved
            }
            // transaction failed: answer nothing, cache nothing, retry next pass
            None => None,
        }
    }

    /// The temperature block, in bank order so the page changes at most once.
    ///
    /// Validity rules — what LibreHardwareMonitor's Nct677X.cs accepts, plus
    /// the dead-read cases its ring-0 layer never lets it see:
    /// * a failed port transaction is not a reading at all (LHM's ReadByte
    ///   cannot fail visibly; ours can, and reporting it as 0 °C made the
    ///   curve drive the fans to 0 %);
    /// * out of range: `> 125 or < -55` is discarded (Nct677X.cs Update(),
    ///   "discarded: Out of range");
    /// * an all-ones register byte (0xFF) is the idle-bus pattern — the EC
    ///   wedged or the device gone — and decodes to -1.0/-0.5 °C, which would
    ///   otherwise pass the range check as a plausible sub-zero ambient;
    /// * CPU-side probes (PECI_*, CPUTIN, PCH_CPU) carry a physical floor at
    ///   0 °C: a junction temperature at or below freezing does not occur in
    ///   a powered system. LHM applies the same "discard `<= 0`" rule to the
    ///   CPU-side alternate registers (0x490/0x491) in Nct677X.cs, so the
    ///   floor is consistent with the reference, not invented here.
    /// Ambient probes (SYSTIN/AUXTIN*) legitimately read 0.0 °C in cold
    /// environments and keep the LHM range rule unchanged.
    ///
    /// Untrusted slots are excluded from the control list and shown as
    /// floating in the detailed list: the engine then counts the source as
    /// missing, which trips the safe-duty fallback — "blow, don't cook" —
    /// instead of quietly steering from a fictional temperature.
    fn read_temp_block(&self, bank: &mut Option<u8>) -> (Vec<(String, f32)>, Vec<TempReading>) {
        if self.spec.access == AccessKind::Ec {
            return self.read_ec_temp_block();
        }
        let mut temps: Vec<(String, f32)> = Vec::new();
        let mut detailed: Vec<TempReading> = Vec::new();
        // dedupe by probe: first slot wins
        let mut seen: Vec<&str> = Vec::new();
        // display list dedupes independently: two slots routed to the same
        // probe (dead AUX/SYS pins) must not render twice
        let mut seen_disp: Vec<String> = Vec::new();

        let mut order: Vec<usize> = (0..self.spec.temps.len()).collect();
        order.sort_by_key(|&i| self.spec.temps[i].0 >> 8);

        for slot in order {
            let (reg, half_reg, half_bit, src_reg) = self.spec.temps[slot];
            // resolve the route first: the display row needs a name even when
            // the value ends up discarded
            let probe = self.probe_of(slot, src_reg, bank);
            // diagnostic row: name unknown routes explicitly instead of
            // dropping them silently
            let name = match probe {
                Some(n) => n.to_string(),
                None => i18n::trf("未知路由 #{}", &[&slot]),
            };
            let Some(int_byte) = self.read_reg_cached(reg, bank) else {
                // dead transaction: publish nothing — not a value, not a row.
                continue;
            };
            let half = if half_bit > 0 && half_reg != 0 {
                // a failed half read only costs the 0.5 resolution; rounding
                // down beats discarding the whole valid integer part
                self.read_reg_cached(half_reg, bank)
                    .map(|h| (h as i32 >> half_bit) & 1)
                    .unwrap_or(0)
            } else {
                0
            };
            let t = 0.5 * (((int_byte as i8 as i32) << 1) | half) as f32;

            let cpu_side = matches!(probe, Some(n) if is_cpu_probe(n));
            let untrusted = int_byte == 0xFF
                || !(-55.0..=125.0).contains(&t)
                || (cpu_side && t <= 0.0)
                // floating pins (unpopulated AUX/SYS probes on budget boards)
                // read bogus "legal" values; >90C on an ambient probe is
                // impossible.
                || matches!(probe, Some(n) if (n.starts_with("AUXTIN") || n == "SYSTIN") && t > 90.0);
            let floating = probe.is_none() || untrusted;
            if !seen_disp.contains(&name) {
                seen_disp.push(name.clone());
                detailed.push(TempReading {
                    name,
                    celsius: t,
                    floating,
                });
            }
            if floating {
                continue;
            }
            let name = probe.expect("non-floating implies a resolved route");
            if seen.contains(&name) {
                continue; // same probe already taken from an earlier slot
            }
            seen.push(name);
            temps.push((name.to_string(), t));
        }
        (temps, detailed)
    }

    /// NCT668x temperatures: fixed register pairs, no source routing.
    /// Nct677X.cs:901-908: `(sbyte)integer + 0.5 * (fractional >> 7)`.
    /// The same validity rules as the LPC block are kept: a failed
    /// transaction publishes nothing, an all-ones integer byte and values
    /// outside -55..=125 °C are shown as floating and stay out of the control
    /// list.
    fn read_ec_temp_block(&self) -> (Vec<(String, f32)>, Vec<TempReading>) {
        let ec = self.spec.ec.expect("Ec access kind requires an EcSpec");
        let mut temps: Vec<(String, f32)> = Vec::new();
        let mut detailed: Vec<TempReading> = Vec::new();
        for (slot, reg) in ec.temps.iter().enumerate() {
            let name = format!("Temperature #{}", slot + 1);
            // TryReadPair: both bytes must arrive, otherwise there is no row.
            let (Some(int_byte), Some(frac_byte)) =
                (self.read_ec_reg(*reg), self.read_ec_reg(*reg + 1))
            else {
                continue;
            };
            let t = (int_byte as i8) as f32 + 0.5 * ((frac_byte >> 7) & 1) as f32;
            let untrusted = int_byte == 0xFF || !(-55.0..=125.0).contains(&t);
            detailed.push(TempReading {
                name: name.clone(),
                celsius: t,
                floating: untrusted,
            });
            if !untrusted {
                temps.push((name, t));
            }
        }
        (temps, detailed)
    }

    /// Temperatures only — what the control loop needs. Skips the PWM mirrors,
    /// the tachometers and the voltages, which is most of the port traffic.
    pub fn read_temps(&self) -> Vec<(String, f32)> {
        let _io = self.io.lock().unwrap_or_else(|e| e.into_inner());
        let mut bank: Option<u8> = None;
        self.read_temp_block(&mut bank).0
    }

    /// Bulk read for the panel. `slow` also refreshes the voltage block, which
    /// is display-only and a third of the reads.
    pub fn read_all(&self, slow: bool) -> NctReading {
        let _io = self.io.lock().unwrap_or_else(|e| e.into_inner());
        let mut r = NctReading {
            fans_rpm: ChannelSlots::filled(self.spec.fans.max(FAN_COUNT)),
            controls_pct: ChannelSlots::filled(self.spec.controls.max(FAN_COUNT)),
            ..Default::default()
        };
        let mut bank: Option<u8> = None;

        // PWM mirrors: a failed mirror read is reported as "no reading"
        // rather than 0 %, which would mean "fan forced off". The limit is
        // the chip's control count, not its tachometer count.
        for i in 0..self.spec.controls {
            r.controls_pct[i] = self
                .read_reg_cached(self.spec.pwm_out[i], &mut bank)
                .map(|v| match self.spec.access {
                    AccessKind::Lpc => v as f32 / 2.55,
                    // Nct677X.cs:1110-1123: NCT668x reports the rounded
                    // percentage and never looks at an auto/manual bit.
                    AccessKind::Ec => (v as f32 / 2.55).round(),
                });
        }

        // temperatures (bank-ordered inside; fixed pairs on NCT668x)
        let (temps, detailed) = self.read_temp_block(&mut bank);
        r.temps = temps;
        r.detailed_temps = detailed;

        // tachometers — a failed read is no tachometer data, not a stopped
        // fan (0 rpm would panic the spin-up logic)
        for i in 0..self.spec.fans {
            let reg = self.spec.rpm[i];
            let (Some(high), Some(low)) = (
                self.read_reg_cached(reg, &mut bank),
                self.read_reg_cached(reg + 1, &mut bank),
            ) else {
                r.fans_rpm[i] = None;
                continue;
            };
            r.fans_rpm[i] = self.decode_fan_rpm(i, high, low);
        }

        // voltages — refreshed on the slow tick, reused in between
        if slow {
            let v = match self.spec.access {
                AccessKind::Lpc => {
                    let mut v = Vec::with_capacity(self.spec.voltages.len());
                    for (i, reg) in self.spec.voltages.iter().enumerate() {
                        let volts =
                            0.008 * self.read_reg_cached(*reg, &mut bank).unwrap_or(0) as f32;
                        if volts > 0.0 {
                            v.push((format!("Vin #{i}"), volts));
                        }
                    }
                    v
                }
                AccessKind::Ec => self.read_ec_voltages(&mut bank),
            };
            if let Ok(mut c) = self.slow.lock() {
                c.voltages = v.clone();
            }
            r.voltages = v;
        } else if let Ok(c) = self.slow.lock() {
            r.voltages = c.voltages.clone();
        }

        r
    }

    /// Turn one tachometer pair into RPM.
    ///
    /// LPC (NCT677x): 13-bit counter, `1.35e6 / count`.
    /// EC (NCT668x): only the slot whose register is listed in
    /// `EcSpec::fan_count` (0x852, index 16) uses the 13-bit formula; the
    /// other 16 slots are plain `(high << 8) | low` RPM. NCT6687D treats
    /// 0xFF/0xF8 on a count slot as "no fan" (Nct677X.cs:1045-1108).
    fn decode_fan_rpm(&self, index: usize, high: u8, low: u8) -> Option<f32> {
        match self.spec.access {
            AccessKind::Lpc => {
                let count = ((high as u32) << 5) | (low as u32 & 0x1F);
                if count >= 0x1FFF {
                    Some(0.0)
                } else if count >= 0x15 {
                    Some(1_350_000.0 / count as f32)
                } else {
                    None
                }
            }
            AccessKind::Ec => {
                let ec = self.spec.ec.expect("Ec access kind requires an EcSpec");
                if ec.fan_count.contains(&self.spec.rpm[index]) {
                    if ec.zero_if_absent && high == 0xFF && low == 0xF8 {
                        return Some(0.0);
                    }
                    let count = ((high as u32) << 5) | (low as u32 & 0x1F);
                    if count >= 0x1FFF {
                        Some(0.0)
                    } else if count >= 0x15 {
                        Some(1_350_000.0 / count as f32)
                    } else {
                        None
                    }
                } else {
                    Some((((high as u32) << 8) | low as u32) as f32)
                }
            }
        }
    }

    /// NCT668x voltages: `0.001 * (16*high + (low >> 4))`, with ×12 on
    /// index 0, ×5 on index 1 and ×2 on index 4 (Nct677X.cs:807-823).
    fn read_ec_voltages(&self, bank: &mut Option<u8>) -> Vec<(String, f32)> {
        let ec = self.spec.ec.expect("Ec access kind requires an EcSpec");
        let mut v = Vec::with_capacity(ec.voltages.len());
        for (i, reg) in ec.voltages.iter().enumerate() {
            let (Some(high), Some(low)) = (
                self.read_reg_cached(*reg, bank),
                self.read_reg_cached(*reg + 1, bank),
            ) else {
                continue;
            };
            let mut volts = 0.001 * (16.0 * high as f32 + (low >> 4) as f32);
            volts *= match i {
                0 => 12.0,
                1 => 5.0,
                4 => 2.0,
                _ => 1.0,
            };
            if volts > 0.0 {
                v.push((format!("Vin #{i}"), volts));
            }
        }
        v
    }

    pub fn vendor_ok(&self) -> bool {
        if self.spec.access == AccessKind::Ec {
            // Nct677X.cs:1320-1326: IsNuvotonVendor() returns true by chip
            // enum for NCT6683D/6686D/6687D — they do not answer the
            // 0x804F/0x004F = 0x5CA3 vendor ID read.
            return true;
        }
        ((self.read_reg(VENDOR_ID_HIGH) as u16) << 8 | self.read_reg(VENDOR_ID_LOW) as u16)
            == NUVOTON_VENDOR_ID
    }

    pub fn base_port(&self) -> u16 {
        self.port
    }

    /// How many control channels the detected chip actually has. Channels at
    /// or above this index have no writable hardware: their registers belong
    /// to other functions (NCT668x has 17 tachometer slots but 8 controls).
    /// This is also what the UI/control engine treat as the channel count.
    pub fn fan_count(&self) -> usize {
        self.spec.controls
    }

    /// Chip name of the detected spec (for the UI / logs).
    pub fn chip_name(&self) -> &'static str {
        self.spec.name
    }

    /// A second handle to the same kernel driver. `detect` consumes the caller's
    /// `Driver`; readers that are not SuperIO transactions (e.g.
    /// `cpu::read_core_temps`) need one of their own.
    pub fn driver(&self) -> D {
        self.driver.clone()
    }

    /// Switch channel to manual (software) mode and set duty 0-255.
    /// Captures the BIOS's original control registers on first override so
    /// `restore_auto` can hand the channel back exactly as it was.
    ///
    /// A refused register write must come out as `Err` — this is the duty
    /// chain's last stop above the driver, and a write the kernel did not
    /// perform means the fan is not being controlled.
    pub fn set_control_raw(&self, index: usize, duty: u8) -> Result<(), String> {
        if index >= self.spec.controls {
            // Refusing here is a safety property, not an error path: above the
            // chip's control count those registers belong to other functions.
            return Err(i18n::trf(
                "通道 {} 在 {} 上不存在（本机共 {} 个风扇通道）",
                &[&index, &i18n::tr(self.spec.name), &self.spec.controls],
            ));
        }
        // Sidecar IO happens before the io lock: the file is read exactly
        // once per process (`originals_loaded`), and even that one read must
        // not sit inside the lock that serializes every register transaction.
        self.load_originals();
        let _io = self.io.lock().unwrap_or_else(|e| e.into_inner());
        if self.spec.access == AccessKind::Ec {
            return self.set_ec_control(index, duty);
        }
        // Prefer a persisted original from an earlier process: this channel may
        // already be in software mode (previous run, previous build), in which
        // case capturing now would record our own duty as the "BIOS original".
        {
            let mut g = self.initial.lock().unwrap_or_else(|e| e.into_inner());
            if g[index].is_none() {
                let Some(m) = self.read_reg_cached(self.spec.mode[index], &mut None) else {
                    return Err(i18n::trf(
                        "读取 {} 风扇控制模式寄存器 0x{:03X} 失败",
                        &[&i18n::tr(self.spec.name), &format!("{:03X}", self.spec.mode[index])],
                    ));
                };
                let Some(p) = self.read_reg_cached(self.spec.pwm_cmd[index], &mut None) else {
                    return Err(i18n::trf(
                        "读取 {} 风扇 PWM 命令寄存器 0x{:03X} 失败",
                        &[&i18n::tr(self.spec.name), &format!("{:03X}", self.spec.pwm_cmd[index])],
                    ));
                };
                g[index] = Some((m, p));
                let snapshot = *g;
                self.persist_originals(&snapshot);
            }
        }
        self.write_reg(self.spec.mode[index], 0)?;
        self.write_reg(self.spec.pwm_cmd[index], duty)?;
        Ok(())
    }

    /// NCT668x manual-mode write (Nct677X.cs:728-753). Called with `self.io`
    /// already held.
    ///
    /// The EC only latches a new command inside a request/complete handshake:
    /// 0xA01=0x80 -> 50 ms -> set the channel's bit in 0xA00 -> write
    /// 0xA28+index -> 0xA01=0x40 -> 50 ms. Sending the command directly
    /// without that handshake is ignored by the EC.
    fn set_ec_control(&self, index: usize, duty: u8) -> Result<(), String> {
        debug_assert_eq!(self.spec.access, AccessKind::Ec);
        let mode_reg = self.spec.mode[index];
        let cmd_reg = self.spec.pwm_cmd[index];
        let req_reg = self.ec_request_reg(index);
        // Save the original control bit and PWM command (only once). The
        // saved "mode" byte is just the channel's bit, like LHM's
        // _initialFanControlMode: restore merges it back into the current
        // 0xA00 byte instead of overwriting other channels' bits.
        {
            let mut g = self.initial.lock().unwrap_or_else(|e| e.into_inner());
            if g[index].is_none() {
                let mode = self.read_ec_reg(mode_reg).ok_or_else(|| {
                    i18n::trf(
                        "读取 NCT668x 风扇控制模式寄存器 0x{:03X} 失败",
                        &[&format!("{:03X}", mode_reg)],
                    )
                })?;
                let cmd = self.read_ec_reg(cmd_reg).ok_or_else(|| {
                    i18n::trf(
                        "读取 NCT668x 风扇 PWM 命令寄存器 0x{:03X} 失败",
                        &[&format!("{:03X}", cmd_reg)],
                    )
                })?;
                g[index] = Some((mode & (1u8 << index), cmd));
                // keep the lock held while persisting, so a concurrent channel
                // cannot overwrite the sidecar with a snapshot missing this one
                self.persist_originals(&g);
            }
        }
        let mut mode = self.read_ec_reg(mode_reg).ok_or_else(|| {
            i18n::trf(
                "读取 NCT668x 风扇控制模式寄存器 0x{:03X} 失败",
                &[&format!("{:03X}", mode_reg)],
            )
        })?;
        mode |= 1u8 << index;
        self.write_ec_reg(req_reg, 0x80)?;
        std::thread::sleep(std::time::Duration::from_millis(50));
        self.write_ec_reg(mode_reg, mode)?;
        self.write_ec_reg(cmd_reg, duty)?;
        self.write_ec_reg(req_reg, 0x40)?;
        std::thread::sleep(std::time::Duration::from_millis(50));
        Ok(())
    }

    /// The per-control PWM request register (0xA01 on all three chips).
    fn ec_request_reg(&self, index: usize) -> u16 {
        self.spec
            .ec
            .expect("Ec access kind requires an EcSpec")
            .request[index]
    }

    /// NCT668x restore (Nct677X.cs:1499-1515): read 0xA00, clear this
    /// channel's bit, OR the saved bit back, write it, then the same
    /// request/complete handshake around the saved PWM command. Note the
    /// order differs from `set_ec_control` (mode first, then request), as in
    /// the reference. Called with `self.io` already held.
    fn restore_ec_control(&self, index: usize, saved_mode_bit: u8, saved_cmd: u8) -> bool {
        debug_assert_eq!(self.spec.access, AccessKind::Ec);
        let mode_reg = self.spec.mode[index];
        let req_reg = self.ec_request_reg(index);
        let Some(mode) = self.read_ec_reg(mode_reg) else {
            return false;
        };
        let restored_mode = (mode & !(1u8 << index)) | saved_mode_bit;
        if self.write_ec_reg(mode_reg, restored_mode).is_err() {
            return false;
        }
        if self.write_ec_reg(req_reg, 0x80).is_err() {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        if self.write_ec_reg(self.spec.pwm_cmd[index], saved_cmd).is_err() {
            return false;
        }
        if self.write_ec_reg(req_reg, 0x40).is_err() {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        true
    }

    /// Hand the channel back to BIOS control by restoring the registers that
    /// were active before our first override. Returns false if we never
    /// touched this channel (nothing to restore) or the restore writes failed
    /// — in which case the captured originals are kept, because the channel
    /// is still in software mode and a later attempt must try again.
    pub fn restore_auto(&self, index: usize) -> bool {
        if index >= self.spec.controls {
            return false;
        }
        self.load_originals();
        let _io = self.io.lock().unwrap_or_else(|e| e.into_inner());
        let mut g = self.initial.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((m, p)) = g[index] {
            let restored = if self.spec.access == AccessKind::Ec {
                self.restore_ec_control(index, m, p)
            } else {
                self.write_reg(self.spec.mode[index], m).is_ok()
                    && self.write_reg(self.spec.pwm_cmd[index], p).is_ok()
            };
            if !restored {
                return false;
            }
            g[index] = None;
            // Keep the sidecar in sync, so a later process does not "restore" a
            // channel that is already back on the BIOS.
            self.persist_originals(&g);
            true
        } else {
            false
        }
    }

    /// Startup self-heal: hand back every channel with a captured original,
    /// same contract as `ite::Ite::restore_pending`. A crash while a channel
    /// was in software mode leaves no BIOS-side restore trigger on NCT either,
    /// and the daemon path has no Auto-channel loop of its own — so whatever
    /// process comes up next finishes the hand-back from the sidecar.
    pub fn restore_pending(&self) -> usize {
        self.load_originals();
        let mut healed = 0;
        for i in 0..self.spec.controls {
            if self.restore_auto(i) {
                healed += 1;
            }
        }
        healed
    }

    pub fn set_duty_pct(&self, index: usize, pct: f32) -> Result<(), String> {
        if !pct.is_finite() {
            return Err(i18n::trf("非法的风扇占空比：{}", &[&pct.to_string()]));
        }
        let duty = ((pct.clamp(0.0, 100.0) / 100.0) * 255.0).round() as u8;
        self.set_control_raw(index, duty)
    }

    /// Where the captured BIOS originals live. Next to the exe like the config:
    /// the in-memory copy dies with the process while the chip stays in software
    /// mode, so without this file a restart (or the successor instance) could no
    /// longer hand a channel back to the BIOS.
    /// Dual-SuperIO boards can have two Nuvoton chips, so the file name carries
    /// the chip name and runtime base port to keep their originals apart.
    fn originals_path(&self) -> std::path::PathBuf {
        if !self.originals.as_os_str().is_empty() {
            return self.originals.clone();
        }
        let name = format!(
            "fan-tune-originals-{}-{:04X}.json",
            self.spec.name, self.port
        );
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join(&name)))
            .unwrap_or_else(|| std::path::PathBuf::from(name))
    }

    /// Identity recorded in the sidecar: a file written by another chip (or
    /// another base port on a dual-SuperIO board) must never be loaded as ours.
    pub fn originals_identity(&self) -> String {
        format!("{}@{:04X}", self.spec.name, self.port)
    }

    /// Fill cache slots that are still empty from the sidecar — exactly once
    /// per instance. Best effort: a missing, unreadable, stale or corrupt
    /// file just means "no originals known yet", i.e. the first write captures
    /// live; afterwards the in-memory `initial` is the only source of truth,
    /// so neither duty writes nor `restore_auto` pay for file IO again.
    fn load_originals(&self) {
        if self.originals_loaded.is_completed() {
            return;
        }
        self.originals_loaded.call_once(|| {
            let Ok(text) = std::fs::read_to_string(self.originals_path()) else {
                return;
            };
            let Ok(saved) = serde_json::from_str::<OriginalsFile>(&text) else {
                return;
            };
            // Recorded in an earlier boot session: the BIOS has re-initialized
            // the chip since, so the live registers are a better source than a
            // record that may have caught our own leftover software mode.
            if saved.boot != boot_stamp() {
                return;
            }
            // A sidecar from another chip / another SuperIO slot on the same
            // board describes different registers: never use it as ours.
            if saved.chip != self.originals_identity() {
                return;
            }
            let Ok(mut g) = self.initial.lock() else { return };
            for (i, e) in saved.orig.into_iter().enumerate().take(MAX_FAN_SLOTS) {
                if i < g.len() && g[i].is_none() {
                    g[i] = e;
                }
            }
        });
    }

    fn persist_originals(&self, g: &[Option<(u8, u8)>; MAX_FAN_SLOTS]) {
        let file = OriginalsFile {
            boot: boot_stamp(),
            chip: self.originals_identity(),
            orig: g.to_vec(),
        };
        if let Ok(text) = serde_json::to_string(&file) {
            write_originals_atomic(&self.originals_path(), &text);
        }
    }
}

/// Write a sidecar file atomically: temp file next to the target, then a
/// rename within the same directory. A plain write cut short by a crash or
/// power loss used to leave a truncated JSON behind; the loader silently
/// ignores that — and the next capture would then record our own software-mode
/// registers as the "BIOS original", losing the real one for good. The worst
/// case now is the previous complete file staying in place.
fn write_originals_atomic(path: &std::path::Path, text: &str) {
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// The captured BIOS fan registers plus the boot they were captured in and the
/// chip identity they belong to.
#[derive(serde::Serialize, serde::Deserialize)]
struct OriginalsFile {
    /// Boot instant (unix seconds). The BIOS re-initializes the chip at POST, so
    /// anything recorded before this boot describes a state that no longer
    /// exists — and it may well be our own leftover software mode, captured
    /// after a previous run had already taken the channel over.
    boot: u64,
    /// Chip name + runtime base port, e.g. "NCT6796D-R@0290". Prevents two
    /// SuperIO chips on the same board from swapping each other's originals.
    chip: String,
    orig: Vec<Option<(u8, u8)>>,
}

/// Unix seconds of the last boot = now − uptime.
fn boot_stamp() -> u64 {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetTickCount64() -> u64;
    }
    let uptime = unsafe { GetTickCount64() } / 1000;
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs().saturating_sub(uptime))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tables this file hard-coded before it learned other chips. The
    /// NCT6796D-R profile must still reproduce them byte for byte — that is the
    /// evidence that adding chip profiles did not change behaviour on the
    /// machine this was developed on.
    #[test]
    fn nct6796dr_profile_matches_the_original_tables() {
        let s = &SP_6796DR;
        assert!(s.usable);
        assert_eq!(s.name, "NCT6796D-R");
        assert_eq!(s.fans, 7);
        assert_eq!(
            s.rpm,
            [0x4B0, 0x4B2, 0x4B4, 0x4B6, 0x4B8, 0x4BA, 0x4CC]
        );
        assert_eq!(
            s.pwm_out,
            [0x001, 0x003, 0x011, 0x013, 0x015, 0x017, 0x029]
        );
        assert_eq!(
            s.pwm_cmd,
            [0x109, 0x209, 0x309, 0x809, 0x909, 0xA09, 0xB09]
        );
        assert_eq!(
            s.mode,
            [0x102, 0x202, 0x302, 0x802, 0x902, 0xA02, 0xB02]
        );
        assert_eq!(
            s.temps,
            [
                (0x073, 0x074, 7, 0x100),
                (0x075, 0x076, 7, 0x200),
                (0x077, 0x078, 7, 0x300),
                (0x079, 0x07A, 7, 0x800),
                (0x07B, 0x07C, 7, 0x900),
                (0x07D, 0x07E, 7, 0xA00),
                (0x4A0, 0x49E, 6, 0xB00),
                (0x027, 0x000, -1, 0x621),
            ]
        );
        assert_eq!(s.voltages.len(), 16);
        assert_eq!(s.voltages[0], 0x480);
        assert_eq!(s.voltages[15], 0x48F);
    }

    /// Every drivable profile must have a register for each of its fans,
    /// otherwise a write would index past the table (or, worse, hit the wrong
    /// register). Also: an unusable chip must explain itself.
    #[test]
    fn profiles_are_internally_consistent() {
        for m in CHIPS {
            let s = m.spec;
            assert!(!s.name.is_empty());
            if !s.usable {
                assert!(
                    !s.note.is_empty(),
                    "{} is not usable but has no explanation",
                    s.name
                );
                continue;
            }
            assert!(s.note.is_empty());
            assert!(s.fans > 0 && s.fans <= MAX_FAN_SLOTS);
            assert!(s.controls > 0 && s.controls <= s.fans);
            for (what, len, need) in [
                ("rpm", s.rpm.len(), s.fans),
                ("pwm_out", s.pwm_out.len(), s.controls),
                ("pwm_cmd", s.pwm_cmd.len(), s.controls),
                ("mode", s.mode.len(), s.controls),
            ] {
                assert!(
                    len >= need,
                    "{}: {what} has {len} registers for {need} slots",
                    s.name
                );
            }
            match s.access {
                AccessKind::Lpc => {
                    assert!(s.temps.len() >= 7, "{}: too few temperature slots", s.name);
                    assert_eq!(s.voltages.len(), 16);
                    assert!(s.ec.is_none());
                }
                AccessKind::Ec => {
                    // NCT668x: 17 fan slots, 8 controls, fixed temperature
                    // pairs and the ESIO-only tables.
                    assert_eq!(s.fans, 17);
                    assert_eq!(s.controls, 8);
                    assert!(s.temps.is_empty());
                    let ec = s.ec.as_ref().expect("Ec access kind without an EcSpec");
                    assert_eq!(ec.temps.len(), 11);
                    assert_eq!(ec.voltages.len(), 14);
                    assert_eq!(ec.request.len(), s.controls);
                    assert!(ec.fan_count.contains(&0x852));
                }
            }
        }
    }

    /// Someone else's machine: the chip is not in the table at all. `detect`
    /// must return None (so it reports "no supported chip" and exits) rather
    /// than falling back to some default register map — writing a real chip's
    /// registers to unknown hardware is the one failure this must never have.
    #[test]
    fn unknown_chips_are_not_guessed() {
        // ids we have never heard of, and a known id with an unknown revision
        for (id, rev) in [(0x00u8, 0x00u8), (0xFF, 0xFF), (0xA0, 0x11), (0xD4, 0x99)] {
            assert!(
                lookup_chip(id, rev).is_none(),
                "id 0x{id:02X} rev 0x{rev:02X} must not resolve to a register map"
            );
        }
    }

    /// The chips we recognise but refuse to drive must say why, in the user's
    /// language, because `detect` surfaces `note` verbatim in a dialog.
    #[test]
    fn refused_chips_explain_themselves() {
        for (id, rev, why) in [
            (0xD8u8, 0x02u8, "ambiguous / same id-rev as another chip"),
            (0xB4, 0x70, "read-only, no writable fan registers"),
        ] {
            let s = lookup_chip(id, rev).unwrap_or_else(|| panic!("{id:02X}/{rev:02X} unresolved"));
            assert!(!s.usable, "{why} should be refused");
            assert!(!s.note.is_empty(), "{why} must explain itself to the user");
            assert_eq!(s.fans, 0, "{why} must expose no fans to drive");
        }
    }
    /// Id/revision matching, including the masked revisions (NCT6779D answers
    /// with a whole 0x6x range) and the two chips we deliberately refuse.
    #[test]
    fn chip_matching_by_id_and_revision() {
        assert_eq!(lookup_chip(0xD4, 0x2A).unwrap().name, "NCT6796D-R");
        assert_eq!(lookup_chip(0xD4, 0x23).unwrap().name, "NCT6796D");
        assert_eq!(lookup_chip(0xD4, 0x2B).unwrap().name, "NCT6798D");
        assert_eq!(lookup_chip(0xD4, 0x51).unwrap().name, "NCT6797D");
        assert_eq!(lookup_chip(0xC5, 0x6F).unwrap().name, "NCT6779D");
        assert_eq!(lookup_chip(0xC5, 0x70).map(|s| s.name), None);
        assert_eq!(lookup_chip(0xD8, 0x06).unwrap().name, "NCT6701D");
        // NCT6683D / 6686D / 6687D are drivable through the ESIO path
        for (id, rev, name) in [
            (0xC7u8, 0x32u8, "NCT6683D"),
            (0xD4, 0x40, "NCT6686D"),
            (0xD4, 0x41, "NCT6686D"),
            (0xD5, 0x92, "NCT6687D"),
        ] {
            let s = lookup_chip(id, rev).unwrap();
            assert_eq!(s.name, name);
            assert!(s.usable, "{name} must be drivable");
            assert_eq!(s.access, AccessKind::Ec);
            assert_eq!((s.fans, s.controls), (17, 8));
        }
        // same id/rev as another chip: recognised, refused with a reason
        assert!(!lookup_chip(0xD8, 0x02).unwrap().usable);
        // a fan count of 5 or 6 keeps the unused channels out of reach
        assert_eq!(lookup_chip(0xC5, 0x60).unwrap().fans, 5);
        assert_eq!(lookup_chip(0xC8, 0x03).unwrap().fans, 6);
        // nothing at all
        assert!(lookup_chip(0x00, 0x00).is_none());
        assert!(lookup_chip(0xFF, 0xFF).is_none());
    }
}

#[cfg(test)]
mod hw_tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::sync::{Arc, Mutex};

    /// A simulated NCT6796D-R EC space: 16 banks of 256 bytes, reached
    /// through the index/data port pair exactly like the real chip.
    ///
    /// This is what `PortIo` bought: the bank cache, the BIOS hand-back and
    /// the out-of-range guard can now be exercised without a kernel driver.
    /// `dead_reads` / `fail_writes` simulate a wedged bus / refused kernel
    /// transaction, which is what the real `Driver` surfaces as
    /// `None` / `Err` — the failure modes the register logic has to survive.
    struct FakeEc {
        banks: Arc<Mutex<HashMap<u8, [u8; 256]>>>,
        cur_bank: Arc<Mutex<Option<u8>>>,
        idx_reg: Arc<Mutex<u8>>,
        /// counts every real port operation, so a cache regression shows up
        /// as a number, not as a guess
        ops: Arc<AtomicUsize>,
        /// when set, reads fail (checked read = None, plain read = 0)
        dead_reads: Arc<AtomicBool>,
        /// when set, writes are refused (Err)
        fail_writes: Arc<AtomicBool>,
        base: u16,
    }

    impl FakeEc {
        fn new(base: u16) -> Self {
            FakeEc {
                banks: Arc::new(Mutex::new(HashMap::new())),
                cur_bank: Arc::new(Mutex::new(None)),
                idx_reg: Arc::new(Mutex::new(0)),
                ops: Arc::new(AtomicUsize::new(0)),
                dead_reads: Arc::new(AtomicBool::new(false)),
                fail_writes: Arc::new(AtomicBool::new(false)),
                base,
            }
        }
        fn set(&self, addr: u16, v: u8) {
            let mut b = self.banks.lock().unwrap();
            b.entry((addr >> 8) as u8).or_insert([0; 256])[(addr & 0xFF) as usize] = v;
        }
        fn get(&self, addr: u16) -> u8 {
            let b = self.banks.lock().unwrap();
            b.get(&((addr >> 8) as u8))
                .map(|p| p[(addr & 0xFF) as usize])
                .unwrap_or(0)
        }
    }

    impl Clone for FakeEc {
        fn clone(&self) -> Self {
            FakeEc {
                banks: self.banks.clone(),
                cur_bank: self.cur_bank.clone(),
                idx_reg: self.idx_reg.clone(),
                ops: self.ops.clone(),
                dead_reads: self.dead_reads.clone(),
                fail_writes: self.fail_writes.clone(),
                base: self.base,
            }
        }
    }

    impl PortIo for FakeEc {
        fn read_io_port_checked(&self, port: u16) -> Option<u8> {
            if self.dead_reads.load(std::sync::atomic::Ordering::Relaxed) {
                return None;
            }
            self.ops.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if port == self.base + 6 {
                let bank = *self.cur_bank.lock().unwrap();
                let idx = *self.idx_reg.lock().unwrap();
                let b = self.banks.lock().unwrap();
                Some(
                    b.get(&bank.unwrap_or(0))
                        .map(|p| p[idx as usize])
                        .unwrap_or(0),
                )
            } else {
                Some(0)
            }
        }
        fn write_io_port(&self, port: u16, value: u8) -> Result<(), String> {
            if self.fail_writes.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("fake write refused".into());
            }
            self.ops.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if port == self.base + 5 {
                *self.idx_reg.lock().unwrap() = value;
            } else if port == self.base + 6 {
                let idx = *self.idx_reg.lock().unwrap();
                if idx == 0x4E {
                    *self.cur_bank.lock().unwrap() = Some(value);
                } else {
                    let bank = *self.cur_bank.lock().unwrap();
                    let mut b = self.banks.lock().unwrap();
                    b.entry(bank.unwrap_or(0)).or_insert([0; 256])[idx as usize] = value;
                }
            }
            Ok(())
        }
    }

    /// A simulated NCT668x ESIO window: page register at base+4, index at
    /// base+5, data at base+6. The page starts released (0xFF) and every
    /// successful access must leave it released again — a missing finally is
    /// visible as `page_now() != 0xFF` (and a subsequent poll would spin).
    struct FakeEsio {
        pages: Arc<Mutex<HashMap<u8, [u8; 256]>>>,
        page: Arc<Mutex<u8>>,
        index: Arc<Mutex<u8>>,
        ops: Arc<AtomicUsize>,
        dead_reads: Arc<AtomicBool>,
        fail_writes: Arc<AtomicBool>,
        /// Every monitor-register write, as (full 16-bit address, value).
        log: Arc<Mutex<Vec<(u16, u8)>>>,
        base: u16,
    }

    impl FakeEsio {
        fn new(base: u16) -> Self {
            FakeEsio {
                pages: Arc::new(Mutex::new(HashMap::new())),
                page: Arc::new(Mutex::new(0xFF)),
                index: Arc::new(Mutex::new(0)),
                ops: Arc::new(AtomicUsize::new(0)),
                dead_reads: Arc::new(AtomicBool::new(false)),
                fail_writes: Arc::new(AtomicBool::new(false)),
                log: Arc::new(Mutex::new(Vec::new())),
                base,
            }
        }
        fn set(&self, addr: u16, v: u8) {
            self.pages.lock().unwrap().entry((addr >> 8) as u8).or_insert([0; 256])
                [(addr & 0xFF) as usize] = v;
        }
        fn get(&self, addr: u16) -> u8 {
            self.pages
                .lock()
                .unwrap()
                .get(&((addr >> 8) as u8))
                .map(|p| p[(addr & 0xFF) as usize])
                .unwrap_or(0)
        }
        fn page_now(&self) -> u8 {
            *self.page.lock().unwrap()
        }
        fn take_log(&self) -> Vec<(u16, u8)> {
            std::mem::take(&mut *self.log.lock().unwrap())
        }
    }

    impl Clone for FakeEsio {
        fn clone(&self) -> Self {
            FakeEsio {
                pages: self.pages.clone(),
                page: self.page.clone(),
                index: self.index.clone(),
                ops: self.ops.clone(),
                dead_reads: self.dead_reads.clone(),
                fail_writes: self.fail_writes.clone(),
                log: self.log.clone(),
                base: self.base,
            }
        }
    }

    impl PortIo for FakeEsio {
        fn read_io_port_checked(&self, port: u16) -> Option<u8> {
            if self.dead_reads.load(std::sync::atomic::Ordering::Relaxed) {
                return None;
            }
            self.ops.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if port == self.base + 4 {
                Some(self.page_now())
            } else if port == self.base + 6 {
                let page = *self.page.lock().unwrap();
                let idx = *self.index.lock().unwrap();
                Some(
                    self.pages
                        .lock()
                        .unwrap()
                        .get(&page)
                        .map(|p| p[idx as usize])
                        .unwrap_or(0),
                )
            } else {
                Some(0xFF)
            }
        }
        fn write_io_port(&self, port: u16, value: u8) -> Result<(), String> {
            if self.fail_writes.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("fake write refused".into());
            }
            self.ops.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if port == self.base + 4 {
                *self.page.lock().unwrap() = value;
            } else if port == self.base + 5 {
                *self.index.lock().unwrap() = value;
            } else if port == self.base + 6 {
                let page = *self.page.lock().unwrap();
                if page != 0xFF {
                    let idx = *self.index.lock().unwrap();
                    self.pages.lock().unwrap().entry(page).or_insert([0; 256])[idx as usize] =
                        value;
                    self.log
                        .lock()
                        .unwrap()
                        .push((((page as u16) << 8) | idx as u16, value));
                }
            }
            Ok(())
        }
    }

    /// `Nct` can only be built by `detect`, which needs a real chip. These
    /// tests go through the private constructor the same way `detect` does.
    fn nct_on(ec: FakeEc, base: u16) -> Nct<FakeEc> {
        // Each instance gets its own sidecar, so no test can observe another's
        // captured originals.
        let path = std::env::temp_dir().join(format!(
            "fantune-originals-{}-{}.json",
            std::process::id(),
            // One number per instance, drawn from a process-wide sequence.
            {
                static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        ));
        let _ = std::fs::remove_file(&path);
        Nct {
            driver: ec,
            port: base,
            spec: &SP_6796DR,
            initial: std::sync::Mutex::new(std::array::from_fn(|_| None)),
            originals_loaded: std::sync::Once::new(),
            io: std::sync::Arc::new(std::sync::Mutex::new(())),
            slow: Default::default(),
            originals: path,
        }
    }

    /// Same construction helper for the ESIO family, with its own sidecar.
    fn nct_on_ec(esio: FakeEsio, base: u16, spec: &'static ChipSpec) -> Nct<FakeEsio> {
        let path = std::env::temp_dir().join(format!(
            "fantune-originals-ec-{}-{}.json",
            std::process::id(),
            {
                static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        ));
        let _ = std::fs::remove_file(&path);
        Nct {
            driver: esio,
            port: base,
            spec,
            initial: std::sync::Mutex::new(std::array::from_fn(|_| None)),
            originals_loaded: std::sync::Once::new(),
            io: std::sync::Arc::new(std::sync::Mutex::new(())),
            slow: Default::default(),
            originals: path,
        }
    }

    /// The bank cache is the single biggest port-traffic saving in the file.
    /// Two registers in the same bank must cost one bank switch, not two.
    #[test]
    fn consecutive_reads_in_one_bank_switch_the_bank_once() {
        let ec = FakeEc::new(0x290);
        ec.set(0x073, 60);
        ec.set(0x075, 70);
        let nct = nct_on(ec.clone(), 0x290);
        let ops_before = ec.ops.load(std::sync::atomic::Ordering::Relaxed);
        let mut bank = None;
        let a = nct.read_reg_cached(0x073, &mut bank);
        let b = nct.read_reg_cached(0x075, &mut bank);
        assert_eq!((a, b), (Some(60), Some(70)), "both registers must read back");
        // 2 reads x (idx + data) + 1 bank select (idx + data) = 6
        let used = ec.ops.load(std::sync::atomic::Ordering::Relaxed) - ops_before;
        assert_eq!(used, 6, "one bank switch for two reads in the same bank: {used}");
    }

    /// Crossing a bank must switch it again — the cache must not lie.
    #[test]
    fn crossing_banks_switches_again() {
        let ec = FakeEc::new(0x290);
        ec.set(0x073, 60); // bank 0
        ec.set(0x4B0, 12); // bank 4
        let nct = nct_on(ec.clone(), 0x290);
        let mut bank = None;
        assert_eq!(nct.read_reg_cached(0x073, &mut bank), Some(60));
        assert_eq!(nct.read_reg_cached(0x4B0, &mut bank), Some(12));
    }

    /// The safety property that matters most: a channel above the chip's fan
    /// count must be refused, because those registers belong to something else.
    #[test]
    fn writes_above_the_fan_count_are_refused() {
        let ec = FakeEc::new(0x290);
        let nct = nct_on(ec, 0x290);
        assert_eq!(SP_6796DR.fans, 7);
        assert!(nct.set_control_raw(7, 128).is_err());
        assert!(nct.set_control_raw(0, 128).is_ok());
    }

    /// A 5-fan chip (NCT6779D) must refuse channels 5 and 6 even though the
    /// config always carries 7. `default_with_7` builds seven channels what-
    /// ever the chip is, so the guard is the only thing keeping a write away
    /// from registers that belong to another function.
    #[test]
    fn a_five_fan_chip_refuses_channels_5_and_6() {
        let ec = FakeEc::new(0x290);
        let mut nct = Nct {
            driver: ec.clone(),
            port: 0x290,
            spec: &SP_6779D,
            initial: std::sync::Mutex::new(std::array::from_fn(|_| None)),
            originals_loaded: std::sync::Once::new(),
            io: std::sync::Arc::new(std::sync::Mutex::new(())),
            slow: Default::default(),
            originals: std::path::PathBuf::new(),
        };
        nct.originals = std::env::temp_dir().join(format!(
            "fantune-originals-5fan-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&nct.originals);
        assert_eq!(SP_6779D.fans, 5);
        assert_eq!(nct.fan_count(), 5);
        for i in 0..5 {
            assert!(nct.set_control_raw(i, 128).is_ok(), "channel {i} is real");
        }
        for i in 5..7 {
            assert!(nct.set_control_raw(i, 128).is_err(), "channel {i} has no hardware");
            assert!(!nct.restore_auto(i), "nothing to hand back on channel {i}");
        }
        // and the registers behind the phantom channels were never touched
        assert_eq!(ec.get(FAM_MODE[5]), 0);
        assert_eq!(ec.get(FAM_CMD[6]), 0);
    }
    /// Taking over a channel and handing it back must leave the registers
    /// exactly as the BIOS had them — this is the "don't leave the chip in
    /// software mode" promise the README makes.
    #[test]
    fn restore_auto_writes_back_the_captured_registers() {
        let ec = FakeEc::new(0x290);
        // BIOS state: mode register = 0x81 (automatic), duty = 0x33
        ec.set(FAM_MODE[0], 0x81);
        ec.set(FAM_CMD[0], 0x33);
        let nct = nct_on(ec.clone(), 0x290);
        assert!(nct.set_control_raw(0, 200).is_ok());
        // software mode + our duty
        assert_eq!(ec.get(FAM_MODE[0]), 0);
        assert_eq!(ec.get(FAM_CMD[0]), 200);
        assert!(nct.restore_auto(0));
        assert_eq!(ec.get(FAM_MODE[0]), 0x81, "BIOS mode restored");
        assert_eq!(ec.get(FAM_CMD[0]), 0x33, "BIOS duty restored");
    }

    /// Handing back a channel we never touched must be a no-op, not a write
    /// of zeros into the control registers.
    #[test]
    fn restore_auto_on_an_untouched_channel_does_nothing() {
        let ec = FakeEc::new(0x290);
        ec.set(FAM_MODE[0], 0x81);
        ec.set(FAM_CMD[0], 0x33);
        let nct = nct_on(ec.clone(), 0x290);
        assert!(!nct.restore_auto(0));
        assert_eq!(ec.get(FAM_MODE[0]), 0x81);
        assert_eq!(ec.get(FAM_CMD[0]), 0x33);
    }

    // ---------- dead reads (B1) ----------

    /// A wedged bus (every transaction fails) must not look like a bundle of
    /// 0 °C readings: no temperatures may reach the control loop, or the
    /// curve would steer from fiction and the safe-duty fallback would never
    /// know anything was wrong.
    #[test]
    fn dead_transactions_produce_no_temperatures() {
        let ec = FakeEc::new(0x290);
        // route every slot to a real probe with plausible values underneath
        ec.set(0x100, 1); // SYSTIN
        ec.set(0x073, 45);
        let nct = nct_on(ec, 0x290);
        assert_eq!(nct.read_temps().len(), 1, "healthy bus: one reading");

        // simulate the driver/backend dying
        nct.driver.dead_reads.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(
            nct.read_temps().is_empty(),
            "a failed transaction is not a temperature"
        );
    }

    /// All-ones registers (idle bus) decode to -1.0/-0.5 °C, which sits inside
    /// the LHM range check; they must be discarded as untrusted all the same.
    #[test]
    fn all_ones_registers_are_not_a_temperature() {
        let ec = FakeEc::new(0x290);
        for (reg, half, _bit, src) in TEMPS_8 {
            ec.set(reg, 0xFF);
            if half != 0 {
                ec.set(half, 0xFF);
            }
            ec.set(src, 0xFF); // 0xFF & 0x1F = 31 = "VIRTUAL" route
        }
        let nct = nct_on(ec, 0x290);
        let r = nct.read_all(false);
        assert!(r.temps.is_empty(), "0xFF bytes must not reach the control list");
        assert!(
            r.detailed_temps.iter().all(|t| t.floating),
            "every 0xFF slot is shown as floating: {:?}",
            r.detailed_temps
        );
    }

    /// All-zero registers: routes resolve to nothing (source 0 is reserved),
    /// so nothing reaches the control loop — and a 0 °C value never masquerades
    /// as a real reading.
    #[test]
    fn all_zero_registers_produce_no_temperatures() {
        let ec = FakeEc::new(0x290);
        for (reg, half, _bit, src) in TEMPS_8 {
            ec.set(reg, 0x00);
            if half != 0 {
                ec.set(half, 0x00);
            }
            ec.set(src, 0x00);
        }
        let nct = nct_on(ec, 0x290);
        assert!(nct.read_temps().is_empty());
    }

    /// CPU-side probes have a physical floor at 0 °C: a PECI reading of 0.0 °C
    /// (the classic dead-EC pattern) must be discarded, while a realistic one
    /// passes — and an ambient probe at 0.0 °C stays valid (cold rooms exist).
    #[test]
    fn cpu_probes_reject_freezing_readings_ambient_does_not() {
        let ec = FakeEc::new(0x290);
        ec.set(0x100, 16); // slot 0 -> PECI_0 (CPU)
        ec.set(0x300, 1); // slot 2 -> SYSTIN (ambient)
        ec.set(0x073, 0); // PECI reads 0.0 °C
        ec.set(0x077, 0); // SYSTIN reads 0.0 °C
        let nct = nct_on(ec, 0x290);
        let temps = nct.read_temps();
        assert!(
            !temps.iter().any(|(n, _)| n.starts_with("PECI")),
            "a 0 °C CPU reading is dead, not cold: {temps:?}"
        );
        assert!(
            temps.iter().any(|(n, t)| n == "SYSTIN" && *t == 0.0),
            "an ambient probe may legitimately read 0 °C: {temps:?}"
        );
    }

    /// A dead read must not poison the route cache: the old code cached the
    /// source resolved from a failed transaction (0xFF -> "VIRTUAL") for the
    /// whole process life, so the slot never recovered even after the bus did.
    #[test]
    fn a_failed_route_read_is_not_cached() {
        let ec = FakeEc::new(0x290);
        ec.set(0x073, 50);
        let nct = nct_on(ec.clone(), 0x290);
        nct.driver.dead_reads.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(nct.read_temps().is_empty(), "bus dead: nothing");
        // bus revives, slot routed to PECI
        nct.driver.dead_reads.store(false, std::sync::atomic::Ordering::Relaxed);
        ec.set(0x100, 16);
        let temps = nct.read_temps();
        assert_eq!(temps, vec![("PECI_0 (CPU)".to_string(), 50.0)]);
    }

    /// A genuinely VIRTUAL-routed slot still resolves and reports — the 0xFF
    /// route byte is only "dead" when the transaction itself failed.
    #[test]
    fn a_real_virtual_route_still_reports() {
        let ec = FakeEc::new(0x290);
        ec.set(0x100, 31); // VIRTUAL route, written by the BIOS
        ec.set(0x073, 42);
        let nct = nct_on(ec, 0x290);
        assert_eq!(
            nct.read_temps(),
            vec![("VIRTUAL".to_string(), 42.0)]
        );
    }

    // ---------- write failures (B4) ----------

    /// A refused register write must bubble out of `set_duty_pct` — the
    /// control loop counts these failures and engages the safe fallback;
    /// swallowing them here would leave the fan uncontrolled in silence.
    #[test]
    fn set_duty_pct_reports_refused_writes() {
        let ec = FakeEc::new(0x290);
        let nct = nct_on(ec, 0x290);
        assert!(nct.set_duty_pct(0, 50.0).is_ok());
        nct.driver
            .fail_writes
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let err = nct.set_duty_pct(0, 50.0).unwrap_err();
        assert!(!err.is_empty());
    }

    /// A failed `restore_auto` must keep the captured originals: the channel
    /// is still in software mode, and a later attempt has to try again with
    /// the BIOS values instead of finding nothing to restore.
    #[test]
    fn failed_restore_keeps_the_captured_originals() {
        let ec = FakeEc::new(0x290);
        ec.set(FAM_MODE[0], 0x81);
        ec.set(FAM_CMD[0], 0x33);
        let nct = nct_on(ec.clone(), 0x290);
        assert!(nct.set_control_raw(0, 200).is_ok());
        nct.driver
            .fail_writes
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(!nct.restore_auto(0), "refused writes: not restored");
        // writes work again: the originals are still there, the retry succeeds
        nct.driver
            .fail_writes
            .store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(nct.restore_auto(0));
        assert_eq!(ec.get(FAM_MODE[0]), 0x81);
        assert_eq!(ec.get(FAM_CMD[0]), 0x33);
    }

    /// The startup self-heal the daemon relies on (`Chip::restore_pending`
    /// → `Nct::restore_pending`): a fresh instance whose predecessor crashed
    /// with channels in software mode reads the sidecar and hands every
    /// captured channel back, the same contract as `ite::Ite::restore_pending`.
    #[test]
    fn restore_pending_heals_every_captured_channel_from_the_sidecar() {
        let ec = FakeEc::new(0x290);
        ec.set(FAM_MODE[0], 0x81);
        ec.set(FAM_CMD[0], 0x33);
        ec.set(FAM_MODE[1], 0x82);
        ec.set(FAM_CMD[1], 0x44);
        let nct = nct_on(ec.clone(), 0x290);
        assert!(nct.set_control_raw(0, 200).is_ok());
        assert!(nct.set_control_raw(1, 100).is_ok());
        let path = nct.originals_path();
        assert!(path.exists(), "capture wrote the sidecar");

        // The next process: same boot, same chip — its registers carry the
        // leftover software mode, and the sidecar describes what the BIOS had.
        let ec2 = FakeEc::new(0x290);
        ec2.set(FAM_MODE[0], ec.get(FAM_MODE[0]));
        ec2.set(FAM_CMD[0], ec.get(FAM_CMD[0]));
        ec2.set(FAM_MODE[1], ec.get(FAM_MODE[1]));
        ec2.set(FAM_CMD[1], ec.get(FAM_CMD[1]));
        let mut nct2 = nct_on(ec2.clone(), 0x290);
        nct2.originals = path.clone();
        assert_eq!(nct2.restore_pending(), 2, "both channels handed back");
        assert_eq!(ec2.get(FAM_MODE[0]), 0x81, "BIOS mode restored");
        assert_eq!(ec2.get(FAM_CMD[0]), 0x33, "BIOS duty restored");
        assert_eq!(ec2.get(FAM_MODE[1]), 0x82);
        assert_eq!(ec2.get(FAM_CMD[1]), 0x44);
        assert_eq!(nct2.restore_pending(), 0, "nothing left to restore");
        let saved: OriginalsFile =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(saved.orig[..2].iter().all(|o| o.is_none()), "sidecar cleared");
        let _ = std::fs::remove_file(&path);
    }

    // ---------- originals sidecar cache (B2) ----------

    /// The sidecar is read exactly once per instance. Rewriting the file after
    /// the first load must not change what a later capture or restore uses —
    /// otherwise every duty write would be a disk read, and a file rewritten
    /// mid-session could silently swap the "BIOS originals".
    #[test]
    fn originals_sidecar_is_read_once_per_instance() {
        let ec = FakeEc::new(0x290);
        ec.set(FAM_MODE[0], 0x81);
        ec.set(FAM_CMD[0], 0x33);
        let nct = nct_on(ec.clone(), 0x290);

        // seed the sidecar as an earlier process of this boot would have left it
        let path = nct.originals_path();
        let mut orig = vec![None; FAN_COUNT];
        orig[0] = Some((0x81, 0x33));
        std::fs::write(
            &path,
            serde_json::to_string(&OriginalsFile {
                boot: boot_stamp(),
                chip: nct.originals_identity(),
                orig,
            })
            .unwrap(),
        )
        .unwrap();

        assert!(nct.set_control_raw(0, 200).is_ok());
        assert!(nct.restore_auto(0), "sidecar originals must restore ch0");
        assert_eq!(ec.get(FAM_CMD[0]), 0x33);

        // rewrite the sidecar with different same-boot originals: after the
        // first load these must be ignored
        let mut orig2 = vec![None; FAN_COUNT];
        orig2[1] = Some((0x55, 0x77));
        std::fs::write(
            &path,
            serde_json::to_string(&OriginalsFile {
                boot: boot_stamp(),
                chip: nct.originals_identity(),
                orig: orig2,
            })
            .unwrap(),
        )
        .unwrap();

        // ch1 was never captured before: live registers (0, 0) are the truth,
        // and the freshly written (0x55, 0x77) must stay unused
        assert!(nct.set_control_raw(1, 100).is_ok());
        assert!(nct.restore_auto(1));
        assert_eq!(
            ec.get(FAM_MODE[1]),
            0,
            "the rewritten sidecar must not leak into a later capture"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// A failed read of either BIOS register must refuse the override and
    /// leave NO (0, 0) pseudo-original in memory or in the sidecar; once the
    /// bus recovers the next attempt captures the real BIOS values.
    #[test]
    fn dead_read_capture_refuses_the_override_and_never_persists_zeros() {
        let ec = FakeEc::new(0x290);
        ec.set(FAM_MODE[0], 0x81);
        ec.set(FAM_CMD[0], 0x33);
        let nct = nct_on(ec.clone(), 0x290);
        let path = nct.originals_path();

        ec.dead_reads.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(nct.set_control_raw(0, 200).is_err(), "cannot capture originals");
        assert!(
            nct.initial.lock().unwrap()[0].is_none(),
            "no (0, 0) pseudo-original in memory"
        );
        assert!(!path.exists(), "no sidecar written on a failed capture");
        assert_eq!(ec.get(FAM_MODE[0]), 0x81, "chip was not touched");
        assert_eq!(ec.get(FAM_CMD[0]), 0x33);

        ec.dead_reads.store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(nct.set_control_raw(0, 200).is_ok(), "retry after recovery");
        assert!(nct.restore_auto(0));
        assert_eq!(ec.get(FAM_MODE[0]), 0x81);
        assert_eq!(ec.get(FAM_CMD[0]), 0x33);
        let _ = std::fs::remove_file(&path);
    }

    /// A sidecar written by a different chip (or a different SuperIO slot on
    /// the same board) must be ignored, not used to hand back our channel.
    #[test]
    fn sidecar_from_another_chip_is_ignored() {
        let ec = FakeEc::new(0x290);
        ec.set(FAM_MODE[0], 0x81);
        ec.set(FAM_CMD[0], 0x33);
        let nct = nct_on(ec.clone(), 0x290);
        let path = nct.originals_path();
        let mut orig = vec![None; FAN_COUNT];
        orig[0] = Some((0x55, 0x77));
        std::fs::write(
            &path,
            serde_json::to_string(&OriginalsFile {
                boot: boot_stamp(),
                chip: "NCT6687D@0A00".to_string(),
                orig,
            })
            .unwrap(),
        )
        .unwrap();
        assert!(nct.set_control_raw(0, 200).is_ok());
        assert!(nct.restore_auto(0));
        assert_eq!(ec.get(FAM_MODE[0]), 0x81, "our own BIOS values, not the other chip's");
        assert_eq!(ec.get(FAM_CMD[0]), 0x33);
        let saved: OriginalsFile =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved.chip, nct.originals_identity());
        let _ = std::fs::remove_file(&path);
    }

    /// Non-finite duty must be refused before any port write.
    #[test]
    fn set_duty_pct_rejects_non_finite_pct() {
        let ec = FakeEc::new(0x290);
        let nct = nct_on(ec.clone(), 0x290);
        ec.set(FAM_MODE[0], 0x81);
        ec.set(FAM_CMD[0], 0x33);
        for pct in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(nct.set_duty_pct(0, pct).is_err(), "{pct} must be refused");
        }
        assert_eq!(ec.get(FAM_MODE[0]), 0x81, "no register was touched");
        assert_eq!(ec.get(FAM_CMD[0]), 0x33);
    }

    // ---------- NCT668x ESIO path ----------

    #[test]
    fn ec_esio_temperature_pairs_fraction_and_filters() {
        let esio = FakeEsio::new(0x290);
        esio.set(0x100, 45);
        esio.set(0x101, 0x80); // bit7 = +0.5 °C
        esio.set(0x102, 0xFA); // sbyte -6
        esio.set(0x103, 0x00);
        esio.set(0x104, 0xFF); // idle-bus integer byte -> filtered
        esio.set(0x105, 0x00);
        esio.set(0x106, 126); // > 125 °C -> filtered
        esio.set(0x107, 0x00);
        let nct = nct_on_ec(esio.clone(), 0x290, &SP_6683D);

        let temps = nct.read_temps();
        let get = |name: &str| temps.iter().find(|(n, _)| n == name).map(|(_, t)| *t);
        assert_eq!(get("Temperature #1"), Some(45.5));
        assert_eq!(get("Temperature #2"), Some(-6.0));
        assert_eq!(get("Temperature #3"), None, "0xFF must not be a temperature");
        assert_eq!(get("Temperature #4"), None, "out-of-range must be filtered");

        let r = nct.read_all(false);
        assert_eq!(r.detailed_temps.len(), 11);
        let d3 = r.detailed_temps.iter().find(|t| t.name == "Temperature #3").unwrap();
        assert!(d3.floating);
        assert_eq!(esio.page_now(), 0xFF, "every ESIO access must release the page");
    }

    #[test]
    fn ec_esio_fan_slots_are_raw_rpm_except_the_0x852_count_slot() {
        let esio = FakeEsio::new(0x290);
        esio.set(0x140, 0x0B);
        esio.set(0x141, 0x80); // raw RPM = (11 << 8) | 0x80 = 2944
        esio.set(0x852, 0x20);
        esio.set(0x853, 0x00); // count = 0x20 << 5 = 1024
        let nct = nct_on_ec(esio.clone(), 0x290, &SP_6683D);
        let r = nct.read_all(false);
        assert_eq!(r.fans_rpm.len(), 17);
        assert_eq!(r.fans_rpm[0], Some(2944.0), "normal slots are raw (high<<8)|low");
        let expected = 1_350_000.0 / 1024.0;
        assert!((r.fans_rpm[16].unwrap() - expected).abs() < 0.01);
        assert_eq!(r.controls_pct.len(), 8);
    }

    #[test]
    fn ec_esio_6687d_treats_ff_f8_count_as_no_fan() {
        let esio = FakeEsio::new(0x290);
        esio.set(0x852, 0xFF);
        esio.set(0x853, 0xF8);
        let nct7 = nct_on_ec(esio.clone(), 0x290, &SP_6687D);
        assert_eq!(nct7.read_all(false).fans_rpm[16], Some(0.0));
        let nct6 = nct_on_ec(esio, 0x290, &SP_6686D);
        let v = nct6.read_all(false).fans_rpm[16].unwrap();
        assert!(v > 100.0 && v < 200.0, "6686D has no no-fan special case: {v}");
    }

    #[test]
    fn ec_esio_control_reads_are_rounded_percentages() {
        let esio = FakeEsio::new(0x290);
        esio.set(0x160, 128); // 50.19 -> 50
        esio.set(0x161, 255); // 100
        esio.set(0x162, 2); // 0.78 -> 1
        let nct = nct_on_ec(esio, 0x290, &SP_6686D);
        let r = nct.read_all(false);
        assert_eq!(r.controls_pct[0], Some(50.0));
        assert_eq!(r.controls_pct[1], Some(100.0));
        assert_eq!(r.controls_pct[2], Some(1.0));
        assert_eq!(r.controls_pct.len(), 8);
        assert_eq!(r.fans_rpm.len(), 17);
        // CLI-style indexing of fans_rpm's full width must not panic.
        assert_eq!(r.controls_pct[16], None);
    }

    #[test]
    fn ec_esio_set_control_runs_the_handshake_and_restores() {
        let esio = FakeEsio::new(0x290);
        esio.set(0xA00, 0x01); // channel 0 already manual; bit2 clear
        esio.set(0xA2A, 0x33); // channel 2's BIOS PWM command (0xA28 + 2)
        let nct = nct_on_ec(esio.clone(), 0x290, &SP_6686D);

        let started = std::time::Instant::now();
        assert!(nct.set_control_raw(2, 200).is_ok());
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(90),
            "the 0x80 -> 50ms -> 0x40 handshake must actually wait"
        );
        assert_eq!(esio.get(0xA00), 0x05, "bit2 is added, other bits kept");
        assert_eq!(esio.get(0xA2A), 200);
        assert_eq!(esio.page_now(), 0xFF);
        assert_eq!(
            esio.take_log(),
            vec![
                (0xA01, 0x80),
                (0xA00, 0x05),
                (0xA2A, 200),
                (0xA01, 0x40),
            ],
            "request(0x80) -> mode -> command -> request(0x40)"
        );

        assert!(nct.restore_auto(2));
        assert_eq!(esio.get(0xA00), 0x01, "the saved mode bit is merged back");
        assert_eq!(esio.get(0xA2A), 0x33, "the saved PWM command is restored");
        assert_eq!(
            esio.take_log(),
            vec![
                (0xA00, 0x01),
                (0xA01, 0x80),
                (0xA2A, 0x33),
                (0xA01, 0x40),
            ],
            "restore writes mode first, then the same handshake"
        );
        assert_eq!(esio.page_now(), 0xFF);
    }

    #[test]
    fn ec_esio_writes_are_capped_at_controls_not_fans() {
        let esio = FakeEsio::new(0x290);
        let nct = nct_on_ec(esio.clone(), 0x290, &SP_6686D);
        assert_eq!(nct.fan_count(), 8, "8 controls, not 17 fans");
        assert!(nct.set_control_raw(8, 100).is_err());
        assert!(!nct.restore_auto(8));
        assert!(esio.take_log().is_empty(), "a refused channel writes nothing");
        assert!(nct.set_control_raw(7, 100).is_ok(), "control 7 exists");
        assert_eq!(esio.get(0xA00) & 0x80, 0x80);
        assert_eq!(esio.get(0xA2F), 100);
    }

    #[test]
    fn ec_esio_init_registers_are_explicit_and_keep_bit7() {
        let esio = FakeEsio::new(0x290);
        let nct = nct_on_ec(esio.clone(), 0x290, &SP_6683D);
        // Constructing an Nct for a probe candidate must not write.
        assert_eq!(esio.get(0x180), 0);
        assert_eq!(esio.get(0x1BB), 0);
        nct.init_ec_registers();
        assert_eq!(esio.get(0x180), 0x80);
        for (reg, val) in [
            (0x1BBu16, 0x61u8),
            (0x1BC, 0x62),
            (0x1BD, 0x63),
            (0x1BE, 0x64),
            (0x1BF, 0x65),
        ] {
            assert_eq!(esio.get(reg), val, "0x{reg:03X}");
        }
        nct.init_ec_registers(); // bit7 already set: must stay 0x80, not 0x00
        assert_eq!(esio.get(0x180), 0x80);
        assert_eq!(esio.page_now(), 0xFF);
    }

    #[test]
    fn ec_esio_page_is_released_and_a_busy_page_times_out() {
        let esio = FakeEsio::new(0x290);
        esio.set(0x100, 42);
        // A previous accessor left the page busy: poll up to 500 ms, force
        // 0xFF, then complete the read normally.
        *esio.page.lock().unwrap() = 0x33;
        let nct = nct_on_ec(esio.clone(), 0x290, &SP_6683D);
        let started = std::time::Instant::now();
        assert_eq!(nct.read_reg_cached(0x100, &mut None), Some(42));
        assert!(started.elapsed() >= std::time::Duration::from_millis(450));
        assert_eq!(esio.page_now(), 0xFF);
    }

    #[test]
    fn ec_esio_dead_bus_and_refused_writes_fail_cleanly() {
        let esio = FakeEsio::new(0x290);
        esio.set(0x100, 42);
        let nct = nct_on_ec(esio.clone(), 0x290, &SP_6683D);
        nct.driver
            .dead_reads
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(nct.read_temps().is_empty(), "a failed ESIO read is no temperature");
        let r = nct.read_all(false);
        assert!(r.fans_rpm.iter().all(|v| v.is_none()));
        assert!(r.controls_pct.iter().all(|v| v.is_none()));
        assert!(nct.set_control_raw(0, 100).is_err());
        nct.driver
            .dead_reads
            .store(false, std::sync::atomic::Ordering::Relaxed);
        nct.driver
            .fail_writes
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(nct.set_control_raw(0, 100).is_err());
    }

    #[test]
    fn ec_esio_voltage_pairs_use_high_low_and_scaling() {
        let esio = FakeEsio::new(0x290);
        esio.set(0x120, 0x0B); // 16*11 = 176
        esio.set(0x121, 0x30); // low >> 4 = 3 => 0.179 V * 12
        let nct = nct_on_ec(esio, 0x290, &SP_6683D);
        let r = nct.read_all(true);
        let v = r
            .voltages
            .iter()
            .find(|(n, _)| n == "Vin #0")
            .map(|(_, v)| *v)
            .unwrap();
        assert!((v - 2.148).abs() < 0.01);
    }
}
