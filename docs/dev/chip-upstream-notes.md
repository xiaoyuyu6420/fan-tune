# LibreHardwareMonitor 上游资料笔记：ITE IT87xx / Nuvoton NCT668x

> 抓取日期：2026-12-24
> 上游：<https://github.com/LibreHardwareMonitor/LibreHardwareMonitor>
> 基准：`master` @ `7da52322f125211eb1a0f2a57b09dcb73333a1b1`（`git ls-remote` 实查；已用该 commit 的 raw.githubusercontent.com 内容与 master 内容做 sha256 对比，一致）
>
> 路径更正：任务里给的 `.../Hardware/Motherboard/SuperIO/ITE/IT87XX.cs`、`.../SuperIO/Nuvoton/Nct677X.cs` 在现行 master 里不存在。GitHub tree API 全量列目录后，实际路径在 `LibreHardwareMonitorLib/Hardware/Motherboard/Lpc/` 下，文件名分别是 `IT87XX.cs`、`Nct677X.cs`。
>
> **行号基准要分清**：本文所有 **LHM 上游** 行号按 master @ `7da52322...`；所有 `src/...` 行号按本仓库 HEAD `41d264b69eadda195947c155ce03012fa7b52c1f`；`refs/vendor/...` 是 LHM 0.9.5 的旧副本，**不是**同一份源码（见文首复核 R6）。

## 抓取与校验记录

- `git ls-remote https://github.com/LibreHardwareMonitor/LibreHardwareMonitor.git refs/heads/master` → `7da52322f125211eb1a0f2a57b09dcb73333a1b1\trefs/heads/master`
- `curl -sS https://raw.githubusercontent.com/LibreHardwareMonitor/LibreHardwareMonitor/7da52322f125211eb1a0f2a57b09dcb73333a1b1/LibreHardwareMonitorLib/Hardware/Motherboard/Lpc/IT87XX.cs | sha256sum` → `1f3c8d22d287e8e24d0d0dc42f745b5e8b8665c7ba117f18218d71b20227eba4 *-`；本地下载的 master 版 `sha256sum .../Lpc/IT87XX.cs` → 同值。
- GitHub tree API `GET /repos/LibreHardwareMonitor/LibreHardwareMonitor/git/trees/master?recursive=1`：全量路径里没有 `.../SuperIO/ITE/`、`.../SuperIO/Nuvoton/`；实际是 `LibreHardwareMonitorLib/Hardware/Motherboard/Lpc/IT87XX.cs` 与 `.../Lpc/Nct677X.cs`。
- 本地复核（2026-12-24，复核员指出后重跑）：`git rev-parse HEAD` → `41d264b69eadda195947c155ce03012fa7b52c1f`；`wc -l refs/vendor/Nct677X.cs` → `1380`；`sha256sum refs/vendor/Nct677X.cs` → `f7bc74b760fbc8935f18d686b77abb4dc56ca531b4a490cfe55cbd8d2be3cf92`；同 commit 拉取的 `Nct677X.cs`（/tmp 下）`wc -l` → `1641`、`sha256sum` → `2ebd862e7f6922721f0351f63cad5664eb6ad6713e7f4c0e7a27379e27c7b049`；`rg -n "enum Chip" src` → 无输出（exit 1）；`rg -n "NCT6687DR_REG|CF8|FAN_CFG|FAN_ENGINE" refs/vendor/Nct677X.cs` → 无输出（exit 1）。

## 复核修正（2026-12-24，前置必读：与本地仓库对照后必须改）

复核员指出笔记与本地 `src/` 现状有冲突。下面 6 条是本轮实查后的修正结论。**现有的 `ChipSpec` 和 `FAN_COUNT = 7` 都只是 NCT6779D..NCT6799D 的私有假设，不能直接承接 ITE / NCT668x。**

### R1. NCT6686D 在本地识别表里被误判为 ambiguous（开工前必须改）

- **上游事实**：master `LpcIO.cs` 的 `DetectWinbondFintek()` 中，id=0xD4 的 `case 0x40:` / `case 0x41:` 只有一个结果 `Chip.NCT6686D`（`LpcIO.cs` L375-406，具体 L399-403）。
- `Chip.NCT6796DS` 不在 0xD4 分支：它在 id=0xD8 / revision 0x02 分支，靠主板型号区分：`Model.X870E_NOVA_WIFI or Model.B650M_HDV_M_2 => Chip.NCT6796DS`，否则 `Chip.NCT6799D`（`LpcIO.cs` L431-439，具体 L437-438）。
- **本地现状**：`src/nct.rs:192-193` 把 `0xD4/0x40`、`0xD4/0x41` 两种 `ChipMatch` 都指向 `SP_AMBIGUOUS`，注释 `// 6686D / 6796DS`；`src/nct.rs:125-140` 的 `SP_AMBIGUOUS` 文案是“与另一颗不同芯片同 id/rev”；`README.md:41`、`USAGE.zh-CN.md:281` 也把 `NCT6686D` 列为“id/revision 歧义、拒绝驱动”。
- **结论**：这是本地旧表的误判。不改 `src/nct.rs:192-193`，NCT6686D 永远进不了 `usable` 分支。修法：把这两行改为 NCT6686D 的 spec（需要新建），并同步 `README.md:41` / `USAGE.zh-CN.md:281` 的歧义名单；`0xD8/0x02`（6799D / 6796DS）保持单独的歧义判断，不要混在一起。

### R2. 统一接口不存在；`ChipSpec` 装不下 ITE / NCT668x

- 实查 `rg -n "enum Chip" src` → 无输出（exit 1）；本仓库没有统一的 `enum Chip`。现有是 `src/nct.rs:17-39` 的 `ChipSpec`、`src/nct.rs:170-197` 的 `CHIPS`、`src/nct.rs:266` 的 `pub struct Nct<D>`。
- `ChipSpec` 只有 `name / usable / note / fans / rpm / pwm_out / pwm_cmd / mode / temps / voltages`（`src/nct.rs:17-39`），缺少：access kind（`BankedIndexedIo` / `IndexedIo` / `NuvotonEsio`，以及 ITE 的配置端口进入/退出路径）、`Controls` 长度、`_hasExtReg`、`_bankCount`、`_requiresBankSelect`、`ValidateSelectedRegister`、`voltageGain`、16-bit tach 开关。
- `temps` 是必须带 `source_reg` 的 4 元组 `[(u16, u16, i32, u16)]`（`src/nct.rs:36`）；NCT668x 是固定温度表（`new TemperatureSourceData(null, 0x100) ...`，`Nct677X.cs:522-535`），没有 source reg，套不进这个结构。
- 而且 `read_reg_cached()` / `write_reg_cached()`（`src/nct.rs:495-520`）把访问路径写死为写 `0x4E` 到 `port+5`、再写 bank 到 `port+6`（NCT677x 的 BankedIndexedIo）；NCT668x 的 NuvotonEsio（`base+0x04` page、`base+0x05` idx、`base+0x06` data）和 ITE 的 IndexedIo（`base+0x05/06`、没有 0x4E bank）都走不了。
- **结论**：开工前必须先定义 `enum`（芯片/系列）+ `access kind` + 扩展字段（以及 `temps` 双形态）；否则“统一 enum”只是两个私有大类。

### R3. `FAN_COUNT = 7` 是编译期常量，NCT668x 的 17 个 Fans 会越界

- `pub const FAN_COUNT: usize = 7`（`src/nct.rs:13`）贯穿全项目：`NctReading.fans_rpm / controls_pct` 是 `[Option<f32>; FAN_COUNT]`（`src/nct.rs:321-322`）；`read_all()` 按 `0..self.spec.fans` 下标写入（`src/nct.rs:673-703`）。
- 其他写死处：`src/ui/mod.rs:456-462`（`[Option<f32>; 7]` / `[bool; 7]`）、`src/ui/mod.rs:1853-1856`（`[None; 7]` / `[false; 7]`）、`src/ui/mod.rs:1344-1356`；`src/control.rs:145-154`、`242-269`、`513-515`；`src/config.rs:418-424`、`458`。
- 上游 NCT6683D/6686D/6687D 是 `Fans = new float?[17]`（`Nct677X.cs:506`；本笔记 B3），照现状 `read_all()` 会越界 panic。
- **结论**：接 NCT668x 前必须先把 `FAN_COUNT` 策略定下来：改为 `MAX_CHANNELS` / `Vec`，或定义明确的截断规则（例如最多 8 路控制 + 17 路转速的长度分开），否则不要改 `SP_EC_SPACE` 为 `usable`。

### R4. 既有 BIOS 原值存档 `(u8,u8)` 装不下 ITE 的恢复状态

- 现有 `src/nct.rs:274` 的 `initial` 是 `[Option<(u8,u8)>; FAN_COUNT]`；`OriginalsFile`（`src/nct.rs:882-890`）的 `orig` 是 `Vec<Option<(u8,u8)>>`；`set_control_raw()`（`src/nct.rs:775-788`）就保存/使用这两个字节（NCT6779D..6799D 的 `(mode, pwm_cmd)`）。
- ITE 恢复需要：`FAN_PWM_CTRL_REG[index]`（含 bit7 自动位）、`FAN_PWM_CTRL_EXT_REG[index]`、`index < 3` 的 `FAN_MAIN_CTRL_REG (0x13)` 原 bit、以及 `_restoreDefaultFanPwmControlRequired[index]` 状态（`IT87XX.cs:600-650`、`320-342`；`RestoreDefaultFanPwmControl` 按这些还原）。
- **结论**：沿用两字节会把 ITE 的“BIOS 原值”存错，`restore_auto` 会写坏。需要新存档结构（按芯片系列区分，并带 chip 身份/版本），且要考虑 NCT6687DR 等不同恢复流程。

### R5. 写入通道上限必须用 `Controls.Length`，不是 `Fans.Length`

- 上游 `SetControl` 对越界 `index >= Controls.Length` 直接 `throw new ArgumentOutOfRangeException`（`Nct677X.cs:693-694`；`IT87XX.cs:313-314` 同）。
- 本笔记 A2 表里的 `Fans` 与 `Controls` 长度不同：IT8686E/IT8688E 是 `6 → 5`、IT8613E `5 → 4`、default `5 → 3`（`IT87XX.cs:118-232`，具体 `IT87XX.cs:162-167`、`169-174`、`120-125`、`226-231`）；NCT6683D/6686D/6687D 是 `17 → 8`（`Nct677X.cs:506-507`，本笔记 B3）。
- **本地现状**：`src/nct.rs:760`、`797` 的护栏只用 `self.spec.fans`，没有 `controls` 长度；照它写会把写请求发到 LHM 都不暴露的通道。
- **结论**：新增 `controls: usize`（或等价字段），`set_control_raw` / `restore_auto` / UI 可写通道数一律以 Controls 数封顶，Fans 只用于读数数组（并注意 R3 的 17 槽）。

### R6. 引用基准：`refs/vendor` 是 LHM 0.9.5，不是本笔记的 master

- 本笔记所有 LHM 行号/逻辑基于 master @ `7da52322f125211eb1a0f2a57b09dcb73333a1b1`（`Nct677X.cs` 1641 行，sha256 `2ebd862e7f6922721f0351f63cad5664eb6ad6713e7f4c0e7a27379e27c7b049`）。
- 本地 `refs/vendor/Nct677X.cs` 不是同一份：`src/nct.rs:4` 写明 `Register maps ported from LibreHardwareMonitor Nct677X.cs / LpcIO.cs (0.9.5)`；实查 `refs/vendor/Nct677X.cs` 1380 行、sha256 `f7bc74b760fbc8935f18d686b77abb4dc56ca531b4a490cfe55cbd8d2be3cf92`；且 `rg -n "NCT6687DR_REG|CF8|FAN_CFG|FAN_ENGINE" refs/vendor/Nct677X.cs` → 无输出（exit 1）。
- 具体差异示例：0.9.5 `refs/vendor/Nct677X.cs:69` 的 NCT6687DR `FAN_PWM_COMMAND_REG` 是 `0xBE0,0xC70,...`，master（`Nct677X.cs:112`）是 `0x8E9,0x265,...`；0.9.5 没有 master `Nct677X.cs:27-38` 的 NCT6687DR 握手常量。
- **结论**：实现或评审引用 LHM 时必须写成 master commit `7da52322...` 的路径/行号（raw URL 带 commit），不要写成 0.9.5 / `refs/vendor` 的行号；两者不可逐条互对。要与 `refs/vendor` 对照时只对照 0.9.5 的部分并单独标注。

## 0. 文件别名（引用里的文件名 → 仓库路径）

| 本文简称 | 仓库路径 |
|---|---|
| `IT87XX.cs` | `LibreHardwareMonitorLib/Hardware/Motherboard/Lpc/IT87XX.cs` |
| `Nct677X.cs` | `LibreHardwareMonitorLib/Hardware/Motherboard/Lpc/Nct677X.cs` |
| `LpcIO.cs` | `LibreHardwareMonitorLib/Hardware/Motherboard/Lpc/LpcIO.cs` |
| `Chip.cs` | `LibreHardwareMonitorLib/Hardware/Motherboard/Lpc/Chip.cs` |
| `LpcPort.cs` | `LibreHardwareMonitorLib/Hardware/Motherboard/Lpc/LpcPort.cs` |
| `ISuperIO.cs` | `LibreHardwareMonitorLib/Hardware/Motherboard/Lpc/ISuperIO.cs` |
| `RawSuperIoRegister.cs` | `LibreHardwareMonitorLib/KernelDriver/RawSuperIoRegister.cs` |
| `PawnIo/LpcPort.cs` | `LibreHardwareMonitorLib/KernelDriver/PawnIo/LpcPort.cs` |
| `Hawk/LpcPort.cs` | `LibreHardwareMonitorLib/KernelDriver/Hawk/LpcPort.cs` |
| `Hawk/SuperIoRegister.cs` | `LibreHardwareMonitorLib/KernelDriver/Hawk/SuperIoRegister.cs` |
| `SuperIOHardware.cs` | `LibreHardwareMonitorLib/Hardware/Motherboard/SuperIOHardware.cs` |

引用约定：`来源：文件名 → 方法/常量名，Lx-Ly`。LHM 文件行号来自 master commit `7da52322...`；`src/...` 行号来自本仓库 HEAD `41d264b...`；`refs/vendor/...` 是 LHM 0.9.5 旧副本，只作旧版对照，不能与 master 行号互对（见 R6）。

> 关于两种驱动后端：`PawnIo/LpcPort.cs` 显式写出了配置模式与端口读写字节序列；`Hawk/LpcPort.cs` 的 `EnterConfigurationMode()` 只是记下 `SuperIoConfigurationMode`（L51-55），实际交给 BlackSharp 驱动的 `MainboardChipConfigurationMode.IteLegacy/WinbondNuvotonFintek`（L246-266）。要照抄序列时以 `PawnIo/LpcPort.cs` 为准，Hawk 文件里没有字节级实现。

---

# A. ITE IT87xx（`IT87XX.cs`）

## A1. 配置模式：两组端口、进入 / 退出序列

### 端口对与枚举顺序

- 两组固定端口：`REGISTER_PORTS = { 0x2E, 0x4E }`、`VALUE_PORTS = { 0x2F, 0x4F }`。
  `来源：LpcIO.cs → REGISTER_PORTS / VALUE_PORTS，L940-942`
- `LpcPort` 构造时按 `registerPort == 0x2E ? 0 : 1` 调用 `_lpcPort.SelectSlot(...)`；`SelectSlot` 的落点是 `_registerPort = slot == 0 ? 0x2E : 0x4E`、`_valuePort = _registerPort + 1`（即 0x2F / 0x4F）。
  `来源：LpcPort.cs → LpcPort()，L16-22；PawnIo/LpcPort.cs → SelectSlot()，L14-20；Hawk/LpcPort.cs → SelectSlot()，L28-32`
- `Detect()` 对两组端口**依次**尝试 `DetectWinbondFintek` → `DetectIT87` → `DetectSmsc`，前一个返回 true 就 `continue`。
  `来源：LpcIO.cs → Detect()，L82-99`
- `DetectIT87()` 只接受这两个寄存器端口（`RegisterPort is not 0x2E and not 0x4E` 直接 return false）。
  `来源：LpcIO.cs → DetectIT87()，L609-614`

### 进入：IteLegacy（4 次写 REGISTER_PORT）

`PawnIo/LpcPort.cs → EnterConfigurationMode()，L40-45`：

1. 写 `REGISTER_PORT` ← `0x87`
2. 写 `REGISTER_PORT` ← `0x01`
3. 写 `REGISTER_PORT` ← `0x55`
4. 写 `REGISTER_PORT` ← `0x55`（当端口组是 0x2E/0x2F）或 `0xAA`（当端口组是 0x4E/0x4F）

来源：`PawnIo/LpcPort.cs → EnterConfigurationMode()，L40-45（SuperIoConfigurationMode.IteLegacy 分支）`

### 退出：IteLegacy

`PawnIo/LpcPort.cs → ExitConfigurationMode()，L52-64`：

- 如果 `REGISTER_PORT != 0x4E`：写 `REGISTER_PORT` ← `0x02`，再写 `VALUE_PORT` ← `0x02`。
- 如果 `REGISTER_PORT == 0x4E`：**什么都不做**。源码注释：`Do not exit config mode for the secondary SuperIO.`（L57-58）

### 0x4E 的「先读再进」特判（关键）

`DetectIT87()` 在进入配置模式前先判断：

```csharp
// Read the chip ID before entering.
// If already entered (not 0xFFFF) and the register port is 0x4E, it is most likely bugged and should be left alone.
// Entering IT8792 in this state will result in IT8792 reporting with chip ID of 0x8883.
if (port.RegisterPort != 0x4E || !port.TryReadWord(CHIP_ID_REGISTER, out ushort chipId))
{
    port.IT87Enter();
    chipId = port.ReadWord(CHIP_ID_REGISTER);
}
```

`来源：LpcIO.cs → DetectIT87()，L616-623`

实现要点：**0x4E 端口上若 `ReadWord(0x20)` 已经返回非 0xFFFF（说明芯片已在配置模式），就不能再 `IT87Enter()`**；0x2E 则总是先进入再读。读 chip id 的寄存器就是 `CHIP_ID_REGISTER = 0x20`，字读取是 0x20 高字节 + 0x21 低字节（`ReadWord` 先读 `register` 再读 `register+1`，合成 `(high << 8) | low`，见 `Hawk/LpcPort.cs → ReadWord()，L124-135`）。

### 识别后的标准检测步骤（顺序不能乱）

1. `port.FindBars()`
2. `port.Select(IT87_ENVIRONMENT_CONTROLLER_LDN)`，即 LDN **0x04**（`LpcIO.cs` L928）。
3. 读 `BASE_ADDRESS_REGISTER = 0x60` 的字（0x60/0x61），`Thread.Sleep(1)` 后再读一次做 verify（L669-671）。
4. `byte revision = port.ReadByte(IT87_CHIP_VERSION_REGISTER)`，其中 `IT87_CHIP_VERSION_REGISTER = 0x22`（L938）。传给 `IT87XX` 时是 `(byte)(revision & 0x0F)`（L726）。
5. 读 GPIO base：
   - 一般芯片：`Select(IT87XX_GPIO_LDN = 0x07)`，读 `0x62/0x63`（`BASE_ADDRESS_REGISTER + 2`），同样 sleep 1 后复读（L685-691）。
   - `IT8705F`：`Select(IT8705_GPIO_LDN = 0x05)`，读 `0x60/0x61`（L678-684）。
6. `FindGigabyteEC(...)`（仅第二颗 ITE、Gigabyte、0x4E、IT8790E/IT8792E/IT87952E 等条件，L737-772）。
7. `port.IT87Exit()`（L694）。
8. 地址校验：`address != verify || address < 0x100 || (address & 0xF007) != 0` 判无效（对 base 和 GPIO base 都做，L696-720）。
9. 创建 `new IT87XX(port, chip, address, gpioAddress, (byte)(revision & 0x0F), gigabyteController, CreateIteEnvironmentRegister(...), CreateIteGpioRegister(...))`（L722-729）。

### 运行时（base 之后的）访问方式

- `CreateIteEnvironmentRegister` 生成 `SuperIoRuntimeKind.IndexedIo`：`RuntimeIndexPort = address + 0x05`，`RuntimeDataPort = address + 0x06`，`BaseAddress = address`，`LogicalDeviceNumber = IT87_ENVIRONMENT_CONTROLLER_LDN(0x04)`，`RuntimeAddressRegister = 0x60`，`ValidateSelectedRegister = chip != Chip.IT8688E`。
  `来源：LpcIO.cs → CreateIteEnvironmentRegister()，L832-855（端口 L848-849，Validate L853）`
- 读写实现：把寄存器号写到 `base+0x05`，再从 `base+0x06` 读；写时写 index 再写 data。`ValidateSelectedRegister` 为 true 时还会回读 index 端口并比较。`IT8688E` 是唯一关闭该校验的芯片。
  `来源：RawSuperIoRegister.cs → ReadIndexedRegister()/WriteIndexedRegister()/IsSelectedRegisterValid()，L111-132`
- GPIO 走 `SuperIoRuntimeKind.DirectIo`：`RuntimeDataPort = gpioAddress`（`CreateIteGpioRegister` L868-877），读写就是 `gpioAddress + index` 的端口。
  `来源：LpcIO.cs → CreateIteGpioRegister()，L857-878；RawSuperIoRegister.cs → DirectIo 分支，L53-55 / L84-86`
- `LpcPort` 的 `ReadByte/ReadWord/WriteByte` 都是**配置模式**里的操作（Hawk 通过 `TryReadMainboardChipConfiguration` 带 mode；PawnIo 通过 `ioctl_superio_inb/inw/outb`）。`IT87XX` 的 `ReadByte(byte register)` 调的是 `_register.TryReadRegister`（运行时窗口，不是配置端口）。
  `来源：LpcPort.cs → ReadByte/ReadWord/WriteByte，L38-51；IT87XX.cs → ReadByte()/WriteByte()，L589-598`

## A2. chip id → 名称 → 通道数（LHM 全表）

**ID 读法**：`chipId = ReadWord(0x20)`（0x20 高 + 0x21 低）。`0x20`、`0x21` 是配置模式下的 chip ID 寄存器。表里的「芯片 ID」就是该 16 位值（例如 0x8613 → 高 0x86、低 0x13）。
**名称**：`ChipName.GetName(chip)`。
**通道数**：等于 `IT87XX` 构造函数里 `Voltages/Temperatures/Fans/Controls = new float?[n]` 的数组长度；`Fans` 列就是“风扇通道数”。

| 芯片 ID | Chip enum | LHM 显示名 | Fans | Controls | Temperatures | Voltages |
|---|---|---:|---:|---:|---:|
| `0x8613` | `IT8613E` | ITE IT8613E | 5 | 4 | 4 | 10 |
| `0x8620` | `IT8620E` | ITE IT8620E | 5 | 5 | 3 | 9 |
| `0x8625` | `IT8625E` | ITE IT8625E | 6 | 6 | 3 | 7 |
| `0x8628` | `IT8628E` | ITE IT8628E | 6 | 6 | 6 | 10 |
| `0x8631` | `IT8631E` | ITE IT8631E | 2 | 2 | 2 | 9 |
| `0x8638` | `IT8638E` | ITE IT8638E | 2 | 2 | 2 | 9 |
| `0x8655` | `IT8655E` | ITE IT8655E | 3 | 3 | 6 | 9 |
| `0x8665` | `IT8665E` | ITE IT8665E | 6 | 6 | 6 | 9 |
| `0x8686` | `IT8686E` | ITE IT8686E | 6 | 5 | 7 | 10 |
| `0x8688` | `IT8688E` | ITE IT8688E | 6 | 5 | 6 | 11 |
| `0x8689` | `IT8689E` | ITE IT8689E | 6 | 6 | 6 | 10 |
| `0x8695` | `IT87952E` | ITE IT87952E | 3 | 3 | 3 | 9 |
| `0x8696` | `IT8696E` | ITE IT8696E | 6 | 6 | 6 | 10 |
| `0x8705` | `IT8705F` | ITE IT8705F | 3 | 3 | 3 | 9 |
| `0x8712` | `IT8712F` | ITE IT8712F | 5 | 3 | 3 | 9 |
| `0x8716` | `IT8716F` | ITE IT8716F | 5 | 3 | 3 | 9 |
| `0x8718` | `IT8718F` | ITE IT8718F | 5 | 3 | 3 | 9 |
| `0x8720` | `IT8720F` | ITE IT8720F | 5 | 3 | 3 | 9 |
| `0x8721` | `IT8721F` | ITE IT8721F | 5 | 3 | 3 | 9 |
| `0x8726` | `IT8726F` | ITE IT8726F | 5 | 3 | 3 | 9 |
| `0x8728` | `IT8728F` | ITE IT8728F | 5 | 3 | 3 | 9 |
| `0x8733` | `IT8792E` | ITE IT8791E/IT8792E/IT8795E | 3 | 3 | 3 | 9 |
| `0x8771` | `IT8771E` | ITE IT8771E | 5 | 3 | 3 | 9 |
| `0x8772` | `IT8772E` | ITE IT8772E | 5 | 3 | 3 | 9 |
| `0x8790` | `IT8790E` | ITE IT8790E | 5 | 3 | 3 | 9 |

来源：
- 芯片 ID 与 enum 映射：`LpcIO.cs → DetectIT87() 的 chipId switch，L625-653`
- 显示名：`Chip.cs → ChipName.GetName()，L108-132`
- 通道数：`IT87XX.cs → IT87XX() 内 switch (chip)，L118-232`（无 case 的芯片落到 default：Voltages 9 / Temperatures 3 / Fans 5 / Controls 3，L226-232）

**注意**：`IT8792E` 的 ID 0x8733 也可能来自 IT8791E / IT8795E；代码注释直说 `Could also be IT8791E, IT8795E`（Chip.cs L53），显示名也写成三者合称（Chip.cs L131）。

### A2.1 ⚠ 写入通道上限是 `Controls.Length`，不是 `Fans.Length`

- `SetControl(index, ...)` 在 `index >= Controls.Length` 时直接 `throw new ArgumentOutOfRangeException`（Nct677X.cs:693-694）；`IT87XX.SetControl` 同样在 `index >= Controls.Length` 时抛（IT87XX.cs:313-314）。
- 因此**可写通道数 = Controls 数**，Fans 只用于读数。表里二者不同：IT8686E / IT8688E `Fans 6 → Controls 5`（IT87XX.cs:162-174）、IT8613E `5 → 4`（IT87XX.cs:120-125）、default `5 → 3`（IT87XX.cs:226-231）；NCT6683D/6686D/6687D 是 `Fans 17 → Controls 8`（Nct677X.cs:506-507，本笔记 B3）。
- 本地 `src/nct.rs:760`、`797` 的护栏只用 `self.spec.fans`；照它写会越界到 LHM 都不暴露的通道（详见文首 R5）。
  `来源：Nct677X.cs → SetControl() L693-694；IT87XX.cs → SetControl() L313-314、构造函数 L118-232；src/nct.rs → set_control_raw() L760、restore_auto() L797`

## A3. IT87xx 的 LDN 4、基址与 bank

- 环境控制器 LDN：`IT87_ENVIRONMENT_CONTROLLER_LDN = 0x04`（`LpcIO.cs` L928）。基址寄存器：`BASE_ADDRESS_REGISTER = 0x60`，读字（0x60/0x61），读两次验证。
  `来源：LpcIO.cs → DetectIT87() L666-671；常量 L921`
- 地址合法条件：`address < 0x100 || (address & 0xF007) != 0` 为非法（同时要求两次读一致）。`IsInvalidRuntimeBase()` 同式。
  `来源：LpcIO.cs → DetectIT87() L696-707；IsInvalidRuntimeBase() L774-777`
- bank 寄存器（**运行时**）：`BANK_REGISTER = 0x06`，bit 5-6 定义 bank。`SelectBank(bankIndex)`：先读 0x06，`value &= 0x9F`，`value |= (byte)(bankIndex << 5)`，再写回；`bankIndex &= 0x3` 限制 2 bit。注释：`Memory from 0x10-0xAF swaps to data from new bank. Beware to select the default bank 0 after changing. Bank selection is reset after power cycle.`
  `来源：IT87XX.cs → SelectBank()，L570-587；常量 L656`
- 哪些芯片要 bank：
  - `_bankCount = chip switch { Chip.IT8689E => 4, _ => 1 }`（只有 IT8689E 有 4 个 bank）。
  - `_requiresBankSelect = true` 只出现在 `IT8665E`（L154-160）和 `IT8655E`（L197-203）的构造分支。
  - `Update()` 在每次采集前（在 ISA 锁内）都会 `if (_requiresBankSelect && !SelectBank(0)) return;`，注释说 sleep/hibernation 会把 bank 状态弄丢，所以每次都要重选（L446-451）。`GetReport()` 在 `_requiresBankSelect` 时也先 SelectBank(0)，并按 `_bankCount` dump 所有 bank（L387-423）；结束后 `SelectBank(0)` 恢复（L420-423）。
  `来源：IT87XX.cs → 构造函数 L92-96、L154-160、L197-203；Update() L446-451；GetReport() L387-423`
- 注意：对 `IT8665E/IT8655E`，`_bankCount` 仍是 1，所以 `SelectBank(0)` 只是把 0x06 的 bit5-6 清 0（合法性检查 `bankIndex >= _bankCount` 时 0<1 通过）；对 `IT8689E` 才有 4 个 bank 可切换。
  `来源：IT87XX.cs → SelectBank() L570-587；构造函数 L92-96`

## A4. 温度寄存器

- 基址 `TEMPERATURE_BASE_REG = 0x29`；第 i 个温度读 `0x29 + i`。
- 读法：`sbyte value = (sbyte)ReadByte((byte)(TEMPERATURE_BASE_REG + i))`。
- 有效性：**只有 `value is < sbyte.MaxValue and > 0`**（即 1..126）才存，否则 `null`。**没有小数位**，就是有符号 8 位整数 °C。
  `来源：IT87XX.cs → Update()，L466-476；常量 L663`

## A5. 风扇转速寄存器与换算

### 寄存器数组（索引即风扇通道号）

| i | `FAN_TACHOMETER_REG[i]`（低字节） | `FAN_TACHOMETER_EXT_REG[i]`（高字节） |
|---:|---|---|
| 0 | 0x0D | 0x18 |
| 1 | 0x0E | 0x19 |
| 2 | 0x0F | 0x1A |
| 3 | 0x80 | 0x81 |
| 4 | 0x82 | 0x83 |
| 5 | 0x4C | 0x4D |

- `FAN_TACHOMETER_REG = {0x0d,0x0e,0x0f,0x80,0x82,0x4c}`，`FAN_TACHOMETER_EXT_REG = {0x18,0x19,0x1a,0x81,0x83,0x4d}`。
  `来源：IT87XX.cs → 字段，L671-672`
- **IT8665E / IT8625E 的第 6 个风扇（index 5）用 ALT 地址**：`FAN_TACHOMETER_REG_ALT[5] = 0x93`、`FAN_TACHOMETER_EXT_REG_ALT[5] = 0x94`；前 5 个与普通表相同。`_hasAlt6thFanReg = chip is Chip.IT8665E or Chip.IT8625E`。
  `来源：IT87XX.cs → _hasAlt6thFanReg L116；FAN_TACHOMETER_REG_ALT/FAN_TACHOMETER_EXT_REG_ALT L673-674；Update() L485-489`

### 16 位计数路径（有 16-bit fan counter 时）

- 组装：`value = low | (high << 8)`（low 来自 FAN_TACHOMETER_REG，high 来自 EXT_REG；ALT 只换 index 5 的两个地址）。
- 判定与换算：
  - `value > 0x3F`：`value < 0xFFFF ? 1.35e6f / (value * 2) : 0`
  - 否则 `null`
  `来源：IT87XX.cs → Update()，L478-498`
- 哪些芯片走这里：`_has16BitFanCounter = (chip != Chip.IT8705F || version >= 3) && (chip != Chip.IT8712F || version >= 8)`，其中 `version` 是 `revision & 0x0F`（0x22 低 nibble）。**源码注释写的是 “IT8705F and IT8721F”，但代码判断的是 IT8712F**（以代码为准，见 L246-247 的注释/代码不一致）。
  `来源：IT87XX.cs → _has16BitFanCounter，L247；LpcIO.cs → L673/L726`
- 16 位路径的「风扇是否存在」位：`FAN_TACHOMETER_16BIT_REGISTER = 0x0C`；读它：
  - `_fansDisabled[3] = (modes & (1 << 4)) == 0`
  - `_fansDisabled[4] = (modes & (1 << 5)) == 0`
  - 风扇数 >=6 时：`IT8665E` 读 ALT 寄存器 `FAN_TACHOMETER_16BIT_REGISTER_ALT = 0x0B`，`_fansDisabled[5] = (modes & (1 << 3)) == 0`；其它芯片 `_fansDisabled[5] = (modes & (1 << 2)) == 0`。
  `来源：IT87XX.cs → 构造函数 L249-274；常量 L657-658`
- 该位为 0 的通道在 `Update()` 里直接跳过（`if (_fansDisabled[i]) continue;`，L482-486）。
  `来源：IT87XX.cs → Update()，L480-486`

### 旧款/旧 revision 的 8 位路径

- 读 `FAN_TACHOMETER_REG[i]` 单字节；`divisor` 默认 2。
- i < 2 时读 `FAN_TACHOMETER_DIVISOR_REGISTER = 0x0B`，`divisor = 1 << ((divisors >> (3 * i)) & 0x7)`。
- 换算：`value > 0 ? (value < 0xff ? 1.35e6f / (value * divisor) : 0) : null`。
  `来源：IT87XX.cs → Update()，L499-522；常量 L659`

## A6. PWM 占空、风扇控制模式（手动 vs 智能）与写入序列

### 相关寄存器/常量

- `FAN_PWM_CTRL_REG`（按芯片不同，索引就是 control index）：
  - `IT8665E` 或 `IT8625E`: `{0x15, 0x16, 0x17, 0x1E, 0x1F, 0x92}`
  - `IT8792E`: `{0x15, 0x16, 0x17}`
  - 其它: `{0x15, 0x16, 0x17, 0x7F, 0xA7, 0xAF}`
  `来源：IT87XX.cs → IT87XX() L85-90`
- `FAN_PWM_CTRL_EXT_REG = {0x63, 0x6B, 0x73, 0x7B, 0xA3, 0xAB}`（只有 `_hasExtReg` 的芯片才用）。
  `来源：IT87XX.cs → 字段 L670`
- `_hasExtReg` 的芯片：IT8721F、IT8728F、IT8665E、IT8686E、IT8688E、IT8689E、IT87952E、IT8628E、IT8625E、IT8620E、IT8613E、IT8792E、IT8655E、IT8631E、IT8638E、IT8696E、IT8772E。
  `来源：IT87XX.cs → 构造函数 L98-114`
- `FAN_MAIN_CTRL_REG = 0x13`；bit 0..2 对应 fan index 0..2 的 fan controller output mode 使能位。源码注释：只有前 3 个通道需要看这个寄存器，`bit 7 of 0x15 0x16 0x17`（PWM 控制寄存器的自动位）在写新 PWM 值时会自己变成手动模式。
  `来源：IT87XX.cs → 常量 L676-679；SetControl() L327-343`

### 读：自动 / 手动怎么判

- 读 `FAN_PWM_CTRL_REG[i]`。
  - `(value & 0x80) > 0` → **自动（Automatic）**，`Controls[i] = null`（无法读当前占空）。
  - 否则 → 软件/手动模式：
    - `_hasExtReg`: 再读 `FAN_PWM_CTRL_EXT_REG[i]`，`Controls[i] = round(value * 100.0f / 0xFF)`。
    - 否则：`Controls[i] = round((value & 0x7F) * 100.0f / 0x7F)`。
  `来源：IT87XX.cs → Update()，L524-549`

### 写：`SetControl(index, byte? value)` 的完整序列

API 语义：`ISuperIO.SetControl(index, null)` 表示恢复自动/default，非 null 是 0-255 的软件值（U 层 `percent * 2.55`，见 `SuperIOHardware.cs → GetSoftwareValueAsByte()，L120-125`）。

1. 加 `Mutexes.WaitIsaBus(10)` 锁（L316）。
2. `value == null` → `RestoreDefaultFanPwmControl(index)`（L321-324）。
3. 先保存原值（只保存一次）：
   - `TrySaveDefaultFanPwmControl(index, fanMainControl)`：读并保存 `FAN_PWM_CTRL_REG[index]`、有 ext 时再读 `FAN_PWM_CTRL_EXT_REG[index]`；`index < 3` 时 `_initialFanOutputModeEnabled[index] = (fanMainControl & (1 << index)) != 0`；置 `_restoreDefaultFanPwmControlRequired[index] = true`。
   - 若 `index < 3` 且 `_initialFanOutputModeEnabled[index]` 是 false，则 `WriteByte(FAN_MAIN_CTRL_REG, fanMainControl | (1 << index))`，把该通道的 output mode 位打开。
   `来源：IT87XX.cs → SetControl() L327-342；TrySaveDefaultFanPwmControl() L600-622`
4. 若存在 `_gigabyteController`，先 `Enable(false)`（L337-339）。
5. 写 PWM：
   - **`_hasExtReg` 的芯片**：
     - `IT8689E`：`WriteByte(FAN_PWM_CTRL_REG[index], 0x7F)`（固定 0x7F）
     - 其它：`WriteByte(FAN_PWM_CTRL_REG[index], (byte)(_initialFanPwmControl[index] & 0x7F))`（清 bit7，进入软件模式）
     - 再 `WriteByte(FAN_PWM_CTRL_EXT_REG[index], value.Value)`（写 0-255 占空）
   - **无 ext 的芯片**：`WriteByte(FAN_PWM_CTRL_REG[index], (byte)(value.Value >> 1))`（7 位寄存器，0-255 被右移 1 位，分辨率只有 0..127）。
   `来源：IT87XX.cs → SetControl()，L344-360`
6. 释放 ISA 锁（L362-365）。

### 恢复原值：`RestoreDefaultFanPwmControl(index)`（⚠ 本地现有 `(u8,u8)` 存档装不下 ITE，见文首 R4）

只有 `_restoreDefaultFanPwmControlRequired[index]` 为 true 才做（L624-650）：

1. 写回 `_initialFanPwmControl[index]` 到 `FAN_PWM_CTRL_REG[index]`（L632）。
2. 若 index < 3：比较现在 0x13 的该 bit 和 `_initialFanOutputModeEnabled[index]`；不同就用 `fanMainControl ^ (1 << index)` 写回 0x13（L634-639）。
3. 有 ext：写回 `_initialFanPwmControlExt[index]` 到 `FAN_PWM_CTRL_EXT_REG[index]`（L641-642）。
4. 清 `_restoreDefaultFanPwmControlRequired[index] = false`；当所有 fan 都恢复且 `_gigabyteController != null` 时 `_gigabyteController.Restore()`（L644-648）。

**实现时别漏的语义**：自动/手动不是单独一个寄存器位，而是 `FAN_PWM_CTRL_REG` 的 bit7（1=自动，0=软件）；有 ext 的芯片写 PWM 要先读原 control 再 `& 0x7F` 清 bit7，随后写 ext；无 ext 的芯片写 `value >> 1` 自然把 bit7 清 0。`FAN_MAIN_CTRL_REG` 的 bit i 只对 i<3 有意义。
`来源：IT87XX.cs → Update() L530-547；SetControl() L344-360`

## A7. 电压读法

- 寄存器数组 `IT87_REG_VIN = {0x20,0x21,0x22,0x23,0x24,0x25,0x26,0x27,0x28,0x2F,0x2C,0x2D,0x2E}`（索引 i 一对一）。
- 读 `ReadByte(IT87_REG_VIN[i])` 后乘 `_voltageGain`；`value > 0` 才有效，否则 null。
  `来源：IT87XX.cs → Update()，L453-464；数组 L667`
- `_voltageGain` 按型号：
  - `0.012`: IT8613E、IT8620E、IT8628E、IT8631E、IT8638E、IT8721F、IT8728F、IT8771E、IT8772E、IT8686E、IT8688E、IT8689E、IT8696E
  - `0.011`: IT8625E、IT8792E、IT87952E
  - `0.0109`: IT8655E、IT8665E
  - `0.016`: 其他（默认）
  `来源：IT87XX.cs → 构造函数 L238-244`
- 源码注释特别提示：IT8792E 的 gain 有冲突（Linux driver 0.0109，与 Gigabyte board & SIV SW 对比为 0.011）。
  `来源：IT87XX.cs → 构造函数 L236-237`
- 电压数组长度见 A2 的 Voltages 列。

## A8. 其它特殊点（照代码写时要处理的）

- **vendor / 配置位检查**：`VENDOR_ID_REGISTER = 0x58`，只接受 `ITE_VENDOR_IDS = {0x90, 0x7F}`；`CONFIGURATION_REGISTER = 0x00` 的 `0x10` 位必须为 1（否则 return），**但 `IT8655E` 和 `IT8665E` 例外**。
  `来源：IT87XX.cs → 构造函数 L62-83；常量 L655、L661、L664`
- **revision**：`_version = (byte)(revision & 0x0F)`，只用于 `_has16BitFanCounter` 的两个阈值（IT8705F rev>=3、IT8712F rev>=8）。源码注释同句里写的是 IT8721F，与代码不一致（见 A5）。
  `来源：IT87XX.cs → 构造函数 L247、字段 L36；LpcIO.cs → DetectIT87() L673/L726`
- **GPIO 数量**：`_gpioCount`：IT8712F/IT8716F/IT8718F/IT8726F → 5；IT8720F/IT8721F/IT8772E → 8；其他 → 0。读写为 `gpioRegister` 的直连端口索引。
  `来源：IT87XX.cs → 构造函数 L276-282；ReadGpio/WriteGpio L295-309`
- **IT87xx bank 重选**：只要 `_requiresBankSelect`，每次 `Update()` 开头都要 `SelectBank(0)`（早退条件见 A3）。`GetReport()` 的 bank dump 用 `for (byte b = 0; b < _bankCount; b++)` 且 `SupportsMultipleBanks`（`_bankCount > 1`）才切。
  `来源：IT87XX.cs → Update() L446-451；GetReport() L387-423；SupportsMultipleBanks L562`
- **`IT8689E` 有 4 个 bank**，`GetReport` dump 0x00-0xAF × 4；它是 `bankCount` 唯一 >1 的型号（L92-96）。
  `来源：IT87XX.cs → 构造函数 L92-96；GetReport() L391-418`
- **`IT8665E`/`IT8655E` 需要 `SelectBank(0)`**（修复 #780，注释：`to fix dodgy temps and fan speeds`），即使 bankCount=1。
  `来源：IT87XX.cs → 字段注释 L34；构造函数 L159、L202`
- **IT8688E 的运行时校验特例**：`CreateIteEnvironmentRegister` 的 `ValidateSelectedRegister = chip != Chip.IT8688E`（L853）。
  `来源：LpcIO.cs → CreateIteEnvironmentRegister()，L853`
- **`IT8665E/IT8625E` 的 6th fan alt**（见 A5）。
  `来源：IT87XX.cs → _hasAlt6thFanReg L116；Update() L485-489`
- **`IT8689E` 写 PWM 的控制寄存器固定 0x7F**（见 A6 第 5 步）。
  `来源：IT87XX.cs → SetControl()，L346-349`
- **`IT87_ENVIRONMENT_CONTROLLER_LDN` = 0x04，`IT87XX_GPIO_LDN` = 0x07，`IT8705_GPIO_LDN` = 0x05，`IT87_CHIP_VERSION_REGISTER` = 0x22**（LpcIO.cs L928-938）。不要和 Winbond/Nuvoton 的 LDN 0x0B、revision 0x21 搞混。
  `来源：LpcIO.cs → 常量，L928-938`

---

# B. Nuvoton NCT668x（`Nct677X.cs`，6683D / 6686D / 6687D）

> 先纠正一个提法：**LHM master 里 NCT668x 不在 `LibreHardwareMonitorLib/Hardware/Motherboard/Lpc/EC/EmbeddedController` 路径上**。它和 NCT677x 一样经 SuperIO 配置端口识别、选 LDN 0x0B、读 base 0x60；运行时用 `SuperIoRuntimeKind.NuvotonEsio` 的 **ESIO page 窗口**（`base+0x04` page、`base+0x05` index、`base+0x06` data），见 B2。若“EC 空间”指 0x62/0x66 的 ACPI EC，那么这份源码里没有这种用法。

## B1. 识别：chip id / revision

NCT668x 走 `DetectWinbondFintek()`：先 `port.WinbondNuvotonFintekEnter()`，然后 `id = ReadByte(CHIP_ID_REGISTER=0x20)`、`revision = ReadByte(CHIP_REVISION_REGISTER=0x21)`。
`来源：LpcIO.cs → DetectWinbondFintek()，L101-107；常量 CHIP_ID_REGISTER L923、CHIP_REVISION_REGISTER L924`

| reg 0x20 | reg 0x21 | 识别为 | Chip enum | 名称 | 触发条件 |
|---|---|---|---|---|---|
| 0xC7 | 0x32 | NCT6683D | `0xC732` | Nuvoton NCT6683D | — |
| 0xD4 | 0x40 或 0x41 | NCT6686D | `0xD440` | Nuvoton NCT6686D | — |
| 0xD5 | 0x92 | NCT6687D | `0xD592` | Nuvoton NCT6687D | 默认 |
| 0xD5 | 0x92 | NCT6687DR | `0xFFFF`（dummy） | Nuvoton NCT6687D-R | 厂商 MSI 且板名含 B840/B850/B860/X870/Z890（L411-424） |

- 前两列匹配见 `LpcIO.cs → DetectWinbondFintek() switch(id)，L321-328（0xC7/0x32）、L375-406（0xD4 的 0x40/0x41 → NCT6686D）、L407-430（0xD5/0x92）`
- enum 值见 `Chip.cs → Chip，L71-74`；名称见 `Chip.cs → ChipName.GetName()，L150-154`
- `NCT6687DR` 的 enum 是占位值 `0xFFFF`，注释 `Dummy Entry for MSI AM5/LGA1851 Motherboards`（Chip.cs L73）。同一 0xD5/0x92 在 MSI 800 系板名条件下才改判 NCT6687DR（LpcIO.cs L411-424）。
- 这些型号的 `IsNuvotonVendor()` 直接按 `Chip is ...` 返回 true（`Nct677X.cs → IsNuvotonVendor()，L1320-1326`），所以不依赖通常的 Nuvoton vendor ID 0x5CA3（`NUVOTON_VENDOR_ID`，L25）。NCT668x 没有像 NCT679x 那样在 `DetectWinbondFintek` 里调用 `NuvotonDisableIOSpaceLock`（条件表 L488-492 不含 668x）。
- 识别后仍走 `FindBars(); Select(WINBOND_NUVOTON_HARDWARE_MONITOR_LDN = 0x0B);` 读 0x60 的字两次（sleep 1 验证），详见 `LpcIO.cs` L462-475；`WINBOND_NUVOTON_HARDWARE_MONITOR_LDN` 常量 L933；地址合法性同 `IsInvalidRuntimeBase` L774-777。

> ⚠ **本地冲突（R1）**：上表 0xD4/0x40、0xD4/0x41 在上游是**唯一**结果 `NCT6686D`（`LpcIO.cs` L399-403）；本地 `src/nct.rs:192-193` 却把这两种 `ChipMatch` 指向 `SP_AMBIGUOUS`（注释 `6686D / 6796DS`），`README.md:41` / `USAGE.zh-CN.md:281` 也列为歧义拒绝。不改这两行，NCT6686D 永远进不了可驱动分支。`NCT6796DS` 实际在 `0xD8/0x02`（`LpcIO.cs` L431-439）。详见文首 R1。

## B2. 与 NCT677x 不同的访问路径（关键）

`LpcIO.CreateWinbondNuvotonRegister()` 里按芯片选 `AccessKind`：

```csharp
bool usesNuvotonEsio = chip is Chip.NCT6683D or Chip.NCT6686D or Chip.NCT6687D or Chip.NCT6687DR;
...
AccessKind = usesNuvotonEsio ? SuperIoRuntimeKind.NuvotonEsio : SuperIoRuntimeKind.BankedIndexedIo,
ConfigIndexPort = port.RegisterPort,
ConfigDataPort = port.ValuePort,
RuntimeIndexPort = (ushort)(address + 0x05),
RuntimeDataPort = (ushort)(address + 0x06),
RuntimeBankPort = (ushort)(address + (usesNuvotonEsio ? 0x04 : 0x06)),
BaseAddress = address,
LogicalDeviceNumber = logicalDeviceNumber,
BankSelectRegister = usesNuvotonEsio ? (byte)0 : (byte)0x4E,
```

`来源：LpcIO.cs → CreateWinbondNuvotonRegister()，L788-805`

### 对照表

| | NCT677x / NCT679x（BankedIndexedIo） | NCT6683D / 6686D / 6687D / 6687DR（NuvotonEsio） |
|---|---|---|
| 运行时 index 端口 | `base + 0x05` | `base + 0x05` |
| 运行时 data 端口 | `base + 0x06` | `base + 0x06` |
| 切 bank 的端口/写法 | `base + 0x05` 写 `0x4E`（BankSelectRegister）→ `base + 0x06` 写 bank 值 | `base + 0x04` 直接写 page 值；写前轮询读它直到 `0xFF`，用完后写 `0xFF` 释放 |
| bank 值来源 | `address >> 8`（`RawSuperIoRegister.TryReadRegister` 的 bank 参数） | 同左，`address >> 8` 就是 page；低字节是 index |
| AccessKind | `SuperIoRuntimeKind.BankedIndexedIo` | `SuperIoRuntimeKind.NuvotonEsio` |

### ESIO page 读写细节（照这个写）

`RawSuperIoRegister.cs → ReadNuvotonEsioRegister()，L152-167`：

1. `WaitForNuvotonEsioPageRelease()`：反复读 `RuntimeBankPort(base+0x04)`，直到读到 `0xFF`（`NuvotonEsioPageReleased`）；最多等 500ms（`NuvotonEsioWaitTimeout`），超时后若仍不是 0xFF，强制写 0xFF 释放（`WaitForNuvotonEsioPageRelease()，L186-203`；常量 L10-11）。
2. 写 `base+0x04` ← `page`。
3. 写 `base+0x05` ← `index`，然后读 `base+0x06` 得值。
4. `finally` 里写 `base+0x04` ← `0xFF` 释放 page。

`WriteNuvotonEsioRegister()`（L169-184）同上，但第 3 步是写 `base+0x06` ← value。
访问 16 位寄存器时，`TryReadRegister(ushort address)` 把 `address >> 8` 当 page、`address & 0xFF` 当 index（L27-33）。

### 对比 NCT677x 的 bank 写法（`RawSuperIoRegister.SelectBank`）

- NCT677x 的 `RuntimeBankPort` 是 `address + 0x06`，和 `RuntimeDataPort` 相同，所以代码走第二个分支：`WritePort(RuntimeIndexPort, BankSelectRegister)`（=写 `0x4E` 到 `base+0x05`），再 `WritePort(RuntimeDataPort, bank)`（=写 bank 到 `base+0x06`）。
- NCT668x 的 `RuntimeBankPort` 是 `address + 0x04`，与 data 不同，所以第一步直接 `WritePort(RuntimeBankPort, bank)`，不会走 index 写 `0x4E` 的路径。
  `来源：RawSuperIoRegister.cs → SelectBank()，L134-150；LpcIO.cs → CreateWinbondNuvotonRegister()，L788-805`
- Hawk 驱动对 ESIO 额外带 `MainboardChipFlags.RuntimeUsesEsioPageMutex` / `MainboardChipRegisterAccessFlags.UseEsioPageMutex`（`Hawk/LpcPort.cs` L187-195；`Hawk/SuperIoRegister.cs` L119-127）；PawnIo/托管 fallback 用的就是上面 `RawSuperIoRegister` 的轮询实现。

## B3. NCT668x 温度 / 风扇 / PWM 寄存器表

### 温度（Temperature）

- `NCT6683D / NCT6686D / NCT6687D`：11 个源，寄存器地址 `0x100,0x102,0x104,0x106,0x108,0x10A,0x10C,0x10E,0x110,0x112,0x114`。
  源码注释顺序：CPU、System、MOS、PCH、CPU Socket、PCIE_1、M2_1、PCIE_1、PCIE_2、M2_1、M2_4（注释只作板型参考）。
  `来源：Nct677X.cs → 构造函数 NCT6683D/6686D/6687D 分支，L522-535`
- `NCT6687DR`：7 个源，`0x100,0x102,0x104,0x106,0x108,0x10A,0x10C`。
  `来源：Nct677X.cs → NCT6687DR 分支，L604-613`
- 读法（6683/6686/6687/6687DR 共用同一分支）：
  ```csharp
  TryReadPair(ts.Register, out byte integer668X, out byte fractional668X);
  Temperatures[i] = (sbyte)integer668X + 0.5f * (fractional668X >> 7);
  ```
  `TryReadPair(addr)` 读 `addr` 和 `addr+1` 两个字节（L1126-1131）。即整数字节在偶地址，下一个字节的 bit7 是 0.5℃。**没有范围过滤**（不像 NCT679x）。
  `来源：Nct677X.cs → UpdateSensors()（NCT6687D/NCT6687DR/NCT6686D/NCT6683D 温度分支），L901-908`

### 电压（Voltage）

- 14 个寄存器（源码注释）：
  `0x120` VIN0 +12V、`0x122` VIN1 +5V、`0x124` VIN2 VCore、`0x126` VIN3 SIO、`0x128` VIN4 DRAM、`0x12A` VIN5 CPU IO、`0x12C` VIN6 CPU SA、`0x12E` VIN7 SIO、`0x130` 3VCC I/O +3.3、`0x13A` SIO VTT、`0x13E` SIO VREF、`0x136` SIO VSB、`0x138` SIO AVSB、`0x13C` SIO VBAT。
  `来源：Nct677X.cs → 构造函数，L537-551`
- 读法：读 `reg`（high）和 `reg+1`（low），`value = 0.001f * ((16 * high) + (low >> 4))`；缩放：index 0 ×12，index 1 ×5，index 4 ×2，其余不缩放。
  `来源：Nct677X.cs → UpdateSensors()，L807-823`

### 风扇（Fan）地址

**NCT6683D / NCT6686D / NCT6687D**（17 个槽位，`Fans = new float?[17]`，L506；⚠ 本地 `FAN_COUNT=7` 会越界，见文首 R3）：

| index | 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | 11 | 12 | 13 | 14 | 15 | 16 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| register | 0x140 | 0x142 | 0x144 | 0x146 | 0x148 | 0x14A | 0x14C | 0x14E | 0x150 | 0x152 | 0x154 | 0x156 | 0x158 | 0x15A | 0x15C | 0x15E | 0x852 |

`_fanRpmRegister` 数组来源 L568；`_fanCountRegister = [0x852]` 只有这 17 槽的最后一个走 13-bit 计数（L571）。
源码注释（L553-567）只是按板型写的猜名：0 CPU Fan、1 PUMP Fan 1、2 SYS Fan1 等，**不同板子不同，不能当固定映射**。

**NCT6687DR**（16 个槽位）：`[0x140,0x142,0x144,0x146,0x148,0x14A,0x14C,0x14E,0x150,0x152,0x15E,0x15C,0x15A,0x158,0x156,0x154]`（L647）。源码注释含义：0 CPU、1 PUMP、2 Chipset、3 EZ-Conn、4-8 无、9 SYS Fan7(0x152)、10 SYS Fan1(0x15E)、11 SYS Fan2(0x15C)、12 SYS Fan3(0x15A)、13 SYS Fan4(0x158)、14 SYS Fan5(0x156)、15 SYS Fan6(0x154)。

**读法**：
- NCT668x（非 6687DR）：读 `_fanRpmRegister[i]` / `+1` 两个字节后，普通槽位直接 `Fans[i] = (high << 8) | low`（**这是 RPM 原值，不是计数**）。
- 只有 `_fanRpmRegister[i]` 在 `_fanCountRegister`（即 0x852，index 16）的槽位走 `Update13BitFan(i, low, high)`：
  - `NCT6687D` 且 `high == 0xFF && low == 0xF8` → `Fans[i] = 0`（没插风扇）
  - `count = (high << 5) | (low & 0x1F)`；`count < 0x1FFF` 时 `count >= 0x15 ? 1.35e6f / count : null`，否则 0
  - `_maxFanCount=0x1FFF`、`_minFanCount=0x15` 见 L574-577
- NCT6687DR 没有 `_fanCountRegister` → 全部直接 `(high << 8) | low`。
  `来源：Nct677X.cs → UpdateSensors()，L1072-1108；Update13BitFan()，L1045-1070`

### PWM / 控制模式（非 6687DR 的 6683D / 6686D / 6687D）

`Nct677X.cs → 构造函数 NCT6683D/6686D/6687D 分支，L95-102`：

- `FAN_PWM_OUT_REG = [0x160,0x161,0x162,0x163,0x164,0x165,0x166,0x167]`（8 个；注释：next 8 是 0xE00..0xE07，未确认）
- `FAN_PWM_COMMAND_REG = [0xA28,0xA29,0xA2A,0xA2B,0xA2C,0xA2D,0xA2E,0xA2F]`（8 个；注释：可能是 0x260..0x267 但 can't confirm）
- `FAN_CONTROL_MODE_REG = [0xA00,0xA00,...]`（8 个同一个 0xA00）
- `FAN_PWM_REQUEST_REG = [0xA01,...]`（8 个同一个 0xA01）
- `Controls = new float?[8]`（L507），`Fans = new float?[17]`（L506）——**17 个风扇但只有 8 个可调通道**。

**读 controls**：读 `FAN_PWM_OUT_REG[i]`，`Controls[i] = (float)Math.Round(value / 2.55f)`（0..255 → 0..100）。注意：**NCT668x 读 control 时不检查自动/手动位**，只是读输出占空。
`来源：Nct677X.cs → UpdateSensors()，L1110-1123`

**手动模式写入序列（非 DR）**：`SetControl()` 的 else 分支 L728-753：

1. `SaveDefaultFanControl(index)`：捕获 `_initialFanControlMode[index] = ReadByte(0xA00) & (1 << index)` 和 `_initialFanPwmCommand[index] = ReadByte(0xA28 + index)`（L1447-1477）。
2. `mode = ReadByte(FAN_CONTROL_MODE_REG[index])`，`mode |= (0x01 << index)`。
3. `WriteByte(FAN_PWM_REQUEST_REG[index], 0x80)` → `Thread.Sleep(50)`。
4. `WriteByte(FAN_CONTROL_MODE_REG[index], mode)`。
5. `WriteByte(FAN_PWM_COMMAND_REG[index], value)`。
6. `WriteByte(FAN_PWM_REQUEST_REG[index], 0x40)` → `Thread.Sleep(50)`。

符号：`NCT668X_FAN_CFG_REQUEST = 0x80`、`NCT668X_FAN_CFG_COMPLETE = 0x40`（L37-38）。模式位：bit0 CPU Fan、bit1 PUMP Fan、bit2 SYS Fan1 … bit7 SYS Fan6（源码注释 L731-739），即 bit index 与 control index 相同（0xA00 共用）。

**恢复**（L1499-1515）：读当前 0xA00 → 只清掉本 index 的 bit → 或上保存的 `_initialFanControlMode[index]` → 写回 0xA00 → 写 0xA01=0x80 → sleep 50 → 写 0xA28+index=初始命令 → 写 0xA01=0x40 → sleep 50。注意恢复流程里先写 mode 再发 REQUEST，而设置流程里先发 REQUEST 再写 mode（以源码为准）。

### NCT668x 初始化 & SIO 电压

构造时（`Nct677X.cs` L583-588、L653-658）：
- 读 `0x180`，若 bit7 为 0 则写回 `data | 0x80`。
- 写 `0x1BB=0x61`、`0x1BC=0x62`、`0x1BD=0x63`、`0x1BE=0x64`、`0x1BF=0x65`（注释：enable SIO voltage）。

### 变体 NCT6687DR（MSI 新板）单独一套寄存器

`Nct677X.cs → 构造函数 NCT6687DR 分支，L598-666`；以下数组的赋值都在 L107-135：

- `Fans = new float?[16]`、`Controls = new float?[16]`
- `FAN_PWM_OUT_REG = [0x160,0x161,0x162,0x163,0x164,0x165,0x166,0x167,0xFFF,0xC93,0xE05,0xE04,0xE03,0xE02,0xE01,0xE00]`（索引用：0 CPU、1 Pump、2 Chipset、3 EZ-Connect、9 SYSFAN7、10 SYSFAN1 ... 15 SYSFAN6）
- `FAN_PWM_COMMAND_REG = [0xA28,0xA29,0xA2A,0xA2B,0xFFF,0xFFF,0xFFF,0xFFF,0xFFF,0x8E9,0x265,0x264,0x263,0x262,0x261,0x260]`
- `FAN_CONTROL_MODE_REG =` index 0–8 为 `0xA00`（index 8 的 `FAN_CONTROL_MODE_BIT` 为 -1，无效），index 9–15 为 `0x80F`
- `FAN_PWM_REQUEST_REG` 全是 `0xA01`
- `FAN_CONTROL_MODE_BIT`（index → 0xA00/0x80F 里的 bit 号）：0→0、1→1、2→2、3→3、9→1、10→7、11→6、12→5、13→4、14→3、15→2、其余 -1（L122-135）。
- 有效性门槛 `IsNct6687DrFanControlValid(index)`：index 在范围内、`FAN_PWM_COMMAND_REG[index] != 0xFFF`、`FAN_CONTROL_MODE_BIT[index] >= 0`；不满足 `SetControl` 直接 return（L696-697、L1334-1341）。
- **6687DR 的手动模式不是直接写**，要先走 fan cfg 握手（基于 Linux nct6687d）：`NCT6687DR_REG_FAN_ENGINE_STS = 0xCF8`；`LOCK=1<<6、PHASE=1<<3、INVALID=1<<4、CHECK_DONE=1<<5、REQ=0x80、DONE=0x40`（L28-36）。`StartFanCfgUpdate()`（L1348-1396）等 `PHASE==0` 且 request 的 `REQ` 清零 → `UpdateByte(0xA01, 0x7F, 0x80)`（置 REQ）→ sleep 10 → 等 `LOCK==0 && PHASE!=0`；`CompleteFanConfigUpdate()`（L1402-1427）用 `UpdateByte(0xA01, 0xBF, 0x40)`（置 DONE）→ sleep 10 → 等 `CHECK_DONE`，若 `INVALID` 为 0 则成功。`TryApplyNct6687DrFanControl()` 最多重试 3 次（L1429-1445）。
- `SaveDefaultFanControl` 对 DR 保存 `mode & (1 << FAN_CONTROL_MODE_BIT[index])`（L1455-1465）；`Restore` 用 `TryApplyNct6687DrFanControl` 在同一个配置 phase 里恢复原 bit（不是盲目清 0）（L1488-1498）。

## B4. 已知限制（源码里明说或能直接推出的）

- **“next 8” 全是猜测**：6683/6686/6687 的注释写 `Next 8 fans will be 0xE00..0xE07`（PWM out）、`Possibly 0x260..0x267 but can't confirm`（command）、`Not sure of next 8, MSI won't provide info`（mode/request）。不要把这些当确认数据。
  `来源：Nct677X.cs → 构造函数 L98-101 的注释`
- **新 800 系板子风扇映射变了**：`These work on older NCT6687D boards, but only fans 0, 1 and 3 on newer (X870 and Z890) motherboards.`（L96）
  `来源：Nct677X.cs → 构造函数 NCT6683D/6686D/6687D 分支的注释，L95-96`
- **17 个风扇 vs 8 个控制通道**：`Fans.Length = 17`，`Controls.Length = 8`（L506-507）；`FAN_PWM_OUT_REG` 只到 8 个。`FAN_PWM_COMMAND_REG` 和 `FAN_PWM_OUT_REG` 只覆盖前 8 路。`SuperIOHardware.cs` 的 6686/6687 板型表也是按 manufacturer/model 特判（L424-654）。
  `来源：Nct677X.cs → 构造函数 L503-509、L98-101；SuperIOHardware.cs → GetBoardSpecificConfiguration() L424-654`
- **`_fanCountRegister = [0x852]` 只有一项**：6683D/6686D/6687D 只有 index 16 的 0x852 走 13-bit count（源码注释：部分 NCT6687D 板上的 SYS Fan 7）；其余 16 个风扇寄存器是直接 RPM。如果统一套 1.35e6/count 会读错。`来源：Nct677X.cs → 构造函数 L568-577；UpdateSensors() L1074-1108`
- **`NCT6687D` 的特例**：`Update13BitFan` 仅在 `Chip is Chip.NCT6687D && high == 0xFF && low == 0xF8` 时把 0x852 判 0（L1048-1051）。`NCT6686D` 的 0x852 也走同类 13-bit（fcrList 共用），但没有这条特例。
  `来源：Nct677X.cs → Update13BitFan()，L1045-1070`
- **没有任何自动模式读数**：`Controls[i]` 直接由 `FAN_PWM_OUT_REG` / 2.55 四舍五入得出，不读 mode 位（对比 ITE 用 bit7 判 auto）。
  `来源：Nct677X.cs → UpdateSensors()，L1110-1123`
- **NCT6687DR 只会在 MSI 的 B840/B850/B860/X870/Z890 板名上一路识别为 NCT6687DR**（L411-424），否则同样的 0xD5/0x92 走 NCT6687D 的旧映射；其 16 个通道里还有 `0xFFF` 的无效槽（`IsNct6687DrFanControlValid` 会拒绝控制）。
  `来源：LpcIO.cs → DetectWinbondFintek() L411-424；Nct677X.cs → IsNct6687DrFanControlValid() L1334-1341`
- **NCT668x 的 0x180 bit7 初始化写、0x1BB..0x1BF 电压使能写在构造时无条件执行**（L584-588、L653-658），每次构造都会做。
  `来源：Nct677X.cs → 构造函数 NCT6683D/6686D/6687D 分支 L583-595；NCT6687DR 分支 L653-665`
- **未确认的部分**：源码没有给出 NCT668x 的硬件寄存器语义文档（比如 FAN 寄存器单位到底是 RPM 还是 count 的规范来源）。直接从代码看，普通 `_fanRpmRegister` 是 `(high<<8)|low` 原样当 RPM 用；这是代码行为，不是上游文档背书 → **未确认其物理单位**。同理 `FAN_PWM_OUT_REG` 的 0-255 值按 `value/2.55` 转百分比是 LHM 的假设，不是寄存器文档。
  `来源：Nct677X.cs → UpdateSensors() L1074-1108、L1110-1123（无寄存器文档，仅代码行为）`

---

## 附：上游寄存器层面的 7 条实现硬坑（本地仓库阻塞项另见文首 R1-R6）

1. **NCT668x 不是 NCT677x 的 bank 写法**：`base+0x04` 是 ESIO page 端口，写前轮询到 0xFF，写完用 0xFF 释放（500ms 超时强释放）；`base+0x05` index、`base+0x06` data。NCT677x 是 `base+0x05=0x4E` → `base+0x06=bank`。
2. **ITE 有 ext 的芯片写 PWM 要先清 `FAN_PWM_CTRL_REG` 的 bit7（自动位）**：`initial & 0x7F`（IT8689E 是固定 0x7F）再写 `FAN_PWM_CTRL_EXT_REG = 0..255`；无 ext 的芯片只能 `value >> 1` 写 7 位（0..127）。
3. **ITE 的 bank 会丢**：`IT8665E`/`IT8655E` 每次 `Update()` 要先 `SelectBank(0)`（修复 #780）；`IT8689E` 有 4 个 bank（`_bankCount=4`）。`SelectBank` 是读 0x06 → `& 0x9F` → `| bank<<5` → 写回。
4. **0x4E 的 ITE 芯片若 `ReadWord(0x20)` 已不是 0xFFFF，不要再 `IT87Enter()`**（会让 IT8792 报 0x8883）；且 0x4E 的 `IT87Exit()` 分支是 no-op，不写 0x02。
5. **NCT668x 的 fan 读数不要套 ITE 的 1.35e6/count**：普通 `_fanRpmRegister` 直接是 `(high<<8)|low`；只有 `0x852`（`_fanCountRegister`）走 13-bit count 公式。NCT668x 的 17 个 Fans 里只有前 8 个有 Controls。
6. **IT87xx 电压增益按型号**（0.0109/0.011/0.012/0.016），IT8792E 在 Linux 与 Gigabyte/SIV 间有冲突；**IT87xx 温度只接受 1..126**（`< sbyte.MaxValue and > 0`），没有小数位，不像 NCT679x 有 0.5℃ 位。
7. **NCT6687DR 是单独一套**：只有 MSI 的 B840/B850/B860/X870/Z890 板名会识别；手动 PWM 要经过 0xCF8 状态（LOCK/PHASE/CHECK_DONE/INVALID）与 0xA01 的 REQ(0x80)/DONE(0x40) 握手，最多重试 3 次；`0xFFF` 槽位不支持控制（`IsNct6687DrFanControlValid` 拒绝）。

（以上每条的来源见对应正文章节。）
