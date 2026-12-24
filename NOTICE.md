# Third-party components

fan-tune itself is MIT-licensed (see [LICENSE](LICENSE)). It uses or
transcribes the following third-party material, each under its own terms.

## LibreHardwareMonitor — MPL-2.0

<https://github.com/LibreHardwareMonitor/LibreHardwareMonitor>

- Register maps and the PawnIO protocol were transcribed from
  LibreHardwareMonitorLib (`refs/vendor/Nct677X.cs`, `LpcIO.cs`, `PawnIO*.cs`;
  for the Nuvoton NCT668x and ITE IT87xx families, the upstream `Nct677X.cs`,
  `IT87XX.cs`, `LpcIO.cs` and `RawSuperIoRegister.cs` at master
  `7da52322f125211eb1a0f2a57b09dcb73333a1b1`).
- The AMD SMN/Tctl decoding, the RAPL unit decoding and the ADL/IGCL device
  bindings follow its `Amd17Cpu.cs`, `IntelCpu.cs`, `AtiAdlxx.cs`
  and `IntelDiscreteGpu.cs`.
- Affected files: `src/nct.rs`, `src/ite.rs`, `src/driver.rs`, `src/cpu.rs`,
  `src/power.rs`, `src/gpu.rs` — each carries a header note. Those portions
  remain available under the Mozilla Public License 2.0; the license text is in
  `refs/vendor/LHM-LICENSE`.

## PawnIO modules — LGPL-2.1

`LpcIO.bin`, `IntelMSR.bin` and `AMDFamily17.bin` (built for the PawnIO
kernel driver by namazso) are LGPL-2.1; see
`driver/PAWNIO-MODULES-LICENSE.txt`. The binaries are not tracked in git;
`tools/fetch-driver-assets.ps1` downloads them from the LibreHardwareMonitor
v0.9.5 tag and verifies their SHA-256, and the release bundle ships copies.

The PawnIO **driver** itself is not redistributed here. Install it once from
<https://pawnio.eu> (the same route LibreHardwareMonitor and FanControl use).

## WinRing0x64.sys — OpenLibSys 1.2.0, BSD-style

Used only by the fallback WinRing0 backend. Not tracked in git and not part of
the release bundle (Windows blocklists this driver and Defender flags it; the
header is kept in `refs/vendor/OlsIoctl.h`). Supply it next to the exe
yourself if you want that backend.

## ENE 6k7750 ARGB protocol — community SignalRGB plugin

The register addresses and the write sequence in `src/rgb/` were
re-implemented from the community "Maxsun ENE 6k7750" SignalRGB plugin (kept
for reference in `refs/vendor/Maxsun_ENE_Chip_6k7750.js`). That file states
no license; only the small protocol constants were transcribed, the plugin's
code is not part of fan-tune and is not compiled or shipped.

## Geist Mono — SIL Open Font License 1.1

Embedded in the UI: `src/ui/fonts/`, with the license in
`src/ui/fonts/OFL.txt`.

## Reference sources

`refs/vendor/` holds upstream files kept for reference only; none of them is
compiled into fan-tune.
