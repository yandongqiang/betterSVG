//! 与界面无关的数据模型：解析、转换选项辅助与格式化。
//!
//! 这些逻辑从界面（`src/app.rs`）中抽离，
//! 以 CPUI 即时模式需要的纯数据形式提供。

use std::path::Path;
use std::sync::Arc;

use bettersvg::clipboard::{ClipboardData, ClipboardSnapshot};
use bettersvg::converter::raster::{decode_bmp, parse_dib, parse_png, raster_drawing};
use bettersvg::converter::svg::SvgOutput;
use bettersvg::converter::{
    ColorMode, ConvertOptions, Drawing, Item, SourceKind, UnitSystem, parse_emf, parse_wmf,
};

/// 预览图最长边（像素）。
pub const PREVIEW_MAX_SIDE: u32 = 1400;

/// 已解析的图形文档，可反复用不同选项渲染。
#[derive(Debug)]
pub struct ParsedDoc {
    pub drawing: Arc<Drawing>,
    /// 剪贴板来源格式名称，或文件名。
    pub origin: String,
    pub byte_len: usize,
    /// 保存 SVG 时的默认文件名（不含扩展名）。
    pub suggested_name: String,
    pub from_file: bool,
}

/// 视图状态。
#[derive(Debug, Clone)]
pub enum ViewState {
    Empty {
        hint: Option<String>,
        formats: Vec<String>,
    },
    Loading {
        label: String,
    },
    Error {
        title: String,
        message: String,
        retry_clipboard: bool,
    },
    Ready,
}

/// 一次剪贴板读取的结果。
pub enum LoadOutcome {
    Doc(ParsedDoc),
    Empty {
        formats: Vec<String>,
    },
    /// 剪贴板里只有普通位图，不是 CAD 矢量图：忽略，不转换、不修改。
    NotCad {
        formats: Vec<String>,
    },
    OwnSvg,
    Busy(String),
    Error(String),
}

pub const MAX_INPUT_FILE_BYTES: u64 = 64 * 1024 * 1024;

pub fn round2(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    let scaled = v * 100.0;
    if scaled.is_finite() {
        scaled.round() / 100.0
    } else {
        v
    }
}

pub fn format_bytes(n: usize) -> String {
    if n >= 1024 * 1024 {
        format!("{:.2} MB", n as f64 / (1024.0 * 1024.0))
    } else if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

pub fn summarize_formats(formats: &[String]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for f in formats {
        if !names.contains(&f.as_str()) {
            names.push(f.as_str());
        }
        if names.len() == 5 {
            break;
        }
    }
    let mut text = names.join("、");
    if formats.len() > names.len() {
        text.push_str(&format!(" 等 {} 种", formats.len()));
    }
    if text.chars().count() > 60 {
        text = text.chars().take(58).collect::<String>();
        text.push('…');
    }
    text
}

pub fn embedded_png_dims(drawing: &Drawing) -> Option<(u32, u32)> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    drawing.items.iter().find_map(|item| match item {
        Item::Image(image)
            if image.png.len() >= 24
                && &image.png[0..8] == PNG_SIG
                && &image.png[12..16] == b"IHDR" =>
        {
            let w =
                u32::from_be_bytes([image.png[16], image.png[17], image.png[18], image.png[19]]);
            let h =
                u32::from_be_bytes([image.png[20], image.png[21], image.png[22], image.png[23]]);
            if w == 0 || h == 0 { None } else { Some((w, h)) }
        }
        _ => None,
    })
}

pub fn color_mode_hint(mode: ColorMode) -> &'static str {
    match mode {
        ColorMode::Preserve => "保持 CAD 中的原始颜色。",
        ColorMode::WhiteToBlack => "把白色线条与文字改成黑色，普通填充保持原色，适合白底文档。",
        ColorMode::Monochrome => "线条与文字统一为黑色，适合黑白打印。",
    }
}

/// 按当前单位制显示英寸数值。
pub fn inch_text(inch: f64, unit: UnitSystem) -> String {
    match unit {
        UnitSystem::Imperial => format!("{:.3} 英寸", inch),
        UnitSystem::Metric => format!("{:.2} mm", inch * 25.4),
    }
}

/// 按当前单位制显示毫米数值。
pub fn length_text(mm: f64, unit: UnitSystem) -> String {
    match unit {
        UnitSystem::Imperial => format!("{:.3} 英寸", mm / 25.4),
        UnitSystem::Metric => format!("{:.2} mm", mm),
    }
}

/// 解析 WMF：优先用原生解析器（跨平台），失败时再回退到 Windows 系统转换。
pub fn parse_wmf_bytes(bytes: &[u8]) -> Result<Drawing, String> {
    match parse_wmf(bytes) {
        Ok(mut drawing) => {
            drawing.source = SourceKind::Wmf;
            Ok(drawing)
        }
        Err(err) => {
            #[cfg(windows)]
            if let Some(emf) = bettersvg::clipboard::wmf_to_emf(bytes) {
                if let Ok(mut drawing) = parse_emf(&emf) {
                    drawing.source = SourceKind::Wmf;
                    return Ok(drawing);
                }
            }
            Err(err.to_string())
        }
    }
}

pub fn outcome_from_snapshot(snapshot: ClipboardSnapshot) -> LoadOutcome {
    if let Some(error) = snapshot.error {
        return LoadOutcome::Busy(error);
    }
    let has_svg = snapshot
        .formats
        .iter()
        .any(|f| f == "image/svg+xml" || f == "SVG");
    if let Some(data) = snapshot.data {
        // 只有 CAD 矢量元文件会走到这里；普通位图不会作为转换数据出现。
        let origin = data.origin();
        let from_wmf = origin.contains("WMF");
        let result = match &data {
            ClipboardData::Emf { bytes, .. } => {
                if from_wmf {
                    parse_wmf_bytes(bytes)
                } else {
                    parse_emf(bytes).map_err(|e| e.to_string())
                }
            }
        };
        return match result {
            Ok(drawing) => LoadOutcome::Doc(ParsedDoc {
                drawing: Arc::new(drawing),
                origin: origin.to_string(),
                byte_len: data.byte_len(),
                suggested_name: "clipboard".into(),
                from_file: false,
            }),
            Err(err) => LoadOutcome::Error(err.to_string()),
        };
    }
    // 没有 CAD 矢量数据时：本程序自己复制的 SVG 保持原状态。
    if has_svg {
        return LoadOutcome::OwnSvg;
    }
    // 只有普通位图：忽略，不进入 parse_*，也不对位图做任何属性修改。
    if snapshot.non_cad {
        return LoadOutcome::NotCad {
            formats: snapshot.formats,
        };
    }
    LoadOutcome::Empty {
        formats: snapshot.formats,
    }
}

pub fn parse_file_bytes(path: &Path, bytes: &[u8]) -> Result<ParsedDoc, String> {
    if bytes.is_empty() {
        return Err("文件为空".into());
    }
    if bytes.len() as u64 > MAX_INPUT_FILE_BYTES {
        return Err(format!(
            "文件过大（超过 {} MB 上限）",
            MAX_INPUT_FILE_BYTES / (1024 * 1024)
        ));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let stem = path
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "drawing".into());

    let is_emf = bytes.len() >= 44
        && u32::from_le_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]) == 0x464D_4520;
    let is_aldus = bytes.len() >= 22
        && u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) == 0x9AC6_CDD7;
    let is_wmf_header = bytes.len() >= 18
        && matches!(u16::from_le_bytes([bytes[0], bytes[1]]), 1 | 2)
        && u16::from_le_bytes([bytes[2], bytes[3]]) == 9;
    let is_png = bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    let make = |drawing: Drawing| ParsedDoc {
        drawing: Arc::new(drawing),
        origin: name.clone(),
        byte_len: bytes.len(),
        suggested_name: stem.clone(),
        from_file: true,
    };

    if ext == "emf" || is_emf {
        let drawing = parse_emf(bytes).map_err(|e| e.to_string())?;
        return Ok(make(drawing));
    }
    if ext == "wmf" || is_aldus || is_wmf_header {
        let drawing = parse_wmf_bytes(bytes)?;
        return Ok(make(drawing));
    }
    if ext == "png" || is_png {
        let drawing = parse_png(bytes).map_err(|e| e.to_string())?;
        return Ok(make(drawing));
    }
    if ext == "bmp" || bytes.starts_with(b"BM") {
        let image = decode_bmp(bytes).map_err(|e| e.to_string())?;
        return Ok(make(raster_drawing(&image)));
    }
    if ext == "dib" {
        let drawing = parse_dib(bytes).map_err(|e| e.to_string())?;
        return Ok(make(drawing));
    }
    Err("无法识别的文件格式，请选择 EMF、WMF、PNG、BMP 或 DIB 文件".into())
}

/// 一次「检测到新的 CAD 剪贴板内容」后，是否应自动转换并写回剪贴板。
///
/// 纯函数：只根据开关、来源（轮询/手动）、内容是否为 CAD 矢量文档、
/// 剪贴板序列号与历史失败记录做决定，便于单测。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoConvertDecision {
    /// 自动转换并写回剪贴板。
    Trigger,
    /// 自动转换开关未开启。
    SwitchOff,
    /// 不是轮询检测到的变化（例如启动时读取或手动读取）。
    NotFromWatch,
    /// 剪贴板内容不是 CAD 矢量文档（普通位图、文本、SVG 等）。
    NotCad,
    /// 是本程序自己刚写入剪贴板的 SVG。
    OwnSequence,
    /// 该序列号此前自动转换失败过，跳过避免死循环。
    FailedBefore,
}

/// 自动转换决策（纯函数）。
pub fn auto_convert_decision(
    auto_convert: bool,
    from_watch: bool,
    is_cad_doc: bool,
    sequence: u32,
    own_sequence: Option<u32>,
    failed_sequences: &[u32],
) -> AutoConvertDecision {
    if !auto_convert {
        return AutoConvertDecision::SwitchOff;
    }
    if !is_cad_doc {
        return AutoConvertDecision::NotCad;
    }
    if !from_watch {
        return AutoConvertDecision::NotFromWatch;
    }
    if own_sequence == Some(sequence) {
        return AutoConvertDecision::OwnSequence;
    }
    if failed_sequences.contains(&sequence) {
        return AutoConvertDecision::FailedBefore;
    }
    AutoConvertDecision::Trigger
}

fn float_differs(a: f64, b: f64) -> bool {
    if a.is_nan() && b.is_nan() {
        return false;
    }
    if !a.is_finite() || !b.is_finite() {
        return a.to_bits() != b.to_bits();
    }
    (a - b).abs() > 1e-9
}

pub fn options_differ(a: &ConvertOptions, b: &ConvertOptions) -> bool {
    a.trim != b.trim
        || float_differs(a.margin_mm, b.margin_mm)
        || a.background != b.background
        || a.color_mode != b.color_mode
        || float_differs(a.line_scale, b.line_scale)
        || float_differs(a.min_line_width_mm, b.min_line_width_mm)
        || float_differs(a.output_scale, b.output_scale)
        || a.line_width_mode != b.line_width_mode
        || float_differs(a.fixed_width_inch, b.fixed_width_inch)
        || a.fill_color_mode != b.fill_color_mode
        || a.image_size_mode != b.image_size_mode
        || float_differs(a.rotation_deg, b.rotation_deg)
        || a.white_line_to_black != b.white_line_to_black
        || float_differs(a.margin_percent, b.margin_percent)
        || a.remove_unneeded_lines != b.remove_unneeded_lines
        || a.unit_system != b.unit_system
        || a.aci_table.entries != b.aci_table.entries
}

/// 当前选项是否与默认值不同（用于「恢复默认」按钮的可用状态）。
pub fn options_differ_from_default(options: &ConvertOptions) -> bool {
    options_differ(options, &ConvertOptions::default())
}

/// 汇总解析与渲染阶段的提示（去重，含跳过的记录与不支持的记录）。
pub fn collect_warnings(drawing: &Drawing, output: &SvgOutput) -> Vec<String> {
    let mut warnings: Vec<String> = Vec::new();
    for w in drawing.warnings.iter().chain(output.warnings.iter()) {
        if !warnings.contains(w) {
            warnings.push(w.clone());
        }
    }
    if drawing.stats.skipped_records > 0 {
        let msg = format!("已忽略 {} 条无法识别的记录", drawing.stats.skipped_records);
        if !warnings.contains(&msg) {
            warnings.push(msg);
        }
    }
    if !drawing.stats.unsupported.is_empty() {
        // 已逐条提示过的项不再在汇总里重复列出，避免同一项显示两条警告。
        let remaining: Vec<&str> = drawing
            .stats
            .unsupported
            .keys()
            .map(|s| s.as_str())
            .filter(|name| {
                let single = format!("已忽略暂不支持的内容：{name}");
                !warnings.iter().any(|w| w == &single)
            })
            .collect();
        if !remaining.is_empty() {
            let mut names: Vec<&str> = remaining.clone();
            names.sort_unstable();
            names.truncate(3);
            let mut msg = format!("忽略了暂不支持的记录：{}", names.join("、"));
            if remaining.len() > 3 {
                msg.push_str(" 等");
            }
            if !warnings.contains(&msg) {
                warnings.push(msg);
            }
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use bettersvg::converter::{
        BackgroundMode, ColorMode, FillColorMode, ImageSizeMode, LineWidthMode, render_svg,
    };

    #[test]
    fn parses_sample_emf_and_renders_svg() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../bettersvg/tests/fixtures/sample_emfonly.emf");
        let bytes = std::fs::read(&path).expect("读取测试 EMF 样本");
        let doc = parse_file_bytes(&path, &bytes).expect("解析 EMF");
        assert_eq!(doc.drawing.source, SourceKind::Emf);
        assert!(doc.drawing.page_width_mm > 0.0 && doc.drawing.page_height_mm > 0.0);

        let output = render_svg(&doc.drawing, &ConvertOptions::default());
        assert!(output.svg.contains("<svg"));
        assert!(output.width_mm > 0.0 && output.height_mm > 0.0);
    }

    #[test]
    fn default_options_match_expected_values() {
        let options = ConvertOptions::default();
        assert!(options.trim);
        assert_eq!(options.margin_mm, 1.0);
        assert_eq!(options.background, BackgroundMode::Transparent);
        assert_eq!(options.color_mode, ColorMode::WhiteToBlack);
        assert_eq!(options.line_width_mode, LineWidthMode::Multiplier);
        assert_eq!(options.fill_color_mode, FillColorMode::Keep);
        assert_eq!(options.image_size_mode, ImageSizeMode::DontChange);
        assert!(options.white_line_to_black);
        assert_eq!(options.unit_system, UnitSystem::Imperial);
        assert!(!options.aci_table.entries.is_empty());
        assert!(!options_differ_from_default(&options));

        let mut changed = options.clone();
        changed.rotation_deg = 90.0;
        assert!(options_differ_from_default(&changed));
    }

    #[test]
    fn unit_formatting_follows_unit_system() {
        assert_eq!(inch_text(1.0, UnitSystem::Imperial), "1.000 英寸");
        assert_eq!(inch_text(1.0, UnitSystem::Metric), "25.40 mm");
        assert_eq!(length_text(25.4, UnitSystem::Imperial), "1.000 英寸");
        assert_eq!(length_text(25.4, UnitSystem::Metric), "25.40 mm");
    }

    #[test]
    fn rejects_unknown_file_format() {
        let err = parse_file_bytes(Path::new("drawing.txt"), b"hello").unwrap_err();
        assert!(err.contains("无法识别的文件格式"));
        assert!(parse_file_bytes(Path::new("empty.emf"), b"").is_err());
    }

    #[test]
    fn auto_convert_triggers_only_for_new_cad_from_watch() {
        // 开关开启 + 轮询检测到新的 CAD 文档 + 非自身序列 → 触发。
        assert_eq!(
            auto_convert_decision(true, true, true, 42, Some(7), &[]),
            AutoConvertDecision::Trigger
        );
        // 开关关闭 → 不触发。
        assert_eq!(
            auto_convert_decision(false, true, true, 42, None, &[]),
            AutoConvertDecision::SwitchOff
        );
        // 非 CAD（位图 / 文本 / SVG）→ 不触发。
        assert_eq!(
            auto_convert_decision(true, true, false, 42, None, &[]),
            AutoConvertDecision::NotCad
        );
        // 启动/手动读取（非轮询变化）→ 不改写剪贴板。
        assert_eq!(
            auto_convert_decision(true, false, true, 42, None, &[]),
            AutoConvertDecision::NotFromWatch
        );
        // 自身 copy_svg 产生的序列 → 不触发，避免自我循环。
        assert_eq!(
            auto_convert_decision(true, true, true, 99, Some(99), &[]),
            AutoConvertDecision::OwnSequence
        );
        // 失败过的序列号 → 跳过，避免反复重试。
        assert_eq!(
            auto_convert_decision(true, true, true, 42, None, &[42, 43]),
            AutoConvertDecision::FailedBefore
        );
        // 另一个新序列仍可触发。
        assert_eq!(
            auto_convert_decision(true, true, true, 44, None, &[42, 43]),
            AutoConvertDecision::Trigger
        );
    }

    #[test]
    fn options_differ_handles_nan_and_round2_guards_non_finite() {
        let mut opts = ConvertOptions::default();
        opts.margin_mm = f64::NAN;
        assert!(options_differ_from_default(&opts));
        assert_eq!(round2(f64::NAN), 0.0);
        assert_eq!(round2(f64::INFINITY), 0.0);
    }

    #[test]
    fn embedded_png_dims_checks_full_signature_and_nonzero_dims() {
        let mut drawing = Drawing {
            source: bettersvg::converter::SourceKind::Emf,
            page_width_mm: 100.0,
            page_height_mm: 100.0,
            items: Vec::new(),
            stats: bettersvg::converter::ParseStats::default(),
            warnings: Vec::new(),
            fallback_texts: 0,
        };
        let mut bad = vec![0u8; 24];
        bad[0..4].copy_from_slice(&[0x89, b'P', b'N', b'G']);
        drawing
            .items
            .push(Item::Image(bettersvg::converter::ImageItem {
                x: 0.0,
                y: 0.0,
                width: 10.0,
                height: 10.0,
                opacity: 1.0,
                png: bad,
                clip: None,
            }));
        assert_eq!(embedded_png_dims(&drawing), None);
    }
}
