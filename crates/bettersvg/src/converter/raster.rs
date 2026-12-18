//! 位图回退：当剪贴板里只有 DIB/BMP 位图时，把它嵌入 SVG 作为 PNG 图片。
//!
//! CAD 软件通常会把矢量图以 EMF/WMF 放入剪贴板，但截图或部分软件只提供位图。
//! 这时仍然可以生成一个可粘贴到 Word 的 SVG，只是内容是嵌入的 PNG。

use std::io::Cursor;

use super::{ConvertError, Drawing, ImageItem, Item, ParseStats, Result, SourceKind};

/// 解码后的位图。
#[derive(Debug, Clone)]
pub struct RasterImage {
    pub png: Vec<u8>,
    pub width_px: u32,
    pub height_px: u32,
    pub dpi_x: f64,
    pub dpi_y: f64,
}

impl RasterImage {
    /// 按 DPI 换算的物理尺寸（毫米）。
    pub fn size_mm(&self) -> (f64, f64) {
        let dpi_x = if self.dpi_x.is_finite() && self.dpi_x > 1.0 {
            self.dpi_x
        } else {
            96.0
        };
        let dpi_y = if self.dpi_y.is_finite() && self.dpi_y > 1.0 {
            self.dpi_y
        } else {
            96.0
        };
        (
            self.width_px as f64 / dpi_x * 25.4,
            self.height_px as f64 / dpi_y * 25.4,
        )
    }
}

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    let b = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    let b = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn i32_at(bytes: &[u8], offset: usize) -> Option<i32> {
    u32_at(bytes, offset).map(|v| v as i32)
}

/// 把剪贴板里的 DIB（CF_DIB / CF_DIBV5）封装成带 BMP 文件头的完整数据。
pub fn dib_to_bmp(dib: &[u8]) -> Result<Vec<u8>> {
    let header_size = u32_at(dib, 0).ok_or(ConvertError::Empty)? as usize;
    let mut file = Vec::with_capacity(dib.len() + 14);

    if header_size == 12 {
        // BITMAPCOREHEADER：转成 40 字节的 BITMAPINFOHEADER，便于统一解码。
        if dib.len() < 12 {
            return Err(ConvertError::InvalidData("DIB 头不完整".into()));
        }
        let width = u16_at(dib, 4).unwrap_or(0) as i32;
        let height = u16_at(dib, 6).unwrap_or(0) as i32;
        let planes = u16_at(dib, 8).unwrap_or(1);
        let bpp = u16_at(dib, 10).unwrap_or(24);
        if width <= 0 || height <= 0 {
            return Err(ConvertError::InvalidData("位图尺寸无效".into()));
        }
        let palette_entries = if bpp > 0 && bpp <= 8 {
            1usize << bpp
        } else {
            0
        };
        let palette_start = 12usize;
        let palette_bytes = palette_entries * 3;
        if dib.len() < palette_start + palette_bytes {
            return Err(ConvertError::InvalidData("DIB 调色板不完整".into()));
        }
        let info = 40u32;
        file.extend_from_slice(b"BM");
        file.extend_from_slice(&0u32.to_le_bytes()); // 文件大小，稍后回填
        file.extend_from_slice(&0u32.to_le_bytes());
        let pixel_offset = 14 + info as usize + palette_entries * 4;
        file.extend_from_slice(&(pixel_offset as u32).to_le_bytes());
        file.extend_from_slice(&info.to_le_bytes());
        file.extend_from_slice(&width.to_le_bytes());
        file.extend_from_slice(&height.to_le_bytes());
        file.extend_from_slice(&planes.to_le_bytes());
        file.extend_from_slice(&bpp.to_le_bytes());
        file.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        file.extend_from_slice(&0u32.to_le_bytes()); // biSizeImage
        file.extend_from_slice(&0i32.to_le_bytes()); // 分辨率未知，按 96 DPI 处理
        file.extend_from_slice(&0i32.to_le_bytes());
        file.extend_from_slice(&(palette_entries as u32).to_le_bytes());
        file.extend_from_slice(&0u32.to_le_bytes());
        for i in 0..palette_entries {
            let p = palette_start + i * 3;
            file.extend_from_slice(&[dib[p], dib[p + 1], dib[p + 2], 0]);
        }
        file.extend_from_slice(&dib[palette_start + palette_bytes..]);
    } else {
        if header_size < 40 || dib.len() < header_size {
            return Err(ConvertError::InvalidData("不支持的 DIB 头".into()));
        }
        let width = i32_at(dib, 4).unwrap_or(0);
        let height = i32_at(dib, 8).unwrap_or(0);
        let bpp = u16_at(dib, 14).unwrap_or(0) as u32;
        let compression = u32_at(dib, 16).unwrap_or(0);
        let clr_used = u32_at(dib, 32).unwrap_or(0) as usize;
        check_image_dims(width, height)?;
        // 内嵌 JPEG/PNG 的 DIB 很少见，直接拒绝，让上层改用其它剪贴板格式。
        if compression == 4 || compression == 5 {
            return Err(ConvertError::Unsupported("内嵌 JPEG/PNG 的 DIB".into()));
        }
        let palette_bytes = if bpp > 0 && bpp <= 8 {
            let entries = if clr_used > 0 {
                clr_used
            } else {
                1usize << bpp
            };
            let available = (dib.len() - header_size) / 4;
            entries.min(available) * 4
        } else if header_size == 40 && compression == 3 {
            12
        } else if header_size == 40 && compression == 6 {
            16
        } else {
            0
        };
        let pixel_offset = 14 + header_size + palette_bytes;
        if dib.len() + 14 < pixel_offset {
            return Err(ConvertError::InvalidData("DIB 像素数据不完整".into()));
        }
        file.extend_from_slice(b"BM");
        let file_size = u32::try_from(
            14usize
                .checked_add(dib.len())
                .ok_or_else(|| ConvertError::InvalidData("DIB 数据过大".into()))?,
        )
        .map_err(|_| ConvertError::InvalidData("DIB 超过 4GB 上限".into()))?;
        file.extend_from_slice(&file_size.to_le_bytes());
        file.extend_from_slice(&0u32.to_le_bytes());
        file.extend_from_slice(&(pixel_offset as u32).to_le_bytes());
        file.extend_from_slice(dib);
    }

    if file.len() < 14 {
        return Err(ConvertError::InvalidData("BMP 数据为空".into()));
    }
    let size = u32::try_from(file.len())
        .map_err(|_| ConvertError::InvalidData("BMP 超过 4GB 上限".into()))?;
    file[2..6].copy_from_slice(&size.to_le_bytes());
    Ok(file)
}

/// 从 DIB 头读取像素尺寸和分辨率（DPI）。
fn dib_metrics(dib: &[u8]) -> Option<(u32, u32, f64, f64)> {
    let header_size = u32_at(dib, 0)? as usize;
    let (width, height, dpi_x, dpi_y) = if header_size == 12 {
        (u16_at(dib, 4)? as i32, u16_at(dib, 6)? as i32, 0, 0)
    } else {
        let width = i32_at(dib, 4)?;
        let height = i32_at(dib, 8)?;
        let xppm = i32_at(dib, 24).unwrap_or(0).unsigned_abs() as f64;
        let yppm = i32_at(dib, 28).unwrap_or(0).unsigned_abs() as f64;
        (
            width,
            height,
            (xppm * 0.0254).round() as i32,
            (yppm * 0.0254).round() as i32,
        )
    };
    if width <= 0 || height == 0 {
        return None;
    }
    let dpi_x = if dpi_x > 1 { dpi_x as f64 } else { 96.0 };
    let dpi_y = if dpi_y > 1 { dpi_y as f64 } else { 96.0 };
    Some((width as u32, height.unsigned_abs(), dpi_x, dpi_y))
}

fn encode_png(image: &image::DynamicImage) -> Result<(Vec<u8>, u32, u32)> {
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return Err(ConvertError::Empty);
    }
    let rgba = image.to_rgba8();
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        // 压缩级别适中，兼顾文件大小与转换速度。
        encoder.set_compression(png::Compression::Default);
        let mut writer = encoder
            .write_header()
            .map_err(|e| ConvertError::InvalidData(format!("PNG 编码失败：{e}")))?;
        writer
            .write_image_data(rgba.as_raw())
            .map_err(|e| ConvertError::InvalidData(format!("PNG 编码失败：{e}")))?;
    }
    Ok((png, width, height))
}

const MAX_IMAGE_DIM: u32 = 16_384;
const MAX_IMAGE_PIXELS: u64 = 64 * 1024 * 1024;

fn image_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(256 * 1024 * 1024);
    limits
}

fn check_image_dims(width: i32, height: i32) -> Result<()> {
    if width <= 0 || height == 0 {
        return Err(ConvertError::InvalidData("位图尺寸无效".into()));
    }
    let w = width as u64;
    let h = height.unsigned_abs() as u64;
    if w > MAX_IMAGE_DIM as u64
        || h > MAX_IMAGE_DIM as u64
        || w.saturating_mul(h) > MAX_IMAGE_PIXELS
    {
        return Err(ConvertError::InvalidData("位图尺寸超出安全上限".into()));
    }
    Ok(())
}

fn decode_bmp_bytes(bmp: &[u8]) -> Result<image::DynamicImage> {
    let mut reader = image::ImageReader::with_format(Cursor::new(bmp), image::ImageFormat::Bmp);
    reader.limits(image_limits());
    reader
        .decode()
        .map_err(|e| ConvertError::InvalidData(format!("位图解码失败：{e}")))
}

/// 把剪贴板中的 DIB 解码为 PNG。
pub fn decode_dib(dib: &[u8]) -> Result<RasterImage> {
    if dib.is_empty() {
        return Err(ConvertError::Empty);
    }
    let (width, height, dpi_x, dpi_y) =
        dib_metrics(dib).ok_or_else(|| ConvertError::InvalidData("DIB 头无效".into()))?;
    let bmp = dib_to_bmp(dib)?;
    let image = decode_bmp_bytes(&bmp)?;
    let (png, png_w, png_h) = encode_png(&image)?;
    let _ = (width, height);
    Ok(RasterImage {
        png,
        width_px: png_w,
        height_px: png_h,
        dpi_x,
        dpi_y,
    })
}

/// 把 BMP 文件字节解码为 PNG。
pub fn decode_bmp(bytes: &[u8]) -> Result<RasterImage> {
    if bytes.len() < 14 || &bytes[0..2] != b"BM" {
        return Err(ConvertError::NotMetafile("不是 BMP 位图"));
    }
    let pixel_offset = u32_at(bytes, 10).unwrap_or(0) as usize;
    let header_size = u32_at(bytes, 14).unwrap_or(0) as usize;
    let (width, height, dpi_x, dpi_y) = if header_size >= 40 && bytes.len() >= 14 + 40 {
        let w = i32_at(bytes, 18).unwrap_or(0);
        let h = i32_at(bytes, 22).unwrap_or(0);
        let xppm = i32_at(bytes, 38).unwrap_or(0).unsigned_abs() as f64;
        let yppm = i32_at(bytes, 42).unwrap_or(0).unsigned_abs() as f64;
        let dx = (xppm * 0.0254).round();
        let dy = (yppm * 0.0254).round();
        (
            w,
            h,
            if dx > 1.0 { dx } else { 96.0 },
            if dy > 1.0 { dy } else { 96.0 },
        )
    } else {
        (0, 0, 96.0, 96.0)
    };
    if width <= 0 || height == 0 {
        return Err(ConvertError::InvalidData("BMP 尺寸无效".into()));
    }
    let _ = pixel_offset;
    let image = decode_bmp_bytes(bytes)?;
    let (png, png_w, png_h) = encode_png(&image)?;
    Ok(RasterImage {
        png,
        width_px: png_w,
        height_px: png_h,
        dpi_x,
        dpi_y,
    })
}

/// 用一张位图构造中间场景，后续可用同样的选项生成 SVG。
pub fn raster_drawing(image: &RasterImage) -> Drawing {
    let (width_mm, height_mm) = image.size_mm();
    let width_mm = width_mm.max(0.1);
    let height_mm = height_mm.max(0.1);
    let mut stats = ParseStats::default();
    stats.raster_images = 1;
    Drawing {
        source: SourceKind::Raster,
        page_width_mm: width_mm,
        page_height_mm: height_mm,
        items: vec![Item::Image(ImageItem {
            png: image.png.clone(),
            x: 0.0,
            y: 0.0,
            width: width_mm,
            height: height_mm,
            opacity: 1.0,
            clip: None,
        })],
        stats,
        warnings: Vec::new(),
        fallback_texts: 0,
    }
}

/// 一步完成：DIB 字节 → 中间场景。
pub fn parse_dib(dib: &[u8]) -> Result<Drawing> {
    let image = decode_dib(dib)?;
    Ok(raster_drawing(&image))
}

/// 把剪贴板中已编码的 PNG（注册格式 `PNG`）解码为统一的 RGBA PNG。
pub fn decode_png(bytes: &[u8]) -> Result<RasterImage> {
    if bytes.is_empty() {
        return Err(ConvertError::Empty);
    }
    let (mut dpi_x, mut dpi_y) = (96.0, 96.0);
    if let Ok(reader) = png::Decoder::new(Cursor::new(bytes)).read_info()
        && let Some(dims) = reader.info().pixel_dims
        && dims.unit == png::Unit::Meter
    {
        let dx = (dims.xppu as f64 * 0.0254).round();
        let dy = (dims.yppu as f64 * 0.0254).round();
        if dx > 1.0 {
            dpi_x = dx;
        }
        if dy > 1.0 {
            dpi_y = dy;
        }
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
    reader.limits(image_limits());
    let image = reader
        .decode()
        .map_err(|e| ConvertError::InvalidData(format!("PNG 解码失败：{e}")))?;
    let (png, width_px, height_px) = encode_png(&image)?;
    Ok(RasterImage {
        png,
        width_px,
        height_px,
        dpi_x,
        dpi_y,
    })
}

/// 一步完成：PNG 字节 → 中间场景。
pub fn parse_png(bytes: &[u8]) -> Result<Drawing> {
    let image = decode_png(bytes)?;
    Ok(raster_drawing(&image))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_bmp(width: u32, height: u32) -> Vec<u8> {
        let row = (width * 3 + 3) & !3;
        let pixel_size = row * height;
        let mut bmp = Vec::new();
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&((14 + 40 + pixel_size) as u32).to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&54u32.to_le_bytes());
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&(width as i32).to_le_bytes());
        bmp.extend_from_slice(&(height as i32).to_le_bytes());
        bmp.extend_from_slice(&1u16.to_le_bytes());
        bmp.extend_from_slice(&24u16.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&(pixel_size as u32).to_le_bytes());
        bmp.extend_from_slice(&3780i32.to_le_bytes()); // 96 DPI
        bmp.extend_from_slice(&3780i32.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        for y in 0..height {
            for _ in 0..width {
                bmp.extend_from_slice(&[0, 0, 255]); // BGR 红色
            }
            for _ in (width * 3)..row {
                bmp.push(0);
            }
            let _ = y;
        }
        bmp
    }

    #[test]
    fn decodes_dib_and_builds_scene() {
        let bmp = make_bmp(4, 2);
        let dib = &bmp[14..];
        let image = decode_dib(dib).unwrap();
        assert_eq!(image.width_px, 4);
        assert_eq!(image.height_px, 2);
        assert!((image.dpi_x - 96.0).abs() < 0.6);
        assert_eq!(
            &image.png[..8],
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
        );
        let drawing = raster_drawing(&image);
        assert_eq!(drawing.source, SourceKind::Raster);
        assert_eq!(drawing.items.len(), 1);

        // PNG 回读（剪贴板注册格式 PNG 的路径）。
        let again = parse_png(&image.png).unwrap();
        let Item::Image(item) = &again.items[0] else {
            panic!("应当是嵌入图片")
        };
        assert_eq!(item.png, image.png);
        assert!((again.page_width_mm - 4.0 / 96.0 * 25.4).abs() < 0.01);
    }
}
