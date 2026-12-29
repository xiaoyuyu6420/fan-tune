//! Unified SuperIO chip handle.
//!
//! The rest of the program (CLI, daemon, GUI, doctor) talks to whichever chip
//! answered detection through this enum: Nuvoton NCT677x / NCT668x ([`Nct`])
//! or ITE IT87xx ([`Ite`]). Both families expose the same read/control surface,
//! so callers stay vendor-agnostic.

use crate::driver::Driver;
use crate::i18n;
use crate::ite::Ite;
use crate::nct::{Nct, NctReading};

/// The detected SuperIO chip, whichever vendor family it belongs to.
pub enum Chip {
    Nct(Nct<Driver>),
    Ite(Ite<Driver>),
}

/// NCT668x family names — the EC/ESIO chips whose support is new and has not
/// been verified on real hardware yet.
fn nct_name_is_experimental(name: &str) -> bool {
    name == "NCT6683D" || name == "NCT6686D" || name == "NCT6687D"
}

impl Chip {
    /// Probe for a supported Nuvoton chip first, then for an ITE IT87xx chip.
    /// When neither answers, both errors are returned together so a bug report
    /// shows what each family saw.
    pub fn detect(driver: Driver) -> Result<Chip, String> {
        match Nct::detect(driver.clone()) {
            Ok(nct) => Ok(Chip::Nct(nct)),
            Err(nuvoton_err) => match Ite::detect(driver) {
                Ok(ite) => Ok(Chip::Ite(ite)),
                Err(ite_err) => Err(i18n::trf(
                    "未检测到支持的 SuperIO 芯片。\nNuvoton：{}\nITE：{}",
                    &[&nuvoton_err, &ite_err],
                )),
            },
        }
    }

    /// Chip name of the detected spec (for the UI / logs).
    pub fn chip_name(&self) -> &'static str {
        match self {
            Chip::Nct(nct) => nct.chip_name(),
            Chip::Ite(ite) => ite.chip_name(),
        }
    }

    /// Writable fan/control channel count of the detected chip.
    pub fn fan_count(&self) -> usize {
        match self {
            Chip::Nct(nct) => nct.fan_count(),
            Chip::Ite(ite) => ite.fan_count(),
        }
    }

    /// Runtime base address of the chip's index/data window.
    pub fn base_port(&self) -> u16 {
        match self {
            Chip::Nct(nct) => nct.base_port(),
            Chip::Ite(ite) => ite.base_port(),
        }
    }

    /// A second handle to the same kernel driver.
    pub fn driver(&self) -> Driver {
        match self {
            Chip::Nct(nct) => nct.driver(),
            Chip::Ite(ite) => ite.driver(),
        }
    }

    /// Bulk read for the panel; `slow` also refreshes display-only voltages.
    pub fn read_all(&self, slow: bool) -> NctReading {
        match self {
            Chip::Nct(nct) => nct.read_all(slow),
            Chip::Ite(ite) => ite.read_all(slow),
        }
    }

    /// Temperatures only — what the control loop needs every tick.
    pub fn read_temps(&self) -> Vec<(String, f32)> {
        match self {
            Chip::Nct(nct) => nct.read_temps(),
            Chip::Ite(ite) => ite.read_temps(),
        }
    }

    /// Switch a channel to manual/software mode and write duty 0-100 %.
    pub fn set_duty_pct(&self, index: usize, pct: f32) -> Result<(), String> {
        match self {
            Chip::Nct(nct) => nct.set_duty_pct(index, pct),
            Chip::Ite(ite) => ite.set_duty_pct(index, pct),
        }
    }

    /// Hand a channel back to BIOS control; false = nothing to restore.
    pub fn restore_auto(&self, index: usize) -> bool {
        match self {
            Chip::Nct(nct) => nct.restore_auto(index),
            Chip::Ite(ite) => ite.restore_auto(index),
        }
    }

    /// Startup self-heal: restore every channel with a persisted BIOS original.
    pub fn restore_pending(&self) -> usize {
        match self {
            Chip::Nct(nct) => nct.restore_pending(),
            Chip::Ite(ite) => ite.restore_pending(),
        }
    }

    /// true for chip families whose support is new and has not been verified
    /// on real hardware: all ITE IT87xx chips and the Nuvoton NCT668x family.
    /// The original NCT677x family (developed and tested on real boards) is
    /// false.
    pub fn is_experimental(&self) -> bool {
        match self {
            Chip::Ite(_) => true,
            Chip::Nct(nct) => nct_name_is_experimental(nct.chip_name()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nct668x_names_are_experimental_and_old_nct677x_are_not() {
        assert!(nct_name_is_experimental("NCT6683D"));
        assert!(nct_name_is_experimental("NCT6686D"));
        assert!(nct_name_is_experimental("NCT6687D"));
        for name in ["NCT6779D", "NCT6791D", "NCT6796D-R", "NCT6798D", "NCT6701D"] {
            assert!(!nct_name_is_experimental(name), "{name} must not be experimental");
        }
    }
}
