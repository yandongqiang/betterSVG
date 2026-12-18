//! WMF（Windows Metafile）原生解析器。
//!
//! 解析思路与 [`super::emf`] 一致：按 GDI 坐标系重放记录，把每条绘图指令换算成
//! 毫米坐标下的路径，再交给 SVG 序列化。不依赖 Win32 `SetWinMetaFileBits`，
//! 因此跨平台可用。
//!
//! 支持两种记录头：标准 WMF 的 `WORD rdSize`，以及部分可放置 WMF 使用的
//! `DWORD rdSize`（本项目的样例即为此格式）。解析时自动探测。
//!
//! 参考：MS-WMF 规范、Windows SDK `wingdi.h` 的 `META_` 记录常量。

use std::collections::HashMap;

use super::emf::{
    DashPattern, Pen, PenWidth, append_arc_curves, arc_geometry, decode_ansi, i16_at,
    logical_ellipse, logical_rect, logical_round_rect, make_pen, u16_at, u32_at,
};
use super::raster::decode_dib;
use super::text::{TextStyle, estimate_text_width, outline_text};
use super::{
    Bounds, ConvertError, Drawing, FillRule, ImageItem, Item, LineCap, LineJoin, Matrix, Paint,
    ParseStats, Path, Result, Rgb, Shape, SourceKind, StrokeStyle, TextItem,
};

// --- META_ 记录常量（wingdi.h / MS-WMF） ---
const META_EOF: u16 = 0x0000;
const META_SAVEDC: u16 = 0x001E;
const META_RESTOREDC: u16 = 0x0027;
const META_SETBKMODE: u16 = 0x0102;
const META_SETMAPMODE: u16 = 0x0103;
const META_SETROP2: u16 = 0x0104;
const META_SETPOLYFILLMODE: u16 = 0x0106;
const META_SETWINDOWORG: u16 = 0x020B;
const META_SETWINDOWEXT: u16 = 0x020C;
const META_SETVIEWPORTORG: u16 = 0x020D;
const META_SETVIEWPORTEXT: u16 = 0x020E;
const META_SETTEXTCOLOR: u16 = 0x0209;
const META_SETBKCOLOR: u16 = 0x0201;
const META_SETTEXTALIGN: u16 = 0x012E;
const META_MOVETO: u16 = 0x0214;
const META_LINETO: u16 = 0x0213;
const META_POLYLINE: u16 = 0x0325;
const META_POLYGON: u16 = 0x0324;
const META_POLYPOLYGON: u16 = 0x0538;
const META_RECTANGLE: u16 = 0x041B;
const META_ELLIPSE: u16 = 0x0418;
const META_ROUNDRECT: u16 = 0x061C;
const META_ARC: u16 = 0x0817;
const META_PIE: u16 = 0x081A;
const META_CHORD: u16 = 0x0830;
const META_CREATEPENINDIRECT: u16 = 0x02FA;
const META_CREATEBRUSHINDIRECT: u16 = 0x02FC;
const META_CREATEFONTINDIRECT: u16 = 0x02FB;
const META_SELECTOBJECT: u16 = 0x012D;
const META_DELETEOBJECT: u16 = 0x01F0;
const META_TEXTOUT: u16 = 0x0521;
const META_EXTTEXTOUT: u16 = 0x0A32;
const META_DIBBITBLT: u16 = 0x0940;
const META_DIBSTRETCHBLT: u16 = 0x0B41;
const META_STRETCHDIB: u16 = 0x0943;
const META_BITBLT: u16 = 0x0222;
const META_STRETCHBLT: u16 = 0x0232;
const META_ESCAPE: u16 = 0x0626;

/// 用于探测记录头宽度（WORD / DWORD）时判断“看起来合法”的函数集合。
const KNOWN_FUNCS: &[u16] = &[
    META_EOF,
    META_SAVEDC,
    META_RESTOREDC,
    META_SETBKMODE,
    META_SETMAPMODE,
    META_SETROP2,
    META_SETPOLYFILLMODE,
    META_SETWINDOWORG,
    META_SETWINDOWEXT,
    META_SETVIEWPORTORG,
    META_SETVIEWPORTEXT,
    META_SETTEXTCOLOR,
    META_SETBKCOLOR,
    META_SETTEXTALIGN,
    META_MOVETO,
    META_LINETO,
    META_POLYLINE,
    META_POLYGON,
    META_POLYPOLYGON,
    META_RECTANGLE,
    META_ELLIPSE,
    META_ROUNDRECT,
    META_ARC,
    META_PIE,
    META_CHORD,
    META_CREATEPENINDIRECT,
    META_CREATEBRUSHINDIRECT,
    META_CREATEFONTINDIRECT,
    META_SELECTOBJECT,
    META_DELETEOBJECT,
    META_TEXTOUT,
    META_EXTTEXTOUT,
    META_DIBBITBLT,
    META_DIBSTRETCHBLT,
    META_STRETCHDIB,
];

const R2_BLACK: u32 = 1;
const R2_NOP: u32 = 11;
const R2_WHITE: u32 = 16;

const ALDUS_KEY: u32 = 0x9AC6_CDD7;
const ALDUS_HEADER_LEN: usize = 22;
const METAHEADER_LEN: usize = 18;

const TA_UPDATECP: u32 = 1;
const TA_RIGHT: u32 = 2;
const TA_CENTER: u32 = 6;
const TA_BOTTOM: u32 = 8;
const TA_BASELINE: u32 = 24;

/// 逻辑单位默认换算比例（无 Aldus 放置头时 1 逻辑单位 = 0.1mm）。
const DEFAULT_UNIT_MM: f64 = 0.1;
/// 装饰笔（零宽）的近似线宽，约等于 96 DPI 下一个像素。
const COSMETIC_WIDTH_MM: f64 = 25.4 / 96.0;

#[derive(Debug, Clone)]
struct Header {
    /// 记录流起始偏移。
    records_start: usize,
    /// 每条记录 size 字段占用的字节数：2（标准）或 4（扩展）。
    header_words: usize,
    page_width_mm: f64,
    page_height_mm: f64,
    placeable: bool,
}

/// 解析 WMF 字节并生成中间绘图场景。
pub fn parse_wmf(bytes: &[u8]) -> Result<Drawing> {
    let header = parse_header(bytes)?;
    let mut player = Player::new(header);
    player.play(bytes);
    Ok(player.finish())
}

/// 解析 Aldus 放置头与 METAHEADER。
fn parse_header(bytes: &[u8]) -> Result<Header> {
    if bytes.is_empty() {
        return Err(ConvertError::Empty);
    }

    let mut placeable = false;
    let mut page_width_mm = 0.0;
    let mut page_height_mm = 0.0;
    let mut mf_start = 0usize;

    if bytes.len() >= ALDUS_HEADER_LEN && u32_at(bytes, 0) == Some(ALDUS_KEY) {
        // Aldus 放置头：bbox 单位是 twip（1/1440 英寸），inch 是每英寸 twip 数。
        let left = i16_at(bytes, 6).unwrap_or(0) as f64;
        let top = i16_at(bytes, 8).unwrap_or(0) as f64;
        let right = i16_at(bytes, 10).unwrap_or(0) as f64;
        let bottom = i16_at(bytes, 12).unwrap_or(0) as f64;
        let inch = u16_at(bytes, 14).unwrap_or(0) as f64;
        if inch > 0.0 && right > left && bottom > top {
            page_width_mm = (right - left) * 25.4 / inch;
            page_height_mm = (bottom - top) * 25.4 / inch;
            placeable = true;
        }
        mf_start = ALDUS_HEADER_LEN;
    }

    if bytes.len() < mf_start + METAHEADER_LEN {
        return Err(ConvertError::InvalidData("WMF 文件头不完整".into()));
    }
    let kind = u16_at(bytes, mf_start).unwrap_or(0);
    if kind != 1 && kind != 2 && !placeable {
        return Err(ConvertError::NotMetafile("缺少 WMF METAHEADER"));
    }
    let header_size = u16_at(bytes, mf_start + 2).unwrap_or(0) as usize;
    if header_size < 9 || mf_start + header_size * 2 > bytes.len() {
        return Err(ConvertError::InvalidData("WMF METAHEADER 长度异常".into()));
    }
    let records_start = mf_start + header_size * 2;
    let header_words = detect_header_words(bytes, records_start);

    if !placeable {
        // 无放置头时先给一个占位页面，finish 中会按内容包围盒重算。
        page_width_mm = 100.0;
        page_height_mm = 100.0;
    }

    Ok(Header {
        records_start,
        header_words,
        page_width_mm,
        page_height_mm,
        placeable,
    })
}

/// 扫描记录流，返回 (记录数, 可识别函数数, 是否正常遇到 EOF)。
fn scan_stream(bytes: &[u8], start: usize, header_words: usize) -> (usize, usize, bool) {
    let mut offset = start;
    let mut count = 0usize;
    let mut known = 0usize;
    let mut eof = false;
    let min_size = header_words / 2 + 1;
    while offset + header_words + 2 <= bytes.len() {
        let size = if header_words == 4 {
            match u32_at(bytes, offset) {
                Some(v) => v as usize,
                None => break,
            }
        } else {
            match u16_at(bytes, offset) {
                Some(v) => v as usize,
                None => break,
            }
        };
        let func = match u16_at(bytes, offset + header_words) {
            Some(v) => v,
            None => break,
        };
        if size < min_size
            || size > 1_000_000
            || offset
                .checked_add(size * 2)
                .is_none_or(|end| end > bytes.len())
        {
            break;
        }
        count += 1;
        if func != META_EOF && KNOWN_FUNCS.contains(&func) {
            known += 1;
        }
        offset += size * 2;
        if func == META_EOF {
            eof = true;
            break;
        }
    }
    (count, known, eof)
}

/// 探测记录 size 字段是 2 字节（标准 WMF）还是 4 字节（扩展 WMF）。
fn detect_header_words(bytes: &[u8], start: usize) -> usize {
    let (_, known2, eof2) = scan_stream(bytes, start, 2);
    let (_, known4, eof4) = scan_stream(bytes, start, 4);
    // 以「识别出的合法函数数」为主，正常遇到 EOF 作为次级加分。
    let score = |known: usize, eof: bool| (known, usize::from(eof));
    if score(known4, eof4) > score(known2, eof2) {
        4
    } else {
        2
    }
}

#[derive(Debug, Clone)]
struct Mapping {
    mode: u32,
    window_org: (f64, f64),
    window_ext: (f64, f64),
    viewport_org: (f64, f64),
    viewport_ext: (f64, f64),
}

impl Default for Mapping {
    fn default() -> Self {
        Self {
            mode: 1,
            window_org: (0.0, 0.0),
            window_ext: (1.0, 1.0),
            viewport_org: (0.0, 0.0),
            viewport_ext: (1.0, 1.0),
        }
    }
}

#[derive(Debug, Clone)]
enum Brush {
    Solid(Rgb),
    Hatch(Rgb),
    Null,
}

#[derive(Debug, Clone)]
struct FontDef {
    height: i32,
    escapement: i32,
    weight: u32,
    italic: bool,
    family: String,
}

impl Default for FontDef {
    fn default() -> Self {
        Self {
            height: -12,
            escapement: 0,
            weight: 400,
            italic: false,
            family: "sans-serif".into(),
        }
    }
}

#[derive(Debug, Clone)]
struct DcState {
    mapping: Mapping,
    pen: Option<Pen>,
    brush: Brush,
    font: FontDef,
    text_color: Rgb,
    /// 背景色。矢量输出使用透明背景，这里记录以完整保存 DC 状态。
    #[allow(dead_code)]
    bk_color: Rgb,
    text_align: u32,
    bk_mode: u32,
    fill_rule: FillRule,
    rop2: u32,
    arc_clockwise: bool,
    current_pos: (f64, f64),
    pos_valid: bool,
}

impl Default for DcState {
    fn default() -> Self {
        Self {
            mapping: Mapping::default(),
            pen: Some(Pen {
                color: Rgb::BLACK,
                width: PenWidth::Cosmetic,
                width_logical: 1.0,
                dash: DashPattern::Solid,
                cap: LineCap::Round,
                join: LineJoin::Miter,
            }),
            brush: Brush::Solid(Rgb::WHITE),
            font: FontDef::default(),
            text_color: Rgb::BLACK,
            bk_color: Rgb::WHITE,
            text_align: 0,
            bk_mode: 1,
            fill_rule: FillRule::EvenOdd,
            rop2: 13,
            arc_clockwise: false,
            current_pos: (0.0, 0.0),
            pos_valid: false,
        }
    }
}

#[derive(Debug, Clone)]
enum GdiObject {
    Pen(Option<Pen>),
    Brush(Brush),
    Font(FontDef),
}

struct Player {
    header: Header,
    dc: DcState,
    saved_dc: Vec<DcState>,
    objects: HashMap<u16, GdiObject>,
    items: Vec<Item>,
    stats: ParseStats,
    warnings: Vec<String>,
    fallback_texts: u32,
    noted: Vec<String>,
}

impl Player {
    fn new(header: Header) -> Self {
        Self {
            header,
            dc: DcState::default(),
            saved_dc: Vec::new(),
            objects: HashMap::new(),
            items: Vec::new(),
            stats: ParseStats::default(),
            warnings: Vec::new(),
            fallback_texts: 0,
            noted: Vec::new(),
        }
    }

    fn finish(mut self) -> Drawing {
        if !self.header.placeable {
            // 没有放置头：用内容包围盒决定页面尺寸，并把内容平移到原点，
            // 这样 trim=false 时也不会因为负坐标而丢失内容。
            let mut bounds: Option<Bounds> = None;
            for item in &self.items {
                if let Some(b) = item.bounds() {
                    match &mut bounds {
                        Some(all) => all.union(b),
                        None => bounds = Some(b),
                    }
                }
            }
            if let Some(b) = bounds {
                self.header.page_width_mm = b.width().max(0.1);
                self.header.page_height_mm = b.height().max(0.1);
                let dx = -b.min_x;
                let dy = -b.min_y;
                if dx.abs() > 1e-9 || dy.abs() > 1e-9 {
                    let shift = Matrix::translate(dx, dy);
                    for item in &mut self.items {
                        match item {
                            Item::Shape(shape) => shape.path = shape.path.transformed(shift),
                            Item::Text(text) => {
                                // 先应用文字自身的矩阵，再平移（矩阵乘法 a.then(b) 先作用 b）。
                                text.transform = shift.then(text.transform);
                                let old = text.bounds;
                                text.bounds = Bounds::new(
                                    old.min_x + dx,
                                    old.min_y + dy,
                                    old.max_x + dx,
                                    old.max_y + dy,
                                );
                            }
                            Item::Image(image) => {
                                image.x += dx;
                                image.y += dy;
                            }
                        }
                    }
                }
            }
        }
        if self.fallback_texts > 0 {
            self.warnings.push(format!(
                "有 {} 处文字未能转为轮廓，已保留为 SVG 文本，显示效果取决于目标电脑字体。",
                self.fallback_texts
            ));
        }
        if self.stats.skipped_records > 0 {
            self.warnings.push(format!(
                "有 {} 条 WMF 记录无法解析，已跳过。",
                self.stats.skipped_records
            ));
        }
        Drawing {
            source: SourceKind::Wmf,
            page_width_mm: self.header.page_width_mm,
            page_height_mm: self.header.page_height_mm,
            items: self.items,
            stats: self.stats,
            warnings: self.warnings,
            fallback_texts: self.fallback_texts,
        }
    }

    fn play(&mut self, bytes: &[u8]) {
        let mut offset = self.header.records_start;
        let hw = self.header.header_words;
        while offset + hw + 2 <= bytes.len() {
            let size = if hw == 4 {
                match u32_at(bytes, offset) {
                    Some(v) => v as usize,
                    None => break,
                }
            } else {
                match u16_at(bytes, offset) {
                    Some(v) => v as usize,
                    None => break,
                }
            };
            let func = match u16_at(bytes, offset + hw) {
                Some(v) => v,
                None => break,
            };
            let Some(byte_len) = size.checked_mul(2) else {
                self.stats.skipped_records += 1;
                break;
            };
            let Some(end) = offset.checked_add(byte_len) else {
                self.stats.skipped_records += 1;
                break;
            };
            if size < hw / 2 + 1 || size > 1_000_000 || end > bytes.len() {
                self.stats.skipped_records += 1;
                break;
            }
            // 参数区在 size 字段和 func 字段之后。
            let params = &bytes[offset + hw + 2..end];
            self.stats.records += 1;
            if func == META_EOF {
                break;
            }
            if self.handle_record(func, params).is_none() {
                self.stats.skipped_records += 1;
            }
            offset = end;
        }
    }

    fn note_unsupported(&mut self, name: &str) {
        let count = self.stats.unsupported.entry(name.to_string()).or_insert(0);
        *count += 1;
        if *count == 1 && self.warnings.len() < 10 {
            self.warnings.push(format!("已忽略暂不支持的内容：{name}"));
        }
    }

    fn note_once(&mut self, name: &str) {
        if !self.noted.iter().any(|n| n == name) {
            self.noted.push(name.to_string());
            self.note_unsupported(name);
        }
    }

    /// 逻辑坐标 → 毫米。WMF 逻辑坐标 y 轴向上，SVG 向下，故 y 分量取负。
    fn effective(&self) -> Matrix {
        let m = &self.dc.mapping;
        if !self.header.placeable {
            let s = DEFAULT_UNIT_MM;
            return Matrix::new(s, 0.0, 0.0, -s, -m.window_org.0 * s, -m.window_org.1 * s);
        }
        let wx = if m.window_ext.0.abs() > 1e-9 {
            m.window_ext.0.abs()
        } else {
            1.0
        };
        let wy = if m.window_ext.1.abs() > 1e-9 {
            m.window_ext.1.abs()
        } else {
            1.0
        };
        // 与 EMF 一致：逻辑坐标 → 毫米采用单一等比 scale，避免 x/y 独立缩放把图形拉伸。
        // 取 min(page/window)：这是让窗口范围两个方向都不超出页面的最大等比 scale，
        // 保证内容完整落在页面内且图形比例不变。
        let sx = self.header.page_width_mm / wx;
        let sy = self.header.page_height_mm / wy;
        let s = sx.min(sy);
        let s = if s.is_finite() && s > 0.0 {
            s
        } else {
            DEFAULT_UNIT_MM
        };
        Matrix::new(
            s,
            0.0,
            0.0,
            -s,
            -m.window_org.0 * s,
            self.header.page_height_mm + m.window_org.1 * s,
        )
    }

    fn set_map_mode(&mut self, mode: u32) {
        if !(1..=8).contains(&mode) {
            return;
        }
        let (pw, ph) = if self.header.placeable {
            (self.header.page_width_mm, self.header.page_height_mm)
        } else {
            (100.0, 100.0)
        };
        let (wx, wy, vx, vy) = match mode {
            2 => (pw * 10.0, ph * 10.0, 1.0, -1.0),
            3 => (pw * 100.0, ph * 100.0, 1.0, -1.0),
            4 => (pw * 1000.0 / 254.0, ph * 1000.0 / 254.0, 1.0, -1.0),
            5 => (pw * 10000.0 / 254.0, ph * 10000.0 / 254.0, 1.0, -1.0),
            6 => (pw * 14400.0 / 254.0, ph * 14400.0 / 254.0, 1.0, -1.0),
            7 | 8 => (1.0, 1.0, 1.0, -1.0),
            _ => (1.0, 1.0, 1.0, 1.0),
        };
        let m = &mut self.dc.mapping;
        m.mode = mode;
        m.window_ext = (wx, wy);
        m.viewport_ext = (vx, vy);
    }

    fn current_fill(&self) -> Option<Paint> {
        match &self.dc.brush {
            Brush::Solid(color) => Some(Paint::solid(*color)),
            Brush::Hatch(color) => Some(Paint {
                color: *color,
                opacity: 0.28,
                ink: false,
            }),
            Brush::Null => None,
        }
    }

    fn current_stroke(&self, effective: Matrix) -> Option<StrokeStyle> {
        if self.dc.rop2 == R2_NOP {
            return None;
        }
        let pen = self.dc.pen.as_ref()?;
        let color = match self.dc.rop2 {
            R2_BLACK => Rgb::BLACK,
            R2_WHITE => Rgb::WHITE,
            _ => pen.color,
        };
        let width_mm = match pen.width {
            PenWidth::Cosmetic => COSMETIC_WIDTH_MM,
            PenWidth::Logical => {
                let scaled = pen.width_logical.abs() * effective.mean_scale();
                if scaled > 1e-9 {
                    scaled
                } else {
                    COSMETIC_WIDTH_MM
                }
            }
        };
        let dash_mm = match &pen.dash {
            DashPattern::Solid => Vec::new(),
            DashPattern::DevicePx(values) => values.iter().map(|v| v * COSMETIC_WIDTH_MM).collect(),
            DashPattern::Logical(values) => {
                values.iter().map(|v| v * effective.mean_scale()).collect()
            }
        };
        Some(StrokeStyle {
            color,
            width_mm,
            dash_mm,
            linecap: pen.cap,
            linejoin: pen.join,
            miter_limit: 10.0,
        })
    }

    fn push_shape(
        &mut self,
        path: Path,
        fill: Option<Paint>,
        stroke: Option<StrokeStyle>,
        fill_rule: FillRule,
    ) {
        if path.is_empty() || (fill.is_none() && stroke.is_none()) {
            return;
        }
        if fill.is_some() {
            self.stats.fills += 1;
        }
        if stroke.is_some() {
            self.stats.strokes += 1;
        }
        self.stats.shapes += 1;
        self.items.push(Item::Shape(Shape {
            path,
            fill,
            stroke,
            fill_rule,
            clip: None,
        }));
    }

    fn commit_filled(&mut self, logical: &Path) {
        let matrix = self.effective();
        let path = logical.transformed(matrix);
        let fill = self.current_fill();
        let stroke = self.current_stroke(matrix);
        let rule = self.dc.fill_rule;
        self.push_shape(path, fill, stroke, rule);
    }

    fn commit_stroke(&mut self, logical: &Path) {
        let matrix = self.effective();
        let path = logical.transformed(matrix);
        let stroke = self.current_stroke(matrix);
        self.push_shape(path, None, stroke, FillRule::NonZero);
    }

    fn append_line(&mut self, from: (f64, f64), to: (f64, f64)) {
        let matrix = self.effective();
        let mut path = Path::new();
        let a = matrix.apply(from.0, from.1);
        let b = matrix.apply(to.0, to.1);
        path.move_to(a.0, a.1);
        path.line_to(b.0, b.1);
        let stroke = self.current_stroke(matrix);
        self.push_shape(path, None, stroke, FillRule::NonZero);
    }

    fn draw_polyline(&mut self, points: &[(f64, f64)]) {
        if points.len() < 2 {
            return;
        }
        let matrix = self.effective();
        let mut path = Path::new();
        let p = matrix.apply(points[0].0, points[0].1);
        path.move_to(p.0, p.1);
        for point in &points[1..] {
            let p = matrix.apply(point.0, point.1);
            path.line_to(p.0, p.1);
        }
        let stroke = self.current_stroke(matrix);
        self.push_shape(path, None, stroke, FillRule::NonZero);
        self.dc.current_pos = *points.last().unwrap();
        self.dc.pos_valid = true;
    }

    fn draw_polygon(&mut self, points: &[(f64, f64)]) {
        if points.len() < 2 {
            return;
        }
        let mut logical = Path::new();
        logical.move_to(points[0].0, points[0].1);
        for point in &points[1..] {
            logical.line_to(point.0, point.1);
        }
        logical.close();
        self.commit_filled(&logical);
    }

    fn draw_arc(
        &mut self,
        func: u16,
        rect: (f64, f64, f64, f64),
        start: (f64, f64),
        end: (f64, f64),
    ) {
        let (left, top, right, bottom) = rect;
        let Some(geom) = arc_geometry(left, top, right, bottom, start, end, self.dc.arc_clockwise)
        else {
            return;
        };
        let mut path = Path::new();
        if func == META_PIE {
            path.move_to(geom.cx, geom.cy);
            path.line_to(geom.start.0, geom.start.1);
            append_arc_curves(&mut path, &geom);
            path.close();
        } else {
            path.move_to(geom.start.0, geom.start.1);
            append_arc_curves(&mut path, &geom);
            if func == META_CHORD {
                path.line_to(geom.start.0, geom.start.1);
                path.close();
            }
        }
        if func == META_ARC {
            self.commit_stroke(&path);
        } else {
            self.commit_filled(&path);
        }
    }

    /// WMF 的创建记录不携带句柄，按创建顺序分配（释放后复用最小的空位）。
    /// 限制句柄表上限，避免恶意文件占满 65,536 个 u16 句柄后陷入死循环。
    fn alloc_handle(&self) -> Option<u16> {
        const MAX_GDI_OBJECTS: usize = 4096;
        if self.objects.len() >= MAX_GDI_OBJECTS {
            return None;
        }
        let mut handle = 0u16;
        while self.objects.contains_key(&handle) {
            handle = handle.wrapping_add(1);
        }
        Some(handle)
    }

    fn select_object(&mut self, handle: u16) {
        if handle & 0x8000 != 0 {
            self.select_stock(handle & 0x7FFF);
            return;
        }
        let Some(object) = self.objects.get(&handle).cloned() else {
            return;
        };
        match object {
            GdiObject::Pen(pen) => self.dc.pen = pen,
            GdiObject::Brush(brush) => self.dc.brush = brush,
            GdiObject::Font(font) => self.dc.font = font,
        }
    }

    fn select_stock(&mut self, id: u16) {
        let solid_pen = |color: Rgb| {
            Some(Pen {
                color,
                width: PenWidth::Cosmetic,
                width_logical: 1.0,
                dash: DashPattern::Solid,
                cap: LineCap::Round,
                join: LineJoin::Miter,
            })
        };
        match id {
            0 => self.dc.brush = Brush::Solid(Rgb::WHITE),
            1 => self.dc.brush = Brush::Solid(Rgb::new(0xC0, 0xC0, 0xC0)),
            2 => self.dc.brush = Brush::Solid(Rgb::new(0x80, 0x80, 0x80)),
            3 => self.dc.brush = Brush::Solid(Rgb::new(0x40, 0x40, 0x40)),
            4 => self.dc.brush = Brush::Solid(Rgb::BLACK),
            5 => self.dc.brush = Brush::Null,
            6 => self.dc.pen = solid_pen(Rgb::WHITE),
            7 => self.dc.pen = solid_pen(Rgb::BLACK),
            8 => self.dc.pen = None,
            10..=17 => self.dc.font = FontDef::default(),
            18 => self.dc.brush = Brush::Solid(Rgb::WHITE),
            19 => self.dc.pen = solid_pen(Rgb::BLACK),
            _ => {}
        }
    }

    fn handle_record(&mut self, func: u16, params: &[u8]) -> Option<()> {
        // WMF 的标量参数按 GDI 调用栈的逆序存放：最后一个参数在最前。
        let pi = |i: usize| i16_at(params, i * 2);
        let pu = |i: usize| u16_at(params, i * 2);

        match func {
            META_EOF => {}
            META_SAVEDC => {
                const MAX_DC_DEPTH: usize = 256;
                if self.saved_dc.len() < MAX_DC_DEPTH {
                    self.saved_dc.push(self.dc.clone());
                }
            }
            META_RESTOREDC => {
                if let Some(state) = self.saved_dc.pop() {
                    self.dc = state;
                }
            }
            META_SETMAPMODE => self.set_map_mode(pi(0)? as u32),
            META_SETBKMODE => self.dc.bk_mode = pi(0)? as u32,
            META_SETROP2 => self.dc.rop2 = pi(0)? as u32,
            META_SETPOLYFILLMODE => {
                self.dc.fill_rule = if pi(0)? == 2 {
                    FillRule::NonZero
                } else {
                    FillRule::EvenOdd
                };
            }
            META_SETWINDOWORG => self.dc.mapping.window_org = (pi(1)? as f64, pi(0)? as f64),
            META_SETWINDOWEXT => {
                self.dc.mapping.window_ext = ((pi(1)? as f64).abs(), (pi(0)? as f64).abs());
            }
            META_SETVIEWPORTORG => self.dc.mapping.viewport_org = (pi(1)? as f64, pi(0)? as f64),
            META_SETVIEWPORTEXT => {
                self.dc.mapping.viewport_ext = (pi(1)? as f64, pi(0)? as f64);
            }
            META_SETTEXTCOLOR => {
                self.dc.text_color = Rgb::from_colorref(((pu(1)? as u32) << 16) | (pu(0)? as u32));
            }
            META_SETBKCOLOR => {
                self.dc.bk_color = Rgb::from_colorref(((pu(1)? as u32) << 16) | (pu(0)? as u32));
            }
            META_SETTEXTALIGN => self.dc.text_align = pi(0)? as u32,
            META_MOVETO => {
                self.dc.current_pos = (pi(1)? as f64, pi(0)? as f64);
                self.dc.pos_valid = true;
            }
            META_LINETO => {
                let to = (pi(1)? as f64, pi(0)? as f64);
                let from = if self.dc.pos_valid {
                    self.dc.current_pos
                } else {
                    (0.0, 0.0)
                };
                self.dc.current_pos = to;
                self.dc.pos_valid = true;
                self.append_line(from, to);
            }
            META_POLYLINE | META_POLYGON => {
                let count = pi(0)?.unsigned_abs() as usize;
                if count == 0 || count > 1_000_000 || 2 + count * 4 > params.len() {
                    return None;
                }
                let mut points = Vec::with_capacity(count);
                for i in 0..count {
                    points.push((pi(1 + i * 2)? as f64, pi(2 + i * 2)? as f64));
                }
                if func == META_POLYGON {
                    self.draw_polygon(&points);
                } else {
                    self.draw_polyline(&points);
                }
            }
            META_POLYPOLYGON => {
                let n_polys = pi(0)?.unsigned_abs() as usize;
                if n_polys == 0 || n_polys > 1_000_000 || 1 + n_polys > params.len() / 2 {
                    return None;
                }
                let mut counts = Vec::with_capacity(n_polys);
                let mut total = 0usize;
                for i in 0..n_polys {
                    let count = pi(1 + i)?.unsigned_abs() as usize;
                    counts.push(count);
                    total = total.saturating_add(count);
                }
                let points_start = 1 + n_polys;
                if total > 1_000_000 || points_start + total * 2 > params.len() / 2 {
                    return None;
                }
                let mut points = Vec::with_capacity(total);
                for i in 0..total {
                    points.push((
                        pi(points_start + i * 2)? as f64,
                        pi(points_start + i * 2 + 1)? as f64,
                    ));
                }
                let mut logical = Path::new();
                let mut cursor = 0usize;
                for count in counts {
                    if count == 0 || cursor + count > points.len() {
                        break;
                    }
                    let sub = &points[cursor..cursor + count];
                    cursor += count;
                    logical.move_to(sub[0].0, sub[0].1);
                    for point in &sub[1..] {
                        logical.line_to(point.0, point.1);
                    }
                    logical.close();
                }
                self.commit_filled(&logical);
            }
            META_RECTANGLE | META_ELLIPSE => {
                let (bottom, right, top, left) = (pi(0)?, pi(1)?, pi(2)?, pi(3)?);
                let path = if func == META_ELLIPSE {
                    logical_ellipse(left as f64, top as f64, right as f64, bottom as f64)
                } else {
                    logical_rect(left as f64, top as f64, right as f64, bottom as f64)
                };
                self.commit_filled(&path);
            }
            META_ROUNDRECT => {
                let (bottom, right, top, left) = (pi(0)?, pi(1)?, pi(2)?, pi(3)?);
                let (corner_h, corner_w) = (pi(4)?, pi(5)?);
                let path = logical_round_rect(
                    left as f64,
                    top as f64,
                    right as f64,
                    bottom as f64,
                    corner_w as f64,
                    corner_h as f64,
                );
                self.commit_filled(&path);
            }
            META_ARC | META_PIE | META_CHORD => {
                let (end_y, end_x, start_y, start_x, bottom, right, top, left) = (
                    pi(0)?,
                    pi(1)?,
                    pi(2)?,
                    pi(3)?,
                    pi(4)?,
                    pi(5)?,
                    pi(6)?,
                    pi(7)?,
                );
                self.draw_arc(
                    func,
                    (left as f64, top as f64, right as f64, bottom as f64),
                    (start_x as f64, start_y as f64),
                    (end_x as f64, end_y as f64),
                );
            }
            META_CREATEPENINDIRECT => {
                // LOGPEN（WMF 16 位）：style, width.x, width.y, COLORREF.low, COLORREF.high
                let style = pu(0)?;
                let width = pi(1)?;
                let color = Rgb::from_colorref(((pu(4)? as u32) << 16) | (pu(3)? as u32));
                let mut pen = make_pen(style as u32, width as f64, color, &[]);
                if let Some(pen) = pen.as_mut()
                    && width != 0
                {
                    // WMF 的画笔宽度是逻辑单位；非零宽度按几何笔处理。
                    pen.width = PenWidth::Logical;
                }
                let handle = self.alloc_handle()?;
                self.objects.insert(handle, GdiObject::Pen(pen));
            }
            META_CREATEBRUSHINDIRECT => {
                // LOGBRUSH（WMF 16 位）：style, COLORREF.low, COLORREF.high, hatch
                let style = pu(0)?;
                let color = Rgb::from_colorref(((pu(2)? as u32) << 16) | (pu(1)? as u32));
                let brush = match style {
                    1 => Brush::Null,
                    2 => Brush::Hatch(color),
                    _ => Brush::Solid(color),
                };
                let handle = self.alloc_handle()?;
                self.objects.insert(handle, GdiObject::Brush(brush));
            }
            META_CREATEFONTINDIRECT => {
                if let Some(font) = parse_wmf_font(params) {
                    let handle = self.alloc_handle()?;
                    self.objects.insert(handle, GdiObject::Font(font));
                }
            }
            META_SELECTOBJECT => self.select_object(pu(0)?),
            META_DELETEOBJECT => {
                self.objects.remove(&pu(0)?);
            }
            META_TEXTOUT => self.draw_text(params),
            META_EXTTEXTOUT => self.note_once("ExtTextOut 文字"),
            META_DIBBITBLT | META_DIBSTRETCHBLT | META_STRETCHDIB | META_BITBLT
            | META_STRETCHBLT => {
                if !self.try_draw_dib(params) {
                    self.note_once("嵌入位图");
                }
            }
            META_ESCAPE => self.note_once("Escape 记录"),
            _ => self.note_unsupported(&format!("WMF 记录 #{func:04X}")),
        }
        Some(())
    }

    fn draw_text(&mut self, params: &[u8]) {
        let n_chars = u16_at(params, 0).unwrap_or(0) as usize;
        if n_chars == 0 || n_chars > 1_000_000 {
            return;
        }
        let str_start = 2usize;
        let str_end = match str_start.checked_add(n_chars) {
            Some(end) if end <= params.len() => end,
            _ => return,
        };
        let text = decode_ansi(&params[str_start..str_end])
            .trim_end_matches('\0')
            .to_string();
        if text.is_empty() {
            return;
        }
        // 字符串长度按 WORD 对齐，其后的两个 WORD 依次是 y 和 x。
        let aligned = str_start + n_chars + (n_chars % 2);
        let (Some(y), Some(x)) = (i16_at(params, aligned), i16_at(params, aligned + 2)) else {
            return;
        };
        let reference = (x as f64, y as f64);

        let style = TextStyle {
            family: self.dc.font.family.clone(),
            weight: self.dc.font.weight,
            italic: self.dc.font.italic,
            height: self.dc.font.height,
        };
        let use_current = self.dc.text_align & TA_UPDATECP != 0 && self.dc.pos_valid;
        let reference = if use_current {
            self.dc.current_pos
        } else {
            reference
        };
        let outlined = outline_text(&style, &text, false, None);

        // GDI 的 y 轴向上，画面坐标 y 轴向下，因此逆时针的文字角度取负值。
        let angle = -(self.dc.font.escapement as f64 / 10.0).to_radians();
        let em = if self.dc.font.height < 0 {
            (-self.dc.font.height) as f64
        } else if self.dc.font.height > 0 {
            self.dc.font.height as f64
        } else {
            12.0
        };

        let effective = self.effective();
        let (align_x, baseline_y) = match &outlined {
            Some(outlined) => {
                let align_x = match self.dc.text_align & 0x6 {
                    TA_RIGHT => -outlined.advance,
                    TA_CENTER => -outlined.advance / 2.0,
                    _ => 0.0,
                };
                let baseline_y = match self.dc.text_align & 0x18 {
                    TA_BOTTOM => -outlined.descent,
                    TA_BASELINE => 0.0,
                    _ => outlined.ascent,
                };
                (align_x, baseline_y)
            }
            None => {
                let width = estimate_text_width(&text, em);
                let align_x = match self.dc.text_align & 0x6 {
                    TA_RIGHT => -width,
                    TA_CENTER => -width / 2.0,
                    _ => 0.0,
                };
                let baseline_y = match self.dc.text_align & 0x18 {
                    TA_BOTTOM => -em * 0.22,
                    TA_BASELINE => 0.0,
                    _ => em * 0.8,
                };
                (align_x, baseline_y)
            }
        };
        let matrix =
            super::emf::text_placement_matrix(effective, reference, angle, align_x, baseline_y);

        match outlined {
            Some(outlined) => {
                let path = outlined.path.transformed(matrix);
                let fill = Some(Paint::ink(self.dc.text_color));
                self.stats.texts += 1;
                self.stats.text_outlines += 1;
                self.push_shape(path, fill, None, FillRule::NonZero);
                if use_current {
                    let advance = Matrix::rotate(angle).apply_vec(outlined.advance, 0.0);
                    self.dc.current_pos.0 += advance.0;
                    self.dc.current_pos.1 += advance.1;
                }
            }
            None => {
                let width = estimate_text_width(&text, em);
                let ascent = em * 0.8;
                let descent = em * 0.22;
                let bounds = super::emf::transform_bounds(matrix, 0.0, -ascent, width, descent);
                self.stats.texts += 1;
                self.fallback_texts += 1;
                self.items.push(Item::Text(TextItem {
                    text,
                    transform: matrix,
                    font_size: em,
                    font_family: if style.family.trim().is_empty() {
                        "sans-serif".into()
                    } else {
                        style.family.clone()
                    },
                    bold: style.weight >= 600,
                    italic: style.italic,
                    fill: self.dc.text_color,
                    bounds,
                    clip: None,
                }));
            }
        }
    }

    /// 尽力从位图记录末尾找出 DIB 并嵌入；任何失败都安全返回 false（上层记 note）。
    fn try_draw_dib(&mut self, params: &[u8]) -> bool {
        for offset in (0..params.len().saturating_sub(8)).step_by(2) {
            let Some(header_size) = u32_at(params, offset) else {
                continue;
            };
            if !matches!(header_size, 12 | 40 | 108 | 124) {
                continue;
            }
            let Ok(image) = decode_dib(&params[offset..]) else {
                continue;
            };
            let (width_mm, height_mm) = image.size_mm();
            let matrix = self.effective();
            let (x, y) = matrix.apply(0.0, 0.0);
            self.items.push(Item::Image(ImageItem {
                png: image.png,
                x,
                y: y - height_mm,
                width: width_mm.max(0.1),
                height: height_mm.max(0.1),
                opacity: 1.0,
                clip: None,
            }));
            self.stats.raster_images += 1;
            return true;
        }
        false
    }
}

/// 解析 WMF（Win16）LOGFONT：前 10 字节是 5 个 WORD，后 8 字节是标志，
/// 从第 18 字节起是 32 字节的字体名。
fn parse_wmf_font(params: &[u8]) -> Option<FontDef> {
    let height = i16_at(params, 0)? as i32;
    let escapement = i16_at(params, 4).unwrap_or(0) as i32;
    let weight = u16_at(params, 8).unwrap_or(0) as u32;
    let italic = params.get(10).copied().unwrap_or(0) != 0;
    let face = params.get(18..).unwrap_or(&[]);
    let units: Vec<u16> = face
        .chunks_exact(2)
        .take(16)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let family = String::from_utf16_lossy(&units)
        .trim_end_matches('\0')
        .to_string();
    Some(FontDef {
        height,
        escapement,
        weight: if weight == 0 { 400 } else { weight },
        italic,
        family: if family.is_empty() {
            "sans-serif".into()
        } else {
            family
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_and_random_bytes() {
        assert!(matches!(parse_wmf(&[]), Err(ConvertError::Empty)));
        assert!(matches!(
            parse_wmf(b"not a metafile"),
            Err(ConvertError::InvalidData(_))
        ));
        let mut junk = vec![0u8; 64];
        junk[0] = 0x33;
        junk[1] = 0x12;
        assert!(matches!(
            parse_wmf(&junk),
            Err(ConvertError::NotMetafile(_))
        ));
    }

    #[test]
    fn parses_without_placeable_header() {
        // 剪贴板中的 WMF 通常没有 Aldus 放置头，此时按 0.1mm 单位解析并按内容包围盒定页。
        let bytes = include_bytes!("../../tests/fixtures/sample.wmf");
        let drawing = parse_wmf(&bytes[22..]).expect("无放置头的 WMF 也应当能解析");
        assert!(drawing.stats.shapes > 0);
        assert!(drawing.stats.texts > 0);
        assert!(drawing.page_width_mm > 0.0 && drawing.page_height_mm > 0.0);
        let content = drawing.content_bounds().unwrap();
        assert!(
            content.min_x >= -1e-6 && content.min_y >= -1e-6,
            "内容应已平移到页面内"
        );
    }

    #[test]
    fn detects_dword_record_header() {
        // 1 条 SETMAPMODE(8) 记录，size 写成 DWORD 4。
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&[1, 0, 9, 0, 0, 3, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        bytes.extend_from_slice(&[4, 0, 0, 0, 3, 1, 8, 0]);
        bytes.extend_from_slice(&[3, 0, 0, 0, 0, 0]);
        let header = parse_header(&bytes).unwrap();
        assert_eq!(header.header_words, 4);
    }

    #[test]
    fn wmf_text_upright_under_y_flip() {
        // WMF 的有效变换按约定翻转 y；文字局部坐标也需相应翻转，否则字形上下颠倒。
        let bytes = include_bytes!("../../tests/fixtures/sample.wmf");
        let header = parse_header(bytes).unwrap();
        let player = Player::new(header);
        let effective = player.effective();
        assert!(effective.d < 0.0, "WMF 有效变换的 y 分量应为负");
        let matrix =
            crate::converter::emf::text_placement_matrix(effective, (0.0, 0.0), 0.0, 0.0, 10.0);
        let top = matrix.apply(0.0, -10.0);
        let baseline = matrix.apply(0.0, 0.0);
        assert!(top.1 < baseline.1, "翻转 y 时文字顶部仍应位于基线上方");
    }

    #[test]
    fn placeable_effective_maps_window_exactly_to_page() {
        // 放置头给出物理页面 119.9974×79.9924 mm，窗口范围 1200×800。
        // 逻辑坐标到毫米采用单一等比 scale（x/y 相同），内容不超出页面。
        let header = Header {
            records_start: 0,
            header_words: 2,
            page_width_mm: 119.9974,
            page_height_mm: 79.9924,
            placeable: true,
        };
        let mut player = Player::new(header);
        player.dc.mapping.window_ext = (1200.0, 800.0);
        let effective = player.effective();
        assert!(effective.b.abs() < 1e-12 && effective.c.abs() < 1e-12);
        assert!(
            (effective.a + effective.d).abs() < 1e-12,
            "x/y 必须等比例（y 只翻转符号）"
        );
        assert!(
            1200.0 * effective.a <= 119.9974 + 1e-9,
            "内容宽度不应超出页面"
        );
        assert!(
            800.0 * (-effective.d) <= 79.9924 + 1e-9,
            "内容高度不应超出页面"
        );
        // 较小的 sy 决定等比 scale，高度精确落在页面上。
        assert!((800.0 * (-effective.d) - 79.9924).abs() < 1e-9);
        // 逻辑正方形映射后仍是正方形。
        let p0 = effective.apply(0.0, 0.0);
        let px = effective.apply(100.0, 0.0);
        let py = effective.apply(0.0, 100.0);
        assert!(
            ((px.0 - p0.0).abs() - (py.1 - p0.1).abs()).abs() < 1e-9,
            "逻辑正方形不应被拉伸"
        );
    }

    #[test]
    fn fixture_wmf_output_matches_page_ratio() {
        let bytes = include_bytes!("../../tests/fixtures/sample.wmf");
        let drawing = parse_wmf(bytes).expect("样例应当可以解析");
        let page_ratio = drawing.page_width_mm / drawing.page_height_mm;
        let bounds = drawing.content_bounds().expect("样例应有内容");
        let expected_w = bounds.width() + 4.0;
        let expected_h = bounds.height() + 4.0;
        let full = super::super::render_svg(
            &drawing,
            &super::super::ConvertOptions {
                trim: false,
                ..Default::default()
            },
        );
        let trimmed = super::super::render_svg(
            &drawing,
            &super::super::ConvertOptions {
                trim: true,
                margin_mm: 2.0,
                ..Default::default()
            },
        );
        println!(
            "[sample.wmf] page={:.2}x{:.2} ratio={:.6} full={:.2}x{:.2} ratio={:.6} content={:.2}x{:.2} trimmed={:.2}x{:.2} ratio={:.6}",
            drawing.page_width_mm,
            drawing.page_height_mm,
            page_ratio,
            full.width_mm,
            full.height_mm,
            full.width_mm / full.height_mm,
            bounds.width(),
            bounds.height(),
            trimmed.width_mm,
            trimmed.height_mm,
            trimmed.width_mm / trimmed.height_mm,
        );
        // 未裁剪保持整页比例。
        assert!((full.width_mm / full.height_mm - page_ratio).abs() < 1e-6);
        // 裁剪紧贴内容包围盒 + 2mm 边距，尺寸小于整页，比例等于内容+边距比例。
        assert!(trimmed.trimmed);
        assert!((trimmed.view_width_mm - expected_w).abs() < 1e-6);
        assert!((trimmed.view_height_mm - expected_h).abs() < 1e-6);
        assert!((trimmed.width_mm - expected_w).abs() < 1e-6);
        assert!((trimmed.height_mm - expected_h).abs() < 1e-6);
        assert!(
            (trimmed.width_mm / trimmed.height_mm - expected_w / expected_h).abs() < 1e-6,
            "裁剪比例 {} 应等于内容+边距比例 {}",
            trimmed.width_mm / trimmed.height_mm,
            expected_w / expected_h
        );
        assert!(
            trimmed.width_mm < full.width_mm && trimmed.height_mm < full.height_mm,
            "裁剪尺寸应小于整页"
        );
    }

    #[test]
    fn placeable_effective_keeps_square_square_when_aspects_differ() {
        let header = Header {
            records_start: 0,
            header_words: 2,
            page_width_mm: 600.0,
            page_height_mm: 297.5,
            placeable: true,
        };
        let mut player = Player::new(header);
        player.dc.mapping.window_ext = (1000.0, 1000.0);
        let effective = player.effective();
        assert!((effective.a - effective.d.abs()).abs() < 1e-12);
        assert!(1000.0 * effective.a <= 600.0 + 1e-9);
        assert!(1000.0 * (-effective.d) <= 297.5 + 1e-9);
        let p0 = effective.apply(100.0, 100.0);
        let px = effective.apply(200.0, 100.0);
        let py = effective.apply(100.0, 200.0);
        assert!(((px.0 - p0.0).abs() - (py.1 - p0.1).abs()).abs() < 1e-9);
    }
}
