# `driver/` contents

This folder holds third-party runtime assets. None of the binaries are
tracked in git; `tools/fetch-driver-assets.ps1` fetches the PawnIO modules and
`build.rs` copies the four known runtime files (`WinRing0x64.sys`, `LpcIO.bin`,
`IntelMSR.bin`, `AMDFamily17.bin`) next to the built exe. `build.rs` does **not**
copy `.gz` files, and `.github/workflows/ci.yml` does not package them.

## PawnIO modules (used, redistributed in the release zip)

| File | SHA-256 | Role |
|---|---|---|
| `LpcIO.bin` | `3dcf8b2bc80ff642d97c4608511a818642b5bf315ff53df3df393d043e71d101` | Raw I/O port access + SuperIO helpers |
| `IntelMSR.bin` | `f3ab69f0a2686813de2f47efcda6271e176c4ee50fab5f107254f7d6a4e77361` | Intel MSR reads |
| `AMDFamily17.bin` | `cd59598344b54a23178ccf9223239f60a3111bd86ff2c7bea2c9d1cef89e095b` | AMD family 17h+ MSR + SMN reads |

Source: official PawnIO.Modules release
(<https://github.com/namazso/PawnIO.Modules>), as vendored by
LibreHardwareMonitor v0.9.5
(`LibreHardwareMonitorLib/Resources/PawnIo/`). License: LGPL-2.1, see
[PAWNIO-MODULES-LICENSE.txt](PAWNIO-MODULES-LICENSE.txt).

`PawnIO_setup.exe` (bundled in some release packages, not stored here) is the
unmodified signed PawnIO driver installer; its proprietary redistribution
boundary is documented in `PAWNIO-MODULES-LICENSE.txt`.

## WinRing0x64.sys (optional fallback, never redistributed)

OpenLibSys 1.2.0 driver, used only when the user supplies it next to the exe
for the WinRing0 fallback backend. Windows blocklists it and Defender flags it;
`tools/fetch-driver-assets.ps1` never downloads it automatically.

## Unexplained `.gz` blobs — pending cleanup, DO NOT PACKAGE

Two files sit in this folder with no script, build step, manifest or code
referencing them:

| File | Size | SHA-256 | First bytes |
|---|---:|---|---|
| `LibreHardwareMonitor.Resources.WinRing0.gz` | 8780 | `b5fb3be37f1f0e8d3e717277bf6efb3ecdc28d13fb7c6ecb248a91f417c7141d` | `ff 1f 8b 08 ...` |
| `LibreHardwareMonitor.Resources.WinRing0x64.gz` | 8104 | `bc9320fe54a376e7496c7effb4ea9b4f6f4cb8ee11fa9d2251b1f1a15cbaa1f2` | `ff 1f 8b 08 ...` |

By their names they look like copies of the LibreHardwareMonitor resources
`LibreHardwareMonitorLib/Resources/WinRing0.gz` and `WinRing0x64.gz` (the
embedded OpenLibSys driver payloads), but **their provenance cannot be
confirmed**: both start with an extra `0xFF` byte before the gzip magic
`1f 8b`, so they are not plain gzip streams and do not match any raw
LibreHardwareMonitor v0.9.5 resource verified by this project. They are
untracked, ignored by `.gitignore`, and **excluded from the release bundle**
by `.github/workflows/ci.yml`. Treat them as **pending cleanup** — delete them
from local working copies unless a maintainer confirms where the extra `0xFF`
came from and documents a verified extraction path. Do not extract or ship the
`.sys` payload inside them.
