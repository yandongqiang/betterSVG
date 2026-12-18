//! 设置持久化：把转换选项、ACI 映射表与界面开关保存为 JSON 配置文件。
//!
//! 为了不增加可执行文件体积，这里手写了一个极简 JSON 读写器：
//! - 顶层是扁平的键值对象（数值 / 布尔 / 字符串），未知字段直接忽略；
//! - 缺失字段或类型不正确的字段回退到 `Default`；
//! - 整份配置解析失败时由调用方回退到 `Default`，不会崩溃；
//! - ACI 表每行编码为一个字符串 `"线宽,线色,填充色"`（颜色为 6 位十六进制 RGB）。
//!
//! 配置路径：`%APPDATA%\bettersvg\settings.json`；`APPDATA` 缺失时回退到
//! 可执行文件所在目录下的 `bettersvg\settings.json`。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use bettersvg::converter::{
    AciEntry, BackgroundMode, ColorMode, ConvertOptions, FillColorMode, ImageSizeMode,
    LineWidthMode, Rgb, UnitSystem,
};

/// 配置目录名。
pub const SETTINGS_DIR_NAME: &str = "bettersvg";
/// 配置文件名。
pub const SETTINGS_FILE_NAME: &str = "settings.json";
/// 配置格式版本。
const SETTINGS_VERSION: u32 = 1;

/// 需要持久化的全部设置。
#[derive(Debug, Clone)]
pub struct Settings {
    pub options: ConvertOptions,
    /// 是否自动读取剪贴板并更新预览。
    pub auto_read: bool,
    /// 是否在检测到新的 CAD 剪贴板内容时自动转换并写回剪贴板。
    pub auto_convert: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            options: ConvertOptions::default(),
            auto_read: true,
            auto_convert: false,
        }
    }
}

// ---------------------------------------------------------------------------
// 路径与读写
// ---------------------------------------------------------------------------

/// 解析配置路径（纯函数，便于单测）。
///
/// 优先 `%APPDATA%\bettersvg\settings.json`；`APPDATA` 缺失或为空时回退到
/// 可执行文件所在目录；两者都不可用时退回当前目录。
pub fn resolve_settings_path(appdata: Option<OsString>, exe_dir: Option<PathBuf>) -> PathBuf {
    let base = match appdata {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir).join(SETTINGS_DIR_NAME),
        _ => match exe_dir {
            Some(dir) => dir.join(SETTINGS_DIR_NAME),
            None => PathBuf::from(SETTINGS_DIR_NAME),
        },
    };
    base.join(SETTINGS_FILE_NAME)
}

/// 当前平台的默认配置路径。
pub fn default_settings_path() -> PathBuf {
    let appdata = std::env::var_os("APPDATA");
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|dir| dir.to_path_buf()));
    resolve_settings_path(appdata, exe_dir)
}

/// 加载默认路径的配置；文件不存在或解析失败时返回默认设置。
pub fn load_default() -> Settings {
    load_from_path(&default_settings_path())
}

/// 从指定路径加载配置；文件不存在或解析失败时返回默认设置。
pub fn load_from_path(path: &Path) -> Settings {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_settings_json(&text).unwrap_or_default(),
        Err(_) => Settings::default(),
    }
}

/// 把配置写入指定路径（目录不存在时自动创建）。
///
/// 先写临时文件再重命名，避免写到一半被强制结束时留下半截配置；
/// 重命名失败时退回直接写入。
pub fn save_to_path(path: &Path, settings: &Settings) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("无法创建配置目录：{e}"))?;
        }
    }
    let text = serialize_settings(settings);
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    if let Err(rename_err) =
        std::fs::write(&tmp, text.as_bytes()).and_then(|()| std::fs::rename(&tmp, path))
    {
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(path, text.as_bytes()).map_err(|write_err| {
            format!("无法原子写入配置文件（重命名失败：{rename_err}；直接写入失败：{write_err}）")
        })?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 序列化
// ---------------------------------------------------------------------------

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_f64(value: f64) -> String {
    if value.is_finite() {
        // Rust 的 Debug 浮点格式是最短可往返表示，且符合 JSON 数字语法。
        format!("{value:?}")
    } else {
        "0.0".to_string()
    }
}

fn hex_rgb(rgb: Rgb) -> String {
    format!("{:02x}{:02x}{:02x}", rgb.r, rgb.g, rgb.b)
}

fn image_size_mode_name(mode: ImageSizeMode) -> &'static str {
    match mode {
        ImageSizeMode::DontChange => "dont_change",
        ImageSizeMode::ScalePercent(_) => "scale_percent",
        ImageSizeMode::TargetWidthInch(_) => "target_width_inch",
        ImageSizeMode::TargetHeightInch(_) => "target_height_inch",
        ImageSizeMode::Ratio { .. } => "ratio",
    }
}

/// 把设置序列化为扁平 JSON 文本。
pub fn serialize_settings(settings: &Settings) -> String {
    let o = &settings.options;
    let mut lines: Vec<String> = Vec::new();
    let mut push = |key: &str, value: String| {
        lines.push(format!("  {}: {}", json_escape(key), value));
    };
    push("version", SETTINGS_VERSION.to_string());
    push("trim", o.trim.to_string());
    push("margin_mm", json_f64(o.margin_mm));
    push(
        "background",
        json_escape(match o.background {
            BackgroundMode::Transparent => "transparent",
            BackgroundMode::White => "white",
        }),
    );
    push(
        "color_mode",
        json_escape(match o.color_mode {
            ColorMode::Preserve => "preserve",
            ColorMode::WhiteToBlack => "white_to_black",
            ColorMode::Monochrome => "monochrome",
        }),
    );
    push("line_scale", json_f64(o.line_scale));
    push("min_line_width_mm", json_f64(o.min_line_width_mm));
    push("output_scale", json_f64(o.output_scale));
    push(
        "line_width_mode",
        json_escape(match o.line_width_mode {
            LineWidthMode::KeepThin => "keep_thin",
            LineWidthMode::FixedInch => "fixed_inch",
            LineWidthMode::Multiplier => "multiplier",
            LineWidthMode::Advanced => "advanced",
        }),
    );
    push("fixed_width_inch", json_f64(o.fixed_width_inch));
    push(
        "fill_color_mode",
        json_escape(match o.fill_color_mode {
            FillColorMode::AllBlack => "all_black",
            FillColorMode::Keep => "keep",
            FillColorMode::Advanced => "advanced",
        }),
    );
    push(
        "image_size_mode",
        json_escape(image_size_mode_name(o.image_size_mode)),
    );
    match o.image_size_mode {
        ImageSizeMode::DontChange => {}
        ImageSizeMode::ScalePercent(v) => push("image_size_percent", json_f64(v)),
        ImageSizeMode::TargetWidthInch(v) => push("image_size_width_inch", json_f64(v)),
        ImageSizeMode::TargetHeightInch(v) => push("image_size_height_inch", json_f64(v)),
        ImageSizeMode::Ratio {
            wmf_inch,
            drawing_units,
        } => {
            push("image_size_wmf_inch", json_f64(wmf_inch));
            push("image_size_drawing_units", json_f64(drawing_units));
        }
    }
    push("rotation_deg", json_f64(o.rotation_deg));
    push("white_line_to_black", o.white_line_to_black.to_string());
    push("margin_percent", json_f64(o.margin_percent));
    push("remove_unneeded_lines", o.remove_unneeded_lines.to_string());
    push(
        "unit_system",
        json_escape(match o.unit_system {
            UnitSystem::Imperial => "imperial",
            UnitSystem::Metric => "metric",
        }),
    );
    for (idx, entry) in o.aci_table.entries.iter().enumerate() {
        let aci = idx + 1;
        if aci > 255 {
            break;
        }
        push(
            &format!("aci_{aci}"),
            json_escape(&format!(
                "{},{},{}",
                json_f64(entry.width_inch),
                hex_rgb(entry.line_color),
                hex_rgb(entry.fill_color)
            )),
        );
    }
    push("auto_read", settings.auto_read.to_string());
    push("auto_convert", settings.auto_convert.to_string());
    format!("{{\n{}\n}}\n", lines.join(",\n"))
}

// ---------------------------------------------------------------------------
// 解析
// ---------------------------------------------------------------------------

enum JsonValue {
    Str(String),
    Num(f64),
    Bool(bool),
    Empty,
}

struct Parser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            bytes: text.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn expect(&mut self, expected: u8) -> Result<(), String> {
        self.skip_ws();
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!(
                "配置第 {} 字节处缺少 '{}'",
                self.pos, expected as char
            ))
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| "配置中的 \\u 转义不完整".to_string())?;
        let text = std::str::from_utf8(slice).map_err(|_| "配置中的 \\u 转义非法".to_string())?;
        let value =
            u16::from_str_radix(text, 16).map_err(|_| "配置中的 \\u 转义非法".to_string())?;
        self.pos += 4;
        Ok(value)
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let Some(&b) = self.bytes.get(self.pos) else {
                return Err("配置 JSON 字符串未结束".into());
            };
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let Some(&esc) = self.bytes.get(self.pos) else {
                        return Err("配置 JSON 转义不完整".into());
                    };
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                // 高代理项：尝试与紧随的低代理项组合。
                                if self.bytes.get(self.pos) == Some(&b'\\')
                                    && self.bytes.get(self.pos + 1) == Some(&b'u')
                                {
                                    let saved_pos = self.pos;
                                    self.pos += 2;
                                    let low = self.parse_hex4()?;
                                    if (0xDC00..=0xDFFF).contains(&low) {
                                        let cp = 0x10000
                                            + (((code - 0xD800) as u32) << 10)
                                            + (low - 0xDC00) as u32;
                                        out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                                    } else {
                                        // 紧随的 \uXXXX 不是低代理项，回退游标避免吞字符。
                                        self.pos = saved_pos;
                                        out.push('\u{FFFD}');
                                    }
                                } else {
                                    out.push('\u{FFFD}');
                                }
                            } else {
                                out.push(char::from_u32(code as u32).unwrap_or('\u{FFFD}'));
                            }
                        }
                        _ => return Err("配置 JSON 含有无效转义".into()),
                    }
                }
                _ => {
                    if b < 0x20 {
                        return Err("配置 JSON 字符串包含未转义控制字符".into());
                    }
                    let start = self.pos;
                    let rest = &self.text[start..];
                    let ch = rest
                        .chars()
                        .next()
                        .ok_or_else(|| "配置 JSON 字符串未结束".to_string())?;
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
                }
            }
        }
    }

    /// 跳过任意 JSON 值（用于忽略未知字段，包括嵌套对象/数组）。
    fn skip_value(&mut self, depth: usize) -> Result<(), String> {
        if depth > 32 {
            return Err("配置 JSON 嵌套过深".into());
        }
        self.skip_ws();
        match self.peek() {
            Some(b'"') => {
                self.parse_string()?;
                Ok(())
            }
            Some(b'{') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_ws();
                    self.parse_string()?;
                    self.expect(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err("配置 JSON 对象格式错误".into()),
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err("配置 JSON 数组格式错误".into()),
                    }
                }
            }
            Some(b't') => self.skip_literal(b"true"),
            Some(b'f') => self.skip_literal(b"false"),
            Some(b'n') => self.skip_literal(b"null"),
            Some(_) => self.skip_number_token(),
            None => Err("配置 JSON 意外结束".into()),
        }
    }

    fn skip_literal(&mut self, literal: &[u8]) -> Result<(), String> {
        if self.bytes.get(self.pos..self.pos + literal.len()) == Some(literal) {
            self.pos += literal.len();
            Ok(())
        } else {
            Err("配置 JSON 字面量格式错误".into())
        }
    }

    fn skip_number_token(&mut self) -> Result<(), String> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err("配置 JSON 数值格式错误".into()),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("配置 JSON 小数部分格式错误".into());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("配置 JSON 指数部分格式错误".into());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        Ok(())
    }

    fn parse_value(&mut self) -> Result<JsonValue, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'"') => Ok(JsonValue::Str(self.parse_string()?)),
            Some(b'{') | Some(b'[') => {
                self.skip_value(0)?;
                Ok(JsonValue::Empty)
            }
            Some(b't') => {
                self.skip_literal(b"true")?;
                Ok(JsonValue::Bool(true))
            }
            Some(b'f') => {
                self.skip_literal(b"false")?;
                Ok(JsonValue::Bool(false))
            }
            Some(b'n') => {
                self.skip_literal(b"null")?;
                Ok(JsonValue::Empty)
            }
            Some(_) => {
                let start = self.pos;
                self.skip_number_token()?;
                let text = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| "配置 JSON 数值非法".to_string())?;
                let num = text
                    .parse::<f64>()
                    .map_err(|_| "配置 JSON 数值非法".to_string())?;
                Ok(JsonValue::Num(num))
            }
            None => Err("配置 JSON 意外结束".into()),
        }
    }
}

fn parse_hex_rgb(text: &str) -> Option<Rgb> {
    let text = text.trim().strip_prefix('#').unwrap_or(text.trim());
    if text.len() != 6 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&text[0..2], 16).ok()?;
    let g = u8::from_str_radix(&text[2..4], 16).ok()?;
    let b = u8::from_str_radix(&text[4..6], 16).ok()?;
    Some(Rgb::new(r, g, b))
}

fn parse_aci_row(text: &str) -> Option<AciEntry> {
    let mut parts = text.split(',');
    let width = parts.next()?.trim().parse::<f64>().ok()?;
    if !width.is_finite() {
        return None;
    }
    let line_color = parse_hex_rgb(parts.next()?)?;
    let fill_color = parse_hex_rgb(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(AciEntry {
        width_inch: width.clamp(0.0, 10.0),
        line_color,
        fill_color,
    })
}

/// 解析过程中累积数值型枚举（图像尺寸）参数，待整轮解析完成后生成最终枚举。
struct Builder {
    settings: Settings,
    image_mode: Option<String>,
    percent: f64,
    width_inch: f64,
    height_inch: f64,
    wmf_inch: f64,
    drawing_units: f64,
}

impl Builder {
    fn new() -> Self {
        Self {
            settings: Settings::default(),
            image_mode: None,
            percent: 100.0,
            width_inch: 6.0,
            height_inch: 9.0,
            wmf_inch: 1.0,
            drawing_units: 1.0,
        }
    }

    fn set_num(&mut self, key: &str, num: f64) {
        if !num.is_finite() {
            return;
        }
        match key {
            "image_size_percent" => self.percent = num.clamp(0.1, 1000.0),
            "image_size_width_inch" => self.width_inch = num.clamp(0.01, 1000.0),
            "image_size_height_inch" => self.height_inch = num.clamp(0.01, 1000.0),
            "image_size_wmf_inch" => self.wmf_inch = num.clamp(0.001, 1000.0),
            "image_size_drawing_units" => self.drawing_units = num.clamp(0.001, 10000.0),
            _ => {
                let o = &mut self.settings.options;
                match key {
                    "margin_mm" => o.margin_mm = num.clamp(0.0, 100.0),
                    "line_scale" => o.line_scale = num.clamp(0.05, 20.0),
                    "min_line_width_mm" => o.min_line_width_mm = num.clamp(0.0, 10.0),
                    "output_scale" => o.output_scale = num.clamp(0.05, 20.0),
                    "fixed_width_inch" => o.fixed_width_inch = num.clamp(0.0001, 10.0),
                    "rotation_deg" => o.rotation_deg = num.rem_euclid(360.0),
                    "margin_percent" => o.margin_percent = num.clamp(0.0, 100.0),
                    _ => {}
                }
            }
        }
    }

    fn apply(&mut self, key: &str, value: JsonValue) {
        if let Some(aci_text) = key.strip_prefix("aci_") {
            let Ok(aci) = aci_text.parse::<u8>() else {
                return;
            };
            if let JsonValue::Str(text) = value {
                if let Some(entry) = parse_aci_row(&text) {
                    if let Some(slot) = self.settings.options.aci_table.get_mut(aci) {
                        *slot = entry;
                    }
                }
            }
            return;
        }
        match key {
            "trim" => {
                if let JsonValue::Bool(v) = value {
                    self.settings.options.trim = v;
                }
            }
            "background" => {
                if let JsonValue::Str(v) = value {
                    self.settings.options.background = match v.as_str() {
                        "white" => BackgroundMode::White,
                        "transparent" => BackgroundMode::Transparent,
                        _ => return,
                    };
                }
            }
            "color_mode" => {
                if let JsonValue::Str(v) = value {
                    self.settings.options.color_mode = match v.as_str() {
                        "preserve" => ColorMode::Preserve,
                        "white_to_black" => ColorMode::WhiteToBlack,
                        "monochrome" => ColorMode::Monochrome,
                        _ => return,
                    };
                }
            }
            "line_width_mode" => {
                if let JsonValue::Str(v) = value {
                    self.settings.options.line_width_mode = match v.as_str() {
                        "keep_thin" => LineWidthMode::KeepThin,
                        "fixed_inch" => LineWidthMode::FixedInch,
                        "multiplier" => LineWidthMode::Multiplier,
                        "advanced" => LineWidthMode::Advanced,
                        _ => return,
                    };
                }
            }
            "fill_color_mode" => {
                if let JsonValue::Str(v) = value {
                    self.settings.options.fill_color_mode = match v.as_str() {
                        "all_black" => FillColorMode::AllBlack,
                        "keep" => FillColorMode::Keep,
                        "advanced" => FillColorMode::Advanced,
                        _ => return,
                    };
                }
            }
            "image_size_mode" => {
                if let JsonValue::Str(v) = value {
                    self.image_mode = Some(v);
                }
            }
            "white_line_to_black" => {
                if let JsonValue::Bool(v) = value {
                    self.settings.options.white_line_to_black = v;
                }
            }
            "remove_unneeded_lines" => {
                if let JsonValue::Bool(v) = value {
                    self.settings.options.remove_unneeded_lines = v;
                }
            }
            "unit_system" => {
                if let JsonValue::Str(v) = value {
                    self.settings.options.unit_system = match v.as_str() {
                        "imperial" => UnitSystem::Imperial,
                        "metric" => UnitSystem::Metric,
                        _ => return,
                    };
                }
            }
            "auto_read" => {
                if let JsonValue::Bool(v) = value {
                    self.settings.auto_read = v;
                }
            }
            "auto_convert" => {
                if let JsonValue::Bool(v) = value {
                    self.settings.auto_convert = v;
                }
            }
            _ => {
                if let JsonValue::Num(num) = value {
                    self.set_num(key, num);
                }
            }
        }
    }

    fn finish(mut self) -> Settings {
        self.settings.options.image_size_mode = match self.image_mode.as_deref() {
            Some("scale_percent") => ImageSizeMode::ScalePercent(self.percent),
            Some("target_width_inch") => ImageSizeMode::TargetWidthInch(self.width_inch),
            Some("target_height_inch") => ImageSizeMode::TargetHeightInch(self.height_inch),
            Some("ratio") => ImageSizeMode::Ratio {
                wmf_inch: self.wmf_inch,
                drawing_units: self.drawing_units,
            },
            _ => ImageSizeMode::DontChange,
        };
        self.settings
    }
}

/// 解析扁平 JSON 配置；语法错误返回 `Err`，由调用方回退到默认设置。
pub fn parse_settings_json(text: &str) -> Result<Settings, String> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut parser = Parser::new(text);
    parser.expect(b'{')?;
    let mut builder = Builder::new();
    parser.skip_ws();
    if parser.peek() == Some(b'}') {
        parser.pos += 1;
    } else {
        loop {
            parser.skip_ws();
            let key = parser.parse_string()?;
            parser.expect(b':')?;
            parser.skip_ws();
            let value = parser.parse_value()?;
            builder.apply(&key, value);
            parser.skip_ws();
            match parser.peek() {
                Some(b',') => parser.pos += 1,
                Some(b'}') => {
                    parser.pos += 1;
                    break;
                }
                _ => return Err("配置 JSON 对象格式错误".into()),
            }
        }
    }
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err("配置 JSON 末尾有多余内容".into());
    }
    Ok(builder.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_options_eq(a: &ConvertOptions, b: &ConvertOptions) {
        assert_eq!(a.trim, b.trim);
        assert_eq!(a.margin_mm, b.margin_mm);
        assert_eq!(a.background, b.background);
        assert_eq!(a.color_mode, b.color_mode);
        assert_eq!(a.line_scale, b.line_scale);
        assert_eq!(a.min_line_width_mm, b.min_line_width_mm);
        assert_eq!(a.output_scale, b.output_scale);
        assert_eq!(a.line_width_mode, b.line_width_mode);
        assert_eq!(a.fixed_width_inch, b.fixed_width_inch);
        assert_eq!(a.fill_color_mode, b.fill_color_mode);
        assert_eq!(a.image_size_mode, b.image_size_mode);
        assert_eq!(a.rotation_deg, b.rotation_deg);
        assert_eq!(a.white_line_to_black, b.white_line_to_black);
        assert_eq!(a.margin_percent, b.margin_percent);
        assert_eq!(a.remove_unneeded_lines, b.remove_unneeded_lines);
        assert_eq!(a.unit_system, b.unit_system);
        assert_eq!(a.aci_table.entries.len(), b.aci_table.entries.len());
        for (x, y) in a.aci_table.entries.iter().zip(b.aci_table.entries.iter()) {
            assert_eq!(x.width_inch, y.width_inch);
            assert_eq!(x.line_color, y.line_color);
            assert_eq!(x.fill_color, y.fill_color);
        }
    }

    fn unique_temp_dir(tag: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "bettersvg-test-{tag}-{}-{stamp}",
            std::process::id()
        ))
    }

    #[test]
    fn round_trip_preserves_all_options_and_aci_table() {
        let mut settings = Settings::default();
        settings.auto_convert = true;
        settings.auto_read = false;
        let o = &mut settings.options;
        o.trim = false;
        o.margin_mm = 2.75;
        o.background = BackgroundMode::White;
        o.color_mode = ColorMode::Preserve;
        o.line_scale = 1.75;
        o.min_line_width_mm = 0.12;
        o.output_scale = 0.85;
        o.line_width_mode = LineWidthMode::Advanced;
        o.fixed_width_inch = 0.025;
        o.fill_color_mode = FillColorMode::Advanced;
        o.image_size_mode = ImageSizeMode::Ratio {
            wmf_inch: 1.5,
            drawing_units: 2.25,
        };
        o.rotation_deg = 270.0;
        o.white_line_to_black = false;
        o.margin_percent = 3.5;
        o.remove_unneeded_lines = true;
        o.unit_system = UnitSystem::Metric;
        if let Some(entry) = o.aci_table.get_mut(1) {
            entry.width_inch = 0.045;
            entry.line_color = Rgb::new(0x12, 0x34, 0x56);
            entry.fill_color = Rgb::new(0xab, 0xcd, 0xef);
        }
        if let Some(entry) = o.aci_table.get_mut(18) {
            entry.width_inch = 0.033;
            entry.line_color = Rgb::new(1, 2, 3);
            entry.fill_color = Rgb::new(4, 5, 6);
        }

        let text = serialize_settings(&settings);
        let parsed = parse_settings_json(&text).expect("round-trip 解析成功");
        assert_options_eq(&parsed.options, &settings.options);
        assert_eq!(parsed.auto_read, false);
        assert_eq!(parsed.auto_convert, true);

        // 其余尺寸模式也应完整往返。
        for mode in [
            ImageSizeMode::DontChange,
            ImageSizeMode::ScalePercent(125.0),
            ImageSizeMode::TargetWidthInch(7.5),
            ImageSizeMode::TargetHeightInch(4.25),
        ] {
            let mut s = Settings::default();
            s.options.image_size_mode = mode;
            let parsed = parse_settings_json(&serialize_settings(&s)).expect("尺寸模式解析成功");
            assert_eq!(parsed.options.image_size_mode, mode);
        }
    }

    #[test]
    fn missing_fields_and_unknown_fields_fall_back_to_defaults() {
        let parsed = parse_settings_json(
            r#"{
                "trim": false,
                "auto_convert": true,
                "unknown_key": 42,
                "nested": {"a": [1, 2, {"b": "x"}]},
                "aci_3": "0.05,112233,445566"
            }"#,
        )
        .expect("未知字段应被忽略");
        let defaults = Settings::default();
        assert!(!parsed.options.trim);
        assert!(parsed.auto_convert);
        assert!(parsed.auto_read, "缺失开关使用默认值");
        assert_eq!(parsed.options.margin_mm, defaults.options.margin_mm);
        assert_eq!(parsed.options.color_mode, defaults.options.color_mode);
        assert_eq!(parsed.options.image_size_mode, ImageSizeMode::DontChange);
        assert_eq!(parsed.options.unit_system, defaults.options.unit_system);
        let entry = parsed.options.aci_table.get(3).expect("ACI 第 3 行存在");
        assert_eq!(entry.width_inch, 0.05);
        assert_eq!(entry.line_color, Rgb::new(0x11, 0x22, 0x33));
        assert_eq!(entry.fill_color, Rgb::new(0x44, 0x55, 0x66));
        let untouched = parsed.options.aci_table.get(1).expect("ACI 第 1 行存在");
        let default_first = defaults.options.aci_table.get(1).expect("默认 ACI 第 1 行");
        assert_eq!(untouched.width_inch, default_first.width_inch);
        assert_eq!(untouched.line_color, default_first.line_color);

        // 错误类型 / 缺失字段不影响其它字段。
        let parsed =
            parse_settings_json(r#"{"margin_mm": "oops", "trim": 1, "rotation_deg": 400}"#)
                .expect("类型错误字段应被忽略");
        assert_eq!(parsed.options.margin_mm, defaults.options.margin_mm);
        assert_eq!(parsed.options.trim, defaults.options.trim);
        assert_eq!(parsed.options.rotation_deg, 40.0);
    }

    #[test]
    fn corrupted_json_returns_error_and_load_falls_back_to_default() {
        assert!(parse_settings_json("not json").is_err());
        assert!(parse_settings_json("{\"trim\": true").is_err());
        assert!(parse_settings_json("").is_err());
        assert!(parse_settings_json("{\"trim\": true} trailing").is_err());

        let dir = unique_temp_dir("corrupt");
        let path = dir.join("settings.json");
        // 文件不存在 → 默认
        let missing = load_from_path(&path);
        assert!(missing.options.trim);
        assert!(missing.auto_read);
        assert!(!missing.auto_convert);
        // 文件损坏 → 默认，不 panic
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        std::fs::write(&path, b"{ broken json").expect("写入损坏配置");
        let corrupted = load_from_path(&path);
        assert!(corrupted.options.trim);
        assert!(corrupted.auto_read);
        assert!(!corrupted.auto_convert);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_and_load_creates_directory_and_persists_settings() {
        let root = unique_temp_dir("roundtrip");
        let path = root.join("nested").join("bettersvg").join("settings.json");
        let mut settings = Settings::default();
        settings.auto_convert = true;
        settings.options.unit_system = UnitSystem::Metric;
        settings.options.color_mode = ColorMode::Monochrome;
        if let Some(entry) = settings.options.aci_table.get_mut(7) {
            entry.width_inch = 0.077;
            entry.line_color = Rgb::new(10, 20, 30);
            entry.fill_color = Rgb::new(40, 50, 60);
        }
        save_to_path(&path, &settings).expect("保存配置");
        assert!(path.exists(), "保存后应创建目录与文件");

        let loaded = load_from_path(&path);
        assert_options_eq(&loaded.options, &settings.options);
        assert!(loaded.auto_read);
        assert!(loaded.auto_convert);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn settings_path_prefers_appdata_with_exe_dir_fallback() {
        let p = resolve_settings_path(
            Some(OsString::from("C:/Users/demo/AppData/Roaming")),
            Some(PathBuf::from("C:/app")),
        );
        assert!(p.ends_with("bettersvg/settings.json") || p.ends_with("bettersvg\\settings.json"));
        assert!(p.starts_with("C:/Users/demo/AppData/Roaming"));

        let p = resolve_settings_path(None, Some(PathBuf::from("C:/app")));
        assert!(p.starts_with("C:/app"));
        assert!(p.ends_with("settings.json"));

        let p = resolve_settings_path(Some(OsString::new()), Some(PathBuf::from("C:/app")));
        assert!(p.starts_with("C:/app"), "空 APPDATA 应回退到 exe 目录");
    }

    #[test]
    fn parser_strips_utf8_bom() {
        let parsed =
            parse_settings_json("\u{FEFF}{\"auto_read\": true}").expect("应允许 UTF-8 BOM");
        assert!(parsed.auto_read);
    }

    #[test]
    fn parser_rejects_unescaped_control_chars() {
        assert!(parse_settings_json("{\"k\": \"a\nb\"}").is_err());
    }

    #[test]
    fn parser_rejects_non_rfc8259_numbers() {
        assert!(parse_settings_json("{\"margin_mm\": .5}").is_err());
        assert!(parse_settings_json("{\"margin_mm\": 1.}").is_err());
        assert!(parse_settings_json("{\"margin_mm\": +1}").is_err());
        assert!(parse_settings_json("{\"margin_mm\": 01}").is_err());
    }

    #[test]
    fn parser_preserves_char_after_lone_high_surrogate() {
        let mut parser = Parser::new("\"\\uD800\\u0041\"");
        let parsed = parser.parse_string().expect("应能容忍孤立高代理项");
        assert_eq!(parsed, "\u{FFFD}A");
    }
}
