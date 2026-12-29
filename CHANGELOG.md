# Changelog

All notable changes to fan-tune are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and this project follows [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Fixed

- **ARGB controller could never be opened** — the SetupAPI device-path decode
  read the UTF-16 string from `cbSize` (8 on x64) instead of byte 4, dropping
  the leading `\\` from every `\\?\usb#...` path so `CreateFileW` failed with
  Win32 123. `path_from_detail` now decodes from the real offset and its test
  builds buffers shaped like actual SetupDi output.
- **A corrupt CJK font could still panic the GUI** — the sfnt magic check
  alone let a truncated/quarantined face reach `FontDefinitions`; egui parses
  fonts lazily on the first frame and panics there. Candidates are now
  rejected unless `ab_glyph` — the same parser, same call and face index
  epaint uses — accepts them. The theme test's garbage literal also lost its
  raw NUL bytes (source tools kept treating the file as binary).
- **Second launch could not focus the running panel** — the window search
  filtered by the *current* process id, which the second process by
  definition does not share with the running instance. The cross-process
  search now matches the owner's executable image instead, and also accepts
  the tray-hidden window so the panel can be raised out of the tray.
- **One-click Full speed / Quiet bypassed the laptop write lock** — the GUI
  override effect and the tray `set_all` only checked `hands_off()`, so on a
  laptop with fan control locked but channels enabled the immediate writes
  went through while the control loop refused the same channel. Both paths
  now follow the control loop's rule (`managed()`); disabled and protected
  channels (pumps) are still excluded.

### Changed

- **CI release bundle** — the packaging step no longer dies on the wrong
  license path (`PAWNIO-MODULES-LICENSE.txt` lives in `driver/`). The zip now
  always carries the unmodified `PawnIO_setup.exe` (CI fetches the pinned
  namazso/PawnIO.Setup 2.2.0 asset and verifies its SHA-256) plus the full
  `LGPL-2.1.txt` and `GPL-2.0.txt` texts alongside the existing
  `PAWNIO-MODULES-LICENSE.txt`, `LHM-LICENSE` and `THIRD-PARTY-CRATES.md`.
- `PAWNIO-MODULES-LICENSE.txt`: corrected the installer SHA-256 (it had one
  hex digit too many — 65 characters) and grounded the installer
  redistribution permission in verifiable sources (the author's
  namazso/PawnIO.Setup release channel that pawnio.eu links, and the GPL-2.0
  + module-linking-exception COPYING in namazso/PawnIO) instead of an
  unverifiable "proprietary" claim.
- Docs (README / USAGE.zh-CN.md / docs/dev/chip-upstream-notes.md): ITE BIOS
  originals are persisted in `fan-tune-ite-originals-<chip>-<port>.json` and
  handed back at the next start by `restore_pending` — not "memory only";
  sidecar filenames are per chip+port; the bundled-installer wording, the
  CLI `help` note and the `#[test]` counts now match the code.
- `ab_glyph` is a direct dependency now (theme.rs font validation). It was
  already in the dependency graph via egui, so `Cargo.lock` only gains the
  single `ab_glyph` edge in fan-tune's own package entry — no version
  changes; `cargo test --locked` passes.

## [0.3.0] - 2026-12-24

### Added

- **ITE IT87xx support (experimental)** — detection on the 0x2E/0x4E config port pairs with the IT87 legacy enter/exit sequence and a per-chip register map ported from LibreHardwareMonitor's `IT87XX.cs` / `LpcIO.cs` (master @ 7da52322f125211eb1a0f2a57b09dcb73333a1b1). 25 chips: IT8613E, IT8620E, IT8625E, IT8628E, IT8631E, IT8638E, IT8655E, IT8665E, IT8686E, IT8688E, IT8689E, IT8696E, IT8705F, IT8712F, IT8716F, IT8718F, IT8720F, IT8721F, IT8726F, IT8728F, IT8771E, IT8772E, IT8790E, IT8792E, IT87952E. Per-chip temperature and voltage tables, 16-bit and 8-bit fan counters, PWM duty read/write with BIOS-original capture and restore, and the writable channel cap (`Controls.Length`: 2–6 channels). **Experimental: ported from the LibreHardwareMonitor register tables, not verified on real hardware.**
- **Nuvoton NCT668x support (experimental)** — NCT6683D (0xC7/0x32), NCT6686D (0xD4/0x40, 0xD4/0x41) and NCT6687D (0xD5/0x92) reached through the Nuvoton ESIO page window (`base+4` page, `base+5` index, `base+6` data): 11 fixed temperature pairs, 17 tachometer slots (only 0x852 uses the 13-bit counter; the other 16 read `(high << 8) | low` directly as RPM), 14 voltage pairs, and 8 writable PWM controls using the 0xA01 request/complete handshake (0x80 → 50 ms → 0xA00 channel bit + 0xA28+i command → 0x40 → 50 ms). The one-time constructor initialisation (0x180 bit 7, 0x1BB–0x1BF) runs only after the id and runtime base are confirmed. **Experimental: ported from the LibreHardwareMonitor register tables, not verified on real hardware.** The MSI NCT6687D-R variant (same id/revision; no separate chip-table entry) is not implemented.
- **Unified SuperIO `Chip` handle** (`src/chip.rs`) — `Chip::detect` probes Nuvoton first, then ITE; the CLI, daemon, GUI and `doctor` all talk to the chip through it. `Chip::is_experimental()` marks every ITE IT87xx chip and NCT6683D/NCT6686D/NCT6687D.
- **Experimental-support notices** — the GUI chip line appends `实验性芯片支持：未在真机验证` / “Experimental chip support: not verified on real hardware”, the daemon log and CLI print the same warning, and `doctor` gained a `support:` line (`experimental (not verified on real hardware)` / `verified on real hardware`).
- **`docs/dev/chip-upstream-notes.md`** — the LibreHardwareMonitor source notes (paths, line numbers, register tables, NCT6687D-R differences) the two families were ported from; updated with the v0.3.0 resolution of its pre-work findings.
- **CI and release packaging** — `.github/workflows/ci.yml`: an MSVC main leg (fetch PawnIO modules, `cargo test --locked`, `cargo build --locked --release`, `verify-manifest.ps1`, package `fan-tune-windows-x64.zip` + `SHA256SUMS.txt`), an experimental GNU leg (`continue-on-error: true`, `update_manifest.ps1` + verify), and a `v*` tag release job publishing the MSVC bundle.
- **Third-party crate inventory** — `THIRD-PARTY-CRATES.md` documents the 5 direct dependencies (all MIT OR Apache-2.0) and how to generate the full 462-package `Cargo.lock` list with `cargo about` / `cargo deny`.
- **PawnIO auto-install documentation** — README and `USAGE.zh-CN.md` describe the optional bundled `PawnIO_setup.exe`: SHA-256 / Authenticode verification, `-install -silent`, exit codes 0/3010, and the first-run UAC prompt.
- **Driver provenance notes** — `driver/README.md` and `.gitignore` document the PawnIO module hashes, the optional WinRing0 fallback, and the two unexplained `.gz` blobs (pending cleanup, never packaged); `PAWNIO-MODULES-LICENSE.txt` now lists `AMDFamily17.bin` and the proprietary redistribution boundary for `PawnIO_setup.exe`.

### Changed

- **NCT6686D is now driven** — id 0xD4 / rev 0x40 and 0x41 map to NCT6686D instead of the ambiguous-refusal placeholder; NCT6683D and NCT6687D (previously refused as “EC space access”) are driven through the ESIO path. The only remaining ambiguous id/revision is 0xD8/0x02 (NCT6799D / NCT6796DS).
- `NctReading`'s `fans_rpm` and `controls_pct` are now `ChannelSlots` (at least 7 entries, up to 17 tachometer slots / 8 controls); out-of-range reads return `None` instead of panicking, and PWM reads/writes are capped at `ChipSpec::controls` rather than the tachometer count. The captured BIOS-originals array (`fan-tune-originals.json`) is sized for 17 slots instead of 7.
- Detection error text now reports both Nuvoton and ITE results; the GUI/SuperIO error strings were updated for the two families (`src/i18n.rs`).
- README and `USAGE.zh-CN.md` updated: supported-hardware tables (Nuvoton NCT677x, NCT668x and ITE IT87xx, with the experimental marking), monitoring/control scope, repository layout and licensing notes.

### Fixed

- A recognised-but-unusable chip on the first SuperIO config port (read-only or ambiguous id) aborted detection without probing the other config port; the refusal is now kept and returned only when no drivable chip answers on either port.

## [0.2.0] - 2026-12-23

### Added

- **Power readout**: measured CPU package power from RAPL (Intel and AMD Zen; Intel also exposes core, DRAM and iGPU domains plus TDP/PL1/PL2 when firmware reports them), measured GPU whole-card power and power limit, and a clearly-labelled platform estimate (RAM, drives, board, fans, DC total, wall-plug draw at 90 % PSU efficiency). Estimated rows can be hidden in Settings (`show_power_estimates`); measured rows always stay.
- **GPU telemetry backends** in-process first: NVML (NVIDIA), AMD ADL, Intel IGCL (Arc, unverified on real hardware), with `nvidia-smi` as a last-resort subprocess fallback. Reads temperature, memory temperature where exposed, utilisation, VRAM used/total, fan percentage, whole-card power, power limit and driver version; multi-GPU stable indexes sorted by vendor and PCI bus.
- **Native storage reader**: NVMe SMART/health log page 0x02 and the any-bus temperature property, with smartctl only as a fallback for drives the native paths cannot read (and for extended SMART fields such as life left, power-on hours and bytes written). Stable `nvme:N` slots sorted by model and serial; masked serials; rated maximum power from NVMe Identify power-state descriptors.
- **SMBIOS facts** (machine, board, BIOS, chassis class, DIMM count, installed RAM) and the **laptop safety lock**: portable chassis are monitor-only by default until `allow_laptop_fan_control` is enabled (banner button or config).
- **AMD CPU support**: Zen (family 17h+) package Tctl via SMN for temperature, RAPL package power, and loading of the `AMDFamily17.bin` PawnIO module on AMD systems (ported from LibreHardwareMonitor; not yet verified on AMD silicon).
- **`doctor` command**: English diagnostic report covering machine/SMBIOS, configuration, ring-0 backend and hints, GPU and drive sources, Super I/O chip, fans, temperatures, voltages, CPU power and CPU temperatures.
- **`uninstall-driver` command** to stop and remove fan-tune's own WinRing0 kernel services (PawnIO is left alone).
- **Dual renderer**: `renderer` selects DirectX/Vulkan (`wgpu`) or OpenGL (`glow`); empty means auto — try `wgpu` first, fall back to `glow`, and save the one that worked. Fixes startup on display stacks without OpenGL 2.0 (remote desktop, old integrated graphics, VMs).
- **Bilingual UI**: Chinese and English via `src/i18n.rs` and the `language` config field (empty follows the Windows UI language; `zh`/`en` force one).
- **Ten colour palettes** (Archive, Hazard, Flare, Field, Cold Front; each dark/light), UI zoom, reduce-motion and paper-grain settings, and a first-run **capability report** listing what the machine actually exposes (chip, CPU temperature, GPU, drives, CPU power, lights, backend, CJK font).
- **Channel labels** (`label`) and new config fields `language`, `renderer`, `show_power_estimates`, `allow_laptop_fan_control`, `first_run_done`.
- **MSVC build path** (the default rustup toolchain): `build.rs` embeds the `requireAdministrator` manifest with the Windows SDK `rc.exe` and MSVC `cvtres.exe`/`lib.exe`, with no extra re-embedding step. `tools/verify-manifest.ps1` checks the built exe on both toolchains.
- **CI**: an MSVC main leg (test, build, verify manifest, package `fan-tune-windows-x64.zip` + `SHA256SUMS.txt`, release on `v*` tags) and an experimental GNU leg; `tools/fetch-driver-assets.ps1` downloads the PawnIO modules from LibreHardwareMonitor v0.9.5 with SHA-256 verification and never fetches WinRing0.

### Changed

- **`backend: auto` now prefers PawnIO** whenever it can actually load, with WinRing0 only as a fallback (or when explicitly configured). PawnIO needs no service of its own and is not on Windows' vulnerable-driver blocklist.
- **Freshness is judged per source kind** — chip 6 s, GPU 6 s, drive 45 s — and the 70 % safe-duty fallback is **per channel** (`SOURCE_FAIL_LIMIT = 5`, `SAFE_DUTY = 70`). One dead source fails that channel; channels with healthy sources keep their curves. No "hold the last value" grace band: an old reading is dead at its limit.
- **Write failures are counted and surfaced** (`WRITE_FAIL_LIMIT = 3`): rejected duty writes are never reported as written, the engine keeps steering from the last accepted duty, and the log/UI say “the fan is NOT under control (last accepted: X %)” instead of silently swallowing the error.
- **Config auto-repair**: loaded configs are sanitized in memory (pad/truncate to 7 channels, clamp every numeric field, drop non-finite curve points, sort/dedupe curves, restore < 2-point curves). Saves remain atomic with `.bak`; unparseable files are quarantined as `.corrupt` and the `.bak` or defaults (with a warning) are used.
- **Power and drive display**: measured rows are separated from estimated rows (marked “(est.)”); CPU/GPU totals show “—” when nothing was measured instead of 0 W; multiple GPUs/drives get their own rows; serials are masked.
- **RGB write path**: the calibration yield sentinel `fan-tune-rgb-yield.req` is now the single source of truth (written before the handle is released; delete to take back); “还灯给系统” writes black frames, attempts the mode-0 handover write, closes the handle and suspends until “恢复灯效”; five consecutive failed renders trip a circuit breaker with a manual “重试” button; only outputs whose colours changed are written, and the reference plugin's per-frame handshake runs once per session.
- **Licensing** split into pure MIT for fan-tune plus `NOTICE.md` for third-party components (LibreHardwareMonitor MPL-2.0 portions, PawnIO modules LGPL-2.1, Geist Mono OFL-1.1, protocol notes).
- **Docs**: README rewritten for new users; `USAGE.zh-CN.md` updated as the complete Chinese reference; `CHANGELOG.md` added.

### Fixed

- Fans jumping to 70 % safe duty when a slow drive sweep made the fresh CPU reading look old (per-source clocks replace one global data age), and one channel's dead sensor dragging every fan to 70 % (safe duty is per channel).
- Daemon → GUI takeover deadlock: the GUI now stops a running daemon through the stop sentinel before opening the driver, instead of spinning on the hardware lock until it gives up.
- A process whose path contained “daemon” being killed by the GUI / a tray instance mistaking itself for the daemon (command-line matching now checks only the first argument).
- A stale stop sentinel left by a crash making the next launch exit immediately (only a sentinel written after this process started is honoured).
- A chip-detection failure leaving the fans at their last duty with nobody controlling them (the GUI hands over to a headless daemon successor and exits cleanly).
- A failed I/O read being treated as 0 °C (failed transactions are not readings; 0xFF idle-bus bytes, out-of-range values, and CPU-side probes at ≤ 0 °C are discarded; a failed route read no longer poisons the probe cache).
- Stale readings being followed forever by the daemon (it had no freshness clock); the shared `ControlPass` now applies the same per-source limits to both GUI and daemon.
- Drive slots shifting when a drive missed a poll or two identical models swapped enumeration order (stable model+serial rank, remembered identity, serial-first smartctl matching); multi-drive smartctl sweeps running per drive with individual timeouts.
- Multi-GPU `nvidia-smi` output merging every card after the first into garbage (parsed per line); `[N/A]`/`[Not Supported]` cells handled as missing values.
- Curve editor panics from an empty channel list, pointer coordinates outside the plot, or dragging/deleting points while the selection was stale (all inputs clamped/guarded and covered by tests).
- RGB calibration sentinel being undone within one render tick, or a stale sentinel snatching the controller back during “恢复灯效”.
- `rgb-tool` crashes on bad arguments (non-numeric flags, multibyte colour strings, zero frames, out-of-range LED walk) — now friendly errors with exit codes 2/3.
- Kernel service handle leaks on failed driver sweeps (RAII SCM guard), uninstall races with running/marked-for-delete services, and leftover services from older builds being cleaned up.
- A rejected fan duty write being logged and forgotten while the UI showed the target as written; safe-duty fallback being announced while a one-click overlay owned the channel.
- GUI/driver logs depending on the working directory and growing without bound (anchored next to the exe, rotated at 512 KB; identical GUI lines deduplicated within 5 s); installation task user SID read from the access token instead of parsing localized `whoami` output; `schtasks` success checked by exit code instead of localized text.

### Security / release notes

- The release bundle **no longer includes `WinRing0x64.sys`**. It ships the PawnIO modules and expects the PawnIO driver installed from <https://pawnio.eu> (or the optional bundled, unmodified `PawnIO_setup.exe` run with `-install -silent`, exit codes 0/3010). Users who need the WinRing0 fallback must supply the `.sys` themselves; Windows blocklists it and Defender flags it. The two unexplained `driver/*.gz` blobs are pending cleanup and are never packaged; `.gitignore` ignores them.
- The bundled `fantune.json` is neutral: all seven channels `enabled: false`, `mode: Auto`, so a fresh install writes no fan registers, and channel 5 no longer carries the author's 100 % pump curve. **The v0.1.0 package shipped the author's personal configuration; do not reuse its `fantune.json` on another machine.**
- Checksums for the release zip are published as `SHA256SUMS.txt`. The zip ships `LHM-LICENSE` (MPL-2.0) alongside `NOTICE.md` so the MPL-2.0 portions of `src/` have their license text at hand; fan-tune itself remains MIT. See `THIRD-PARTY-CRATES.md` for the crates.io dependency inventory.
- **Licensing / attribution corrections**: `PAWNIO-MODULES-LICENSE.txt` adds `AMDFamily17.bin` (sha256 `cd5959...`) and the boundary for redistributing `PawnIO_setup.exe` verbatim (extracting `.sys`/`.dll` is prohibited); `NOTICE.md` and `refs/vendor/Maxsun-README.md` state the missing license and protocol-constant-only basis for the community ENE 6k7750 SignalRGB plugin; `docs/budget-mode-design.md` and `docs/dev/chip-upstream-notes.md` are updated to match v0.3.0; README/USAGE document the two `#[ignore]` live-read tests and that `fan-tune-originals.json` applies to Nuvoton only (ITE keeps its richer restore state in memory).

## [0.1.0] - 2026-10-15

First public release.

[Unreleased]: https://github.com/xiaoyuyu6420/fan-tune/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/xiaoyuyu6420/fan-tune/releases/tag/v0.3.0
[0.2.0]: https://github.com/xiaoyuyu6420/fan-tune/releases/tag/v0.2.0
[0.1.0]: https://github.com/xiaoyuyu6420/fan-tune/releases/tag/v0.1.0
