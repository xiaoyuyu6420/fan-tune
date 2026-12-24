# fan-tune v0.3.0 — English post

Show HN title: fan-tune – open-source Windows fan control and hardware monitor
r/hardware title: fan-tune v0.3.0 – open-source Windows fan control and hardware monitor

## Body (247 words)

fan-tune is a free, open-source (MIT) Windows app for fan control and hardware monitoring. It runs as a desktop window, a tray resident, or a headless daemon. It reads CPU/GPU/NVMe temperatures, fan speeds, voltages and power; controls motherboard fans with temperature curves or a closed-loop "budget" thermostat that holds a temperature ceiling with the least duty that works; and drives the ENE 6k7750 ARGB controller found on some Maxsun boards.

v0.3.0 adds experimental support for Nuvoton NCT668x (NCT6683D, NCT6686D, NCT6687D) and 25 ITE IT87xx chips. Both are ported from LibreHardwareMonitor's register tables and not verified on real hardware — treat them as experimental and start with `fan-tune.exe doctor`. The previously supported NCT6779D–NCT6798D family is the verified path. Fan control is limited to the Super I/O chips listed in the README; unknown chips are reported by doctor, never guessed. On a laptop, fan writes stay locked by default unless you opt in.

Compared with AIDA64, which is strong for hardware information, sensor monitoring and benchmarks but doesn't control fans, fan-tune adds real fan control (curves, budget thermostat, one-click quiet/full speed) and temperature-driven ARGB lighting, and it's open source.

Measured power means CPU package power (RAPL) and whole-card GPU power; other rows are clearly labelled estimates. Lighting is limited to the ENE 6k7750 on some Maxsun boards — no GPU or RAM lighting. Requires Windows 10 1709+ or Windows 11, x64, administrator rights, and PawnIO installed once (https://pawnio.eu).

Download: https://github.com/xiaoyuyu6420/fan-tune/releases/latest

Feedback and bug reports welcome — `doctor` output helps.
