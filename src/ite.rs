//! Portions derived from LibreHardwareMonitor (MPL-2.0) — see NOTICE.md.
//!
//! ITE IT87xx SuperIO: detection on the 0x2E/0x2F and 0x4E/0x4F config port
//! pairs (IT87 legacy enter/exit sequence) and hardware-monitor access through
//! the runtime index/data window at BAR + 0x05 / + 0x06.
//!
//! Register map and control sequences ported from LibreHardwareMonitor
//! `IT87XX.cs` / `LpcIO.cs` (master @ 7da52322f125211eb1a0f2a57b09dcb73333a1b1).
//!
//! NOT verified on real hardware.

use crate::driver::Driver;
use crate::i18n;
use crate::nct::{NctReading, PortIo, TempReading, FAN_COUNT};

const MAX_FAN_HEADERS: usize = 6;

// ---------- config-space registers (LpcIO.cs DetectIT87) ----------
const CHIP_ID_REGISTER: u8 = 0x20;
const CHIP_VERSION_REGISTER: u8 = 0x22;
const BASE_ADDRESS_REGISTER: u8 = 0x60;
const IT87_ENVIRONMENT_CONTROLLER_LDN: u8 = 0x04;
const IT87XX_GPIO_LDN: u8 = 0x07;
const IT8705_GPIO_LDN: u8 = 0x05;

// ---------- runtime registers (IT87XX.cs constants) ----------
const CONFIGURATION_REGISTER: u8 = 0x00;
const BANK_REGISTER: u8 = 0x06;
const FAN_TACHOMETER_16BIT_REGISTER: u8 = 0x0c;
const FAN_TACHOMETER_16BIT_REGISTER_ALT: u8 = 0x0b;
const FAN_TACHOMETER_DIVISOR_REGISTER: u8 = 0x0b;
const TEMPERATURE_BASE_REG: u8 = 0x29;
const VENDOR_ID_REGISTER: u8 = 0x58;
const FAN_MAIN_CTRL_REG: u8 = 0x13;

const ITE_VENDOR_IDS: [u8; 2] = [0x90, 0x7f];

const IT87_REG_VIN: [u8; 13] = [
    0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x2f, 0x2c, 0x2d, 0x2e,
];
const FAN_PWM_CTRL_EXT_REG: [u8; 6] = [0x63, 0x6b, 0x73, 0x7b, 0xa3, 0xab];
const FAN_TACHOMETER_REG: [u8; 6] = [0x0d, 0x0e, 0x0f, 0x80, 0x82, 0x4c];
const FAN_TACHOMETER_EXT_REG: [u8; 6] = [0x18, 0x19, 0x1a, 0x81, 0x83, 0x4d];
const FAN_TACHOMETER_REG_ALT: [u8; 6] = [0x0d, 0x0e, 0x0f, 0x80, 0x82, 0x93];
const FAN_TACHOMETER_EXT_REG_ALT: [u8; 6] = [0x18, 0x19, 0x1a, 0x81, 0x83, 0x94];

/// FAN_PWM_CTRL_REG for the `_` branch of the chip switch.
const PWM_CTRL_DEFAULT: [u8; 6] = [0x15, 0x16, 0x17, 0x7f, 0xa7, 0xaf];
/// FAN_PWM_CTRL_REG for IT8665E / IT8625E.
const PWM_CTRL_ALT: [u8; 6] = [0x15, 0x16, 0x17, 0x1e, 0x1f, 0x92];
/// FAN_PWM_CTRL_REG for IT8792E.
const PWM_CTRL_IT8792E: [u8; 3] = [0x15, 0x16, 0x17];

/// One IT87xx chip's register map, as set up by the `IT87XX` constructor.
///
/// `fans` is `Fans.Length` (tachometer channels); `controls` is
/// `Controls.Length` (writable PWM channels) and is the cap for every control
/// read/write. They differ on IT8686E/IT8688E (6/5) and IT8613E (5/4).
pub struct IteChipSpec {
    pub id: u16,
    pub name: &'static str,
    fans: usize,
    controls: usize,
    temps: usize,
    voltages: usize,
    has_ext_reg: bool,
    has_alt_6th_fan_reg: bool,
    bank_count: u8,
    requires_bank_select: bool,
    voltage_gain: f32,
    pwm_ctrl: &'static [u8],
}

macro_rules! chip {
    ($id:expr, $name:expr, $fans:expr, $controls:expr, $temps:expr, $volt:expr,
     $ext:expr, $alt:expr, $banks:expr, $rbs:expr, $gain:expr, $pwm:expr) => {
        IteChipSpec {
            id: $id,
            name: $name,
            fans: $fans,
            controls: $controls,
            temps: $temps,
            voltages: $volt,
            has_ext_reg: $ext,
            has_alt_6th_fan_reg: $alt,
            bank_count: $banks,
            requires_bank_select: $rbs,
            voltage_gain: $gain,
            pwm_ctrl: &$pwm,
        }
    };
}

/// The LHM `DetectIT87` chip-id switch (LpcIO.cs L625-653) and the per-chip
/// array lengths / flags from the IT87XX constructor (IT87XX.cs L85-244).
static ITE_CHIPS: &[IteChipSpec] = &[
    chip!(0x8613, "IT8613E", 5, 4, 4, 10, true, false, 1, false, 0.012, PWM_CTRL_DEFAULT),
    chip!(0x8620, "IT8620E", 5, 5, 3, 9, true, false, 1, false, 0.012, PWM_CTRL_DEFAULT),
    chip!(0x8625, "IT8625E", 6, 6, 3, 7, true, true, 1, false, 0.011, PWM_CTRL_ALT),
    chip!(0x8628, "IT8628E", 6, 6, 6, 10, true, false, 1, false, 0.012, PWM_CTRL_DEFAULT),
    chip!(0x8631, "IT8631E", 2, 2, 2, 9, true, false, 1, false, 0.012, PWM_CTRL_DEFAULT),
    chip!(0x8638, "IT8638E", 2, 2, 2, 9, true, false, 1, false, 0.012, PWM_CTRL_DEFAULT),
    chip!(0x8655, "IT8655E", 3, 3, 6, 9, true, false, 1, true, 0.0109, PWM_CTRL_DEFAULT),
    chip!(0x8665, "IT8665E", 6, 6, 6, 9, true, true, 1, true, 0.0109, PWM_CTRL_ALT),
    chip!(0x8686, "IT8686E", 6, 5, 7, 10, true, false, 1, false, 0.012, PWM_CTRL_DEFAULT),
    chip!(0x8688, "IT8688E", 6, 5, 6, 11, true, false, 1, false, 0.012, PWM_CTRL_DEFAULT),
    chip!(0x8689, "IT8689E", 6, 6, 6, 10, true, false, 4, false, 0.012, PWM_CTRL_DEFAULT),
    chip!(0x8695, "IT87952E", 3, 3, 3, 9, true, false, 1, false, 0.011, PWM_CTRL_DEFAULT),
    chip!(0x8696, "IT8696E", 6, 6, 6, 10, true, false, 1, false, 0.012, PWM_CTRL_DEFAULT),
    chip!(0x8705, "IT8705F", 3, 3, 3, 9, false, false, 1, false, 0.016, PWM_CTRL_DEFAULT),
    chip!(0x8712, "IT8712F", 5, 3, 3, 9, false, false, 1, false, 0.016, PWM_CTRL_DEFAULT),
    chip!(0x8716, "IT8716F", 5, 3, 3, 9, false, false, 1, false, 0.016, PWM_CTRL_DEFAULT),
    chip!(0x8718, "IT8718F", 5, 3, 3, 9, false, false, 1, false, 0.016, PWM_CTRL_DEFAULT),
    chip!(0x8720, "IT8720F", 5, 3, 3, 9, false, false, 1, false, 0.016, PWM_CTRL_DEFAULT),
    chip!(0x8721, "IT8721F", 5, 3, 3, 9, true, false, 1, false, 0.012, PWM_CTRL_DEFAULT),
    chip!(0x8726, "IT8726F", 5, 3, 3, 9, false, false, 1, false, 0.016, PWM_CTRL_DEFAULT),
    chip!(0x8728, "IT8728F", 5, 3, 3, 9, true, false, 1, false, 0.012, PWM_CTRL_DEFAULT),
    chip!(0x8733, "IT8792E", 3, 3, 3, 9, true, false, 1, false, 0.011, PWM_CTRL_IT8792E),
    chip!(0x8771, "IT8771E", 5, 3, 3, 9, false, false, 1, false, 0.012, PWM_CTRL_DEFAULT),
    chip!(0x8772, "IT8772E", 5, 3, 3, 9, true, false, 1, false, 0.012, PWM_CTRL_DEFAULT),
    chip!(0x8790, "IT8790E", 5, 3, 3, 9, false, false, 1, false, 0.016, PWM_CTRL_DEFAULT),
];

fn lookup_chip(id: u16) -> Option<&'static IteChipSpec> {
    ITE_CHIPS.iter().find(|c| c.id == id)
}

/// The BIOS state we overwrite the first time a channel is put in software
/// mode; `restore_auto` writes it back verbatim.
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize, Debug, PartialEq, Eq)]
struct IteOriginal {
    /// FAN_PWM_CTRL_REG[index] as found (bit 7 = automatic).
    pwm_ctrl: u8,
    /// FAN_PWM_CTRL_EXT_REG[index] as found (0 when the chip has no ext reg).
    pwm_ctrl_ext: u8,
    /// FAN_MAIN_CTRL_REG (0x13) bit for this channel (index < 3 only).
    output_mode_enabled: bool,
}

/// The captured BIOS fan registers plus the boot they were captured in and the
/// chip identity they belong to. Mirrors `nct::OriginalsFile`: ITE has no BIOS
/// auto/manual bit restore on its own after a crash, so the sidecar is what
/// lets the startup self-heal hand a software-mode channel back to the BIOS.
#[derive(serde::Serialize, serde::Deserialize)]
struct OriginalsFile {
    boot: u64,
    /// Chip name + runtime base port, e.g. "IT8686E@0290".
    chip: String,
    orig: Vec<Option<IteOriginal>>,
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

#[derive(Default)]
struct SlowCache {
    voltages: Vec<(String, f32)>,
}

pub struct Ite<D: PortIo + Clone = Driver> {
    driver: D,
    /// Runtime base address (e.g. 0x290): index = base + 5, data = base + 6.
    port: u16,
    spec: &'static IteChipSpec,
    has_16bit_fan_counter: bool,
    /// FAN_TACHOMETER_16BIT_REGISTER bits, captured once at detection.
    fans_disabled: [bool; MAX_FAN_HEADERS],
    /// LpcIO's ValidateSelectedRegister: false only for IT8688E.
    validate_selected: bool,
    /// Captured BIOS state per control channel. `Some` = a restore is pending.
    initial: std::sync::Mutex<[Option<IteOriginal>; MAX_FAN_HEADERS]>,
    /// Sidecar path (`None` = next to the exe); per-instance so tests cannot
    /// observe another's captured originals.
    originals: Option<std::path::PathBuf>,
    /// Sidecar loaded once per instance, like `nct::Nct::originals_loaded`.
    originals_loaded: std::sync::Once,
    /// Serializes whole register transactions (bank select + index/data pairs).
    io: std::sync::Arc<std::sync::Mutex<()>>,
    slow: std::sync::Mutex<SlowCache>,
}

// ---------- config-port helpers (only live while detection runs) ----------

fn cfg_write<D: PortIo>(driver: &D, reg_port: u16, reg: u8, value: u8) -> Result<(), String> {
    driver.write_io_port(reg_port, reg)?;
    driver.write_io_port(reg_port + 1, value)
}

fn cfg_read<D: PortIo>(driver: &D, reg_port: u16, reg: u8) -> Option<u8> {
    driver.write_io_port(reg_port, reg).ok()?;
    driver.read_io_port_checked(reg_port + 1)
}

/// ReadWord(reg): 0x20 is the high byte, 0x21 the low byte (Hawk/LpcPort.cs
/// L124-135). `None` = the transaction failed.
fn cfg_read_word<D: PortIo>(driver: &D, reg_port: u16, reg: u8) -> Option<u16> {
    let hi = cfg_read(driver, reg_port, reg)?;
    let lo = cfg_read(driver, reg_port, reg + 1)?;
    Some(((hi as u16) << 8) | lo as u16)
}

/// TryReadWord: a failed read and an all-ones value both mean "no answer".
/// (LpcPort.cs L53-57: value != ushort.MaxValue.)
fn cfg_try_read_word<D: PortIo>(driver: &D, reg_port: u16, reg: u8) -> Option<u16> {
    match cfg_read_word(driver, reg_port, reg) {
        Some(v) if v != 0xFFFF => Some(v),
        _ => None,
    }
}

/// IT87 legacy enter sequence (PawnIo/LpcPort.cs L40-45): 0x87, 0x01, 0x55,
/// then 0x55 on 0x2E or 0xAA on 0x4E.
fn it87_enter<D: PortIo>(driver: &D, reg_port: u16) -> Result<(), String> {
    driver.write_io_port(reg_port, 0x87)?;
    driver.write_io_port(reg_port, 0x01)?;
    driver.write_io_port(reg_port, 0x55)?;
    driver.write_io_port(reg_port, if reg_port == 0x4E { 0xAA } else { 0x55 })
}

/// IT87 exit (PawnIo/LpcPort.cs L52-64): on 0x4E it is a no-op — the secondary
/// SuperIO must not be exited.
fn it87_exit<D: PortIo>(driver: &D, reg_port: u16) -> Result<(), String> {
    if reg_port == 0x4E {
        return Ok(());
    }
    driver.write_io_port(reg_port, 0x02)?;
    driver.write_io_port(reg_port + 1, 0x02)
}

fn is_invalid_base(address: u16) -> bool {
    address < 0x100 || (address & 0xF007) != 0
}

impl<D: PortIo + Clone + 'static> Ite<D> {
    /// Probe both ITE config port pairs (0x2E/0x2F then 0x4E/0x4F) exactly as
    /// LHM's DetectIT87 does and return the first supported chip.
    ///
    /// Only config-port writes are made while probing; an unknown chip id is
    /// rejected without touching the runtime register window.
    pub fn detect(driver: D) -> Result<Ite<D>, String> {
        let mut seen: Vec<String> = Vec::new();

        for reg_port in [0x2Eu16, 0x4E] {
            // PawnIO's LpcIO module must be told which config port pair we
            // talk to (0x2E -> slot 0, 0x4E -> slot 1). It resets the module,
            // so it belongs before this port's config-mode entry. No-op for
            // every other PortIo implementation.
            if let Some(d) = (driver_ref(&driver) as &dyn std::any::Any).downcast_ref::<Driver>() {
                d.pawnio_select_slot(if reg_port == 0x2E { 0 } else { 1 });
            }

            // 0x4E: read the chip id BEFORE entering. If it is already not
            // 0xFFFF the chip is already in config mode (bugged state) and
            // entering would make an IT8792 report 0x8883 (LpcIO.cs L616-623).
            let mut chip_id: Option<u16> = None;
            if reg_port == 0x4E {
                chip_id = cfg_try_read_word(&driver, reg_port, CHIP_ID_REGISTER);
            }
            if chip_id.is_none() {
                if let Err(e) = it87_enter(&driver, reg_port) {
                    seen.push(e);
                    continue;
                }
                chip_id = cfg_read_word(&driver, reg_port, CHIP_ID_REGISTER);
            }
            let Some(id) = chip_id else {
                let _ = it87_exit(&driver, reg_port);
                seen.push(i18n::tr("无响应").to_string());
                continue;
            };

            let Some(spec) = lookup_chip(id) else {
                let _ = it87_exit(&driver, reg_port);
                seen.push(format!("0x{id:04X}"));
                continue;
            };

            // The chip answered with a known id: let the PawnIO module
            // discover the I/O BARs before any runtime access (no-op on other
            // backends).
            if let Some(d) = (driver_ref(&driver) as &dyn std::any::Any).downcast_ref::<Driver>() {
                d.pawnio_find_bars();
            }

            // Select the environment controller LDN and read its base address
            // twice with a 1 ms gap (`address == verify` below).
            let bad = |why: &str| format!("ITE 探测失败（chip id 0x{id:04X}）：{why}");
            if cfg_write(&driver, reg_port, 0x07, IT87_ENVIRONMENT_CONTROLLER_LDN).is_err() {
                let _ = it87_exit(&driver, reg_port);
                seen.push(bad("无法选择 LDN 0x04"));
                continue;
            }
            let Some(address) = cfg_read_word(&driver, reg_port, BASE_ADDRESS_REGISTER) else {
                let _ = it87_exit(&driver, reg_port);
                seen.push(bad("读基址失败"));
                continue;
            };
            std::thread::sleep(std::time::Duration::from_millis(1));
            let Some(verify) = cfg_read_word(&driver, reg_port, BASE_ADDRESS_REGISTER) else {
                let _ = it87_exit(&driver, reg_port);
                seen.push(bad("读基址校验失败"));
                continue;
            };

            let Some(revision) = cfg_read(&driver, reg_port, CHIP_VERSION_REGISTER) else {
                let _ = it87_exit(&driver, reg_port);
                seen.push(bad("读版本失败"));
                continue;
            };

            // GPIO base: IT8705F uses LDN 0x05 / 0x60, everything else
            // LDN 0x07 / 0x62 (LpcIO.cs L678-691).
            let (gpio_ldn, gpio_reg) = if id == 0x8705 {
                (IT8705_GPIO_LDN, BASE_ADDRESS_REGISTER)
            } else {
                (IT87XX_GPIO_LDN, BASE_ADDRESS_REGISTER + 2)
            };
            if cfg_write(&driver, reg_port, 0x07, gpio_ldn).is_err() {
                let _ = it87_exit(&driver, reg_port);
                seen.push(bad("无法选择 GPIO LDN"));
                continue;
            }
            let Some(gpio_address) = cfg_read_word(&driver, reg_port, gpio_reg) else {
                let _ = it87_exit(&driver, reg_port);
                seen.push(bad("读 GPIO 基址失败"));
                continue;
            };
            std::thread::sleep(std::time::Duration::from_millis(1));
            let Some(gpio_verify) = cfg_read_word(&driver, reg_port, gpio_reg) else {
                let _ = it87_exit(&driver, reg_port);
                seen.push(bad("读 GPIO 基址校验失败"));
                continue;
            };

            let _ = it87_exit(&driver, reg_port);

            if address != verify || is_invalid_base(address) {
                seen.push(bad(&format!("非法基址 0x{address:04X}")));
                continue;
            }
            if gpio_address != gpio_verify || is_invalid_base(gpio_address) {
                seen.push(bad(&format!("非法 GPIO 基址 0x{gpio_address:04X}")));
                continue;
            }

            let version = revision & 0x0F;
            let has_16bit =
                (id != 0x8705 || version >= 3) && (id != 0x8712 || version >= 8);
            let mut ite = Ite {
                driver: driver.clone(),
                port: address,
                spec,
                has_16bit_fan_counter: has_16bit,
                fans_disabled: [false; MAX_FAN_HEADERS],
                validate_selected: id != 0x8688,
                initial: std::sync::Mutex::new(std::array::from_fn(|_| None)),
                originals: None,
                originals_loaded: std::sync::Once::new(),
                io: std::sync::Arc::new(std::sync::Mutex::new(())),
                slow: std::sync::Mutex::new(SlowCache::default()),
            };

            // IT87XX constructor: vendor id 0x58 must be 0x90 or 0x7F, and the
            // configuration register's 0x10 bit must be set (IT8655E/IT8665E
            // are exempt). A failure here rejects the whole candidate.
            match ite.read_reg(VENDOR_ID_REGISTER) {
                Some(v) if ITE_VENDOR_IDS.contains(&v) => {}
                _ => {
                    seen.push(bad("vendor id 不匹配"));
                    continue;
                }
            }
            match ite.read_reg(CONFIGURATION_REGISTER) {
                Some(cfg)
                    if (cfg & 0x10) != 0 || id == 0x8655 || id == 0x8665 => {}
                _ => {
                    seen.push(bad("配置寄存器 0x10 位未置位"));
                    continue;
                }
            }

            // FAN_TACHOMETER_16BIT_REGISTER: mark channels that have no
            // 16-bit counter (IT87XX.cs L249-274).
            if has_16bit {
                let Some(modes) = ite.read_reg(FAN_TACHOMETER_16BIT_REGISTER) else {
                    seen.push(bad("读 16 位风扇计数寄存器失败"));
                    continue;
                };
                if spec.fans >= 5 {
                    ite.fans_disabled[3] = (modes & (1 << 4)) == 0;
                    ite.fans_disabled[4] = (modes & (1 << 5)) == 0;
                }
                if spec.fans >= 6 {
                    if id == 0x8665 {
                        if let Some(m) = ite.read_reg(FAN_TACHOMETER_16BIT_REGISTER_ALT) {
                            ite.fans_disabled[5] = (m & (1 << 3)) == 0;
                        }
                    } else {
                        ite.fans_disabled[5] = (modes & (1 << 2)) == 0;
                    }
                }
            }

            return Ok(ite);
        }

        Err(i18n::trf(
            "0x2E/0x4E 上都没有找到支持的 ITE 芯片。读到的 chip id：{}",
            &[&if seen.is_empty() {
                i18n::tr("无响应").to_string()
            } else {
                seen.join(" / ")
            }],
        ))
    }
}

#[inline]
fn driver_ref<D>(driver: &D) -> &D {
    driver
}

impl<D: PortIo + Clone> Ite<D> {
    // ---------- runtime index/data window ----------

    /// IndexedIo read: write the register to base+5, read base+6, and (except
    /// on IT8688E) read base+5 back to confirm the register stayed selected
    /// (RawSuperIoRegister.cs IsSelectedRegisterValid).
    fn read_reg(&self, reg: u8) -> Option<u8> {
        let idx = self.port + 5;
        let dat = self.port + 6;
        self.driver.write_io_port(idx, reg).ok()?;
        let value = self.driver.read_io_port_checked(dat)?;
        if self.validate_selected && self.driver.read_io_port_checked(idx)? != reg {
            return None;
        }
        Some(value)
    }

    fn write_reg(&self, reg: u8, value: u8) -> Result<(), String> {
        let idx = self.port + 5;
        let dat = self.port + 6;
        self.driver.write_io_port(idx, reg)?;
        self.driver.write_io_port(dat, value)?;
        if self.validate_selected {
            let back = self.driver.read_io_port_checked(idx).ok_or_else(|| {
                i18n::tr("读回寄存器索引失败（选择寄存器校验）").to_string()
            })?;
            if back != reg {
                return Err(i18n::trf(
                    "选择寄存器校验失败：期望 0x{}，读回 0x{}",
                    &[&format!("{reg:02X}"), &format!("{back:02X}")],
                ));
            }
        }
        Ok(())
    }

    /// SelectBank (IT87XX.cs L570-587): read 0x06, clear bits 5-6, set the
    /// bank, write back.
    fn select_bank(&self, bank: u8) -> Result<(), String> {
        if bank >= self.spec.bank_count {
            return Err(i18n::trf(
                "bank {} 超出 {} 的 {}", 
                &[&bank, &self.spec.name, &self.spec.bank_count],
            ));
        }
        let value = self
            .read_reg(BANK_REGISTER)
            .ok_or_else(|| i18n::tr("读 bank 寄存器失败").to_string())?;
        let value = (value & 0x9F) | ((bank & 0x3) << 5);
        self.write_reg(BANK_REGISTER, value)
    }

    // ---------- reading ----------

    fn read_temp_block(&self) -> (Vec<(String, f32)>, Vec<TempReading>) {
        let mut temps = Vec::new();
        let mut detailed = Vec::new();
        for i in 0..self.spec.temps {
            let Some(raw) = self.read_reg(TEMPERATURE_BASE_REG + i as u8) else {
                // dead transaction: publish nothing
                continue;
            };
            let celsius = raw as i8 as f32;
            // IT87XX.cs L466-476: only 1..126 is a reading, no fractional bit.
            let valid = raw > 0 && raw < 127;
            let name = format!("Temperature #{}", i + 1);
            detailed.push(TempReading {
                name: name.clone(),
                celsius,
                floating: !valid,
            });
            if valid {
                temps.push((name, celsius));
            }
        }
        (temps, detailed)
    }

    fn read_control(&self, i: usize) -> Option<f32> {
        let value = self.read_reg(*self.spec.pwm_ctrl.get(i)?)?;
        if value & 0x80 != 0 {
            // Automatic operation: the duty value cannot be read.
            return None;
        }
        if self.spec.has_ext_reg {
            let ext = self.read_reg(FAN_PWM_CTRL_EXT_REG[i])?;
            Some((ext as f32 * 100.0 / 255.0).round())
        } else {
            Some(((value & 0x7f) as f32 * 100.0 / 127.0).round())
        }
    }

    fn read_fans(&self, r: &mut NctReading) {
        let count = self.spec.fans.min(FAN_COUNT);
        if self.has_16bit_fan_counter {
            for i in 0..count {
                if self.fans_disabled[i] {
                    continue;
                }
                let (low_reg, high_reg) = if self.spec.has_alt_6th_fan_reg {
                    (FAN_TACHOMETER_REG_ALT[i], FAN_TACHOMETER_EXT_REG_ALT[i])
                } else {
                    (FAN_TACHOMETER_REG[i], FAN_TACHOMETER_EXT_REG[i])
                };
                let (Some(low), Some(high)) = (self.read_reg(low_reg), self.read_reg(high_reg))
                else {
                    continue;
                };
                let value = (low as u32) | ((high as u32) << 8);
                r.fans_rpm[i] = if value > 0x3f {
                    if value < 0xffff {
                        Some(1_350_000.0 / (value as f32 * 2.0))
                    } else {
                        Some(0.0)
                    }
                } else {
                    None
                };
            }
        } else {
            for i in 0..count {
                let Some(value) = self.read_reg(FAN_TACHOMETER_REG[i]) else {
                    continue;
                };
                let mut divisor = 2u32;
                if i < 2 {
                    let Some(divisors) = self.read_reg(FAN_TACHOMETER_DIVISOR_REGISTER) else {
                        continue;
                    };
                    divisor = 1 << ((divisors >> (3 * i)) & 0x7);
                }
                r.fans_rpm[i] = if value > 0 {
                    if value < 0xff {
                        Some(1_350_000.0 / (value as f32 * divisor as f32))
                    } else {
                        Some(0.0)
                    }
                } else {
                    None
                };
            }
        }
    }

    /// Temperatures only — what the control loop needs.
    pub fn read_temps(&self) -> Vec<(String, f32)> {
        let _io = self.io.lock().unwrap_or_else(|e| e.into_inner());
        if self.spec.requires_bank_select && self.select_bank(0).is_err() {
            return Vec::new();
        }
        let (temps, _) = self.read_temp_block();
        if self.spec.requires_bank_select {
            let _ = self.select_bank(0);
        }
        temps
    }

    /// Bulk read for the panel. `slow` also refreshes the (display-only)
    /// voltage block, which is reused in between.
    pub fn read_all(&self, slow: bool) -> NctReading {
        let _io = self.io.lock().unwrap_or_else(|e| e.into_inner());
        let mut r = NctReading::default();

        // A failed bank select poisons everything behind it: abort the pass.
        if self.spec.requires_bank_select && self.select_bank(0).is_err() {
            return r;
        }

        for i in 0..self.spec.controls {
            r.controls_pct[i] = self.read_control(i);
        }

        let (temps, detailed) = self.read_temp_block();
        r.temps = temps;
        r.detailed_temps = detailed;

        self.read_fans(&mut r);

        if slow {
            let mut v = Vec::new();
            for (i, reg) in IT87_REG_VIN.iter().enumerate().take(self.spec.voltages) {
                if let Some(raw) = self.read_reg(*reg) {
                    let volts = self.spec.voltage_gain * raw as f32;
                    if volts > 0.0 {
                        v.push((format!("Vin #{i}"), volts));
                    }
                }
            }
            if let Ok(mut c) = self.slow.lock() {
                c.voltages = v.clone();
            }
            r.voltages = v;
        } else if let Ok(c) = self.slow.lock() {
            r.voltages = c.voltages.clone();
        }

        if self.spec.requires_bank_select {
            let _ = self.select_bank(0);
        }
        r
    }

    // ---------- identity ----------

    /// How many channels this chip can actually drive: LHM's `Controls.Length`
    /// (IT8686E/IT8688E are 5, IT8613E is 4 while `Fans` is one larger).
    pub fn fan_count(&self) -> usize {
        self.spec.controls
    }

    pub fn chip_name(&self) -> &'static str {
        self.spec.name
    }

    /// Chip identity recorded in the sidecar: name + runtime base port, so two
    /// ITE chips on one board cannot swap each other's BIOS originals.
    pub fn originals_identity(&self) -> String {
        format!("{}@{:04X}", self.spec.name, self.port)
    }

    /// Where the captured BIOS originals live, next to the exe like the config.
    fn originals_path(&self) -> std::path::PathBuf {
        if let Some(p) = &self.originals {
            return p.clone();
        }
        let name = format!("fan-tune-ite-originals-{}-{:04X}.json", self.spec.name, self.port);
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join(&name)))
            .unwrap_or_else(|| std::path::PathBuf::from(name))
    }

    /// Fill empty cache slots from the sidecar once per instance (same contract
    /// as `nct::Nct::load_originals`). A missing, stale, foreign or corrupt file
    /// simply means "no originals known yet"; the first override captures live.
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
            if saved.boot != boot_stamp() || saved.chip != self.originals_identity() {
                return;
            }
            let Ok(mut g) = self.initial.lock() else { return };
            for (i, e) in saved.orig.into_iter().enumerate().take(MAX_FAN_HEADERS) {
                if i < g.len() && g[i].is_none() {
                    g[i] = e;
                }
            }
        });
    }

    /// Hand the channel back to BIOS control by writing back the registers
    /// captured before our first override. Same helper as the main path, but
    /// without holding `self.initial` (the caller holds it) and with the
    /// sidecar kept in sync.
    fn restore_original(&self, index: usize, original: IteOriginal) -> bool {
        let mut fan_main_ctrl = 0u8;
        if index < 3 {
            let Some(v) = self.read_reg(FAN_MAIN_CTRL_REG) else {
                return false;
            };
            fan_main_ctrl = v;
        }

        if self.write_reg(self.spec.pwm_ctrl[index], original.pwm_ctrl).is_err() {
            return false;
        }

        if index < 3 {
            let is_enabled = (fan_main_ctrl & (1 << index)) != 0;
            if is_enabled != original.output_mode_enabled
                && self
                    .write_reg(FAN_MAIN_CTRL_REG, fan_main_ctrl ^ (1 << index))
                    .is_err()
            {
                return false;
            }
        }

        if self.spec.has_ext_reg
            && self
                .write_reg(FAN_PWM_CTRL_EXT_REG[index], original.pwm_ctrl_ext)
                .is_err()
        {
            return false;
        }
        true
    }

    /// Startup self-heal: hand back every channel with a persisted original.
    /// A crash while a channel was in software mode used to leave it stuck
    /// there forever on ITE (no BIOS-side restore trigger); the sidecar lets
    /// the next process finish the hand-back. Called with `self.io` free.
    pub fn restore_pending(&self) -> usize {
        self.load_originals();
        let _io = self.io.lock().unwrap_or_else(|e| e.into_inner());
        // Sleep/hibernation drops the bank state on IT8655E/IT8665E: every
        // transaction pass starts from bank 0, reads and writes alike
        // (IT87XX.Update() does the same before each read pass). A failed
        // select leaves the originals untouched for the next attempt.
        if self.spec.requires_bank_select && self.select_bank(0).is_err() {
            return 0;
        }
        let mut g = self.initial.lock().unwrap_or_else(|e| e.into_inner());
        let mut healed = 0;
        let mut persisted = false;
        for (i, slot) in g.iter_mut().enumerate().take(self.spec.controls) {
            if let Some(original) = *slot {
                if self.restore_original(i, original) {
                    *slot = None;
                    healed += 1;
                    persisted = true;
                }
            }
        }
        if persisted {
            let snapshot = *g;
            self.persist_originals(&snapshot);
        }
        healed
    }

    fn persist_originals(&self, g: &[Option<IteOriginal>; MAX_FAN_HEADERS]) {
        let file = OriginalsFile {
            boot: boot_stamp(),
            chip: self.originals_identity(),
            orig: g.to_vec(),
        };
        if let Ok(text) = serde_json::to_string(&file) {
            write_originals_atomic(&self.originals_path(), &text);
        }
    }

    pub fn base_port(&self) -> u16 {
        self.port
    }

    pub fn driver(&self) -> D {
        self.driver.clone()
    }

    // ---------- control ----------

    /// Switch the channel to software mode and write the duty byte (0..=255).
    /// Mirrors IT87XX.SetControl(): capture the original FAN_PWM_CTRL_REG (with
    /// its bit 7 automatic flag), the ext register and — for index < 3 — the
    /// FAN_MAIN_CTRL_REG bit, then write the chip-specific manual sequence.
    pub fn set_duty_pct(&self, index: usize, pct: f32) -> Result<(), String> {
        if index >= self.spec.controls {
            return Err(i18n::trf(
                "通道 {} 在 {} 上不存在（本机共 {} 个可写控制通道）",
                &[&index, &i18n::tr(self.spec.name), &self.spec.controls],
            ));
        }
        if !pct.is_finite() {
            return Err(i18n::trf("非法的风扇占空比：{}", &[&pct.to_string()]));
        }
        let duty = ((pct.clamp(0.0, 100.0) / 100.0) * 255.0).round() as u8;

        // Sidecar IO before the io lock: loaded once per instance, never inside
        // the lock that serializes register transactions.
        self.load_originals();
        let _io = self.io.lock().unwrap_or_else(|e| e.into_inner());
        // Sleep/hibernation drops the bank state on IT8655E/IT8665E: the
        // capture below must read — and the write land on — bank 0's registers
        // (IT87XX.Update() does the same before each read pass). A failed
        // select is a refused transaction: Err, like any failed write.
        if self.spec.requires_bank_select {
            self.select_bank(0)?;
        }
        let mut org = self.initial.lock().unwrap_or_else(|e| e.into_inner());

        // LHM SetControl: index < 3 needs FAN_MAIN_CTRL_REG when the original
        // output-mode bit has not been captured yet or was 0.
        let needs_main_ctrl = index < 3
            && match org[index] {
                None => true,
                Some(o) => !o.output_mode_enabled,
            };
        let mut fan_main_ctrl = 0u8;
        if needs_main_ctrl {
            fan_main_ctrl = self
                .read_reg(FAN_MAIN_CTRL_REG)
                .ok_or_else(|| i18n::tr("读 FAN_MAIN_CTRL_REG 失败").to_string())?;
        }

        // TrySaveDefaultFanPwmControl (only once per channel).
        if org[index].is_none() {
            let control = self
                .read_reg(self.spec.pwm_ctrl[index])
                .ok_or_else(|| i18n::tr("读 FAN_PWM_CTRL_REG 失败").to_string())?;
            let ext_control = if self.spec.has_ext_reg {
                self.read_reg(FAN_PWM_CTRL_EXT_REG[index])
                    .ok_or_else(|| i18n::tr("读 FAN_PWM_CTRL_EXT_REG 失败").to_string())?
            } else {
                0
            };
            org[index] = Some(IteOriginal {
                pwm_ctrl: control,
                pwm_ctrl_ext: ext_control,
                output_mode_enabled: index < 3 && (fan_main_ctrl & (1 << index)) != 0,
            });
            let snapshot = *org;
            self.persist_originals(&snapshot);
        }
        let original = org[index].expect("just saved");

        if index < 3 && !original.output_mode_enabled {
            self.write_reg(FAN_MAIN_CTRL_REG, fan_main_ctrl | (1 << index))?;
        }

        if self.spec.has_ext_reg {
            // IT8689E always writes 0x7F; the others clear the automatic bit.
            let ctrl = if self.spec.id == 0x8689 {
                0x7f
            } else {
                original.pwm_ctrl & 0x7f
            };
            self.write_reg(self.spec.pwm_ctrl[index], ctrl)?;
            self.write_reg(FAN_PWM_CTRL_EXT_REG[index], duty)?;
        } else {
            // 7-bit register: duty 0..255 is shifted right by one.
            self.write_reg(self.spec.pwm_ctrl[index], duty >> 1)?;
        }
        Ok(())
    }

    /// Hand the channel back to BIOS control by writing back the registers
    /// captured before our first override (IT87XX.RestoreDefaultFanPwmControl,
    /// IT87XX.cs L624-650). Returns false when there is nothing to restore or
    /// a read/write failed — the captured state is kept for a later retry.
    pub fn restore_auto(&self, index: usize) -> bool {
        if index >= self.spec.controls {
            return false;
        }
        self.load_originals();
        let _io = self.io.lock().unwrap_or_else(|e| e.into_inner());
        // Same bank-0 rule as every other transaction pass: restoring into a
        // dirty bank would write the BIOS's bytes to the wrong bank. A failed
        // select keeps the captured originals for the next attempt.
        if self.spec.requires_bank_select && self.select_bank(0).is_err() {
            return false;
        }
        let mut org = self.initial.lock().unwrap_or_else(|e| e.into_inner());
        let Some(original) = org[index] else {
            return false;
        };
        if !self.restore_original(index, original) {
            return false;
        }

        org[index] = None;
        let snapshot = *org;
        self.persist_originals(&snapshot);
        true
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    // ---------- a simulated IT87xx ----------

    struct FakeIteState {
        chip_id: u16,
        revision: u8,
        base: u16,
        gpio: u16,
        entered: bool,
        enter_step: u8,
        exit_pending: bool,
        cfg_index: u8,
        ldn: u8,
        /// every byte written to the live config port pair (both ports)
        cfg_writes: Vec<(u16, u8)>,
        /// every (register, value) written through the runtime window
        runtime_writes: Vec<(u8, u8)>,
        regs: [u8; 256],
        rt_index: u8,
    }

    /// A simulated IT87xx: config port pair (0x2E/0x2F or 0x4E/0x4F) with the
    /// legacy enter/exit state machine, plus the runtime index/data window.
    #[derive(Clone)]
    struct FakeIteEc {
        inner: Arc<Mutex<FakeIteState>>,
        cfg_port: u16,
        dead: Arc<AtomicBool>,
        fail_writes: Arc<AtomicBool>,
    }

    impl FakeIteEc {
        fn new(chip_id: u16, revision: u8, cfg_port: u16) -> Self {
            let mut regs = [0u8; 256];
            regs[VENDOR_ID_REGISTER as usize] = 0x90; // ITE vendor id
            regs[CONFIGURATION_REGISTER as usize] = 0x10; // config bit 0x10
            regs[FAN_TACHOMETER_16BIT_REGISTER as usize] = 0xFF; // all fans present
            FakeIteEc {
                inner: Arc::new(Mutex::new(FakeIteState {
                    chip_id,
                    revision,
                    base: 0x290,
                    gpio: 0x300,
                    entered: false,
                    enter_step: 0,
                    exit_pending: false,
                    cfg_index: 0,
                    ldn: 0,
                    cfg_writes: Vec::new(),
                    runtime_writes: Vec::new(),
                    regs,
                    rt_index: 0,
                })),
                cfg_port,
                dead: Arc::new(AtomicBool::new(false)),
                fail_writes: Arc::new(AtomicBool::new(false)),
            }
        }

        fn set(&self, reg: u8, value: u8) {
            self.inner.lock().unwrap().regs[reg as usize] = value;
        }
        fn get(&self, reg: u8) -> u8 {
            self.inner.lock().unwrap().regs[reg as usize]
        }
        fn cfg_writes(&self) -> Vec<(u16, u8)> {
            self.inner.lock().unwrap().cfg_writes.clone()
        }
        fn runtime_writes(&self) -> Vec<(u8, u8)> {
            self.inner.lock().unwrap().runtime_writes.clone()
        }
        fn set_pre_entered(&self) {
            self.inner.lock().unwrap().entered = true;
        }
        fn set_base(&self, base: u16) {
            self.inner.lock().unwrap().base = base;
        }
        fn set_gpio(&self, gpio: u16) {
            self.inner.lock().unwrap().gpio = gpio;
        }
    }

    impl FakeIteState {
        fn cfg_read(&self, index: u8) -> u8 {
            match index {
                0x20 => (self.chip_id >> 8) as u8,
                0x21 => self.chip_id as u8,
                0x22 => self.revision,
                0x60 => match self.ldn {
                    IT87_ENVIRONMENT_CONTROLLER_LDN => (self.base >> 8) as u8,
                    IT8705_GPIO_LDN => (self.gpio >> 8) as u8,
                    _ => 0xFF,
                },
                0x61 => match self.ldn {
                    IT87_ENVIRONMENT_CONTROLLER_LDN => self.base as u8,
                    IT8705_GPIO_LDN => self.gpio as u8,
                    _ => 0xFF,
                },
                0x62 if self.ldn == IT87XX_GPIO_LDN => (self.gpio >> 8) as u8,
                0x63 if self.ldn == IT87XX_GPIO_LDN => self.gpio as u8,
                0x07 => self.ldn,
                _ => 0,
            }
        }
    }

    impl PortIo for FakeIteEc {
        fn read_io_port_checked(&self, port: u16) -> Option<u8> {
            if self.dead.load(Ordering::Relaxed) {
                return None;
            }
            let s = self.inner.lock().unwrap();
            if port == self.cfg_port {
                return Some(s.cfg_index);
            }
            if port == self.cfg_port + 1 {
                return Some(if s.entered { s.cfg_read(s.cfg_index) } else { 0xFF });
            }
            if port == s.base + 5 {
                return Some(s.rt_index);
            }
            if port == s.base + 6 {
                return Some(s.regs[s.rt_index as usize]);
            }
            Some(0xFF)
        }

        fn write_io_port(&self, port: u16, value: u8) -> Result<(), String> {
            if self.fail_writes.load(Ordering::Relaxed) {
                return Err("fake write refused".into());
            }
            let mut s = self.inner.lock().unwrap();
            if port == self.cfg_port {
                s.cfg_writes.push((port, value));
                if s.entered {
                    if value == 0x02 && s.enter_step == 0 {
                        // exit sequence: 0x02 to the register port, then 0x02
                        // to the value port (IT87XX exit, 0x2E only).
                        s.exit_pending = true;
                    } else {
                        s.cfg_index = value;
                    }
                } else if s.enter_step == 0 && value == 0x87 {
                    s.enter_step = 1;
                } else if s.enter_step == 1 && value == 0x01 {
                    s.enter_step = 2;
                } else if s.enter_step == 2 && value == 0x55 {
                    s.enter_step = 3;
                } else if s.enter_step == 3
                    && value == if self.cfg_port == 0x4E { 0xAA } else { 0x55 }
                {
                    s.entered = true;
                    s.enter_step = 0;
                } else {
                    s.enter_step = 0;
                }
                return Ok(());
            }
            if port == self.cfg_port + 1 {
                s.cfg_writes.push((port, value));
                if s.entered {
                    if s.exit_pending && value == 0x02 {
                        s.entered = false;
                        s.exit_pending = false;
                    } else if s.cfg_index == 0x07 {
                        s.ldn = value;
                    }
                }
                return Ok(());
            }
            if port == s.base + 5 {
                s.rt_index = value;
                return Ok(());
            }
            if port == s.base + 6 {
                let idx = s.rt_index;
                s.runtime_writes.push((idx, value));
                s.regs[idx as usize] = value;
                return Ok(());
            }
            Ok(())
        }
    }

    fn detect_fake(fake: FakeIteEc) -> Result<Ite<FakeIteEc>, String> {
        let mut ite = Ite::detect(fake)?;
        // Each test instance gets its own sidecar, so no test can observe
        // another's captured originals.
        let path = std::env::temp_dir().join(format!(
            "fantune-ite-originals-{}-{}.json",
            std::process::id(),
            {
                static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        ));
        let _ = std::fs::remove_file(&path);
        ite.originals = Some(path);
        Ok(ite)
    }

    // ---------- detection ----------

    /// 0x2E uses the IteLegacy 0x87/0x01/0x55/0x55 enter sequence and exits
    /// with 0x02/0x02 (PawnIo/LpcPort.cs L40-64).
    #[test]
    fn detect_enters_0x2e_with_the_ite_legacy_sequence_and_exits() {
        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E);
        let ite = detect_fake(fake.clone()).expect("IT8686E must be detected");
        assert_eq!(ite.chip_name(), "IT8686E");
        assert_eq!(ite.base_port(), 0x290);
        assert_eq!(ite.fan_count(), 5, "Controls.Length is the channel count");
        let w = fake.cfg_writes();
        let first_four: Vec<u8> = w[..4].iter().map(|(_, v)| *v).collect();
        assert_eq!(first_four, vec![0x87, 0x01, 0x55, 0x55]);
        assert!(w.contains(&(0x2F, 0x02)), "0x2E must exit with value 0x02");
        assert_eq!(w.last().copied(), Some((0x2F, 0x02)), "exit is the last write");
    }

    /// The secondary 0x4E port enters with 0xAA and its exit is a no-op: no
    /// 0x02 byte may ever be written there (PawnIo/LpcPort.cs L52-64).
    #[test]
    fn detect_enters_0x4e_with_aa_and_never_exits_it() {
        let fake = FakeIteEc::new(0x8733, 0x01, 0x4E);
        let ite = detect_fake(fake.clone()).expect("IT8792E must be detected");
        assert_eq!(ite.chip_name(), "IT8792E");
        let w = fake.cfg_writes();
        let start = w
            .iter()
            .position(|(_, v)| *v == 0x87)
            .expect("enter sequence present");
        let first_four: Vec<u8> = w[start..start + 4].iter().map(|(_, v)| *v).collect();
        assert_eq!(first_four, vec![0x87, 0x01, 0x55, 0xAA]);
        assert!(
            !w.iter().any(|(port, v)| (*port == 0x4E || *port == 0x4F) && *v == 0x02),
            "0x4E must never be exited with 0x02: {w:?}"
        );
    }

    /// If 0x4E already answers the chip id before entering, do not enter at
    /// all (LpcIO.cs L616-623 — otherwise an IT8792 reports 0x8883).
    #[test]
    fn detect_does_not_enter_0x4e_when_chip_id_is_already_readable() {
        let fake = FakeIteEc::new(0x8733, 0x01, 0x4E);
        fake.set_pre_entered();
        let ite = detect_fake(fake.clone()).expect("pre-entered 0x4E chip must be detected");
        assert_eq!(ite.chip_name(), "IT8792E");
        let w = fake.cfg_writes();
        assert!(
            !w.iter().any(|(_, v)| *v == 0x87),
            "already in config mode: no enter sequence may be written: {w:?}"
        );
    }

    /// An unknown chip id is rejected and the runtime window is never written.
    #[test]
    fn unknown_chip_id_is_rejected_without_runtime_writes() {
        let fake = FakeIteEc::new(0x1234, 0x00, 0x2E);
        let err = match detect_fake(fake.clone()) {
            Err(e) => e,
            Ok(_) => panic!("unknown chip id must be rejected"),
        };
        assert!(err.contains("0x1234"), "error mentions the seen id: {err}");
        assert!(fake.runtime_writes().is_empty(), "no runtime register writes");
        assert!(lookup_chip(0x1234).is_none());
    }

    /// Every chip in the LHM table resolves, and the odd channel counts are
    /// the ones LHM declares (Controls < Fans on IT8686E/IT8688E/IT8613E).
    #[test]
    fn chip_id_table_matches_lhm_counts() {
        assert_eq!(lookup_chip(0x8613).unwrap().name, "IT8613E");
        assert_eq!(lookup_chip(0x8686).unwrap().name, "IT8686E");
        assert_eq!(lookup_chip(0x8689).unwrap().name, "IT8689E");
        assert_eq!(lookup_chip(0x8705).unwrap().name, "IT8705F");
        assert_eq!(lookup_chip(0x8733).unwrap().name, "IT8792E");
        let g = lookup_chip(0x8686).unwrap();
        assert_eq!((g.fans, g.controls), (6, 5));
        let g = lookup_chip(0x8613).unwrap();
        assert_eq!((g.fans, g.controls), (5, 4));
        assert_eq!(lookup_chip(0x8689).unwrap().bank_count, 4);
        assert!(lookup_chip(0x8665).unwrap().requires_bank_select);
        assert!(lookup_chip(0x8655).unwrap().requires_bank_select);
        assert!(!lookup_chip(0x8689).unwrap().requires_bank_select);
        assert!(lookup_chip(0x8665).unwrap().has_alt_6th_fan_reg);
        assert!(!lookup_chip(0x8689).unwrap().has_alt_6th_fan_reg);
        assert!(lookup_chip(0x8625).unwrap().has_ext_reg);
        assert!(!lookup_chip(0x8705).unwrap().has_ext_reg);
        assert_eq!(lookup_chip(0x8686).unwrap().voltage_gain, 0.012);
        assert_eq!(lookup_chip(0x8705).unwrap().voltage_gain, 0.016);
        assert_eq!(lookup_chip(0x8665).unwrap().voltage_gain, 0.0109);
        assert_eq!(lookup_chip(0x8792).is_none(), true);
        for c in ITE_CHIPS {
            assert!(c.controls <= c.fans);
            assert!(c.fans <= MAX_FAN_HEADERS);
            assert!(c.pwm_ctrl.len() >= c.controls);
            assert!(c.temps <= 8 && c.voltages <= IT87_REG_VIN.len());
        }
    }

    /// Address validation rejects a base whose read-twice values differ or
    /// whose bits violate (address & 0xF007) != 0 — for base and GPIO alike.
    #[test]
    fn detect_rejects_invalid_base_and_gpio_addresses() {
        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E);
        fake.set_base(0x080);
        assert!(detect_fake(fake).is_err(), "base < 0x100 is invalid");

        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E);
        fake.set_base(0x291);
        assert!(detect_fake(fake).is_err(), "base & 0xF007 != 0 is invalid");

        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E);
        fake.set_gpio(0x301);
        assert!(detect_fake(fake).is_err(), "gpio base is validated too");
    }

    /// IT87XX constructor: vendor id must be 0x90/0x7F and config bit 0x10 set
    /// (IT8655E/IT8665E exempt for the latter).
    #[test]
    fn detect_rejects_bad_vendor_or_configuration() {
        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E);
        fake.set(VENDOR_ID_REGISTER, 0x12);
        assert!(detect_fake(fake).is_err());

        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E);
        fake.set(CONFIGURATION_REGISTER, 0x00);
        assert!(detect_fake(fake).is_err(), "bit 0x10 cleared on IT8686E");

        let fake = FakeIteEc::new(0x8665, 0x01, 0x2E);
        fake.set(CONFIGURATION_REGISTER, 0x00);
        assert!(
            detect_fake(fake).is_ok(),
            "IT8665E is exempt from the configuration bit"
        );
    }

    // ---------- temperature / rpm / voltage conversions ----------

    #[test]
    fn temperature_conversion_is_signed_whole_degrees_with_lhm_filter() {
        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E);
        let ite = detect_fake(fake.clone()).unwrap();
        fake.set(0x29, 45); // Temperature #1
        fake.set(0x2a, 0xff); // -1: rejected (not > 0)
        fake.set(0x2b, 127); // sbyte.MaxValue: rejected
        fake.set(0x2c, 1); // 1 °C is the lower valid bound
        let temps = ite.read_temps();
        assert_eq!(
            temps,
            vec![
                ("Temperature #1".to_string(), 45.0),
                ("Temperature #4".to_string(), 1.0),
            ]
        );
        let r = ite.read_all(false);
        assert_eq!(r.temps.len(), 2);
        assert!(r.detailed_temps.iter().any(|t| t.floating && t.celsius == -1.0));
    }

    #[test]
    fn rpm_16bit_conversion_matches_lhm_formula() {
        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E);
        let ite = detect_fake(fake.clone()).unwrap();
        // fan 0: value 0x1000 -> 1.35e6 / (0x1000 * 2)
        fake.set(0x0d, 0x00);
        fake.set(0x18, 0x10);
        // fan 1: 0x3F is the "no reading" threshold
        fake.set(0x0e, 0x3f);
        fake.set(0x19, 0x00);
        // fan 3: 0xFFFF = stopped -> 0 rpm (not None)
        fake.set(0x80, 0xff);
        fake.set(0x81, 0xff);
        let r = ite.read_all(false);
        assert_eq!(r.fans_rpm[0], Some(1_350_000.0 / (0x1000u32 as f32 * 2.0)));
        assert_eq!(r.fans_rpm[1], None);
        assert_eq!(r.fans_rpm[3], Some(0.0));
    }

    #[test]
    fn rpm_8bit_conversion_uses_divisor_register() {
        let fake = FakeIteEc::new(0x8705, 0x02, 0x2E); // IT8705F rev 2 -> 8-bit path
        let ite = detect_fake(fake.clone()).unwrap();
        assert!(!ite.has_16bit_fan_counter);
        fake.set(0x0b, 0); // divisors: fan0 = 1<<0 = 1
        fake.set(0x0d, 100);
        let r = ite.read_all(false);
        assert_eq!(r.fans_rpm[0], Some(1_350_000.0 / (100.0 * 1.0)));
    }

    #[test]
    fn voltage_conversion_uses_the_chip_gain() {
        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E); // 0.012
        let ite = detect_fake(fake.clone()).unwrap();
        fake.set(IT87_REG_VIN[0], 200);
        let r = ite.read_all(true);
        let (name, v) = &r.voltages[0];
        assert_eq!(name, "Vin #0");
        assert!((*v - 2.4).abs() < 1e-6, "{v}");
        assert!(ite.read_all(false).voltages.len() == r.voltages.len(), "slow cache reused");
    }

    // ---------- pwm read / write / restore ----------

    /// Reading a control: bit 7 set = automatic -> None; otherwise the ext
    /// register (or the 7-bit value) gives the percentage.
    #[test]
    fn pwm_control_read_reports_auto_as_none_and_manual_as_percent() {
        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E);
        let ite = detect_fake(fake.clone()).unwrap();
        fake.set(0x15, 0x80); // channel 0 automatic
        fake.set(0x16, 0x00); // channel 1 manual
        fake.set(FAN_PWM_CTRL_EXT_REG[1], 255);
        let r = ite.read_all(false);
        assert_eq!(r.controls_pct[0], None);
        assert_eq!(r.controls_pct[1], Some(100.0));
    }

    /// SetControl with ext regs: save the original control (bit 7 included)
    /// and ext value, clear bit 7 on write, write duty to ext, and restore
    /// everything exactly.
    #[test]
    fn set_duty_pct_saves_and_restores_ext_registers() {
        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E);
        let ite = detect_fake(fake.clone()).unwrap();
        fake.set(0x15, 0x80); // automatic
        fake.set(FAN_PWM_CTRL_EXT_REG[0], 0x40);
        fake.set(FAN_MAIN_CTRL_REG, 0x00);

        ite.set_duty_pct(0, 100.0).unwrap();
        assert_eq!(fake.get(0x15), 0x00, "bit 7 cleared, rest of initial kept");
        assert_eq!(fake.get(FAN_PWM_CTRL_EXT_REG[0]), 255);
        assert_eq!(fake.get(FAN_MAIN_CTRL_REG), 0x01, "output mode bit enabled");
        assert_eq!(ite.read_all(false).controls_pct[0], Some(100.0), "read back after write");

        assert!(ite.restore_auto(0));
        assert_eq!(fake.get(0x15), 0x80);
        assert_eq!(fake.get(FAN_PWM_CTRL_EXT_REG[0]), 0x40);
        assert_eq!(fake.get(FAN_MAIN_CTRL_REG), 0x00, "0x13 XORed back");
        assert_eq!(ite.read_all(false).controls_pct[0], None, "automatic reading restored");
        assert!(!ite.restore_auto(0), "nothing left to restore");
    }

    /// IT8689E always writes 0x7F to FAN_PWM_CTRL_REG (IT87XX.cs L346-349).
    #[test]
    fn it8689e_writes_fixed_7f_to_the_control_register() {
        let fake = FakeIteEc::new(0x8689, 0x01, 0x2E);
        let ite = detect_fake(fake.clone()).unwrap();
        fake.set(0x15, 0x80);
        ite.set_duty_pct(0, 50.0).unwrap();
        assert_eq!(fake.get(0x15), 0x7f);
        assert_eq!(fake.get(FAN_PWM_CTRL_EXT_REG[0]), 128);
        assert!(ite.restore_auto(0));
        assert_eq!(fake.get(0x15), 0x80);
    }

    /// No-ext chips write duty >> 1 into the 7-bit register and have no ext
    /// register write at all.
    #[test]
    fn no_ext_chip_writes_duty_shifted_by_one() {
        let fake = FakeIteEc::new(0x8712, 0x08, 0x2E); // IT8712F, no ext reg
        let ite = detect_fake(fake.clone()).unwrap();
        fake.set(0x15, 0x80);
        ite.set_duty_pct(0, 100.0).unwrap();
        assert_eq!(fake.get(0x15), 127, "255 >> 1");
        let writes = fake.runtime_writes();
        assert!(
            !writes.iter().any(|(r, _)| *r == FAN_PWM_CTRL_EXT_REG[0]),
            "no ext register exists on IT8712F"
        );
        assert!(ite.restore_auto(0));
        assert_eq!(fake.get(0x15), 0x80);
    }

    /// The write channel cap is Controls.Length, not Fans.Length: IT8686E has
    /// 6 fans but only 5 writable controls.
    #[test]
    fn writes_above_the_control_count_are_refused() {
        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E);
        let ite = detect_fake(fake.clone()).unwrap();
        assert_eq!(ite.spec.fans, 6);
        assert_eq!(ite.fan_count(), 5);
        assert!(ite.set_duty_pct(5, 50.0).is_err());
        assert!(ite.set_duty_pct(6, 50.0).is_err());
        assert!(!ite.restore_auto(5));
        assert!(ite.set_duty_pct(4, 50.0).is_ok());
        // the register behind the phantom channel was never touched
        assert!(!fake.runtime_writes().iter().any(|(r, _)| *r == 0xaf));
    }

    /// The original control register's lower bits must survive: only bit 7 is
    /// cleared (except IT8689E). A failed restore keeps the captured state.
    #[test]
    fn restore_failure_keeps_the_captured_originals() {
        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E);
        let ite = detect_fake(fake.clone()).unwrap();
        fake.set(0x15, 0x8a);
        fake.set(FAN_PWM_CTRL_EXT_REG[0], 0x11);
        ite.set_duty_pct(0, 25.0).unwrap();
        assert_eq!(fake.get(0x15), 0x0a, "bit 7 cleared, low bits kept");
        fake.fail_writes.store(true, Ordering::Relaxed);
        assert!(!ite.restore_auto(0), "writes refused: not restored");
        fake.fail_writes.store(false, Ordering::Relaxed);
        assert!(ite.restore_auto(0));
        assert_eq!(fake.get(0x15), 0x8a);
        assert_eq!(fake.get(FAN_PWM_CTRL_EXT_REG[0]), 0x11);
    }

    /// Every write path refuses out-of-range channels and reports write
    /// failures as Err instead of swallowing them.
    #[test]
    fn set_duty_pct_reports_refused_writes() {
        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E);
        let ite = detect_fake(fake.clone()).unwrap();
        assert!(ite.set_duty_pct(0, 50.0).is_ok());
        fake.fail_writes.store(true, Ordering::Relaxed);
        assert!(ite.set_duty_pct(0, 50.0).is_err());
        fake.fail_writes.store(false, Ordering::Relaxed);
        assert!(ite.set_duty_pct(99, 50.0).is_err());
        for pct in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(ite.set_duty_pct(0, pct).is_err(), "{pct} must be refused");
        }
    }

    /// The BIOS originals survive a process restart: a new instance reading
    /// the sidecar hands the channel back to the BIOS on `restore_pending()`.
    #[test]
    fn persisted_originals_self_heal_after_restart() {
        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E);
        let ite = detect_fake(fake.clone()).unwrap();
        let path = ite.originals_path();
        fake.set(0x15, 0x80);
        fake.set(FAN_PWM_CTRL_EXT_REG[0], 0x40);
        fake.set(FAN_MAIN_CTRL_REG, 0x00);
        ite.set_duty_pct(0, 100.0).unwrap();
        assert!(path.exists(), "capture wrote the sidecar");

        // Simulate a crash: a fresh instance sees the software-mode chip and
        // the persisted originals, and hands it back without a duty write.
        let fake2 = FakeIteEc::new(0x8686, 0x01, 0x2E);
        fake2.set(0x15, fake.get(0x15));
        fake2.set(FAN_PWM_CTRL_EXT_REG[0], fake.get(FAN_PWM_CTRL_EXT_REG[0]));
        fake2.set(FAN_MAIN_CTRL_REG, fake.get(FAN_MAIN_CTRL_REG));
        let mut ite2 = detect_fake(fake2.clone()).unwrap();
        ite2.originals = Some(path.clone());
        assert_eq!(ite2.restore_pending(), 1, "one channel handed back");
        assert_eq!(fake2.get(0x15), 0x80);
        assert_eq!(fake2.get(FAN_PWM_CTRL_EXT_REG[0]), 0x40);
        assert_eq!(fake2.get(FAN_MAIN_CTRL_REG), 0x00);
        assert_eq!(ite2.restore_pending(), 0, "nothing left to restore");
        let saved: OriginalsFile =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved.chip, ite2.originals_identity());
        assert_eq!(saved.orig[0], None);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(ite.originals_path());
    }

    /// A sidecar from another chip or another boot must never be applied.
    #[test]
    fn foreign_or_stale_ite_sidecar_is_ignored() {
        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E);
        let ite = detect_fake(fake.clone()).unwrap();
        let path = ite.originals_path();
        fake.set(0x15, 0x80);
        fake.set(FAN_PWM_CTRL_EXT_REG[0], 0x40);
        fake.set(FAN_MAIN_CTRL_REG, 0x00);
        let orig = IteOriginal {
            pwm_ctrl: 0x55,
            pwm_ctrl_ext: 0x77,
            output_mode_enabled: false,
        };
        for (boot, chip) in [
            (boot_stamp(), "IT8688E@0290".to_string()),
            (boot_stamp().saturating_sub(3600), ite.originals_identity()),
        ] {
            std::fs::write(
                &path,
                serde_json::to_string(&OriginalsFile {
                    boot,
                    chip,
                    orig: vec![Some(orig); MAX_FAN_HEADERS],
                })
                .unwrap(),
            )
            .unwrap();
            let mut ite2 = detect_fake(fake.clone()).unwrap();
            ite2.originals = Some(path.clone());
            assert_eq!(ite2.restore_pending(), 0, "foreign/stale sidecar ignored");
            assert_eq!(fake.get(0x15), 0x80);
        }
        let _ = std::fs::remove_file(&path);
    }

    // ---------- bank select ----------

    /// IT8665E requires SelectBank(0) before every read pass: read 0x06 (bank
    /// register), clear bits 5-6, write back, and put the bank back after.
    #[test]
    fn bank_select_runs_before_every_read_pass_for_it8665e() {
        let fake = FakeIteEc::new(0x8665, 0x01, 0x2E);
        let ite = detect_fake(fake.clone()).unwrap();
        assert!(ite.spec.requires_bank_select);
        fake.set(BANK_REGISTER, 0x60); // dirty bank bits
        let _ = ite.read_all(false);
        assert_eq!(fake.get(BANK_REGISTER) & 0x60, 0, "bank 0 selected");
        let writes: Vec<(u8, u8)> = fake
            .runtime_writes()
            .into_iter()
            .filter(|(r, _)| *r == BANK_REGISTER)
            .collect();
        assert!(!writes.is_empty(), "SelectBank must write the bank register");
        assert_eq!(writes[0].1 & 0x60, 0);
    }

    /// A chip that does not require bank select (IT8686E) never writes 0x06.
    #[test]
    fn no_bank_select_without_the_flag() {
        let fake = FakeIteEc::new(0x8686, 0x01, 0x2E);
        let ite = detect_fake(fake.clone()).unwrap();
        let _ = ite.read_all(false);
        assert!(!fake.runtime_writes().iter().any(|(r, _)| *r == BANK_REGISTER));
    }

    /// A failed bank select aborts the whole pass: no temperatures leak from a
    /// read that would have used the wrong bank.
    #[test]
    fn failed_bank_select_aborts_the_pass() {
        let fake = FakeIteEc::new(0x8665, 0x01, 0x2E);
        let ite = detect_fake(fake.clone()).unwrap();
        fake.set(0x29, 45);
        fake.dead.store(true, Ordering::Relaxed);
        let r = ite.read_all(false);
        assert!(r.temps.is_empty());
        assert!(r.fans_rpm.iter().all(|x| x.is_none()));
        assert!(ite.read_temps().is_empty());
    }

    /// The write paths run on bank 0 too: the capture in SetControl and the
    /// hand-back read and write bank-0 registers, so a bank left dirty by
    /// sleep/hibernation must be re-selected first — otherwise the original
    /// would be saved from (and restored into) the wrong bank.
    #[test]
    fn write_paths_select_bank0_for_it8665e() {
        let fake = FakeIteEc::new(0x8665, 0x01, 0x2E);
        let ite = detect_fake(fake.clone()).unwrap();
        fake.set(BANK_REGISTER, 0x60); // dirty bank bits
        fake.set(0x15, 0x80); // channel 0 automatic

        ite.set_duty_pct(0, 50.0).unwrap();
        assert_eq!(fake.get(BANK_REGISTER) & 0x60, 0, "bank 0 selected before the capture");
        let bank_writes: Vec<(u8, u8)> = fake
            .runtime_writes()
            .into_iter()
            .filter(|(r, _)| *r == BANK_REGISTER)
            .collect();
        assert!(!bank_writes.is_empty(), "SetControl must write the bank register");
        assert_eq!(bank_writes[0].1 & 0x60, 0);

        // The chip moved the bank again while the channel was ours: the
        // hand-back must start from bank 0 as well.
        fake.set(BANK_REGISTER, 0x40);
        assert!(ite.restore_auto(0));
        assert_eq!(fake.get(BANK_REGISTER) & 0x60, 0, "restore ran on bank 0");
        assert_eq!(fake.get(0x15), 0x80, "the original byte landed in the right bank");
    }
}
