//! EMF（增强型图元文件）解析器。
//!
//! 解析思路：按 GDI 的坐标系和状态机重放记录，把每条绘图指令直接换算成
//! 毫米坐标下的路径，再交给 SVG 序列化。EMF 中的文字通过系统字体转成轮廓，
//! 避免粘贴到 Word 后字体被替换。
//!
//! 参考：MS-EMF 规范、Windows SDK `wingdi.h`，以及实际 GDI 行为测试。

use std::collections::HashMap;
use std::f64::consts::{FRAC_PI_2, TAU};

use super::text::{TextStyle, estimate_text_width, outline_text};
use super::{
    Bounds, ConvertError, Drawing, FillRule, Item, LineCap, LineJoin, Matrix, Paint, ParseStats,
    Path, Result, Rgb, Shape, SourceKind, StrokeStyle, TextItem,
};

const EMR_HEADER: u32 = 1;
const EMR_POLYBEZIER: u32 = 2;
const EMR_POLYGON: u32 = 3;
const EMR_POLYLINE: u32 = 4;
const EMR_POLYBEZIERTO: u32 = 5;
const EMR_POLYLINETO: u32 = 6;
const EMR_POLYPOLYLINE: u32 = 7;
const EMR_POLYPOLYGON: u32 = 8;
const EMR_SETWINDOWEXTEX: u32 = 9;
const EMR_SETWINDOWORGEX: u32 = 10;
const EMR_SETVIEWPORTEXTEX: u32 = 11;
const EMR_SETVIEWPORTORGEX: u32 = 12;
const EMR_EOF: u32 = 14;
const EMR_SETPIXELV: u32 = 15;
const EMR_SETMAPMODE: u32 = 17;
const EMR_SETPOLYFILLMODE: u32 = 19;
const EMR_SETROP2: u32 = 20;
const EMR_SETTEXTALIGN: u32 = 22;
const EMR_SETTEXTCOLOR: u32 = 24;
const EMR_MOVETOEX: u32 = 27;
const EMR_OFFSETCLIPRGN: u32 = 26;
const EMR_EXCLUDECLIPRECT: u32 = 29;
const EMR_INTERSECTCLIPRECT: u32 = 30;
const EMR_SCALEVIEWPORTEXTEX: u32 = 31;
const EMR_SCALEWINDOWEXTEX: u32 = 32;
const EMR_SAVEDC: u32 = 33;
const EMR_RESTOREDC: u32 = 34;
const EMR_SETWORLDTRANSFORM: u32 = 35;
const EMR_MODIFYWORLDTRANSFORM: u32 = 36;
const EMR_SELECTOBJECT: u32 = 37;
const EMR_CREATEPEN: u32 = 38;
const EMR_CREATEBRUSHINDIRECT: u32 = 39;
const EMR_DELETEOBJECT: u32 = 40;
const EMR_ANGLEARC: u32 = 41;
const EMR_ELLIPSE: u32 = 42;
const EMR_RECTANGLE: u32 = 43;
const EMR_ROUNDRECT: u32 = 44;
const EMR_ARC: u32 = 45;
const EMR_CHORD: u32 = 46;
const EMR_PIE: u32 = 47;
const EMR_LINETO: u32 = 54;
const EMR_ARCTO: u32 = 55;
const EMR_POLYDRAW: u32 = 56;
const EMR_SETARCDIRECTION: u32 = 57;
const EMR_SETMITERLIMIT: u32 = 58;
const EMR_BEGINPATH: u32 = 59;
const EMR_ENDPATH: u32 = 60;
const EMR_CLOSEFIGURE: u32 = 61;
const EMR_FILLPATH: u32 = 62;
const EMR_STROKEANDFILLPATH: u32 = 63;
const EMR_STROKEPATH: u32 = 64;
const EMR_FLATTENPATH: u32 = 65;
const EMR_WIDENPATH: u32 = 66;
const EMR_SELECTCLIPPATH: u32 = 67;
const EMR_ABORTPATH: u32 = 68;
const EMR_GDICOMMENT: u32 = 70;
const EMR_FILLRGN: u32 = 71;
const EMR_FRAMERGN: u32 = 72;
const EMR_INVERTRGN: u32 = 73;
const EMR_PAINTRGN: u32 = 74;
const EMR_EXTSELECTCLIPRGN: u32 = 75;
const EMR_BITBLT: u32 = 76;
const EMR_STRETCHBLT: u32 = 77;
const EMR_MASKBLT: u32 = 78;
const EMR_PLGBLT: u32 = 79;
const EMR_SETDIBITSTODEVICE: u32 = 80;
const EMR_STRETCHDIBITS: u32 = 81;
const EMR_EXTCREATEFONTINDIRECTW: u32 = 82;
const EMR_EXTTEXTOUTA: u32 = 83;
const EMR_EXTTEXTOUTW: u32 = 84;
const EMR_POLYBEZIER16: u32 = 85;
const EMR_POLYGON16: u32 = 86;
const EMR_POLYLINE16: u32 = 87;
const EMR_POLYBEZIERTO16: u32 = 88;
const EMR_POLYLINETO16: u32 = 89;
const EMR_POLYPOLYLINE16: u32 = 90;
const EMR_POLYPOLYGON16: u32 = 91;
const EMR_POLYDRAW16: u32 = 92;
const EMR_CREATEMONOBRUSH: u32 = 93;
const EMR_CREATEDIBPATTERNBRUSHPT: u32 = 94;
const EMR_EXTCREATEPEN: u32 = 95;
const EMR_POLYTEXTOUTA: u32 = 96;
const EMR_POLYTEXTOUTW: u32 = 97;
const EMR_ALPHABLEND: u32 = 114;
const EMR_TRANSPARENTBLT: u32 = 116;
const EMR_GRADIENTFILL: u32 = 118;

const PS_STYLE_MASK: u32 = 0x0000_000F;
const PS_ENDCAP_MASK: u32 = 0x0000_0F00;
const PS_JOIN_MASK: u32 = 0x0000_F000;
const PS_GEOMETRIC: u32 = 0x0001_0000;

const ETO_GLYPH_INDEX: u32 = 0x0010;
const ETO_PDY: u32 = 0x2000;

const TA_UPDATECP: u32 = 1;
const TA_RIGHT: u32 = 2;
const TA_CENTER: u32 = 6;
const TA_BOTTOM: u32 = 8;
const TA_BASELINE: u32 = 24;

/// 对矢量重放没有影响、可以安全忽略的 EMF 记录。
const SILENT_RECORDS: &[u32] = &[
    13,  // EMR_SETBRUSHORGEX
    16,  // EMR_SETMAPPERFLAGS
    18,  // EMR_SETBKMODE
    21,  // EMR_SETSTRETCHBLTMODE
    23,  // EMR_SETCOLORADJUSTMENT
    25,  // EMR_SETBKCOLOR
    28,  // EMR_SETMETARGN
    48,  // EMR_SELECTPALETTE
    49,  // EMR_CREATEPALETTE
    50,  // EMR_SETPALETTEENTRIES
    51,  // EMR_RESIZEPALETTE
    52,  // EMR_REALIZEPALETTE
    70,  // EMR_GDICOMMENT
    98,  // EMR_SETICMMODE
    99,  // EMR_CREATECOLORSPACE
    100, // EMR_SETCOLORSPACE
    101, // EMR_DELETECOLORSPACE
    102, // EMR_GLSRECORD
    103, // EMR_GLSBOUNDEDRECORD
    104, // EMR_PIXELFORMAT
    111, // EMR_COLORCORRECTPALETTE
    121, // EMR_COLORMATCHTOTARGETW
    122, // EMR_CREATECOLORSPACEW
];

const R2_BLACK: u32 = 1;
const R2_NOP: u32 = 11;
const R2_WHITE: u32 = 16;

#[derive(Debug, Clone, Copy, Default)]
struct RectI {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[derive(Debug, Clone)]
struct EmfHeader {
    bounds: RectI,
    frame: RectI,
    device: (i32, i32),
    millimeters: (i32, i32),
    n_handles: u32,
    n_records: u32,
}

pub(crate) fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

pub(crate) fn i16_at(bytes: &[u8], offset: usize) -> Option<i16> {
    Some(i16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

pub(crate) fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

pub(crate) fn i32_at(bytes: &[u8], offset: usize) -> Option<i32> {
    Some(i32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn f32_at(bytes: &[u8], offset: usize) -> Option<f32> {
    Some(f32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn rect_at(bytes: &[u8], offset: usize) -> Option<RectI> {
    Some(RectI {
        left: i32_at(bytes, offset)?,
        top: i32_at(bytes, offset + 4)?,
        right: i32_at(bytes, offset + 8)?,
        bottom: i32_at(bytes, offset + 12)?,
    })
}

fn points16(bytes: &[u8], offset: usize, count: usize) -> Option<Vec<(f64, f64)>> {
    let end = offset.checked_add(count.checked_mul(4)?)?;
    if end > bytes.len() {
        return None;
    }
    let mut points = Vec::with_capacity(count);
    for i in 0..count {
        let x = i16_at(bytes, offset + i * 4)?;
        let y = i16_at(bytes, offset + i * 4 + 2)?;
        points.push((x as f64, y as f64));
    }
    Some(points)
}

fn points32(bytes: &[u8], offset: usize, count: usize) -> Option<Vec<(f64, f64)>> {
    let end = offset.checked_add(count.checked_mul(8)?)?;
    if end > bytes.len() {
        return None;
    }
    let mut points = Vec::with_capacity(count);
    for i in 0..count {
        let x = i32_at(bytes, offset + i * 8)?;
        let y = i32_at(bytes, offset + i * 8 + 4)?;
        points.push((x as f64, y as f64));
    }
    Some(points)
}

fn parse_header(bytes: &[u8]) -> Result<EmfHeader> {
    if bytes.len() < 88 {
        return Err(ConvertError::InvalidData("EMF 文件头不完整".into()));
    }
    if u32_at(bytes, 0) != Some(EMR_HEADER) {
        return Err(ConvertError::NotMetafile("缺少 EMF 文件头"));
    }
    let header_size = u32_at(bytes, 4).unwrap_or(0) as usize;
    if header_size < 88 || header_size > bytes.len() {
        return Err(ConvertError::InvalidData("EMF 文件头长度异常".into()));
    }
    if u32_at(bytes, 40) != Some(0x464D_4520) {
        return Err(ConvertError::NotMetafile("EMF 签名不匹配"));
    }
    let bounds =
        rect_at(bytes, 8).ok_or_else(|| ConvertError::InvalidData("缺少图形边界".into()))?;
    let frame =
        rect_at(bytes, 24).ok_or_else(|| ConvertError::InvalidData("缺少页面尺寸".into()))?;
    let n_handles = u16_at(bytes, 56).unwrap_or(0) as u32;
    let n_records = u32_at(bytes, 52).unwrap_or(0);
    let device = (
        i32_at(bytes, 72).unwrap_or(0),
        i32_at(bytes, 76).unwrap_or(0),
    );
    let millimeters = (
        i32_at(bytes, 80).unwrap_or(0),
        i32_at(bytes, 84).unwrap_or(0),
    );
    Ok(EmfHeader {
        bounds,
        frame,
        device,
        millimeters,
        n_handles,
        n_records,
    })
}

#[derive(Debug, Clone)]
struct Mapping {
    mode: u32,
    window_ext: (f64, f64),
    window_org: (f64, f64),
    viewport_ext: (f64, f64),
    viewport_org: (f64, f64),
}

impl Default for Mapping {
    fn default() -> Self {
        Self {
            mode: 1,
            window_ext: (1.0, 1.0),
            window_org: (0.0, 0.0),
            viewport_ext: (1.0, 1.0),
            viewport_org: (0.0, 0.0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PenWidth {
    Cosmetic,
    Logical,
}

#[derive(Debug, Clone)]
pub(crate) enum DashPattern {
    Solid,
    DevicePx(Vec<f64>),
    Logical(Vec<f64>),
}

#[derive(Debug, Clone)]
pub(crate) struct Pen {
    pub(crate) color: Rgb,
    pub(crate) width: PenWidth,
    pub(crate) width_logical: f64,
    pub(crate) dash: DashPattern,
    pub(crate) cap: LineCap,
    pub(crate) join: LineJoin,
}

#[derive(Debug, Clone)]
enum Brush {
    Solid(Rgb),
    Hatch(Rgb),
    Pattern,
    Null,
}

#[derive(Debug, Clone)]
struct FontDef {
    height: i32,
    /// lfEscapement，单位为 0.1 度，逆时针为正。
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
            family: "Segoe UI".into(),
        }
    }
}

#[derive(Debug, Clone)]
struct DcState {
    world: Matrix,
    mapping: Mapping,
    pen: Option<Pen>,
    brush: Brush,
    font: FontDef,
    text_color: Rgb,
    text_align: u32,
    fill_rule: FillRule,
    rop2: u32,
    arc_clockwise: bool,
    miter_limit: f64,
    current_pos: (f64, f64),
    pos_valid: bool,
    /// 当前裁剪区域（毫米坐标，已合并世界变换/映射/设备换算）；
    /// None 表示未设置裁剪（整页范围）。随 SaveDC/RestoreDC 一起保存和恢复。
    clip: Option<Bounds>,
}

impl Default for DcState {
    fn default() -> Self {
        Self {
            world: Matrix::IDENTITY,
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
            text_align: 0,
            fill_rule: FillRule::EvenOdd,
            rop2: 13,
            arc_clockwise: false,
            miter_limit: 10.0,
            current_pos: (0.0, 0.0),
            pos_valid: false,
            clip: None,
        }
    }
}

#[derive(Debug, Clone)]
enum GdiObject {
    Pen(Option<Pen>),
    Brush(Brush),
    Font(FontDef),
}

/// 解析 EMF 字节并生成中间绘图场景。
pub fn parse_emf(bytes: &[u8]) -> Result<Drawing> {
    let header = parse_header(bytes)?;
    let mut player = Player::new(header);
    player.play(bytes);
    Ok(player.finish())
}

struct Player {
    header: EmfHeader,
    device_to_page: Matrix,
    device_px_mm: f64,
    page_width_mm: f64,
    page_height_mm: f64,
    dc: DcState,
    saved_dc: Vec<DcState>,
    objects: HashMap<u32, GdiObject>,
    current_path: Option<Path>,
    in_path_bracket: bool,
    path_needs_move: bool,
    items: Vec<Item>,
    stats: ParseStats,
    warnings: Vec<String>,
    fallback_texts: u32,
    has_emf_plus: bool,
    noted: Vec<String>,
}

impl Player {
    fn new(header: EmfHeader) -> Self {
        let (device_to_page, page_width_mm, page_height_mm, device_px_mm) = device_mapping(&header);
        Self {
            header,
            device_to_page,
            device_px_mm,
            page_width_mm,
            page_height_mm,
            dc: DcState::default(),
            saved_dc: Vec::new(),
            objects: HashMap::new(),
            current_path: None,
            in_path_bracket: false,
            path_needs_move: true,
            items: Vec::new(),
            stats: ParseStats::default(),
            warnings: Vec::new(),
            fallback_texts: 0,
            has_emf_plus: false,
            noted: Vec::new(),
        }
    }

    fn finish(self) -> Drawing {
        let mut warnings = self.warnings;
        if self.has_emf_plus && self.items.is_empty() {
            warnings.push(
                "图形只包含 EMF+ 记录，当前版本无法解析；可尝试在 CAD 中改用 EMF 或 WMF 复制。"
                    .into(),
            );
        }
        if self.fallback_texts > 0 {
            warnings.push(format!(
                "有 {} 处文字未能转为轮廓，已保留为 SVG 文本，显示效果取决于目标电脑字体。",
                self.fallback_texts
            ));
        }
        if !self.header.n_handles.eq(&0) && self.stats.records < self.header.n_records / 2 {
            warnings.push("图元文件记录不完整，转换结果可能缺少内容。".into());
        }
        Drawing {
            source: SourceKind::Emf,
            page_width_mm: self.page_width_mm,
            page_height_mm: self.page_height_mm,
            items: self.items,
            stats: self.stats,
            warnings,
            fallback_texts: self.fallback_texts,
        }
    }

    fn play(&mut self, bytes: &[u8]) {
        const MAX_EMF_RECORDS: usize = 500_000;
        let mut offset = 0usize;
        let mut record_count = 0usize;
        while offset + 8 <= bytes.len() {
            if record_count >= MAX_EMF_RECORDS {
                break;
            }
            record_count += 1;
            let Some(kind) = u32_at(bytes, offset) else {
                break;
            };
            let Some(size) = u32_at(bytes, offset + 4) else {
                break;
            };
            let size = size as usize;
            let Some(end) = offset.checked_add(size) else {
                self.stats.skipped_records += 1;
                break;
            };
            if size < 8 || size % 4 != 0 || end > bytes.len() {
                self.stats.skipped_records += 1;
                break;
            }
            let record = &bytes[offset..end];
            self.stats.records += 1;
            if kind == EMR_EOF {
                break;
            }
            if self.handle_record(kind, record).is_none() {
                self.stats.skipped_records += 1;
            }
            offset = end;
        }
        if self.stats.skipped_records > 0 {
            self.warnings.push(format!(
                "有 {} 条记录无法解析，已跳过。",
                self.stats.skipped_records
            ));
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

    fn effective(&self) -> Matrix {
        // 逻辑坐标依次经过：世界变换 → 映射模式 → 设备像素到毫米。
        // 注意 `a.then(b)` 表示矩阵乘积 a·b，先作用的是 b。
        self.device_to_page
            .then(self.mapping_matrix())
            .then(self.dc.world)
    }

    fn mapping_matrix(&self) -> Matrix {
        let m = &self.dc.mapping;
        let wx = if m.window_ext.0.abs() < 1e-12 {
            1.0
        } else {
            m.window_ext.0
        };
        let wy = if m.window_ext.1.abs() < 1e-12 {
            1.0
        } else {
            m.window_ext.1
        };
        let sx = m.viewport_ext.0 / wx;
        let sy = m.viewport_ext.1 / wy;
        Matrix::new(
            sx,
            0.0,
            0.0,
            sy,
            m.viewport_org.0 - m.window_org.0 * sx,
            m.viewport_org.1 - m.window_org.1 * sy,
        )
    }

    fn default_extents(&self, mode: u32) -> ((f64, f64), (f64, f64)) {
        let dev = if self.header.device.0 > 0 && self.header.device.1 > 0 {
            (self.header.device.0 as f64, self.header.device.1 as f64)
        } else {
            (1280.0, 800.0)
        };
        let mm = if self.header.millimeters.0 > 0 && self.header.millimeters.1 > 0 {
            (
                self.header.millimeters.0 as f64,
                self.header.millimeters.1 as f64,
            )
        } else {
            (dev.0 * 25.4 / 96.0, dev.1 * 25.4 / 96.0)
        };
        match mode {
            2 => ((mm.0 * 10.0, mm.1 * 10.0), (dev.0, -dev.1)),
            3 => ((mm.0 * 100.0, mm.1 * 100.0), (dev.0, -dev.1)),
            4 => (
                (mm.0 * 1000.0 / 254.0, mm.1 * 1000.0 / 254.0),
                (dev.0, -dev.1),
            ),
            5 => (
                (mm.0 * 10000.0 / 254.0, mm.1 * 10000.0 / 254.0),
                (dev.0, -dev.1),
            ),
            6 => (
                (mm.0 * 14400.0 / 254.0, mm.1 * 14400.0 / 254.0),
                (dev.0, -dev.1),
            ),
            7 | 8 => ((mm.0 * 10.0, mm.1 * 10.0), (dev.0, -dev.1)),
            _ => ((1.0, 1.0), (1.0, 1.0)),
        }
    }

    fn set_map_mode(&mut self, mode: u32) {
        if !(1..=8).contains(&mode) {
            return;
        }
        self.dc.mapping.mode = mode;
        let (window, viewport) = self.default_extents(mode);
        self.dc.mapping.window_ext = window;
        self.dc.mapping.viewport_ext = viewport;
    }

    fn handle_record(&mut self, kind: u32, rec: &[u8]) -> Option<()> {
        match kind {
            EMR_HEADER | EMR_EOF => {}
            EMR_POLYBEZIER | EMR_POLYBEZIER16 => {
                let wide16 = kind == EMR_POLYBEZIER16;
                let count = u32_at(rec, 24)? as usize;
                if count < 4 {
                    return Some(());
                }
                let points = if wide16 {
                    points16(rec, 28, count)?
                } else {
                    points32(rec, 28, count)?
                };
                self.draw_bezier(&points, false);
            }
            EMR_POLYBEZIERTO | EMR_POLYBEZIERTO16 => {
                let wide16 = kind == EMR_POLYBEZIERTO16;
                let count = u32_at(rec, 24)? as usize;
                if count < 3 {
                    return Some(());
                }
                let points = if wide16 {
                    points16(rec, 28, count)?
                } else {
                    points32(rec, 28, count)?
                };
                self.draw_bezier(&points, true);
            }
            EMR_POLYLINE | EMR_POLYLINE16 | EMR_POLYLINETO | EMR_POLYLINETO16 => {
                let wide16 = matches!(kind, EMR_POLYLINE16 | EMR_POLYLINETO16);
                let to_current = matches!(kind, EMR_POLYLINETO | EMR_POLYLINETO16);
                let count = u32_at(rec, 24)? as usize;
                let points = if wide16 {
                    points16(rec, 28, count)?
                } else {
                    points32(rec, 28, count)?
                };
                self.draw_polyline(&points, to_current);
            }
            EMR_POLYGON | EMR_POLYGON16 => {
                let wide16 = kind == EMR_POLYGON16;
                let count = u32_at(rec, 24)? as usize;
                let points = if wide16 {
                    points16(rec, 28, count)?
                } else {
                    points32(rec, 28, count)?
                };
                self.draw_polygon(&points);
            }
            EMR_POLYPOLYLINE | EMR_POLYPOLYLINE16 | EMR_POLYPOLYGON | EMR_POLYPOLYGON16 => {
                let wide16 = matches!(kind, EMR_POLYPOLYLINE16 | EMR_POLYPOLYGON16);
                let polygon = matches!(kind, EMR_POLYPOLYGON | EMR_POLYPOLYGON16);
                let n_polys = u32_at(rec, 24)? as usize;
                let total = u32_at(rec, 28)? as usize;
                if n_polys > 1_000_000 || total > 5_000_000 {
                    return None;
                }
                let counts_bytes = n_polys.checked_mul(4)?;
                let points_offset = 32usize.checked_add(counts_bytes)?;
                if points_offset > rec.len() {
                    return None;
                }
                let mut counts = Vec::with_capacity(n_polys);
                for i in 0..n_polys {
                    counts.push(u32_at(rec, 32 + i * 4)? as usize);
                }
                let points = if wide16 {
                    points16(rec, points_offset, total)?
                } else {
                    points32(rec, points_offset, total)?
                };
                self.draw_polypoly(&counts, &points, polygon);
            }
            EMR_SETWINDOWEXTEX => {
                self.dc.mapping.window_ext = (i32_at(rec, 8)? as f64, i32_at(rec, 12)? as f64);
            }
            EMR_SETWINDOWORGEX => {
                self.dc.mapping.window_org = (i32_at(rec, 8)? as f64, i32_at(rec, 12)? as f64);
            }
            EMR_SETVIEWPORTEXTEX => {
                self.dc.mapping.viewport_ext = (i32_at(rec, 8)? as f64, i32_at(rec, 12)? as f64);
            }
            EMR_SETVIEWPORTORGEX => {
                self.dc.mapping.viewport_org = (i32_at(rec, 8)? as f64, i32_at(rec, 12)? as f64);
            }
            EMR_SCALEWINDOWEXTEX => {
                let xn = i32_at(rec, 8)? as f64;
                let xd = i32_at(rec, 12)? as f64;
                let yn = i32_at(rec, 16)? as f64;
                let yd = i32_at(rec, 20)? as f64;
                if xd != 0.0 {
                    self.dc.mapping.window_ext.0 *= xn / xd;
                }
                if yd != 0.0 {
                    self.dc.mapping.window_ext.1 *= yn / yd;
                }
            }
            EMR_SCALEVIEWPORTEXTEX => {
                let xn = i32_at(rec, 8)? as f64;
                let xd = i32_at(rec, 12)? as f64;
                let yn = i32_at(rec, 16)? as f64;
                let yd = i32_at(rec, 20)? as f64;
                if xd != 0.0 {
                    self.dc.mapping.viewport_ext.0 *= xn / xd;
                }
                if yd != 0.0 {
                    self.dc.mapping.viewport_ext.1 *= yn / yd;
                }
            }
            EMR_SETMAPMODE => {
                self.set_map_mode(u32_at(rec, 8)?);
            }
            EMR_SETPOLYFILLMODE => {
                self.dc.fill_rule = match u32_at(rec, 8)? {
                    2 => FillRule::NonZero,
                    _ => FillRule::EvenOdd,
                };
            }
            EMR_SETROP2 => {
                self.dc.rop2 = u32_at(rec, 8)?;
            }
            EMR_SETTEXTALIGN => {
                self.dc.text_align = u32_at(rec, 8)?;
            }
            EMR_SETTEXTCOLOR => {
                self.dc.text_color = Rgb::from_colorref(u32_at(rec, 8)? & 0x00FF_FFFF);
            }
            EMR_SETMITERLIMIT => {
                let limit = f32_at(rec, 8)? as f64;
                if limit.is_finite() && limit > 0.0 {
                    self.dc.miter_limit = limit;
                }
            }
            EMR_SETARCDIRECTION => {
                self.dc.arc_clockwise = u32_at(rec, 8)? == 2;
            }
            EMR_SAVEDC => {
                const MAX_DC_DEPTH: usize = 256;
                if self.saved_dc.len() < MAX_DC_DEPTH {
                    self.saved_dc.push(self.dc.clone());
                }
            }
            EMR_RESTOREDC => {
                let relative = i32_at(rec, 8)?;
                if relative < 0 {
                    let steps = relative.unsigned_abs() as usize;
                    if steps > 0 && steps <= self.saved_dc.len() {
                        for _ in 0..steps - 1 {
                            self.saved_dc.pop();
                        }
                        if let Some(state) = self.saved_dc.pop() {
                            self.dc = state;
                        }
                    }
                } else if relative > 0 {
                    let index = (relative - 1) as usize;
                    if index < self.saved_dc.len() {
                        self.dc = self.saved_dc[index].clone();
                        self.saved_dc.truncate(index + 1);
                    }
                }
            }
            EMR_SETWORLDTRANSFORM => {
                let m = Matrix::new(
                    f32_at(rec, 8)? as f64,
                    f32_at(rec, 12)? as f64,
                    f32_at(rec, 16)? as f64,
                    f32_at(rec, 20)? as f64,
                    f32_at(rec, 24)? as f64,
                    f32_at(rec, 28)? as f64,
                );
                if matrix_is_valid(m) {
                    self.dc.world = m;
                }
            }
            EMR_MODIFYWORLDTRANSFORM => {
                let xform = Matrix::new(
                    f32_at(rec, 8)? as f64,
                    f32_at(rec, 12)? as f64,
                    f32_at(rec, 16)? as f64,
                    f32_at(rec, 20)? as f64,
                    f32_at(rec, 24)? as f64,
                    f32_at(rec, 28)? as f64,
                );
                let mode = u32_at(rec, 32)?;
                if mode == 1 {
                    self.dc.world = Matrix::IDENTITY;
                } else if matrix_is_valid(xform) {
                    let next = match mode {
                        2 => xform.then(self.dc.world),
                        3 => self.dc.world.then(xform),
                        _ => xform,
                    };
                    if matrix_is_valid(next) {
                        self.dc.world = next;
                    }
                }
            }
            EMR_SELECTOBJECT => {
                self.select_object(u32_at(rec, 8)?);
            }
            EMR_CREATEPEN => {
                let index = u32_at(rec, 8)?;
                let style = u32_at(rec, 12)?;
                let width = i32_at(rec, 16)? as f64;
                let color = Rgb::from_colorref(u32_at(rec, 24)? & 0x00FF_FFFF);
                let pen = make_pen(style, width, color, &[]);
                self.objects.insert(index, GdiObject::Pen(pen));
            }
            EMR_CREATEBRUSHINDIRECT => {
                let index = u32_at(rec, 8)?;
                let style = u32_at(rec, 12)?;
                let color = Rgb::from_colorref(u32_at(rec, 16)? & 0x00FF_FFFF);
                let brush = match style {
                    1 => Brush::Null,
                    2 => Brush::Hatch(color),
                    0 => Brush::Solid(color),
                    _ => Brush::Pattern,
                };
                self.objects.insert(index, GdiObject::Brush(brush));
            }
            EMR_EXTCREATEPEN => {
                let index = u32_at(rec, 8)?;
                let style = u32_at(rec, 28)?;
                let width = u32_at(rec, 32)? as f64;
                let color = Rgb::from_colorref(u32_at(rec, 40)? & 0x00FF_FFFF);
                let n_entries = u32_at(rec, 48)? as usize;
                let mut entries = Vec::new();
                for i in 0..n_entries.min(1024) {
                    if let Some(entry) = u32_at(rec, 52 + i * 4) {
                        entries.push(entry as f64);
                    } else {
                        break;
                    }
                }
                let pen = make_pen(style, width, color, &entries);
                self.objects.insert(index, GdiObject::Pen(pen));
            }
            EMR_DELETEOBJECT => {
                if let Some(index) = u32_at(rec, 8) {
                    self.objects.remove(&(index & 0x7FFF_FFFF));
                }
            }
            EMR_EXTCREATEFONTINDIRECTW => {
                let index = u32_at(rec, 8)?;
                let font = parse_font(rec)?;
                self.objects.insert(index, GdiObject::Font(font));
            }
            EMR_CREATEMONOBRUSH | EMR_CREATEDIBPATTERNBRUSHPT => {
                if let Some(index) = u32_at(rec, 8) {
                    self.objects.insert(index, GdiObject::Brush(Brush::Pattern));
                }
            }
            EMR_MOVETOEX => {
                let point = (i32_at(rec, 8)? as f64, i32_at(rec, 12)? as f64);
                self.dc.current_pos = point;
                self.dc.pos_valid = true;
                if self.in_path_bracket {
                    let mapped = self.map_point(point);
                    if let Some(path) = self.current_path.as_mut() {
                        path.move_to(mapped.0, mapped.1);
                    }
                    self.path_needs_move = false;
                }
            }
            EMR_LINETO => {
                let to = (i32_at(rec, 8)? as f64, i32_at(rec, 12)? as f64);
                let from = if self.dc.pos_valid {
                    self.dc.current_pos
                } else {
                    (0.0, 0.0)
                };
                self.dc.current_pos = to;
                self.dc.pos_valid = true;
                self.line_to(from, to);
            }
            EMR_RECTANGLE => {
                let rect = rect_at(rec, 8)?;
                let path = logical_rect(
                    rect.left as f64,
                    rect.top as f64,
                    rect.right as f64,
                    rect.bottom as f64,
                );
                self.commit_filled(&path);
            }
            EMR_ELLIPSE => {
                let rect = rect_at(rec, 8)?;
                let path = logical_ellipse(
                    rect.left as f64,
                    rect.top as f64,
                    rect.right as f64,
                    rect.bottom as f64,
                );
                self.commit_filled(&path);
            }
            EMR_ROUNDRECT => {
                let rect = rect_at(rec, 8)?;
                let corner = (i32_at(rec, 24)? as f64, i32_at(rec, 28)? as f64);
                let path = logical_round_rect(
                    rect.left as f64,
                    rect.top as f64,
                    rect.right as f64,
                    rect.bottom as f64,
                    corner.0,
                    corner.1,
                );
                self.commit_filled(&path);
            }
            EMR_ARC | EMR_CHORD | EMR_PIE => {
                let rect = rect_at(rec, 8)?;
                let start = (i32_at(rec, 24)? as f64, i32_at(rec, 28)? as f64);
                let end = (i32_at(rec, 32)? as f64, i32_at(rec, 36)? as f64);
                self.draw_arc(kind, rect, start, end);
            }
            EMR_ARCTO => {
                let rect = rect_at(rec, 8)?;
                let start = (i32_at(rec, 24)? as f64, i32_at(rec, 28)? as f64);
                let end = (i32_at(rec, 32)? as f64, i32_at(rec, 36)? as f64);
                self.draw_arcto(rect, start, end);
            }
            EMR_ANGLEARC => {
                let center = (i32_at(rec, 8)? as f64, i32_at(rec, 12)? as f64);
                let radius = u32_at(rec, 16)? as f64;
                let start = f32_at(rec, 20)? as f64;
                let sweep = f32_at(rec, 24)? as f64;
                self.draw_angle_arc(center, radius, start, sweep);
            }
            EMR_POLYDRAW | EMR_POLYDRAW16 => {
                let wide16 = kind == EMR_POLYDRAW16;
                let count = u32_at(rec, 24)? as usize;
                let (points, types_offset) = if wide16 {
                    (points16(rec, 28, count)?, 28 + count * 4)
                } else {
                    (points32(rec, 28, count)?, 28 + count * 8)
                };
                if types_offset + count > rec.len() {
                    return None;
                }
                let types = &rec[types_offset..types_offset + count];
                let subpaths = logical_polydraw(&points, types);
                for (path, closed) in subpaths {
                    if closed {
                        self.commit_filled(&path);
                    } else {
                        self.commit_stroke(&path);
                    }
                }
            }
            EMR_BEGINPATH => {
                self.current_path = Some(Path::new());
                self.in_path_bracket = true;
                self.path_needs_move = true;
            }
            EMR_ENDPATH => {
                self.in_path_bracket = false;
            }
            EMR_CLOSEFIGURE => {
                if self.in_path_bracket {
                    if let Some(path) = self.current_path.as_mut() {
                        path.close();
                    }
                    self.path_needs_move = true;
                }
            }
            EMR_FILLPATH | EMR_STROKEANDFILLPATH | EMR_STROKEPATH => {
                let Some(path) = self.current_path.take() else {
                    return Some(());
                };
                self.in_path_bracket = false;
                self.path_needs_move = true;
                let fill = if kind == EMR_STROKEPATH {
                    None
                } else {
                    self.current_fill()
                };
                let stroke = if kind == EMR_FILLPATH {
                    None
                } else {
                    self.current_stroke(self.effective())
                };
                let rule = self.dc.fill_rule;
                self.push_shape(path, fill, stroke, rule);
            }
            EMR_FLATTENPATH | EMR_WIDENPATH => {}
            EMR_ABORTPATH => {
                self.current_path = None;
                self.in_path_bracket = false;
                self.path_needs_move = true;
            }
            EMR_INTERSECTCLIPRECT => {
                let rect = rect_at(rec, 8)?;
                let bounds = self.rect_to_mm(rect);
                self.intersect_clip(bounds);
            }
            EMR_EXTSELECTCLIPRGN => {
                self.ext_select_clip_rgn(rec);
            }
            EMR_SELECTCLIPPATH => {
                let mode = u32_at(rec, 8).unwrap_or(5);
                self.select_clip_path(mode);
            }
            EMR_EXCLUDECLIPRECT => {
                let rect = rect_at(rec, 8)?;
                let bounds = self.rect_to_mm(rect);
                self.exclude_clip(bounds);
            }
            EMR_OFFSETCLIPRGN => {
                let dx = i32_at(rec, 8)? as f64;
                let dy = i32_at(rec, 12)? as f64;
                self.offset_clip(dx, dy);
            }
            EMR_SETPIXELV => {
                let point = (i32_at(rec, 8)? as f64, i32_at(rec, 12)? as f64);
                let color = Rgb::from_colorref(u32_at(rec, 16)? & 0x00FF_FFFF);
                self.draw_pixel(point, color);
            }
            EMR_EXTTEXTOUTA | EMR_EXTTEXTOUTW => {
                self.draw_text(rec, kind == EMR_EXTTEXTOUTW);
            }
            EMR_POLYTEXTOUTA | EMR_POLYTEXTOUTW => {
                self.note_unsupported("PolyTextOut 文字");
            }
            EMR_GDICOMMENT => {
                if rec.get(12..16) == Some(b"EMF+") {
                    self.has_emf_plus = true;
                }
            }
            EMR_BITBLT
            | EMR_STRETCHBLT
            | EMR_MASKBLT
            | EMR_PLGBLT
            | EMR_SETDIBITSTODEVICE
            | EMR_STRETCHDIBITS
            | EMR_ALPHABLEND
            | EMR_TRANSPARENTBLT => {
                self.note_once("嵌入位图");
            }
            EMR_FILLRGN | EMR_FRAMERGN | EMR_INVERTRGN | EMR_PAINTRGN => {
                self.note_once("区域填充");
            }
            EMR_GRADIENTFILL => {
                self.note_once("渐变填充");
            }
            _ => {
                if !SILENT_RECORDS.contains(&kind) {
                    self.note_unsupported(&format!("EMF 记录 #{kind}"));
                }
            }
        }
        Some(())
    }

    fn select_object(&mut self, handle: u32) {
        if handle & 0x8000_0000 != 0 {
            self.select_stock(handle & 0x7FFF_FFFF);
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

    fn select_stock(&mut self, id: u32) {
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

    fn map_point(&self, point: (f64, f64)) -> (f64, f64) {
        self.effective().apply(point.0, point.1)
    }

    fn current_fill(&self) -> Option<Paint> {
        match &self.dc.brush {
            Brush::Solid(color) => Some(Paint::solid(*color)),
            Brush::Hatch(color) => Some(Paint {
                color: *color,
                opacity: 0.28,
                ink: false,
            }),
            Brush::Pattern => None,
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
            PenWidth::Cosmetic => self.device_px_mm,
            PenWidth::Logical => {
                let scaled = pen.width_logical.abs() * effective.mean_scale();
                if scaled > 1e-9 {
                    scaled
                } else {
                    self.device_px_mm
                }
            }
        };
        let dash_mm = match &pen.dash {
            DashPattern::Solid => Vec::new(),
            DashPattern::DevicePx(values) => values.iter().map(|v| v * self.device_px_mm).collect(),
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
            miter_limit: self.dc.miter_limit,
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
            clip: self.dc.clip,
        }));
    }

    // ---------------------------------------------------------------------
    // 裁剪区域（clip region）
    // ---------------------------------------------------------------------

    /// 把逻辑坐标矩形按当前变换换算成毫米包围盒（旋转时取外接矩形）。
    fn rect_to_mm(&self, rect: RectI) -> Bounds {
        transform_bounds(
            self.effective(),
            rect.left as f64,
            rect.top as f64,
            rect.right as f64,
            rect.bottom as f64,
        )
    }

    /// 用新区域与当前裁剪区域求交（RGN_AND / IntersectClipRect）。
    fn intersect_clip(&mut self, bounds: Bounds) {
        self.dc.clip = Some(match self.dc.clip {
            Some(current) => current.intersect(bounds),
            None => bounds,
        });
    }

    /// 按 GDI 区域组合模式应用一个矩形裁剪区域。
    fn apply_clip_mode(&mut self, mode: u32, bounds: Bounds) {
        match mode {
            // RGN_AND：精确求交。
            1 => self.intersect_clip(bounds),
            // RGN_OR：多个矩形无法用单个矩形精确表示，退化为外接矩形。
            2 => {
                if let Some(current) = self.dc.clip.as_mut() {
                    current.union(bounds);
                } else {
                    self.dc.clip = Some(bounds);
                }
            }
            // RGN_XOR：对称差同样退化为外接矩形。
            3 => {
                if let Some(current) = self.dc.clip.as_mut() {
                    current.union(bounds);
                } else {
                    self.dc.clip = Some(bounds);
                }
            }
            // RGN_DIFF：用最大剩余子矩形近似矩形差。
            4 => self.exclude_clip(bounds),
            // RGN_COPY（5）及其他：直接替换为当前区域。
            _ => self.dc.clip = Some(bounds),
        }
    }

    /// EMR_EXTSELECTCLIPRGN：读取 RgnData（RGNDATA 头 + 矩形数组）。
    /// cbRgnData 为 0 或矩形数为 0 时取消裁剪（恢复默认整页区域）。
    fn ext_select_clip_rgn(&mut self, rec: &[u8]) {
        let Some(cb) = u32_at(rec, 8) else { return };
        let mode = u32_at(rec, 12).unwrap_or(5);
        if cb == 0 {
            self.dc.clip = None;
            return;
        }
        let len = cb as usize;
        let Some(end) = 16usize.checked_add(len) else {
            self.note_once("裁剪区域（clip）");
            return;
        };
        if end > rec.len() {
            self.note_once("裁剪区域（clip）");
            return;
        }
        let data = &rec[16..end];
        // RGNDATAHEADER：dwSize(0) iType(4) nCount(8) nRgnSize(12) rcBound(16..32)
        let header_size = u32_at(data, 0).unwrap_or(0);
        let kind = u32_at(data, 4).unwrap_or(0);
        let count = u32_at(data, 8).unwrap_or(0);
        if count == 0 {
            self.dc.clip = None;
            return;
        }
        if kind != 1 || header_size < 32 {
            // 非矩形列表（如路径区域）：按外接矩形近似（仅真正复杂的情形才提示）。
            if let Some(bound) = rect_at(data, 16) {
                let bounds = self.rect_to_mm(bound);
                self.apply_clip_mode(mode, bounds);
            } else {
                self.note_once("复杂裁剪区域（clip）");
            }
            return;
        }
        // RDH_RECTANGLES：单个矩形用该矩形；多个矩形退化为 rcBound 外接矩形。
        let rect = if count == 1 && data.len() >= 48 {
            rect_at(data, 32).or_else(|| rect_at(data, 16))
        } else {
            rect_at(data, 16)
        };
        let Some(rect) = rect else {
            self.note_once("复杂裁剪区域（clip）");
            return;
        };
        let bounds = self.rect_to_mm(rect);
        self.apply_clip_mode(mode, bounds);
    }

    /// EMR_SELECTCLIPPATH：用当前路径包围盒作为裁剪区域，并结束路径括号。
    fn select_clip_path(&mut self, mode: u32) {
        let path = self.current_path.take();
        self.in_path_bracket = false;
        self.path_needs_move = true;
        let Some(bounds) = path.and_then(|path| path.bounds) else {
            return;
        };
        self.apply_clip_mode(mode, bounds);
    }

    /// EMR_EXCLUDECLIPRECT：从当前裁剪区域中排除矩形，用最大剩余矩形近似。
    fn exclude_clip(&mut self, cut: Bounds) {
        let current = self
            .dc
            .clip
            .unwrap_or_else(|| Bounds::new(0.0, 0.0, self.page_width_mm, self.page_height_mm));
        if current.is_empty() {
            return;
        }
        if cut.is_empty()
            || cut.max_x <= current.min_x
            || cut.min_x >= current.max_x
            || cut.max_y <= current.min_y
            || cut.min_y >= current.max_y
        {
            // 排除区与当前裁剪区不相交：保持不变。
            self.dc.clip = Some(current);
            return;
        }
        if cut.contains_bounds(current) {
            self.dc.clip = Some(Bounds::from_point(current.min_x, current.min_y));
            return;
        }
        // 最多 4 个候选子矩形，取面积最大的一个作为近似裁剪区。
        let mut best: Option<Bounds> = None;
        let mut consider = |b: Bounds| {
            if b.is_empty() {
                return;
            }
            if best
                .map(|old| b.width() * b.height() > old.width() * old.height())
                .unwrap_or(true)
            {
                best = Some(b);
            }
        };
        if cut.min_y > current.min_y {
            consider(Bounds {
                min_x: current.min_x,
                min_y: current.min_y,
                max_x: current.max_x,
                max_y: cut.min_y.min(current.max_y),
            });
        }
        if cut.max_y < current.max_y {
            consider(Bounds {
                min_x: current.min_x,
                min_y: cut.max_y.max(current.min_y),
                max_x: current.max_x,
                max_y: current.max_y,
            });
        }
        if cut.min_x > current.min_x {
            consider(Bounds {
                min_x: current.min_x,
                min_y: current.min_y,
                max_x: cut.min_x.min(current.max_x),
                max_y: current.max_y,
            });
        }
        if cut.max_x < current.max_x {
            consider(Bounds {
                min_x: cut.max_x.max(current.min_x),
                min_y: current.min_y,
                max_x: current.max_x,
                max_y: current.max_y,
            });
        }
        self.dc.clip =
            Some(best.unwrap_or_else(|| Bounds::from_point(current.min_x, current.min_y)));
    }

    /// EMR_OFFSETCLIPRGN：按逻辑坐标偏移量平移当前裁剪矩形。
    fn offset_clip(&mut self, dx: f64, dy: f64) {
        if self.dc.clip.is_none() {
            return;
        }
        let (vx, vy) = self.effective().apply_vec(dx, dy);
        let Some(clip) = self.dc.clip.as_mut() else {
            return;
        };
        clip.min_x += vx;
        clip.max_x += vx;
        clip.min_y += vy;
        clip.max_y += vy;
    }

    /// 把逻辑坐标中的路径转换成毫米坐标后提交；在路径括号内则追加到当前路径。
    fn commit_filled(&mut self, logical: &Path) {
        let matrix = self.effective();
        let path = logical.transformed(matrix);
        if self.in_path_bracket {
            if let Some(current) = self.current_path.as_mut() {
                current.append(&path);
            }
            self.path_needs_move = true;
            return;
        }
        let fill = self.current_fill();
        let stroke = self.current_stroke(matrix);
        let rule = self.dc.fill_rule;
        self.push_shape(path, fill, stroke, rule);
    }

    fn commit_stroke(&mut self, logical: &Path) {
        let matrix = self.effective();
        let path = logical.transformed(matrix);
        if self.in_path_bracket {
            if let Some(current) = self.current_path.as_mut() {
                current.append(&path);
            }
            self.path_needs_move = true;
            return;
        }
        let stroke = self.current_stroke(matrix);
        self.push_shape(path, None, stroke, FillRule::NonZero);
    }

    fn append_line(&mut self, from: (f64, f64), to: (f64, f64)) {
        if self.in_path_bracket {
            let matrix = self.effective();
            if let Some(path) = self.current_path.as_mut() {
                if self.path_needs_move {
                    let p = matrix.apply(from.0, from.1);
                    path.move_to(p.0, p.1);
                    self.path_needs_move = false;
                }
                let p = matrix.apply(to.0, to.1);
                path.line_to(p.0, p.1);
            }
            return;
        }
        let matrix = self.effective();
        let mut path = Path::new();
        let a = matrix.apply(from.0, from.1);
        let b = matrix.apply(to.0, to.1);
        path.move_to(a.0, a.1);
        path.line_to(b.0, b.1);
        let stroke = self.current_stroke(matrix);
        self.push_shape(path, None, stroke, FillRule::NonZero);
    }

    fn line_to(&mut self, from: (f64, f64), to: (f64, f64)) {
        self.append_line(from, to);
    }

    fn draw_polyline(&mut self, points: &[(f64, f64)], to_current: bool) {
        if points.is_empty() {
            return;
        }
        if self.in_path_bracket {
            let matrix = self.effective();
            if let Some(path) = self.current_path.as_mut() {
                // 折线总是开始一个新的子路径：POLYLINETO 从当前点开始，POLYLINE 从首点开始。
                let start = if to_current {
                    if self.dc.pos_valid {
                        self.dc.current_pos
                    } else {
                        (0.0, 0.0)
                    }
                } else {
                    points[0]
                };
                let p = matrix.apply(start.0, start.1);
                path.move_to(p.0, p.1);
                for point in points {
                    let p = matrix.apply(point.0, point.1);
                    path.line_to(p.0, p.1);
                }
                self.path_needs_move = false;
            }
        } else {
            let matrix = self.effective();
            let mut path = Path::new();
            if to_current {
                let current = if self.dc.pos_valid {
                    self.dc.current_pos
                } else {
                    (0.0, 0.0)
                };
                let p = matrix.apply(current.0, current.1);
                path.move_to(p.0, p.1);
            } else {
                let p = matrix.apply(points[0].0, points[0].1);
                path.move_to(p.0, p.1);
            }
            for point in points {
                let p = matrix.apply(point.0, point.1);
                path.line_to(p.0, p.1);
            }
            let stroke = self.current_stroke(matrix);
            self.push_shape(path, None, stroke, FillRule::NonZero);
        }
        if to_current {
            self.dc.current_pos = *points.last().unwrap();
            self.dc.pos_valid = true;
        }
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

    fn draw_polypoly(&mut self, counts: &[usize], points: &[(f64, f64)], polygon: bool) {
        let mut logical = Path::new();
        let mut cursor = 0usize;
        for &count in counts {
            let Some(end) = cursor.checked_add(count) else {
                break;
            };
            if count == 0 || end > points.len() {
                break;
            }
            let sub = &points[cursor..end];
            cursor = end;
            if sub.is_empty() {
                continue;
            }
            logical.move_to(sub[0].0, sub[0].1);
            for point in &sub[1..] {
                logical.line_to(point.0, point.1);
            }
            if polygon {
                logical.close();
            }
        }
        if polygon {
            self.commit_filled(&logical);
        } else {
            self.commit_stroke(&logical);
        }
    }

    fn draw_bezier(&mut self, points: &[(f64, f64)], to_current: bool) {
        if points.is_empty() {
            return;
        }
        let matrix = self.effective();
        let (start, rest) = if to_current {
            let current = if self.dc.pos_valid {
                self.dc.current_pos
            } else {
                (0.0, 0.0)
            };
            (current, points)
        } else {
            if points.len() < 4 {
                return;
            }
            (points[0], &points[1..])
        };
        if rest.len() < 3 {
            return;
        }
        let mut path = Path::new();
        // 在路径括号内且当前子路径仍然有效时，曲线直接接在现有子路径后面，
        // 不能再插入 MoveTo，否则会把一个子路径拆成两个。
        if !self.in_path_bracket || self.path_needs_move {
            let p = matrix.apply(start.0, start.1);
            path.move_to(p.0, p.1);
        }
        let mut i = 0;
        while i + 2 < rest.len() {
            let c1 = matrix.apply(rest[i].0, rest[i].1);
            let c2 = matrix.apply(rest[i + 1].0, rest[i + 1].1);
            let end = matrix.apply(rest[i + 2].0, rest[i + 2].1);
            path.cubic_to(c1.0, c1.1, c2.0, c2.1, end.0, end.1);
            i += 3;
        }
        if to_current {
            self.dc.current_pos = rest[rest.len() - 1];
            self.dc.pos_valid = true;
        }
        if self.in_path_bracket {
            if let Some(current) = self.current_path.as_mut() {
                current.append(&path);
            }
            self.path_needs_move = false;
            return;
        }
        let stroke = self.current_stroke(matrix);
        self.push_shape(path, None, stroke, FillRule::NonZero);
    }

    fn draw_arc(&mut self, kind: u32, rect: RectI, start: (f64, f64), end: (f64, f64)) {
        let clockwise = self.dc.arc_clockwise;
        let Some(geom) = arc_geometry(
            rect.left as f64,
            rect.top as f64,
            rect.right as f64,
            rect.bottom as f64,
            start,
            end,
            clockwise,
        ) else {
            return;
        };
        let mut path = Path::new();
        if kind == EMR_PIE {
            path.move_to(geom.cx, geom.cy);
            path.line_to(geom.start.0, geom.start.1);
            append_arc_curves(&mut path, &geom);
            path.close();
        } else {
            path.move_to(geom.start.0, geom.start.1);
            append_arc_curves(&mut path, &geom);
            if kind == EMR_CHORD {
                path.line_to(geom.start.0, geom.start.1);
                path.close();
            }
        }
        if kind == EMR_ARC {
            self.commit_stroke(&path);
        } else {
            self.commit_filled(&path);
        }
    }

    fn draw_arcto(&mut self, rect: RectI, start: (f64, f64), end: (f64, f64)) {
        let clockwise = self.dc.arc_clockwise;
        let Some(geom) = arc_geometry(
            rect.left as f64,
            rect.top as f64,
            rect.right as f64,
            rect.bottom as f64,
            start,
            end,
            clockwise,
        ) else {
            return;
        };
        let current = if self.dc.pos_valid {
            self.dc.current_pos
        } else {
            (0.0, 0.0)
        };
        let mut path = Path::new();
        // 路径括号内沿用已有子路径时不能插入 MoveTo，否则会把正在构建的图形拆开。
        let need_move = !self.in_path_bracket || self.path_needs_move;
        if need_move {
            path.move_to(current.0, current.1);
        }
        let same =
            (current.0 - geom.start.0).abs() < 1e-9 && (current.1 - geom.start.1).abs() < 1e-9;
        if !same {
            path.line_to(geom.start.0, geom.start.1);
        }
        append_arc_curves(&mut path, &geom);
        self.dc.current_pos = geom.end;
        self.dc.pos_valid = true;
        if self.in_path_bracket {
            if let Some(existing) = self.current_path.as_mut() {
                existing.append(&path);
            }
            self.path_needs_move = false;
            return;
        }
        let matrix = self.effective();
        let path = path.transformed(matrix);
        let stroke = self.current_stroke(matrix);
        self.push_shape(path, None, stroke, FillRule::NonZero);
    }

    fn draw_angle_arc(&mut self, center: (f64, f64), radius: f64, start_deg: f64, sweep_deg: f64) {
        let geom = match angle_arc_geometry(center, radius, start_deg, sweep_deg) {
            Some(geom) => geom,
            None => return,
        };
        let current = if self.dc.pos_valid {
            self.dc.current_pos
        } else {
            (0.0, 0.0)
        };
        let mut path = Path::new();
        let need_move = !self.in_path_bracket || self.path_needs_move;
        if need_move {
            path.move_to(current.0, current.1);
        }
        let same =
            (current.0 - geom.start.0).abs() < 1e-9 && (current.1 - geom.start.1).abs() < 1e-9;
        if !same {
            path.line_to(geom.start.0, geom.start.1);
        }
        append_arc_curves(&mut path, &geom);
        self.dc.current_pos = geom.end;
        self.dc.pos_valid = true;
        if self.in_path_bracket {
            if let Some(existing) = self.current_path.as_mut() {
                existing.append(&path);
            }
            self.path_needs_move = false;
            return;
        }
        let matrix = self.effective();
        let path = path.transformed(matrix);
        let stroke = self.current_stroke(matrix);
        self.push_shape(path, None, stroke, FillRule::NonZero);
    }

    fn draw_pixel(&mut self, point: (f64, f64), color: Rgb) {
        let matrix = self.effective();
        let p = matrix.apply(point.0, point.1);
        let width = self.device_px_mm.max(0.01);
        let mut path = Path::new();
        path.move_to(p.0 - width / 2.0, p.1);
        path.line_to(p.0 + width / 2.0, p.1);
        let stroke = StrokeStyle {
            color,
            width_mm: width,
            dash_mm: Vec::new(),
            linecap: LineCap::Round,
            linejoin: LineJoin::Round,
            miter_limit: 10.0,
        };
        self.push_shape(path, None, Some(stroke), FillRule::NonZero);
    }

    fn draw_text(&mut self, rec: &[u8], wide: bool) {
        let Some(x) = i32_at(rec, 36) else { return };
        let Some(y) = i32_at(rec, 40) else { return };
        let Some(n_chars) = u32_at(rec, 44) else {
            return;
        };
        let Some(string_offset) = u32_at(rec, 48) else {
            return;
        };
        let Some(options) = u32_at(rec, 52) else {
            return;
        };
        let Some(dx_offset) = u32_at(rec, 72) else {
            return;
        };
        let n_chars = n_chars as usize;
        if n_chars == 0 || n_chars > 1_000_000 {
            return;
        }
        let string_offset = string_offset as usize;
        let bytes_per_char = if wide { 2 } else { 1 };
        let Some(string_end) = string_offset.checked_add(n_chars.saturating_mul(bytes_per_char))
        else {
            return;
        };
        if string_end > rec.len() {
            return;
        }
        let raw = &rec[string_offset..string_end];
        let glyph_indices = options & ETO_GLYPH_INDEX != 0;
        let text = if wide {
            let units: Vec<u16> = raw
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            if glyph_indices {
                // 字形索引必须逐个 u16 原样保留。UTF-16 lossy 解码会把代理区索引
                // 替换成 U+FFFD 或合并成代理对，导致 outline_text 取到错误字形。
                encode_glyph_indices(&units)
            } else {
                String::from_utf16_lossy(&units)
                    .trim_end_matches('\0')
                    .to_string()
            }
        } else {
            decode_ansi(raw).trim_end_matches('\0').to_string()
        };
        if text.is_empty() {
            return;
        }

        let dx_values = read_dx_values(rec, dx_offset, n_chars, options & ETO_PDY != 0);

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
            (x as f64, y as f64)
        };
        let outlined = outline_text(&style, &text, glyph_indices, dx_values.as_deref());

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
        let matrix = text_placement_matrix(effective, reference, angle, align_x, baseline_y);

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
                let bounds = transform_bounds(matrix, 0.0, -ascent, width, descent);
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
                    clip: self.dc.clip,
                }));
            }
        }
    }
}

/// 读取 EMR_EXTTEXTOUT 的 dx 间距数组。GDI 的 dx 是有符号 INT，负字距不能按 u32 解读。
fn matrix_is_valid(m: Matrix) -> bool {
    let det = m.a * m.d - m.b * m.c;
    [m.a, m.b, m.c, m.d, m.e, m.f].iter().all(|v| v.is_finite())
        && det.is_finite()
        && det.abs() > 1e-12
}

fn read_dx_values(rec: &[u8], dx_offset: u32, n_chars: usize, pdy: bool) -> Option<Vec<f64>> {
    if dx_offset == 0 {
        return None;
    }
    let off = dx_offset as usize;
    let step = if pdy { 8 } else { 4 };
    let total_bytes = n_chars.checked_mul(step)?;
    if off
        .checked_add(total_bytes)
        .is_none_or(|end| end > rec.len())
    {
        return None;
    }
    let mut values = Vec::with_capacity(n_chars);
    for i in 0..n_chars {
        let pos = off.checked_add(i.checked_mul(step)?)?;
        values.push(i32_at(rec, pos)? as f64);
    }
    Some(values)
}

/// 把 u16 字形索引编码成字符串，使 outline_text 中 `(ch as u32 & 0xFFFF)` 还原原索引。
/// Rust 的 char 无法表示代理区码点，整体加 0x10000 移到辅助平面即可无损保留每个索引，
/// 同时避开 UTF-16 解码时的替换与代理对合并。
fn encode_glyph_indices(units: &[u16]) -> String {
    units
        .iter()
        .map(|&g| char::from_u32(0x10000 + g as u32).unwrap_or('\u{FFFD}'))
        .collect()
}

/// 文字局部坐标（x 向右、y 向下）→ 输出坐标。
/// effective 的 y 分量符号表示逻辑坐标的 y 朝向：d<0（如 MM_LOMETRIC 或 WMF）时逻辑 y 向上，
/// 需要先翻转文字局部 y 再对齐，否则字形会上下颠倒。
pub(crate) fn text_placement_matrix(
    effective: Matrix,
    reference: (f64, f64),
    angle: f64,
    align_x: f64,
    baseline_y: f64,
) -> Matrix {
    let y_up = effective.d < 0.0;
    // 依次：对齐偏移 → 绕文字原点旋转 → 移到参考点 → 世界变换/映射/毫米换算。
    let placement = Matrix::translate(reference.0, reference.1)
        // 角度在文字局部坐标下计算；逻辑 y 向上时旋转方向相反。
        .then(Matrix::rotate(if y_up { -angle } else { angle }))
        .then(Matrix::translate(
            align_x,
            if y_up { -baseline_y } else { baseline_y },
        ));
    // outline_text 的局部坐标 y 向下，逻辑 y 向上时先翻 y，字形才不会倒置。
    let placement = if y_up {
        placement.then(Matrix::scale(1.0, -1.0))
    } else {
        placement
    };
    effective.then(placement)
}

fn parse_font(rec: &[u8]) -> Option<FontDef> {
    let height = i32_at(rec, 12)?;
    let escapement = i32_at(rec, 20).unwrap_or(0);
    let weight = u32_at(rec, 28).unwrap_or(400);
    let italic = rec.get(32).copied().unwrap_or(0) != 0;
    let face_bytes = rec.get(40..40 + 64)?;
    let units: Vec<u16> = face_bytes
        .chunks_exact(2)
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
            "Segoe UI".into()
        } else {
            family
        },
    })
}

pub(crate) fn make_pen(style: u32, width: f64, color: Rgb, user_style: &[f64]) -> Option<Pen> {
    let dash_style = style & PS_STYLE_MASK;
    if dash_style == 5 {
        return None;
    }
    let geometric = style & PS_GEOMETRIC != 0;
    let cap = match style & PS_ENDCAP_MASK {
        0x100 => LineCap::Square,
        0x200 => LineCap::Butt,
        _ => LineCap::Round,
    };
    let join = match style & PS_JOIN_MASK {
        0x1000 => LineJoin::Bevel,
        0x2000 => LineJoin::Miter,
        _ => LineJoin::Round,
    };
    let mut dash = match dash_style {
        0 | 6 => DashPattern::Solid,
        1 => DashPattern::DevicePx(vec![3.0, 1.0]),
        2 => DashPattern::DevicePx(vec![1.0, 1.0]),
        3 => DashPattern::DevicePx(vec![3.0, 1.0, 1.0, 1.0]),
        4 => DashPattern::DevicePx(vec![3.0, 1.0, 1.0, 1.0, 1.0, 1.0]),
        7 => {
            if user_style.is_empty() {
                DashPattern::Solid
            } else {
                DashPattern::Logical(user_style.to_vec())
            }
        }
        8 => DashPattern::DevicePx(vec![1.0, 1.0]),
        _ => DashPattern::Solid,
    };
    if geometric {
        if let DashPattern::DevicePx(values) = dash {
            let unit = width.abs().max(1.0);
            dash = DashPattern::Logical(values.iter().map(|v| v * unit).collect());
        }
    }
    Some(Pen {
        color,
        width: if geometric {
            PenWidth::Logical
        } else {
            PenWidth::Cosmetic
        },
        width_logical: width,
        dash,
        cap,
        join,
    })
}

fn device_mapping(header: &EmfHeader) -> (Matrix, f64, f64, f64) {
    let bounds_w = (header.bounds.right - header.bounds.left).abs() as f64;
    let bounds_h = (header.bounds.bottom - header.bounds.top).abs() as f64;
    let frame_w = (header.frame.right - header.frame.left) as f64 * 0.01;
    let frame_h = (header.frame.bottom - header.frame.top) as f64 * 0.01;
    let device_mm = if header.device.0 > 0
        && header.device.1 > 0
        && header.millimeters.0 > 0
        && header.millimeters.1 > 0
    {
        (
            header.millimeters.0 as f64 / header.device.0 as f64,
            header.millimeters.1 as f64 / header.device.1 as f64,
        )
    } else {
        (25.4 / 96.0, 25.4 / 96.0)
    };
    let use_frame = bounds_w > 0.5 && bounds_h > 0.5 && frame_w > 0.01 && frame_h > 0.01;
    let (sx, sy) = if use_frame {
        (frame_w / bounds_w, frame_h / bounds_h)
    } else {
        (device_mm.0, device_mm.1)
    };
    // 关键：逻辑坐标 → 毫米必须是单一等比缩放，否则几何图形会被拉伸。
    // 取 min(sx, sy)：这是能让 bounds 两个方向都不超出 frame 的最大等比 scale，
    // 既保留图形自身的比例，又不会裁掉任何内容（多出的方向留在页面空白里）。
    let scale = sx.min(sy);
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        25.4 / 96.0
    };
    let mut page_w = if frame_w > 0.01 {
        frame_w
    } else {
        bounds_w * scale
    };
    let mut page_h = if frame_h > 0.01 {
        frame_h
    } else {
        bounds_h * scale
    };
    if !(page_w.is_finite() && page_w > 0.01 && page_w < 1_000_000.0) {
        page_w = 100.0;
    }
    if !(page_h.is_finite() && page_h > 0.01 && page_h < 1_000_000.0) {
        page_h = 100.0;
    }
    let tx = -(header.bounds.left as f64) * scale;
    let ty = -(header.bounds.top as f64) * scale;
    (
        Matrix::new(scale, 0.0, 0.0, scale, tx, ty),
        page_w,
        page_h,
        scale,
    )
}

pub(crate) fn logical_rect(left: f64, top: f64, right: f64, bottom: f64) -> Path {
    let mut path = Path::new();
    path.move_to(left, top);
    path.line_to(right, top);
    path.line_to(right, bottom);
    path.line_to(left, bottom);
    path.close();
    path
}

pub(crate) fn logical_ellipse(left: f64, top: f64, right: f64, bottom: f64) -> Path {
    let cx = (left + right) / 2.0;
    let cy = (top + bottom) / 2.0;
    let rx = (right - left).abs() / 2.0;
    let ry = (bottom - top).abs() / 2.0;
    let mut path = Path::new();
    if rx <= 1e-9 || ry <= 1e-9 {
        return path;
    }
    let k = 0.552_284_749_830_793_6;
    path.move_to(cx + rx, cy);
    path.cubic_to(cx + rx, cy + k * ry, cx + k * rx, cy + ry, cx, cy + ry);
    path.cubic_to(cx - k * rx, cy + ry, cx - rx, cy + k * ry, cx - rx, cy);
    path.cubic_to(cx - rx, cy - k * ry, cx - k * rx, cy - ry, cx, cy - ry);
    path.cubic_to(cx + k * rx, cy - ry, cx + rx, cy - k * ry, cx + rx, cy);
    path.close();
    path
}

pub(crate) fn logical_round_rect(
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
    corner_w: f64,
    corner_h: f64,
) -> Path {
    let rx = corner_w.abs() / 2.0;
    let ry = corner_h.abs() / 2.0;
    if rx <= 1e-9 || ry <= 1e-9 {
        return logical_rect(left, top, right, bottom);
    }
    let rx = rx.min((right - left).abs() / 2.0);
    let ry = ry.min((bottom - top).abs() / 2.0);
    let k = 0.552_284_749_830_793_6;
    let mut path = Path::new();
    path.move_to(left + rx, top);
    path.line_to(right - rx, top);
    path.cubic_to(
        right - rx + k * rx,
        top,
        right,
        top + ry - k * ry,
        right,
        top + ry,
    );
    path.line_to(right, bottom - ry);
    path.cubic_to(
        right,
        bottom - ry + k * ry,
        right - rx + k * rx,
        bottom,
        right - rx,
        bottom,
    );
    path.line_to(left + rx, bottom);
    path.cubic_to(
        left + rx - k * rx,
        bottom,
        left,
        bottom - ry + k * ry,
        left,
        bottom - ry,
    );
    path.line_to(left, top + ry);
    path.cubic_to(
        left,
        top + ry - k * ry,
        left + rx - k * rx,
        top,
        left + rx,
        top,
    );
    path.close();
    path
}

pub(crate) struct ArcGeom {
    pub(crate) cx: f64,
    pub(crate) cy: f64,
    pub(crate) rx: f64,
    pub(crate) ry: f64,
    pub(crate) start_angle: f64,
    pub(crate) sweep: f64,
    pub(crate) start: (f64, f64),
    pub(crate) end: (f64, f64),
}

pub(crate) fn arc_geometry(
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
    start: (f64, f64),
    end: (f64, f64),
    clockwise: bool,
) -> Option<ArcGeom> {
    let cx = (left + right) / 2.0;
    let cy = (top + bottom) / 2.0;
    let rx = (right - left).abs() / 2.0;
    let ry = (bottom - top).abs() / 2.0;
    if rx <= 1e-9 || ry <= 1e-9 {
        return None;
    }
    let start_angle = ((start.1 - cy) / ry).atan2((start.0 - cx) / rx);
    let end_angle = ((end.1 - cy) / ry).atan2((end.0 - cx) / rx);
    let raw = if clockwise {
        (end_angle - start_angle).rem_euclid(TAU)
    } else {
        (start_angle - end_angle).rem_euclid(TAU)
    };
    let raw = if raw < 1e-9 { TAU } else { raw };
    let sweep = if clockwise { raw } else { -raw };
    Some(ArcGeom {
        cx,
        cy,
        rx,
        ry,
        start_angle,
        sweep,
        start,
        end,
    })
}

pub(crate) fn append_arc_curves(path: &mut Path, geom: &ArcGeom) {
    let segments = ((geom.sweep.abs() / FRAC_PI_2).ceil() as usize).clamp(1, 256);
    let delta = geom.sweep / segments as f64;
    let mut theta = geom.start_angle;
    for _ in 0..segments {
        let next = theta + delta;
        let k = 4.0 / 3.0 * (delta / 4.0).tan();
        let p0 = (
            geom.cx + geom.rx * theta.cos(),
            geom.cy + geom.ry * theta.sin(),
        );
        let d0 = (-geom.rx * theta.sin(), geom.ry * theta.cos());
        let p3 = (
            geom.cx + geom.rx * next.cos(),
            geom.cy + geom.ry * next.sin(),
        );
        let d1 = (-geom.rx * next.sin(), geom.ry * next.cos());
        let c1 = (p0.0 + d0.0 * k, p0.1 + d0.1 * k);
        let c2 = (p3.0 - d1.0 * k, p3.1 - d1.1 * k);
        path.cubic_to(c1.0, c1.1, c2.0, c2.1, p3.0, p3.1);
        theta = next;
    }
}

fn angle_arc_geometry(
    center: (f64, f64),
    radius: f64,
    start_deg: f64,
    sweep_deg: f64,
) -> Option<ArcGeom> {
    let radius = radius.abs();
    if radius <= 1e-9 || !radius.is_finite() {
        return None;
    }
    // StartAngle/SweepAngle 以逆时针为正（GDI 的 y 轴向上），转换到 y 轴向下的画面坐标时取负。
    let start = -start_deg.to_radians();
    let sweep = (-sweep_deg).clamp(-TAU, TAU).to_radians();
    Some(ArcGeom {
        cx: center.0,
        cy: center.1,
        rx: radius,
        ry: radius,
        start_angle: start,
        sweep,
        start: (
            center.0 + radius * start.cos(),
            center.1 + radius * start.sin(),
        ),
        end: (
            center.0 + radius * (start + sweep).cos(),
            center.1 + radius * (start + sweep).sin(),
        ),
    })
}

fn logical_polydraw(points: &[(f64, f64)], types: &[u8]) -> Vec<(Path, bool)> {
    let mut result = Vec::new();
    let mut current = Path::new();
    let mut started = false;
    let mut closed = false;
    let mut bezier: Vec<(f64, f64)> = Vec::new();
    let push =
        |path: &mut Path, started: &mut bool, closed: &mut bool, result: &mut Vec<(Path, bool)>| {
            if *started {
                let taken = std::mem::take(path);
                result.push((taken, *closed));
                *started = false;
                *closed = false;
            }
        };
    for (point, &kind) in points.iter().zip(types.iter()) {
        let base = kind & 0x06;
        let close = kind & 0x01 != 0;
        match base {
            0x06 => {
                push(&mut current, &mut started, &mut closed, &mut result);
                current.move_to(point.0, point.1);
                started = true;
            }
            0x02 => {
                if !started {
                    current.move_to(point.0, point.1);
                    started = true;
                } else {
                    current.line_to(point.0, point.1);
                }
                if close {
                    current.close();
                    closed = true;
                }
            }
            0x04 => {
                bezier.push(*point);
                if bezier.len() == 3 {
                    if !started {
                        current.move_to(bezier[0].0, bezier[0].1);
                        started = true;
                    }
                    current.cubic_to(
                        bezier[0].0,
                        bezier[0].1,
                        bezier[1].0,
                        bezier[1].1,
                        bezier[2].0,
                        bezier[2].1,
                    );
                    bezier.clear();
                    if close {
                        current.close();
                        closed = true;
                    }
                }
            }
            _ => {}
        }
    }
    push(&mut current, &mut started, &mut closed, &mut result);
    result
}

pub(crate) fn transform_bounds(
    matrix: Matrix,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
) -> Bounds {
    let corners = [
        matrix.apply(min_x, min_y),
        matrix.apply(max_x, min_y),
        matrix.apply(max_x, max_y),
        matrix.apply(min_x, max_y),
    ];
    let mut bounds = Bounds::from_point(corners[0].0, corners[0].1);
    for point in &corners[1..] {
        bounds.union(Bounds::from_point(point.0, point.1));
    }
    bounds
}

#[cfg(windows)]
pub(crate) fn decode_ansi(bytes: &[u8]) -> String {
    use windows_sys::Win32::Globalization::MultiByteToWideChar;
    if bytes.is_empty() {
        return String::new();
    }
    let needed = unsafe {
        MultiByteToWideChar(
            0,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            std::ptr::null_mut(),
            0,
        )
    };
    if needed <= 0 {
        return bytes.iter().map(|&b| b as char).collect();
    }
    let mut buffer = vec![0u16; needed as usize];
    let written = unsafe {
        MultiByteToWideChar(
            0,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            buffer.as_mut_ptr(),
            needed,
        )
    };
    if written <= 0 {
        return bytes.iter().map(|&b| b as char).collect();
    }
    String::from_utf16_lossy(&buffer[..written as usize])
}

#[cfg(not(windows))]
pub(crate) fn decode_ansi(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

// 保持未使用字段的语义：这些字段来自 EMF 头，保留用于诊断。
#[allow(dead_code)]
fn _header_debug(header: &EmfHeader) -> (u32, u32) {
    (header.n_handles, header.n_records)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dx_values_keep_signed_kerning() {
        // GDI 的 dx 是有符号 INT；负字距若按 u32 读取会变成约 42 亿的正值，导致字散开。
        let mut rec = vec![0u8; 64];
        rec[8..12].copy_from_slice(&(-30i32).to_le_bytes());
        rec[12..16].copy_from_slice(&5i32.to_le_bytes());
        rec[16..20].copy_from_slice(&(-7i32).to_le_bytes());
        let values = read_dx_values(&rec, 8, 3, false).expect("dx 数组应当可读");
        assert_eq!(values, vec![-30.0, 5.0, -7.0]);
        assert!(values[0] < 0.0 && values[2] < 0.0, "负字距不应丢失符号");
    }

    #[test]
    fn glyph_indices_survive_surrogate_range() {
        // 字形索引允许落在代理区；UTF-16 lossy 解码会替换/合并这些索引，
        // 这里验证编码后 outline_text 的低 16 位取值能逐个还原原索引。
        let indices: [u16; 5] = [0x0041, 0xD800, 0xDC00, 0xDFFF, 0xFFFF];
        let encoded = encode_glyph_indices(&indices);
        let recovered: Vec<u16> = encoded
            .chars()
            .map(|c| (c as u32 & 0xFFFF) as u16)
            .collect();
        assert_eq!(recovered, indices);
    }

    #[test]
    fn text_upright_when_logical_y_up() {
        // 逻辑 y 向上（effective.d < 0，如 MM_LOMETRIC）时文字不应上下颠倒：
        // 字形顶部（局部 y<0）映射后应位于基线上方（输出 y 更小）。
        let effective = Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, 0.0);
        let matrix = text_placement_matrix(effective, (0.0, 0.0), 0.0, 0.0, 10.0);
        let top = matrix.apply(0.0, -10.0);
        let baseline = matrix.apply(0.0, 0.0);
        assert!(
            top.1 < baseline.1,
            "y 向上映射时文字仍应直立，顶部应在基线上方"
        );
    }

    #[test]
    fn text_upright_when_logical_y_down() {
        // MM_TEXT（effective.d > 0）保持原有朝向。
        let effective = Matrix::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        let matrix = text_placement_matrix(effective, (0.0, 0.0), 0.0, 0.0, 10.0);
        let top = matrix.apply(0.0, -10.0);
        let baseline = matrix.apply(0.0, 0.0);
        assert!(top.1 < baseline.1, "MM_TEXT 下文字应直立");
    }

    /// 合成一个满幅 EMF：bounds 100000×50000（比例 2.0），
    /// frame 600.00×297.50 mm（比例 ≈2.0168，与 bounds 差 0.83%，落在旧规整阈值内）。
    /// 一个矩形正好铺满 bounds，模拟 CAD「按实体范围复制」的场景。
    fn full_bounds_emf() -> Vec<u8> {
        let mut b = vec![0u8; 88];
        let put_u32 = |buf: &mut [u8], off: usize, v: u32| {
            buf[off..off + 4].copy_from_slice(&v.to_le_bytes())
        };
        let put_i32 = |buf: &mut [u8], off: usize, v: i32| {
            buf[off..off + 4].copy_from_slice(&v.to_le_bytes())
        };
        put_u32(&mut b, 0, 1); // EMR_HEADER
        put_u32(&mut b, 4, 88); // 头长度
        // bounds（逻辑单位）
        put_i32(&mut b, 8, 0);
        put_i32(&mut b, 12, 0);
        put_i32(&mut b, 16, 100000);
        put_i32(&mut b, 20, 50000);
        // frame（0.01 mm）：600.00 × 297.50 mm
        put_i32(&mut b, 24, 0);
        put_i32(&mut b, 28, 0);
        put_i32(&mut b, 32, 60000);
        put_i32(&mut b, 36, 29750);
        put_u32(&mut b, 40, 0x464D_4520); // " EMF" 签名
        put_i32(&mut b, 72, 1000);
        put_i32(&mut b, 76, 1000); // device
        put_i32(&mut b, 80, 1000);
        put_i32(&mut b, 84, 1000); // millimeters
        // EMR_RECTANGLE 覆盖整个 bounds
        let mut rec = vec![0u8; 24];
        put_u32(&mut rec, 0, 43);
        put_u32(&mut rec, 4, 24);
        put_i32(&mut rec, 8, 0);
        put_i32(&mut rec, 12, 0);
        put_i32(&mut rec, 16, 100000);
        put_i32(&mut rec, 20, 50000);
        b.extend_from_slice(&rec);
        // EMR_EOF
        let mut eof = vec![0u8; 8];
        put_u32(&mut eof, 0, 14);
        put_u32(&mut eof, 4, 8);
        b.extend_from_slice(&eof);
        b
    }

    #[test]
    fn fixture_page_and_full_svg_match_frame_ratio() {
        // 真实样例：整页 SVG 比例等于 EMF frame 比例；裁剪 SVG 比例等于「内容包围盒 + 边距」比例。
        for (name, bytes) in [
            (
                "sample_emfonly.emf",
                &include_bytes!("../../tests/fixtures/sample_emfonly.emf")[..],
            ),
            (
                "sample_dual.emf",
                &include_bytes!("../../tests/fixtures/sample_dual.emf")[..],
            ),
        ] {
            let h = parse_header(bytes).unwrap();
            let frame_w = (h.frame.right - h.frame.left) as f64 * 0.01;
            let frame_h = (h.frame.bottom - h.frame.top) as f64 * 0.01;
            let frame_ratio = frame_w / frame_h;
            let d = parse_emf(bytes).unwrap();
            let full = super::super::render_svg(
                &d,
                &super::super::ConvertOptions {
                    trim: false,
                    ..Default::default()
                },
            );
            let trimmed = super::super::render_svg(
                &d,
                &super::super::ConvertOptions {
                    trim: true,
                    margin_mm: 2.0,
                    ..Default::default()
                },
            );
            let bounds = d.content_bounds().expect("样例应有内容");
            let expected_w = bounds.width() + 4.0;
            let expected_h = bounds.height() + 4.0;
            println!(
                "[{name}] page={:.2}x{:.2} ratio={:.6} full={:.2}x{:.2} ratio={:.6} content={:.2}x{:.2} trimmed={:.2}x{:.2} ratio={:.6}",
                d.page_width_mm,
                d.page_height_mm,
                d.page_width_mm / d.page_height_mm,
                full.width_mm,
                full.height_mm,
                full.width_mm / full.height_mm,
                bounds.width(),
                bounds.height(),
                trimmed.width_mm,
                trimmed.height_mm,
                trimmed.width_mm / trimmed.height_mm,
            );
            assert!(
                (d.page_width_mm / d.page_height_mm - frame_ratio).abs() < 1e-6,
                "{name}: 页面比例偏离 frame"
            );
            assert!(
                (full.width_mm / full.height_mm - frame_ratio).abs() < 1e-6,
                "{name}: 整页 SVG 比例 {} 偏离 frame 比例 {}",
                full.width_mm / full.height_mm,
                frame_ratio
            );
            // 裁剪视图紧贴内容包围盒 + 2mm 边距，不再按 frame 比例扩展。
            assert!(trimmed.trimmed, "{name}: 应标记为已裁剪");
            assert!(
                (trimmed.view_width_mm - expected_w).abs() < 1e-6,
                "{name}: 裁剪宽度报告应等于内容+边距"
            );
            assert!(
                (trimmed.view_height_mm - expected_h).abs() < 1e-6,
                "{name}: 裁剪高度报告应等于内容+边距"
            );
            assert!(
                (trimmed.width_mm - expected_w).abs() < 1e-6,
                "{name}: 输出宽度应紧贴内容+边距"
            );
            assert!(
                (trimmed.height_mm - expected_h).abs() < 1e-6,
                "{name}: 输出高度应紧贴内容+边距"
            );
            assert!(
                (trimmed.width_mm / trimmed.height_mm - expected_w / expected_h).abs() < 1e-6,
                "{name}: 裁剪 SVG 比例 {} 应等于内容+边距比例 {}",
                trimmed.width_mm / trimmed.height_mm,
                expected_w / expected_h
            );
        }
    }

    #[test]
    fn full_bounds_svg_keeps_frame_aspect_ratio() {
        // 回归：满幅内容的 SVG 宽高比必须等于 frame 比例，而不是 bounds 比例。
        let drawing = parse_emf(&full_bounds_emf()).expect("合成 EMF 应当可解析");
        let frame_ratio = 600.0 / 297.5;
        let bounds_ratio = 2.0;
        assert!(drawing.stats.shapes > 0, "应解析出矩形");
        assert!((drawing.page_width_mm - 600.0).abs() < 1e-6);
        assert!((drawing.page_height_mm - 297.5).abs() < 1e-6);

        // 未裁剪：整页即 frame。
        let full = super::super::render_svg(
            &drawing,
            &super::super::ConvertOptions {
                trim: false,
                ..Default::default()
            },
        );
        assert!((full.width_mm / full.height_mm - frame_ratio).abs() < 1e-3);

        // 按实体范围裁剪（无边距）：输出紧贴等比映射后的内容（仍为 2:1），
        // 不再按 frame 比例扩展补回外侧空白。
        let bounds = drawing.content_bounds().expect("应存在矩形内容包围盒");
        let trimmed = super::super::render_svg(
            &drawing,
            &super::super::ConvertOptions {
                trim: true,
                margin_mm: 0.0,
                ..Default::default()
            },
        );
        assert!(
            (trimmed.width_mm - bounds.width()).abs() < 1e-6,
            "裁剪宽度应等于内容宽度"
        );
        assert!(
            (trimmed.height_mm - bounds.height()).abs() < 1e-6,
            "裁剪高度应等于内容高度"
        );
        assert!((trimmed.view_width_mm - bounds.width()).abs() < 1e-6);
        assert!((trimmed.view_height_mm - bounds.height()).abs() < 1e-6);
        let content_ratio = bounds.width() / bounds.height();
        assert!(
            (content_ratio - bounds_ratio).abs() < 1e-3,
            "内容比例 {content_ratio} 应接近 bounds 比例 {bounds_ratio}"
        );
        let ratio = trimmed.width_mm / trimmed.height_mm;
        assert!(
            (ratio - content_ratio).abs() < 1e-6,
            "裁剪 SVG 宽高比 {ratio} 应等于内容比例 {content_ratio}，而不是 frame 比例 {frame_ratio}"
        );
        assert!(
            (ratio - frame_ratio).abs() > 1e-2,
            "不得按 frame 比例扩展空白"
        );

        // 附加 5mm 边距：输出紧贴「内容包围盒四周各加 5mm」，比例随内容+边距变化。
        let trimmed_margin = super::super::render_svg(
            &drawing,
            &super::super::ConvertOptions {
                trim: true,
                margin_mm: 5.0,
                ..Default::default()
            },
        );
        let expected_w = bounds.width() + 10.0;
        let expected_h = bounds.height() + 10.0;
        assert!(
            (trimmed_margin.width_mm - expected_w).abs() < 1e-6,
            "实际宽度 {} mm",
            trimmed_margin.width_mm
        );
        assert!(
            (trimmed_margin.height_mm - expected_h).abs() < 1e-6,
            "实际高度 {} mm",
            trimmed_margin.height_mm
        );
        assert!(
            (trimmed_margin.width_mm / trimmed_margin.height_mm - expected_w / expected_h).abs()
                < 1e-6,
            "带边距裁剪的 SVG 比例应等于内容+边距比例"
        );
    }

    #[test]
    fn device_mapping_is_uniform_and_maps_square_to_square() {
        // 逻辑 bounds 与物理 frame 比例不同时，x/y 必须使用同一个 scale。
        let header = EmfHeader {
            bounds: RectI {
                left: -5,
                top: 0,
                right: 731,
                bottom: 538,
            },
            frame: RectI {
                left: -78,
                top: 0,
                right: 11365,
                bottom: 8369,
            },
            device: (3840, 2160),
            millimeters: (597, 336),
            n_handles: 0,
            n_records: 0,
        };
        let (mapping, page_w, page_h, px_mm) = device_mapping(&header);
        let bounds_w = (header.bounds.right - header.bounds.left) as f64;
        let bounds_h = (header.bounds.bottom - header.bounds.top) as f64;
        assert!(
            (mapping.a - mapping.d).abs() < 1e-12,
            "x/y scale 必须相等，避免拉伸"
        );
        assert!(mapping.a > 0.0);
        assert!(
            mapping.b.abs() < 1e-12 && mapping.c.abs() < 1e-12,
            "不应引入剪切/旋转"
        );
        // 逻辑边界映射后不超出 frame，保证内容不被裁切。
        assert!(
            bounds_w * mapping.a <= page_w + 1e-9,
            "内容宽度不应超出页面"
        );
        assert!(
            bounds_h * mapping.d <= page_h + 1e-9,
            "内容高度不应超出页面"
        );
        assert!((page_w - 114.43).abs() < 1e-6 && (page_h - 83.69).abs() < 1e-6);
        assert!(
            (page_w / page_h - 114.43 / 83.69).abs() < 1e-9,
            "页面比例应等于 frame 比例"
        );
        assert!((px_mm - mapping.a).abs() < 1e-12);

        // 逻辑正方形（400×400）变换后仍是正方形。
        let p0 = mapping.apply(0.0, 0.0);
        let px = mapping.apply(400.0, 0.0);
        let py = mapping.apply(0.0, 400.0);
        assert!(
            ((px.0 - p0.0) - (py.1 - p0.1)).abs() < 1e-9,
            "逻辑正方形不应被拉伸成矩形"
        );

        // 更强的非等比场景：bounds 为正方形，frame 为 600×297.5。
        let square_header = EmfHeader {
            bounds: RectI {
                left: 0,
                top: 0,
                right: 10000,
                bottom: 10000,
            },
            frame: RectI {
                left: 0,
                top: 0,
                right: 60000,
                bottom: 29750,
            },
            device: (1000, 1000),
            millimeters: (1000, 1000),
            n_handles: 0,
            n_records: 0,
        };
        let (mapping, page_w, page_h, _) = device_mapping(&square_header);
        assert!((mapping.a - mapping.d).abs() < 1e-12);
        assert!((page_w - 600.0).abs() < 1e-6 && (page_h - 297.5).abs() < 1e-6);
        let square_w = 10000.0 * mapping.a;
        let square_h = 10000.0 * mapping.d;
        assert!(
            (square_w - square_h).abs() < 1e-9,
            "逻辑正方形映射后应保持正方形"
        );
        assert!(square_w <= page_w + 1e-9 && square_h <= page_h + 1e-9);
    }

    // ---- EMF 裁剪区域（clip）----

    fn put_u32(buf: &mut [u8], off: usize, v: u32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn put_i32(buf: &mut [u8], off: usize, v: i32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// 100×100 mm 页面，逻辑坐标 0..1000 换算为 0..100 mm（0.1 mm/逻辑单位）。
    fn clip_emf(records: &[Vec<u8>]) -> Vec<u8> {
        let mut b = vec![0u8; 88];
        put_u32(&mut b, 0, EMR_HEADER);
        put_u32(&mut b, 4, 88);
        put_i32(&mut b, 8, 0);
        put_i32(&mut b, 12, 0);
        put_i32(&mut b, 16, 1000);
        put_i32(&mut b, 20, 1000);
        put_i32(&mut b, 24, 0);
        put_i32(&mut b, 28, 0);
        put_i32(&mut b, 32, 10000);
        put_i32(&mut b, 36, 10000);
        put_u32(&mut b, 40, 0x464D_4520);
        put_i32(&mut b, 72, 1000);
        put_i32(&mut b, 76, 1000);
        put_i32(&mut b, 80, 1000);
        put_i32(&mut b, 84, 1000);
        for rec in records {
            b.extend_from_slice(rec);
        }
        let mut eof = vec![0u8; 8];
        put_u32(&mut eof, 0, EMR_EOF);
        put_u32(&mut eof, 4, 8);
        b.extend_from_slice(&eof);
        b
    }

    fn rec_with_rect(kind: u32, left: i32, top: i32, right: i32, bottom: i32) -> Vec<u8> {
        let mut rec = vec![0u8; 24];
        put_u32(&mut rec, 0, kind);
        put_u32(&mut rec, 4, 24);
        put_i32(&mut rec, 8, left);
        put_i32(&mut rec, 12, top);
        put_i32(&mut rec, 16, right);
        put_i32(&mut rec, 20, bottom);
        rec
    }

    fn rec_rectangle() -> Vec<u8> {
        rec_with_rect(EMR_RECTANGLE, 0, 0, 1000, 1000)
    }

    fn rec_savedc() -> Vec<u8> {
        let mut rec = vec![0u8; 8];
        put_u32(&mut rec, 0, EMR_SAVEDC);
        put_u32(&mut rec, 4, 8);
        rec
    }

    fn rec_restoredc(relative: i32) -> Vec<u8> {
        let mut rec = vec![0u8; 12];
        put_u32(&mut rec, 0, EMR_RESTOREDC);
        put_u32(&mut rec, 4, 12);
        put_i32(&mut rec, 8, relative);
        rec
    }

    fn rec_offset_clip(dx: i32, dy: i32) -> Vec<u8> {
        let mut rec = vec![0u8; 16];
        put_u32(&mut rec, 0, EMR_OFFSETCLIPRGN);
        put_u32(&mut rec, 4, 16);
        put_i32(&mut rec, 8, dx);
        put_i32(&mut rec, 12, dy);
        rec
    }

    fn rec_ext_select(mode: u32, data: Option<&[u8]>) -> Vec<u8> {
        let len = data.map(|d| d.len()).unwrap_or(0);
        let mut rec = vec![0u8; 16 + len];
        put_u32(&mut rec, 0, EMR_EXTSELECTCLIPRGN);
        let size = rec.len() as u32;
        put_u32(&mut rec, 4, size);
        put_u32(&mut rec, 8, len as u32);
        put_u32(&mut rec, 12, mode);
        if let Some(data) = data {
            rec[16..16 + len].copy_from_slice(data);
        }
        rec
    }

    /// 构造 RGNDATA（RGNDATAHEADER + RECTL 数组）。
    fn rgn_data(rects: &[(i32, i32, i32, i32)]) -> Vec<u8> {
        if rects.is_empty() {
            let mut d = vec![0u8; 32];
            put_u32(&mut d, 0, 32);
            put_u32(&mut d, 4, 1);
            put_u32(&mut d, 8, 0);
            put_u32(&mut d, 12, 0);
            return d;
        }
        let mut d = vec![0u8; 32 + rects.len() * 16];
        put_u32(&mut d, 0, 32);
        put_u32(&mut d, 4, 1); // RDH_RECTANGLES
        put_u32(&mut d, 8, rects.len() as u32);
        put_u32(&mut d, 12, (rects.len() * 16) as u32);
        let bound_left = rects.iter().map(|r| r.0).min().unwrap();
        let bound_top = rects.iter().map(|r| r.1).min().unwrap();
        let bound_right = rects.iter().map(|r| r.2).max().unwrap();
        let bound_bottom = rects.iter().map(|r| r.3).max().unwrap();
        put_i32(&mut d, 16, bound_left);
        put_i32(&mut d, 20, bound_top);
        put_i32(&mut d, 24, bound_right);
        put_i32(&mut d, 28, bound_bottom);
        for (i, r) in rects.iter().enumerate() {
            let off = 32 + i * 16;
            put_i32(&mut d, off, r.0);
            put_i32(&mut d, off + 4, r.1);
            put_i32(&mut d, off + 8, r.2);
            put_i32(&mut d, off + 12, r.3);
        }
        d
    }

    fn shape_clip(drawing: &Drawing, index: usize) -> Option<Bounds> {
        match &drawing.items[index] {
            Item::Shape(shape) => shape.clip,
            _ => panic!("第 {index} 个图元应为 Shape"),
        }
    }

    fn assert_bounds(actual: Bounds, expected: (f64, f64, f64, f64)) {
        assert!(
            (actual.min_x - expected.0).abs() < 1e-6
                && (actual.min_y - expected.1).abs() < 1e-6
                && (actual.max_x - expected.2).abs() < 1e-6
                && (actual.max_y - expected.3).abs() < 1e-6,
            "裁剪区域应为 {:?}，实际为 {actual:?}",
            expected
        );
    }

    fn assert_no_clip_warning(drawing: &Drawing) {
        assert!(
            !drawing.warnings.iter().any(|w| w.contains("裁剪")),
            "矩形裁剪不应报警告：{:?}",
            drawing.warnings
        );
        assert!(
            !drawing.stats.unsupported.keys().any(|k| k.contains("裁剪")),
            "矩形裁剪不应记入不支持项：{:?}",
            drawing.stats.unsupported
        );
    }

    #[test]
    fn intersect_clip_rect_applies_to_items_and_svg() {
        let bytes = clip_emf(&[
            rec_with_rect(EMR_INTERSECTCLIPRECT, 100, 200, 500, 600),
            rec_rectangle(),
        ]);
        let drawing = parse_emf(&bytes).unwrap();
        assert_eq!(drawing.items.len(), 1);
        let clip = shape_clip(&drawing, 0).expect("矩形应带有裁剪区域");
        assert_bounds(clip, (10.0, 20.0, 50.0, 60.0));
        assert_no_clip_warning(&drawing);

        let output = super::super::render_svg(
            &drawing,
            &super::super::ConvertOptions {
                trim: false,
                ..Default::default()
            },
        );
        assert!(
            output.svg.contains("<clipPath id=\"clip0\""),
            "SVG: {}",
            output.svg
        );
        assert!(
            output.svg.contains("clipPathUnits=\"userSpaceOnUse\""),
            "SVG: {}",
            output.svg
        );
        assert!(
            output
                .svg
                .contains("<rect x=\"10\" y=\"20\" width=\"40\" height=\"40\"/>"),
            "clipPath 矩形应与裁剪区域一致：{}",
            output.svg
        );
        assert!(
            output.svg.contains("<g clip-path=\"url(#clip0)\">"),
            "SVG: {}",
            output.svg
        );
    }

    #[test]
    fn ext_select_clip_rgn_supports_rect_empty_and_multi_rect() {
        let bytes = clip_emf(&[
            rec_ext_select(5, Some(&rgn_data(&[(200, 100, 700, 400)]))),
            rec_rectangle(),
            // cbRgnData == 0：取消裁剪。
            rec_ext_select(5, None),
            rec_rectangle(),
            // 空区域（nCount == 0）：同样取消裁剪。
            rec_ext_select(5, Some(&rgn_data(&[(100, 100, 200, 200)]))),
            rec_rectangle(),
            rec_ext_select(5, Some(&rgn_data(&[]))),
            rec_rectangle(),
            // 多矩形：退化为外接矩形。
            rec_ext_select(
                5,
                Some(&rgn_data(&[(100, 100, 300, 300), (400, 400, 600, 600)])),
            ),
            rec_rectangle(),
        ]);
        let drawing = parse_emf(&bytes).unwrap();
        assert_eq!(drawing.items.len(), 5);
        assert_bounds(shape_clip(&drawing, 0).unwrap(), (20.0, 10.0, 70.0, 40.0));
        assert!(shape_clip(&drawing, 1).is_none());
        assert_bounds(shape_clip(&drawing, 2).unwrap(), (10.0, 10.0, 20.0, 20.0));
        assert!(shape_clip(&drawing, 3).is_none());
        assert_bounds(shape_clip(&drawing, 4).unwrap(), (10.0, 10.0, 60.0, 60.0));
        assert_no_clip_warning(&drawing);
    }

    #[test]
    fn save_and_restore_dc_preserves_clip() {
        let bytes = clip_emf(&[
            rec_with_rect(EMR_INTERSECTCLIPRECT, 100, 200, 500, 600),
            rec_savedc(),
            rec_with_rect(EMR_INTERSECTCLIPRECT, 300, 400, 800, 900),
            rec_savedc(),
            rec_with_rect(EMR_INTERSECTCLIPRECT, 0, 0, 350, 450),
            rec_rectangle(),
            rec_restoredc(-2),
            rec_rectangle(),
        ]);
        let drawing = parse_emf(&bytes).unwrap();
        assert_eq!(drawing.items.len(), 2);
        assert_bounds(shape_clip(&drawing, 0).unwrap(), (30.0, 40.0, 35.0, 45.0));
        assert_bounds(shape_clip(&drawing, 1).unwrap(), (10.0, 20.0, 50.0, 60.0));
        assert_no_clip_warning(&drawing);
    }

    #[test]
    fn indexed_restore_dc_restores_clip() {
        let bytes = clip_emf(&[
            rec_with_rect(EMR_INTERSECTCLIPRECT, 100, 200, 500, 600),
            rec_savedc(),
            rec_with_rect(EMR_INTERSECTCLIPRECT, 200, 300, 700, 800),
            rec_savedc(),
            rec_with_rect(EMR_INTERSECTCLIPRECT, 250, 350, 600, 700),
            rec_restoredc(1),
            rec_rectangle(),
        ]);
        let drawing = parse_emf(&bytes).unwrap();
        assert_bounds(shape_clip(&drawing, 0).unwrap(), (10.0, 20.0, 50.0, 60.0));
        assert_no_clip_warning(&drawing);
    }

    #[test]
    fn offset_and_exclude_clip_rects_adjust_clip() {
        let bytes = clip_emf(&[
            rec_with_rect(EMR_INTERSECTCLIPRECT, 0, 0, 1000, 1000),
            rec_offset_clip(100, -50),
            rec_rectangle(),
            rec_with_rect(EMR_EXCLUDECLIPRECT, 500, 0, 1500, 1000),
            rec_rectangle(),
        ]);
        let drawing = parse_emf(&bytes).unwrap();
        assert_bounds(shape_clip(&drawing, 0).unwrap(), (10.0, -5.0, 110.0, 95.0));
        assert_bounds(shape_clip(&drawing, 1).unwrap(), (10.0, -5.0, 50.0, 95.0));
        assert_no_clip_warning(&drawing);
    }

    #[test]
    fn select_clip_path_uses_current_path_bounds() {
        let mut begin = vec![0u8; 8];
        put_u32(&mut begin, 0, EMR_BEGINPATH);
        put_u32(&mut begin, 4, 8);
        let mut moveto = vec![0u8; 16];
        put_u32(&mut moveto, 0, EMR_MOVETOEX);
        put_u32(&mut moveto, 4, 16);
        put_i32(&mut moveto, 8, 100);
        put_i32(&mut moveto, 12, 100);
        let mut lineto1 = vec![0u8; 16];
        put_u32(&mut lineto1, 0, EMR_LINETO);
        put_u32(&mut lineto1, 4, 16);
        put_i32(&mut lineto1, 8, 300);
        put_i32(&mut lineto1, 12, 100);
        let mut lineto2 = vec![0u8; 16];
        put_u32(&mut lineto2, 0, EMR_LINETO);
        put_u32(&mut lineto2, 4, 16);
        put_i32(&mut lineto2, 8, 300);
        put_i32(&mut lineto2, 12, 300);
        let mut lineto3 = vec![0u8; 16];
        put_u32(&mut lineto3, 0, EMR_LINETO);
        put_u32(&mut lineto3, 4, 16);
        put_i32(&mut lineto3, 8, 100);
        put_i32(&mut lineto3, 12, 300);
        let mut close = vec![0u8; 8];
        put_u32(&mut close, 0, EMR_CLOSEFIGURE);
        put_u32(&mut close, 4, 8);
        let mut end = vec![0u8; 8];
        put_u32(&mut end, 0, EMR_ENDPATH);
        put_u32(&mut end, 4, 8);
        let mut select = vec![0u8; 12];
        put_u32(&mut select, 0, EMR_SELECTCLIPPATH);
        put_u32(&mut select, 4, 12);
        put_u32(&mut select, 8, 5); // RGN_COPY
        let bytes = clip_emf(&[
            begin,
            moveto,
            lineto1,
            lineto2,
            lineto3,
            close,
            end,
            select,
            rec_rectangle(),
        ]);
        let drawing = parse_emf(&bytes).unwrap();
        assert_eq!(drawing.items.len(), 1);
        assert_bounds(shape_clip(&drawing, 0).unwrap(), (10.0, 10.0, 30.0, 30.0));
        assert_no_clip_warning(&drawing);
    }

    #[test]
    fn clip_covering_whole_item_is_omitted_from_svg() {
        let bytes = clip_emf(&[
            rec_with_rect(EMR_INTERSECTCLIPRECT, -100, -100, 1100, 1100),
            rec_rectangle(),
        ]);
        let drawing = parse_emf(&bytes).unwrap();
        assert!(shape_clip(&drawing, 0).is_some());
        let output = super::super::render_svg(
            &drawing,
            &super::super::ConvertOptions {
                trim: false,
                ..Default::default()
            },
        );
        assert!(
            !output.svg.contains("clipPath"),
            "覆盖整个图元的裁剪应省略：{}",
            output.svg
        );
        assert!(
            !output.svg.contains("clip-path"),
            "覆盖整个图元的裁剪应省略：{}",
            output.svg
        );
    }
}
