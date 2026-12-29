mod algo;
mod chip;
mod config;
mod control;
mod cpu;
mod driver;
mod gpu;
mod ite;
mod nct;
mod nvme;
mod power;
mod smbios;
mod telemetry;
mod ui;

pub use fan_tune::i18n;

use control::{ControlPass, PassInput};
use chip::Chip;
use config::AppConfig;
use std::sync::Arc;
use std::time::{Duration, Instant};

// requireAdministrator manifest, built by build.rs into libapp_resource.a.
// Excluded from `cargo test`: an admin-manifested test harness cannot start
// from a normal shell (os error 740).
#[cfg(not(test))]
#[link(name = "app_resource", kind = "static", modifiers = "+whole-archive")]
extern "C" {}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("gui");

    match cmd {
        "read" => cmd_read(),
        "set" => {
            // Bad arguments used to be a panic with a backtrace; they are a
            // usage error.
            let (Some(ch), Some(pct)) = (
                args.get(2).and_then(|a| a.parse::<usize>().ok()),
                args.get(3).and_then(|a| a.parse::<f32>().ok()),
            ) else {
                eprintln!("usage: fan-tune set <channel> <duty %>");
                std::process::exit(2);
            };
            cmd_set(ch, pct);
        }
        "doctor" => cmd_doctor(),
        "uninstall-driver" => {
            driver::uninstall_service();
            println!("[+] our WinRing0 kernel services were stopped and removed (PawnIO is a system driver and is left alone)");
        }
        "gui" | "tray" => {
            let minimized = cmd == "tray";
            // Before anything can reach the hardware: on a laptop the fans
            // stay the EC's unless the user opted in.
            config::apply_laptop_lockout(&AppConfig::load().0);
            // leftover from a rename-based in-place update (the running build
            // renamed itself aside so a rebuild could replace the exe)
            if let Ok(p) = std::env::current_exe() {
                if let Some(d) = p.parent() {
                    let _ = std::fs::remove_file(d.join("fan-tune-running.exe"));
                }
            }
            hide_own_console();
            // GUI (esp. tray mode) has no visible console — send panics and
            // fatal errors to a log file next to the exe
            use std::io::Write;
            let log_file = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.join("fan-tune-gui.log")));
            if let Some(path) = log_file.clone() {
                std::panic::set_hook(Box::new(move |info| {
                    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
                        let _ = writeln!(f, "[{}] PANIC: {info}", chrono_now());
                    }
                }));
            }
            // `ui::run` owns the control threads from the moment the hardware
            // is open. If it unwinds, they keep running on their own threads
            // and keep the hardware lock until the process dies — so the only
            // clean hand-over is a successor started *before* that, exactly
            // like a normal exit.
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ui::run(minimized)));
            let res = match res {
                Ok(r) => r,
                Err(payload) => {
                    let msg = payload
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "unknown panic".into());
                    if let Some(path) = &log_file {
                        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                            let _ = writeln!(f, "[{}] PANIC unwound out of ui::run: {msg}", chrono_now());
                        }
                    }
                    // One retry of the GUI (a one-off panic should not cost
                    // the user their panel), then the headless daemon: a
                    // deterministic panic would otherwise loop tray → panic
                    // → tray, each round toggling who drives the fans.
                    let already_retried = std::env::var_os("FANTUNE_PANIC_RETRY").is_some();
                    let (mode, env): (&str, &[(&str, &str)]) = if already_retried {
                        ("daemon", &[])
                    } else {
                        ("tray", &[("FANTUNE_PANIC_RETRY", "1")])
                    };
                    let successor = ui::start_successor(mode, env);
                    if successor {
                        // the successor is waiting for the lock we still hold
                        std::thread::sleep(Duration::from_secs(8));
                        std::process::exit(0);
                    }
                    eprintln!("GUI panicked and no successor could be started: {msg}");
                    std::process::exit(101);
                }
            };
            if let Err(e) = &res {
                if let Some(path) = &log_file {
                    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                        let _ = writeln!(f, "[{}] FATAL: {e}", chrono_now());
                    }
                }
                eprintln!("GUI error: {e}");
            }
            if res.is_err() {
                std::process::exit(1);
            }
        }
        "daemon" => cmd_daemon(),
        // Raise the panel of an already-running tray/GUI instance. The running
        // instance consumes the sentinel on its own watcher thread and shows
        // the window from inside itself: that is the only path that works when
        // this process runs at a lower integrity level than the panel, because
        // UIPI blocks SetForegroundWindow across the boundary.
        "show" => {
            let path = ui::show_sentinel_path();
            if let Err(e) = std::fs::write(&path, b"show\n") {
                eprintln!("cannot write {}: {e}", path.display());
                std::process::exit(1);
            }
            println!("[+] asked the running fan-tune to show its panel ({})", path.display());
        }
        "install" => cmd_install_task(),
        "uninstall" => cmd_uninstall_task(),
        "help" => {
            print_help();
        }
        _ => {
            eprintln!("unknown command: {cmd}");
            print_help();
            std::process::exit(2);
        }
    }
}

fn print_help() {
    println!(
        "fan-tune — fan controller and hardware monitor\n\
         \x20                      (fan control: Nuvoton NCT6779D..6799D, NCT668x, ITE IT87xx)\n\
         \x20 read                 print all sensors\n\
         \x20 set <ch> <pct>       set fan channel duty %\n\
         \x20 doctor               print a diagnostic report (for bug reports)\n\
         \x20 uninstall-driver     remove our own WinRing0 kernel service\n\
         \x20 gui                  graphical interface — owns the fan hardware\n\
         \x20                      while open; stops a running daemon through\n\
         \x20                      fan-tune-daemon-stop.req before taking over\n\
         \x20                      and hands control back to a tray successor\n\
         \x20                      on exit (maintenance: fan-tune-gui-stop.req)\n\
         \x20 tray                 same as gui, but starts hidden (autostart)\n\
         \x20                      and is the GUI-exit successor\n\
         \x20 daemon               headless background control loop\n\
         \x20 install              register tray GUI as logon autostart task (admin)\n\
         \x20 uninstall            remove the scheduled task\n\
         \x20 show                 raise the panel of the running tray instance\n\
         \x20 help                 show this help"
    );
}

fn open_chip() -> Chip {
    // CLI paths honour the same backend preference as the GUI/daemon
    let pref = config::AppConfig::load().0.backend;
    let driver = driver::Driver::install_and_open(pref).expect("driver open failed (admin required)");
    eprintln!("[+] ring-0 driver loaded");
    let chip = Chip::detect(driver).expect("no supported SuperIO chip found");
    eprintln!("[+] {} @ 0x{:04X}", chip.chip_name(), chip.base_port());
    if chip.is_experimental() {
        eprintln!("[!] experimental chip support: not verified on real hardware");
    }
    chip
}

/// Hide the console window — but only when this process is its sole owner
/// (double-click / scheduled-task launch). If launched from an existing
/// terminal, leave that terminal alone. GUI/tray modes only.
fn hide_own_console() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleProcessList(pids: *mut u32, count: u32) -> u32;
        fn GetConsoleWindow() -> *mut core::ffi::c_void;
    }
    #[link(name = "user32")]
    extern "system" {
        fn ShowWindow(hwnd: *mut core::ffi::c_void, cmd: i32) -> i32;
    }
    unsafe {
        let mut pids = [0u32; 4];
        let n = GetConsoleProcessList(pids.as_mut_ptr(), 4);
        if n == 1 {
            let hwnd = GetConsoleWindow();
            if !hwnd.is_null() {
                ShowWindow(hwnd, 0); // SW_HIDE
            }
        }
    }
}

fn cmd_read() {
    let chip = open_chip();
    let r = chip.read_all(true);

    println!("\n=== fans ===");
    for (i, rpm) in r.fans_rpm.iter().enumerate() {
        let duty = r.controls_pct[i].unwrap_or(0.0);
        println!(
            "  Fan #{i:<2} {:>7} rpm   duty {duty:>5.1}%",
            rpm.map(|v| format!("{v:.0}")).unwrap_or_else(|| "n/a".into())
        );
    }
    println!("\n=== temps ===");
    for (name, t) in &r.temps {
        println!("  {name:<16} {t:>6.1} C");
    }
    println!("\n=== voltages ===");
    for (name, v) in &r.voltages {
        println!("  {name:<10} {v:>6.3} V");
    }
    println!("\n=== nvme ===");
    for (i, t) in nvme::read_smart_drives() {
        println!("  硬盘 {i}: {t:.1} C");
    }
}

fn cmd_set(channel: usize, pct: f32) {
    let cfg = AppConfig::load().0;
    config::apply_laptop_lockout(&cfg);
    if config::fan_control_locked() {
        eprintln!("fan control is locked on this machine (portable chassis, not opted in)");
        std::process::exit(1);
    }
    let chip = open_chip();
    println!("[+] setting Fan #{channel} -> {pct:.0}%");
    chip.set_duty_pct(channel, pct).expect("set failed");
    std::thread::sleep(std::time::Duration::from_secs(2));
    let r = chip.read_all(false);
    println!(
        "[verify] Fan #{channel}: duty={:?}% rpm={:?}",
        r.controls_pct[channel], r.fans_rpm[channel]
    );
}

// ---------- resilience helpers ----------

struct Log {
    path: std::path::PathBuf,
}

impl Log {
    fn new(path: &str) -> Log {
        Log { path: std::path::PathBuf::from(path) }
    }
    fn write(&self, level: &str, msg: &str) {
        // rotate at 512KB
        if let Ok(meta) = std::fs::metadata(&self.path) {
            if meta.len() > 512 * 1024 {
                let _ = std::fs::rename(&self.path, self.path.with_extension("log.old"));
            }
        }
        let line = format!(
            "[{}] {} {}\n",
            chrono_now(),
            level,
            msg
        );
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.path) {
            let _ = f.write_all(line.as_bytes());
        }
        eprint!("{line}");
    }
    fn info(&self, msg: &str) {
        self.write("INFO", msg);
    }
    fn err(&self, msg: &str) {
        self.write("ERR ", msg);
    }
}

fn chrono_now() -> String {
    let (days, tod) = local_time_parts();
    let (y, month, day) = civil_from_days(days);
    format!(
        "{y:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

/// Local time as `(days since 1970-01-01, seconds since local midnight)`.
/// The header clock and the log timestamps both come from here.
pub(crate) fn local_time_parts() -> (i64, i64) {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    // local time (the offset was hard-coded to CST/+8, which made the logs
    // wrong on any machine in another time zone)
    let secs = d.as_secs() as i64 + local_utc_offset_secs();
    (secs.div_euclid(86_400), secs.rem_euclid(86_400))
}

/// `(year, month, day)` for a day count since the epoch (Howard Hinnant's
/// civil-from-days).
pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { y + 1 } else { y }, month, day)
}

/// Seconds to add to UTC to get local time, from the system time-zone settings
/// (DST included). Deliberately NOT cached in a OnceLock: the offset changes
/// at DST transitions while the daemon runs for months, and `TIME_ZONE_ID_UNKNOWN`
/// (0) means the system could not determine whether DST applies, so we fall
/// back to standard bias rather than freezing a stale offset.
fn local_utc_offset_secs() -> i64 {
    #[repr(C)]
    struct TimeZoneInformation {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: [u16; 8],
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: [u16; 8],
        daylight_bias: i32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetTimeZoneInformation(tzi: *mut TimeZoneInformation) -> u32;
    }
    let mut tzi: TimeZoneInformation = unsafe { std::mem::zeroed() };
    let id = unsafe { GetTimeZoneInformation(&mut tzi) };
    if id == 0xFFFF_FFFF {
        return 0; // TIME_ZONE_ID_INVALID: fall back to UTC
    }
    // Bias reads "UTC = local + bias", and id 2 (TIME_ZONE_ID_DAYLIGHT)
    // means DST is in effect. id 0 (UNKNOWN) uses standard bias.
    let bias = if id == 2 {
        tzi.bias + tzi.daylight_bias
    } else {
        tzi.bias
    };
    -(bias as i64) * 60
}

/// A handover sentinel only asks *this* daemon to exit when it was written
/// after the daemon started (plus tolerance for filesystem timestamp
/// granularity) — the same rule the GUI applies to its own stop sentinel.
/// The takeover path only writes the file after confirming the daemon is
/// alive, so a live request is always newer than the daemon; anything older
/// is a leftover. Unreadable metadata counts as stale: the fallback for a
/// missed request is the GUI's force-kill, while a wrongly honoured stale
/// file leaves the fans with no controller at all.
const STOP_SENTINEL_SLACK: Duration = Duration::from_secs(2);

fn stop_sentinel_is_fresh(
    path: &std::path::Path,
    process_start: std::time::SystemTime,
) -> bool {
    match std::fs::metadata(path).and_then(|m| m.modified()) {
        Ok(mtime) => mtime > process_start + STOP_SENTINEL_SLACK,
        Err(_) => false,
    }
}

fn cmd_daemon() {
    let log = Log::new("fan-tune.log");
    // Freshness reference for the handover sentinel (checked every loop pass).
    let process_start = std::time::SystemTime::now();
    log.info(&format!("daemon starting, pid={}", std::process::id()));
    log.info(&format!("host: {}", smbios::read().summary()));
    // Do NOT delete the handover sentinel here: a GUI that has already written
    // `fan-tune-daemon-stop.req` and is waiting for us to exit would otherwise
    // lose its request and fall back to force-killing us. The loop below
    // removes the sentinel as soon as it acts on it.

    // ---- config (hot-reloaded on file change) ----
    let config_path = config::config_path();
    let mut cfg_mtime = std::fs::metadata(&config_path).and_then(|m| m.modified()).ok();
    let (mut cfg, cfg_warn) = AppConfig::load();
    if let Some(w) = cfg_warn {
        log.err(&w);
    }
    config::apply_laptop_lockout(&cfg);

    // ---- hardware access with retry (driver may not be ready yet at boot) ----
    let (nct, driver) = {
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            // The driver handle is kept beside the chip: the telemetry
            // pollers need it, and a clone is a cheap copy of the same handle.
            match driver::Driver::install_and_open(cfg.backend) {
                Ok(d) => match Chip::detect(d.clone()) {
                    Ok(n) => {
                        log.info(&format!("{} detected (attempt {attempt})", n.chip_name()));
                        if n.is_experimental() {
                            log.info("experimental chip support: not verified on real hardware");
                        }
                        // Startup self-heal: hand back the persisted BIOS
                        // originals (NCT and ITE alike) captured before the
                        // previous run switched a channel to software mode.
                        let healed = n.restore_pending();
                        if healed > 0 {
                            log.info(&format!("handed {healed} channel(s) back to the BIOS"));
                        }
                        break (n, d);
                    }
                    Err(e) => log.err(&format!("detect failed (attempt {attempt}): {e}")),
                },
                Err(e) => log.err(&format!("driver open failed (attempt {attempt}): {e}")),
            }
            {
                if attempt >= 30 {
                    log.err("giving up after 30 attempts");
                    std::process::exit(1);
                }
                std::thread::sleep(Duration::from_secs(3));
            }
        }
    };

    // ---- producers that do not need the chip: GPUs and drives ----
    // Polled on their own threads, each reading stamped with when it was
    // taken. The daemon needs temperature sources only, so no power poller.
    let tel_log = Log::new("fan-tune.log");
    // The daemon keeps its own handle for the CPU temperatures: the ITE SuperIO
    // family exposes no PECI mirror, so a config bound to `PECI_0 (CPU)` (the
    // default) has no chip-side source on those boards.
    let cpu_driver = driver.clone();
    let tel = telemetry::Telemetry::spawn(
        driver,
        false,
        Arc::new(move |m: &str| {
            if m.contains("panicked") {
                tel_log.err(m);
            } else {
                tel_log.info(m);
            }
        }),
    );

    let mut pass = ControlPass::new(cfg.channels.len());
    let logf = |msg: &str| log.info(msg);

    loop {
        // graceful handover: GUI takeover writes a sentinel; exit cleanly so
        // the driver stays in a healthy state (no forced-kill zombie risk).
        // Only a sentinel written for *this* run counts: a leftover from a GUI
        // that was force-killed between writing and cleaning up must not make
        // the next daemon quit — the fans would be left uncontrolled.
        let sentinel = driver::stop_sentinel_path();
        if sentinel.exists() {
            let fresh = stop_sentinel_is_fresh(&sentinel, process_start);
            let _ = std::fs::remove_file(&sentinel);
            if fresh {
                log.info("stop request received — exiting cleanly for GUI takeover");
                return;
            }
            log.info("ignoring a stale stop sentinel left by a previous run");
        }
        // one control pass; a panic here must not kill the daemon
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // temperatures only: the control loop needs nothing else, and this
            // skips most of the chip's register traffic every tick
            let temps = nct.read_temps();
            let cpu_temps = cpu::read_core_temps(&cpu_driver);
            let now = Instant::now();
            let snap = tel.snapshot();
            pass.run(
                &nct,
                &cfg,
                PassInput {
                    temps: &temps,
                    chip_age_ms: Some(now.elapsed().as_millis()),
                    cpu: &cpu_temps,
                    drives: &snap.drives,
                    gpus: &snap.gpus,
                    overlay: None,
                    pulse: None,
                    has_data: true,
                },
                now,
                &logf,
            );
        }));

        // config hot reload
        if let Ok(m) = std::fs::metadata(&config_path).and_then(|m| m.modified()) {
            if cfg_mtime.as_ref() != Some(&m) {
                cfg_mtime = Some(m);
                let (c, warn) = AppConfig::load();
                cfg = c;
                config::apply_laptop_lockout(&cfg);
                log.info("config reloaded (file changed)");
                if let Some(w) = warn {
                    log.err(&w);
                }
            }
        }

        std::thread::sleep(Duration::from_millis(cfg.interval_ms.max(500)));
    }
}
/// The current user's SID, straight from the access token. `whoami /user`
/// used to be parsed instead; its output is localized, the parse happened to
/// work on one Chinese Windows, and an empty result silently produced an
/// invalid task XML that `schtasks` then rejected.
fn current_user_sid() -> Option<String> {
    #[repr(C)]
    struct SidAndAttributes {
        sid: *mut core::ffi::c_void,
        attributes: u32,
    }
    #[repr(C)]
    struct TokenUser {
        user: SidAndAttributes,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
        fn LocalFree(handle: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: *mut core::ffi::c_void, access: u32, token: *mut *mut core::ffi::c_void) -> i32;
        fn GetTokenInformation(
            token: *mut core::ffi::c_void,
            class: u32,
            info: *mut core::ffi::c_void,
            len: u32,
            returned: *mut u32,
        ) -> i32;
        fn ConvertSidToStringSidW(sid: *mut core::ffi::c_void, text: *mut *mut u16) -> i32;
    }
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_USER_CLASS: u32 = 1;
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut needed = 0u32;
        GetTokenInformation(token, TOKEN_USER_CLASS, std::ptr::null_mut(), 0, &mut needed);
        if needed == 0 {
            CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(token, TOKEN_USER_CLASS, buf.as_mut_ptr().cast(), needed, &mut needed);
        CloseHandle(token);
        if ok == 0 {
            return None;
        }
        let user = &*(buf.as_ptr() as *const TokenUser);
        let mut text = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.user.sid, &mut text) == 0 || text.is_null() {
            return None;
        }
        let mut len = 0usize;
        while *text.add(len) != 0 {
            len += 1;
        }
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Some(sid)
    }
}

fn cmd_install_task() {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("cannot locate the executable: {e}");
            std::process::exit(1);
        }
    };
    let Some(workdir) = exe.parent().map(|p| p.to_path_buf()) else {
        eprintln!("the executable has no parent directory: {}", exe.display());
        std::process::exit(1);
    };
    let exe_str = exe.display().to_string();

    // XML task: at logon, highest privileges, restart on failure x3, no time limit
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers>
    <LogonTrigger><Enabled>true</Enabled></LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <RestartOnFailure><Interval>PT1M</Interval><Count>3</Count></RestartOnFailure>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe_str}</Command>
      <Arguments>tray</Arguments>
      <WorkingDirectory>{workdir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>"#,
        sid = match current_user_sid() {
            Some(s) => s,
            None => {
                eprintln!("cannot determine the current user's SID; the autostart task was not registered");
                std::process::exit(1);
            }
        },
        exe_str = xml_escape(&exe_str),
        workdir = xml_escape(&workdir.display().to_string()),
    );

    let xml_path = workdir.join("fan-tune-task.xml");
    let utf16 = wide_utf16(&xml);
    if std::fs::write(&xml_path, utf16).is_err() {
        eprintln!("cannot write task xml");
        std::process::exit(1);
    }

    // retire the legacy powershell daemon task if present
    let _ = std::process::Command::new("schtasks")
        .args(["/Delete", "/TN", "FanCurveDaemon", "/F"])
        .output();

    let out = std::process::Command::new("schtasks")
        .args(["/Create", "/TN", "FanTune", "/XML"])
        .arg(&xml_path)
        .args(["/F"])
        .output()
        .expect("schtasks");
    let o = String::from_utf8_lossy(&out.stdout).to_string();
    let e = String::from_utf8_lossy(&out.stderr).to_string();
    if !o.is_empty() {
        eprint!("{o}");
    }
    if !e.is_empty() {
        eprint!("{e}");
    }
    // The exit code, not the stderr text: "拒绝"/"ERROR:" only appears on some
    // localisations, while schtasks sets a non-zero code on every failure.
    let code = out.status.code().unwrap_or(1);
    if out.status.success() {
        eprintln!("[+] FanTune tray GUI registered (logon autostart, restart on failure)");
        eprintln!("[+] on exit it hands control to a background tray instance");
        // start it right away
        let run = std::process::Command::new("schtasks")
            .args(["/Run", "/TN", "FanTune"])
            .output()
            .expect("schtasks run");
        eprintln!("{}", String::from_utf8_lossy(&run.stdout).trim());
        if !run.status.success() {
            eprintln!("[!] schtasks /Run failed (exit code {})", run.status.code().unwrap_or(1));
            std::process::exit(run.status.code().unwrap_or(1));
        }
    } else {
        eprintln!("[!] schtasks /Create failed (exit code {code})");
        std::process::exit(code);
    }
}

fn cmd_uninstall_task() {
    let mut code = 0;
    for tn in ["FanTune", "FanCurveDaemon"] {
        let out = std::process::Command::new("schtasks")
            .args(["/Delete", "/TN", tn, "/F"])
            .output()
            .expect("schtasks");
        let o = String::from_utf8_lossy(&out.stdout).to_string();
        let e = String::from_utf8_lossy(&out.stderr).to_string();
        if !o.is_empty() {
            eprint!("{o}");
        }
        if !e.is_empty() {
            eprint!("{e}");
        }
        if !out.status.success() {
            // A task that was never registered is already uninstalled; schtasks
            // returns 1 with a localized "file not found" message for that case.
            let c = out.status.code().unwrap_or(1);
            let text = format!("{o}{e}");
            let missing = text.contains("0x80070002")
                || text.contains("找不到指定的文件")
                || text.contains("cannot find the file");
            if !missing {
                eprintln!("[!] schtasks /Delete {tn} failed (exit code {c})");
                if code == 0 {
                    code = c;
                }
            }
        }
    }
    std::process::exit(code);
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn wide_utf16(s: &str) -> Vec<u8> {
    let mut v: Vec<u8> = s.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
    v.splice(0..0, [0xFF, 0xFE]); // BOM
    v
}

// ---------- doctor ----------

fn opt(v: Option<String>) -> String {
    v.unwrap_or_else(|| "—".into())
}

fn opt_f(v: Option<f32>, digits: usize) -> String {
    opt(v.map(|x| format!("{x:.digits$}")))
}

/// Whether this process runs with an administrator token. The exe asks for
/// one in its manifest, so "no" here means the manifest is missing — which is
/// exactly what `doctor` exists to catch.
fn is_elevated() -> bool {
    #[repr(C)]
    struct TokenElevation {
        token_is_elevated: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: *mut core::ffi::c_void, access: u32, token: *mut *mut core::ffi::c_void) -> i32;
        fn GetTokenInformation(
            token: *mut core::ffi::c_void,
            class: u32,
            info: *mut core::ffi::c_void,
            len: u32,
            returned: *mut u32,
        ) -> i32;
    }
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_ELEVATION_CLASS: u32 = 20;
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation = TokenElevation { token_is_elevated: 0 };
        let mut returned = 0u32;
        let ok = GetTokenInformation(
            token,
            TOKEN_ELEVATION_CLASS,
            &mut elevation as *mut TokenElevation as *mut core::ffi::c_void,
            std::mem::size_of::<TokenElevation>() as u32,
            &mut returned,
        );
        CloseHandle(token);
        ok != 0 && elevation.token_is_elevated != 0
    }
}

/// Print what this machine looks like to fan-tune — the report to attach to
/// a bug report or a "please support my board" issue.
///
/// Everything a porting effort needs before touching a board: which chip
/// answered, what the ring-0 path is, who produces each temperature and power
/// reading, and whether the runtime files are where they should be. Read-only
/// apart from opening the driver the way the GUI does — it waits for the
/// hardware lock like any controller, so it should be run with the GUI
/// stopped. The output is English on purpose: it is meant to be pasted.
fn cmd_doctor() {
    // The report is meant to be pasted into issues, so keep every fragment
    // (config warnings, chip/driver notes) in English regardless of the UI
    // language setting.
    i18n::set_language(i18n::Lang::En);
    let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.to_path_buf()));
    println!("fan-tune {} — doctor", env!("CARGO_PKG_VERSION"));
    println!();

    let facts = smbios::read();
    println!("== machine ==");
    println!("  system   : {} {}  (board {} {})", facts.manufacturer, facts.product, facts.board_manufacturer, facts.board_product);
    println!("  bios     : {}  ({})", facts.bios_version, facts.bios_date);
    println!(
        "  chassis  : {:?}{}  ·  {} DIMM(s), {:.0} GB",
        facts.chassis,
        if facts.is_portable() { " (portable: fan control stays off unless allowed)" } else { "" },
        facts.dimm_count,
        facts.installed_ram_gb
    );
    println!("  elevated : {}", if is_elevated() { "yes" } else { "NO (the exe lost its requireAdministrator manifest)" });
    println!("  cpu      : {}", power::CpuPowerSampler::new().cpu_name());

    let (cfg, warn) = AppConfig::load();
    config::apply_laptop_lockout(&cfg);
    println!();
    println!("== configuration ==");
    println!("  file     : {}", config::config_path().display());
    if let Some(w) = warn {
        println!("  warning  : {}", w.lines().next().unwrap_or(""));
    }
    println!("  backend  : {:?}  ·  profile {:?}  ·  interval {} ms", cfg.backend, cfg.profile, cfg.interval_ms);
    if config::fan_control_locked() {
        println!("  fan write: LOCKED (portable machine, not opted in)");
    }
    for (i, c) in cfg.channels.iter().enumerate() {
        let sources = if c.sources.is_empty() { c.source.clone() } else { c.sources.join(" + ") };
        println!(
            "  ch {i}     : {}  ·  {}  ·  {:?}  ·  {}{}",
            c.name,
            if c.enabled { "enabled" } else { "disabled" },
            c.mode,
            sources,
            if c.protected { "  ·  protected" } else { "" }
        );
    }

    println!();
    println!("== ring-0 ==");
    println!("  PawnIO   : {}", if driver::pawnio_available() { "installed" } else { "not found" });
    if let Some(h) = driver::environment_hint() {
        for line in h.lines().filter(|l| !l.trim().is_empty()) {
            println!("  note     : {line}");
        }
    }
    for f in ["LpcIO.bin", "IntelMSR.bin", "AMDFamily17.bin", "WinRing0x64.sys"] {
        let state = match &exe_dir {
            Some(d) if d.join(f).exists() => "present".to_string(),
            Some(d) => format!("MISSING (looked next to the exe: {})", d.display()),
            None => "cannot locate the exe".to_string(),
        };
        println!("  asset    : {f:<16} {state}");
    }

    println!();
    println!("== gpus ==");
    let mut gpu_reader = gpu::GpuReader::new();
    println!("  source   : {:?}", gpu_reader.source());
    let gpus = gpu_reader.poll();
    if gpus.is_empty() {
        println!("  (none detected)");
    }
    for g in &gpus {
        println!(
            "  gpu {}    : {}  [{:?}]  {} °C  ·  {} W (limit {} W)  ·  util {} %  ·  fan {} %  ·  vram {}/{} MB",
            g.index,
            g.name,
            g.vendor,
            opt_f(g.temp_c, 0),
            opt_f(g.power_w, 1),
            opt_f(g.power_limit_w, 0),
            opt_f(g.util_pct, 0),
            opt_f(g.fan_pct, 0),
            opt(g.vram_used_mb.map(|v| format!("{v:.0}"))),
            opt(g.vram_total_mb.map(|v| format!("{v:.0}")))
        );
    }

    println!();
    println!("== drives ==");
    let mut storage = nvme::StorageReader::new();
    let drives = storage.poll();
    println!("  source   : {}", storage.summary());
    if drives.is_empty() {
        println!("  (none detected)");
    }
    for d in &drives {
        println!(
            "  drive {}  : {}  (S/N …{}, {})  ·  {} °C via {:?}  ·  rated ≤ {}",
            d.index,
            d.model,
            d.serial_masked,
            d.bus,
            opt_f(d.temp_c, 0),
            d.temp_source,
            opt(d.rated_max_power_w.map(|v| format!("{v:.1} W")))
        );
    }

    println!();
    println!("== super i/o ==");
    let driver = match driver::Driver::install_and_open(cfg.backend) {
        Ok(d) => d,
        Err(e) => {
            println!("  driver   : FAILED — {e}");
            println!("  (stop the running fan-tune instance so doctor can probe the hardware)");
            return;
        }
    };
    let nct = match Chip::detect(driver.clone()) {
        Ok(n) => n,
        Err(e) => {
            println!("  chip     : not detected — {e}");
            return;
        }
    };
    println!("  chip     : {}  ·  {} fan channel(s)  ·  port 0x{:04X}", nct.chip_name(), nct.fan_count(), nct.base_port());
    println!(
        "  support  : {}",
        if nct.is_experimental() {
            "experimental (not verified on real hardware)"
        } else {
            "verified on real hardware"
        }
    );
    let r = nct.read_all(true);
    for i in 0..nct.fan_count() {
        println!(
            "  fan {i}    : {:>6} rpm  ·  {:>3} %",
            opt(r.fans_rpm.get(i).copied().flatten().map(|v| format!("{v:.0}"))),
            opt_f(r.controls_pct.get(i).copied().flatten(), 0)
        );
    }
    for (name, t) in &r.temps {
        println!("  temp     : {name:<24} {t:.1} °C");
    }
    for (name, v) in &r.voltages {
        println!("  volt     : {name:<10} {v:.3} V");
    }

    // Two samples a second apart: the energy counters are differenced.
    let mut sampler = power::CpuPowerSampler::new();
    sampler.sample(&driver, Instant::now());
    std::thread::sleep(Duration::from_millis(1100));
    let p = sampler.sample(&driver, Instant::now());
    println!(
        "  cpu power: package {} W  ·  cores {} W  ·  dram {} W  ·  tdp {} W  ·  pl1 {} W  ·  pl2 {} W  ({:?})",
        opt_f(p.package_w, 1),
        opt_f(p.cores_w, 1),
        opt_f(p.dram_w, 1),
        opt_f(p.tdp_w, 0),
        opt_f(p.pl1_w, 0),
        opt_f(p.pl2_w, 0),
        p.source
    );
    let cores = cpu::read_core_temps(&driver);
    println!("  cpu temps: {}", if cores.is_empty() { "none".to_string() } else {
        cores.iter().map(|(n, t)| format!("{n} {t:.0}")).collect::<Vec<_>>().join(", ")
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A handover sentinel only stops the daemon when it was written after
    /// the daemon started. The old code exited on `sentinel.exists()` alone,
    /// so a leftover from a force-killed GUI made the next daemon quit on its
    /// first loop pass — with nobody left controlling the fans.
    #[test]
    fn stop_sentinel_freshness_follows_process_start() {
        let dir = std::env::temp_dir().join("fan-tune-sentinel-test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("fan-tune-daemon-stop.req");
        std::fs::write(&path, b"stop").expect("sentinel writable");

        let now = std::time::SystemTime::now();
        // written just now: a live request for a daemon that started 10 s ago
        assert!(stop_sentinel_is_fresh(&path, now - Duration::from_secs(10)));
        // …but predating the process, it is a leftover, not a request
        assert!(!stop_sentinel_is_fresh(&path, now + Duration::from_secs(10)));

        let _ = std::fs::remove_file(&path);
    }
}
