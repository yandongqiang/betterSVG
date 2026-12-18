# 第三方许可证说明

betterSVG 自身以 MIT 许可证发布，全文见根目录 `LICENSE`。

本项目在构建时依赖若干第三方 Rust crate，它们各自保留原有许可证。以下列出主要的直接依赖；完整的传递依赖及其许可证可通过 `cargo metadata` 或 `cargo deny` 等工具查看。

## 核心库 `bettersvg`

| 依赖 | 版本 | 许可证 |
| --- | --- | --- |
| `ab_glyph` | 0.2 | Apache-2.0 |
| `base64` | 0.22 | MIT OR Apache-2.0 |
| `fontdb` | 0.23 | MIT |
| `image` | 0.25 | MIT OR Apache-2.0 |
| `png` | 0.17 | MIT OR Apache-2.0 |
| `windows-sys` | 0.61 | MIT OR Apache-2.0 |
| `resvg`（仅测试） | 0.45 | Apache-2.0 OR MIT |

## 图形界面 `betterSVG`

| 依赖 | 版本 | 许可证 |
| --- | --- | --- |
| `bettersvg` | 0.2.0 | MIT（本项目） |
| `cpui` | 0.4.0 | Apache-2.0 |
| `cpui-render` | 0.4.0 | Apache-2.0 |
| `cpui-icons` | 0.4.0 | Apache-2.0 |
| `resvg` | 0.45.1 | Apache-2.0 OR MIT |

### CPUI

`cpui`、`cpui-render`、`cpui-icons` 0.4.0 均以 Apache License 2.0 授权，许可证全文见 `LICENSES/Apache-2.0.txt`。

根据上游 NOTICE：

- CPUI：Copyright 2026 Chenyme (https://github.com/chenyme) and DEEIX AI (https://deeix.com)
- 渲染层 `cpui-render` 衍生自 Winc (https://github.com/DEEIX-AI/Winc)，Copyright 2026 Chenyme and DEEIX AI，以 Apache License 2.0 授权。
- 该许可证不授予使用 CPUI 名称或标志的许可，详见上游 TRADEMARKS.md。

## 其他传递依赖

其余传递依赖主要采用 MIT、Apache-2.0、BSD-3-Clause、ISC、Zlib、Unicode-3.0 等宽松许可证（例如 `tiny-skia` 为 BSD-3-Clause，`winit` 为 Apache-2.0，`softbuffer` 为 MIT OR Apache-2.0，`windows` 为 MIT OR Apache-2.0，`icu-*` 系列为 Unicode-3.0）。具体版本与许可证以 `Cargo.lock` 和 `cargo metadata` 输出为准。
