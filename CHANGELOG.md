# Changelog

All notable changes to fan-tune are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and this project follows [Semantic Versioning](https://semver.org/).

## [Unreleased]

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

- The release bundle **no longer includes `WinRing0x64.sys`**. It ships the PawnIO modules and expects the PawnIO driver installed from <https://pawnio.eu>. Users who need the WinRing0 fallback must supply the `.sys` themselves; Windows blocklists it and Defender flags it.
- The bundled `fantune.json` is neutral: all seven channels `enabled: false`, `mode: Auto`, so a fresh install writes no fan registers. **The v0.1.0 package shipped the author's personal configuration; do not reuse its `fantune.json` on another machine.**
- Checksums for the release zip are published as `SHA256SUMS.txt`.

## [0.1.0] - 2026-10-15

First public release.

[Unreleased]: https://github.com/xiaoyuyu6420/fan-tune/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/xiaoyuyu6420/fan-tune/releases/tag/v0.2.0
[0.1.0]: https://github.com/xiaoyuyu6420/fan-tune/releases/tag/v0.1.0
