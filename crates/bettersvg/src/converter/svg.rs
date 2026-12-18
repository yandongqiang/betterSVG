//! 把中间场景 [`Drawing`] 序列化为 SVG 文本。

use std::fmt::Write as _;

use base64::Engine as _;

use super::{
    BackgroundMode, Bounds, ColorMode, ConvertOptions, Drawing, FillColorMode, FillRule,
    ImageSizeMode, Item, LineWidthMode, Path, PathCmd, Rgb, Shape, StrokeStyle, TextItem,
    rgb_to_aci,
};

/// 一次 SVG 渲染的结果。
#[derive(Debug, Clone, Default)]
pub struct SvgOutput {
    /// 完整的 SVG 文档文本（UTF-8）。
    pub svg: String,
    /// 输出图形宽度（毫米，等于 SVG 的 width 属性）。
    pub width_mm: f64,
    /// 输出图形高度（毫米，等于 SVG 的 height 属性）。
    pub height_mm: f64,
    /// 裁剪区域的宽度（毫米，未乘输出倍率）。
    pub view_width_mm: f64,
    /// 裁剪区域的高度（毫米，未乘输出倍率）。
    pub view_height_mm: f64,
    /// 是否真的执行了内容裁剪。
    pub trimmed: bool,
    pub shape_count: usize,
    pub text_count: usize,
    pub image_count: usize,
    /// 渲染时产生的提示（例如线宽被放大到最小线宽）。
    pub warnings: Vec<String>,
}

/// 裁剪和缩放计算后的视图。
struct View {
    min_x: f64,
    min_y: f64,
    width: f64,
    height: f64,
}

/// 旋转后扩展视图，使旋转后的图形不会被 viewBox 裁掉。
/// 旋转是刚体变换，这里只是取旋转后外接矩形，绝不对图形做非等比缩放。
fn rotate_view(view: View, degrees: f64) -> View {
    let cx = view.min_x + view.width / 2.0;
    let cy = view.min_y + view.height / 2.0;
    let (s, c) = degrees.to_radians().sin_cos();
    let x1 = view.min_x;
    let y1 = view.min_y;
    let x2 = view.min_x + view.width;
    let y2 = view.min_y + view.height;
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for (x, y) in [(x1, y1), (x2, y1), (x1, y2), (x2, y2)] {
        let (dx, dy) = (x - cx, y - cy);
        let (rx, ry) = (c * dx - s * dy + cx, s * dx + c * dy + cy);
        min_x = min_x.min(rx);
        min_y = min_y.min(ry);
        max_x = max_x.max(rx);
        max_y = max_y.max(ry);
    }
    let (width, height) = enforce_min_extent(max_x - min_x, max_y - min_y, 0.1);
    View {
        min_x,
        min_y,
        width,
        height,
    }
}

/// 给视图一个最小跨度，但按比例同时放大两边，避免独立设置宽高导致比例失真。
fn enforce_min_extent(width: f64, height: f64, min: f64) -> (f64, f64) {
    let width = if width.is_finite() && width > 0.0 {
        width
    } else {
        min
    };
    let height = if height.is_finite() && height > 0.0 {
        height
    } else {
        min
    };
    if width >= min && height >= min {
        return (width, height);
    }
    let factor = if width <= height {
        min / width
    } else {
        min / height
    };
    (width * factor, height * factor)
}

fn compute_view(drawing: &Drawing, options: &ConvertOptions) -> (View, bool, (f64, f64)) {
    let content = drawing
        .content_bounds()
        .filter(|b| b.width().is_finite() && b.height().is_finite());
    let trimmed_bounds = match content {
        Some(b) => {
            let mut margin = if options.margin_mm.is_finite() {
                options.margin_mm.clamp(0.0, 500.0)
            } else {
                0.0
            };
            // 「保留页边的空白」按页面较长边的百分比增加边距，0 表示不使用。
            if options.margin_percent.is_finite() && options.margin_percent > 0.0 {
                let base = drawing.page_width_mm.max(drawing.page_height_mm).max(0.0);
                margin += base * options.margin_percent.clamp(0.0, 100.0) / 100.0;
            }
            Some(b.expand(margin))
        }
        None => None,
    };
    let page_w = drawing.page_width_mm.max(0.1);
    let page_h = drawing.page_height_mm.max(0.1);
    let page = Bounds::new(0.0, 0.0, page_w, page_h);
    if options.trim {
        if let Some(b) = trimmed_bounds {
            let raw_width = if b.width().is_finite() {
                b.width().max(0.0)
            } else {
                0.0
            };
            let raw_height = if b.height().is_finite() {
                b.height().max(0.0)
            } else {
                0.0
            };
            let mut width = raw_width;
            let mut height = raw_height;
            // 内容完全退化为一个点时给一个正的基准尺寸，避免零尺寸 viewBox。
            if width <= 0.0 && height <= 0.0 {
                width = 0.1;
                height = 0.1;
            }
            // 按实体范围裁剪：只保留「内容包围盒 + 边距」，不再按页面比例扩展，
            // 否则会把外侧空白补回来，与 betterWMF「按实体范围裁剪」行为一致的语义在此。
            // 退化内容给最小跨度；等比缩放两轴，保持内容自身宽高比。
            let (width, height) = enforce_min_extent(width, height, 0.1);
            // 报告尺寸与实际 viewBox 尺寸一致，均紧贴内容+边距。
            return (
                View {
                    min_x: b.min_x,
                    min_y: b.min_y,
                    width,
                    height,
                },
                true,
                (width, height),
            );
        }
    }
    let dims = (page.width(), page.height());
    (
        View {
            min_x: page.min_x,
            min_y: page.min_y,
            width: page.width(),
            height: page.height(),
        },
        false,
        dims,
    )
}

/// 线条和文字（墨迹）的颜色处理：白线转黑、黑白模式下全部变黑。
fn map_ink_color(color: Rgb, options: &ConvertOptions) -> Rgb {
    let mapped = match options.color_mode {
        ColorMode::Preserve => color,
        ColorMode::WhiteToBlack => {
            if color.is_near_white() {
                Rgb::BLACK
            } else {
                color
            }
        }
        ColorMode::Monochrome => Rgb::BLACK,
    };
    // 「将白线修改为黑色」是独立于颜色模式的兼容开关（默认开启，与既有行为与测试一致）；
    // GUI 在切换为「保持原色」时会同步将 white_line_to_black 置为 false。
    if options.white_line_to_black && color.is_near_white() {
        Rgb::BLACK
    } else {
        mapped
    }
}

/// 填充颜色的额外处理层：全部转黑，或按 ACI 映射表逐色替换。
fn apply_fill_mode(color: Rgb, options: &ConvertOptions) -> Rgb {
    match options.fill_color_mode {
        FillColorMode::Keep => color,
        FillColorMode::AllBlack => Rgb::BLACK,
        FillColorMode::Advanced => options
            .aci_table
            .get(rgb_to_aci(color))
            .map(|entry| entry.fill_color)
            .unwrap_or(color),
    }
}

/// 路径是否退化（没有任何实际绘制，或所有点重合）。用于「删除不需要的线」。
fn is_degenerate(path: &Path) -> bool {
    match path.bounds {
        None => true,
        Some(b) => b.width().abs() < 1e-6 && b.height().abs() < 1e-6,
    }
}

/// 区域填充的颜色处理：白色转黑模式保留填充原色，避免把白色背景块涂黑；
/// 黑白模式下把非白色填充变为黑色，白色/近白色填充仍然留白。
fn map_fill_color(color: Rgb, options: &ConvertOptions, ink: bool) -> Rgb {
    match options.color_mode {
        ColorMode::Preserve => color,
        ColorMode::WhiteToBlack => {
            if ink {
                map_ink_color(color, options)
            } else {
                color
            }
        }
        ColorMode::Monochrome => {
            if ink || !color.is_near_white() {
                Rgb::BLACK
            } else {
                Rgb::WHITE
            }
        }
    }
}

fn clamp_opacity(opacity: f32) -> f32 {
    if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

/// 最多保留 3 位小数，并去掉多余的 0；避免输出 `-0`。
fn fmt_num(value: f64) -> String {
    if !value.is_finite() {
        return "0".into();
    }
    let rounded = (value * 1000.0).round() / 1000.0;
    if rounded == 0.0 {
        return "0".into();
    }
    let mut text = format!("{rounded:.3}");
    if text.contains('.') {
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
    }
    text
}

fn fmt_opacity(value: f32) -> String {
    let rounded = (value * 1000.0).round() / 1000.0;
    let mut text = format!("{rounded:.3}");
    if text.contains('.') {
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
    }
    text
}

fn escape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && c != '\n' && c != '\r' && c != '\t' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn format_path(path: &Path) -> String {
    let mut d = String::with_capacity(path.cmds.len() * 14);
    for cmd in &path.cmds {
        if !d.is_empty() {
            d.push(' ');
        }
        match *cmd {
            PathCmd::MoveTo(x, y) => {
                let _ = write!(d, "M{} {}", fmt_num(x), fmt_num(y));
            }
            PathCmd::LineTo(x, y) => {
                let _ = write!(d, "L{} {}", fmt_num(x), fmt_num(y));
            }
            PathCmd::QuadTo(cx, cy, x, y) => {
                let _ = write!(
                    d,
                    "Q{} {} {} {}",
                    fmt_num(cx),
                    fmt_num(cy),
                    fmt_num(x),
                    fmt_num(y)
                );
            }
            PathCmd::CubicTo(c1x, c1y, c2x, c2y, x, y) => {
                let _ = write!(
                    d,
                    "C{} {} {} {} {} {}",
                    fmt_num(c1x),
                    fmt_num(c1y),
                    fmt_num(c2x),
                    fmt_num(c2y),
                    fmt_num(x),
                    fmt_num(y)
                );
            }
            PathCmd::Close => d.push('Z'),
        }
    }
    d
}

struct Stroke {
    color: Rgb,
    opacity: f32,
    width: f64,
    dash: Vec<f64>,
    linecap: &'static str,
    linejoin: &'static str,
    miter_limit: f64,
}

/// 把英寸换算为毫米，并限制在合理范围内。
fn inch_to_mm(inch: f64) -> f64 {
    let inch = if inch.is_finite() {
        inch.clamp(0.001, 10.0)
    } else {
        0.01
    };
    (inch * 25.4).max(0.0254)
}

fn resolve_stroke(stroke: &StrokeStyle, options: &ConvertOptions) -> Option<Stroke> {
    let scale = if options.line_scale.is_finite() {
        options.line_scale.clamp(0.05, 20.0)
    } else {
        1.0
    };
    let min_width = if options.min_line_width_mm.is_finite() {
        options.min_line_width_mm.clamp(0.0, 5.0)
    } else {
        0.0
    };
    let base = if stroke.width_mm.is_finite() {
        stroke.width_mm.max(0.0)
    } else {
        0.0
    };

    // 各线宽模式下的实际线宽（毫米）。Multiplier 分支与改动前逐字一致，保证默认输出不变。
    let width = match options.line_width_mode {
        LineWidthMode::Multiplier => {
            let mut width = base * scale;
            if width <= 1e-6 {
                // 0 宽度的“细线”在 SVG 中会消失，按一个设备像素的观感给出保底宽度。
                width = 0.1 * scale.max(0.2);
            }
            if min_width > 0.0 && width < min_width {
                width = min_width;
            }
            width
        }
        LineWidthMode::KeepThin => {
            if base <= 1e-6 {
                0.1
            } else {
                base
            }
        }
        LineWidthMode::FixedInch => inch_to_mm(options.fixed_width_inch),
        LineWidthMode::Advanced => options
            .aci_table
            .get(rgb_to_aci(stroke.color))
            .map(|entry| inch_to_mm(entry.width_inch))
            .unwrap_or_else(|| inch_to_mm(0.01)),
    };
    if !width.is_finite() || width <= 0.0 {
        return None;
    }
    // 线宽变化后，虚线也随之等比放大，保持虚线的观感比例。
    let dash_ratio = if base > 1e-6 {
        width / base
    } else {
        scale.max(0.2)
    };
    let dash: Vec<f64> = if stroke.dash_mm.len() >= 2 {
        stroke
            .dash_mm
            .iter()
            .map(|v| (v * dash_ratio).max(0.0))
            .filter(|v| v.is_finite())
            .collect()
    } else {
        Vec::new()
    };
    let dash = if dash.len() >= 2 && dash.iter().any(|v| *v > 1e-4) {
        dash
    } else {
        Vec::new()
    };

    // 高级模式下线颜色也取自 ACI 映射表；其余模式沿用原有颜色处理。
    let color = if options.line_width_mode == LineWidthMode::Advanced {
        options
            .aci_table
            .get(rgb_to_aci(stroke.color))
            .map(|entry| entry.line_color)
            .unwrap_or_else(|| map_ink_color(stroke.color, options))
    } else {
        map_ink_color(stroke.color, options)
    };
    Some(Stroke {
        color,
        opacity: clamp_opacity(stroke.opacity()),
        width,
        dash,
        linecap: stroke.linecap.svg_name(),
        linejoin: stroke.linejoin.svg_name(),
        miter_limit: if stroke.miter_limit.is_finite() {
            stroke.miter_limit.clamp(1.0, 100.0)
        } else {
            10.0
        },
    })
}

impl StrokeStyle {
    /// 中间场景目前把描边不透明度固定为 1；保留方法以便以后扩展。
    fn opacity(&self) -> f32 {
        1.0
    }
}

fn write_shape(out: &mut String, shape: &Shape, options: &ConvertOptions) {
    if shape.path.is_empty() {
        return;
    }
    let d = format_path(&shape.path);
    if d.is_empty() {
        return;
    }
    out.push_str("<path d=\"");
    out.push_str(&d);
    out.push('"');

    let fill = shape.fill.map(|p| {
        let mapped = map_fill_color(p.color, options, p.ink);
        // 文字轮廓属于「墨迹」填充，颜色应与线条同等处理；「填充颜色」选项
        // （全部改黑 / ACI 映射）只针对区域填充。否则开启这些选项时文字也会被
        // 改黑或重新映射，甚至与背景同色而看不见。
        let color = if p.ink {
            mapped
        } else {
            apply_fill_mode(mapped, options)
        };
        (color, clamp_opacity(p.opacity))
    });
    match fill {
        Some((color, opacity)) if opacity > 0.0 => {
            let _ = write!(out, " fill=\"{}\"", color.hex());
            if opacity < 0.999 {
                let _ = write!(out, " fill-opacity=\"{}\"", fmt_opacity(opacity));
            }
            if shape.fill_rule == FillRule::EvenOdd {
                out.push_str(" fill-rule=\"evenodd\"");
            }
        }
        _ => out.push_str(" fill=\"none\""),
    }

    if let Some(stroke) = shape
        .stroke
        .as_ref()
        .and_then(|s| resolve_stroke(s, options))
    {
        let _ = write!(
            out,
            " stroke=\"{}\" stroke-width=\"{}\" stroke-linecap=\"{}\" stroke-linejoin=\"{}\"",
            stroke.color.hex(),
            fmt_num(stroke.width),
            stroke.linecap,
            stroke.linejoin
        );
        if stroke.opacity < 0.999 {
            let _ = write!(out, " stroke-opacity=\"{}\"", fmt_opacity(stroke.opacity));
        }
        if stroke.linejoin == "miter" && (stroke.miter_limit - 4.0).abs() > 1e-6 {
            let _ = write!(
                out,
                " stroke-miterlimit=\"{}\"",
                fmt_num(stroke.miter_limit)
            );
        }
        if !stroke.dash.is_empty() {
            out.push_str(" stroke-dasharray=\"");
            for (i, value) in stroke.dash.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                out.push_str(&fmt_num(*value));
            }
            out.push('"');
        }
    }
    out.push_str("/>\n");
}

fn write_text(out: &mut String, text: &TextItem, options: &ConvertOptions) {
    let m = text.transform;
    let fill = map_ink_color(text.fill, options);
    let _ = write!(
        out,
        "<text transform=\"matrix({} {} {} {} {} {})\" font-family=\"{}\" font-size=\"{}\" fill=\"{}\"",
        fmt_num(m.a),
        fmt_num(m.b),
        fmt_num(m.c),
        fmt_num(m.d),
        fmt_num(m.e),
        fmt_num(m.f),
        escape_xml(&super::text::css_font_family(&text.font_family)),
        fmt_num(text.font_size),
        fill.hex()
    );
    if text.bold {
        out.push_str(" font-weight=\"bold\"");
    }
    if text.italic {
        out.push_str(" font-style=\"italic\"");
    }
    out.push('>');
    out.push_str(&escape_xml(&text.text));
    out.push_str("</text>\n");
}

fn write_image(out: &mut String, image: &super::ImageItem) {
    let b64 = base64::engine::general_purpose::STANDARD.encode(&image.png);
    let _ = write!(
        out,
        "<image x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" preserveAspectRatio=\"none\"",
        fmt_num(image.x),
        fmt_num(image.y),
        fmt_num(image.width),
        fmt_num(image.height)
    );
    let opacity = clamp_opacity(image.opacity);
    if opacity < 0.999 {
        let _ = write!(out, " opacity=\"{}\"", fmt_opacity(opacity));
    }
    let _ = write!(
        out,
        " xlink:href=\"data:image/png;base64,{b64}\" href=\"data:image/png;base64,{b64}\"/>\n"
    );
}

/// 收集本次输出用到的裁剪矩形，相同矩形复用同一个 `<clipPath>`。
struct ClipDefs {
    bounds: Vec<Bounds>,
}

impl ClipDefs {
    fn new() -> Self {
        Self { bounds: Vec::new() }
    }

    fn id_for(&mut self, clip: Bounds) -> String {
        const EPS: f64 = 1e-6;
        for (index, existing) in self.bounds.iter().enumerate() {
            if (existing.min_x - clip.min_x).abs() < EPS
                && (existing.min_y - clip.min_y).abs() < EPS
                && (existing.max_x - clip.max_x).abs() < EPS
                && (existing.max_y - clip.max_y).abs() < EPS
            {
                return format!("clip{index}");
            }
        }
        let index = self.bounds.len();
        self.bounds.push(clip);
        format!("clip{index}")
    }

    fn is_empty(&self) -> bool {
        self.bounds.is_empty()
    }

    /// 生成 `<defs>` 内容；无裁剪时返回空字符串，保证普通输出不变。
    fn render_defs(&self) -> String {
        if self.bounds.is_empty() {
            return String::new();
        }
        let mut defs = String::from("<defs>\n");
        for (index, b) in self.bounds.iter().enumerate() {
            let _ = writeln!(
                defs,
                "<clipPath id=\"clip{index}\" clipPathUnits=\"userSpaceOnUse\"><rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"/></clipPath>",
                fmt_num(b.min_x),
                fmt_num(b.min_y),
                fmt_num(b.width()),
                fmt_num(b.height())
            );
        }
        defs.push_str("</defs>\n");
        defs
    }
}

/// 如果图元带有裁剪区域，用 `<g clip-path="url(#...)">` 包裹其输出。
/// 裁剪区为空（图形完全在裁剪区外）时不输出；裁剪区覆盖整个图元时省略裁剪以保持输出干净。
fn write_with_clip(
    out: &mut String,
    clip: Option<Bounds>,
    item_bounds: Option<Bounds>,
    defs: &mut ClipDefs,
    write: impl FnOnce(&mut String),
) -> bool {
    let Some(clip) = clip else {
        write(out);
        return true;
    };
    if clip.is_empty() {
        return false;
    }
    if let Some(bounds) = item_bounds {
        if clip.contains_bounds(bounds) {
            write(out);
            return true;
        }
    }
    let id = defs.id_for(clip);
    let _ = writeln!(out, "<g clip-path=\"url(#{id})\">");
    write(out);
    out.push_str("</g>\n");
    true
}

/// 把中间场景按选项渲染为 SVG 文本。
pub fn render_svg(drawing: &Drawing, options: &ConvertOptions) -> SvgOutput {
    let (base_view, trimmed, report_dims) = compute_view(drawing, options);
    let (view, report_dims) =
        if options.rotation_deg.is_finite() && options.rotation_deg.abs() > 1e-6 {
            let rotated = rotate_view(base_view, options.rotation_deg);
            let dims = (rotated.width, rotated.height);
            (rotated, dims)
        } else {
            (base_view, report_dims)
        };
    let raw_scale = match options.image_size_mode {
        ImageSizeMode::DontChange => options.output_scale,
        ImageSizeMode::ScalePercent(percent) => {
            if percent.is_finite() {
                percent / 100.0
            } else {
                1.0
            }
        }
        ImageSizeMode::TargetWidthInch(inch) => {
            let target = inch_to_mm(inch);
            if view.width > 1e-6 {
                target / view.width
            } else {
                1.0
            }
        }
        ImageSizeMode::TargetHeightInch(inch) => {
            let target = inch_to_mm(inch);
            if view.height > 1e-6 {
                target / view.height
            } else {
                1.0
            }
        }
        ImageSizeMode::Ratio {
            wmf_inch,
            drawing_units,
        } => {
            if wmf_inch.is_finite() && wmf_inch.abs() > 1e-9 && drawing_units.is_finite() {
                drawing_units / wmf_inch
            } else {
                1.0
            }
        }
    };
    // 所有尺寸模式都只算出一个等比 scale：width/height 必须等于 viewBox 宽高同乘
    // 该系数，保证 `<svg>` 的 width/height 比例与 viewBox 比例严格一致，图形不被拉伸。
    let scale = if raw_scale.is_finite() {
        raw_scale.clamp(0.01, 100.0)
    } else {
        1.0
    };
    let width_mm = view.width * scale;
    let height_mm = view.height * scale;

    let mut body = String::new();
    if options.background == BackgroundMode::White {
        let _ = writeln!(
            body,
            "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#ffffff\"/>",
            fmt_num(view.min_x),
            fmt_num(view.min_y),
            fmt_num(view.width),
            fmt_num(view.height)
        );
    }

    let mut content = String::new();
    let mut clip_defs = ClipDefs::new();
    let mut shape_count = 0usize;
    let mut text_count = 0usize;
    let mut image_count = 0usize;
    let warnings = Vec::new();
    for item in &drawing.items {
        match item {
            Item::Shape(shape) => {
                if !shape.path.is_empty() {
                    // 「删除不需要的线」：跳过没有填充的退化路径（点或零长度线）。
                    let useless = options.remove_unneeded_lines
                        && is_degenerate(&shape.path)
                        && shape
                            .fill
                            .map(|p| clamp_opacity(p.opacity) <= 0.0)
                            .unwrap_or(true);
                    if !useless
                        && write_with_clip(
                            &mut content,
                            shape.clip,
                            shape.bounds(),
                            &mut clip_defs,
                            |out| {
                                write_shape(out, shape, options);
                            },
                        )
                    {
                        shape_count += 1;
                    }
                }
            }
            Item::Text(text) => {
                if write_with_clip(
                    &mut content,
                    text.clip,
                    Some(text.bounds),
                    &mut clip_defs,
                    |out| {
                        write_text(out, text, options);
                    },
                ) {
                    text_count += 1;
                }
            }
            Item::Image(image) => {
                if write_with_clip(
                    &mut content,
                    image.clip,
                    Some(image.bounds()),
                    &mut clip_defs,
                    |out| {
                        write_image(out, image);
                    },
                ) {
                    image_count += 1;
                }
            }
        }
    }
    // 裁剪定义放在背景之后、内容之前；无裁剪时不插入 <defs>，与原有输出完全一致。
    if !clip_defs.is_empty() {
        body.push_str(&clip_defs.render_defs());
    }
    if options.rotation_deg.is_finite() && options.rotation_deg.abs() > 1e-6 {
        // 绕裁剪区域的中心旋转整个图形；白色背景矩形不参与旋转。
        let cx = view.min_x + view.width / 2.0;
        let cy = view.min_y + view.height / 2.0;
        let _ = writeln!(
            body,
            "<g transform=\"rotate({} {} {})\">",
            fmt_num(options.rotation_deg),
            fmt_num(cx),
            fmt_num(cy)
        );
        body.push_str(&content);
        body.push_str("</g>\n");
    } else {
        body.push_str(&content);
    }

    let mut svg = String::with_capacity(body.len() + 512);
    svg.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let _ = writeln!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"{}mm\" height=\"{}mm\" viewBox=\"{} {} {} {}\">",
        fmt_num(width_mm),
        fmt_num(height_mm),
        fmt_num(view.min_x),
        fmt_num(view.min_y),
        fmt_num(view.width),
        fmt_num(view.height)
    );
    svg.push_str(&body);
    svg.push_str("</svg>\n");

    SvgOutput {
        svg,
        width_mm,
        height_mm,
        view_width_mm: report_dims.0,
        view_height_mm: report_dims.1,
        trimmed,
        shape_count,
        text_count,
        image_count,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::converter::{AciTable, LineCap, LineJoin, SourceKind, aci_rgb, rgb_to_aci};

    /// 一条从 (0,0) 到 (10,10) 的描边，页面 20×20 mm。
    fn stroke_drawing(color: Rgb) -> Drawing {
        let mut path = Path::new();
        path.move_to(0.0, 0.0);
        path.line_to(10.0, 10.0);
        Drawing {
            source: SourceKind::Emf,
            page_width_mm: 20.0,
            page_height_mm: 20.0,
            items: vec![Item::Shape(Shape {
                path,
                fill: None,
                stroke: Some(StrokeStyle {
                    color,
                    width_mm: 0.1,
                    dash_mm: Vec::new(),
                    linecap: LineCap::Butt,
                    linejoin: LineJoin::Miter,
                    miter_limit: 4.0,
                }),
                fill_rule: FillRule::NonZero,
                clip: None,
            })],
            stats: Default::default(),
            warnings: Vec::new(),
            fallback_texts: 0,
        }
    }

    #[test]
    fn formats_numbers_without_trailing_zero() {
        assert_eq!(fmt_num(-0.0001), "0");
        assert_eq!(fmt_num(1.5), "1.5");
        assert_eq!(fmt_num(114.425), "114.425");
        assert_eq!(fmt_num(100.0), "100");
    }

    #[test]
    fn escapes_xml_text() {
        assert_eq!(escape_xml("a<b>&\"'"), "a&lt;b&gt;&amp;&quot;&apos;");
    }

    #[test]
    fn fixed_line_width_is_converted_from_inches() {
        let options = ConvertOptions {
            trim: false,
            line_width_mode: LineWidthMode::FixedInch,
            fixed_width_inch: 0.01,
            ..Default::default()
        };
        let output = render_svg(&stroke_drawing(Rgb::BLACK), &options);
        // 0.01 英寸 = 0.254 毫米，viewBox 单位即毫米。
        assert!(
            output.svg.contains("stroke-width=\"0.254\""),
            "SVG: {}",
            output.svg
        );
    }

    #[test]
    fn white_line_can_be_kept_or_changed_to_black() {
        let drawing = stroke_drawing(Rgb::WHITE);
        let to_black = render_svg(
            &drawing,
            &ConvertOptions {
                white_line_to_black: true,
                ..Default::default()
            },
        );
        assert!(
            to_black.svg.contains("stroke=\"#000000\""),
            "SVG: {}",
            to_black.svg
        );

        let kept = render_svg(
            &drawing,
            &ConvertOptions {
                white_line_to_black: false,
                color_mode: ColorMode::Preserve,
                ..Default::default()
            },
        );
        assert!(kept.svg.contains("stroke=\"#ffffff\""), "SVG: {}", kept.svg);
    }

    #[test]
    fn rotation_wraps_content_in_transform_group() {
        let options = ConvertOptions {
            trim: false,
            rotation_deg: 30.0,
            ..Default::default()
        };
        let output = render_svg(&stroke_drawing(Rgb::BLACK), &options);
        assert!(
            output.svg.contains("transform=\"rotate(30 "),
            "SVG: {}",
            output.svg
        );
        assert!(output.svg.contains("</g>"));
    }

    #[test]
    fn rotation_expands_view_for_nonsquare_page() {
        let mut drawing = stroke_drawing(Rgb::BLACK);
        drawing.page_width_mm = 40.0; // 未裁剪时为 40×20 mm
        let output = render_svg(
            &drawing,
            &ConvertOptions {
                trim: false,
                rotation_deg: 90.0,
                ..Default::default()
            },
        );
        assert!(
            (output.view_width_mm - 20.0).abs() < 1e-6,
            "实际 {} mm",
            output.view_width_mm
        );
        assert!(
            (output.view_height_mm - 40.0).abs() < 1e-6,
            "实际 {} mm",
            output.view_height_mm
        );
        assert!(output.svg.contains("transform=\"rotate(90 "));
    }

    #[test]
    fn image_size_modes_adjust_output_dimensions() {
        let drawing = stroke_drawing(Rgb::BLACK); // 未裁剪时为 20×20 mm
        let cases: [(ImageSizeMode, f64); 4] = [
            (ImageSizeMode::DontChange, 20.0),
            (ImageSizeMode::ScalePercent(50.0), 10.0),
            (ImageSizeMode::TargetWidthInch(1.0), 25.4),
            (
                ImageSizeMode::Ratio {
                    wmf_inch: 1.0,
                    drawing_units: 2.0,
                },
                40.0,
            ),
        ];
        for (mode, expected) in cases {
            let output = render_svg(
                &drawing,
                &ConvertOptions {
                    trim: false,
                    image_size_mode: mode,
                    ..Default::default()
                },
            );
            assert!(
                (output.width_mm - expected).abs() < 1e-6,
                "期望 {expected} mm，实际 {} mm",
                output.width_mm
            );
        }
    }

    #[test]
    fn fill_color_modes_apply_to_area_fills() {
        let mut drawing = stroke_drawing(Rgb::BLACK);
        if let Item::Shape(shape) = &mut drawing.items[0] {
            shape.fill = Some(crate::converter::Paint::solid(Rgb::WHITE));
        }
        let all_black = render_svg(
            &drawing,
            &ConvertOptions {
                trim: false,
                fill_color_mode: FillColorMode::AllBlack,
                ..Default::default()
            },
        );
        assert!(
            all_black.svg.contains("fill=\"#000000\""),
            "SVG: {}",
            all_black.svg
        );
        let kept = render_svg(
            &drawing,
            &ConvertOptions {
                trim: false,
                ..Default::default()
            },
        );
        assert!(kept.svg.contains("fill=\"#ffffff\""), "SVG: {}", kept.svg);
    }

    #[test]
    fn aci_palette_and_reverse_mapping_are_consistent() {
        assert_eq!(aci_rgb(1), Rgb::new(255, 0, 0));
        assert_eq!(aci_rgb(10), Rgb::new(255, 0, 0), "颜色 10 等于颜色 1");
        assert_eq!(aci_rgb(2), Rgb::new(255, 255, 0));
        assert_eq!(rgb_to_aci(Rgb::new(255, 0, 0)), 1);
        assert_eq!(rgb_to_aci(Rgb::new(0, 255, 0)), 3);
        let mut table = AciTable::default();
        assert_eq!(table.entries.len(), 255);
        table.get_mut(1).unwrap().fill_color = Rgb::BLACK;
        assert_eq!(table.get(1).unwrap().fill_color, Rgb::BLACK);
        table.reset();
        assert_eq!(table.get(1).unwrap().fill_color, aci_rgb(1));
    }

    #[test]
    fn default_options_keep_original_rendering() {
        let output = render_svg(&stroke_drawing(Rgb::BLACK), &ConvertOptions::default());
        assert!(!output.svg.contains("<g "), "默认不应插入旋转组");
        assert!(
            output.svg.contains("stroke-width=\"0.1\""),
            "默认线宽应保持原值"
        );
        assert!(output.svg.contains("stroke=\"#000000\""));
        assert!(
            (output.width_mm - 12.1).abs() < 1e-6,
            "默认裁剪后宽度应为 12.1 mm"
        );
    }

    #[test]
    fn fill_color_mode_does_not_recolor_text_ink() {
        let mut drawing = stroke_drawing(Rgb::BLACK);
        let options = ConvertOptions {
            trim: false,
            fill_color_mode: FillColorMode::AllBlack,
            ..Default::default()
        };
        // 文字轮廓是「墨迹」填充：颜色按线条处理，不受填充色模式影响。
        if let Item::Shape(shape) = &mut drawing.items[0] {
            shape.fill = Some(crate::converter::Paint::ink(Rgb::new(0, 0, 255)));
        }
        let out = render_svg(&drawing, &options);
        assert!(
            out.svg.contains("fill=\"#0000ff\""),
            "文字墨迹颜色应保留：{}",
            out.svg
        );

        // 普通区域填充仍按选项改黑。
        if let Item::Shape(shape) = &mut drawing.items[0] {
            shape.fill = Some(crate::converter::Paint::solid(Rgb::WHITE));
        }
        let out = render_svg(&drawing, &options);
        assert!(
            out.svg.contains("fill=\"#000000\""),
            "区域填充应改为黑色：{}",
            out.svg
        );
    }

    #[test]
    fn fallback_text_has_font_family_size_and_color() {
        use crate::converter::Matrix;
        let drawing = Drawing {
            source: SourceKind::Emf,
            page_width_mm: 40.0,
            page_height_mm: 20.0,
            items: vec![Item::Text(TextItem {
                text: "中文测试".into(),
                transform: Matrix::translate(5.0, 15.0),
                font_size: 12.0,
                font_family: "宋体".into(),
                bold: true,
                italic: false,
                fill: Rgb::new(255, 0, 0),
                bounds: Bounds::new(5.0, 3.0, 40.0, 15.0),
                clip: None,
            })],
            stats: Default::default(),
            warnings: Vec::new(),
            fallback_texts: 1,
        };
        // 颜色模式保留原色，确认 <text> 自带字体族、字号与颜色。
        let options = ConvertOptions {
            trim: false,
            color_mode: ColorMode::Preserve,
            ..Default::default()
        };
        let output = render_svg(&drawing, &options);
        assert!(
            output
                .svg
                .contains("font-family=\"Microsoft YaHei, DengXian, SimHei, sans-serif\""),
            "SVG: {}",
            output.svg
        );
        assert!(
            output.svg.contains("font-size=\"12\""),
            "SVG: {}",
            output.svg
        );
        assert!(
            output.svg.contains("fill=\"#ff0000\""),
            "SVG: {}",
            output.svg
        );
        assert!(
            output.svg.contains("font-weight=\"bold\""),
            "SVG: {}",
            output.svg
        );
        assert!(
            output.svg.contains("matrix(1 0 0 1 5 15)"),
            "SVG: {}",
            output.svg
        );
        assert_eq!(output.text_count, 1);
    }

    #[test]
    fn fallback_text_white_ink_becomes_black_by_default() {
        use crate::converter::Matrix;
        let drawing = Drawing {
            source: SourceKind::Emf,
            page_width_mm: 40.0,
            page_height_mm: 20.0,
            items: vec![Item::Text(TextItem {
                text: "白字".into(),
                transform: Matrix::IDENTITY,
                font_size: 12.0,
                font_family: "Arial".into(),
                bold: false,
                italic: false,
                fill: Rgb::WHITE,
                bounds: Bounds::new(0.0, 0.0, 24.0, 12.0),
                clip: None,
            })],
            stats: Default::default(),
            warnings: Vec::new(),
            fallback_texts: 1,
        };
        // 默认「白色转黑」下，白色文字在白底上不能保持白色。
        let output = render_svg(
            &drawing,
            &ConvertOptions {
                trim: false,
                ..Default::default()
            },
        );
        assert!(
            output.svg.contains("fill=\"#000000\""),
            "SVG: {}",
            output.svg
        );
    }

    // ---- 宽高比保持 ----

    /// 120 × 80 mm（3:2）页面，内容矩形正好铺满页面。
    fn aspect_drawing() -> Drawing {
        let mut path = Path::new();
        path.move_to(0.0, 0.0);
        path.line_to(120.0, 0.0);
        path.line_to(120.0, 80.0);
        path.line_to(0.0, 80.0);
        path.close();
        Drawing {
            source: SourceKind::Emf,
            page_width_mm: 120.0,
            page_height_mm: 80.0,
            items: vec![Item::Shape(Shape {
                path,
                fill: Some(crate::converter::Paint::solid(Rgb::BLACK)),
                stroke: None,
                fill_rule: FillRule::NonZero,
                clip: None,
            })],
            stats: Default::default(),
            warnings: Vec::new(),
            fallback_texts: 0,
        }
    }

    /// 从生成的 `<svg>` 文本中读出 width/height（mm）与 viewBox 宽高。
    fn svg_dims(svg: &str) -> (f64, f64, f64, f64) {
        let tag = svg
            .lines()
            .find(|line| line.trim_start().starts_with("<svg "))
            .expect("应生成 <svg> 根元素");
        let attr = |name: &str| -> String {
            let needle = format!("{name}=\"");
            let rest = tag
                .split_once(&needle)
                .unwrap_or_else(|| panic!("缺少 {name} 属性：{tag}"))
                .1;
            rest.split_once('"').unwrap().0.to_string()
        };
        let width = attr("width").trim_end_matches("mm").parse::<f64>().unwrap();
        let height = attr("height")
            .trim_end_matches("mm")
            .parse::<f64>()
            .unwrap();
        let nums: Vec<f64> = attr("viewBox")
            .split_whitespace()
            .map(|s| s.parse::<f64>().unwrap())
            .collect();
        assert_eq!(nums.len(), 4, "viewBox 应有 4 个数字");
        (width, height, nums[2], nums[3])
    }

    /// 核心不变量：物理宽高比必须等于 viewBox 宽高比（fmt_num 保留 3 位小数，留 0.1% 容差）。
    fn assert_aspect_consistent(output: &SvgOutput) {
        let (width, height, view_width, view_height) = svg_dims(&output.svg);
        let physical = width / height;
        let view = view_width / view_height;
        assert!(
            (physical - view).abs() <= view * 1e-3,
            "SVG 宽高比 {physical} 与 viewBox 宽高比 {view} 不一致：{}",
            output.svg
        );
    }

    #[test]
    fn svg_width_height_match_viewbox_without_trim() {
        let drawing = aspect_drawing();
        let output = render_svg(
            &drawing,
            &ConvertOptions {
                trim: false,
                ..Default::default()
            },
        );
        let (width, height, view_width, view_height) = svg_dims(&output.svg);
        assert!(
            (width / height - 1.5).abs() < 1e-6,
            "输出应保持 3:2，实际 {width}×{height}"
        );
        assert!((view_width / view_height - 1.5).abs() < 1e-6);
        assert!((width - 120.0).abs() < 1e-6 && (height - 80.0).abs() < 1e-6);
        assert_aspect_consistent(&output);
    }

    #[test]
    fn svg_physical_ratio_follows_page_frame_ratio() {
        // 用户案例：CAD 页面 548.07 × 231.93 mm（比例 ≈2.3636）。
        // 内容铺满页面且按实体范围裁剪（无边距）时，输出比例必须仍等于页面比例。
        let mut path = Path::new();
        path.move_to(0.0, 0.0);
        path.line_to(548.07, 0.0);
        path.line_to(548.07, 231.93);
        path.line_to(0.0, 231.93);
        path.close();
        let drawing = Drawing {
            source: SourceKind::Emf,
            page_width_mm: 548.07,
            page_height_mm: 231.93,
            items: vec![Item::Shape(Shape {
                path,
                fill: Some(crate::converter::Paint::solid(Rgb::BLACK)),
                stroke: None,
                fill_rule: FillRule::NonZero,
                clip: None,
            })],
            stats: Default::default(),
            warnings: Vec::new(),
            fallback_texts: 0,
        };
        let output = render_svg(
            &drawing,
            &ConvertOptions {
                trim: true,
                margin_mm: 0.0,
                ..Default::default()
            },
        );
        assert!(
            (output.width_mm / output.height_mm - 548.07 / 231.93).abs() < 1e-6,
            "输出比例应等于页面比例，实际 {}×{}",
            output.width_mm,
            output.height_mm
        );
        assert_aspect_consistent(&output);
    }

    #[test]
    fn trim_keeps_viewbox_and_physical_size_in_sync() {
        let drawing = aspect_drawing();
        // 无边距裁剪：viewBox 仍为 120×80，比例保持 3:2。
        let no_margin = render_svg(
            &drawing,
            &ConvertOptions {
                trim: true,
                margin_mm: 0.0,
                ..Default::default()
            },
        );
        assert!(no_margin.trimmed);
        assert!((no_margin.view_width_mm / no_margin.view_height_mm - 1.5).abs() < 1e-6);
        assert_aspect_consistent(&no_margin);

        // 有边距裁剪：内容范围 120×80，加 2 mm 边距后紧贴为 124×84（比例 ≈1.476），
        // 不再按页面 3:2 扩展补回空白。
        let with_margin = render_svg(
            &drawing,
            &ConvertOptions {
                trim: true,
                margin_mm: 2.0,
                ..Default::default()
            },
        );
        let (mw, mh, mvw, mvh) = svg_dims(&with_margin.svg);
        assert!((mvw - 124.0).abs() < 1e-3 && (mvh - 84.0).abs() < 1e-3);
        assert!((mvw / mvh - 124.0 / 84.0).abs() < 1e-3);
        assert!((mw / mh - 124.0 / 84.0).abs() < 1e-3);
        assert!((with_margin.width_mm / with_margin.height_mm - 124.0 / 84.0).abs() < 1e-6);
        // 元数据报告尺寸与实际裁剪内容区一致。
        assert!((with_margin.view_width_mm - 124.0).abs() < 1e-6);
        assert!((with_margin.view_height_mm - 84.0).abs() < 1e-6);
        assert_aspect_consistent(&with_margin);
    }

    #[test]
    fn trim_fits_content_bounds_without_page_aspect_expansion() {
        // 内容 100×50（2:1），页面 548.07×231.93（≈2.3636）：裁剪应紧贴内容 100×50，
        // 不得按页面比例扩展补回外侧空白。
        let mut path = Path::new();
        path.move_to(10.0, 20.0);
        path.line_to(110.0, 20.0);
        path.line_to(110.0, 70.0);
        path.line_to(10.0, 70.0);
        path.close();
        let drawing = Drawing {
            source: SourceKind::Emf,
            page_width_mm: 548.07,
            page_height_mm: 231.93,
            items: vec![Item::Shape(Shape {
                path,
                fill: Some(crate::converter::Paint::solid(Rgb::BLACK)),
                stroke: None,
                fill_rule: FillRule::NonZero,
                clip: None,
            })],
            stats: Default::default(),
            warnings: Vec::new(),
            fallback_texts: 0,
        };
        let output = render_svg(
            &drawing,
            &ConvertOptions {
                trim: true,
                margin_mm: 0.0,
                ..Default::default()
            },
        );
        assert!(output.trimmed);
        assert!(
            (output.width_mm - 100.0).abs() < 1e-6,
            "实际宽度 {} mm",
            output.width_mm
        );
        assert!(
            (output.height_mm - 50.0).abs() < 1e-6,
            "实际高度 {} mm",
            output.height_mm
        );
        assert!((output.width_mm / output.height_mm - 2.0).abs() < 1e-6);
        assert!((output.view_width_mm - 100.0).abs() < 1e-6);
        assert!((output.view_height_mm - 50.0).abs() < 1e-6);
        // viewBox 紧贴内容：min_x/min_y 为内容左上，宽高等于内容尺寸。
        let tag = output
            .svg
            .lines()
            .find(|l| l.trim_start().starts_with("<svg "))
            .unwrap();
        let vb = tag
            .split_once("viewBox=\"")
            .unwrap()
            .1
            .split_once('"')
            .unwrap()
            .0;
        let nums: Vec<f64> = vb.split_whitespace().map(|s| s.parse().unwrap()).collect();
        assert_eq!(nums.len(), 4);
        assert!(
            (nums[0] - 10.0).abs() < 1e-3 && (nums[1] - 20.0).abs() < 1e-3,
            "viewBox 起点应紧贴内容：{vb}"
        );
        assert!(
            (nums[2] - 100.0).abs() < 1e-3 && (nums[3] - 50.0).abs() < 1e-3,
            "viewBox 尺寸应紧贴内容：{vb}"
        );
        let (w, h, vw, vh) = svg_dims(&output.svg);
        assert!((w / h - 2.0).abs() < 1e-3 && (vw / vh - 2.0).abs() < 1e-3);
        assert_aspect_consistent(&output);
    }

    #[test]
    fn every_image_size_mode_preserves_aspect_ratio() {
        let drawing = aspect_drawing();
        let modes: Vec<ImageSizeMode> = vec![
            ImageSizeMode::DontChange,
            ImageSizeMode::ScalePercent(50.0),
            ImageSizeMode::TargetWidthInch(3.0),
            ImageSizeMode::TargetHeightInch(2.0),
            ImageSizeMode::Ratio {
                wmf_inch: 1.0,
                drawing_units: 2.0,
            },
        ];
        for mode in modes {
            let output = render_svg(
                &drawing,
                &ConvertOptions {
                    trim: false,
                    image_size_mode: mode,
                    ..Default::default()
                },
            );
            // 任一尺寸模式都只做等比缩放，3:2 不应改变。
            assert!(
                (output.width_mm / output.height_mm - 1.5).abs() < 1e-6,
                "{mode:?} 改变了比例：{}×{}",
                output.width_mm,
                output.height_mm
            );
            assert_aspect_consistent(&output);
        }
    }

    #[test]
    fn rotation_is_rigid_and_keeps_aspect_ratio() {
        let drawing = aspect_drawing();
        let output = render_svg(
            &drawing,
            &ConvertOptions {
                trim: false,
                rotation_deg: 15.0,
                ..Default::default()
            },
        );
        // 旋转只生成 rotate() 刚体变换，不能掺入非等比 scale()。
        assert!(
            output.svg.contains("transform=\"rotate(15 "),
            "SVG: {}",
            output.svg
        );
        assert!(
            !output.svg.contains("scale("),
            "不应出现缩放变换：{}",
            output.svg
        );
        // viewBox 扩展为旋转后外接矩形：w' = W·cos+H·sin，h' = W·sin+H·cos。
        let theta = 15.0_f64.to_radians();
        let expected_w = 120.0 * theta.cos() + 80.0 * theta.sin();
        let expected_h = 120.0 * theta.sin() + 80.0 * theta.cos();
        assert!((output.view_width_mm - expected_w).abs() < 1e-6);
        assert!((output.view_height_mm - expected_h).abs() < 1e-6);
        assert_aspect_consistent(&output);
    }

    #[test]
    fn degenerate_content_keeps_aspect_ratio() {
        // 极细的内容（0.05 × 10 mm）：最小跨度必须等比放大，不能只把短边拉到 0.1。
        let mut path = Path::new();
        path.move_to(0.0, 0.0);
        path.line_to(0.05, 0.0);
        path.line_to(0.05, 10.0);
        path.close();
        let drawing = Drawing {
            source: SourceKind::Emf,
            page_width_mm: 100.0,
            page_height_mm: 100.0,
            items: vec![Item::Shape(Shape {
                path,
                fill: Some(crate::converter::Paint::solid(Rgb::BLACK)),
                stroke: None,
                fill_rule: FillRule::NonZero,
                clip: None,
            })],
            stats: Default::default(),
            warnings: Vec::new(),
            fallback_texts: 0,
        };
        // 内容 0.05×10，比例 0.005；短边不足最小跨度 0.1，等比放大两轴到 0.1×20。
        let output = render_svg(
            &drawing,
            &ConvertOptions {
                trim: true,
                margin_mm: 0.0,
                ..Default::default()
            },
        );
        let (w, h, vw, vh) = svg_dims(&output.svg);
        assert!(
            (vw - 0.1).abs() < 1e-3 && (vh - 20.0).abs() < 1e-3,
            "实际 viewBox {vw}×{vh}"
        );
        assert!(
            (output.view_width_mm - 0.1).abs() < 1e-6
                && (output.view_height_mm - 20.0).abs() < 1e-6
        );
        // 等比放大后仍保持内容原始宽高比 0.05/10 = 0.005。
        assert!((output.width_mm / output.height_mm - 0.005).abs() < 1e-6);
        assert!((w / h - 0.005).abs() < 1e-3);
        assert_aspect_consistent(&output);
    }

    #[test]
    fn trim_small_content_keeps_content_size_not_page_size() {
        // 页面 120×80，内容仅 20×10 居中于 (50,35)-(70,45)：无边距裁剪应输出 20×10，
        // viewBox 紧贴内容左上角，而不是扩展成页面比例的 120×80 框。
        let mut path = Path::new();
        path.move_to(50.0, 35.0);
        path.line_to(70.0, 35.0);
        path.line_to(70.0, 45.0);
        path.line_to(50.0, 45.0);
        path.close();
        let drawing = Drawing {
            source: SourceKind::Emf,
            page_width_mm: 120.0,
            page_height_mm: 80.0,
            items: vec![Item::Shape(Shape {
                path,
                fill: Some(crate::converter::Paint::solid(Rgb::BLACK)),
                stroke: None,
                fill_rule: FillRule::NonZero,
                clip: None,
            })],
            stats: Default::default(),
            warnings: Vec::new(),
            fallback_texts: 0,
        };
        let output = render_svg(
            &drawing,
            &ConvertOptions {
                trim: true,
                margin_mm: 0.0,
                ..Default::default()
            },
        );
        assert!(output.trimmed);
        assert!(
            (output.width_mm - 20.0).abs() < 1e-6,
            "实际宽度 {} mm",
            output.width_mm
        );
        assert!(
            (output.height_mm - 10.0).abs() < 1e-6,
            "实际高度 {} mm",
            output.height_mm
        );
        assert!((output.view_width_mm - 20.0).abs() < 1e-6);
        assert!((output.view_height_mm - 10.0).abs() < 1e-6);
        assert!((output.width_mm / output.height_mm - 2.0).abs() < 1e-6);
        let tag = output
            .svg
            .lines()
            .find(|l| l.trim_start().starts_with("<svg "))
            .unwrap();
        let vb = tag
            .split_once("viewBox=\"")
            .unwrap()
            .1
            .split_once('"')
            .unwrap()
            .0;
        let nums: Vec<f64> = vb.split_whitespace().map(|s| s.parse().unwrap()).collect();
        assert_eq!(nums.len(), 4);
        assert!(
            (nums[0] - 50.0).abs() < 1e-3 && (nums[1] - 35.0).abs() < 1e-3,
            "viewBox 应紧贴内容左上：{vb}"
        );
        assert!(
            (nums[2] - 20.0).abs() < 1e-3 && (nums[3] - 10.0).abs() < 1e-3,
            "viewBox 应等于内容尺寸：{vb}"
        );
        assert_aspect_consistent(&output);
    }
}
