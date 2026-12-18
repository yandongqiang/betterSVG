//! 文字转轮廓：用系统字体把 GDI 文字记录转成矢量路径。
//!
//! 这样做的好处是生成的 SVG 不依赖目标电脑上的字体：CAD 图里常用的
//! 宋体、微软雅黑、Arial 等字体在 Word 里不会再被替换成别的字形。
//! 如果系统里找不到可用字体，调用方会退回为 SVG `<text>` 元素。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use ab_glyph::{Font, FontVec, GlyphId, OutlineCurve, Point};
use fontdb::{Database, Family, Query, Stretch, Style, Weight};

use super::Path;

/// 一段已经转成轮廓的文字（坐标在“文字局部坐标”中：x 向右、y 向下，基线 y = 0）。
#[derive(Debug, Clone)]
pub struct OutlinedText {
    pub path: Path,
    /// 文字总宽度（逻辑单位）。
    pub advance: f64,
    /// 基线以上高度（逻辑单位，正数）。
    pub ascent: f64,
    /// 基线以下深度（逻辑单位，正数）。
    pub descent: f64,
    /// 实际使用的字体族名。
    pub family: String,
    pub bold: bool,
    pub italic: bool,
    pub em: f64,
}

/// 输入文字属性。
#[derive(Debug, Clone)]
pub struct TextStyle {
    pub family: String,
    /// LOGFONT.lfWeight，400 为常规，700 为粗体。
    pub weight: u32,
    pub italic: bool,
    /// LOGFONT.lfHeight，负数表示字高（em），正数表示字符单元高度。
    pub height: i32,
}

struct FontStore {
    db: Database,
    faces: Mutex<HashMap<FaceKey, Option<Arc<ResolvedFace>>>>,
    fallbacks: Mutex<Option<Arc<Vec<Arc<FontVec>>>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FaceKey {
    family: String,
    weight: u32,
    italic: bool,
}

struct ResolvedFace {
    primary: Arc<FontVec>,
    family: String,
    bold: bool,
    italic: bool,
}

static STORE: OnceLock<FontStore> = OnceLock::new();

fn store() -> &'static FontStore {
    STORE.get_or_init(|| {
        let mut db = Database::new();
        db.load_system_fonts();
        FontStore {
            db,
            faces: Mutex::new(HashMap::new()),
            fallbacks: Mutex::new(None),
        }
    })
}

/// 现代无衬线中英文字体：优先微软雅黑，其次等线/黑体，最后才是西文字体。
const MODERN_SANS: &[&str] = &[
    "Microsoft YaHei",
    "DengXian",
    "SimHei",
    "Segoe UI",
    "Arial",
    "Noto Sans CJK SC",
];

/// CAD 中常见的 SHX 单线字体在 Windows 字体库里没有对应字体文件，字形也与 TrueType 不同。
/// 统一映射到现代无衬线字体：笔画干净、中西文字形完整，避免回退成宋体/仿宋。
/// 识别时忽略大小写、`@` 竖排前缀，并同时接受带 `.shx` 后缀和去掉后缀的写法。
fn is_shx_font(family: &str) -> bool {
    let lower = family.trim().trim_start_matches('@').to_lowercase();
    let stem = lower.strip_suffix(".shx").unwrap_or(&lower);
    lower.ends_with(".shx")
        || matches!(
            stem,
            "simplex"
                | "txt"
                | "romans"
                | "romand"
                | "romanc"
                | "italic"
                | "hztxt"
                | "hztxtb"
                | "gbcbig"
                | "gbhztxt"
                | "gbenor"
                | "tssdeng"
                | "tssdeng2"
                | "tssdchn"
                | "iso"
                | "chineset"
                | "shx"
        )
}

/// CAD 导出的 EMF 常把 SHX 字体记录成宋体/新宋体/仿宋等旧式衬线字体名。
/// 这类字体笔画粗细对比明显、带衬线，在现代文档里显得老气；默认改用现代无衬线字体渲染。
/// 原字体仍保留在候选列表末尾，作为系统缺少无衬线字体时的兼容兜底。
fn is_legacy_serif_font(family: &str) -> bool {
    let lower = family.trim().trim_start_matches('@').to_lowercase();
    matches!(
        lower.as_str(),
        "宋体"
            | "新宋体"
            | "仿宋"
            | "仿宋_gb2312"
            | "华文宋体"
            | "simsun"
            | "nsimsun"
            | "simsun-extb"
            | "fangsong"
            | "fangsong_gb2312"
            | "stsong"
            | "stfangsong"
            | "songti sc"
    )
}

/// 常见的中文/西文字体别名，减少 EMF 中记录的字体名和系统字体名不一致的情况。
fn alias_candidates(family: &str) -> Vec<String> {
    let trimmed = family.trim().trim_start_matches('@');
    let mut names = Vec::new();
    let push_unique = |names: &mut Vec<String>, value: &str| {
        if !value.is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case(value)) {
            names.push(value.to_string());
        }
    };
    if !trimmed.is_empty() {
        if is_shx_font(trimmed) {
            // SHX 名称在系统里不存在，直接换用现代无衬线字体，不保留 .shx 候选。
            for value in MODERN_SANS {
                push_unique(&mut names, value);
            }
            return names;
        }
        if is_legacy_serif_font(trimmed) {
            // 旧式衬线中文字体默认换成现代无衬线，再追加原字体的兼容别名。
            for value in MODERN_SANS {
                push_unique(&mut names, value);
            }
            let lower = trimmed.to_lowercase();
            const LEGACY_COMPAT: &[(&str, &[&str])] = &[
                ("宋体", &["SimSun", "NSimSun", "Songti SC"]),
                ("新宋体", &["NSimSun", "SimSun"]),
                ("仿宋", &["FangSong", "STFangsong"]),
                (
                    "仿宋_gb2312",
                    &["FangSong_GB2312", "FangSong", "STFangsong"],
                ),
                ("华文宋体", &["STSong", "SimSun"]),
                ("simsun", &["NSimSun", "Songti SC"]),
                ("nsimsun", &["SimSun", "Songti SC"]),
                ("simsun-extb", &["SimSun"]),
                ("fangsong", &["STFangsong", "SimSun"]),
                ("fangsong_gb2312", &["FangSong", "STFangsong", "SimSun"]),
                ("stsong", &["SimSun", "Songti SC"]),
                ("stfangsong", &["FangSong", "SimSun"]),
                ("songti sc", &["SimSun", "STSong"]),
            ];
            for (key, values) in LEGACY_COMPAT {
                if *key == lower {
                    for value in *values {
                        push_unique(&mut names, value);
                    }
                }
            }
            push_unique(&mut names, trimmed);
            return names;
        }
        names.push(trimmed.to_string());
    }
    const ALIASES: &[(&str, &[&str])] = &[
        ("黑体", &["SimHei", "Microsoft YaHei"]),
        ("微软雅黑", &["Microsoft YaHei"]),
        ("楷体", &["KaiTi", "STKaiti"]),
        ("等线", &["DengXian"]),
        ("隶书", &["LiSu"]),
        ("幼圆", &["YouYuan"]),
        ("华文楷体", &["STKaiti"]),
        ("华文黑体", &["STHeiti", "SimHei"]),
        ("Times New Roman", &["Times", "Liberation Serif"]),
        ("Arial", &["Liberation Sans", "Helvetica"]),
        ("Courier New", &["Liberation Mono", "Courier"]),
    ];
    let lower = trimmed.to_lowercase();
    for (key, values) in ALIASES {
        if key.to_lowercase() == lower {
            for value in *values {
                push_unique(&mut names, value);
            }
        }
    }
    names
}

/// 精确按字体族名查询（不再展开别名，候选列表已由 `alias_candidates` 展开）。
fn query_face(db: &Database, family: &str, weight: u32, italic: bool) -> Option<fontdb::ID> {
    let query = Query {
        families: &[Family::Name(family)],
        weight: Weight(weight.clamp(1, 1000) as u16),
        stretch: Stretch::Normal,
        style: if italic { Style::Italic } else { Style::Normal },
    };
    db.query(&query)
}

fn load_font(db: &Database, id: fontdb::ID) -> Option<Arc<FontVec>> {
    db.with_face_data(id, |data, index| {
        FontVec::try_from_vec_and_index(data.to_vec(), index)
            .ok()
            .map(Arc::new)
    })
    .flatten()
}

fn load_named_face(
    db: &Database,
    family: &str,
    weight: u32,
    italic: bool,
) -> Option<(fontdb::ID, Arc<FontVec>)> {
    let id = query_face(db, family, weight, italic)?;
    let font = load_font(db, id)?;
    Some((id, font))
}

impl FontStore {
    fn resolve(&self, style: &TextStyle) -> Option<Arc<ResolvedFace>> {
        let key = FaceKey {
            family: style.family.trim().trim_start_matches('@').to_string(),
            weight: style.weight.clamp(1, 1000),
            italic: style.italic,
        };
        if let Some(cached) = self
            .faces
            .lock()
            .ok()
            .and_then(|map| map.get(&key).cloned())
        {
            return cached;
        }
        let resolved = self.resolve_uncached(&key);
        if let Ok(mut map) = self.faces.lock() {
            const MAX_FONT_FACE_CACHE: usize = 512;
            if map.len() >= MAX_FONT_FACE_CACHE && !map.contains_key(&key) {
                if let Some(evict_key) = map
                    .iter()
                    .find(|(_, v)| v.is_none())
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&evict_key);
                } else {
                    map.clear();
                }
            }
            map.insert(key, resolved.clone());
        }
        resolved
    }

    fn resolve_uncached(&self, key: &FaceKey) -> Option<Arc<ResolvedFace>> {
        // 先按请求的字体族查找，找不到时退回现代无衬线中英文字体。
        // 宋体/仿宋等旧式衬线字体已由 alias_candidates 提前映射到无衬线候选。
        let mut candidates = alias_candidates(&key.family);
        for fallback in [
            "Microsoft YaHei",
            "DengXian",
            "SimHei",
            "Segoe UI",
            "Arial",
            "Noto Sans CJK SC",
            "SimSun",
            "DejaVu Sans",
        ] {
            if !candidates.iter().any(|c| c.eq_ignore_ascii_case(fallback)) {
                candidates.push(fallback.to_string());
            }
        }
        for candidate in &candidates {
            if let Some((id, primary)) =
                load_named_face(&self.db, candidate, key.weight, key.italic)
            {
                // 优先报告命中的候选名（如 Microsoft YaHei），避免取到本地化名后难以核对。
                let resolved_family = self
                    .db
                    .faces()
                    .find(|f| f.id == id)
                    .map(|f| {
                        f.families
                            .iter()
                            .find(|(name, _)| name.eq_ignore_ascii_case(candidate))
                            .or_else(|| f.families.first())
                            .map(|(name, _)| name.clone())
                    })
                    .flatten()
                    .unwrap_or_else(|| candidate.clone());
                return Some(Arc::new(ResolvedFace {
                    primary,
                    family: resolved_family,
                    bold: key.weight >= 600,
                    italic: key.italic,
                }));
            }
        }
        // 最后尝试通用无衬线字体。
        let id = self.db.query(&Query {
            families: &[Family::SansSerif],
            weight: Weight(key.weight.clamp(1, 1000) as u16),
            stretch: Stretch::Normal,
            style: if key.italic {
                Style::Italic
            } else {
                Style::Normal
            },
        })?;
        let primary = load_font(&self.db, id)?;
        let resolved_family = self
            .db
            .faces()
            .find(|f| f.id == id)
            .and_then(|f| f.families.first().map(|(n, _)| n.clone()))?;
        Some(Arc::new(ResolvedFace {
            primary,
            family: resolved_family,
            bold: key.weight >= 600,
            italic: key.italic,
        }))
    }

    fn fallbacks(&self) -> Arc<Vec<Arc<FontVec>>> {
        if let Ok(guard) = self.fallbacks.lock()
            && let Some(list) = guard.as_ref()
        {
            return list.clone();
        }
        let mut list = Vec::new();
        let mut seen = Vec::new();
        for family in [
            "Microsoft YaHei",
            "DengXian",
            "SimHei",
            "Segoe UI Symbol",
            "Segoe UI",
            "Arial",
            "Noto Sans CJK SC",
            "SimSun",
            "DejaVu Sans",
        ] {
            if let Some(id) = query_face(&self.db, family, 400, false) {
                if seen.contains(&id) {
                    continue;
                }
                seen.push(id);
                if let Some(font) = load_font(&self.db, id) {
                    list.push(font);
                }
            }
        }
        let list = Arc::new(list);
        if let Ok(mut guard) = self.fallbacks.lock() {
            *guard = Some(list.clone());
        }
        list
    }
}

fn near(a: Point, b: Point) -> bool {
    (a.x - b.x).abs() < 0.02 && (a.y - b.y).abs() < 0.02
}

/// 把一个字形轮廓追加到文字局部路径。`scale` 为“字体单位 → 逻辑单位”。
#[allow(clippy::too_many_arguments)]
fn append_glyph(
    path: &mut Path,
    font: &FontVec,
    glyph: GlyphId,
    origin_x: f64,
    baseline_y: f64,
    scale: f64,
) {
    let Some(outline) = font.outline(glyph) else {
        return;
    };
    let tx = |p: Point| origin_x + p.x as f64 * scale;
    let ty = |p: Point| baseline_y - p.y as f64 * scale;

    let mut current: Option<Point> = None;
    let mut contour_open = false;

    let finish_contour = |path: &mut Path, contour_open: &mut bool| {
        if *contour_open {
            path.close();
            *contour_open = false;
        }
    };

    for curve in &outline.curves {
        let (start, kind) = match curve {
            OutlineCurve::Line(p0, p1) => (*p0, GlyphSegment::Line(*p1)),
            OutlineCurve::Quad(p0, p1, p2) => (*p0, GlyphSegment::Quad(*p1, *p2)),
            OutlineCurve::Cubic(p0, p1, p2, p3) => (*p0, GlyphSegment::Cubic(*p1, *p2, *p3)),
        };
        let continues = current.is_some_and(|c| near(c, start));
        if !continues {
            finish_contour(path, &mut contour_open);
            path.move_to(tx(start), ty(start));
            contour_open = true;
        }
        match kind {
            GlyphSegment::Line(p1) => path.line_to(tx(p1), ty(p1)),
            GlyphSegment::Quad(p1, p2) => path.quad_to(tx(p1), ty(p1), tx(p2), ty(p2)),
            GlyphSegment::Cubic(p1, p2, p3) => {
                path.cubic_to(tx(p1), ty(p1), tx(p2), ty(p2), tx(p3), ty(p3))
            }
        }
        current = Some(match kind {
            GlyphSegment::Line(p1) => p1,
            GlyphSegment::Quad(_, p2) => p2,
            GlyphSegment::Cubic(_, _, p3) => p3,
        });
    }
    finish_contour(path, &mut contour_open);
}

enum GlyphSegment {
    Line(Point),
    Quad(Point, Point),
    Cubic(Point, Point, Point),
}

/// 把一段文字转成轮廓路径。
///
/// - `text`：文字内容。`glyph_indices` 为 true 时，每个字符元素被当作字形索引（低位 16 位）。
/// - `dx`：GDI 记录的字符间距数组（相邻字符原点的距离，逻辑单位）；提供时会覆盖字体的默认步进。
///
/// 返回 `None` 表示系统里找不到可用字体，调用方应退回 SVG 文本。
pub fn outline_text(
    style: &TextStyle,
    text: &str,
    glyph_indices: bool,
    dx: Option<&[f64]>,
) -> Option<OutlinedText> {
    let store = store();
    let face = store.resolve(style)?;
    let primary = &face.primary;

    let upem = primary.units_per_em().unwrap_or(1000.0).max(1.0);
    let ascent_units = primary.ascent_unscaled().max(0.0);
    let descent_units = primary.descent_unscaled().min(0.0).abs();
    let em_logical = if style.height < 0 {
        style.height.unsigned_abs() as f64
    } else if style.height > 0 {
        // 正数高度表示字符单元高度（含内部行距）。
        let cell_units =
            (ascent_units + descent_units + primary.line_gap_unscaled().max(0.0)).max(upem);
        style.height as f64 * upem as f64 / cell_units as f64
    } else {
        12.0
    };
    if em_logical <= 0.0 || !em_logical.is_finite() {
        return None;
    }
    let scale = em_logical / upem as f64;
    let ascent = ascent_units as f64 * scale;
    let descent = descent_units as f64 * scale;

    // 逐字符解析字形（必要时回退到其它字体）。
    enum Item {
        Glyph {
            font: usize,
            glyph: GlyphId,
            natural: f64,
        },
        Blank {
            advance: f64,
        },
    }
    let mut items: Vec<Item> = Vec::new();
    let mut fallbacks: Option<Arc<Vec<Arc<FontVec>>>> = None;

    for ch in text.chars() {
        if glyph_indices {
            let index = (ch as u32 & 0xFFFF) as u16;
            let glyph = GlyphId(index);
            let natural = primary.h_advance_unscaled(glyph) as f64 * scale;
            items.push(Item::Glyph {
                font: 0,
                glyph,
                natural,
            });
            continue;
        }
        if ch == '\0' || ch == '\r' || ch == '\n' {
            items.push(Item::Blank { advance: 0.0 });
            continue;
        }
        let gid = primary.glyph_id(ch);
        if gid.0 != 0 {
            let natural = primary.h_advance_unscaled(gid) as f64 * scale;
            items.push(Item::Glyph {
                font: 0,
                glyph: gid,
                natural,
            });
            continue;
        }
        // 主字体缺字：在回退字体里找。
        if fallbacks.is_none() {
            fallbacks = Some(store.fallbacks());
        }
        let mut found = None;
        if let Some(list) = &fallbacks {
            for (idx, font) in list.iter().enumerate() {
                let g = font.glyph_id(ch);
                if g.0 != 0 {
                    let font_upem = font.units_per_em().unwrap_or(1000.0).max(1.0) as f64;
                    let natural = font.h_advance_unscaled(g) as f64 * (em_logical / font_upem);
                    found = Some(Item::Glyph {
                        font: idx + 1,
                        glyph: g,
                        natural,
                    });
                    break;
                }
            }
        }
        items.push(found.unwrap_or(Item::Blank {
            advance: em_logical * 0.5,
        }));
    }

    // 计算每个字形的原点位置。
    let use_dx = dx.is_some_and(|d| d.len() + 1 >= items.len() && !items.is_empty());
    let dx = dx.unwrap_or(&[]);
    let mut path = Path::new();
    let mut pen_x = 0.0_f64;

    for (i, item) in items.iter().enumerate() {
        match item {
            Item::Blank { advance } => {
                let step = if use_dx && i < dx.len() && dx[i].is_finite() {
                    dx[i]
                } else {
                    *advance
                };
                pen_x += step;
            }
            Item::Glyph {
                font,
                glyph,
                natural,
            } => {
                let target = if *font == 0 {
                    &face.primary
                } else {
                    let fallbacks = fallbacks.as_ref()?;
                    fallbacks.get(font - 1)?
                };
                let font_upem = target.units_per_em().unwrap_or(1000.0).max(1.0) as f64;
                let glyph_scale = em_logical / font_upem;
                append_glyph(&mut path, target, *glyph, pen_x, 0.0, glyph_scale);
                let step = if use_dx && i < dx.len() && dx[i].is_finite() {
                    dx[i]
                } else {
                    // 回退字体保持同样的 em 高度，因此按字体自身 advance 计算。
                    if *font == 0 {
                        *natural
                    } else {
                        target.h_advance_unscaled(*glyph) as f64 * glyph_scale
                    }
                };
                pen_x += step;
            }
        }
    }

    // 文字总宽度：循环里每个字符的步进（dx 或字体步进）都已累加到 pen_x，
    // pen_x 就是最后一个字符之后的原点位置。此前在 dx 分支又加了一次末字符步进，
    // 会把 advance 算大一整个字符宽，导致右对齐/居中对齐偏移、光标位置前进过多。
    let advance = pen_x;

    Some(OutlinedText {
        path,
        advance,
        ascent,
        descent,
        family: face.family.clone(),
        bold: face.bold,
        italic: face.italic,
        em: em_logical,
    })
}

/// 不依赖字体的粗略文字宽度估算（用于没有可用字体时的 SVG 回退文本）。
pub fn estimate_text_width(text: &str, em: f64) -> f64 {
    text.chars()
        .map(|c| {
            if c.is_ascii_whitespace() {
                em * 0.3
            } else if c.is_ascii() {
                em * 0.58
            } else {
                em * 1.0
            }
        })
        .sum()
}

/// SVG `<text>` 回退文本使用的字体族列表。旧式宋体/仿宋和 SHX 名换成现代无衬线字体，
/// 其它字体保留原名并补上通用无衬线兜底，避免浏览器在缺字时落到衬线字体。
pub fn css_font_family(family: &str) -> String {
    let trimmed = family.trim().trim_start_matches('@');
    if trimmed.is_empty() {
        return "sans-serif".into();
    }
    if is_shx_font(trimmed) || is_legacy_serif_font(trimmed) {
        return "Microsoft YaHei, DengXian, SimHei, sans-serif".into();
    }
    let lower = trimmed.to_lowercase();
    if lower == "sans-serif" || lower == "serif" || lower == "monospace" {
        return lower;
    }
    format!("{trimmed}, sans-serif")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modern_sans_name(family: &str) -> bool {
        let lower = family.to_lowercase();
        lower.contains("yahei")
            || lower.contains("dengxian")
            || lower.contains("simhei")
            || family.contains("微软雅黑")
            || family.contains("等线")
            || family.contains("黑体")
    }

    fn legacy_serif_name(family: &str) -> bool {
        let lower = family.to_lowercase();
        lower.contains("simsun")
            || lower.contains("nsimsun")
            || lower.contains("fangsong")
            || family.contains("宋体")
            || family.contains("仿宋")
    }

    #[test]
    fn chinese_text_outlines_to_nonempty_path() {
        // 常见中文字体（或其别名）应当能把「中文测试」转成真实字形轮廓，
        // 而不是返回空路径或退回豆腐块。
        let style = TextStyle {
            family: "宋体".into(),
            weight: 400,
            italic: false,
            height: -40,
        };
        let outlined = outline_text(&style, "中文测试", false, None).expect("系统应有可用中文字体");
        assert!(!outlined.path.is_empty(), "中文轮廓路径不应为空");
        assert!(outlined.path.cmds.len() > 4, "中文轮廓应包含多个曲线命令");
        assert!(outlined.advance > 0.0 && outlined.advance.is_finite());
        assert!(outlined.ascent > 0.0 && outlined.descent >= 0.0);
        // 基线在 y=0，字形主体应位于基线之上（y 为负）。
        let bounds = outlined.path.bounds.expect("路径应有包围盒");
        assert!(bounds.min_y < 0.0, "字形应向上延伸到基线以上");
    }

    #[test]
    fn dx_array_is_not_counted_twice_in_advance() {
        // dx[i] 是第 i 个字符到下一个字符原点的距离；n 个字符的 dx 之和即为总宽度。
        // 循环已经把所有 dx 累加进 pen_x，不能再额外加一次末字符步进。
        let style = TextStyle {
            family: "Arial".into(),
            weight: 400,
            italic: false,
            height: -20,
        };
        let dx = [10.0_f64, 12.0, 14.0];
        let outlined = outline_text(&style, "ABC", false, Some(&dx)).expect("应有可用字体");
        assert!(
            (outlined.advance - 36.0).abs() < 1e-6,
            "期望总宽 36，实际 {}",
            outlined.advance
        );
    }

    #[test]
    fn alias_candidates_expand_chinese_names() {
        // 宋体默认映射为现代无衬线字体，同时保留 SimSun 作为兼容兜底。
        let names = alias_candidates("宋体");
        assert_eq!(names.first().map(String::as_str), Some("Microsoft YaHei"));
        assert!(names.iter().any(|n| n == "SimSun"));
        // 带 @ 前缀的竖排字体名应被去掉前缀。
        let names = alias_candidates("@微软雅黑");
        assert!(names.iter().any(|n| n == "Microsoft YaHei"));
        assert!(!names.iter().any(|n| n.starts_with('@')));
    }

    #[test]
    fn shx_font_names_map_to_modern_sans() {
        for name in [
            "simplex.shx",
            "Simplex.SHX",
            "romans.shx",
            "txt.shx",
            "hztxt.shx",
            "@hztxt.shx",
            "gbcbig.shx",
            "tssdeng.shx",
            "tssdeng2.shx",
            "tssdchn.shx",
            "gbenor.shx",
            "simplex",
            "hztxt",
            "chineset",
        ] {
            let names = alias_candidates(name);
            assert_eq!(
                names.first().map(String::as_str),
                Some("Microsoft YaHei"),
                "{name} 应优先映射到微软雅黑"
            );
            assert!(
                !names.iter().any(|n| n.to_lowercase().ends_with(".shx")),
                "{name} 不应保留无法加载的 .shx 候选：{names:?}"
            );
        }
    }

    #[test]
    fn shx_text_outlines_to_clean_closed_curves() {
        for family in [
            "simplex.shx",
            "HZTXT.SHX",
            "romans.shx",
            "gbcbig.shx",
            "tssdeng.shx",
            "gbenor.shx",
        ] {
            let style = TextStyle {
                family: family.into(),
                weight: 400,
                italic: false,
                height: -40,
            };
            let outlined = outline_text(&style, "中文 ABC 123", false, None)
                .unwrap_or_else(|| panic!("{family} 应能解析到可用字体"));
            assert!(!outlined.path.is_empty(), "{family} 应生成非空字形轮廓");
            assert!(
                modern_sans_name(&outlined.family) && !legacy_serif_name(&outlined.family),
                "{family} 实际解析到 {:?}，应优先现代无衬线字体",
                outlined.family
            );
            let (mut moves, mut closes, mut curves) = (0usize, 0usize, 0usize);
            for cmd in &outlined.path.cmds {
                match cmd {
                    crate::converter::PathCmd::MoveTo(..) => moves += 1,
                    crate::converter::PathCmd::Close => closes += 1,
                    crate::converter::PathCmd::QuadTo(..)
                    | crate::converter::PathCmd::CubicTo(..) => curves += 1,
                    _ => {}
                }
            }
            assert!(moves > 0, "{family} 轮廓应包含子路径");
            assert_eq!(moves, closes, "{family} 每个轮廓都应闭合");
            assert!(curves > 0, "{family} 字形应保留曲线命令而不是粗糙折线");
        }
    }

    #[test]
    fn legacy_serif_names_render_with_modern_sans() {
        for family in ["宋体", "新宋体", "仿宋", "SimSun", "NSimSun", "FangSong"] {
            let style = TextStyle {
                family: family.into(),
                weight: 400,
                italic: false,
                height: -40,
            };
            let outlined = outline_text(&style, "中文测试", false, None)
                .unwrap_or_else(|| panic!("{family} 应能解析到可用字体"));
            assert!(!outlined.path.is_empty(), "{family} 应生成非空轮廓");
            assert!(
                modern_sans_name(&outlined.family) && !legacy_serif_name(&outlined.family),
                "{family} 实际解析到 {:?}，旧式衬线字体应默认改用现代无衬线",
                outlined.family
            );
        }
    }

    #[test]
    fn common_chinese_and_western_fonts_still_resolve() {
        for (family, text) in [
            ("Microsoft YaHei", "中文测试"),
            ("等线", "中文测试"),
            ("黑体", "中文测试"),
            ("楷体", "中文测试"),
            ("Arial", "ABC 123"),
            ("Segoe UI", "ABC 123"),
            ("Times New Roman", "ABC 123"),
        ] {
            let style = TextStyle {
                family: family.into(),
                weight: 400,
                italic: false,
                height: -24,
            };
            let outlined = outline_text(&style, text, false, None)
                .unwrap_or_else(|| panic!("{family} 应能解析到可用字体"));
            assert!(!outlined.path.is_empty(), "{family} 应生成非空轮廓");
            assert!(outlined.advance > 0.0 && outlined.advance.is_finite());
        }
    }

    #[test]
    fn css_font_family_maps_legacy_names_to_sans() {
        assert_eq!(
            css_font_family("宋体"),
            "Microsoft YaHei, DengXian, SimHei, sans-serif"
        );
        assert_eq!(
            css_font_family("simplex.shx"),
            "Microsoft YaHei, DengXian, SimHei, sans-serif"
        );
        assert_eq!(css_font_family("Arial"), "Arial, sans-serif");
        assert_eq!(css_font_family(""), "sans-serif");
        assert_eq!(css_font_family("sans-serif"), "sans-serif");
    }
}
