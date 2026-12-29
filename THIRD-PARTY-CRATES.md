# Third-party Rust crates

fan-tune itself is MIT-licensed (`LICENSE`). [NOTICE.md](NOTICE.md) covers
transcribed third-party source material (LibreHardwareMonitor MPL-2.0
portions, the ENE 6k7750 protocol constants, PawnIO modules, Geist Mono).
This file covers the **crates.io dependency graph** instead: `Cargo.lock`
pins 462 packages (direct + transitive, counted from `[[package]]` entries in
`Cargo.lock`), including the crates used by the
GUI, tray, serialisation and Windows FFI stacks.

## Direct dependencies (`Cargo.toml`)

| Crate | Version | Typical license(s) | Why it is here |
|---|---|---|---|
| `serde` | 1 | MIT OR Apache-2.0 | Config and sidecar JSON derive |
| `serde_json` | 1 | MIT OR Apache-2.0 | Config and sidecar JSON parsing |
| `eframe` | 0.29 | MIT OR Apache-2.0 | egui GUI + wgpu/glow renderer |
| `tray-icon` | 0.14 | MIT OR Apache-2.0 | System tray icon |
| `windows-sys` | 0.59 | MIT OR Apache-2.0 | Raw Win32 FFI (driver, storage, SMBIOS, services) |

Note: `Cargo.toml` lists 5 direct dependencies; `windows-sys` is declared in
its own `[dependencies.windows-sys]` table. Every direct dependency above is
dual-licensed MIT OR Apache-2.0, so fan-tune's binary distribution stays
compatible with its MIT license. Transitive dependencies can carry additional
licenses (for example Unicode-3.0 data tables, BSD-3-Clause, Zlib, ISC,
OpenSSL/MPL-2.0 in some platform stacks); the authoritative per-crate list is
generated from `Cargo.lock`, not guessed by hand.

## Generating the complete inventory

The full 462-package list with exact versions and license expressions is not
maintained by hand; regenerate it whenever `Cargo.lock` changes. Two tools
are supported (either is fine — neither is required to build fan-tune):

- **cargo-about** — generates a `about.toml`/HTML or text license report from
  the resolved dependency graph:

  ```powershell
  cargo install cargo-about
  cargo about generate --output-file THIRD-PARTY-CRATES.html about.hbs
  # or a plain per-crate license table:
  cargo about generate --output-file licenses.json
  ```

- **cargo-deny** — checks the same graph against an allow-list and emits a
  machine-readable SBOM / license report:

  ```powershell
  cargo install cargo-deny
  cargo deny list --format json > third-party-crates.json
  cargo deny check licenses
  ```

Both read `Cargo.lock` (use `--locked` equivalents where available) and pick up
the license metadata embedded in each crate's `Cargo.toml`, which is why the
generated output is the source of truth for transitive packages.

## Relationship to NOTICE.md

- `NOTICE.md` = hand-curated attribution for **non-crate** third-party material
  and portions of `src/` transcribed from upstream projects; it is shipped in
  the release zip.
- `THIRD-PARTY-CRATES.md` = overview of the **crates.io** direct dependencies
  and the reproducible commands to enumerate all locked packages; it is also
  shipped in the release zip so the two documents travel together.
- `LICENSE` = fan-tune's own MIT license. `LHM-LICENSE` (MPL-2.0) and
  `PAWNIO-MODULES-LICENSE.txt` (LGPL-2.1) ship alongside for the specific
  components named in `NOTICE.md`.
