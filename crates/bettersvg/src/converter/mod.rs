//! 与界面无关的 CAD 剪贴板矢量图转换核心。
//!
//! 数据流：
//! `EMF/WMF 字节` → [`emf::parse_emf`] 得到中间场景 [`Drawing`] → [`svg::render_svg`] 生成 SVG 文本。
//! 中间场景把文字转换成了矢量轮廓，因此生成的 SVG 不依赖目标电脑上的字体。

use std::collections::BTreeMap;
use std::fmt;

pub mod emf;
pub mod raster;
pub mod svg;
pub mod text;
pub mod wmf;

/// 转换过程中可能出现的错误。
#[derive(Debug, Clone)]
pub enum ConvertError {
    /// 数据为空。
    Empty,
    /// 不是受支持的图元文件。
    NotMetafile(&'static str),
    /// 图元文件记录被截断或损坏。
    InvalidData(String),
    /// 图元文件合法，但当前不支持转换。
    Unsupported(String),
}

impl fmt::Display for ConvertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConvertError::Empty => write!(f, "没有可转换的图形数据"),
            ConvertError::NotMetafile(what) => write!(f, "不是受支持的图元文件：{what}"),
            ConvertError::InvalidData(msg) => write!(f, "图元文件数据损坏：{msg}"),
            ConvertError::Unsupported(msg) => write!(f, "暂不支持：{msg}"),
        }
    }
}

impl std::error::Error for ConvertError {}

pub type Result<T> = std::result::Result<T, ConvertError>;

/// 输入图元文件的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Emf,
    Wmf,
    /// 剪贴板中只有位图。
    Raster,
}

impl SourceKind {
    pub fn label(self) -> &'static str {
        match self {
            SourceKind::Emf => "EMF",
            SourceKind::Wmf => "WMF",
            SourceKind::Raster => "位图",
        }
    }

    pub fn is_vector(self) -> bool {
        !matches!(self, SourceKind::Raster)
    }
}

/// 背景色模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundMode {
    /// 透明背景，适合放在有色或带底纹的文档中。
    Transparent,
    /// 纯白背景。
    White,
}

/// 颜色处理方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    /// 保留图元文件中的原始颜色。
    Preserve,
    /// 把白色/近白色线条转为黑色，避免白线在白纸上不可见。
    WhiteToBlack,
    /// 线条全部转为黑色（黑白出图风格）。
    Monochrome,
}

impl ColorMode {
    pub const ALL: [ColorMode; 3] = [
        ColorMode::Preserve,
        ColorMode::WhiteToBlack,
        ColorMode::Monochrome,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ColorMode::Preserve => "保留原色",
            ColorMode::WhiteToBlack => "白色转黑",
            ColorMode::Monochrome => "黑白",
        }
    }
}

// ---------------------------------------------------------------------------
// BetterWMF 兼容选项
// ---------------------------------------------------------------------------

/// 线和文本的线宽处理方式（对应 BetterWMF「线和文本」分组）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineWidthMode {
    /// 线宽不变（细线）：保持解析得到的原始线宽。
    KeepThin,
    /// 固定线宽（英寸）：所有线条统一为 `fixed_width_inch`。
    FixedInch,
    /// 倍率模式：使用 `line_scale` 与 `min_line_width_mm`（本项目原有行为）。
    Multiplier,
    /// 高级：按 ACI 颜色映射表逐色指定线宽与线颜色。
    Advanced,
}

/// 填充颜色处理方式（对应 BetterWMF「填充颜色」分组）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillColorMode {
    /// 全部修改为黑色。
    AllBlack,
    /// 颜色不变（本项目原有行为）。
    Keep,
    /// 高级：按 ACI 颜色映射表逐色指定填充色。
    Advanced,
}

/// 推荐图像尺寸模式（对应 BetterWMF「推荐图像尺寸」分组）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ImageSizeMode {
    /// 不修改，沿用输出尺寸倍率（本项目原有行为）。
    DontChange,
    /// 按当前图形大小的比例缩放，数值为百分比。
    ScalePercent(f64),
    /// 指定一个合适的宽度，单位英寸。
    TargetWidthInch(f64),
    /// 指定一个合适的高度，单位英寸。
    TargetHeightInch(f64),
    /// 比例：`wmf_inch` 个 WMF 英寸等于 `drawing_units` 个图形单位。
    Ratio { wmf_inch: f64, drawing_units: f64 },
}

/// 单位制（用户设置）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitSystem {
    /// 英制（英寸）。
    Imperial,
    /// 公制（毫米）。
    Metric,
}

/// 一档 ACI 颜色的映射值。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AciEntry {
    /// 线宽（英寸）。
    pub width_inch: f64,
    /// 线颜色。
    pub line_color: Rgb,
    /// 填充颜色。
    pub fill_color: Rgb,
}

/// AutoCAD ACI 颜色映射表，索引为 1..=255（下标 0 对应颜色 1）。
#[derive(Debug, Clone)]
pub struct AciTable {
    pub entries: Vec<AciEntry>,
}

impl Default for AciTable {
    fn default() -> Self {
        Self {
            entries: (1u8..=255)
                .map(|index| AciEntry {
                    width_inch: 0.01,
                    line_color: aci_rgb(index),
                    fill_color: aci_rgb(index),
                })
                .collect(),
        }
    }
}

impl AciTable {
    /// 取某个 ACI 颜色（1..=255）的映射值。
    pub fn get(&self, aci: u8) -> Option<&AciEntry> {
        if aci == 0 {
            return None;
        }
        self.entries.get(aci as usize - 1)
    }

    /// 取某个 ACI 颜色（1..=255）的映射值以便编辑。
    pub fn get_mut(&mut self, aci: u8) -> Option<&mut AciEntry> {
        if aci == 0 {
            return None;
        }
        self.entries.get_mut(aci as usize - 1)
    }

    /// 恢复为 AutoCAD ACI 默认调色板。
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// 把 HSV 转换为 24 位 RGB（h 单位为度，s/v 取值 0..=1）。
pub fn hsv_to_rgb(h: f64, s: f64, v: f64) -> Rgb {
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let h = h.rem_euclid(360.0) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match h as u8 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to_u8 = |value: f64| -> u8 { ((value + m) * 255.0).round().clamp(0.0, 255.0) as u8 };
    Rgb::new(to_u8(r), to_u8(g), to_u8(b))
}

/// AutoCAD ACI 调色板：1..=9 为标准色，10 等于 1，11..=249 按色相/明度分档，250..=255 为灰度。
pub fn aci_rgb(index: u8) -> Rgb {
    match index {
        0 | 1 | 10 => Rgb::new(255, 0, 0),
        2 => Rgb::new(255, 255, 0),
        3 => Rgb::new(0, 255, 0),
        4 => Rgb::new(0, 255, 255),
        5 => Rgb::new(0, 0, 255),
        6 => Rgb::new(255, 0, 255),
        7 => Rgb::new(255, 255, 255),
        8 => Rgb::new(128, 128, 128),
        9 => Rgb::new(192, 192, 192),
        11..=249 => {
            // 每 40 个为一色相族，依次红、黄、绿、青、蓝、洋红。
            const HUES: [f64; 6] = [0.0, 60.0, 120.0, 180.0, 240.0, 300.0];
            let slot = index as usize - 11;
            let hue = HUES[(slot / 40) % HUES.len()];
            let level = (slot % 40) / 5; // 明度 0..7
            let sat_step = (slot % 40) % 5; // 饱和度 0..4
            hsv_to_rgb(hue, 1.0 - sat_step as f64 * 0.2, 1.0 - level as f64 * 0.125)
        }
        250..=255 => {
            let v = ((index - 250) as u32 * 51).min(255) as u8;
            Rgb::new(v, v, v)
        }
    }
}

/// 找到与给定 RGB 最接近的 ACI 索引（1..=255）。
///
/// EMF/WMF 解析时只保留了 RGB，高级映射需要先反查 ACI 索引。
pub fn rgb_to_aci(color: Rgb) -> u8 {
    let mut best = 7u8;
    let mut best_distance = i64::MAX;
    for index in 1u8..=255 {
        let palette = aci_rgb(index);
        let dr = color.r as i64 - palette.r as i64;
        let dg = color.g as i64 - palette.g as i64;
        let db = color.b as i64 - palette.b as i64;
        let distance = dr * dr + dg * dg + db * db;
        if distance < best_distance {
            best_distance = distance;
            best = index;
        }
    }
    best
}

/// 生成 SVG 时的用户选项。
#[derive(Debug, Clone)]
pub struct ConvertOptions {
    /// 裁掉图形四周的空白。
    pub trim: bool,
    /// 裁剪后保留的页边距（毫米）。
    pub margin_mm: f64,
    /// 输出背景。
    pub background: BackgroundMode,
    /// 颜色处理方式。
    pub color_mode: ColorMode,
    /// 线宽倍率（1.0 表示保持原线宽）。
    pub line_scale: f64,
    /// 最小线宽（毫米）。0 表示不限制。
    pub min_line_width_mm: f64,
    /// 输出尺寸倍率（同时作用于 width/height 属性）。
    pub output_scale: f64,

    // ---- BetterWMF 兼容选项（默认值均保持原有输出不变）----
    /// 线和文本的线宽处理方式。
    pub line_width_mode: LineWidthMode,
    /// 固定线宽（英寸），仅在 `line_width_mode == FixedInch` 时有效。
    pub fixed_width_inch: f64,
    /// 填充颜色处理方式。
    pub fill_color_mode: FillColorMode,
    /// 推荐图像尺寸模式。
    pub image_size_mode: ImageSizeMode,
    /// 旋转角度（度，顺时针为正）。
    pub rotation_deg: f64,
    /// 删除背景时把白色线条改为黑色。
    pub white_line_to_black: bool,
    /// 裁剪时保留的页边距百分比（相对页面较长边）。0 表示不使用。
    pub margin_percent: f64,
    /// 删除不需要的线（零长度、无填充的退化路径）。
    pub remove_unneeded_lines: bool,
    /// 单位制。
    pub unit_system: UnitSystem,
    /// ACI 颜色映射表（高级选项）。
    pub aci_table: AciTable,
}

impl Default for ConvertOptions {
    fn default() -> Self {
        Self {
            trim: true,
            margin_mm: 1.0,
            background: BackgroundMode::Transparent,
            color_mode: ColorMode::WhiteToBlack,
            line_scale: 1.0,
            min_line_width_mm: 0.08,
            output_scale: 1.0,
            line_width_mode: LineWidthMode::Multiplier,
            fixed_width_inch: 0.01,
            fill_color_mode: FillColorMode::Keep,
            image_size_mode: ImageSizeMode::DontChange,
            rotation_deg: 0.0,
            white_line_to_black: true,
            margin_percent: 0.0,
            remove_unneeded_lines: false,
            unit_system: UnitSystem::Imperial,
            aci_table: AciTable::default(),
        }
    }
}

/// 24 位 RGB 颜色（数据颜色，不是界面主题色）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const BLACK: Rgb = Rgb { r: 0, g: 0, b: 0 };
    pub const WHITE: Rgb = Rgb {
        r: 255,
        g: 255,
        b: 255,
    };

    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// 由 Win32 `COLORREF`（0x00BBGGRR）构造。
    pub const fn from_colorref(value: u32) -> Self {
        Self {
            r: (value & 0xFF) as u8,
            g: ((value >> 8) & 0xFF) as u8,
            b: ((value >> 16) & 0xFF) as u8,
        }
    }

    /// 是否为白色或接近白色。
    pub fn is_near_white(self) -> bool {
        let max = self.r.max(self.g).max(self.b);
        let min = self.r.min(self.g).min(self.b);
        min >= 0xE6 && max - min <= 0x18
    }

    pub fn luminance(self) -> f32 {
        (0.2126 * self.r as f32 + 0.7152 * self.g as f32 + 0.0722 * self.b as f32) / 255.0
    }

    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

/// 填充样式。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Paint {
    pub color: Rgb,
    pub opacity: f32,
    /// 是否为“墨迹”填充（例如文字轮廓）：颜色处理时与线条同等对待，
    /// 而普通区域填充保留原色，避免把白色背景矩形变成黑色。
    pub ink: bool,
}

impl Paint {
    pub const fn solid(color: Rgb) -> Self {
        Self {
            color,
            opacity: 1.0,
            ink: false,
        }
    }

    pub const fn ink(color: Rgb) -> Self {
        Self {
            color,
            opacity: 1.0,
            ink: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillRule {
    NonZero,
    EvenOdd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineCap {
    Butt,
    Round,
    Square,
}

impl LineCap {
    pub fn svg_name(self) -> &'static str {
        match self {
            LineCap::Butt => "butt",
            LineCap::Round => "round",
            LineCap::Square => "square",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineJoin {
    Miter,
    Round,
    Bevel,
}

impl LineJoin {
    pub fn svg_name(self) -> &'static str {
        match self {
            LineJoin::Miter => "miter",
            LineJoin::Round => "round",
            LineJoin::Bevel => "bevel",
        }
    }
}

/// 描边样式。宽度和虚线长度单位均为毫米（已经过当前变换换算）。
#[derive(Debug, Clone, PartialEq)]
pub struct StrokeStyle {
    pub color: Rgb,
    pub width_mm: f64,
    pub dash_mm: Vec<f64>,
    pub linecap: LineCap,
    pub linejoin: LineJoin,
    pub miter_limit: f64,
}

/// 2D 仿射矩阵：`x' = a*x + c*y + e`，`y' = b*x + d*y + f`（与 SVG matrix 一致）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Matrix {
    pub const IDENTITY: Matrix = Matrix {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    pub const fn new(a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Self {
        Self { a, b, c, d, e, f }
    }

    pub const fn translate(tx: f64, ty: f64) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: tx,
            f: ty,
        }
    }

    pub const fn scale(sx: f64, sy: f64) -> Self {
        Self {
            a: sx,
            b: 0.0,
            c: 0.0,
            d: sy,
            e: 0.0,
            f: 0.0,
        }
    }

    pub fn rotate(radians: f64) -> Self {
        let (s, c) = radians.sin_cos();
        Self {
            a: c,
            b: s,
            c: -s,
            d: c,
            e: 0.0,
            f: 0.0,
        }
    }

    /// `self * other`：先应用 `other`，再应用 `self`。
    pub fn then(self, other: Matrix) -> Matrix {
        Matrix {
            a: self.a * other.a + self.c * other.b,
            b: self.b * other.a + self.d * other.b,
            c: self.a * other.c + self.c * other.d,
            d: self.b * other.c + self.d * other.d,
            e: self.a * other.e + self.c * other.f + self.e,
            f: self.b * other.e + self.d * other.f + self.f,
        }
    }

    pub fn apply(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    pub fn apply_vec(self, x: f64, y: f64) -> (f64, f64) {
        (self.a * x + self.c * y, self.b * x + self.d * y)
    }

    pub fn determinant(self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    /// 线性部分的平均缩放系数（面积缩放的平方根）。
    pub fn mean_scale(self) -> f64 {
        self.determinant().abs().sqrt()
    }

    pub fn is_identity(self) -> bool {
        (self.a - 1.0).abs() < 1e-12
            && self.b.abs() < 1e-12
            && self.c.abs() < 1e-12
            && (self.d - 1.0).abs() < 1e-12
            && self.e.abs() < 1e-12
            && self.f.abs() < 1e-12
    }
}

/// 轴对齐包围盒（毫米）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl Bounds {
    pub fn new(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Self {
        Self {
            min_x: min_x.min(max_x),
            min_y: min_y.min(max_y),
            max_x: min_x.max(max_x),
            max_y: min_y.max(max_y),
        }
    }

    pub fn from_point(x: f64, y: f64) -> Self {
        Self {
            min_x: x,
            min_y: y,
            max_x: x,
            max_y: y,
        }
    }

    pub fn union(&mut self, other: Bounds) {
        self.min_x = self.min_x.min(other.min_x);
        self.min_y = self.min_y.min(other.min_y);
        self.max_x = self.max_x.max(other.max_x);
        self.max_y = self.max_y.max(other.max_y);
    }

    pub fn expand(&self, amount: f64) -> Bounds {
        Bounds {
            min_x: self.min_x - amount,
            min_y: self.min_y - amount,
            max_x: self.max_x + amount,
            max_y: self.max_y + amount,
        }
    }

    pub fn width(&self) -> f64 {
        self.max_x - self.min_x
    }

    pub fn height(&self) -> f64 {
        self.max_y - self.min_y
    }

    /// 求两个包围盒的交集；不相交时返回零尺寸包围盒（表示空裁剪区）。
    pub fn intersect(&self, other: Bounds) -> Bounds {
        let min_x = self.min_x.max(other.min_x);
        let min_y = self.min_y.max(other.min_y);
        let max_x = self.max_x.min(other.max_x);
        let max_y = self.max_y.min(other.max_y);
        if max_x < min_x || max_y < min_y {
            Bounds::from_point(min_x, min_y)
        } else {
            Bounds {
                min_x,
                min_y,
                max_x,
                max_y,
            }
        }
    }

    /// 包围盒是否退化为空（零宽或零高）。
    pub fn is_empty(&self) -> bool {
        self.width() <= 1e-9 || self.height() <= 1e-9
    }

    /// 是否完全包含另一个包围盒（带极小容差）。
    pub fn contains_bounds(&self, other: Bounds) -> bool {
        const EPS: f64 = 1e-6;
        self.min_x <= other.min_x + EPS
            && self.min_y <= other.min_y + EPS
            && self.max_x >= other.max_x - EPS
            && self.max_y >= other.max_y - EPS
    }
}

/// 路径命令，坐标单位毫米。
#[derive(Debug, Clone, PartialEq)]
pub enum PathCmd {
    MoveTo(f64, f64),
    LineTo(f64, f64),
    QuadTo(f64, f64, f64, f64),
    CubicTo(f64, f64, f64, f64, f64, f64),
    Close,
}

/// 矢量路径及其包围盒。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Path {
    pub cmds: Vec<PathCmd>,
    pub bounds: Option<Bounds>,
}

impl Path {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        !self.cmds.iter().any(|c| !matches!(c, PathCmd::Close))
    }

    fn add_point(&mut self, x: f64, y: f64) {
        let b = Bounds::from_point(x, y);
        match &mut self.bounds {
            Some(bounds) => bounds.union(b),
            None => self.bounds = Some(b),
        }
    }

    fn sample_cubic(
        &mut self,
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        x3: f64,
        y3: f64,
    ) {
        const STEPS: usize = 12;
        for i in 1..=STEPS {
            let t = i as f64 / STEPS as f64;
            let mt = 1.0 - t;
            let x =
                mt * mt * mt * x0 + 3.0 * mt * mt * t * x1 + 3.0 * mt * t * t * x2 + t * t * t * x3;
            let y =
                mt * mt * mt * y0 + 3.0 * mt * mt * t * y1 + 3.0 * mt * t * t * y2 + t * t * t * y3;
            self.add_point(x, y);
        }
    }

    fn sample_quad(&mut self, x0: f64, y0: f64, x1: f64, y1: f64, x2: f64, y2: f64) {
        const STEPS: usize = 8;
        for i in 1..=STEPS {
            let t = i as f64 / STEPS as f64;
            let mt = 1.0 - t;
            let x = mt * mt * x0 + 2.0 * mt * t * x1 + t * t * x2;
            let y = mt * mt * y0 + 2.0 * mt * t * y1 + t * t * y2;
            self.add_point(x, y);
        }
    }

    /// 追加一个移动到命令，并记录包围盒。
    pub fn move_to(&mut self, x: f64, y: f64) {
        self.cmds.push(PathCmd::MoveTo(x, y));
        self.add_point(x, y);
    }

    pub fn line_to(&mut self, x: f64, y: f64) {
        self.cmds.push(PathCmd::LineTo(x, y));
        self.add_point(x, y);
    }

    pub fn quad_to(&mut self, cx: f64, cy: f64, x: f64, y: f64) {
        let (px, py) = self.current_point().unwrap_or((cx, cy));
        self.cmds.push(PathCmd::QuadTo(cx, cy, x, y));
        self.add_point(x, y);
        self.sample_quad(px, py, cx, cy, x, y);
    }

    pub fn cubic_to(&mut self, c1x: f64, c1y: f64, c2x: f64, c2y: f64, x: f64, y: f64) {
        let (px, py) = self.current_point().unwrap_or((c1x, c1y));
        self.cmds.push(PathCmd::CubicTo(c1x, c1y, c2x, c2y, x, y));
        self.add_point(x, y);
        self.sample_cubic(px, py, c1x, c1y, c2x, c2y, x, y);
    }

    pub fn close(&mut self) {
        self.cmds.push(PathCmd::Close);
    }

    /// 当前子路径的起点与终点（用于路径拼接）。
    pub fn current_point(&self) -> Option<(f64, f64)> {
        let mut current = None;
        for cmd in &self.cmds {
            match cmd {
                PathCmd::MoveTo(x, y) | PathCmd::LineTo(x, y) => current = Some((*x, *y)),
                PathCmd::QuadTo(_, _, x, y) => current = Some((*x, *y)),
                PathCmd::CubicTo(_, _, _, _, x, y) => current = Some((*x, *y)),
                PathCmd::Close => {}
            }
        }
        current
    }

    /// 把另一个路径追加到末尾（不自动闭合）。
    pub fn append(&mut self, other: &Path) {
        for cmd in &other.cmds {
            match *cmd {
                PathCmd::MoveTo(x, y) => self.move_to(x, y),
                PathCmd::LineTo(x, y) => self.line_to(x, y),
                PathCmd::QuadTo(cx, cy, x, y) => self.quad_to(cx, cy, x, y),
                PathCmd::CubicTo(c1x, c1y, c2x, c2y, x, y) => {
                    self.cubic_to(c1x, c1y, c2x, c2y, x, y)
                }
                PathCmd::Close => self.close(),
            }
        }
        if let Some(b) = other.bounds {
            match &mut self.bounds {
                Some(bounds) => bounds.union(b),
                None => self.bounds = Some(b),
            }
        }
    }

    /// 对路径应用矩阵并生成新路径。
    pub fn transformed(&self, m: Matrix) -> Path {
        let mut out = Path::new();
        for cmd in &self.cmds {
            match *cmd {
                PathCmd::MoveTo(x, y) => {
                    let (x, y) = m.apply(x, y);
                    out.move_to(x, y);
                }
                PathCmd::LineTo(x, y) => {
                    let (x, y) = m.apply(x, y);
                    out.line_to(x, y);
                }
                PathCmd::QuadTo(cx, cy, x, y) => {
                    let (cx, cy) = m.apply(cx, cy);
                    let (x, y) = m.apply(x, y);
                    out.quad_to(cx, cy, x, y);
                }
                PathCmd::CubicTo(c1x, c1y, c2x, c2y, x, y) => {
                    let (c1x, c1y) = m.apply(c1x, c1y);
                    let (c2x, c2y) = m.apply(c2x, c2y);
                    let (x, y) = m.apply(x, y);
                    out.cubic_to(c1x, c1y, c2x, c2y, x, y);
                }
                PathCmd::Close => out.close(),
            }
        }
        out
    }
}

/// 一条已解析的图形（填充 + 描边）。
#[derive(Debug, Clone)]
pub struct Shape {
    pub path: Path,
    pub fill: Option<Paint>,
    pub stroke: Option<StrokeStyle>,
    pub fill_rule: FillRule,
    /// 绘制该图形时的 DC 裁剪区域（毫米坐标），None 表示不裁剪。
    pub clip: Option<Bounds>,
}

impl Shape {
    pub fn bounds(&self) -> Option<Bounds> {
        let base = self.path.bounds?;
        let pad = self
            .stroke
            .as_ref()
            .map(|s| s.width_mm / 2.0)
            .unwrap_or(0.0);
        Some(base.expand(pad))
    }
}

/// 无法取得字体轮廓时退回的 SVG 文本。
#[derive(Debug, Clone)]
pub struct TextItem {
    pub text: String,
    /// 把文本局部坐标（字号单位）映射到毫米的矩阵。
    pub transform: Matrix,
    pub font_size: f64,
    pub font_family: String,
    pub bold: bool,
    pub italic: bool,
    pub fill: Rgb,
    pub bounds: Bounds,
    /// 绘制该文本时的 DC 裁剪区域（毫米坐标），None 表示不裁剪。
    pub clip: Option<Bounds>,
}

/// 嵌入 SVG 的位图（PNG 数据）。
#[derive(Debug, Clone)]
pub struct ImageItem {
    pub png: Vec<u8>,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub opacity: f32,
    /// 绘制该位图时的 DC 裁剪区域（毫米坐标），None 表示不裁剪。
    pub clip: Option<Bounds>,
}

impl ImageItem {
    pub fn bounds(&self) -> Bounds {
        Bounds::new(self.x, self.y, self.x + self.width, self.y + self.height)
    }
}

/// 中间场景中的一个绘制元素。
#[derive(Debug, Clone)]
pub enum Item {
    Shape(Shape),
    Text(TextItem),
    Image(ImageItem),
}

impl Item {
    pub fn bounds(&self) -> Option<Bounds> {
        match self {
            Item::Shape(shape) => shape.bounds(),
            Item::Text(text) => Some(text.bounds),
            Item::Image(image) => Some(image.bounds()),
        }
    }

    pub fn clip(&self) -> Option<Bounds> {
        match self {
            Item::Shape(shape) => shape.clip,
            Item::Text(text) => text.clip,
            Item::Image(image) => image.clip,
        }
    }
}

/// 解析统计，用于界面展示和诊断。
#[derive(Debug, Clone, Default)]
pub struct ParseStats {
    pub records: u32,
    pub shapes: u32,
    pub fills: u32,
    pub strokes: u32,
    pub texts: u32,
    pub text_outlines: u32,
    pub raster_images: u32,
    pub skipped_records: u32,
    pub unsupported: BTreeMap<String, u32>,
}

/// 解析后的图元文件，可反复用不同选项生成 SVG。
#[derive(Debug, Clone)]
pub struct Drawing {
    pub source: SourceKind,
    pub page_width_mm: f64,
    pub page_height_mm: f64,
    pub items: Vec<Item>,
    pub stats: ParseStats,
    pub warnings: Vec<String>,
    /// 每个字符的粗略提示（仅在字体不可用时出现）。
    pub fallback_texts: u32,
}

impl Drawing {
    /// 所有绘制元素的内容包围盒（已计入描边宽度）。
    pub fn content_bounds(&self) -> Option<Bounds> {
        let mut result: Option<Bounds> = None;
        for item in &self.items {
            if let Some(b) = item.bounds() {
                match &mut result {
                    Some(r) => r.union(b),
                    None => result = Some(b),
                }
            }
        }
        result
    }
}

/// 解析 EMF 字节。
pub fn parse_emf(bytes: &[u8]) -> Result<Drawing> {
    emf::parse_emf(bytes)
}

/// 将中间场景按选项渲染为 SVG。
pub fn render_svg(drawing: &Drawing, options: &ConvertOptions) -> svg::SvgOutput {
    svg::render_svg(drawing, options)
}

/// 一步完成：EMF 字节 → SVG。
pub fn convert_emf(bytes: &[u8], options: &ConvertOptions) -> Result<svg::SvgOutput> {
    let drawing = parse_emf(bytes)?;
    Ok(render_svg(&drawing, options))
}

/// 解析 WMF 字节（原生解析，不依赖系统 API）。
pub fn parse_wmf(bytes: &[u8]) -> Result<Drawing> {
    wmf::parse_wmf(bytes)
}

/// 一步完成：WMF 字节 → SVG。
pub fn convert_wmf(bytes: &[u8], options: &ConvertOptions) -> Result<svg::SvgOutput> {
    let drawing = parse_wmf(bytes)?;
    Ok(render_svg(&drawing, options))
}
