//! UI language selection and the zh → en string table.
//!
//! Every user-facing string in the GUI is written in Chinese at its call site
//! (that is the source language and the default) and wrapped in [`tr`] or
//! [`trf`]. In `Lang::Zh` the key is returned untouched, so the Chinese UI is
//! byte-for-byte what it always was; in `Lang::En` the lookup table at the
//! bottom of this file supplies the English text. Keeping the Chinese as the
//! key means a missing translation degrades to the original instead of an
//! empty label or a panic.
//!
//! The state is process-wide (one `AtomicU8`): the GUI switches it from the
//! settings panel and the next repaint reads it for every label. The library
//! owns this module because `rgb-tool` (a second binary without the GUI's
//! manifest) needs the same table.

use std::fmt::Display;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
}

const LANG_ZH: u8 = 0;
const LANG_EN: u8 = 1;

static LANGUAGE: AtomicU8 = AtomicU8::new(LANG_ZH);

/// The active UI language. Defaults to Chinese so headless callers, tests and
/// the first frames before settings are loaded keep the baseline behaviour.
pub fn language() -> Lang {
    match LANGUAGE.load(Ordering::Relaxed) {
        LANG_EN => Lang::En,
        _ => Lang::Zh,
    }
}

/// Set the process-wide UI language.
pub fn set_language(lang: Lang) {
    LANGUAGE.store(
        match lang {
            Lang::Zh => LANG_ZH,
            Lang::En => LANG_EN,
        },
        Ordering::Relaxed,
    );
}

/// Map a Windows `LANGID` (the low 10 bits are the primary language id) to a
/// UI language. Chinese variants (zh-CN 0x0804, zh-TW 0x0404, zh-HK 0x0C04)
/// share primary language id 0x04; everything else falls back to English.
pub fn from_langid(langid: u16) -> Lang {
    if langid & 0x3FF == 0x04 {
        Lang::Zh
    } else {
        Lang::En
    }
}

/// The system's UI language (`GetUserDefaultUILanguage`). Defaults to English
/// when the call cannot answer; non-Windows builds have no Win32 UI language.
pub fn detect_system_language() -> Lang {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetUserDefaultUILanguage() -> u16;
        }
        from_langid(unsafe { GetUserDefaultUILanguage() })
    }
    #[cfg(not(windows))]
    {
        Lang::En
    }
}

/// Resolve a config `language` value: `"zh"` / `"en"` force one, anything else
/// (including the default empty string) follows the system UI language.
pub fn lang_for_code(code: &str) -> Lang {
    match code {
        "zh" => Lang::Zh,
        "en" => Lang::En,
        _ => detect_system_language(),
    }
}

/// Translate a key: Chinese returns the key verbatim, English looks it up in
/// [`EN`] and falls back to the key when a translation is missing.
pub fn tr(key: &'static str) -> &'static str {
    if language() == Lang::Zh {
        return key;
    }
    for (k, v) in EN {
        if *k == key {
            return v;
        }
    }
    key
}

/// Translate a template and substitute `args` into its `{}` placeholders in
/// order. The placeholder count is the number in the key; the translated
/// template carries the same count (enforced by the table tests).
pub fn trf(key: &'static str, args: &[&dyn Display]) -> String {
    let template = tr(key);
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    let mut next = 0usize;
    while let Some(pos) = rest.find("{}") {
        out.push_str(&rest[..pos]);
        match args.get(next) {
            Some(arg) => out.push_str(&arg.to_string()),
            None => out.push_str("{}"),
        }
        next += 1;
        rest = &rest[pos + 2..];
    }
    out.push_str(rest);
    out
}

/// Translation table: key = the Chinese source string (with `{}` placeholders
/// where [`trf`] substitutes), value = English. Sectioned by module. Keys must
/// be unique; values non-empty, different from the key, and with the same
/// number of `{}` placeholders as the key.
static EN: &[(&str, &str)] = &[
    ("\n\n可能的原因：\n{}", "\n\nPossible causes:\n{}"),
    ("\n\n还可能是因为：\n{}", "\n\nIt may also be:\n{}"),
    ("        {} ms / 次（最慢 {} ms）→ 单通道 {} Hz 上限", "        {} ms / write (slowest {} ms) → {} Hz single-channel ceiling"),
    ("        静态/慢变效果只在颜色变化时才写，所以稳态是 0 次/秒；\n        两条链 5 Hz 全变色约 {}% 单核，20 Hz 约 {}%", "        Static/slow effects only write when colours change, so steady state is 0 writes/s;\n        both chains changing at 5 Hz cost about {}% of one core, 20 Hz about {}%"),
    ("  --force 忽略「主程序正在运行」的提示", "  --force ignore the \"main app is running\" warning"),
    (" · 读不到:{}", " · missing:{}"),
    ("0 = 不限", "0 = unlimited"),
    ("0 = 关闭", "0 = off"),
    ("0x2E/0x4E 上都没有找到支持的 Nuvoton 芯片。读到的 id/rev：{}", "No supported Nuvoton chip found on 0x2E/0x4E. IDs/revisions seen: {}"),
    ("CPU {}°C 过热", "CPU {}°C overheating"),
    ("exe 旁的 PawnIO_setup.exe 的 SHA-256（{}）与已知安装器不符，已拒绝以管理员身份运行来路不明的安装器——请从 pawnio.eu 手动安装。", "The PawnIO_setup.exe next to the exe has SHA-256 ({}) which does not match the known installer — refusing to run an unverified installer as admin. Install PawnIO manually from pawnio.eu."),
    ("包内的 PawnIO_setup.exe 无法启动（{}）——请从 pawnio.eu 手动安装。", "The bundled PawnIO_setup.exe could not be started ({}) — install PawnIO manually from pawnio.eu."),
    ("PawnIO 已用包内安装器装好，但需要重启一次才能加载驱动（退出码 3010）。", "PawnIO was installed with the bundled installer, but one reboot is needed before the driver can load (exit code 3010)."),
    ("包内 PawnIO_setup.exe -install -silent 安装失败（退出码 {}）——请从 pawnio.eu 手动安装，或用 `sc query PawnIO` 查看详情。", "The bundled PawnIO_setup.exe -install -silent failed (exit code {}) — install PawnIO manually from pawnio.eu, or inspect it with `sc query PawnIO`."),
    ("CPU 内存域", "CPU DRAM"),
    ("CPU 功耗", "CPU power"),
    ("CPU 封装", "CPU package"),
    ("CPU 封装 + 显卡整卡功耗，只累加实际读到的项", "CPU package + whole-card GPU power; only actually read values are summed"),
    ("CPU 核心", "CPU cores"),
    ("CPU 温度", "CPU temperature"),
    ("CPU {}–{}°", "CPU {}–{}°C"),
    ("CPU 负载", "CPU load"),
    ("CreateFile 失败（Win32 {}）", "CreateFile failed (Win32 {})"),
    ("EMA 平滑", "EMA smoothing"),
    ("FAN-TUNE · 风扇调校台 · SELF-TEST", "FAN-TUNE · FAN TUNING CONSOLE · SELF-TEST"),
    ("GPU 功耗", "GPU power"),
    ("GPU 风扇", "GPU fan"),
    ("POWER · 实测", "POWER · MEASURED"),
    ("RING0 后端 ·················· {}", "RING0 BACKEND ·················· {}"),
    ("WinUsb_Initialize 失败（Win32 {}）——句柄必须带 FILE_FLAG_OVERLAPPED，且该接口要由 WinUSB 驱动接管", "WinUsb_Initialize failed (Win32 {}) — the handle needs FILE_FLAG_OVERLAPPED and the interface must be bound to the WinUSB driver"),
    ("[apply] 写入了 {} 个输出", "[apply] wrote {} output(s)"),
    ("[bench] 每次「输出有变化」的写入（{} 灯珠），{} 次平均：", "[bench] each changed-output write ({} LEDs), average over {} runs:"),
    ("[blocks] {} 每 {} 颗一段，颜色 {}，已写入（读回前 4 颗 {}）", "[blocks] {} blocks of {} LEDs in {}, written (first 4 read back {})"),
    ("[done] 走完了：如果光点走到某颗就不再前进，那颗就是链条的末尾", "[done] walk finished: if the lit LED stops advancing, that LED is the end of the chain"),
    ("[err] --ch 只能是 1 或 2", "[err] --ch must be 1 or 2"),
    ("[err] --frames 至少为 1", "[err] --frames must be at least 1"),
    ("[err] {} 已存在——要重建（会丢掉现有校准）请加 --force", "[err] {} already exists — rebuild (loses current calibration) with --force"),
    ("[err] {} 需要一个数值，得到的是 {}", "[err] {} expects a number, got {}"),
    ("[err] {} 需要一个 RRGGBB 颜色，得到的是 {}", "[err] {} expects an RRGGBB colour, got {}"),
    ("[err] --colors 需要一个 RRGGBB 颜色，得到的是 {}", "[err] --colors expects an RRGGBB colour, got {}"),
    ("[err] --duty 需要 通道:占空（如 0:45），得到的是 {}", "[err] --duty expects channel:duty (e.g. 0:45), got {}"),
    ("[err] 写入 {} 失败（Win32 {}）", "[err] write to {} failed (Win32 {})"),
    ("[err] 写入失败（Win32 {}）", "[err] write failed (Win32 {})"),
    ("[err] 未知模式 {}（试试 help）", "[err] unknown mode {} (try help)"),
    ("[err] 没有灯光配置（{}）。先跑 `rgb-tool init` 建立。", "[err] no light profile ({}). Run `rgb-tool init` first."),
    ("[err] 灯珠范围越界：{} 只有 {} 颗（--from {} --count {}）", "[err] LED range out of bounds: {} has only {} LEDs (--from {} --count {})"),
    ("[err] 至少给一个 --ch1/--ch2/--twelvev RRGGBB", "[err] give at least one of --ch1/--ch2/--twelvev RRGGBB"),
    ("[err] 还灯失败（Win32 {}）", "[err] hand-back failed (Win32 {})"),
    ("[hint] 另一条链保持原样；要清空另一条链用 set --chX 000000", "[hint] the other chain is untouched; clear it with set --chX 000000"),
    ("[init] 两条 ARGB 链先按「未校准」处理：CH1 绿 / CH2 蓝；\n       确认哪组灯在哪条链上、每链多少灯珠之后，再改成分段+形状+相位，才能上温度类效果", "[init] both ARGB chains start uncalibrated: CH1 green / CH2 blue;\n       after confirming which lights are on which chain and how many LEDs each has, edit segments+shape+phase before using temperature effects"),
    ("[init] 写入 {}", "[init] wrote {}"),
    ("[leds] {} ({} 灯珠) {} 段: {}", "[leds] {} ({} LEDs) {} run(s): {}"),
    ("[leds] {} {} 段: {}", "[leds] {} {} run(s): {}"),
    ("[none] {} 不存在（这台机器还没设置过灯光）", "[none] {} does not exist (lights have not been set up on this machine)"),
    ("[release] 已把灯还回主板（先写全黑帧，再试模式寄存器写 0）；若灯没变化，重启一次即可", "[release] lights handed back to the board (black frame first, then mode register write 0); if nothing changes, reboot once"),
    ("[set] {} <- #{}（{} 灯珠）读回 {}", "[set] {} <- #{} ({} LEDs) read back {}"),
    ("[sweep] {} 帧，最慢一帧 {} ms", "[sweep] {} frames, slowest frame {} ms"),
    ("[sweep] {} 秒 @ {} fps —— 盯着灯看是否顺滑", "[sweep] {} s @ {} fps — watch the lights for smoothness"),
    ("[walk] {}：灯珠 {}..{}，每颗 {}ms，颜色 #{}", "[walk] {}: LEDs {}..{}, {} ms each, colour #{}"),
    ("[warn] 主程序正在运行且灯效已启用：这次写入可能被它的下一次渲染覆盖。\n       要校准请先在面板里点「让给校准」（放开句柄），或用 --force 忽略这条提示。", "[warn] the main app is running with lights enabled: this write may be overwritten by its next render.\n       To calibrate, tick \"Yield to calibration\" in the panel (releases the handle) or pass --force."),
    ("[warn] 主程序正在运行：如果它的灯效已启用，这次写入可能被下一次渲染覆盖。\n       要校准请先在面板里点「让给校准」（放开句柄），或用 --force 忽略这条提示。", "[warn] the main app is running: if its lights are enabled, this write may be overwritten by the next render.\n       To calibrate, tick \"Yield to calibration\" in the panel (releases the handle) or pass --force."),
    ("enabled = false:程序完全不碰这个通道(曲线、手动、一键全速/静音、安全兜底都不写),风扇只由 BIOS 控制。要交给我们管,把它改成 true(改完点保存)。", "enabled = false: the program does not touch this channel at all (curves, manual, full/quiet overrides and safe fallback never write it); the BIOS alone controls the fan. Set it to true and save to hand it over."),
    ("exe 旁边缺 AMDFamily17.bin：风扇控制不受影响，但读不到 CPU 温度。用 tools/fetch-driver-assets.ps1 补齐它。", "AMDFamily17.bin is missing next to the exe: fan control still works, but CPU temperature cannot be read. Fetch it with tools/fetch-driver-assets.ps1."),
    ("fan-tune · 风扇调校", "fan-tune · Fan Tuning"),
    ("fan-tune · 风扇调校 · 点击显示面板", "fan-tune · Fan Tuning · click to show panel"),
    ("fan-tune 已在后台运行（正在启动中，稍后托盘图标会出现）。", "fan-tune is already running in the background (starting up; the tray icon will appear shortly)."),
    ("{} · {} 通道", "{} · {} channels"),
    ("{} · {} 通道 · 端口 0x{}", "{} · {} channels · port 0x{}"),
    ("{} 不是 ARGB 控制器（缺少 {}）", "{} is not an ARGB controller (missing {})"),
    ("{} 不是 ARGB 控制器（路径里没有 PID）", "{} is not an ARGB controller (no PID in path)"),
    ("{} 不是已知 ARGB 控制器（{} 之一才行，实际 PID_{}）", "{} is not a known ARGB controller (expected one of {}, got PID_{})"),
    ("{} 写入失败（Win32 {}）", "{} write failed (Win32 {})"),
    ("{} 写入失败：{}", "{} write failed: {}"),
    ("{} 已恢复 BIOS 自动", "{} restored to BIOS auto"),
    ("{} 悬空", "{} floating"),
    ("{} 本会话未接管过", "{} was never taken over this session"),
    ("{} 通道 ARMED", "{} channel(s) ARMED"),
    ("{}:满速 3 秒 —— 注意听/看是哪一个", "{}: full speed for 3 s — listen/look to identify it"),
    ("{}（估）", "{} (est.)"),
    ("{}（保存失败：{}）", "{} (save failed: {})"),
    ("{}（系统/随程序 fonts/ 字体）", "{} (system / bundled fonts/ font)"),
    ("{}：未启用（交给 BIOS），不写入", "{}: disabled (left to BIOS), not written"),
    ("{}：温度源无读数", "{}: temperature source has no reading"),
    ("{}：预算 {}°C，由控制循环调节（下个周期生效）", "{}: budget {}°C, regulated by the control loop (takes effect next tick)"),
    ("「内核隔离 / 内存完整性（HVCI）」开着：Windows 会拒绝加载 WinRing0x64.sys。\n关掉它（Windows 安全中心 → 设备安全性 → 内核隔离 → 内存完整性）再重启。", "Core isolation / Memory integrity (HVCI) is on: Windows will refuse to load WinRing0x64.sys.\nTurn it off (Windows Security → Device security → Core isolation → Memory integrity) and reboot."),
    ("「智能应用控制」处于开启（强制）状态：Windows 会拦截像 WinRing0x64.sys 这样的驱动。\n关闭它（Windows 安全中心 → 应用和浏览器控制 → 智能应用控制设置）。「评估」模式只记录不拦截，不会导致加载失败。", "Smart App Control is enabled (enforced): Windows blocks drivers like WinRing0x64.sys.\nTurn it off (Windows Security → App & browser control → Smart App Control settings). Evaluation mode only logs and does not block loading."),
    ("一致 ✓", "match ✓"),
    ("不一致 {}", "mismatch {}"),
    ("不支持", "Unsupported"),
    ("中文", "Chinese"),
    ("中文回退", "CJK fallback"),
    ("中文字体", "CJK font"),
    ("主板", "Motherboard"),
    ("主配置文件缺失\n\n已改用上一版备份：{}\n请尽快保存一次配置以重建主文件", "Main config file is missing\n\nUsing the previous backup: {}\nSave the configuration soon to rebuild the main file"),
    ("主配置文件缺失，且备份 {} 也无法使用（{}）\n\n本次使用默认配置；退出时会用它覆盖主文件，如需找回旧曲线请先备份该文件", "Main config file is missing and the backup {} is also unusable ({})\n\nUsing defaults; exiting will overwrite the main file — back it up first if you need to recover old curves"),
    ("交给本程序", "Hand to this app"),
    ("亮度", "Brightness"),
    ("仍然启用（风险自负）", "Enable anyway (at your own risk)"),
    ("传感器 {}", "Sensors {}"),
    ("估算值 · 仅供参考", "Estimates · for reference only"),
    ("低占空", "Low duty"),
    ("余量 {}%", "Remaining {}%"),
    ("保存配置", "Save config"),
    ("保护", "Protect"),
    ("全局", "Global"),
    ("全速", "Full speed"),
    ("全速散热 (100%)", "Full cooling (100%)"),
    ("全速散热：所有通道 100%", "Full cooling: all channels 100%"),
    ("内存", "RAM"),
    ("内存占用", "RAM usage"),
    ("写入 {} 失败：{}", "Write to {} failed: {}"),
    ("写入 {} 次", "{} write(s)"),
    ("写入失败", "Write failed"),
    ("写入连续失败，已停止重试", "Repeated write failures — retries stopped"),
    ("冻结风扇图标旋转、取消切换视图时的扫描转场(数字照常刷新)", "Freezes fan icon rotation and the view-switch scan transition (numbers still refresh)"),
    ("凉色", "Cold colour"),
    ("减少动效", "Reduce motion"),
    ("刷新", "Refresh"),
    ("功 {}–{}W", "PWR {}–{}W"),
    ("功耗", "Power"),
    ("功耗显示", "Power display"),
    ("动效只在窗口可见且前台时才跑;托盘/后台时整机降到 1fps", "Animations run only while the window is visible and focused; in the tray/background the whole app drops to 1 fps"),
    ("助推", "Spin-up"),
    ("勾上 = 一键全速/静音、以及温度源失效兜底都不会碰它,只有它自己的模式/曲线会写它。给水泵这类不能随便降速的部件用。", "Checked = one-click full/quiet overrides and the dead-source fallback leave it alone; only its own mode/curve writes it. For pumps and other parts that must not be slowed casually."),
    ("勾上 = 按下面的模式/曲线控制它,保存后立即生效。取消勾选 = 程序完全不写这个通道(泵、或不想动的东西),交给 BIOS。", "Checked = control it with the mode/curve below. Unchecked = this app never writes this channel (pumps, things you do not want touched); left to the BIOS."),
    ("区间", "Range"),
    ("升 {}%/s", "Up {}%/s"),
    ("升速限制", "Ramp-up limit"),
    ("单一来源:{}", "Single source: {}"),
    ("单击选中 • 双击改名", "Click to select • double-click to rename"),
    ("占空比", "Duty"),
    ("历史", "History"),
    ("双击添加 · 拖动调整 · 右键删除", "Double-click to add · drag to adjust · right-click to delete"),
    ("反向", "Reverse"),
    ("取平均", "Average"),
    ("取最大", "Maximum"),
    ("取消 = 退出时把灯交回主板自己的灯效", "Unchecked = hand the lights back to the board effect on exit"),
    ("取消勾选 = 程序不再写灯(灯保持当前颜色)。校准、或换别的灯控软件时先取消", "Unchecked = the app stops writing lights (they keep the current colour). Uncheck before calibration or switching to other lighting software."),
    ("取消挂起并重新打开控制器接管灯光", "Resume and reopen the controller to take the lights back"),
    ("取消让出失败：{}", "Cancel yield failed: {}"),
    ("已取消让出（挂起中，点「恢复灯效」重新接管）", "Yield cancelled (suspended — click \"Resume lights\" to take back)"),
    ("只影响会动的效果；温度类效果只在颜色变化时才写，稳态零流量", "Affects animated effects only; temperature effects write only when the colour changes — zero traffic at steady state"),
    ("含已测 CPU/显卡与其余部件估算（power::estimate_platform）", "Includes measured CPU/GPU plus estimates for the remaining parts (power::estimate_platform)"),
    ("含电源损耗估算（按 80Plus Gold 约 90% 效率折算）", "Includes PSU loss estimate (80Plus Gold, about 90% efficiency)"),
    ("启动助推(从静止启动时短暂 100%)", "Spin-up kick (briefly 100% when starting from standstill)"),
    ("告警", "Alert"),
    ("在你把某条通道设为「交给本程序」（并从「自动」改成曲线/手动）之前，程序不会写任何风扇寄存器。", "No fan register is written until you hand a channel to this app (and switch it from Auto to Curve/Manual)."),
    ("在左栏 POWER 块显示估算的内存/硬盘/主板/风扇功耗与整机估算；实测 CPU/GPU 始终显示", "Show estimated RAM/drive/board/fan power and whole-system estimate in the left POWER block; measured CPU/GPU always show"),
    ("在线", "online"),
    ("墙插（估）", "Wall (est.)"),
    ("多源×{}", "Multi×{}"),
    ("多源合成", "Combine sources"),
    ("实测合计", "Measured total"),
    ("实际 {}% · 当前无目标 · 细线 = 近 96 秒轨迹", "Actual {}% · no target · thin line = last 96 s trace"),
    ("实际 {}% · 目标 {}% · 细线 = 近 96 秒轨迹", "Actual {}% · target {}% · thin line = last 96 s trace"),
    ("导光条", "Light guide"),
    ("已交还给系统(主板灯效)", "Handed back to system (board effect)"),
    ("已允许在便携设备上控制风扇（风险自负）", "Fan control enabled on a portable device (at your own risk)"),
    ("已写入 {} → {}%", "Wrote {} → {}%"),
    ("已切回标准模式", "Switched back to Standard mode"),
    ("已取消全速，恢复常规控制", "Full speed cancelled — normal control restored"),
    ("已取消静音，恢复常规控制", "Quiet mode cancelled — normal control restored"),
    ("已恢复 {} 个通道的 BIOS 自动控制", "Restored {} channel(s) to BIOS automatic control"),
    ("已恢复灯效并重新接管控制器", "Lights resumed and controller taken back"),
    ("已把灯交回主板（可点「恢复灯效」重新接管）", "Lights handed back to the board (click \"Resume lights\" to take them back)"),
    ("已接管 · {} 段", "Taken over · {} segment(s)"),
    ("已显示估算功耗", "Power estimates shown"),
    ("已清除 {} 的别名", "Cleared alias for {}"),
    ("已清除连续失败状态，下一拍重试", "Failure state cleared — will retry next tick"),
    ("已让给校准,rgb-tool 现在可以用", "Yielded to calibration — rgb-tool can use the controller now"),
    ("已重新接管灯光控制器", "Light controller taken back"),
    ("已隐藏估算功耗", "Power estimates hidden"),
    ("平滑 {}%", "Smooth {}%"),
    ("应用", "Apply"),
    ("底色", "Base colour"),
    ("开始使用", "Getting started"),
    ("开始使用提示已关闭", "Getting-started notice dismissed"),
    ("当前 {}% · 放大所有文字与间距,改完立即生效", "Current {}% · scales all text and spacing; applies immediately"),
    ("当前配置没有可用通道", "No available channels in the current config"),
    ("形状", "Shape"),
    ("恢复 BIOS", "Restore BIOS"),
    ("恢复灯效", "Resume lights"),
    ("恢复灯效失败：{}", "Resume lights failed: {}"),
    ("所有通道交回主板，不再写入", "Hand every channel back to the board; no more writes"),
    ("手动", "Manual"),
    ("打不开 ARGB 控制器：拒绝访问（Win32 {}）", "Cannot open ARGB controller: access denied (Win32 {})"),
    ("把灯交回主板自己的灯效(重启一次也能达到同样效果)", "Hand lights back to the board effect (a reboot does the same)"),
    ("拉丁/数字", "Latin / digits"),
    ("排版", "Typography"),
    ("接管灯光", "Take over lights"),
    ("控制器不可用：{}", "Controller unavailable: {}"),
    ("控制器已让出(校准中)", "Controller yielded (calibrating)"),
    ("控制器已让给校准工具", "Controller yielded to the calibration tool"),
    ("控制档位 ···················· {}", "PROFILE ························· {}"),
    ("提示：主程序正握着灯光控制器——在面板里勾「让给校准」后重试", "Hint: the main app holds the light controller — tick \"Yield to calibration\" in the panel and retry"),
    ("收起", "Hide"),
    ("改名", "Rename"),
    ("放开控制器句柄,让 rgb-tool 校准(灯保持当前颜色);取消勾选重新接管", "Releases the controller handle so rgb-tool can calibrate (lights keep the current colour); uncheck to take it back"),
    ("整块同色", "Solid colour"),
    ("整机 DC（估）", "System DC (est.)"),
    ("无", "none"),
    ("无响应", "no response"),
    ("显卡", "GPU"),
    ("显卡 {}", "GPU {}"),
    ("显卡 {} 功耗", "GPU {} power"),
    ("显存 {}% · {} / {} MB", "VRAM {}% · {} / {} MB"),
    ("显存温度", "VRAM temp"),
    ("显示估算功耗", "Show power estimates"),
    ("显示面板", "Show panel"),
    ("曲线", "Curve"),
    ("曲线编辑", "Curve editor"),
    ("更早响应：曲线按“温度 +5°C”提前拉\n（偏移量 gaming_temp_offset 可在 fantune.json 调整）", "Earlier response: curves ramp as if temperature were +5°C\n(adjust gaming_temp_offset in fantune.json)"),
    ("替换 {} 失败：{}", "Replace {} failed: {}"),
    ("最大占空", "Max duty"),
    ("最热硬盘", "Hottest drive"),
    ("服务器", "Server"),
    ("服务器模式：缓跟随（限速+迟滞+平滑）", "Server mode: slow follow (rate limit + hysteresis + smoothing)"),
    ("未启用", "Not armed"),
    ("未启用·不写入", "Disabled · not written"),
    ("enabled = false:程序完全不碰这个通道(曲线、手动、一键全速/静音、安全兜底都不写),风扇只由 BIOS 控制。点一下即可启用(等同勾选「交给本程序」)。", "enabled = false: this app never touches the channel (no curve, manual duty, one-click override or safe-duty fallback); the fan is BIOS-controlled. Click to enable (same as ticking 'Hand to this app')."),
    ("{}：已交给本程序（把模式从自动改成曲线/手动后生效）", "{}: handed to this app (switch mode from Auto to Curve/Manual to take effect)"),
    ("未找到（可把字体放到 exe 旁 fonts/）", "Not found (put a font in fonts/ next to the exe)"),
    ("未接管", "Not taken over"),
    ("未接管：还没有 fantune-rgb.json（用 rgb-tool init 建立）", "Not taken over: no fantune-rgb.json yet (create one with rgb-tool init)"),
    ("未校准:灯珠数量 / 形状 / 相位还没实测(用 rgb-tool walk 或识别向导确认)。现在温度类效果会按 128 灯珠铺满整条链。", "Uncalibrated: LED count / shape / phase have not been measured (confirm with rgb-tool walk or the identify wizard). Temperature effects currently assume 128 LEDs across the whole chain."),
    ("未检测到", "Not detected"),
    ("未检测到 PECI 温度源", "No PECI temperature source detected"),
    ("未检测到支持的 SuperIO 芯片。\nNuvoton：{}\nITE：{}", "No supported SuperIO chip detected.\nNuvoton: {}\nITE: {}"),
    ("实验性芯片支持：未在真机验证", "Experimental chip support: not verified on real hardware"),
    ("未知路由 #{}", "Unknown route #{}"),
    ("本会话未接管过任何通道", "No channel was taken over this session"),
    ("本机无此通道", "No such channel on this machine"),
    ("材质", "Diffuser"),
    ("条状", "Strip"),
    ("柔光罩", "Diffused"),
    ("标准", "Standard"),
    ("校准", "Calibration"),
    ("检测到 {}（id 0x{} rev 0x{}），但本程序不能驱动它：\n{}", "Detected {} (id 0x{} rev 0x{}), but this program cannot drive it:\n{}"),
    ("检测到的芯片没有这么多风扇通道:这些通道的寄存器属于别的功能,程序不会写它们。", "The detected chip has fewer fan channels: these registers belong to other functions and will not be written."),
    ("模式：服务器（固定转速）", "Mode: Server (fixed speed)"),
    ("模式：标准", "Mode: Standard"),
    ("模式：游戏（增强散热）", "Mode: Gaming (extra cooling)"),
    ("每条通道按自己的曲线 / 手动 / 自动运行", "Each channel runs its own curve / manual / auto setting"),
    ("水位区间", "Level range"),
    ("水位色", "Level colour"),
    ("没找到 ARGB 控制器（VID_0CF2 / PID_7750）——设备不在或驱动没起来", "No ARGB controller found (VID_0CF2 / PID_7750) — device absent or driver not loaded"),
    ("没有可用的 PawnIO（驱动没装，或 exe 旁边缺 {}）。装上它（pawnio.eu，约 5 MB）可以让本程序彻底绕开 WinRing0：微软签名驱动 + 签名模块，不在易受攻击驱动名单里，也不会被 Defender 报 HackTool。", "No usable PawnIO (driver not installed, or {} missing next to the exe). Installing it (pawnio.eu, ~5 MB) lets this app bypass WinRing0 entirely: Microsoft-signed driver + signed modules, not on the vulnerable-driver list, and not flagged as HackTool by Defender."),
    ("清除连续失败状态，下一拍重新打开控制器并重试写入", "Clear the failure state; reopen the controller and retry writes next tick"),
    ("温度", "Temperature"),
    ("温度停在预算内,转速用刚好够的;低于预算的热是免费的(不吵)", "Holds the temperature inside the budget with just enough fan speed; heat below the budget is free (and quiet)"),
    ("温度源", "Temperature source"),
    ("温度源 ······················ NCT {} · NVME {} · GPU {}", "TEMP SOURCES ················· NCT {} · NVME {} · GPU {}"),
    ("温度源(多选;未选则沿用单一来源)", "Temperature sources (multi-select; empty uses the single source)"),
    ("温度源失效，连续失败计数尚未到切换安全占空的阈值", "Temperature source failed; consecutive failure count has not reached the safe-duty threshold yet"),
    ("温度源异常（计数中）", "Temperature source fault (counting)"),
    ("温度源连续失效，已进入安全占空兜底（控制循环持续写入该占空）", "Temperature source kept failing; safe-duty fallback active (control loop keeps writing that duty)"),
    ("游戏", "Gaming"),
    ("游戏模式：曲线按 +5°C 提前响应", "Gaming mode: curves respond 5°C earlier"),
    ("灯光主配置缺失，已改用备份 {}", "Light profile missing; using backup {}"),
    ("灯光配置解析失败（{}），已改用上一版备份 {}", "Light profile parse failed ({}); using previous backup {}"),
    ("灯光配置解析失败（{}），损坏文件保留为 {}，本次不动灯", "Light profile parse failed ({}); corrupt file kept as {}; lights left untouched"),
    ("灯已交还给系统（主板正在控制）", "Lights handed back to the system (board is in control)"),
    ("灯已交还给系统（挂起中）：先 resume() 才能重新接管", "Lights handed back to the system (suspended): call resume() before taking them back"),
    ("灯效", "Lights"),
    ("灯效配置保存失败：{}", "Light profile save failed: {}"),
    ("灯珠：起始 / 数量", "LEDs: start / count"),
    ("点这里切换要编辑的通道", "Click to switch the channel being edited"),
    ("热色", "Hot colour"),
    ("环形", "Ring"),
    ("用法: rgb-tool <init|read|profile|set|blocks|walk|sweep|bench|apply|release|help> [选项]", "Usage: rgb-tool <init|read|profile|set|blocks|walk|sweep|bench|apply|release|help> [options]"),
    ("电压 · {} 路", "Voltages · {} rails"),
    ("界面缩放", "UI zoom"),
    ("白点", "White point"),
    ("盘 {}–{}°", "DRV {}–{}°"),
    ("目标 {}%", "Target {}%"),
    ("目标 —", "Target —"),
    ("相位 ", "Phase "),
    ("知道了", "Got it"),
    ("硬件拒绝了占空写入——风扇当前未受本程序控制", "The hardware rejected the duty write — this fan is not under this app's control"),
    ("硬件灯珠编号里哪一个该当作位置 0(校准:把亮点转到 12 点)", "Which hardware LED index is position 0 (calibrate: move the lit point to 12 o'clock)"),
    ("硬盘", "Drive"),
    ("硬盘 {}", "Drive {}"),
    ("硬盘 {} {}°C 偏高", "Drive {} {}°C high"),
    ("硬盘 {} · {}", "Drive {} · {}"),
    ("空接口", "Empty header"),
    ("立即把当前设置写入风扇(控制循环每 2 秒也会自动写)", "Write the current setting to the fan now (the control loop also writes every 2 s)"),
    ("笔记本/便携设备：默认只监测不控速（风扇由主板 EC 控制，写错寄存器风险高）", "Laptop/portable device: monitor only by default (the board EC controls the fan; writing the wrong register is risky)"),
    ("等同于点击右上角 X：收起到托盘（任务栏不留图标；点右下角托盘图标回来），控制循环继续运行。要真正退出请用托盘菜单的“退出”", "Same as clicking X: hide to tray (no taskbar icon; click the tray icon to return); the control loop keeps running. To really quit use \"Quit\" in the tray menu."),
    ("算法设置 · {}{}", "Algorithm settings · {}{}"),
    ("算法设置 · 默认{}", "Algorithm settings · default{}"),
    ("系统", "System"),
    ("累计采样 ≥60 次、转速始终为 0,且读到过 ≥40% 占空——大概率未接风扇", "60+ samples, RPM always 0, and ≥40% duty observed — probably no fan connected"),
    ("纸感", "Paper grain"),
    ("给这个通道起个名字(双击名称也可以)", "Give this channel a name (double-click the name too)"),
    ("自动", "Auto"),
    ("自动（跟随系统）", "Auto (follow system)"),
    ("自动（首个可用后端）", "Auto (first available backend)"),
    ("自检完成 ····················· LIVE", "SELF-TEST COMPLETE ············· LIVE"),
    ("舞台的两层质感:极淡静态噪点 + 蓝图坐标纸网格。全部静态绘制,不影响性能", "Two-layer stage texture: faint static noise + blueprint grid. Fully static, no performance impact"),
    ("裸灯珠", "Bare LED"),
    ("覆盖：所有通道 100%·再点一次取消", "Override: all channels 100% · click again to cancel"),
    ("覆盖：所有通道 40%·再点一次取消", "Override: all channels 40% · click again to cancel"),
    ("解锁所有风扇写入。仅在确认本机 SuperIO 寄存器安全时使用", "Unlocks all fan writes. Use only when you know this machine's SuperIO registers are safe"),
    ("让给校准", "Yield to calibration"),
    ("让给校准失败：{}", "Yield to calibration failed: {}"),
    ("让这个通道满速转 3 秒,靠听/看确认它到底是哪个风扇;结束后自动交还给原设定(不写入的通道直接还回 BIOS)", "Run this channel at full speed for 3 s so you can hear/see which fan it is; restores the previous setting afterwards (unwritten channels go straight back to BIOS)"),
    ("识别", "Identify"),
    ("语言", "Language"),
    ("语言设置保存失败：{}", "Language setting save failed: {}"),
    ("语言设置已保存", "Language setting saved"),
    ("读取 {} 失败（Win32 {}）", "Read {} failed (Win32 {})"),
    ("调色板 ······················ {}", "PALETTE ······················· {}"),
    ("负载 {}%", "Load {}%"),
    ("质感与动效", "Texture & motion"),
    ("输出 {} 不存在", "Output {} does not exist"),
    ("近 10 分钟", "Last 10 min"),
    ("还灯给系统", "Hand back to system"),
    ("还灯给系统失败（Win32 {}）", "Hand back to system failed (Win32 {})"),
    ("这一路闪白 3 秒——比让风扇满速更安静地确认它对应哪个部件", "Flashes this segment white for 3 s — a quieter way to identify the part than full fan speed"),
    ("这台机器上程序目前能读到的东西：", "What this program can currently read on this machine:"),
    ("连续写入失败已熔断：设备疑似离线，先 recover() 再重试", "Circuit breaker tripped after repeated write failures: device looks offline; call recover() before retrying"),
    ("迟滞", "Hysteresis"),
    ("迟滞 {}°", "Hysteresis {}°"),
    ("退出后保留灯色", "Keep lights on exit"),
    ("退出（后台守护自动接管）", "Quit (daemon takes over automatically)"),
    ("通道", "Channel"),
    ("通道 {}", "Channel {}"),
    ("通道 {} 写入失败：风扇未受控制", "Channel {} write failed: fan not under control"),
    ("通道 {} 在 {} 上不存在（本机共 {} 个风扇通道）", "Channel {} does not exist on {} (this machine has {} fan channels)"),
    ("通道 {} 温度源失效 — 安全占空 {}%", "Channel {} temperature source failed — safe duty {}%"),
    ("通道名称", "Channel name"),
    ("通道已命名为 {}", "Channel named {}"),
    ("通道绑定(这块主板这个接口是什么)", "Channel binding (what this header is on this board)"),
    ("配置已保存", "Config saved"),
    ("配置已保存（控制立即生效）", "Config saved (applies immediately)"),
    ("配置文件解析失败（{}）\n\n已改用上一版备份：{}\n损坏的文件保留为：{}", "Config parse failed ({})\n\nUsing previous backup: {}\nCorrupt file kept as: {}"),
    ("配置文件解析失败（{}）\n\n损坏的文件已保留为：{}\n本次使用默认配置", "Config parse failed ({})\n\nCorrupt file kept as: {}\nUsing defaults this time"),
    ("配色已切换到 {}", "Palette switched to {}"),
    ("配色方案", "Colour scheme"),
    ("采集中...", "Collecting..."),
    ("重试", "Retry"),
    ("长期稳定优先：限速 3%/s + 迟滞 3°C + 平滑\n通道温度 ≥85°C 时强制 100%（server_guard_c 可调）", "Stability first: rate limit 3%/s + hysteresis 3°C + smoothing\nForces 100% at ≥85°C channel temp (adjust server_guard_c)"),
    ("闭环预算 ···················· {}", "BUDGET LOOP ···················· {}"),
    ("降 {}%/s", "Down {}%/s"),
    ("降速限制", "Ramp-down limit"),
    ("静音", "Quiet"),
    ("静音模式 (40%)", "Quiet mode (40%)"),
    ("静音模式：所有通道 40%", "Quiet mode: all channels 40%"),
    ("预算", "Budget"),
    ("预算 {}°C", "Budget {}°C"),
    ("颜色", "Colour"),
    ("风扇", "Fans"),
    ("风扇 {}", "Fan {}"),
    ("风扇硬件正被另一个实例占用（等它退出）", "Fan hardware is held by another instance (waiting for it to exit)"),
    ("风扇芯片", "Fan chip"),
    ("风扇调校", "Fan Tuning"),
    ("风扇调校 · 启动失败", "Fan Tuning · Startup failed"),
    ("风扇调校 · 硬件错误", "Fan Tuning · Hardware error"),
    ("风扇调校 · 自动重试中", "Fan Tuning · Auto-retrying"),
    ("风扇调校 · 配置问题", "Fan Tuning · Config problem"),
    ("风扇通道", "Fan channels"),
    ("风扇通道 ···················· {}", "FAN CHANNELS ··················· {}"),
    ("风扇驱动 8 轮重试都没能打开，程序退出。\n\n最后一次错误：{}{}\n\n风扇会停在最后一次设定（当前没有程序在控速）。重启电脑通常即可恢复。", "The fan driver failed to open after 8 retry rounds; exiting.\n\nLast error: {}{}\n\nFans stay at their last setting (nothing is controlling them now). A reboot usually recovers."),
    ("风扇驱动暂时打不开，已在后台自动重试（每 30 秒一次，最多约 8 分钟）。\n\n最后一次错误：{}\n\n界面会在驱动就绪后自动出现，无需等这个提示。\n如果一直失败：重启电脑即可恢复。{}", "The fan driver cannot open yet; retrying in the background (every 30 s, up to about 8 min).\n\nLast error: {}\n\nThe panel will appear automatically once the driver is ready; no need to wait for this notice.\nIf it keeps failing, a reboot usually recovers.{}"),
    ("饱和", "Saturation"),
    ("驱动后端", "Driver backend"),
    ("驱动已就绪，但检测不到支持的 NCT 芯片。\n\n错误：{}", "The driver is ready, but no supported NCT chip was detected.\n\nError: {}"),
    ("驱动已就绪，但检测不到支持的 SuperIO 芯片（Nuvoton / ITE）。\n\n错误：{}", "The driver is ready, but no supported SuperIO chip was detected (Nuvoton / ITE).\n\nError: {}"),
    ("驱动文件不见了：{}\n多半被杀毒软件当成 HackTool 隔离了——在 Defender 的「保护历史记录」里恢复，并给它加排除项。", "Driver file is missing: {}\nIt was probably quarantined as HackTool — restore it in Defender's Protection history and add an exclusion."),
    ("高占空", "High duty"),
    ("（环形从相位点往上填，条状从起点往后填）", "(ring fills upward from the phase point; strip fills forward from the start)"),
    ("ARGB 通道 1", "ARGB channel 1"),
    ("ARGB 通道 2", "ARGB channel 2"),
    ("关闭", "Off"),
    ("固定色", "Static"),
    ("温度色阶", "Temp colour"),
    ("温度水位", "Temp level"),
    ("占空色", "Duty colour"),
    ("状态色", "Status colour"),
    ("外观", "Style"),
    ("、", ", "),
    ("寿命", "Life left"),
    ("通电", "Power-on"),
    ("写入", "Written"),
    ("未知型号（与其他芯片同 id/rev）", "Unknown model (same id/rev as another chip)"),
    ("这颗芯片的 id/版本与另一颗不同芯片完全相同，只凭寄存器无法区分（需要主板型号白名单）。两者风扇寄存器不同，写错可能戳到别的功能，所以这里不驱动。", "This chip shares its id/revision with a different chip and cannot be told apart by registers alone (needs a motherboard model whitelist). Their fan registers differ and a wrong write could hit another function, so it is not driven here."),
    ("NCT668x（EC 空间访问）", "NCT668x (EC-space access)"),
    ("这一代芯片的风扇/温度寄存器走 EC 空间（page/index/data，另一套读写协议），且手动控速需要额外的握手时序。本程序目前只实现了 6779D..6799D 那套 bank 访问。", "This generation's fan/temperature registers live in EC space (page/index/data, a different access protocol) and manual fan control needs extra handshake timing. This program currently implements only the 6779D..6799D bank-access protocol."),
    ("无风扇控制寄存器的老芯片", "Older chip without fan control registers"),
    ("这颗芯片没有可写的风扇控制寄存器（只能读转速），本程序是控速工具，因此不驱动它。", "This chip has no writable fan control registers (speed can only be read); this program is a fan control tool, so it does not drive it."),
    // --- THERMAL CORE v2 ---
    ("2s 采样 · 近 10 分钟", "2s sampling · last 10 min"),
    ("BIOS 托管 / 无读数", "BIOS-managed / no reading"),
    ("CPU / 硬盘", "CPU / Drive"),
    ("通道 {} · {} · {}", "Channel {} · {} · {}"),
    ("{} · {} 路通道 · 正常", "{} · {} channels · OK"),
    ("冻结流场与视图淡入(数字照常刷新)", "Freeze the flow field and view fade (numbers still refresh)"),
    ("功耗 W", "Power W"),
    ("动效", "Motion"),
    ("升速上限", "Ramp-up limit"),
    ("占空", "Duty"),
    ("启动助推（从静止短暂全速）", "Spin-up boost (brief full speed from standstill)"),
    ("响应调优", "Response tuning"),
    ("固定占空", "Fixed duty"),
    ("在左栏显示估算的内存/硬盘/主板/风扇功耗与整机估算；实测 CPU/GPU 始终显示", "Show estimated RAM/drive/board/fan power and whole-platform estimate in the left rail; measured CPU/GPU power always shows"),
    ("实时读数", "Live readings"),
    ("实际 {}% · {} rpm · {}", "Actual {}% · {} rpm · {}"),
    ("已交给本程序", "Managed by app"),
    ("已交还 BIOS 控制", "Returned to BIOS control"),
    ("已全速（100%）", "Full speed (100%)"),
    ("已静音（40%）", "Quiet (40%)"),
    ("平滑", "Smoothing"),
    ("打开曲线编辑器", "Open curve editor"),
    ("控制方式", "Control mode"),
    ("收起详细设置", "Hide advanced settings"),
    ("数据未更新", "Data stale"),
    ("显卡功耗", "GPU power"),
    ("显卡温度", "GPU temperature"),
    ("更早响应：曲线按 +5°C 提前拉", "Earlier response: curve shifts +5°C earlier"),
    ("未检测到可控制的通道", "No controllable channels detected"),
    ("每条通道按自己的设置运行", "Each channel follows its own settings"),
    ("温度 / 电压", "Temp / Voltage"),
    ("温度上限", "Temperature limit"),
    ("温度来源", "Temperature source"),
    ("温度源失效 · 安全占空 {}%", "Temperature source failed · safe duty {}%"),
    ("温度源异常", "Temperature source error"),
    ("硬件能力", "Hardware capability"),
    ("缓跟随 + 85°C 保护", "Slow following + 85°C protection"),
    ("详细设置", "Advanced settings"),
    ("降速上限", "Ramp-down limit"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Tests that flip the process-wide language hold this so they cannot
    /// observe each other's setting; every test restores the previous value.
    static LANG_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn with_language<T>(lang: Lang, f: impl FnOnce() -> T) -> T {
        let _guard = LANG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = language();
        set_language(lang);
        let result = f();
        set_language(previous);
        result
    }

    fn placeholders(s: &str) -> usize {
        s.matches("{}").count()
    }

    #[test]
    fn table_keys_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for (key, _) in EN {
            assert!(seen.insert(*key), "duplicate translation key: {key:?}");
        }
    }

    #[test]
    fn translations_are_non_empty_and_differ_from_keys() {
        for (key, value) in EN {
            assert!(!value.is_empty(), "empty translation for {key:?}");
            assert_ne!(key, value, "untranslated entry for {key:?}");
        }
    }

    #[test]
    fn placeholder_counts_match() {
        for (key, value) in EN {
            assert_eq!(
                placeholders(key),
                placeholders(value),
                "placeholder mismatch for {key:?} -> {value:?}"
            );
        }
    }

    #[test]
    fn from_langid_maps_chinese_variants_and_falls_back_to_english() {
        assert_eq!(from_langid(0x0804), Lang::Zh); // zh-CN
        assert_eq!(from_langid(0x0404), Lang::Zh); // zh-TW
        assert_eq!(from_langid(0x0C04), Lang::Zh); // zh-HK
        assert_eq!(from_langid(0x0409), Lang::En); // en-US
        assert_eq!(from_langid(0x0411), Lang::En); // ja-JP
    }

    #[test]
    fn tr_returns_the_key_in_chinese_and_looks_up_english() {
        let zh = with_language(Lang::Zh, || tr("风扇芯片"));
        assert_eq!(zh, "风扇芯片");
        let zh_curve = with_language(Lang::Zh, || tr("曲线"));
        assert_eq!(zh_curve, "曲线");
        with_language(Lang::En, || {
            assert_eq!(tr("风扇芯片"), "Fan chip");
            assert_eq!(tr("曲线"), "Curve");
            assert_eq!(tr("保存配置"), "Save config");
            assert_eq!(tr("CPU {}–{}°"), "CPU {}–{}°C");
            assert_eq!(
                tr("控制档位 ···················· {}"),
                "PROFILE ························· {}"
            );
            // A key missing from the table degrades to the key, never empty.
            assert_eq!(tr("不存在的键"), "不存在的键");
        });
    }

    #[test]
    fn trf_substitutes_in_order_and_keeps_chinese_verbatim() {
        let zh = with_language(Lang::Zh, || {
            trf("通道 {} 温度源失效 — 安全占空 {}%", &[&1, &70])
        });
        assert_eq!(zh, "通道 1 温度源失效 — 安全占空 70%");
        let en = with_language(Lang::En, || {
            trf("通道 {} 温度源失效 — 安全占空 {}%", &[&1, &70])
        });
        assert_eq!(en, "Channel 1 temperature source failed — safe duty 70%");
    }

    #[test]
    fn lang_for_code_honours_explicit_codes_and_defaults_to_system() {
        assert_eq!(lang_for_code("zh"), Lang::Zh);
        assert_eq!(lang_for_code("en"), Lang::En);
        assert_eq!(lang_for_code(""), detect_system_language());
        assert_eq!(lang_for_code("unknown"), detect_system_language());
    }
}
