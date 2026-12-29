# Maxsun ENE 6k7750 协议参考（第三方，仅作参考）

`Maxsun_ENE_Chip_6k7750.js` 是社区 SignalRGB 插件：

- 作者：Sky（插件文件头署名 QQ 3814725166）
- 来源：https://gitlab.com/nollie/chinese-motherboard-signalrgb-plugin
- 抓取时间：2026-10-08，内容未改动
- **许可状态：无许可声明**。该文件及上述仓库快照中没有 LICENSE 或授权条款，
  因此不能假定插件代码可自由复制/再分发；详见 `NOTICE.md` 的
  「ENE 6k7750 ARGB protocol」一节。

**用途**：只作为**协议参考**，用来在 `src/rgb/` 中实现 fan-tune 自己的主板
ARGB 控制（只转录少量寄存器地址与命令字节等协议常量，未复制插件代码）。

> 引用更正：旧版本本文件指向 `examples/rgb_probe.rs` 与 `README.md` 的
> 「RGB 灯控」一节；`examples/rgb_probe.rs` 已不存在，README 中对应的说明
> 在 `## Lights` 一节，完整中文说明见 `USAGE.zh-CN.md` §11。

该文件不随程序分发、不参与构建、不作为依赖，版权归原作者。本仓库其余代码与之无关。
