# Budget 模式设计 —— "恒温器"式风扇控制

> 状态：**阶段 1 与阶段 2 已在 v0.2.0 实现**（见 `src/algo.rs`、`USAGE.zh-CN.md` §5.1）；
> 阶段 3（per-source 独立预算）仍未实现。本文原为设计草案，以下「待决策点」与
> 「分阶段实施」保留为当时的设计记录，并标注实际落地结果。
> 一句话原则：**温度不是要压低的东西，是要花的预算；预算内的温度免费，越线才付噪音。**

## 1. 问题定义

现有所有模式（Curve/Manual/Auto）本质是**开环映射**：

```
温度 --(曲线查表)--> 占空比
```

两个天生缺陷：
1. **不管结果**：83 °C 映射 90% 就写 90%，至于当时 55% 是否就够，它不知道也不关心；
2. **不抗漂移**：室温升降、滤网积灰、风扇老化后散热效率变了，曲线照旧执行，实际结果全变。

预算模式改成**闭环**：

```
温度预算 --(误差反馈)--> 占空比调节 --> 实测温度 --> 回到比较
```

稳态温度不再是曲线的副产品，而是**设计目标**：用刚好够的转速，把每个热源维持在它的预算之内。

## 2. 核心概念

| 概念 | 含义 | 配置字段 |
|---|---|---|
| `budget_c` | 越线阈值。温度高于它 = 必须加风 | 已实现 |
| 合格带 | `[budget_c - hysteresis_c, budget_c]`，温度落在这里 = 什么都不做 | 复用 `hysteresis_c` 作为带宽（已实现） |
| 越线加风 | `temp > budget_c` → 目标 100%，由 `ramp_up_pct_s` 决定爬升速度 | 复用（已实现） |
| 富余退风 | `temp < budget_c - band` → 目标 0%，由 `ramp_down_pct_s` 决定下降速度 | 复用（已实现） |
| 紧急顶格 | `temp > budget_c + emergency_margin`（默认 8 °C）→ 绕过限速立即 100% | 已实现，`EMERGENCY_MARGIN_C = 8.0`、回落 `EMERGENCY_RELEASE_C = 3.0` |

实际实现中 `budget_c = 0`（或非有限值）回退成普通曲线行为，不会停转；
学习下探（阶段 2）以 `-2%`（`PROBE_STEP`）试探、冷却 300–1800 s
指数退避。详见 `src/algo.rs::budget_decide` / `budget_probe`。

**为什么用双阈值（bang-bang + deadband）而不是 PID**：风扇系统有大滞后 + 非线性，PID 调参困难且容易振荡。双阈值 + 变化率限制在工程上更稳，语义也和苹果的解法一致——**让温度停在预算里，而不是追一个精确值**。

## 3. 决策层的接口（当时的最小改动点，现已落地）

`algo.rs::channel_target()` 的链条是：

```
组合源 → EMA → [决策] → 迟滞 → 限速 → spin-up → clamp
```

**实际做法**：`[决策]` 一段由 `budget_decide()` 产出“目标占空比”，下面的
迟滞/限速/spin-up 原样复用；状态保存在 `ChannelState`。以下为设计时的
伪代码：

```rust
// 现有
let curve_duty = eval_curve(&c.points, eff_temp);

// 新增：budget 决策产出"目标占空比"，下面的迟滞/限速/spin-up 原样复用
let target_duty = match c.mode {
    FanMode::Curve  => eval_curve(&c.points, eff_temp),
    FanMode::Budget => budget_decide(state, c, temp),   // ← 只有这一个新函数
    _ => unreachable!(),  // Manual/Auto 由 caller 分发，不进来
};

fn budget_decide(state: &ChannelState, c: &FanChannelConfig, temp: f32) -> f32 {
    let budget = c.budget_c;
    let band   = c.hysteresis_c.max(0.0);          // 带宽
    let hard   = budget + EMERGENCY_MARGIN_C;      // 8 °C
    if temp > hard          { 100.0 }              // 紧急：绕过限速（见 §4）
    else if temp > budget   { 100.0 }              // 越线：让 ramp_up 限速爬
    else if temp < budget - band { 0.0 }           // 富余：让 ramp_down 限速退
    else                    { state.last_duty }    // 带内：保持现状
}
```

关键性质：
- **输出是"趋向"而非"档位"**：给的 0/100 只是方向，真实速度由 `ramp_up_pct_s` / `ramp_down_pct_s` 控制——这两个字段从"曲线模式的防抖参数"升级为"预算模式的响应速度旋钮"，语义反而更直观；
- **迟滞链条需要特判**：`FanMode::Budget` 下，双阈值本身已构成保持带，曲线迟滞的"下降等 anchor-h"逻辑要跳过（否则两层保持带叠加，退风会卡住）；
- **spin-up 逻辑照旧**：从静止起步的踢一脚对预算模式同样必要。

## 4. 紧急路径（安全边界）

闭环是温和的，"越线 + 8 °C"必须有不受限速约束的暴力兜底：

- 复用 `ServerGuard` 的模式（latch + 迟滞释放）：越过 `budget + 8` 触发，回落到 `budget + 3` 释放；
- 触发期间 `duty = 100` 且**跳过 ramp 限速**（这是与普通越线的唯一区别）；
- 与现有 `SOURCE_FAIL → SAFE_DUTY 70%` 并存，互不替代：源失效走旧的，源有效但温度失控走这个。

## 5. 与 profile 的关系

| Profile | 对 Curve 的作用 | 对 Budget 的作用 |
|---|---|---|
| Gaming | 曲线按 +5 °C 评估 | 预算收紧 5 °C（更早介入），语义统一 |
| Server | 限速 + 迟滞 + EMA 封顶 | 天然适用（预算模式本来就稳）；仅保留 guard |

## 6. 配置文件（fantune.json）

```json
{
  "enabled": true,
  "name": "Fan #0 (机箱/冷排A)",
  "label": "前部进气",
  "mode": "Budget",          // 新增枚举值
  "budget_c": 62.0,          // 新增：预算阈值
  "hysteresis_c": 4.0,       // 复用为"合格带宽"
  "ramp_up_pct_s": 8.0,      // 越线后的爬升速度
  "ramp_down_pct_s": 1.5,    // 富余后的退风速度（慢！避免忽快忽慢）
  "source": "nvme:0",
  "sources": ["gpu:0", "nvme:0"],
  "combine": "Max"
}
```

兼容性纪律（照抄 config.rs 既有做法）：
- `mode: "Budget"` + `budget_c` 都是新增，旧配置不受影响；
- `budget_c` 的 serde default 设 0（0 = 未配置，engine 遇到则回退为 Curve 行为或返回 None，二选一，见 §9 决策点）；
- 必须加 legacy 加载测试（有 `legacy_config_loads_with_defaults` 的先例）。

## 7. UI 接入点（已收口的历史重复代码）

设计时的痛点是 `ui.rs` 里 mode 分发散在多处，GUI 自己还带一套控制循环。
**v0.2.0 已按 §3 抽出 `src/control.rs::ControlPass`**，GUI 与 daemon 共用同一
控制通道，Input 与预算状态在 `algo.rs` 中统一维护；单选按钮与预算输入框
在 `src/ui/mod.rs`。

## 8. 分阶段实施（实际状态）

### 阶段 1：基础恒温器（✅ v0.2.0 已交付）
- `FanMode::Budget` + `budget_decide()` + 紧急路径；
- 迟滞链条特判、限速复用；
- 配置字段 `budget_c` + legacy 测试；
- UI：单选 + 预算输入框；
- **验收**：给定一个稳定负载，温度收敛到 `[budget - band, budget]` 区间内不振荡，转速停在某一定值。

### 阶段 2：学习下探（"自适应最低转速"，✅ v0.2.0 已交付）
- 状态新增 `learned_floor: f32`（`ChannelState::learned_floor` / `learned_floor_at`）；
- 温度在带内稳定 ≥ N 分钟 → 试探性 `-2%`（`PROBE_STEP`）；若温度越线 → 回退到试探前值并记为 `learned_floor`，试探间隔指数退避（300–1800 s，最长 30 分钟一次）；
- 效果：系统自动收敛到"刚好够"的转速；**换季、积灰后自动重新学习**——这是曲线永远做不到的。
- **验收**：人为加负载（堵滤网/升温）后，学习值自动上移；撤掉后自动下探。

### 阶段 3：per-source 预算（多热源约束系统，❌ 未实现）
- 规划：配置升级为每源独立预算（`{"key": "gpu:0", "budget_c": 85}`），通道误差取"余量最小者"：
  `error = max_i(temp_i - budget_i)`，最接近越线的源主导；
- 这是"动态追踪多个热源"的完整形态；
- **验收**：两个源预算不同时，接近预算的那个单独拉动转速，另一个不参与。

## 9. 待决策点（设计时的开放项及实际取舍）

1. **`budget_c` 未配置时的行为**：回退 Curve（保守）vs 通道报错（显式）——**已定：回退 Curve**（`budget_decide` 对 `budget_c <= 0` 或非有限值直接走曲线），不会停转；
2. **预算默认值**：不给默认（用户必填）vs 按源前缀给预设表（`gpu:* → 85`, `nvme:* → 70`, `nct:* → 90`）——**已定：不给默认**（`budget_c: 0.0`，UI 提示填写）；
3. **先在哪条通道试点**：建议拿"前部进气"或"机箱扇"开刀，GPU 冷排通道暂留 Curve 对照；
4. **阶段 2 是否同期做**：**已定：同期做**，学习状态只存内存（重启重学），不写盘。

## 10. 测试清单（`algo.rs`，以上条目已覆盖）

以下为现行 `src/algo.rs` 中实际交付的对应测试（名称与草案略有出入，以代码为准）：

- `budget_holds_inside_band`：带内输入 → duty 不变；
- `budget_ramp_up_paces_the_climb` / `budget_ramp_down_paces_the_backoff`：越线/富余按限速爬升/退风；
- `budget_is_silent_around_the_line`：温度在预算线上 ±1 °C 抖动 → duty 不振荡；
- `budget_emergency_bypasses_the_ramp` / `budget_emergency_latches_until_the_release_line`：超紧急线 → 立即 100，回落到释放线才解除；
- `budget_uses_combined_sources`：多源按 combine 组合后比较预算；
- `budget_skips_curve_hysteresis`：带内保持生效且不与曲线迟滞叠加；
- `budget_unset_falls_back_to_curve`：`budget_c = 0` 回退曲线；
- `budget_probe_descends_a_steady_fan` / `budget_probe_failure_backs_off`：阶段 2 学习下探与失败回退；
- `config.rs`: `legacy_config_loads_with_defaults`（无 `budget_c` 的旧文件照常加载）。
