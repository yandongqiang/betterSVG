//! Windows 剪贴板实现（Win32 API）。

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::thread::sleep;
use std::time::Duration;

use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows_sys::Win32::Graphics::Gdi::{
    DeleteEnhMetaFile, GetEnhMetaFileBits, GetMetaFileBitsEx, HENHMETAFILE, HMETAFILE,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardFormatNameW, GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::System::Ole::{CF_ENHMETAFILE, CF_METAFILEPICT};

use super::{ClipboardData, ClipboardSnapshot};

#[repr(C)]
struct MetafilePict {
    mm: i32,
    x_ext: i32,
    y_ext: i32,
    h_mf: HMETAFILE,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    /// `SetWinMetaFileBits` 没有出现在 windows-sys 中，这里直接声明。
    fn SetWinMetaFileBits(
        nsize: u32,
        lpmeta16data: *const u8,
        hdcref: *mut c_void,
        lpmfp: *const MetafilePict,
    ) -> HENHMETAFILE;
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open() -> Result<Self, String> {
        // 剪贴板经常被其它程序短暂占用，重试几次通常就能成功。
        for attempt in 0..8 {
            let ok = unsafe { OpenClipboard(null_mut()) };
            if ok != 0 {
                return Ok(ClipboardGuard);
            }
            if attempt < 7 {
                sleep(Duration::from_millis(12 + attempt * 8));
            }
        }
        Err("剪贴板正被其它程序占用，请稍后重试".into())
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

/// 当前剪贴板序号，每次剪贴板内容变化时递增。
pub fn sequence_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn format_name(format: u32) -> String {
    let standard = match format {
        1 => "CF_TEXT",
        2 => "CF_BITMAP",
        3 => "CF_METAFILEPICT",
        4 => "CF_SYLK",
        5 => "CF_DIF",
        6 => "CF_TIFF",
        7 => "CF_OEMTEXT",
        8 => "CF_DIB",
        9 => "CF_PALETTE",
        10 => "CF_PENDATA",
        11 => "CF_RIFF",
        12 => "CF_WAVE",
        13 => "CF_UNICODETEXT",
        14 => "CF_ENHMETAFILE",
        15 => "CF_HDROP",
        16 => "CF_LOCALE",
        17 => "CF_DIBV5",
        _ => "",
    };
    if !standard.is_empty() {
        return standard.to_string();
    }
    let mut buffer = vec![0u16; 128];
    let len = unsafe { GetClipboardFormatNameW(format, buffer.as_mut_ptr(), buffer.len() as i32) };
    if len > 0 {
        String::from_utf16_lossy(&buffer[..len as usize])
    } else {
        format!("#{format}")
    }
}

/// 剪贴板内容的 CAD 分类，用于决定是否需要提示用户。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CadContent {
    /// 含 CAD 矢量元文件（CF_ENHMETAFILE / CF_METAFILEPICT / 注册格式 EMF）。
    Vector,
    /// 只有普通位图（DIB / BITMAP / PNG / JPEG 等），不是 CAD 矢量图。
    RasterOnly,
    /// 既没有矢量元文件也没有位图。
    None,
}

/// 判断一个格式名是否为普通位图格式（非 CAD 矢量图）。
fn is_raster_format_name(name: &str) -> bool {
    matches!(
        name,
        "CF_DIB"
            | "CF_DIBV5"
            | "CF_BITMAP"
            | "CF_TIFF"
            | "PNG"
            | "JPEG"
            | "JFIF"
            | "GIF"
            | "image/png"
            | "image/jpeg"
            | "image/bmp"
            | "image/gif"
            | "image/tiff"
    )
}

/// 根据枚举到的格式名对剪贴板内容分类（纯函数，便于单测）。
fn classify_content(formats: &[String]) -> CadContent {
    let has_vector = formats
        .iter()
        .any(|f| matches!(f.as_str(), "CF_ENHMETAFILE" | "CF_METAFILEPICT" | "EMF"));
    let has_raster = formats.iter().any(|f| is_raster_format_name(f));
    if has_vector {
        CadContent::Vector
    } else if has_raster {
        CadContent::RasterOnly
    } else {
        CadContent::None
    }
}

/// 锁定 HGLOBAL 并复制其中的字节。
fn read_hglobal(handle: HANDLE) -> Option<Vec<u8>> {
    if handle.is_null() {
        return None;
    }
    unsafe {
        let size = GlobalSize(handle as HGLOBAL);
        if size == 0 {
            return None;
        }
        let ptr = GlobalLock(handle as HGLOBAL) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let mut bytes = vec![0u8; size];
        std::ptr::copy_nonoverlapping(ptr, bytes.as_mut_ptr(), size);
        GlobalUnlock(handle as HGLOBAL);
        Some(bytes)
    }
}

fn enh_metafile_bytes(hemf: HENHMETAFILE) -> Option<Vec<u8>> {
    if hemf.is_null() {
        return None;
    }
    unsafe {
        let size = GetEnhMetaFileBits(hemf, 0, null_mut());
        if size == 0 {
            return None;
        }
        let mut bytes = vec![0u8; size as usize];
        let written = GetEnhMetaFileBits(hemf, size, bytes.as_mut_ptr());
        if written == 0 {
            return None;
        }
        bytes.truncate(written as usize);
        Some(bytes)
    }
}

/// 读取 CF_ENHMETAFILE。
fn read_enhmetafile() -> Option<Vec<u8>> {
    unsafe {
        let handle = GetClipboardData(CF_ENHMETAFILE as u32);
        if handle.is_null() {
            return None;
        }
        // 剪贴板里的图元文件句柄归剪贴板所有，读取后不能删除。
        enh_metafile_bytes(handle as HENHMETAFILE)
    }
}

/// 把 METAFILEPICT 声明的物理尺寸合成为 Aldus 放置头。
///
/// 原生 WMF 解析器通过放置头还原页面尺寸；剪贴板里的 WMF 通常没有放置头，
/// 这里用 `x_ext`/`y_ext`（HIMETRIC，单位 0.01mm）补一个，便于跨平台解析。
fn synth_aldus_header(pict: &MetafilePict) -> Option<[u8; 22]> {
    if pict.x_ext <= 0 || pict.y_ext <= 0 {
        return None;
    }
    let right = (pict.x_ext as i64).saturating_mul(1440) / 2540;
    let bottom = (pict.y_ext as i64).saturating_mul(1440) / 2540;
    if right <= 0 || bottom <= 0 {
        return None;
    }
    let mut header = [0u8; 22];
    header[0..4].copy_from_slice(&0x9AC6_CDD7u32.to_le_bytes());
    header[6..8].copy_from_slice(&0i16.to_le_bytes());
    header[8..10].copy_from_slice(&0i16.to_le_bytes());
    header[10..12].copy_from_slice(&(right.clamp(1, i16::MAX as i64) as i16).to_le_bytes());
    header[12..14].copy_from_slice(&(bottom.clamp(1, i16::MAX as i64) as i16).to_le_bytes());
    header[14..16].copy_from_slice(&1440u16.to_le_bytes());
    Some(header)
}

/// 读取 CF_METAFILEPICT（WMF），返回原始 WMF 字节与合成的放置头。
///
/// 这样上层可以优先用原生解析器处理；只有原生解析失败时才回退到
/// `wmf_to_emf`（系统 API）。
fn read_metafilepict() -> Option<Vec<u8>> {
    unsafe {
        let handle = GetClipboardData(CF_METAFILEPICT as u32);
        if handle.is_null() {
            return None;
        }
        let ptr = GlobalLock(handle as HGLOBAL) as *const MetafilePict;
        if ptr.is_null() {
            return None;
        }
        let pict = MetafilePict {
            mm: (*ptr).mm,
            x_ext: (*ptr).x_ext,
            y_ext: (*ptr).y_ext,
            h_mf: (*ptr).h_mf,
        };
        GlobalUnlock(handle as HGLOBAL);
        if pict.h_mf.is_null() {
            return None;
        }
        // WMF 句柄同样归剪贴板所有，只读取位数据。
        let wmf_size = GetMetaFileBitsEx(pict.h_mf, 0, null_mut());
        if wmf_size == 0 {
            return None;
        }
        let mut wmf = vec![0u8; wmf_size as usize];
        let written = GetMetaFileBitsEx(pict.h_mf, wmf_size, wmf.as_mut_ptr() as *mut c_void);
        if written == 0 {
            return None;
        }
        wmf.truncate(written as usize);
        let mut bytes = Vec::with_capacity(wmf.len() + 22);
        if let Some(header) = synth_aldus_header(&pict) {
            bytes.extend_from_slice(&header);
        }
        bytes.extend_from_slice(&wmf);
        Some(bytes)
    }
}

/// 把 WMF 字节（标准 WMF，或带 22 字节 Aldus 放置头的 WMF）转换成 EMF 字节。
///
/// 某些软件（或磁盘上的 `.wmf` 文件）只提供 WMF，借助系统 API 统一转成 EMF 后再解析。
pub fn wmf_to_emf(wmf: &[u8]) -> Option<Vec<u8>> {
    if wmf.is_empty() {
        return None;
    }
    // Aldus 放置头（key = 0x9AC6CDD7）不是 WMF 记录的一部分，需要先跳过。
    // 头里同时记录了页面外框（单位为 twip，1/1440 英寸），据此还原物理尺寸。
    let mut pict: Option<MetafilePict> = None;
    let data = if wmf.len() >= 22
        && u32::from_le_bytes([wmf[0], wmf[1], wmf[2], wmf[3]]) == 0x9AC6_CDD7
    {
        let word = |offset: usize| u16::from_le_bytes([wmf[offset], wmf[offset + 1]]);
        let short = |offset: usize| i16::from_le_bytes([wmf[offset], wmf[offset + 1]]) as i32;
        let inch = word(14) as i32;
        if inch > 0 {
            let width = short(10) - short(6);
            let height = short(12) - short(8);
            if width > 0 && height > 0 {
                // twip → 0.01 mm（HIMETRIC）。
                let to_himetric = |v: i32| {
                    (v as i64 * 2540 / inch as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32
                };
                pict = Some(MetafilePict {
                    mm: 8, // MM_ANISOTROPIC
                    x_ext: to_himetric(width),
                    y_ext: to_himetric(height),
                    h_mf: null_mut(),
                });
            }
        }
        &wmf[22..]
    } else {
        wmf
    };
    if data.len() < 18 {
        return None;
    }
    unsafe {
        let mfp = pict.as_ref().map_or(null(), |p| p as *const MetafilePict);
        let data_len = u32::try_from(data.len()).ok()?;
        let hemf = SetWinMetaFileBits(data_len, data.as_ptr(), null_mut(), mfp);
        if hemf.is_null() {
            return None;
        }
        let bytes = enh_metafile_bytes(hemf);
        DeleteEnhMetaFile(hemf);
        bytes
    }
}

fn registered_format(name: &str) -> u32 {
    let w = wide(name);
    unsafe { RegisterClipboardFormatW(w.as_ptr()) }
}

/// 读取注册格式的 HGLOBAL 数据（目前只用于 CAD 元文件格式 `EMF`）。
fn read_registered(name: &str) -> Option<Vec<u8>> {
    let format = registered_format(name);
    if format == 0 {
        return None;
    }
    unsafe {
        let handle = GetClipboardData(format);
        read_hglobal(handle)
    }
}

/// 读取剪贴板快照。
///
/// 本软件只关注来自 CAD 的矢量图元文件，优先级：
/// `CF_ENHMETAFILE`（ENHMF）→ `CF_METAFILEPICT`（WMF）→ 注册格式 `EMF`。
/// `CF_DIB` / `CF_DIBV5` / `CF_BITMAP` / `PNG` / `JPEG` 等普通位图即使在剪贴板中，
/// 也只用于识别内容类别，绝不会被读取或转换；若没有 CAD 矢量元文件，
/// 则把 `non_cad` 置为 `true`，由上层给出提示而不生成、不修改任何图像。
pub fn snapshot() -> ClipboardSnapshot {
    let sequence = sequence_number();
    let guard = match ClipboardGuard::open() {
        Ok(guard) => guard,
        Err(message) => {
            return ClipboardSnapshot {
                sequence,
                formats: Vec::new(),
                data: None,
                non_cad: false,
                error: Some(message),
            };
        }
    };

    let mut formats = Vec::new();
    let mut format_ids = Vec::new();
    unsafe {
        let mut format = EnumClipboardFormats(0);
        while format != 0 {
            formats.push(format_name(format));
            format_ids.push(format);
            format = EnumClipboardFormats(format);
        }
    }

    let content = classify_content(&formats);
    let has = |id: u32| format_ids.contains(&id);
    // 只尝试读取 CAD 矢量元文件；普通位图一律不进入下面的转换数据。
    let data = if has(CF_ENHMETAFILE as u32) {
        read_enhmetafile().map(|bytes| ClipboardData::Emf {
            bytes,
            origin: "CF_ENHMETAFILE",
        })
    } else {
        None
    };
    let data = data.or_else(|| {
        if has(CF_METAFILEPICT as u32) {
            read_metafilepict().map(|bytes| ClipboardData::Emf {
                bytes,
                origin: "CF_METAFILEPICT（WMF）",
            })
        } else {
            None
        }
    });
    let data = data.or_else(|| {
        let emf_format = registered_format("EMF");
        if emf_format != 0 && has(emf_format) {
            read_registered("EMF")
                .filter(|b| b.len() >= 88)
                .map(|bytes| ClipboardData::Emf {
                    bytes,
                    origin: "注册格式 EMF",
                })
        } else {
            None
        }
    });

    drop(guard);
    ClipboardSnapshot {
        sequence,
        formats,
        data,
        non_cad: content == CadContent::RasterOnly,
        error: None,
    }
}

/// `snapshot` 的别名，语义更直白。
pub fn read_clipboard() -> ClipboardSnapshot {
    snapshot()
}

fn alloc_global(bytes: &[u8]) -> Option<HGLOBAL> {
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len().max(1));
        if handle.is_null() {
            return None;
        }
        let ptr = GlobalLock(handle) as *mut u8;
        if ptr.is_null() {
            GlobalFree(handle);
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        GlobalUnlock(handle);
        Some(handle)
    }
}

/// 生成注册格式 `HTML Format` 的内容：一个指向 SVG data URI 的 `<img>`。
///
/// 这里刻意**不写**标准 CF_HTML 头（`Version`/`StartHTML`/`StartFragment` 等），
/// 直接以 `<html>` 开头，并用 `<!--StartFragment-->`/`<!--EndFragment-->` 标出片段：
/// - Chromium（OnlyOffice Desktop 基于 CEF/Chromium）解析 CF_HTML 时按 `<html`
///   与片段注释定位，不依赖头部字段，因此仍能从 `text/html` 中拿到 SVG data URI
///   并粘贴为矢量图；
/// - Word 遇到带合法 CF_HTML 头的内容会优先按 HTML 解析，但 Word 的 HTML 导入不
///   支持 `<img src="data:image/svg+xml;base64,...">`，只会插入空白图形，且不会
///   回退到 `image/svg+xml`；缺少头部时 Word 认为该格式不可用，转用
///   `image/svg+xml` 粘贴为矢量 SVG。
///
/// 因此必须保留“无 CF_HTML 头 + 片段注释”的结构，不要补回偏移头。
fn html_format_for_svg(svg: &str) -> Vec<u8> {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(svg.as_bytes());
    format!(
        "<html>\r\n<body>\r\n<!--StartFragment-->\r\n<img src=\"data:image/svg+xml;base64,{encoded}\">\r\n<!--EndFragment-->\r\n</body>\r\n</html>\r\n"
    )
    .into_bytes()
}

/// 把 SVG 写入剪贴板，注册格式为 `image/svg+xml`（UTF-8 字节）。
///
/// 同时写入 `SVG` 注册格式，以及 `HTML Format`（内含指向 SVG 的 base64 data URI，
/// 供 OnlyOffice 等编辑器粘贴为矢量 SVG；不带 CF_HTML 头，使 Word 回退读取
/// `image/svg+xml`）。不写任何位图格式，全程保持矢量。
pub fn copy_svg(svg: &str) -> Result<(), String> {
    let html = html_format_for_svg(svg);
    let formats: [(&str, &[u8]); 3] = [
        ("image/svg+xml", svg.as_bytes()),
        ("SVG", svg.as_bytes()),
        ("HTML Format", &html),
    ];
    let _guard = ClipboardGuard::open()?;
    let mut prepared: Vec<(&str, u32, HGLOBAL)> = Vec::with_capacity(formats.len());
    for (name, bytes) in formats {
        let format = registered_format(name);
        if format == 0 {
            continue;
        }
        let Some(handle) = alloc_global(bytes) else {
            unsafe {
                for (_, _, h) in prepared {
                    GlobalFree(h);
                }
            }
            return Err("内存不足，无法写入剪贴板".into());
        };
        prepared.push((name, format, handle));
    }
    if prepared.is_empty() {
        return Err("无法注册 SVG 剪贴板格式".into());
    }
    unsafe {
        if EmptyClipboard() == 0 {
            for (_, _, h) in prepared {
                GlobalFree(h);
            }
            return Err("无法清空剪贴板".into());
        }
        let mut iter = prepared.into_iter();
        while let Some((name, format, handle)) = iter.next() {
            let result = SetClipboardData(format, handle as HANDLE);
            if result.is_null() {
                GlobalFree(handle);
                for (_, _, rest) in iter {
                    GlobalFree(rest);
                }
                return Err(format!("写入剪贴板格式 {name} 失败"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{CadContent, classify_content, html_format_for_svg, is_raster_format_name};

    #[test]
    fn html_format_has_fragment_markers_without_cf_html_header() {
        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect/></svg>";
        let bytes = html_format_for_svg(svg);
        let text = std::str::from_utf8(&bytes).unwrap();

        assert!(text.starts_with("<html>"), "直接以 <html> 开头");
        assert!(text.ends_with("</html>\r\n"), "以 </html> 结尾");
        let start = text.find("<!--StartFragment-->").expect("有起始片段标记");
        let img = text.find("<img ").expect("有 img 标签");
        let end = text.find("<!--EndFragment-->").expect("有结束片段标记");
        assert!(start < img && img < end, "img 位于片段标记之间");
        // 不能写标准 CF_HTML 头：Word 看到合法头部会走 HTML 解析并插入空白图形，
        // 从而不再回退到 image/svg+xml。
        for field in [
            "Version:",
            "StartHTML:",
            "EndHTML:",
            "StartFragment:",
            "EndFragment:",
        ] {
            assert!(!text.contains(field), "不应包含 CF_HTML 头字段 {field}");
        }
    }

    #[test]
    fn html_format_contains_base64_svg_data_uri() {
        use base64::Engine;
        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10mm\" height=\"5mm\"><circle r=\"1\"/></svg>";
        let bytes = html_format_for_svg(svg);
        let text = std::str::from_utf8(&bytes).unwrap();
        let prefix = "data:image/svg+xml;base64,";
        let pos = text.find(prefix).expect("含 SVG data URI");
        let encoded: String = text[pos + prefix.len()..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '+' || *c == '/' || *c == '=')
            .collect();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        assert_eq!(
            std::str::from_utf8(&decoded).unwrap(),
            svg,
            "data URI 解码后等于原始 SVG"
        );
    }

    fn formats(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn only_raster_formats_are_marked_non_cad() {
        // 模拟剪贴板里只有普通位图格式：应判为非 CAD，snapshot 的 non_cad 即取此判断。
        let found = classify_content(&formats(&["CF_DIB", "CF_DIBV5", "CF_BITMAP", "PNG"]));
        assert_eq!(found, CadContent::RasterOnly, "只有位图格式时应判为非 CAD");
        assert!(
            found == CadContent::RasterOnly,
            "snapshot 应把 non_cad 置为 true"
        );
    }

    #[test]
    fn emf_is_recognized_as_cad() {
        // 有 EMF 时正常识别为矢量；即便同时存在位图，也不算“只有位图”。
        let found = classify_content(&formats(&["CF_ENHMETAFILE", "CF_DIB"]));
        assert_eq!(
            found,
            CadContent::Vector,
            "含 CF_ENHMETAFILE 时应识别为 CAD 矢量图"
        );
        assert!(
            found != CadContent::RasterOnly,
            "snapshot 不应把 non_cad 置为 true"
        );
    }

    #[test]
    fn wmf_and_registered_emf_are_recognized_as_cad() {
        for name in ["CF_METAFILEPICT", "EMF"] {
            let found = classify_content(&formats(&[name]));
            assert_eq!(found, CadContent::Vector, "{name} 应识别为 CAD 矢量图");
        }
    }

    #[test]
    fn raster_format_names_cover_common_bitmaps() {
        for name in [
            "CF_DIB",
            "CF_DIBV5",
            "CF_BITMAP",
            "PNG",
            "JPEG",
            "image/png",
        ] {
            assert!(is_raster_format_name(name), "{name} 应识别为普通位图");
        }
        for name in ["CF_ENHMETAFILE", "CF_METAFILEPICT", "EMF", "image/svg+xml"] {
            assert!(!is_raster_format_name(name), "{name} 不是普通位图");
        }
    }

    #[test]
    fn empty_clipboard_is_neither_cad_nor_raster() {
        assert_eq!(
            classify_content(&formats(&["CF_UNICODETEXT"])),
            CadContent::None
        );
    }
}
