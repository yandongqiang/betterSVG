# betterSVG

把 CAD 软件复制到剪贴板的矢量图（EMF / WMF）转换为 SVG，以便在 Word、OnlyOffice 等文档中作为矢量图粘贴。

![betterSVG 主界面](docs/preview-main.png)

## 功能特性

- **EMF / WMF → SVG**：原生解析 EMF 与 WMF 图元文件，输出纯矢量 SVG；Windows 下 WMF 也可通过系统 API 转为 EMF 后再转换。支持 EMF 裁剪区域（clip region），按裁剪范围输出 `<clipPath>`，并随 `SaveDC` / `RestoreDC` 保存恢复。
- **文字保留矢量**：使用系统字体把文字转换为矢量轮廓，不依赖目标电脑的字体；少数无法取得轮廓的文字会保留为 SVG `<text>` 并给出提示。
- **完整转换选项**：
  - 左侧单栏「常规选项」：清除 AutoCAD 背景色、按实体范围裁剪、线和文本颜色（全部改黑 / 白线改黑 / 保持原色）、线宽（线宽不变(细线) / 倍率(原版)）、填充颜色（全部改黑 / 保持原色）、旋转（滑条与 0° / 90° / 180° / 270° 快捷按钮）。
  - 可拖动的「高级选项」弹窗：页边距与修剪留白百分比、删除不需要的线、固定线宽、线宽倍率、最小线宽、高级 ACI 线色 / 填充色 / 线宽映射、5 种推荐图像尺寸模式（不修改 / 按比例缩放 / 指定宽度 / 指定高度 / 比例）、输出尺寸倍率、ACI 1–255 虚拟列表与颜色编辑，以及「恢复全部默认」「帮助」「取消」「确定」。
- **纯矢量剪贴板兼容**：复制到剪贴板时写入 `image/svg+xml`、`SVG` 与不含 CF_HTML 头的 HTML 片段（内含 SVG data URI），不写入任何位图格式。Word 中粘贴为 SVG 对象，OnlyOffice 中粘贴为矢量图。
- **自动读取与自动转换**：开启后监听剪贴板变化；自动转换会在检测到新的 CAD 剪贴板内容时转换并写回剪贴板，写回前校验剪贴板序列号，避免覆盖用户新复制的内容。
- **实时预览**：后台线程完成转换与栅格化预览，过期结果自动丢弃，界面保持流畅；右侧显示预览，下方显示来源信息与输出结果。
- **预设持久化**：转换选项、ACI 映射表与自动读取 / 自动转换开关自动保存为默认预设（400ms 防抖并在退出时落盘），损坏的配置文件自动回退默认值。
- **多种输入**：可打开本地 EMF / WMF 文件，也支持直接打开 PNG / BMP / DIB 位图；从剪贴板读取时仅处理 CAD 矢量图（EMF / WMF / 注册格式 EMF），普通位图会被忽略。EMF 中内嵌的位图会作为 PNG 保留在 SVG 中。

![高级选项弹窗](docs/preview-advanced.png)

## 系统要求

- Windows 10 及以上
- 从源码构建需要 Rust 1.89 或更高版本（edition 2024）

## 构建与运行

```bash
# 运行全部测试（核心库 58 + 样例 5 + 界面 19，共 82 项）
cargo test --workspace

# 构建发布版界面程序
cargo build --release --bin betterSVG

# 运行
target/release/betterSVG.exe
```

依赖已缓存时可加 `--offline` 离线构建/测试（例如 `cargo build --release --offline --bin betterSVG`）。也可以直接把图元文件或位图作为参数打开：

```bash
target/release/betterSVG.exe crates/bettersvg/tests/fixtures/sample_emfonly.emf
```

## 使用说明

- **读取剪贴板**：点击「读取剪贴板」或按 `Ctrl+R`，读取剪贴板中的 EMF / WMF 内容并生成预览。
- **打开文件**：点击「打开文件…」或按 `Ctrl+O`，选择本地 `.emf` / `.wmf` 文件，或 `.png` / `.bmp` / `.dib` 位图文件。
- **自动读取 / 自动转换**：顶部工具栏开关。自动读取仅更新预览；自动转换会在检测到新的 CAD 剪贴板内容时转换并写回剪贴板，随后可直接在 Word 或 OnlyOffice 中粘贴。高级选项弹窗打开时主界面与快捷键不可交互。
- **保存 SVG**：点击「保存 SVG…」或按 `Ctrl+S`，将当前 SVG 保存到文件。
- **复制 SVG**：点击「复制 SVG」或按 `Ctrl+C`，将转换后的 SVG 写入剪贴板，随后可在 Word 或 OnlyOffice 中按 `Ctrl+V` 粘贴为矢量图。
- **关于 / 帮助**：点击工具栏「关于/帮助」查看版本、快捷键与支持格式说明，并可点击「检查更新」查询 GitHub Releases 最新版本。
- **设置保存位置**：默认 `%APPDATA%\bettersvg\settings.json`；`APPDATA` 不可用时回退到可执行文件目录下的 `bettersvg\settings.json`。左侧面板顶部显示「自动保存默认值」。

## 项目结构

```text
betterSVG/
├── Cargo.toml                  # Cargo workspace 根配置、版本与发布 profile
├── Cargo.lock
├── README.md
├── LICENSE                     # MIT
├── THIRD_PARTY_LICENSES.md     # 第三方依赖许可说明
├── LICENSES/Apache-2.0.txt     # CPUI 等依赖的 Apache-2.0 全文
├── CHANGELOG.md
├── docs/                       # README 预览截图
├── .github/workflows/
│   ├── ci.yml                  # push / PR 测试、发布构建与产物上传
│   └── release.yml             # 推送 v* 标签时创建 GitHub Release
└── crates/
    ├── bettersvg/              # 核心库：EMF/WMF 解析、转换、位图回退与剪贴板
    │   ├── src/
    │   │   ├── clipboard/      # Windows 剪贴板读写与平台回退
    │   │   └── converter/      # EMF/WMF 解析、文字轮廓、SVG 输出、位图
    │   └── tests/              # 端到端测试与 EMF/WMF 样例
    └── bettersvg-app/          # 基于 CPUI 的图形界面（可执行文件 betterSVG.exe）
        ├── assets/             # 程序图标（icon.ico / icon.png）
        ├── build.rs            # Windows 下嵌入 exe 图标资源（winresource）
        └── src/                # main / app / model / render / settings / updater
```

## 持续集成与发布

- **CI**（`.github/workflows/ci.yml`）：`push` 到 `main` / `master`、Pull Request 及手动触发时，在 `windows-latest` 上运行 `cargo test --workspace --locked` 与 `cargo build --release --bin betterSVG --locked`，并上传 `betterSVG.exe` 构建产物。
- **Release**（`.github/workflows/release.yml`）：推送 `v*` 标签（如 `v0.2.2`）时运行测试与发布构建，并通过 `softprops/action-gh-release` 发布 GitHub Release，附带 `betterSVG.exe`、`betterSVG.exe.sha256` 校验文件与自动生成的发布说明；带预发布后缀的标签（如 `v0.2.2-rc1`）会标记为预发布。

## 许可证

- 本项目自身以 MIT 许可证发布，详见 [LICENSE](LICENSE)。
- 图形界面依赖的 CPUI（`cpui`、`cpui-render`、`cpui-icons` 0.4.0）以 Apache-2.0 许可证授权，全文见 [LICENSES/Apache-2.0.txt](LICENSES/Apache-2.0.txt)。
- 其余第三方依赖的许可说明见 [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)。
