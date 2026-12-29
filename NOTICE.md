# Third-party components

fan-tune itself is MIT-licensed (see [LICENSE](LICENSE)). It uses or
transcribes the following third-party material, each under its own terms.
The Rust crate dependency graph has its own separate inventory in
[THIRD-PARTY-CRATES.md](THIRD-PARTY-CRATES.md).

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
  remain available under the Mozilla Public License 2.0; the full MPL-2.0 text
  is in `refs/vendor/LHM-LICENSE` and is shipped in the release zip as
  `LHM-LICENSE`. fan-tune's own code outside those portions is MIT-licensed
  (`LICENSE`); the MPL-2.0 signal does not turn the whole program into MPL-2.0.

## PawnIO modules — LGPL-2.1

`LpcIO.bin`, `IntelMSR.bin` and `AMDFamily17.bin` (built for the PawnIO
kernel driver by namazso) are LGPL-2.1; see
`driver/PAWNIO-MODULES-LICENSE.txt`. The binaries are not tracked in git;
`tools/fetch-driver-assets.ps1` downloads them from the LibreHardwareMonitor
v0.9.5 tag and verifies their SHA-256, and the release bundle ships copies
together with the full license text (`LGPL-2.1.txt`).

The PawnIO **driver** itself is not redistributed as a bare `.sys` with
fan-tune. Install it once from <https://pawnio.eu> (the same route
LibreHardwareMonitor and FanControl use), or via the bundled unmodified
`PawnIO_setup.exe` installer (CI fetches the official namazso/PawnIO.Setup
release asset and pins its SHA-256). The license the PawnIO project publishes
for the driver is GPL-2.0 with a module-linking exception
(<https://github.com/namazso/PawnIO/blob/master/COPYING>, shipped as
`GPL-2.0.txt`); see `driver/PAWNIO-MODULES-LICENSE.txt` for the
redistribution boundary — the installer may be redistributed verbatim with
its signature and source pointer intact, while its `.sys`/`.dll` payloads
may not be extracted or shipped separately.

## WinRing0x64.sys — OpenLibSys 1.2.0, BSD-style

Used only by the fallback WinRing0 backend. Not tracked in git and not part of
the release bundle (Windows blocklists this driver and Defender flags it; the
header is kept in `refs/vendor/OlsIoctl.h`). Supply it next to the exe
yourself if you want that backend.

## ENE 6k7750 ARGB protocol — community SignalRGB plugin (license unknown)

The register addresses and the write sequence in `src/rgb/` were
re-implemented from the community "Maxsun ENE 6k7750" SignalRGB plugin (kept
for reference in `refs/vendor/Maxsun_ENE_Chip_6k7750.js`). That file states
**no license** — there is no license header, no LICENSE file in the referenced
repository snapshot, and no explicit grant from the author. This is a legal
risk: no permission to copy or adapt the plugin's code has been confirmed.

What was actually used, and why it is kept conservative: only a small set of
hardware protocol constants (register addresses, command bytes and the
request/response sequence needed to talk to the ENE 6k7750) were transcribed
into `src/rgb/`. The plugin's JavaScript code itself is not compiled into,
linked with, or shipped with fan-tune; `refs/vendor/Maxsun_ENE_Chip_6k7750.js`
is a reference copy for maintainers only and is excluded from release bundles.
Facts about a hardware protocol are not themselves copyrightable expression,
but if the original author objects, the affected constants/implementation in
`src/rgb/` should be replaced with an independently documented or
reverse-engineered register map. `refs/vendor/Maxsun-README.md` records the
provenance and the outdated-link caveat.

## Geist Mono — SIL Open Font License 1.1

Embedded in the UI: `src/ui/fonts/`, with the license in
`src/ui/fonts/OFL.txt`.

## Reference sources

`refs/vendor/` holds upstream files kept for reference only; none of them is
compiled into fan-tune.
