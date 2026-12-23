//! SMBIOS facts: chassis kind, board, BIOS, memory population.
//!
//! Read through `GetSystemFirmwareTable('RSMB')`, which hands us the raw
//! SMBIOS structures with no admin rights and no WMI dependency. The buffer
//! starts with an 8-byte RAW_SMBIOS_DATA header (per
//! learn.microsoft.com GetSystemFirmwareTable):
//! Used20CallingMethod, SMBIOSMajorVersion, SMBIOSMinorVersion, DmiRevision,
//! DWORD Length — then `Length` bytes of actual SMBIOS table.
//!
//! Everything here is defensive by design: OEM tables routinely contain
//! structures whose declared length disagrees with reality, string indexes
//! that point past the string area, or (on ancient boards) pre-2.4 layouts
//! with missing fields. Any surprise downgrades to "field absent", never a
//! panic — a fan controller must boot on whatever firmware it finds.

use windows_sys::Win32::System::SystemInformation::GetSystemFirmwareTable;

/// Broad machine class, used to pick sane fan-behaviour defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Chassis {
    Desktop,
    Laptop,
    Server,
    Other,
    #[default]
    Unknown,
}

/// What the firmware says about this machine.
#[derive(Clone, Debug, Default)]
pub struct SystemFacts {
    pub manufacturer: String,
    pub product: String,
    pub board_manufacturer: String,
    pub board_product: String,
    pub bios_version: String,
    pub bios_date: String,
    pub chassis: Chassis,
    /// Installed memory modules (Type 17 entries with a non-empty size).
    pub dimm_count: u32,
    pub installed_ram_gb: f32,
}

impl SystemFacts {
    /// Portable = laptop / notebook / tablet / convertible / detachable /
    /// handheld (SMBIOS enclosure types 8-12, 14, 30-32). Note what is
    /// deliberately *not* here: 13 (all-in-one) is a desktop in a screen
    /// housing, and 18/21 are expansion/peripheral chassis, not machines.
    pub fn is_portable(&self) -> bool {
        self.chassis == Chassis::Laptop
    }

    /// One-line report for the startup log / diagnostics pane.
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        let machine = if !self.manufacturer.is_empty() || !self.product.is_empty() {
            format!("{} {}", self.manufacturer, self.product).trim().to_string()
        } else {
            format!("{} {}", self.board_manufacturer, self.board_product).trim().to_string()
        };
        if !machine.is_empty() {
            parts.push(machine);
        }
        parts.push(
            match self.chassis {
                Chassis::Desktop => "台式机",
                Chassis::Laptop => "笔记本",
                Chassis::Server => "服务器",
                Chassis::Other => "其他机箱",
                Chassis::Unknown => "机箱未知",
            }
            .to_string(),
        );
        if !self.bios_version.is_empty() {
            let date = if self.bios_date.is_empty() { String::new() } else { format!(" ({})", self.bios_date) };
            parts.push(format!("BIOS {}{}", self.bios_version, date));
        }
        if self.dimm_count > 0 {
            let ram = if self.installed_ram_gb >= 1.0 {
                format!("{:.0} GB", self.installed_ram_gb)
            } else {
                "容量未知".to_string()
            };
            parts.push(format!("内存 {} 条 / {}", self.dimm_count, ram));
        }
        parts.join(" | ")
    }
}

/// Fetch and parse the SMBIOS table. Failure returns sane defaults — never
/// panics, never blocks: the whole call is two firmware-table queries (~µs).
pub fn read() -> SystemFacts {
    match raw_smbios_table() {
        Some(table) => parse_table(&table),
        None => SystemFacts::default(),
    }
}

/// `'RSMB'` as the four-character code the API expects (big-endian packing,
/// same as the C literal `'RSMB'` in the Microsoft sample).
const RSMB: u32 = u32::from_be_bytes(*b"RSMB");

fn raw_smbios_table() -> Option<Vec<u8>> {
    unsafe {
        let size = GetSystemFirmwareTable(RSMB, 0, std::ptr::null_mut(), 0);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let n = GetSystemFirmwareTable(RSMB, 0, buf.as_mut_ptr(), size);
        if n == 0 || n as usize > buf.len() {
            return None;
        }
        buf.truncate(n as usize);
        // RAW_SMBIOS_DATA: 4 bytes (major/minor/dmi/used) + DWORD Length @4 +
        // table bytes @8. `Length` can under- or over-report on quirky BIOSes;
        // clamp it to what we actually received.
        if buf.len() < 12 {
            return None;
        }
        let table_len = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
        if table_len == 0 || table_len > buf.len() - 8 {
            return None;
        }
        Some(buf[8..8 + table_len].to_vec())
    }
}

/// Walk the SMBIOS table and fold the structures we care about into facts.
/// Offsets below are from the SMBIOS specification (DSP0134), cross-checked
/// against dmidecode's decoder:
/// - general header: Type@0, Length@1, Handle@2..4; formatted area then a
///   string area of NUL-terminated strings closed by a second NUL;
/// - Type 0 (BIOS): Vendor string@0x04, Version string@0x05, Release date
///   string@0x08 (that field only exists from SMBIOS 2.4, length ≥ 0x12);
/// - Type 1 (System): Manufacturer@0x04, Product@0x05;
/// - Type 2 (Base board): Manufacturer@0x04, Product@0x05;
/// - Type 3 (Enclosure): chassis Type@0x05, bit 7 = chassis lock (mask it);
/// - Type 17 (Memory device): Size u16@0x0C — bit 15 set = value in MB,
///   0xFFFF = unknown, 1 = installed but size unknown, 0x7FFF = use the
///   Extended Size dword@0x22 (bit 31 set, value in MB; needs length ≥ 0x26).
fn parse_table(table: &[u8]) -> SystemFacts {
    let mut facts = SystemFacts::default();
    let mut p = 0usize;
    while p + 4 <= table.len() {
        let kind = table[p];
        let flen = table[p + 1] as usize;
        if flen < 4 || p + flen > table.len() {
            break; // declared length disagrees with the data: stop safely
        }
        let body = &table[p..p + flen];
        let strings_at = p + flen;
        match kind {
            0 => {
                if flen >= 6 {
                    facts.bios_version = smbios_string(table, strings_at, body[5]);
                }
                if flen >= 0x12 {
                    facts.bios_date = smbios_string(table, strings_at, body[8]);
                }
            }
            1 => {
                if flen >= 6 {
                    facts.manufacturer = smbios_string(table, strings_at, body[4]);
                    facts.product = smbios_string(table, strings_at, body[5]);
                }
            }
            2 => {
                if flen >= 6 {
                    facts.board_manufacturer = smbios_string(table, strings_at, body[4]);
                    facts.board_product = smbios_string(table, strings_at, body[5]);
                }
            }
            3 => {
                if flen >= 6 {
                    // bit 7 is the chassis lock flag, not a type
                    facts.chassis = chassis_kind(body[5] & 0x7F);
                }
            }
            17 => {
                if flen >= 0x0F {
                    let raw = u16::from_le_bytes([body[0x0C], body[0x0D]]);
                    let mb = dimm_size_mb(raw, flen, body);
                    if raw != 0 {
                        facts.dimm_count += 1;
                        facts.installed_ram_gb += mb / 1024.0;
                    }
                }
            }
            _ => {}
        }
        // Skip the string area: it ends with a second NUL. A table that ends
        // mid-string-area is truncated; stop rather than re-sync on garbage.
        let mut q = strings_at;
        while q + 1 < table.len() && !(table[q] == 0 && table[q + 1] == 0) {
            q += 1;
        }
        if q + 1 >= table.len() {
            break;
        }
        p = q + 2;
        if kind == 127 {
            break; // end-of-table marker
        }
    }
    facts
}

/// Type 17 Size field → capacity in MB, or 0 when unknown/absent.
fn dimm_size_mb(raw: u16, flen: usize, body: &[u8]) -> f32 {
    match raw {
        0 => 0.0, // empty slot (not counted by the caller — raw != 0 gate)
        0xFFFF | 1 => 0.0, // installed, size unknown
        0x7FFF => {
            if flen >= 0x26 {
                let ext = u32::from_le_bytes([
                    body[0x22],
                    body[0x23],
                    body[0x24],
                    body[0x25],
                ]);
                if ext & 0x8000_0000 != 0 {
                    (ext & 0x7FFF_FFFF) as f32
                } else {
                    0.0
                }
            } else {
                0.0
            }
        }
        v if v & 0x8000 != 0 => (v & 0x7FFF) as f32,
        v => v as f32 / 1024.0, // kilobytes; only ancient SDRAM DIMMs land here
    }
}

/// SMBIOS System Enclosure or Chassis Types (DSP0134 table, decimal codes).
fn chassis_kind(code: u8) -> Chassis {
    match code {
        // portable / laptop / notebook / handheld / docking / sub-notebook /
        // tablet / convertible / detachable
        8..=12 | 14 | 30..=32 => Chassis::Laptop,
        // desktop / low-profile / pizza box / mini tower / tower / all-in-one
        // / space-saving / lunch box / mini PC / stick PC
        3..=7 | 13 | 15 | 16 | 35 | 36 => Chassis::Desktop,
        // main server chassis / rack mount / multi-system / blade / blade
        // enclosure
        17 | 23 | 25 | 28 | 29 => Chassis::Server,
        2 => Chassis::Unknown,
        // 1 = Other; expansion, RAID, compactPCI, IoT gateway, embedded … all
        // tell us nothing about desktop vs portable fan behaviour
        _ => Chassis::Other,
    }
}

/// String `index` (1-based) from the string area starting at `strings_at`.
/// Index 0 means "no string" and out-of-range indexes mean a broken table —
/// both yield an empty string.
fn smbios_string(table: &[u8], strings_at: usize, index: u8) -> String {
    if index == 0 || strings_at >= table.len() {
        return String::new();
    }
    let mut p = strings_at;
    let mut n = 1u8;
    while p < table.len() && table[p] != 0 {
        let start = p;
        while p < table.len() && table[p] != 0 {
            p += 1;
        }
        if n == index {
            return String::from_utf8_lossy(&table[start..p]).trim().to_string();
        }
        n += 1;
        p += 1; // step over the NUL onto the next string
    }
    String::new()
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Build one SMBIOS structure: 4-byte header (type, length, dummy
    /// handle) + body + string area. Per the spec the string area always
    /// ends with at least two NUL bytes — with no strings it is exactly
    /// two NULs.
    fn st(kind: u8, body: &[u8], strings: &[&str]) -> Vec<u8> {
        let mut v = vec![kind, (4 + body.len()) as u8, 0x12, 0x34];
        v.extend_from_slice(body);
        for s in strings {
            v.extend_from_slice(s.as_bytes());
            v.push(0);
        }
        v.push(0);
        if strings.is_empty() {
            v.push(0);
        }
        v
    }

    /// A realistic little table: BIOS, system, board, enclosure (laptop),
    /// two DIMMs, end-of-table marker.
    fn sample_table() -> Vec<u8> {
        let mut v = Vec::new();
        // Type 0, SMBIOS 2.4+ layout (length 0x12): vendor, version, ..., date
        v.extend(&st(
            0,
            &[1, 2, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            &["American Megatrends", "F.20", "2024-01-15"],
        ));
        // Type 1 (length 0x1B): manufacturer, product, version, serial, UUID...
        let mut t1 = vec![1u8, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 6];
        t1[0] = 1; // manufacturer = string 1
        t1[1] = 2; // product = string 2
        v.extend(&st(1, &t1, &["ACME Corp", "RocketBook Pro 14"]));
        // Type 2: board maker / product
        v.extend(&st(2, &[1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0], &["ACME Corp", "RB14-MAINBOARD"]));
        // Type 3: chassis type 9 = laptop, with the chassis-lock bit set
        // (byte 0x05 of the structure = body[1]; bit 7 must be stripped)
        v.extend(&st(3, &[1, 9 | 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], &["ACME Corp"]));
        // Type 17: 8 GB DIMM (8192 MB → 0x8000|8192 = 0xA000) and 16 GB (0xC000)
        let mut dimm = vec![0u8; 0x28 - 4];
        dimm[0x0C - 4..0x0E - 4].copy_from_slice(&0xA000u16.to_le_bytes());
        v.extend(&st(17, &dimm, &["ACME", "DRAM1"]));
        let mut dimm2 = vec![0u8; 0x28 - 4];
        dimm2[0x0C - 4..0x0E - 4].copy_from_slice(&0xC000u16.to_le_bytes());
        v.extend(&st(17, &dimm2, &["ACME", "DRAM2"]));
        v.extend(&st(127, &[0, 0], &[]));
        v
    }

    #[test]
    fn parses_the_handcrafted_table() {
        let f = parse_table(&sample_table());
        assert_eq!(f.manufacturer, "ACME Corp");
        assert_eq!(f.product, "RocketBook Pro 14");
        assert_eq!(f.board_manufacturer, "ACME Corp");
        assert_eq!(f.board_product, "RB14-MAINBOARD");
        assert_eq!(f.bios_version, "F.20");
        assert_eq!(f.bios_date, "2024-01-15");
        assert_eq!(f.chassis, Chassis::Laptop);
        assert!(f.is_portable());
        assert_eq!(f.dimm_count, 2);
        assert!((f.installed_ram_gb - 24.0).abs() < 0.01);
        assert_eq!(f.summary(), "ACME Corp RocketBook Pro 14 | 笔记本 | BIOS F.20 (2024-01-15) | 内存 2 条 / 24 GB");
    }

    /// Structures missing from the table leave their facts at defaults.
    #[test]
    fn missing_structures_yield_defaults() {
        let mut v = Vec::new();
        v.extend(&st(1, &[1, 2, 0, 0, 0, 0], &["Only Maker", "Only Box"]));
        v.extend(&st(127, &[0, 0], &[]));
        let f = parse_table(&v);
        assert_eq!(f.chassis, Chassis::Unknown);
        assert_eq!(f.dimm_count, 0);
        assert!(!f.is_portable());
        assert!(f.board_product.is_empty());
    }

    /// Truncation at every possible offset must degrade, never panic — OEM
    /// tables are not to be trusted.
    #[test]
    fn truncated_tables_never_panic() {
        let t = sample_table();
        for cut in 0..t.len() {
            let f = parse_table(&t[..cut]);
            // whatever survived must still be a coherent set of facts
            assert!(f.dimm_count <= 2);
            assert!(f.installed_ram_gb >= 0.0);
        }
        parse_table(&[]);
        parse_table(&[1, 200]); // length field runs past the end
        parse_table(&[1, 3, 0, 0, 1, 2, 3]); // string area missing entirely
    }

    /// String indexes that point past the string area (broken firmware) are
    /// read as empty, not as garbage or a panic.
    #[test]
    fn out_of_range_string_indexes_are_empty() {
        let mut v = Vec::new();
        v.extend(&st(1, &[9, 9, 0, 0], &["Maker", "Product"]));
        v.extend(&st(127, &[0, 0], &[]));
        let f = parse_table(&v);
        assert_eq!(f.manufacturer, "");
        assert_eq!(f.product, "");
    }

    /// An empty string slot (index 0 = "not set") is empty, not an error.
    #[test]
    fn zero_string_index_is_empty() {
        let mut v = Vec::new();
        v.extend(&st(1, &[0, 2, 0, 0], &["Maker", "Product"]));
        v.extend(&st(127, &[0, 0], &[]));
        let f = parse_table(&v);
        assert_eq!(f.manufacturer, "");
        assert_eq!(f.product, "Product");
    }

    /// ≥ 32 GB DIMMs report Size=0x7FFF and carry the real capacity in the
    /// Extended Size dword (bit 31 set, value in MB).
    #[test]
    fn extended_size_handles_32gb_dimms() {
        let mut v = Vec::new();
        let mut dimm = vec![0u8; 0x26 - 4];
        dimm[0x0C - 4..0x0E - 4].copy_from_slice(&0x7FFFu16.to_le_bytes());
        dimm[0x22 - 4..0x26 - 4].copy_from_slice(&0x8000_8000u32.to_le_bytes()); // 32768 MB
        v.extend(&st(17, &dimm, &["ACME", "DRAM32"]));
        v.extend(&st(127, &[0, 0], &[]));
        let f = parse_table(&v);
        assert_eq!(f.dimm_count, 1);
        assert!((f.installed_ram_gb - 32.0).abs() < 0.01);
    }

    /// Empty slots (Size 0) and unknown sizes (0xFFFF / 1) are counted as
    /// modules but contribute no capacity.
    #[test]
    fn empty_and_unknown_slots() {
        let mut v = Vec::new();
        let empty = vec![0u8; 0x0F - 4];
        let mut unknown = vec![0u8; 0x0F - 4];
        unknown[0x0C - 4..0x0E - 4].copy_from_slice(&0xFFFFu16.to_le_bytes());
        v.extend(&st(17, &empty, &[]));
        v.extend(&st(17, &unknown, &[]));
        v.extend(&st(127, &[0, 0], &[]));
        let f = parse_table(&v);
        assert_eq!(f.dimm_count, 1); // only the 0xFFFF slot counts
        assert_eq!(f.installed_ram_gb, 0.0);
    }

    #[test]
    fn chassis_codes_map_per_the_spec_table() {
        // portable family
        for c in [8u8, 9, 10, 11, 12, 14, 30, 31, 32] {
            assert_eq!(chassis_kind(c), Chassis::Laptop, "code {c}");
        }
        // desktop family — including the all-in-one (13), which is
        // deliberately NOT portable
        for c in [3u8, 4, 5, 6, 7, 13, 15, 16, 35, 36] {
            assert_eq!(chassis_kind(c), Chassis::Desktop, "code {c}");
        }
        // server family
        for c in [17u8, 23, 25, 28, 29] {
            assert_eq!(chassis_kind(c), Chassis::Server, "code {c}");
        }
        assert_eq!(chassis_kind(2), Chassis::Unknown);
        assert_eq!(chassis_kind(1), Chassis::Other);
        assert_eq!(chassis_kind(18), Chassis::Other); // expansion chassis
        assert_eq!(chassis_kind(21), Chassis::Other); // peripheral chassis
        assert_eq!(chassis_kind(33), Chassis::Other); // IoT gateway
        // (the lock bit (0x80) is stripped by parse_table before this mapping —
        // covered by parses_the_handcrafted_table, which feeds 0x80|9)
    }

    /// The desktop facts summary renders in a stable one-line shape.
    #[test]
    fn summary_renders_all_known_facts() {
        let f = SystemFacts {
            manufacturer: "ASUS".into(),
            product: "PRIME B650M-A".into(),
            bios_version: "2.08".into(),
            bios_date: "2025/03/04".into(),
            chassis: Chassis::Desktop,
            dimm_count: 2,
            installed_ram_gb: 32.0,
            ..Default::default()
        };
        assert_eq!(
            f.summary(),
            "ASUS PRIME B650M-A | 台式机 | BIOS 2.08 (2025/03/04) | 内存 2 条 / 32 GB"
        );
        assert!(!f.is_portable());
    }

    /// An unknown chassis falls back to the board identity in the summary.
    #[test]
    fn summary_falls_back_to_the_board() {
        let f = SystemFacts {
            board_manufacturer: "Gigabyte".into(),
            board_product: "B760M".into(),
            ..Default::default()
        };
        assert_eq!(f.summary(), "Gigabyte B760M | 机箱未知");
    }
}
