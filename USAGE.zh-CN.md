# fan-tune 使用说明

面向使用、配置与排障的完整中文参考。第一次接触请先看 [README.md](README.md)（英文简介）；本文件按主题列出全部字段、命令和行为细节。

## 目录

1. [这是什么](#1-这是什么)
2. [安装与第一次运行](#2-安装与第一次运行)
3. [单一控制者与进程模型](#3-单一控制者与进程模型)
4. [界面导览](#4-界面导览)
5. [风扇控制](#5-风扇控制)
6. [功耗读数](#6-功耗读数)
7. [传感器来源与限制](#7-传感器来源与限制)
8. [数据新鲜度、安全兜底与告警](#8-数据新鲜度安全兜底与告警)
9. [配置文件 fantune.json 完整参考](#9-配置文件-fantunejson-完整参考)
10. [命令行参考](#10-命令行参考)
11. [灯效（ENE 6k7750）](#11-灯效ene-6k7750)
12. [故障排查](#12-故障排查)
13. [构建与测试](#13-构建与测试)
14. [文件布局](#14-文件布局)
15. [第三方组件与许可](#15-第三方组件与许可)
16. [注意事项](#16-注意事项)

---

## 1. 这是什么

fan-tune 是一个 Windows 风扇控制 + 硬件监测程序（MIT 许可，开源免费）：

- **风扇控制**：支持 Nuvoton NCT6779D–NCT6799D 系列（含 NCT6701D），以及**实验性**（按 LibreHardwareMonitor 寄存器表移植、未在真机验证）的 Nuvoton NCT668x 与 ITE IT87xx 两类 SuperIO 芯片（完整表格与说明见 §7.2）；按通道手动、曲线或恒温“预算”控速。
- **硬件监测**：CPU 温度（Intel 每逻辑核心 / AMD Zen Tctl）、CPU 封装功耗（RAPL）、显卡（NVML / ADL / IGCL / nvidia-smi）、NVMe/SATA 硬盘温度与健康、主板风扇转速/占空、电压、CPU 占用、内存占用、SMBIOS 机器信息。
- **功耗读数**：实测 CPU 封装与显卡整卡功耗，另附内存/硬盘/主板/风扇/整机/墙插的估算。
- **灯效**：只支持 ENE 6k7750（部分铭瑄主板的 ARGB 控制器）；不支持显卡灯、内存灯等其它灯光。
- **界面**：中英双语，10 套配色（5 组色板 × 深/浅），可调缩放，DirectX/Vulkan 与 OpenGL 双渲染后端。
- **运行前提**：Windows 10 1709 及以上 / Windows 11（x64）；`fan-tune.exe` 需要管理员权限（清单强制）；需要安装一次 PawnIO 驱动（<https://pawnio.eu>）。不需要其它运行时。

> 芯片检测不会猜。表里没有的芯片，`fan-tune.exe doctor` 会报告 Nuvoton 与 ITE 各自读到的 id/revision（以及 ITE 探测错误），GUI 不会启动风扇会话；监测读取本身不依赖芯片表（CPU/GPU/硬盘/SMBIOS 各走各的路径）。

---

## 2. 安装与第一次运行

### 2.1 下载与校验

从 Releases 下载：

- `fan-tune-windows-x64.zip`
- `SHA256SUMS.txt`

在 PowerShell 里核对：

```powershell
Get-FileHash .\fan-tune-windows-x64.zip -Algorithm SHA256
Get-Content .\SHA256SUMS.txt
```

包内文件：

| 文件 | 用途 |
|---|---|
| `fan-tune.exe` | 主程序（GUI / 托盘 / daemon / 命令行）；清单要求管理员权限 |
| `rgb-tool.exe` | 灯效校准/诊断工具；**不需要管理员权限** |
| `LpcIO.bin` | PawnIO 模块：端口 I/O（风扇芯片必需） |
| `IntelMSR.bin` | PawnIO 模块：Intel CPU 的 MSR 读取（Intel 机必需） |
| `AMDFamily17.bin` | PawnIO 模块：AMD CPU 的 MSR + SMN（Zen 温度/功耗用；缺失时风扇仍可控，只是没有 CPU 温度/功耗） |
| `fantune.json` | 中性默认配置：7 条通道全部 `enabled: false`、`mode: Auto`，不写任何风扇 |
| `LICENSE`、`NOTICE.md`、`PAWNIO-MODULES-LICENSE.txt`、`LGPL-2.1.txt`、`GPL-2.0.txt`、`THIRD-PARTY-CRATES.md`、`LHM-LICENSE` | 许可与第三方声明（`LHM-LICENSE` 为 MPL-2.0 全文，仅适用于 NOTICE 中列出的 LibreHardwareMonitor 移植部分；`LGPL-2.1.txt` 为 PawnIO 模块的许可全文，`GPL-2.0.txt` 为 PawnIO 驱动本体的许可全文） |
| `README.md`、`USAGE.zh-CN.md`、`CHANGELOG.md` | 文档 |
| `PawnIO_setup.exe` | 未修改的 PawnIO 驱动官方签名安装器（CI 从 namazso/PawnIO.Setup 拉取 2.2.0 资产并校验 SHA-256）；可原样再分发，禁止拆出 `.sys`/`.dll`，见 `PAWNIO-MODULES-LICENSE.txt` |

**包里不含 `WinRing0x64.sys`**（可选兜底后端，需自备，不推荐，见 §2.3），也不含 `driver/` 下来源未确认的 `.gz` blob（见 `driver/README.md`）。

### 2.2 安装 PawnIO（一次）

从 <https://pawnio.eu> 安装 PawnIO 驱动，或使用发布包附带的 `PawnIO_setup.exe` 自动安装。fan-tune 只把上述签名模块加载进该驱动，不重新分发驱动本体。装好后 `doctor` 的 `PawnIO` 一行会显示 `installed`。

**使用内置安装器 `PawnIO_setup.exe`**：

1. 先校验 SHA-256（随包的 2.2.0 官方构建为 `1f519a22e47187f70a1379a48ca604981c4fcf694f4e65b734aaa74a9fba3032`）与 Authenticode 签名（`Get-AuthenticodeSignature` 应为 `Valid`，签名者 `CN=namazso.eu`）；哈希或签名对不上就不要运行。
2. 在管理员终端执行一次：

   ```powershell
   .\PawnIO_setup.exe -install -silent
   ```

3. **退出码 `0`（安装完成）或 `3010`（`ERROR_SUCCESS_REBOOT_REQUIRED`，安装成功但需重启以完成驱动加载）都视为成功**；其它退出码按失败处理，检查 `sc query PawnIO` 或改从 <https://pawnio.eu> 手动安装。
4. 首次运行 `fan-tune.exe` 时 Windows 会弹 **UAC 提示**（exe 清单要求 `requireAdministrator`）——打开 ring-0 驱动、写风扇寄存器必须要这个提权；若安装器未提前运行，安装器自身也会弹一次 UAC。

再分发边界：安装器可原样分发（它是作者官方发布仓 namazso/PawnIO.Setup 的制品——<https://pawnio.eu> 的下载按钮指向的就是它；驱动本体公布的许可是带模块链接例外的 GPL-2.0，见 `github.com/namazso/PawnIO` 的 COPYING），**不得**把其中的 `.sys` / `.dll` 拆出单独分发；依据与细节详见 `driver/PAWNIO-MODULES-LICENSE.txt`。

- Intel 机：`LpcIO.bin` + `IntelMSR.bin`。
- AMD Zen 机：`LpcIO.bin` + `AMDFamily17.bin`。缺少 `AMDFamily17.bin` 时程序仍能用 PawnIO 控风扇（不会退回 WinRing0），但没有 CPU 温度与 CPU 功耗。

### 2.3 可选组件

- **smartmontools（可选）**：只在原生 Windows 存储读取拿不到某块盘温度时兜底；装了它还会显示扩展 SMART 字段（寿命、通电时间、写入量）。查找顺序：`FANTUNE_SMARTCTL` → `%USERPROFILE%\scoop\apps\smartmontools\current\bin\smartctl.exe` → `%USERPROFILE%\scoop\shims\smartctl.exe` → `%ProgramFiles%\smartmontools\bin\smartctl.exe` → `PATH`。装在别处就设 `FANTUNE_SMARTCTL`。
- **WinRing0x64.sys（可选兜底，不推荐）**：Windows 已将其列入易受攻击驱动名单，Defender 会报 HackTool。自带 `WinRing0x64.sys` 放到 exe 旁边，把 `backend` 设为 `auto`（PawnIO 不可用时才兜底）、`winring0`（强制优先）或 `pawnio`（强制优先）。程序会创建 `FtuneR0` / `FtuneR0B` 内核服务（实验版本遗留 `FtuneFan` / `FtuneFanB` 会一并清理）；`fan-tune.exe uninstall-driver` 会停掉并删除这些服务，PawnIO 不动。开着内存完整性（HVCI）或智能应用控制（强制）时 Windows 会拒载它。
- **nvidia-smi**：不需要安装；NVML 不可用时才作为 NVIDIA 的最后兜底，路径可用 `FANTUNE_NVIDIA_SMI` 指定。

### 2.4 解压与首次启动

1. 解压到**有写权限的目录**（配置、日志、校准文件都写在 exe 旁边，不要放在只读位置）。
2. 双击 `fan-tune.exe`（会弹 UAC）。启动时若检测到有 daemon 在跑，会先让它退出，再接管风扇硬件。
3. 首次启动会显示**首启能力卡**（“开始使用”），逐行报告这台机器能读到什么：风扇芯片（型号 + 通道数）、CPU 温度、显卡（来源 + 型号）、硬盘、CPU 功耗、灯效、驱动后端、中文字体。每行前面的 `✓` / `–` 表示可用与否；下方说明写着：**在你把某条通道设为“交给本程序”并从“自动”改成曲线/手动之前，程序不会写任何风扇寄存器**。点“知道了”写入 `first_run_done: true`。
4. 随包的 `fantune.json` 7 条通道全是 `enabled: false` 且 `mode: Auto`，所以首启**不会写任何风扇**。要控速：在面板里选通道，勾“启用（交给本程序）”，把模式从“自动”改成“曲线 / 手动 / 预算”，保存即可。
5. 如果是从 **v0.1.0 升级**：不要沿用 v0.1.0 包里的 `fantune.json`（那是作者的个人机器配置，通道角色和硬盘索引换台机器就对不上）。用新包里的中性文件重新配置。

### 2.5 开机自启

管理员运行：

```powershell
fan-tune.exe install     # 注册计划任务 FanTune（登录触发，tray 模式）
fan-tune.exe uninstall   # 删除 FanTune 与旧任务 FanCurveDaemon
```

`install` 会在 exe 旁写 `fan-tune-task.xml`（UTF-16）并调用 `schtasks /Create /TN FanTune /XML ... /F`，然后立即运行一次。任务定义：

- 触发器：当前用户登录（`LogonTrigger`），`UserId` 由当前进程令牌的 SID 得出，`InteractiveToken`，`RunLevel=HighestAvailable`；
- 设置：`IgnoreNew`、不因电池限制启停、`StartWhenAvailable`、失败每 1 分钟重启、最多 3 次、`ExecutionTimeLimit=PT0S`（不限时）、优先级 5；
- 动作：`<exe> tray`，工作目录为 exe 所在目录；
- 同时删除旧的任务名 `FanCurveDaemon`（若存在）。
- 拿不到当前用户 SID 时报错退出，不注册任务（`schtasks` 成败看退出码，不看本地化文本）。

---

## 3. 单一控制者与进程模型

**任何时刻只有一个进程写风扇寄存器。** 保证来自 exe 旁的 `fan-tune-hardware.lock`：谁独占打开它，谁就是唯一控制者（PawnIO 与 WinRing0 两种后端都遵守）。后继进程会在这个锁上等待前一个退出。

- **GUI 启动（`gui` / `tray`）**：先做单实例检查（命名互斥量 `FanTuneGuiSingleton`；重复启动会唤出已有面板而不是再开一个写者）→ 读配置（`renderer` 决定渲染后端）→ 若检测到 `fan-tune.exe daemon` 在跑，写哨兵 `fan-tune-daemon-stop.req` 让它优雅退出（最长等 `max(8 秒, 2×interval_ms)`；不退才强杀；命令行匹配只认第一个参数是 `daemon`，路径里含 “daemon” 的进程不会被误杀）→ 打开驱动（最多 8 轮，每轮失败后等 30 秒）→ 检测芯片。
- **GUI 打开期间**：它就是控制环（内置与 daemon 相同的 `ControlPass` 逻辑、安全兜底）。
- **关窗（X）**：不退出，隐藏到托盘，控制继续。**真正的退出在托盘菜单“退出”**：保存配置后派生子进程 `fan-tune.exe tray`（分离启动、无窗口）接班，新实例在锁上等旧实例释放。`tray` 启动时隐藏窗口，用于自启任务与退出交接。
- **daemon（`fan-tune.exe daemon`）**：无界面后台循环，只用温度源（不启动功耗线程），按 `interval_ms`（最低 500 ms）跑控制；配置文件 mtime 变化会热重载并重新套用笔记本锁；启动时清掉残留的 daemon 停止哨兵。GUI 接管前会先优雅停掉它；没有 GUI 时它可独立运行。
- **单实例**：再次双击 `fan-tune.exe`，若已有 GUI/tray 在跑，会尝试把已有窗口唤到前台；启动中的实例则提示“已在后台运行”。
- **GUI 异常退出的兜底**：主程序捕获 panic，先重试一次 `tray`；再失败则派 `daemon` 接手（避免“tray→panic→tray”死循环）。芯片检测失败时也会把硬件交给 daemon，而不是让风扇停在最后占空无人控制。
- **维护性停止**（升级/替换 exe 前）：在 exe 旁创建 `fan-tune-gui-stop.req`（**文件必须是本次进程启动之后写的新文件**，旧残留会被忽略并删除）。GUI 看到后走正常退出路径，**不派生后继**，从而释放 exe 和驱动锁。浏览器/脚本里 `echo stop > fan-tune-gui-stop.req` 即可。daemon 的对应哨兵是 `fan-tune-daemon-stop.req`。
- **为什么不要强杀**：强杀进程后内核驱动可能短暂进入“服务在但设备打不开”的状态，需要几十秒到几分钟自愈（也可能要重启）。升级时优先用上面的哨兵，其次正常退出；不要反复 `taskkill` / `schtasks /End`，也不要连续多轮停/启。若 exe 被占用无法替换，可先改名 `fan-tune.exe` 为 `fan-tune-running.exe` 再编译；新版本启动时会自动清理这个残留。
- **日志**：
  - `fan-tune-gui.log`（exe 旁）：GUI/tray 的里程碑、panic、渲染后端选择；相同内容 5 秒内去重；超过 512 KB 轮转为 `.log.old`。
  - `fan-tune-driver.log`（exe 旁）：`[driver]` 前缀的后端选择、重试与环境线索。
  - `fan-tune.log`（daemon 的**当前工作目录**；计划任务把工作目录设成 exe 目录，所以自启时就在 exe 旁；手动在其他目录运行 daemon 会写在那里）：daemon 事件，超过 512 KB 轮转为 `.log.old`。

---

## 4. 界面导览

### 4.1 四个视图

顶部页签：`01 通道` / `02 曲线` / `03 灯效` / `04 外观`。

- **通道**：首启卡（仅第一次）；风扇通道卡片（只显示芯片实际通道数，最多 7）。每张卡片显示转速、占空、目标占空、模式、算法参数；状态标记包括“未启用·不写入”、“受保护”、“安全占空”、“温度源异常计数”、“写入失败”。卡片上可改名称、启用/保护、模式（曲线/预算/手动/自动）、曲线、来源、算法参数、立即写入。还有“识别”脉冲（该通道 100% 转约 3 秒后归还原设定）和“恢复 BIOS 自动”之类操作。
- **曲线**：曲线编辑板。左键/双击添加点、拖动调点、右键删点（双击添加 · 拖动调整 · 右键删除）；坐标与编辑状态都做了越界与失效保护。上方有通道选择器。
- **灯效**：见 §11。
- **外观**：配色（10 套）、界面缩放（100%–200% 档位，配置值 0.6–2.5，默认 1.2）、纸感/减少动效、功耗显示（“显示估算功耗”）、排版信息（内置 Geist Mono 与找到的中文回退字体）、语言切换（`language` 字段）。

### 4.2 顶部与侧栏

- **顶栏**：当前档案切换（标准/游戏/服务器）、一键“静音”(40%) / “全速”(100%)、窗口控制（X 隐藏到托盘）。
- **顶栏仪表条**（6 个）：`CPU TEMP · PECI`、`GPU TEMP · LOAD`、`HOTTEST NVME`、`PUMP · 5.5K=MAX`、`MAX DUTY`、`POWER · 实测`。
  - 注意：`PUMP` 仪表固定读**第 5 通道**（`fans_rpm[5]`），这是当前版本的界面布局假设；如果你的水泵不接通道 5，这一格不代表你的泵。示例配置中第 5 通道留空，仅作格式示例。
- **左栏**：历史曲线（每 2 秒采样、保留 300 点 ≈ 10 分钟：CPU/硬盘温度、占空、CPU/GPU 功耗）、传感器列表（风扇、温度、电压、硬盘、显卡“温度/占用/显存/风扇/功耗”）、**功耗 POWER 块**（实测 + 估算）、系统（CPU 占用、内存占用）。
- **告警条（ALERT）**：出现时在窗口顶部显示警示胶带条。优先级：通道故障（写入失败在前，安全占空在后）→ 温度告警（CPU PECI ≥ 85 °C、任意硬盘 ≥ 65 °C）。
- **笔记本横幅（LOCKED）**：便携机箱默认锁定时出现，右侧有“仍然启用（风险自负）”按钮（见 §8.5）。

### 4.3 中英双语、配色与字体

- **语言**：`fantune.json` 的 `language` 字段：空字符串 = 跟随系统 UI 语言（Windows 主语言为中文变体时中文，否则英文）；`"zh"` / `"en"` 强制。“外观”视图里可直接切换界面语言（写回 `language` 字段并立即生效）；未知值按默认（跟随系统）处理。
- **配色**：`ui_theme` 字段，取值 10 个：`archive-dark` / `archive-light`、`hazard-dark` / `hazard-light`、`flare-dark` / `flare-light`、`field-dark` / `field-light`、`front-dark` / `front-light`（界面标签 `COLD FRONT`）。默认 `archive-dark`；空值或无法识别的 id 回退到默认，纯外观设置不会阻止窗口打开。
- **字体**：拉丁/数字用内置 Geist Mono（Light/Regular/Medium/SemiBold，OFL-1.1）。中文回退按优先级在 `%WINDIR%\Fonts`、`%LOCALAPPDATA%\Microsoft\Windows\Fonts`、exe 旁 `fonts/` 中查找 8 个候选：`msyh.ttc`、`msyhbd.ttc`、`simhei.ttf`、`simsun.ttc`、`Deng.ttf`、`msjh.ttc`、`NotoSansCJKsc-Regular.otf`、`NotoSansCJK-Regular.ttc`。都找不到时中文会显示为方框，首启能力卡的“中文字体”行会报缺失；可把字体文件放到 exe 旁的 `fonts/` 目录。
- **渲染后端**：`renderer` 字段。空字符串（默认）= 自动先试 `wgpu`（DirectX/Vulkan），失败再试 `glow`（OpenGL），并把成功者写回配置；`"wgpu"` 或 `"glow"` 表示强制优先顺序（先试它，再试另一个）。
- **节帧（三档）**：窗口可见且处于前台时约 30 fps；开启“减少动效”后可见时 10 fps（图标冻结、转场取消，数字照常刷新）；隐藏到托盘或非前台时 1 fps。动画只在“有人看得见”时跑，托盘常驻不白烧 CPU。

### 4.4 托盘

- 左键点击托盘图标：唤出面板（不是切换隐藏）。
- 右键菜单：显示面板 / 全速散热 (100%) / 静音模式 (40%) / 模式：标准 / 模式：游戏（增强散热） / 模式：服务器（固定转速） / 退出（后台守护自动接管）。
- 关闭窗口或点击“退出”都不会让控制断档：关窗只是隐藏，退出会派生 `tray` 接班。
- 托盘菜单的全速/静音同样遵守 `enabled: false` 与 `protected: true`（不碰这些通道）。

---

## 5. 风扇控制

### 5.1 一条通道的四种模式

| 模式 | 行为 |
|---|---|
| `Auto` | 交还 BIOS。程序不再写该通道（若之前接管过，会恢复抓到的 BIOS 寄存器原值）。 |
| `Manual` | 固定占空 `manual_duty`%（0–100，默认 50）。不依赖温度源。 |
| `Curve` | 温度曲线：按 `points` 线性插值；按 `sources`/`source` 取温度，经算法参数处理后输出。 |
| `Budget` | 闭环恒温“预算”：把温度维持在 `[budget_c - hysteresis_c, budget_c]` 带内，用刚好够的风量；`budget_c = 0`（或非有限值）时回退成普通曲线行为，不会停转。 |

所有模式都受 `enabled`（是否交给本程序）和笔记本锁约束；`Auto` 本身不写。

### 5.2 曲线处理链

对 `Curve` / `Budget` 通道，引擎顺序为：多源合并 → EMA → （游戏偏移）→ 曲线或预算决策 → 迟滞 → 限速 → 预算紧急锁 → 自旋启动 → 限幅 0–100%。

- **多源**：`sources` 非空时用它，否则用 `source` 单个。`combine: "max"`（默认，取最高，对散热最安全）或 `"avg"`（取平均）。**任意一个源失效，整条通道都算失败**（失效的那个可能是最烫的）。
- **EMA**：`ema_alpha` 0.01–1（默认 1 = 不滤波）；越小越平滑。
- **迟滞**：`hysteresis_c`（0–20 °C）。温度上升立即跟随；下降要等温度落到“锚点 − 迟滞”才动，避免在曲线拐点来回抖。`Budget` 通道把 `hysteresis_c` 当作合格带宽度，曲线迟滞不再叠加。
- **限速**：`ramp_up_pct_s` / `ramp_down_pct_s`（0–1000，0 = 不限速）。按两次控制节拍的实际时间差限幅。
- **自旋启动**：`spin_up: true` 时，风扇从低于 20% 迈到 ≥ 20% 的瞬间先顶到 100% 持续 800 ms，避免低占空起转卡住，然后回落到目标值。
- **预算决策**（`Budget`）：
  - 温度 > `budget_c`：目标 100%（由限速决定爬升速度）；
  - 温度落在 `[budget_c - hysteresis_c, budget_c]`：保持当前占空（“带内免费”）；
  - 温度低于带：目标 0%（由下降限速慢慢退）。
  - **紧急锁**：温度 > `budget_c + 8 °C` 立即 100%（不等限速）；回落到 `budget_c + 3 °C` 及以下才解除。
  - **学习下探**（仅内存状态，重启重学）：带内且占空稳定 ≥ 180 秒、冷却时间已到，就试探 −2%；越线就退回试探前值并记为“学到的地板”，冷却时间从 5 分钟起倍增，最长 30 分钟；地板 6 小时后过期（换季/积灰/负载变化后可重新下探）。成功则冷却重置为 5 分钟。
- **Server 档案的额外固定**（见 §5.3）：EMA ≤ 0.25、迟滞 ≥ 3 °C、上行/下行限速 ≤ 3 %/s（原值为 0 时按 3 处理）；用户填的更保守值优先。每个通道另有守卫：自身最烫源 ≥ `server_guard_c`（默认 85）强制 100%，回落到 `server_guard_c − 5 °C` 才解除；`server_guard_c = 0` 关闭。守卫只看 `Curve` / `Budget` 通道。

### 5.3 全局档案（`profile`）

| 值 | 说明 |
|---|---|
| `standard`（默认） | 每条通道按自己的设置运行。 |
| `gaming` | 曲线/预算按“温度 + `gaming_temp_offset` °C”评估（默认 5，可调 0–20）。热起来更早加风，曲线的低温段完全不变，待机一样安静。 |
| `server` | 跟随温度但极稳：EMA ≤ 0.25、迟滞 ≥ 3 °C、上下行限速 ≤ 3 %/s，外加 §5.2 的每通道守卫（阈值 `server_guard_c`，默认 85，释放点低 5 °C）。 |

档案写入 `fantune.json` 的 `profile`，GUI 与 daemon 都遵守；切换即时生效、重启保持。

### 5.4 一键覆盖与保护

- **静音（Quiet）** = 所有可管且未被保护的通道写 40%（`QUIET_DUTY`）；**全速（Full）** = 100%（`FULL_DUTY`）。再点一次同一个按钮取消，通道恢复自己的模式；处于 `Auto` 的通道取消时交还 BIOS。覆盖层不污染已保存的曲线。
- **不参与覆盖层、也不参与安全兜底的通道**：`enabled: false`（完全不写）或 `protected: true`（只跟自己的曲线/手动设置）。给水泵等不能随便降速的部件用。
- **识别脉冲**：对某通道立即写 100% 约 3 秒（期间压过覆盖层，并清空该通道的失败计数与安全模式），到期后恢复原设定；若是未启用的通道，到期会交还 BIOS，不会把它留在软件模式。

---

## 6. 功耗读数

### 6.1 界面哪里看

- 左栏传感器列表里的 **“功耗 POWER”** 块：
  - 实测行：`CPU 封装`（始终显示，读不到显示 `—`）、`CPU 核心`、`CPU 内存域`（Intel 有该域时）、每张卡的 `GPU 功耗`（有功耗上限时显示 `当前 / 上限 W`）、`实测合计`（CPU 封装 + 所有实际报功耗的显卡；都读不到显示 `—`，不是 0）；
  - 估算行（明确标注“估算值 · 仅供参考”）：`内存（估）`、`硬盘（估）`、`主板（估）`、`风扇（估）`、`整机 DC（估）`、`墙插（估）`。
- 顶栏 `POWER · 实测` 仪表显示实测合计。
- “外观”视图 → 功耗显示 → 勾选框“显示估算功耗”（配置字段 `show_power_estimates`）：取消只隐藏估算行，实测行始终显示。

### 6.2 什么是实测

- **CPU 封装功耗（RAPL 能量计数器差分）**：1 秒采样一次；两次读取间隔小于 200 ms 不采样（避免量化噪声）；计数回绕按 32 位取模；时钟倒退重新起算；单次超过 2000 W 的结果丢弃。
  - Intel（family 6）：读 `MSR_RAPL_POWER_UNIT`、`PKG_ENERGY_STATUS`，并尝试 `PP0`（核心）、`DRAM`（内存域）、`PP1`（核显）；DRAM/核显域连续两次差分为 0 就判定该域不存在并永久停读；`MSR_PKG_POWER_LIMIT` / `PKG_POWER_INFO` 读 TDP/PL1/PL2（启用位为 0 或原始值为 0 时为 `—`）。
  - AMD Zen（family 17h+）：读 `MSR_AMD_RAPL_POWER_UNIT` 与 `MSR_AMD_PKG_ENERGY_STATUS`，只报封装功耗；不读每核心计数器（Zen 上是 per-core，单次不定核读取会严重低估）。TDP/PL1/PL2 无验证过的 MSR，显示 `—`。
  - **AMD 路径按 LibreHardwareMonitor / 内核文档移植，尚未在真实 AMD 机器上验证**，第一次实测请以读数是否合理为准。
- **GPU 整卡功耗**：来自各显卡后端（NVML `nvmlDeviceGetPowerUsage`、ADL Overdrive6、IGCL 能量计数器差分、nvidia-smi `power.draw`）；能拿到上限时一并显示。
- `doctor` 的 `cpu power` 行会两次采样间隔 1.1 秒后打印封装/核心/DRAM/TDP/PL1/PL2 与来源（`IntelRapl` / `AmdRapl` / `None`）。

### 6.3 什么是估算（`power::estimate_platform`）

系数是保守的行业常见量级，不是测量值：

| 部件 | 估算方式 |
|---|---|
| 内存 | 每根 DDR4 3 W、DDR5 4 W、未知代 3.5 W；根数取 SMBIOS Type 17（最多 32 根）。根数未知时按容量折算：DDR4 按 8 GB/根、DDR5 按 16 GB/根、未知按 16 GB/根（向上取整，至少 1 根）。 |
| 硬盘 | 每块盘用 NVMe Identify 电源状态描述符里的额定最大功耗，封顶 8 W；无额定值按 3 W；最多 32 块。 |
| 主板 | 台式机 15 W，笔记本 6 W。 |
| 风扇 | 每个 1.5 W，数量取芯片风扇通道数（最多 64）。 |
| 显卡 | 有实测整卡功耗就用实测；有独立显卡但没测到功耗时，台式机按 15 W、笔记本按 6 W 的待机估算；没有独显记 0（核显功耗已含在 CPU 封装里）。 |
| CPU | 用实测封装功耗；没测到记 0。 |
| 整机 DC | 以上 6 项（CPU + 显卡 + 内存 + 硬盘 + 主板 + 风扇）求和。 |
| 墙插 | 整机 DC ÷ 0.9（按 80Plus Gold 级约 90% 转换效率折算）。 |

估算输入变化时会重算（缓存键覆盖 CPU 功耗及其时间戳、GPU 功耗、硬盘列表与额定值、内存容量/SMBIOS、风扇数、是否笔记本）；非有限/负值按 0 处理，数值有封顶防止溢出。

---

## 7. 传感器来源与限制

### 7.1 CPU 温度与功耗

- **Intel 温度**：读每个逻辑处理器的 `IA32_THERM_STATUS`（MSR 0x19C），Tjmax 从 `IA32_TEMPERATURE_TARGET`（0x1A2）读，读不到用 100 °C。用 `SetThreadGroupAffinity` 遍历所有处理器组，**超过 64 线程的机器也能全部覆盖**；读不到有效位或超出 0–125 °C 的核心跳过。标签形如 `LP0`、`LP1`。
- **AMD Zen 温度**：读 SMN `THM_TCON_CUR_TMP`（0x00059800）得到整包 Tctl（与 BIOS 风扇曲线、片上风扇控制器反应的是同一个值；不套用个别型号的 Tdie 修正）。**按 LibreHardwareMonitor/PawnIO 模块移植，未在真实 AMD 硬件上验证**；没有 `AMDFamily17.bin` 或读不到时返回空，不猜 0 °C。
- CPU 功耗见 §6.2。

### 7.2 风扇芯片（SuperIO：Nuvoton / ITE）

寄存器表移植自 LibreHardwareMonitor master @ 7da52322f125211eb1a0f2a57b09dcb73333a1b1（`Nct677X.cs` / `IT87XX.cs` / `LpcIO.cs` / `RawSuperIoRegister.cs`）。检测顺序是先 Nuvoton、再 ITE（`src/chip.rs` 的 `Chip::detect`），两者共用一个 `Chip` 句柄。

#### Nuvoton NCT6779D–NCT6799D（bank 访问）

检测流程：探测 LPC 配置口 0x2E 与 0x4E → 进配置模式读 id/revision → 查表 → 让 PawnIO 模块发现 BAR → 激活逻辑设备 0x0B → 读 BAR（读两次比对，失败时按只读探测已知固定基址 0x290/0xA00/0x800/0x500/0x250/0xA20/0x228/0xFF00）并校验 Nuvoton 厂商 ID 0x5CA3。

**可驱动芯片与通道数**（程序固定按 7 通道建模；芯片可写通道数之外的通道寄存器属于别的功能，**写操作一律拒绝**，界面也只显示真实通道）：

| 芯片 | 风扇通道 | 芯片 | 风扇通道 |
|---|---|---|---|
| NCT6779D | 5 | NCT6796D-R | 7 |
| NCT6791D | 6 | NCT6797D | 7 |
| NCT6792D | 6 | NCT6798D | 7 |
| NCT6792D-A | 6 | NCT6701D | 7 |
| NCT6793D | 6 | NCT6796D | 6 |
| NCT6795D | 6 | | |

**能认出来但故意不驱动**（报出芯片名与原因，不会硬写错寄存器）：

- **NCT6771F / NCT6776F / NCT610XD**：没有可写的风扇控制寄存器（只能读转速）。
- **id/revision 歧义的芯片**（NCT6799D / NCT6796DS，0xD8/0x02）：与另一颗不同芯片共用相同 id/revision，只凭寄存器分不出来，而两者风扇寄存器不同；需要主板型号白名单，目前不做，因此拒绝驱动。

不在表里的 id/revision 不会被猜测，`detect` 会报出读到的 `id ... rev ...` 并失败（`Chip::detect` 会把 Nuvoton 与 ITE 两边的错误一起报出）。

**读取内容与过滤（NCT6779D–NCT6799D）**：

- 温度槽位由 BIOS 路由寄存器决定真实探针（运行时解析一次并缓存；解析失败不缓存）：`SYSTIN`、`CPUTIN`、`AUXTIN0`–`AUXTIN4`、`TSENSOR`、`PECI_0 (CPU)`、`PECI_1`、`PCH_CPU`、`VIRTUAL`。
- 丢弃规则：端口事务失败（不是 0 °C，直接无读数）；`0xFF`（总线空闲/EC 卡死）或解码值超出 −55..125 °C；CPU 侧探针（`PECI*`、`CPUTIN`、`PCH_CPU`）读数 ≤ 0 °C（物理上不可能）；环境探针（`SYSTIN`、`AUXTIN*`）读数 > 90 °C（浮空引脚）。被丢弃的槽位在界面里灰显为“悬浮”，不进控制列表。
- 同一探针被多个槽位路由时只取第一个；显示列表另行去重。
- 风扇转速：13 位计数，`1,350,000 / count` RPM；计数 ≥ 0x1FFF 记 0 RPM；计数 < 0x15 视为无读数；读失败也是无读数（不会误报停转触发自旋）。
- 电压：16 路，`0.008 × raw` V，只显示 > 0 的项，慢档刷新（其余时间复用缓存）。
- 温度源 key：`nct:<探针名>`，例如 `nct:PECI_0 (CPU)`、`nct:SYSTIN`（NCT668x / ITE 的芯片温度也用同一 `nct:` 前缀）。

#### Nuvoton NCT668x（实验性：按 LibreHardwareMonitor 寄存器表移植、未在真机验证）

- 型号：NCT6683D（0xC7/0x32）、NCT6686D（0xD4/0x40、0xD4/0x41）、NCT6687D（0xD5/0x92）。17 个转速槽位、8 个可写控制通道；程序固定按 7 通道建模，通道卡片只显示前 7 个控制通道（传感器列表显示全部 17 个转速槽位）。
- 访问：ESIO page 窗口（`base+4` page、`base+5` index、`base+6` data；访问前等 page 释放，500 ms 超时后强制写 0xFF 释放，每次访问完再把 page 写回 0xFF）。检测走与 NCT677x 相同的 SuperIO 配置口，但不碰 0x28 的 IO 空间锁。
- 温度：11 个固定寄存器对（0x100–0x114 偶数），无路由，名称 `Temperature #1`…`Temperature #11`；整数 °C + 下一字节 bit7 的 0.5 °C。整数为 0xFF 或结果超出 −55..125 °C 记为悬浮，不进控制列表。
- 风扇：17 个槽位中只有 0x852（第 17 槽）是 13 位计数（`1,350,000 / count`），其余 16 个读 `(high << 8) | low` 直接当 RPM；NCT6687D 在 0x852 上把 0xFF/0xF8 记为 0 RPM。
- 电压：14 对寄存器，`0.001 × (16 × high + (low >> 4))`，索引 0 / 1 / 4 再分别乘 12 / 5 / 2。
- 控制：`0xA01=0x80` → 等 50 ms → 写 `0xA00` 的通道位 → 写 `0xA28+i` 命令 → `0xA01=0x40` → 等 50 ms；恢复时按保存的原 mode 位与命令写回。确认 id 和基址后做一次性初始化：`0x180` bit7 与 `0x1BB`–`0x1BF`（写 0x61–0x65）。读到的控制占空是 `值 / 2.55` 取整，不判断自动/手动位。
- 与 NCT6687D 同 id/revision 的 MSI NCT6687D-R 未实现（芯片表里 0xD5/0x92 只匹配 NCT6687D，无单独条目）。

#### ITE IT87xx（实验性：按 LibreHardwareMonitor 寄存器表移植、未在真机验证）

- 检测：0x2E 与 0x4E 两对配置口轮询；用 IT87 legacy 进入序列（0x87、0x01、0x55，再按端口写 0x55 或 0xAA），0x4E 若已能读到 chip id 就不再进入；`0x20`/`0x21` 读 id/revision 后查表；选 LDN 0x04 读基址 0x60（读两次比对），选 GPIO LDN 0x07 读 0x62（IT8705F 为 LDN 0x05 的 0x60）；基址需 ≥ 0x100 且 `(addr & 0xF007) == 0`；运行时校验 vendor id 0x58 ∈ {0x90, 0x7F} 与配置寄存器 bit 0x10（IT8655E/IT8665E 例外）。
- 运行时窗口：`base+5` 写寄存器号、`base+6` 读写数据；除 IT8688E 外回读索引确认。
- 可驱动型号与可写通道数（= `Controls.Length`，括号内为转速槽位数）：

| 可写通道 | 型号（转速槽位） |
|---|---|
| 2 | IT8631E (2)、IT8638E (2) |
| 3 | IT8655E (3)、IT87952E (3)、IT8705F (3)、IT8712F (5)、IT8716F (5)、IT8718F (5)、IT8720F (5)、IT8721F (5)、IT8726F (5)、IT8728F (5)、IT8792E (3)、IT8771E (5)、IT8772E (5)、IT8790E (5) |
| 4 | IT8613E (5) |
| 5 | IT8620E (5)、IT8686E (6)、IT8688E (6) |
| 6 | IT8625E (6)、IT8628E (6)、IT8665E (6)、IT8689E (6)、IT8696E (6) |

- 温度：`Temperature #1`…，整数 °C；只有原始值 1..126 有效，其余记为悬浮、不进控制列表。
- 风扇：有 16 位计数时按 `1,350,000 / (count × 2)` 换算（`count ≤ 0x3F` 无读数，`0xFFFF` 记 0）；没有 16 位计数（IT8705F rev < 3、IT8712F rev < 8）时用 8 位计数并读 0x0B 的分频。IT8665E / IT8625E 的第 6 个风扇使用备用寄存器。
- 电压：13 个寄存器，电压增益随芯片不同（0.0109–0.016）。
- 控制：第一次写某通道前保存原 `FAN_PWM_CTRL_REG`（含 bit7 自动位）、`FAN_PWM_CTRL_EXT_REG` 和 index < 3 的 `FAN_MAIN_CTRL_REG (0x13)` 位；写入清 bit7（IT8689E 固定写 0x7F），有 ext 寄存器写 `duty`（0..255），无 ext 的写 `duty >> 1`；`restore_auto` 写回原值，失败时保留存档。
- 通道上限是 `Controls.Length`：IT8686E / IT8688E 为 6 转速 / 5 控制，IT8613E 为 5 / 4，超出可写通道数的 index 一律拒绝。
- 温度源 key：`nct:Temperature #1` 之类。

### 7.3 显卡

- **后端选择顺序**（启动时第一个能枚举到至少一张卡的胜出，之后只用它）：**NVML**（`System32\nvml.dll`）→ **AMD ADL**（`atiadlxx.dll`）→ **Intel IGCL**（`ControlLib.dll`，Arc 独显；**未在真实 Intel 独显上验证**）→ **nvidia-smi 子进程**（只有前面全失败时才试）→ 无。
- DLL 都以 System32 绝对路径 + `LOAD_LIBRARY_SEARCH_SYSTEM32` 加载并显式绑定符号；缺符号则干净失败切下一个后端；所有厂商返回码/数据都做有限性与范围检查，不 panic。
- **轮询**：进程内后端（NVML/ADL/IGCL）1 秒一次；nvidia-smi 兜底 5 秒一次。
- **读到的字段**：名称、厂商、温度、显存温度（NVML 路径不读该项，为 `—`；ADL/IGCL/nvidia-smi 可提供）、GPU 占用率、显存已用/总量、风扇百分比、整卡功耗、功耗上限、驱动版本。
- **稳定索引 `gpu:N`**：按（厂商顺序 NVIDIA → AMD → Intel → 未知，PCI 总线号，名称）排序后从 0 编号；插拔显示器或换 PCIe 槽不会悄悄把曲线指到另一张卡上。没有总线号的后端排在同厂商末尾并保持原顺序。
- 注意：NVML 可用时只走 NVML（能读到 NVIDIA 卡），系统里同时有 AMD 卡时不会自动混合多个后端；没有 NVIDIA 卡时按顺序尝试 ADL / IGCL。`nvidia-smi` 只是没有进程内后端可用时的兜底；用 `FANTUNE_NVIDIA_SMI` 指定路径。
- 限制：不做显卡风扇控制/超频；只读。

### 7.4 硬盘

- **原生路径**（`StorageReader`，GUI/daemon 使用）：
  1. 枚举 `PhysicalDrive0..31`，打开句柄（依次尝试权限 0、`GENERIC_READ`、`GENERIC_READ|GENERIC_WRITE`，记住成功的模式）读型号、序列号、总线类型（NVMe/SATA/USB…）。
  2. NVMe：`IOCTL_STORAGE_QUERY_PROPERTY` 协议专用查询读 NVMe SMART/Health 日志页 0x02 → 温度与多传感器读数；同一通道读 Identify Controller 的电源状态描述符 → 额定最大功耗（规格值，不是实时功耗；> 200 W 视为解析错误丢弃）。
  3. 任意总线：`StorageDeviceTemperatureProperty` 再试一次温度。
  4. 两个原生路径都拿不到温度（或原生枚举完全不可用）时，才轮到 **smartctl** 兜底。只有依赖 smartctl 的盘存在时轮询周期才降到 15 秒；全原生时 5 秒。
- **smartctl 扩展字段**（寿命/通电/写入）每 60 秒单独刷新一次（`poll_ext`），仅在装了 smartctl 时显示；温度本身不受 60 秒影响。每块盘一次 `smartctl -a`，并行探查，单盘超时 6 秒。
- **稳定盘位 `nvme:N`**：按（型号，序列号）排序后的名次，物理盘号只是查找手段；序列号在界面里只保留后 4 位（`***xxxx`）。同型号盘用序列号区分；smartctl 结果按“序列号优先，其次唯一型号”匹配到盘，匹配不到不会张冠李戴。
- `FANTUNE_SMARTCTL` 指定 smartctl 路径；`FANTUNE_DRIVES=sd0,sd1` 只影响 **smartctl 的 /dev/sdX 探查列表**（原生路径直接枚举 PhysicalDrive，不读这个变量）。
- 限制：不读实时硬盘功耗（标准存储接口不暴露），功耗估算用额定最大值；不读内存温度。
- CLI `fan-tune.exe read` 里的“硬盘”一行走的是旧接口 `read_smart_drives()`（**只经 smartctl**），所以没装 smartctl 时该行为空；GUI 用上面的原生+兜底路径。

### 7.5 SMBIOS

通过 `GetSystemFirmwareTable('RSMB')` 读原始 SMBIOS 表（不需要管理员或 WMI）：BIOS 版本/日期、整机厂商/型号、主板厂商/型号、机箱类型、内存条数与已安装容量。解析全程防御式：长度不符、字符串越界、截断表都降级为“字段缺失”，不 panic。机箱类型映射：便携类（笔记本/平板/便携/可拆卸/手持 = 8–12、14、30–32）→ 笔记本锁；台式类（3–7、13、15、16、35、36，含一体机）→ 台式；服务器类（17、23、25、28、29）；其余归“其他/未知”。`doctor` 和首启卡会显示一行摘要。

### 7.6 采样线程与节奏

- 独立线程：`gpu-poller`、`drive-poller`、`power-poller`（仅 GUI，daemon 不启功耗线程）；芯片温度由控制线程/GUI 的 2 秒传感器节拍读取。
- 每次成功读取都带自己的时间戳；某次轮询失败时**保留上一次读数与原时间戳**，让它在真实时间里自然老去，而不是立刻变成“新鲜”的旧值或直接消失。旧实现把所有来源压成一个“数据年龄”，最慢的 smartctl 扫描会把新鲜的 CPU 读数一起判死，导致风扇无故跳到安全占空；现在按来源种类分别判新鲜度（§8）。
- 每个线程的轮询都用 `catch_unwind` 包裹：某个 producer panic 会记录一次并继续，不会拖垮其它源。

---

## 8. 数据新鲜度、安全兜底与告警

### 8.1 按来源的新鲜度阈值（`src/control.rs`）

| 来源种类 | 阈值 | 常量 |
|---|---|---|
| 芯片温度（`nct:`） | 6 秒 | `STALE_CHIP_MS = 6000` |
| 显卡温度（`gpu:`） | 6 秒 | `STALE_GPU_MS = 6000` |
| 硬盘温度（`nvme:`） | 45 秒 | `STALE_DRIVE_MS = 45000` |

判定规则：年龄 `>=` 阈值即失效；没有时间戳（`None`）也算失效（“无法担保”）；配置里写了但本次没有读数的 key 算 `Missing`（同样失效）。每个 `gpu:N` / `nvme:N` 各自带年龄，一块慢盘不会拖累旁边的盘。

### 8.2 失效后的安全兜底（按通道独立）

- 只针对 `Curve` / `Budget` 通道；`Manual` / `Auto` 不依赖温度源，不受影响。
- 通道的任一温度源失效 → 该通道本次失败计数 +1（`failures` / `failing`），日志只在失败串开始时写一次原因（stale / missing / unknown age 区分开）。
- 连续 **5 次**（`SOURCE_FAIL_LIMIT = 5`）失败 → 进入安全模式：该通道**每个节拍都写 70%**（`SAFE_DUTY = 70`），不会锁存后不再写；直到所有源恢复（日志写“temperature sources recovered — leaving safe mode”）才回到曲线。
- **只影响这一条通道**；以前是所有通道共用一个失败计数，一个通道的源坏了会把全部风扇拉到 70%。
- 覆盖层（静音/全速）生效时，安全占空不会真的到达芯片：日志只写一次“SAFE DUTY suppressed”，覆盖层解除后立刻应用安全占空（失败计数在覆盖期间照常累计）。
- 未启用的通道不写；`protected: true` 的通道不强制 70%，只在源失效时保持当前占空并照常报告失败。
- 启动预热阶段（还没有任何读数，`has_data = false`）不算失败，也不会写任何东西。

### 8.3 写入失败升级（按通道）

- 每次 `set_duty_pct` 被硬件/驱动拒绝（错误返回，不吞掉）：本次不记入 `written`（界面不会假装写成功），`write_failing[i] = true`。
- 连续 **3 次**（`WRITE_FAIL_LIMIT = 3`）失败时日志写一次：`channel N: 3 duty writes in a row failed — the fan is NOT under control (last accepted: X%): ...`；恢复成功一次即清零标志。
- 写入失败期间引擎仍以“最后一次被接受的实际占空”为基准限速（不会误以为风扇已经达到目标值）。
- 界面：通道卡片显示“写入失败”标记；告警条对每通道显示“通道 N 写入失败：风扇未受控制”（排在安全占空提示之前）。

### 8.4 告警条

- 通道故障：写入失败（最高优先）→ 安全占空（`通道 N 温度源失效 — 安全占空 70%`）。
- 温度告警：芯片温度里名称含 `PECI` 的探针 ≥ 85 °C（`ALERT_CPU_C`）→ `CPU xx°C 过热`；任意硬盘 ≥ 65 °C（`ALERT_DISK_C`）→ `硬盘 N xx°C 偏高`。没有 PECI 读数时不报 CPU 告警（AMD Tctl 不在此告警条里）。
- 灯效的“状态色”策略的告警输入与告警条用同一个判定函数（CPU/硬盘阈值一致），不会出现“风扇在狂转但灯还说正常”。

### 8.5 笔记本锁

- 启动/每次加载配置后按 SMBIOS 判断机箱：便携设备且未勾选 `allow_laptop_fan_control` 时，进程级 `FAN_CONTROL_LOCKED` 打开——所有通道的 `managed()` 都变成 false，等价于全部 `enabled: false`：不写任何风扇寄存器（曲线/手动/一键/安全兜底全都不写），但所有监测照常。
- 界面顶部出现 `LOCKED` 横幅与说明；点“仍然启用（风险自负）”会把 `allow_laptop_fan_control` 设为 `true` 并保存，立即解锁。也可以直接改 `fantune.json` 后重启。
- CLI `set` 也遵守该锁：锁定状态下打印 `fan control is locked on this machine (portable chassis, not opted in)` 并以退出码 1 结束。
- daemon 热重载配置时会重新套用锁。

### 8.6 配置完整性与 BIOS 原值

- **原子保存**：写 `fantune.json.new` → 把旧的 `fantune.json` 复制为 `fantune.json.bak`（存在时）→ 重命名替换主文件。断电/崩溃不会留下半个文件。
- **加载**：主文件解析失败 → 改名为 `fantune.json.corrupt`（不静默覆盖）→ 尝试 `.bak`，能解析就用它并给出提示；`.bak` 也坏/不存在则用默认配置并明确警告。主文件缺失但 `.bak` 存在且可解析时也会用 `.bak`。
- **自动修复（`sanitize`，只在内存里，直到下次保存）**：补齐/截断到 7 条通道（新补的通道 `enabled: false`）；`interval_ms` 夹到 500–10000；`gaming_temp_offset` 0–20；`server_guard_c` 0–110；`ui_scale` 0.6–2.5；`manual_duty` 0–100；`budget_c` 0–110；`hysteresis_c` 0–20；`ramp_*` 0–1000；`ema_alpha` 0.01–1；曲线点丢弃非有限值、温度夹到 −20..150、占空夹到 0–100、按温度排序、0.01 °C 内的重复点合并；少于 2 个点的曲线恢复成默认 `[[40,40],[70,100]]`。NaN/inf 的输入按各自默认值处理。
- **`fan-tune-originals-<芯片>-<端口:04X>.json`**（Nuvoton）与 **`fan-tune-ite-originals-<芯片>-<端口:04X>.json`**（ITE）：首次接管某通道前抓到的 BIOS 寄存器原值，按芯片+端口分文件。Nuvoton 存 `(mode, pwm_cmd)` 两字节；ITE 的 `IteOriginal`（`pwm_ctrl`、`pwm_ctrl_ext`、`output_mode_enabled`，含 0x13 的 bit）比两字节更丰富。两族都带**机器开机时间戳**（`now − uptime`）：只信任**本次开机**抓到的值——真正的重启（BIOS 重新 POST 初始化芯片）之后旧文件会被忽略；而进程崩溃/重启不改变开机时间戳，sidecar 仍然有效，下一次启动时（GUI 与 daemon 都会执行 `restore_pending` 启动自愈）把上次崩溃遗留的软件模式通道自动交还 BIOS 自动模式。`restore_auto` 写回原值失败时保留记录以便下次重试；从未接管过的通道调用它是无操作，不会写 0。

---

## 9. 配置文件 fantune.json 完整参考

位置：**exe 所在目录**下的 `fantune.json`（与工作目录无关）。不存在时启动用默认值（7 条通道、全部 `enabled: true` / `Auto`，不写任何东西），第一次保存/退出时生成。daemon 运行时监视文件 mtime，变化即热重载；GUI 在面板修改时更新内存并在退出/手动保存时写盘。

JSON 枚举拼写必须完全一致（区分大小写）：

- `mode`：`"Auto"` / `"Manual"` / `"Curve"` / `"Budget"`
- `backend`：`"auto"` / `"winring0"` / `"pawnio"`
- `profile`：`"standard"` / `"gaming"` / `"server"`
- `combine`：`"max"` / `"avg"`

所有未标记 `.bak` 的评论都来自 `src/config.rs` 的 `sanitize` 与默认值。

### 9.1 顶层字段

| 字段 | 默认 | 范围 / 取值 | 说明 |
|---|---|---|---|
| `channels` | 7 条默认通道 | 长度被强制补齐/截断为 7 | 风扇通道数组，见 §9.2。 |
| `interval_ms` | `2000` | 500–10000 | daemon/控制循环间隔（毫秒）。GUI 控制循环也参考它；daemon 睡眠至少 500 ms。 |
| `backend` | `"auto"` | `auto` / `winring0` / `pawnio` | 内核后端偏好。`auto`：**PawnIO 可用就优先 PawnIO**，否则用 WinRing0；`pawnio` 强制先 PawnIO；`winring0` 强制先 WinRing0。两种后端都会尝试，首选失败会试另一个。 |
| `profile` | `"standard"` | `standard` / `gaming` / `server` | 全局控制档案（§5.3）。 |
| `gaming_temp_offset` | `5.0` | 0–20 °C | 游戏档案的温度偏移。 |
| `server_guard_c` | `85.0` | 0–110 °C，0 = 关闭 | 服务器档案的每通道守卫阈值；释放点低 5 °C。 |
| `ui_theme` | `""` | 10 个 id 之一（§4.3） | 空/未知 → 默认 `archive-dark`。纯外观。 |
| `ui_scale` | `1.2` | 0.6–2.5 | 在系统 DPI 之上再乘的全局缩放。 |
| `language` | `""` | `""` / `"zh"` / `"en"` | 界面语言。空 = 跟随系统 UI 语言（中文系统变体 → 中文，其他 → 英文）；未知值按空处理。 |
| `renderer` | `""` | `""` / `"wgpu"` / `"glow"` | 渲染后端偏好（§4.3）。空 = 自动尝试顺序 `wgpu`→`glow` 并保存成功者。 |
| `show_power_estimates` | `true` | bool | 是否显示估算功耗行（实测始终显示）。 |
| `allow_laptop_fan_control` | `false` | bool | 便携机箱上显式允许写风扇（风险自负）。 |
| `first_run_done` | `false` | bool | 点过首启卡的“知道了”后为 true，首启卡不再出现。 |

### 9.2 通道字段（`channels[i]`）

| 字段 | 默认 | 说明 |
|---|---|---|
| `enabled` | 代码默认 `false`；自动生成的新配置为 `true`；随包 `fantune.json` 为 `false` | **是否交给本程序**。`false` = 任何路径都不写（曲线/手动/一键全速静音/安全兜底都不写），完全由 BIOS 控制。`enabled: false` 是最强保护。 |
| `name` | `"Fan"` / 生成时为 `"Fan #i"` | 内部名称，也是没有 `label` 时显示的名字。 |
| `label` | `""` | 面板显示名；空则用 `name`。旧配置没有此字段也能加载。 |
| `mode` | `"Auto"` | `Auto` / `Manual` / `Curve` / `Budget`（§5.1）。 |
| `manual_duty` | `50.0` | 手动模式占空 %（0–100）。 |
| `source` | `"nct:PECI_0 (CPU)"` | 单个温度源 key（旧形式）。`sources` 非空时被忽略，但仍会保留在文件里。 |
| `sources` | `[]` | 额外/替代温度源列表；非空时只用它。所有源都必须可用，任意一个失效整条通道失败。 |
| `combine` | `"max"` | `max`（最烫优先，默认）/ `avg`（已解析源的平均）。 |
| `points` | `[[40.0, 40.0], [70.0, 100.0]]` | 曲线点 `[温度 °C, 占空 %]`；按温度升序，两端夹紧；少于 2 点会恢复默认；线性插值、超出两端取端点值。 |
| `budget_c` | `0.0` | `Budget` 的目标温度上限（0–110）；0 = 未配置，回退成曲线行为。 |
| `hysteresis_c` | `0.0` | 0–20 °C；曲线模式下是下降迟滞，`Budget` 模式下是合格带宽度 `[budget_c − hysteresis_c, budget_c]`。 |
| `ramp_up_pct_s` | `0.0` | 0–1000 %/s，0 = 不限速（Server 档案按 3 封顶）。 |
| `ramp_down_pct_s` | `0.0` | 同上，下降限速。 |
| `ema_alpha` | `1.0` | 0.01–1.0，1 = 不滤波；Server 档案取 `min(值, 0.25)`。 |
| `spin_up` | `false` | 从低占空跨过 20% 时先顶 100% 800 ms。 |
| `protected` | `false` | 只跟自己的曲线/手动设置；一键全速/静音、安全兜底都不动它（给水泵等用）。 |

### 9.3 温度源 key 格式

- `nct:<探针名>`：芯片温度，例如 `nct:PECI_0 (CPU)`、`nct:SYSTIN`；探针名来自芯片路由，实际可用列表以界面下拉/`doctor` 输出为准。
- `gpu:<N>`：显卡 N（稳定索引，§7.3）。
- `nvme:<N>`：硬盘 N（稳定索引：按型号+序列号排序，§7.4）。

配置里写了当前不存在的 key 不会被悄悄忽略：它会作为“无读数”让该通道计数并按 §8 兜底。

### 9.4 `examples/fantune.example.json`

这是作者机器上的一份调好的示例配置（两条曲线跟 `nvme:0`，第 5 通道留空未启用，**不是**水泵预留位；`PUMP` 仪表只是固定读 `fans_rpm[5]` 的界面假设）。**它只是格式与用法示例**：通道角色（哪条通道接机箱扇/冷排/水泵）、`nvme:0` 指的是哪块盘、通道索引都要按你自己的主板与硬盘重新核对（盘位索引是稳定排序后的名次，不是固定的物理口）。不要把水泵设为 `enabled: true` 后套低温曲线；不需要本程序控的水泵请保持 `enabled: false` 或设 `protected: true`。不要直接覆盖你的 `fantune.json`。

### 9.5 失败时的表现

配置文件损坏/被手改坏不会让程序崩溃：见 §8.6。重启生效与热重载：daemon 会热重载，GUI 在上层直接改内存配置。

---

## 10. 命令行参考

`fan-tune.exe <命令>`（不带参数等同 `gui`）；`rgb-tool.exe <子命令>` 见 §11.6。除 `rgb-tool` 外都带 `requireAdministrator` 清单。

| 命令 | 作用 |
|---|---|
| `gui`（默认） | 图形界面；启动时接管硬件。 |
| `tray` | 同 `gui`，窗口初始隐藏；自启任务与退出接班人使用。 |
| `daemon` | 无界面后台控制循环（按 `fantune.json`；只读温度；热重载；日志 `fan-tune.log`）。 |
| `read` | 打印：风扇转速与占空、芯片温度、电压、硬盘温度（经 smartctl）。需要驱动与受支持的芯片。 |
| `set <通道> <占空%>` | 立即把通道设为指定占空（0–100），等 2 秒后读回验证；**不写配置**，也不受当前 GUI/daemon 保护——有控制者在跑时会被它下一次写覆盖。参数非法退出码 2；笔记本锁定退出码 1。 |
| `doctor` | 打印英文诊断报告（见下）。会像 GUI 一样打开驱动并在硬件锁上等待，**请先停掉 GUI/daemon**。 |
| `install` | 注册计划任务 `FanTune`（见 §2.5）。 |
| `uninstall` | 删除计划任务 `FanTune` 与旧名 `FanCurveDaemon`。 |
| `uninstall-driver` | 停止并删除 `FtuneR0`、`FtuneR0B`、`FtuneFan`、`FtuneFanB` 内核服务；PawnIO 不动。 |
| `help` | 打印用法。注意 `src/main.rs` 帮助文本仍写着 `(fan control: Nuvoton NCT6779D..6799D)`，未同步 NCT668x / ITE IT87xx；支持芯片以 §7.2 与 README 为准。 |

### `doctor` 输出内容

1. `== machine ==`：系统/主板厂商型号、BIOS 版本日期、机箱类型（是否 portable、风扇是否被锁）、是否提权（`elevated: no` 意味着 manifest 丢失）、CPU 型号。
2. `== configuration ==`：配置文件路径与加载警告、backend / profile / interval、风扇写锁状态、每条通道的名称/启用/模式/来源/保护。
3. `== ring-0 ==`：PawnIO 是否可用、`environment_hint()` 的具体原因（见 §12.1）、`LpcIO.bin` / `IntelMSR.bin` / `AMDFamily17.bin` / `WinRing0x64.sys` 是否在 exe 旁。
4. `== gpus ==`：后端来源（`Nvml`/`Adl`/`Igcl`/`NvidiaSmi`/`None`）与每张卡的索引、名称、厂商、温度、功耗/上限、占用、风扇、显存。
5. `== drives ==`：存储来源摘要（如 `native-logpage ×2`）与每块盘的索引、型号、序列号后四位、总线、温度及来源、额定最大功耗。
6. `== super i/o ==`：驱动打开失败/芯片未检测时打印原因并结束；成功则打印芯片名、通道数、基址、`support` 行（`experimental (not verified on real hardware)` / `verified on real hardware`）、每通道转速与占空、温度、电压、CPU 功耗（间隔 1.1 秒两次采样）、CPU 温度。

---

## 11. 灯效（ENE 6k7750）

### 11.1 硬件与协议

- 只支持 **ENE 6k7750**：USB `VID_0CF2`，`PID_7750` 或 `PID_7758`，复合设备的 `MI_00` 接口由固件通过 MS OS 描述符绑定到微软 WinUSB，**不需要内核驱动、不需要管理员权限**。打开必须带 `FILE_FLAG_OVERLAPPED`（否则 `WinUsb_Initialize` 返回错误 6）。
- 输出共 4 个：**ARGB 通道 1**（`0xE300`，最多 128 灯珠）、**ARGB 通道 2**（`0xE480`，最多 128 灯珠）、**12V RGB 1**（`0xE600`，单色）、**12V RGB 2**（`0xE603`，单色）。协议为裸 USB 控制传输：读 `bmRequestType 0xC0 / bRequest 0x81`，写 `0x40 / 0x80`，寄存器在 `wIndex`，`wValue` 恒 0。
- LED 缓冲区可读回；`rgb-tool set` 写入后会读回校验，面板渲染只写颜色真的变了的输出（静态色稳态零流量），会话开始时做一次握手读（参考实现每帧重复的握手只做一次）。
- 协议常量来自社区 SignalRGB 插件参考；程序里**没有任何固件/刷写操作**。

### 11.2 配置文件即授权

灯配置是 exe 旁的 `fantune-rgb.json`：**文件不存在就一个字都不写灯**（面板显示“未接管”）。首次使用跑：

```powershell
rgb-tool.exe init          # 创建未校准配置：ARGB1 绿、ARGB2 蓝，便于物理识别
```

（`init` 会拒绝覆盖已存在的文件，除非加 `--force`。）配置损坏时改名为 `.corrupt` 并尝试 `.bak`，都不行则不动灯并提示。灯光配置有独立的原子保存与 `.bak`。

主要字段：`enabled`（总开关；取消勾选后程序不写灯，灯保持当前颜色）、`board`、`max_fps`（0.5–20，默认 5）、`keep_on_exit`（默认 true：退出保留灯色；false：退出时还灯给主板）、`style.brightness` / `style.saturation`、`segments[]`（`name`、`output` 0–3、`first_led`、`leds` 1–128、`shape` = `line`/`ring`、`phase`、`reversed`、`diffusion` = `diffused`/`guide`/`bare`/`solid`、`strategy`、`gain`、`white`、`sat`）、`calibrated`。

策略（界面里对应的名字）：

- `off` 关闭：这一段不归程序管；`static` 固定色；
- `tempcolor` 温度色阶：`cold`/`warm` 颜色随温度在 `t_cold`–`t_warm` 之间过渡；
- `templevel` 温度水位：按 `t_min`–`t_max` 的占比从起点填到终点（环从 `phase` 开始，线从 0 开始；受 `reversed` 影响）；
- `dutycolor` 占空色：跟随某风扇通道占空在 `low`–`high` 间变色；
- `status` 状态色：标准/游戏/服务器/静音/全速/告警 各一色；优先级 **告警 > 全速 > 静音 > 档案**。
- 温度源与风扇曲线同一套 key（`nct:...`、`gpu:N`、`nvme:N`）。`missing` 会在面板提示哪些源读不到；读不到的源不会乱写颜色。

材质（`diffusion`）决定渲染：柔光罩（平滑渐变）、导光条（少而宽的大色块，防串色）、裸灯珠（分块 + 抖动）、整块同色（单色）；`shape`、`phase`、`reversed`、`gain`/`white`/`sat` 用于把效果对齐到真实灯链。

### 11.3 让给校准（哨兵为唯一事实源）

WinUSB 一个接口同时只能被一个句柄占用。GUI 运行时持有控制器，`rgb-tool` 打不开设备。校准流程：

1. 面板 → 灯效 → 勾选 **“让给校准”**：`set_yielded(true)` 先创建哨兵 `fan-tune-rgb-yield.req`（exe 旁），再释放句柄（灯保持当前颜色）；渲染线程看到哨兵存在就不会重新抢回。
2. 跑 `rgb-tool` 的 `read` / `set` / `blocks` / `walk` / `sweep` 等命令，确认链长、方向、相位后把分段写进 `fantune-rgb.json`（`walk` 适合数灯珠和看方向）。
3. 面板取消勾选 “让给校准”：删除哨兵，立刻重新打开控制器并接管（期间 `rgb-tool` 写的颜色会被重绘覆盖，所以先改好配置）。

哨兵文件是唯一事实源：即使 GUI 重启，只要哨兵还在就不会抢设备；删除它才重新接管。`rgb-tool` 发现 GUI 正在运行且灯效已启用时会警告“写入会被下一次渲染覆盖”（`--force` 只是忽略警告，不能越过被占用的 WinUSB 句柄）。

### 11.4 还灯给系统与恢复

- 面板按钮 **“还灯给系统”**（或 `rgb-tool release`）：
  1. 对每个输出写一帧全黑并提交（这是确定生效的部分：灯立刻变黑）；
  2. 尝试向模式寄存器写 `0x00`（退出直控模式；参考插件从未发过这条写，**未经固件验证**，芯片可能忽略——忽略也没关系，黑帧已经完成视觉上的交还）；
  3. 关闭句柄（让其它灯控软件能打开设备）；
  4. 引擎进入挂起（`suspended`）：之后不再写灯，直到 **“恢复灯效”** 按钮调用 `resume` 并重新接管。
- 没有任何句柄时（已让出 / 熔断）调“还灯”只会进入挂起，不写总线。
- 面板会显示 `已交还给系统（主板灯效）`，旁边“恢复灯效”一键恢复。

### 11.5 写入熔断与重试

- 连续 **5 个渲染拍**（`FAILURE_LIMIT`）任一次写入失败 → 进入 `HardDown`：丢弃句柄、停止所有写入，面板显示 `写入连续失败，已停止重试` 与 **“重试”** 按钮。
- “重试”调用 `recover()` 清除熔断，下一拍重新打开设备并重写所有输出（缓存全部失效）。熔断不会因为某一拍偶然成功而自动解除，必须手动重试。
- 失败状态与最近错误文本显示在灯效面板右上；`max_fps` 默认 5、上限 20；默认的 `keep_on_exit = true` 退出时不改灯，取消勾选则退出时执行“还灯”。

### 11.6 `rgb-tool.exe` 子命令

不需要管理员权限；打开失败退出码 3，参数/用法错误退出码 2。除 `read`/`profile`/`help` 外都会打开控制器（`init` 只写配置文件），其中 `set` 写入后还会读回校验。

| 子命令 | 用法与作用 |
|---|---|
| `init [--force]` | 创建未校准的灯光配置（ARGB1 绿 / ARGB2 蓝）；已存在需 `--force`。 |
| `read` | 打印设备路径、状态寄存器、每个输出当前颜色与分段（读回）。 |
| `profile` | 打印 `fantune-rgb.json` 内容与路径。 |
| `set --ch1 RRGGBB [--ch2 RRGGBB] [--twelvev RRGGBB] [--leds N]` | 写静态色并读回校验。 |
| `blocks --ch 1|2 [--size N] [--colors FF0000,...] [--dim N]` | 分块交替上色：看串色/分段边界。 |
| `walk --ch 1|2 [--from 0] [--count 48] [--step-ms 200] [--rgb RRGGBB]` | 逐颗点亮：数灯珠、看方向（灯不再前进的那颗是链尾）。 |
| `sweep [--secs 12] [--fps 20]` | 平滑色扫，用眼睛判断卡不卡，同时打印最慢一帧耗时。 |
| `bench [--frames 50] [--leds 128]` | 实测单个输出的写入成本。 |
| `apply [--cpu 50] [--gpu 60] [--disk 40] [--duty 0:45] [--gaming\|--server\|--alert\|--quiet\|--full]` | 用给定传感器值渲染一次配置里的策略并上灯，验证效果逻辑。 |
| `release`（别名 `exit-direct`） | 还灯给主板（黑帧 + 试写模式 0）。 |
| `help` | 打印用法。 |

---

## 12. 故障排查

### 12.1 驱动打不开 / 启动失败

- 现象：GUI 弹“风扇驱动暂时打不开，已在后台自动重试（每 30 秒一次，最多约 8 分钟）”，日志 `fan-tune-driver.log` 与 `fan-tune-gui.log` 有 `driver open failed (round N)`。**重试期间 GUI 仍未出现、风扇无人控制是正常的**；8 轮（约 8 分钟）仍失败才退出并弹最终错误。daemon 启动重试 30 次、每次间隔 3 秒。
- 交接期间日志出现 `driver open failed (round 1..N)` / `hardware lock held by another controller — waiting` 是正常等待前一个控制者退出，不是故障。
- `environment_hint()` 会直接列出最常见原因：
  1. **没有可用的 PawnIO**（驱动没装，或 exe 旁缺 `LpcIO.bin / IntelMSR.bin` 或 AMD 的 `LpcIO.bin / AMDFamily17.bin`）：去 <https://pawnio.eu> 安装，并确认模块在 exe 旁边。
  2. **内核隔离 / 内存完整性（HVCI）开着**：Windows 拒绝 WinRing0x64.sys；关掉并重启（或改用 PawnIO）。
  3. **智能应用控制处于强制状态**：拦截 WinRing0x64.sys；关闭或改用 PawnIO（评估模式只记录不拦截，不会报此条）。
  4. **AMD 机器缺 `AMDFamily17.bin`**：风扇控制不受影响，但读不到 CPU 温度/功耗；跑 `tools/fetch-driver-assets.ps1` 补齐。
  5. **`WinRing0x64.sys` 文件不见了**（被 Defender 隔离）：在 Defender“保护历史记录”里恢复并加排除，或改用 PawnIO。
- 强杀进程后内核驱动可能短暂卡住：等几分钟自愈，或重启电脑（真正的重启；Windows 快速启动会把内核状态原样存盘，反复异常时可在电源管理里关闭快速启动）。不要用 `taskkill` / `schtasks /End` 反复强杀。
- 驱动服务切换：`install_and_open` 每轮会先在硬件锁上等；WinRing0 服务打不开时会尝试 `FtuneR0`，第 9 轮起换 `FtuneR0B`，第 4 轮会停掉外来残留的 WinRing0 服务（`R0FanControl`、`WinRing0`、`WinRing0x64`、`R0LibreHwMonitor` 以及旧的 `FtuneFan*`）。

### 12.2 芯片相关

- **检测不到支持的芯片**：GUI 弹错误并把硬件交给 headless daemon（若可启动）后退出；`doctor` 的 `chip: not detected — ...` 会给出 Nuvoton 与 ITE 两边的错误（读到的 id/rev、ITE 探测失败原因或 BAR 校验失败原因）。没有受支持的芯片时风扇控制不可用，监测读取不受影响但 GUI 不开风扇会话。
- **检测到但被拒绝**：报芯片名与原因（只读 / id 歧义），不会写寄存器。
- **实验性芯片**：ITE IT87xx 与 NCT668x 的 GUI 顶栏、daemon 日志、CLI 和 `doctor` 的 `support` 行都会标明「未在真机验证」；使用前先以 `doctor` 的读数是否合理为准。
- **多出来的通道**：芯片可写通道数之外的通道一律拒绝写入，所以 5/6 风扇芯片的第 6/7 通道不会误写别的功能。

### 12.3 温度/风扇异常

- **没有 CPU 温度**：Intel 看驱动是否可用；AMD 看是否缺 `AMDFamily17.bin`（见 §12.1）；PECI 槽位可能被 BIOS 路由到别的探针或读数为 0 被过滤（CPU 侧探针 ≤ 0 °C 丢弃）。
- **通道进安全占空（70%）**：看告警条与 `fan-tune.log` / `fan-tune-gui.log` 的 `source ... is stale / has no reading` 日志；确认曲线用的 `gpu:N` / `nvme:N` 是否存在、smartctl 是否工作、显卡后端是否起来。源恢复后自动退出安全模式。
- **“写入失败：风扇未受控制”**：连续 3 次写被硬件拒绝；检查驱动状态、硬件锁是否被别的程序占着；恢复成功后标志自动清除。
- **没有硬盘温度**：原生读取失败时需装 smartmontools 并设置 `FANTUNE_SMARTCTL`；`read` 命令的硬盘行只走 smartctl。原生识别出但某块盘没温度时，检查是否 NVMe 协议查询被拒绝（会自动尝试温度 property 与 smartctl）。
- **没有显卡数据**：确认后端是否支持（NVIDIA 需 NVML 可用或 nvidia-smi；AMD 需 ADL；Intel 独显 IGCL 未验证）；`doctor` 会打印 `source` 与每卡字段。
- **首启能力卡某项显示 `–`**：对应读取路径不可用（例如无 PECI、无显卡后端、无中文字体）；不是致命错误，按提示装字体/驱动即可。

### 12.4 窗口/托盘/交接

- 关闭窗口只是隐藏到托盘，不是退出；真正退出用托盘菜单“退出（后台守护自动接管）”。托盘左键唤出面板；若托盘无响应，看 `fan-tune-gui.log` 是否有 `tray UIPI filter`（提权进程需要显式放行 explorer 的低权限消息）。
- 双击没反应但托盘有图标：已有实例在运行，第二次启动会尝试把已有窗口唤到前台。
- 退出后短暂没有控制者：属正常交接窗口（新 `tray` 等锁）。不要手动同时启动两个控制者（GUI + 手动 `daemon`）；正常路径有锁保护，但没必要制造竞争。

### 12.5 配置与日志

- `fantune.json.corrupt` 出现：原文件解析失败已被保留；使用了 `.bak` 或默认值（日志/弹窗里有明确提示）。修好 JSON 或从 `.bak` 复制回来。**不要直接把旧 `.bak` 删了**——曲线是唯一不能重建的数据。
- 日志位置：`fan-tune-gui.log` / `fan-tune-driver.log` 在 exe 旁；`fan-tune.log` 在 daemon 的工作目录（自启任务下即 exe 目录）。都按 512 KB 轮转为 `*.log.old`。
- 提交问题时附上 `fan-tune.exe doctor` 的完整输出（先停掉 GUI/daemon 让 doctor 能拿到硬件锁）。输出是英文，便于粘贴。

### 12.6 灯效

- **rgb-tool 打不开设备**：GUI 正持有唯一的 WinUSB 句柄 → 先在面板勾“让给校准”，或关闭 GUI 的“接管灯光”；确认 `fantune-rgb.json` 存在（否则先 `rgb-tool init`）；设备不在时看是否 `VID_0CF2 / PID_7750/7758`。
- **“写入连续失败，已停止重试”**：连续 5 拍写失败后熔断；检查 USB 连接/设备管理器，然后点“重试”。
- **点“还灯给系统”灯没变化**：黑帧步骤失败时会有错误提示；若黑帧成功但主板灯效没恢复，说明模式寄存器 0 的写不生效（该写未经原厂验证），重启一次即可让主板重新接管。
- **校准后颜色顺序不对/只亮一半**：`walk` 确认链尾与方向，改 `first_led`、`leds`、`reversed`、`phase`、`shape`；未校准配置会按 128 灯珠铺满整条链。
- **退出后灯被改回**：`keep_on_exit` 为 false 时退出会还灯；保持 true 可保留最后颜色。

---

## 13. 构建与测试

### 13.1 两种工具链

- **MSVC（默认，推荐）**：`build.rs` 在 `CARGO_CFG_TARGET_ENV=msvc` 时找 Windows SDK 的 `rc.exe`（`Windows Kits\10\bin\<ver>\x64\rc.exe`，按版本从新到旧）和 MSVC 的 `cvtres.exe` / `lib.exe`（通过 `vswhere` 找最新 VC Tools），把 `src/app.manifest`（`requireAdministrator`）编译成 `app_resource.lib`。不需要额外重嵌步骤。需要装有 C++ 工具负载的 Visual Studio Build Tools 和 Windows SDK。
- **GNU（实验）**：用 mingw64 的 `windres` + `ar` 生成 `libapp_resource.a`；因为 MinGW 链接器会追加自己的 asInvoker 清单，**每次构建后必须运行** `./update_manifest.ps1` 用 Win32 `UpdateResource` 把 `requireAdministrator` 写回去；然后用 `tools/verify-manifest.ps1` 校验返回 `requireAdministrator`。
- 两种工具链都会把 `driver/` 里的运行资产复制到 `target/<profile>/`（缺文件只警告并提示 fetch 脚本）；**测试二进制不链接提权清单**，所以 `cargo test` 能从普通 shell 启动。`rgb-tool.exe` 从不带提权清单。

### 13.2 步骤

```powershell
# 1. 检查环境（注意：check-build-env.ps1 目前仍按 GNU 工具链检查；
#    MSVC 用户看到缺 windows-gnu / windres / ar 的提示可忽略，
#    只要 Rust MSVC 工具链 + VS Build Tools + Windows SDK 齐全即可）
powershell -ExecutionPolicy Bypass -File tools/check-build-env.ps1

# 2. 下载 PawnIO 模块（LpcIO.bin / IntelMSR.bin 必需；AMDFamily17.bin 可选）
#    固定 LibreHardwareMonitor v0.9.5 tag 并做 SHA-256 校验；WinRing0x64.sys 不会自动下载
powershell -ExecutionPolicy Bypass -File tools/fetch-driver-assets.ps1

# 3. 构建
cargo build --release --bin fan-tune --bin rgb-tool
# GNU 工具链额外：./update_manifest.ps1

# 4. 校验提权清单
powershell -File tools/verify-manifest.ps1 -Exe target/release/fan-tune.exe

# 5. 测试（无需管理员/硬件；286 个 `#[test]`，另有 2 个 `#[ignore]` 只读实机检查）
cargo test --locked
# 可选，真实 NVIDIA 驱动 / 本机存储栈只读验证：
cargo test nvml_live -- --ignored --nocapture
cargo test storage_live -- --ignored --nocapture
```

### 13.3 CI 与发布包

`.github/workflows/ci.yml`：

- **msvc（主线）**：checkout → `fetch-driver-assets.ps1` → 拉取 `PawnIO_setup.exe`（钉住 namazso/PawnIO.Setup 的 2.2.0 资产并校验 SHA-256）→ `cargo test --locked` → `cargo build --locked --release --bin fan-tune --bin rgb-tool` → `verify-manifest.ps1` → 打包 `dist/fan-tune-windows-x64.zip` 与 `dist/SHA256SUMS.txt` → 上传 artifact `fan-tune-windows-x64`。
  - zip 内容：`fan-tune.exe`、`rgb-tool.exe`、`LpcIO.bin`、`IntelMSR.bin`、`AMDFamily17.bin`、`PawnIO_setup.exe`（原样分发的官方安装器）、`fantune.json`（仓库根的中性默认）、`LICENSE`、`README.md`、`USAGE.zh-CN.md`、`NOTICE.md`、`PAWNIO-MODULES-LICENSE.txt`、`LGPL-2.1.txt`、`GPL-2.0.txt`、`THIRD-PARTY-CRATES.md`、`CHANGELOG.md`、`LHM-LICENSE`（MPL-2.0 全文，仅适用于 NOTICE 中列出的 LibreHardwareMonitor 移植部分）；**不含 `WinRing0x64.sys` 与 `driver/*.gz`**。打包脚本用 `RUNNER_TEMP` 下的平铺暂存目录再 `Compress-Archive`，保证文件落在 zip 根目录。
  - `SHA256SUMS.txt` 记录 zip 的小写 SHA-256。
- **gnu（实验，`continue-on-error: true`）**：安装 `stable-x86_64-pc-windows-gnu` 并把 `C:\msys64\mingw64\bin` 加入 PATH；测试、构建，再 `./update_manifest.ps1` + `verify-manifest.ps1`。
- **release**：仅 `v*` 标签触发，依赖 msvc；下载 artifact，`gh release create/upload` 发布 zip 与 `SHA256SUMS.txt`。

---

## 14. 文件布局

### 14.1 exe 所在目录（运行时）

| 文件 | 说明 |
|---|---|
| `fantune.json` | 主配置（中性默认随包）。 |
| `fantune.json.bak` | 上一版配置。 |
| `fantune.json.corrupt` | 解析失败时被挪走的坏文件。 |
| `fantune.json.new` | 保存时的临时文件（成功后改名）。 |
| `fan-tune-originals-<芯片>-<端口>.json` / `fan-tune-ite-originals-<芯片>-<端口>.json` | BIOS 风扇寄存器原值（Nuvoton / ITE 各一套，按芯片+端口命名；只信任本次开机抓到的值，进程重启后由 `restore_pending` 启动自愈交还 BIOS）。 |
| `fantune-rgb.json` | 灯光配置（存在即授权写灯）；`.bak` / `.corrupt` / `.new` 同理。 |
| `fan-tune-hardware.lock` | 单控制者独占锁（0 字节；谁打开谁控制）。 |
| `fan-tune-gui.log` / `fan-tune-gui.log.old` | GUI/tray 日志（512 KB 轮转）。 |
| `fan-tune-driver.log` | 驱动后端与重试日志。 |
| `fan-tune.log`（daemon 工作目录） | daemon 日志（512 KB 轮转）。 |
| `fan-tune-daemon-stop.req` | GUI 让 daemon 退出的哨兵。 |
| `fan-tune-gui-stop.req` | 维护性停止 GUI 的哨兵（只认本次启动后写的新文件）。 |
| `fan-tune-rgb-yield.req` | 灯效“让给校准”哨兵（唯一事实源）。 |
| `fan-tune-task.xml` | `install` 写出的计划任务 XML。 |
| `fan-tune-running.exe` | 旧版改名更新的残留，启动时自动清理。 |
| `LpcIO.bin` / `IntelMSR.bin` / `AMDFamily17.bin` | PawnIO 模块（随包/由 fetch 脚本取得）。 |
| `WinRing0x64.sys` | 可选兜底驱动（不随包；需自备）。 |
| `fonts/` | 可选：放置 CJK 字体文件（优先使用 8 个候选名之一）。 |

### 14.2 仓库结构（源码）

| 路径 | 内容 |
|---|---|
| `src/main.rs` | 命令行、daemon、计划任务、`doctor`。 |
| `src/config.rs` | 配置模型/默认值/修复/备份/笔记本锁。 |
| `src/algo.rs` | 曲线引擎、迟滞/限速/EMA、Budget、Server 守卫、档案。 |
| `src/control.rs` | GUI/daemon 共用的单次控制 `ControlPass`、新鲜度、安全占空、写失败。 |
| `src/nct.rs` | Nuvoton NCT677x / NCT668x 寄存器表、检测、通道数、BIOS 原值侧车。 |
| `src/chip.rs` | 统一 SuperIO `Chip` 句柄（Nuvoton 或 ITE），CLI、daemon、GUI、`doctor` 共用。 |
| `src/ite.rs` | ITE IT87xx 寄存器表、检测、通道数、BIOS 原值。 |
| `src/driver.rs` | PawnIO/WinRing0 后端、硬件锁、服务管理、环境诊断。 |
| `src/cpu.rs` | Intel 核心温度 / AMD Zen Tctl。 |
| `src/gpu.rs` | NVML → ADL → IGCL → nvidia-smi、稳定显卡索引。 |
| `src/power.rs` | RAPL CPU 功耗与整机估算。 |
| `src/nvme.rs` | 原生存储读取、smartctl 兜底、稳定盘位。 |
| `src/smbios.rs` | SMBIOS 机箱/主板/BIOS/内存信息。 |
| `src/telemetry.rs` | 带独立时间戳的 GPU/硬盘/功耗采样线程。 |
| `src/i18n.rs` | 界面语言选择与中→英字符串表。 |
| `src/ui/` | egui 界面（`mod.rs`）、设计令牌与配色（`theme.rs`）、Geist Mono 字体。 |
| `src/rgb/` | ENE 6k7750 传输/控制器/效果/配置。 |
| `src/bin/rgb-tool.rs` | 免提权灯效校准/诊断 CLI。 |
| `tools/` | `check-build-env.ps1`、`fetch-driver-assets.ps1`、`verify-manifest.ps1`。 |
| `driver/` | PawnIO 模块许可与 `README.md`（资产来源、`.gz` 待清理说明）；运行时二进制资产（不入 git）。 |
| `docs/budget-mode-design.md` | Budget 模式设计文档。 |
| `docs/dev/chip-upstream-notes.md` | LibreHardwareMonitor 上游资料笔记（ITE IT87xx / NCT668x 寄存器表）。 |
| `examples/fantune.example.json` | 示例配置（来自作者机器，需自行核对）。 |
| `refs/vendor/` | 参考源码（LibreHardwareMonitor、SignalRGB 插件等）。 |
| `.github/workflows/ci.yml` | CI 与发布打包。 |

---

## 15. 第三方组件与许可

fan-tune 本体为 **MIT** 许可（见 `LICENSE`）。第三方素材与各自条款完整列在 **`NOTICE.md`**，要点：

- **LibreHardwareMonitor（MPL-2.0）**：寄存器表（`Nct677X.cs` / `IT87XX.cs` / `LpcIO.cs` / `RawSuperIoRegister.cs`，master @ 7da52322f125211eb1a0f2a57b09dcb73333a1b1）、PawnIO 协议、AMD SMN/Tctl 解码、RAPL 单位解码、ADL/IGCL 绑定移植/参考自其源码；涉及 `src/nct.rs`、`src/ite.rs`、`src/driver.rs`、`src/cpu.rs`、`src/power.rs`、`src/gpu.rs`，**这些移植部分**的条款为 MPL-2.0（全文随包为 `LHM-LICENSE`、仓库内 `refs/vendor/LHM-LICENSE`），fan-tune 其余代码仍为 MIT（`LICENSE`）。
- **PawnIO 模块（LGPL-2.1）**：`LpcIO.bin`、`IntelMSR.bin`、`AMDFamily17.bin`，见 `driver/PAWNIO-MODULES-LICENSE.txt`；源码库不跟踪二进制，由 `tools/fetch-driver-assets.ps1` 从 LibreHardwareMonitor v0.9.5 下载并校验 SHA-256。PawnIO 驱动本身不随包分发，可自行从 <https://pawnio.eu> 安装，或运行原样附带的 `PawnIO_setup.exe`（`-install -silent`，退出码 0/3010）；专有再分发边界见 `driver/PAWNIO-MODULES-LICENSE.txt`。
- **WinRing0x64.sys（OpenLibSys 1.2.0，BSD 风格）**：仅可选兜底后端使用；不随包、不自动下载（Windows 封禁、Defender 会报毒）；仅供了解协议的头文件在 `refs/vendor/OlsIoctl.h`。`driver/` 下另有两个带多余 `0xFF` 头的 `.gz` blob，来源未确认、待清理，不随包分发（见 `driver/README.md`）。
- **ENE 6k7750 协议**：来自社区 SignalRGB 插件（`refs/vendor/Maxsun_ENE_Chip_6k7750.js`），**无许可声明**；只转录少量寄存器地址与命令字节等协议常量，插件代码不编译、不随包，风险与依据见 `NOTICE.md`、`refs/vendor/Maxsun-README.md`。
- **Geist Mono（OFL-1.1）**：内嵌于 `src/ui/fonts/`，许可 `src/ui/fonts/OFL.txt`。
- **Rust crate 依赖**：`Cargo.lock` 的 462 个 crate（直接依赖均为 MIT OR Apache-2.0）概览与 `cargo about` / `cargo deny` 生成清单的方法见 `THIRD-PARTY-CRATES.md`。
- `refs/vendor/` 里的上游文件仅作参考，不参与编译。

---

## 16. 注意事项

- 不要同时手动运行两个控制者（例如又开 GUI 又命令行跑 `daemon`）；正常路径已由硬件锁与哨兵保护，但没必要制造竞争。
- 控速有风险：错误的通道/寄存器映射可能让风扇停转或常满。首次在某台机器上使用，先确认 `doctor` 的芯片/通道/温度读数合理，再逐条通道启用；水泵等关键部件用 `enabled: false` 或 `protected: true` 保护。
- 不要用强杀代替正常退出/维护哨兵；不要在系统更新或驱动安装进行中反复重启程序。
- 从 v0.1.0 升级不要沿用旧 `fantune.json`（作者个人配置）；使用当前版本的中性默认重新配置。
- 灯效与其它灯控软件（SignalRGB、主板灯控等）不要同时接管同一个控制器；需要交给其它软件时用“还灯给系统”或“让给校准”，或者重启。
- 本程序不提供任何硬件超频、风扇曲线之外的控制或固件刷写功能。
