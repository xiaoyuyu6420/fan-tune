# fan-tune

fan-tune is a free, open-source (MIT) fan controller and hardware monitor for Windows. It reads temperatures, fan speeds, voltages and power draw, controls motherboard fans through temperature curves or a closed-loop temperature budget, and drives the ENE 6k7750 addressable-RGB controller found on some Maxsun boards. It runs as a desktop window, a tray resident, or a headless background daemon.

The scope is deliberately narrow: fan control works only on the SuperIO chips listed under [Supported hardware](#supported-hardware) — the Nuvoton NCT6779D–NCT6799D family (plus NCT6701D), and the experimental Nuvoton NCT668x and ITE IT87xx families; lights only on the ENE 6k7750; and the sensor readers only on the hardware named there. If your machine is not covered, `fan-tune.exe doctor` is the place to start.

## Features

- **Sensors** — CPU temperature (Intel per logical processor; AMD Zen Tctl), CPU package power via RAPL, GPU temperature / utilisation / VRAM / fan / whole-card power, NVMe and SATA temperatures plus SMART health, board fan RPM and PWM duty, board temperatures and voltages, CPU load and RAM usage, and a whole-machine power estimate.
- **Fan control** — per channel: `Auto` (hand back to BIOS), fixed `Manual` duty, a draggable temperature `Curve`, or a closed-loop `Budget` thermostat that holds a temperature ceiling with the least duty that works and probes downward to find the quiet floor. Multiple sources per channel (max or average), hysteresis, ramp limits, EMA smoothing and a spin-up kick.
- **Profiles** — Standard, Gaming (curves evaluated as if the temperature were `gaming_temp_offset` °C warmer, default 5 °C) and Server (rate-limited, smoothed, plus a per-channel thermal guard at 85 °C).
- **Power readout** — measured CPU package and GPU card power, plus an estimate of RAM, drives, board and fans, a DC total and a wall-plug figure; the estimate can be turned off in the Appearance view.
- **Lights** — ENE 6k7750 ARGB controller over WinUSB (no kernel driver): temperature/duty/status-driven effects, diffusion presets, calibration tool.
- **One controller at a time** — an exclusive lock file makes the running GUI, tray process or daemon the only writer. The GUI takes over from the daemon on start, hides to the tray when its window is closed, and spawns a detached tray successor on exit. `fan-tune.exe install` registers that tray mode as a logon task.
- **First-run capability report** — on first start the panel lists what this machine actually exposes (fan chip, CPU temperature, GPU, drives, CPU power, lights, backend, Chinese font).
- **Laptop safety lock** — on a portable chassis (SMBIOS) fan writes stay locked unless you explicitly unlock them in the panel banner or with `allow_laptop_fan_control`.
- **Bilingual UI** — Chinese and English (`language` in `fantune.json`; empty follows the Windows UI language). Ten colour palettes (five schemes × dark / light), adjustable UI scale, and `renderer` to pick DirectX/Vulkan (`wgpu`) or OpenGL (`glow`).
- **Diagnostics** — `fan-tune.exe doctor` prints machine, config, ring-0 backend, GPU, drive and SuperIO facts in English for bug reports, including whether the detected chip's support is experimental.

## Requirements

- **Windows 10 (1709+) or Windows 11, x64.**
- **Administrator rights** — `fan-tune.exe` carries a `requireAdministrator` manifest; `rgb-tool.exe` does not.
- **PawnIO** — install the driver once from <https://pawnio.eu>, or run the bundled unmodified `PawnIO_setup.exe` installer (see [Install and first run](#install-and-first-run)). The release carries the signed modules `LpcIO.bin`, `IntelMSR.bin` and `AMDFamily17.bin` next to the exe. Intel loads `LpcIO` + `IntelMSR`; AMD Zen loads `LpcIO` + `AMDFamily17` (missing `AMDFamily17.bin` loses CPU temperature/power but fan control still works).
- **Optional: smartmontools** — only a fallback when the native Windows storage queries cannot read a drive's temperature; it also adds extended SMART fields (life left, power-on hours, bytes written). `FANTUNE_SMARTCTL` points at a non-standard install; `FANTUNE_DRIVES` overrides the smartctl `/dev/sdX` probe list.
- **Optional: WinRing0 fallback** — not bundled and not recommended. Put `WinRing0x64.sys` next to the exe yourself if you must; Windows blocklists the driver and Defender flags it. `fan-tune.exe uninstall-driver` removes the services fan-tune created (PawnIO is left alone).
- No other runtime needs to be installed.

## Supported hardware

**Fan control / SuperIO chips** (the config always carries 7 channels; channel cards are limited to the chip's real channels and to 7, and writes above the chip's writable control count are refused). Detection tries Nuvoton first, then ITE.

**Nuvoton NCT6779D–NCT6799D** (banked index/data):

- 5 channels: NCT6779D
- 6 channels: NCT6791D, NCT6792D, NCT6792D-A, NCT6793D, NCT6795D, NCT6796D
- 7 channels: NCT6796D-R, NCT6797D, NCT6798D, NCT6701D

**Nuvoton NCT668x** (ESIO page window) — **experimental: ported from the LibreHardwareMonitor register tables, not verified on real hardware**:

- NCT6683D, NCT6686D, NCT6687D — 8 writable channels, 17 tachometer slots.
- The MSI NCT6687D-R variant is not implemented: it shares id 0xD5 / revision 0x92 with NCT6687D and has no separate entry in the chip table.

**ITE IT87xx** (index/data window) — **experimental: ported from the LibreHardwareMonitor register tables, not verified on real hardware**:

- 2 channels: IT8631E, IT8638E
- 3 channels: IT8655E, IT87952E, IT8705F, IT8712F, IT8716F, IT8718F, IT8720F, IT8721F, IT8726F, IT8728F, IT8792E, IT8771E, IT8772E, IT8790E
- 4 channels: IT8613E
- 5 channels: IT8620E, IT8686E, IT8688E
- 6 channels: IT8625E, IT8628E, IT8665E, IT8689E, IT8696E

The IT87xx channel count is the number of writable PWM controls; some parts expose extra tachometer inputs (IT8686E / IT8688E: 6 tachometers, 5 controls; IT8613E: 5 tachometers, 4 controls; IT8712F, IT8716F, IT8718F, IT8720F, IT8721F, IT8726F, IT8728F, IT8771E, IT8772E, IT8790E: 5 tachometers, 3 controls).

**Recognised but deliberately not driven** (the reason is reported instead of writing to unknown registers):

- NCT6771F, NCT6776F, NCT610XD — no writable fan-control registers (read-only).
- NCT6799D, NCT6796DS — share an id/revision (0xD8/0x02) and cannot be told apart from registers alone; their fan registers differ.

A chip not in the tables is never guessed at: `doctor` and the GUI report what Nuvoton and ITE saw (their id/revision, and the ITE probe error). The CLI, daemon log, GUI and `doctor` mark the experimental chips as not verified on real hardware (`doctor` prints a `support` line: `experimental (not verified on real hardware)`).

**Monitoring**: the sensor readers (CPU temperature and power, GPU, drives, SMBIOS) do not depend on the chip table and read whatever the system exposes, even with no supported SuperIO chip (the GUI itself, however, needs a supported chip to open a fan session). Board temperatures, fan RPM / PWM duty and voltages are read from the supported SuperIO chips above. CPU support is Intel (family 6) and AMD Zen (family 17h+); NVIDIA GPUs via NVML, AMD via ADL, Intel Arc via IGCL (unverified on real hardware), with `nvidia-smi` as a last-resort fallback; NVMe and SATA drives through native Windows storage queries, with smartctl as a fallback. The AMD temperature and RAPL paths, and the NCT668x / ITE IT87xx chip paths, are ported from LibreHardwareMonitor and not yet verified on their real hardware. GPU lighting and RAM lighting are not supported. On a laptop, fan control is locked by default (monitor-only) until you opt in.

## Install and first run

1. Download `fan-tune-windows-x64.zip` and `SHA256SUMS.txt` from the Releases page and verify the hash.
2. Install PawnIO from <https://pawnio.eu> (once), or use the bundled `PawnIO_setup.exe` auto-install below.
3. Extract to a writable folder. The zip contains `fan-tune.exe`, `rgb-tool.exe`, `LpcIO.bin`, `IntelMSR.bin`, `AMDFamily17.bin`, `PawnIO_setup.exe` (unmodified official installer), the neutral `fantune.json`, `LICENSE`, `NOTICE.md`, `README.md`, `USAGE.zh-CN.md`, `CHANGELOG.md`, `PAWNIO-MODULES-LICENSE.txt`, `LGPL-2.1.txt`, `GPL-2.0.txt`, `THIRD-PARTY-CRATES.md` and `LHM-LICENSE` (MPL-2.0; no `WinRing0x64.sys`, no `.gz` blobs).
4. Run `fan-tune.exe` (UAC prompt). The first-run card shows what was detected. The shipped `fantune.json` has all seven channels `enabled: false` and `mode: Auto`, so nothing is written. Enable a channel and switch it from `Auto` to `Curve`, `Manual` or `Budget` — only then does fan-tune write that channel.
5. Optional: `fan-tune.exe install` registers the logon task `FanTune` (tray GUI, highest privileges, restart on failure); `uninstall` removes it.
6. Upgrading from v0.1.0: do not keep that release's `fantune.json` — it was the author's machine-specific config. Start from the bundled neutral file.

### Bundled PawnIO auto-install

The package includes the unmodified, signed official installer
`PawnIO_setup.exe`; CI fetches it from the author's release repository
(<https://github.com/namazso/PawnIO.Setup> — the URL <https://pawnio.eu>'s own
download button points at) and pins both the release tag and the SHA-256. Run
it once to install the PawnIO kernel driver without a separate download:

1. Verify `PawnIO_setup.exe`'s SHA-256 (the bundled 2.2.0 build is
   `1f519a22e47187f70a1379a48ca604981c4fcf694f4e65b734aaa74a9fba3032`)
   and Authenticode signature (`Get-AuthenticodeSignature` → `Valid`,
   signer `CN=namazso.eu`). Do not run an installer whose hash or signature
   you cannot verify.
2. Run `PawnIO_setup.exe -install -silent` from an elevated shell.
3. Accept **exit code 0** (installed) or **3010** (`ERROR_SUCCESS_REBOOT_REQUIRED`,
   installation succeeded and a reboot is needed to finish loading the driver).
   Any other exit code is a failure — check `sc query PawnIO` and install
   manually from <https://pawnio.eu>.
4. On first launch of `fan-tune.exe`, Windows shows a **UAC prompt** because
   the exe carries `requireAdministrator`; that elevation is required to open
   the ring-0 driver and touch fan registers. A second UAC prompt from the
   installer itself is normal if it was not pre-run.

Redistribution boundary: the installer may be distributed verbatim — it is
the author's own published artifact, and the driver's published license is
GPL-2.0 with a module-linking exception (`github.com/namazso/PawnIO/COPYING`)
— but its `.sys`/`.dll` payloads may not be extracted or shipped separately —
see [driver/PAWNIO-MODULES-LICENSE.txt](driver/PAWNIO-MODULES-LICENSE.txt).

## Command line

| Command | Purpose |
|---|---|
| `fan-tune.exe` / `gui` | Graphical panel; owns the fan hardware while open. |
| `tray` | Same as `gui` but starts hidden (used by the autostart task). |
| `daemon` | Headless control loop; hot-reloads `fantune.json`; no overlays. |
| `read` | Print fan RPM / duty, chip temperatures, voltages and drive temperatures. |
| `set <ch> <pct>` | Set one channel's duty immediately and read it back (not saved). |
| `doctor` | Diagnostic report for bug reports; stop the GUI/daemon first so it can probe. |
| `install` / `uninstall` | Register / remove the logon autostart task. |
| `uninstall-driver` | Stop and remove fan-tune's own WinRing0 kernel services. |
| `help` | Print the CLI summary (see `src/main.rs`; it lists NCT6779D–NCT6799D, NCT668x and ITE IT87xx — the tables above are authoritative). |

## Tray, handover and logs

- Closing the window with X hides the panel to the tray; the control loop keeps running. The tray menu has Show panel, Full speed (100 %), Quiet (40 %), a profile switch and Exit; a second launch of `fan-tune.exe` focuses the already-running panel instead of starting a second writer.
- Starting the GUI first asks a running `daemon` to exit through `fan-tune-daemon-stop.req`, then opens the driver and hardware lock. A normal GUI exit saves the configuration and spawns a detached `tray` successor that takes over the lock. For maintenance, create `fan-tune-gui-stop.req` next to the exe (a fresh file only); the GUI exits without spawning a successor.
- Logs: `fan-tune-gui.log` and `fan-tune-driver.log` are written next to the exe; the daemon's `fan-tune.log` is written in its working directory (the scheduled task sets that to the exe folder). The GUI and daemon logs rotate at 512 KB to `.log.old`.
- Sidecar files live next to the exe: `fantune.json.bak`, the per-chip BIOS-original sidecars `fan-tune-originals-<chip>-<port>.json` (Nuvoton) and `fan-tune-ite-originals-<chip>-<port>.json` (ITE), `fan-tune-hardware.lock`, `fan-tune-task.xml` (written by `install`), and the `.req` sentinels.

## Power readout

- **Measured** — CPU package power from the Intel/AMD RAPL energy counters (Intel also exposes core, DRAM and iGPU domains, TDP and PL1/PL2 when the firmware reports them), and each GPU's whole-card power (plus power limit when the backend provides it). The panel's “measured total” adds only what was actually read.
- **Estimated** — RAM (3 W per DDR4 DIMM, 4 W per DDR5, 3.5 W unknown), drives (rated NVMe maximum clamped to 8 W, otherwise 3 W), board (15 W desktop / 6 W laptop), fans (1.5 W each), plus a 15 W / 6 W idle estimate for an unmeasured discrete GPU; DC total and wall-plug draw at 90 % PSU efficiency. Estimated rows are marked “(est.)”. Turn them off in the Appearance view → power display (`show_power_estimates`); measured rows stay.

## Safety notes

- **One writer** — an exclusively opened `fan-tune-hardware.lock` next to the exe; the GUI stops a running daemon through the `fan-tune-daemon-stop.req` sentinel before opening the driver.
- **`enabled: false` is absolute** — no curve, manual duty, one-click override or safe-duty fallback writes that channel. `protected: true` still follows its own curve/manual setting but is skipped by one-click overrides and the safe-duty fallback (useful for pumps).
- **Freshness is per source kind** — chip 6 s, GPU 6 s, drive 45 s; a reading at or past its limit (or missing) is dead. One dead source fails the whole channel (it may be the hottest). After 5 consecutive failed passes (`SOURCE_FAIL_LIMIT`) that channel alone is written at the 70 % safe duty (`SAFE_DUTY`) each pass until the source recovers. Manual/Auto channels are unaffected; disabled/protected channels are never forced.
- **Write failures are reported** — a rejected duty write is never shown as written. After 3 consecutive failures (`WRITE_FAIL_LIMIT`) the log states “the fan is NOT under control (last accepted: X %)” once per streak and the alert bar shows a write failure; the engine keeps steering from the last accepted duty and clears the flag on the first successful write.
- **Config integrity** — saves are atomic (temp file + replace) with the previous revision kept as `fantune.json.bak`. A file that fails to parse is moved to `fantune.json.corrupt` and the `.bak` (or defaults, with a warning) is used. On load, an in-memory `sanitize` pads/truncates to 7 channels, clamps values, drops non-finite points, sorts curves and replaces curves with fewer than two points.
- **Other guards** — BIOS fan register originals are captured before the first override and kept in per-chip sidecars (`fan-tune-originals-<chip>-<port>.json` for Nuvoton chips, `(mode, pwm_cmd)` pairs; `fan-tune-ite-originals-<chip>-<port>.json` for ITE IT87xx, the richer `IteOriginal` state) so channels can be handed back — only same-boot captures are trusted, and on the next start a persisted original is handed back to the BIOS automatically; writes above a chip's fan count are refused; laptop write lock; alert bar for CPU ≥ 85 °C (PECI), drive ≥ 65 °C, safe duty and write failures.

## Lights

Only the **ENE 6k7750** controller found on some Maxsun boards: USB `VID_0CF2`, `PID_7750` or `PID_7758`, reached through WinUSB from user mode. It exposes two ARGB outputs (up to 128 LEDs each) and two single-colour 12 V RGB headers. No GPU, RAM or other lighting is touched.

`fantune-rgb.json` next to the exe **is the consent**: without it, fan-tune writes no light registers. Create it with `rgb-tool.exe init` (two identify segments: CH1 green, CH2 blue, uncalibrated), then tune segments in the panel or the file. `rgb-tool.exe` needs no elevation and supports `init`, `read`, `profile`, `set`, `blocks`, `walk`, `sweep`, `bench`, `apply`, `release` and `help`; every write is read back.

While the GUI runs it holds the single WinUSB handle. Tick **“让给校准”** in the panel to hand it over: the sentinel `fan-tune-rgb-yield.req` is written first and is the single source of truth, then the handle is closed; untick it to delete the sentinel and take the controller back. **“还灯给系统”** writes one all-black frame per output, attempts the mode-register 0 handover write (not confirmed by the vendor's reference plugin), closes the handle and suspends until **“恢复灯效”**. Five consecutive failed render passes trip the write circuit breaker (writes stop, handle is dropped); the panel shows **“重试”** to clear it. Only outputs whose colours changed are written; refresh is capped at 0.5–20 fps (default 5).

## Building

The default **MSVC** Rust toolchain is supported: `build.rs` embeds the `requireAdministrator` manifest with the Windows SDK `rc.exe` and the MSVC tools `cvtres.exe` / `lib.exe` (install the Visual Studio Build Tools with the C++ workload and a Windows SDK). The **GNU** toolchain is an experimental second path: it needs `windres` + `ar` from mingw64 and additionally `./update_manifest.ps1` after every build, because MinGW's linker appends its own manifest.

```powershell
powershell -ExecutionPolicy Bypass -File tools/check-build-env.ps1   # toolchain + asset check (currently GNU-oriented)
powershell -ExecutionPolicy Bypass -File tools/fetch-driver-assets.ps1
cargo build --release --bin fan-tune --bin rgb-tool
powershell -File tools/verify-manifest.ps1 -Exe target/release/fan-tune.exe
cargo test --locked
```

`build.rs` copies four named runtime files (`WinRing0x64.sys`, `LpcIO.bin`, `IntelMSR.bin`, `AMDFamily17.bin`) from `driver/` next to the built exe — not arbitrary files in that folder (the two unexplained `.gz` blobs are skipped). A missing asset only warns and names the fetch script.

`cargo test` needs no elevation or hardware (286 `#[test]` functions; two ignored opt-in live-read tests: `nvml_live_read_on_this_machine` for a real NVIDIA driver and `storage_live` for this machine's storage stack, run with `cargo test nvml_live -- --ignored --nocapture` / `cargo test storage_live -- --ignored --nocapture`). `tools/fetch-driver-assets.ps1` downloads the PawnIO modules from the LibreHardwareMonitor v0.9.5 tag and verifies their SHA-256; `WinRing0x64.sys` is never fetched automatically. CI (`.github/workflows/ci.yml`) runs one MSVC leg (fetch assets and the hash-pinned installer, `cargo test --locked`, `cargo build --locked --release`, verify manifest, package the zip + `SHA256SUMS.txt`) and one experimental GNU leg (`continue-on-error: true`); a `v*` tag publishes the MSVC bundle to the GitHub release.

## Repository layout

| Path | Contents |
|---|---|
| `src/main.rs` | CLI subcommands, daemon loop, autostart task, `doctor`. |
| `src/config.rs` | Config model, defaults, sanitize, backup/restore, laptop lock. |
| `src/algo.rs` | Curve engine, hysteresis/slew/EMA, budget loop, server guard, profiles. |
| `src/control.rs` | One control pass shared by GUI and daemon; freshness, safe duty, write failures. |
| `src/nct.rs` | Nuvoton NCT677x / NCT668x register maps, detection, fan counts, BIOS originals. |
| `src/chip.rs` | Unified SuperIO `Chip` handle (Nuvoton or ITE) shared by the CLI, daemon, GUI and `doctor`. |
| `src/ite.rs` | ITE IT87xx register maps, detection, fan counts, BIOS originals. |
| `src/driver.rs` | PawnIO / WinRing0 backends, hardware lock, service management, hints. |
| `src/cpu.rs` | CPU temperatures: Intel per-core MSRs, AMD Zen Tctl via SMN. |
| `src/gpu.rs` | GPU backends NVML → ADL → IGCL → nvidia-smi, stable GPU indexes. |
| `src/power.rs` | CPU RAPL power sampling and the platform estimate. |
| `src/nvme.rs` | Native storage reader, smartctl fallback, stable drive slots. |
| `src/smbios.rs` | SMBIOS facts: chassis class, board, BIOS, DIMMs/RAM. |
| `src/telemetry.rs` | Independently stamped poller threads for GPU, drives, CPU power. |
| `src/i18n.rs` | UI language selection and the Chinese → English string table. |
| `src/ui/` | egui GUI (`mod.rs`), design tokens/palettes (`theme.rs`), Geist Mono fonts. |
| `src/rgb/` | ENE 6k7750 transport, controller, effects and light profile. |
| `src/bin/rgb-tool.rs` | Unelevated light calibration/diagnostic CLI. |
| `tools/` | Build environment check, driver asset fetch, manifest verifier. |
| `driver/` | PawnIO module license and `README.md` (asset provenance); fetched runtime binary assets (not tracked; the `.gz` blobs are pending cleanup and never packaged). |
| `docs/` | `budget-mode-design.md`, `dev/chip-upstream-notes.md` (LibreHardwareMonitor register-table notes for ITE IT87xx / NCT668x). |
| `examples/` | `fantune.example.json` — an example from the author's machine. |
| `refs/vendor/` | Upstream reference sources (LibreHardwareMonitor, SignalRGB plugin). |
| `.github/workflows/ci.yml` | CI and release packaging. |

## Troubleshooting

- **Driver will not open** — the GUI retries for about 8 minutes (8 rounds) and prints the likely cause: PawnIO not installed or modules missing, memory integrity (HVCI) enabled, Smart App Control enforced, `AMDFamily17.bin` missing on AMD, or `WinRing0x64.sys` quarantined by antivirus. Install PawnIO and avoid force-killing the process.
- **No supported fan chip** — `fan-tune.exe doctor` prints what Nuvoton and ITE saw (id/revision, and the ITE probe error) and the reason a recognised chip was refused. Unknown ids are never guessed at.
- **Config warning** — a corrupt `fantune.json` is preserved as `fantune.json.corrupt`, the `.bak` is used when valid, otherwise defaults are used with a warning; hand-edited values are repaired in memory (the file is rewritten on the next save).
- **`doctor` finds no hardware** — stop the GUI/daemon first: `doctor` waits for the same hardware lock before probing.

## Third-party components and license

fan-tune itself is MIT-licensed — see [LICENSE](LICENSE). Third-party components
and their licenses are listed in [NOTICE.md](NOTICE.md) (LibreHardwareMonitor
register maps and protocol notes under **MPL-2.0**, full text shipped as
`LHM-LICENSE` in the release zip and at `refs/vendor/LHM-LICENSE`; PawnIO
modules under LGPL-2.1, full text shipped as `LGPL-2.1.txt` alongside
`GPL-2.0.txt` for the PawnIO driver; Geist Mono under OFL-1.1; the unlicensed
ENE 6k7750 SignalRGB protocol reference; and others). The crates.io dependency inventory
and regeneration commands are in [THIRD-PARTY-CRATES.md](THIRD-PARTY-CRATES.md).
Chinese documentation: [USAGE.zh-CN.md](USAGE.zh-CN.md). Change history:
[CHANGELOG.md](CHANGELOG.md).
