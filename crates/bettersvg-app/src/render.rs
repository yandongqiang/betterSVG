//! 把生成的 SVG 栅格化为白底 RGBA 像素，供 CPUI 的 `Bitmap` 显示。
//!
//! 在后台线程运行，不阻塞界面线程。像素与预览图一样铺在白纸上：
//! 即使输出选择透明背景，预览里看到的也是图形叠在白纸上的效果。

use resvg::tiny_skia::{Color, Pixmap, Transform};
use resvg::usvg;

/// 栅格化后的预览图：非预乘 RGBA，按行排列。
#[derive(Debug, Clone)]
pub struct PreviewImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// 把 SVG 渲染成白底 RGBA，最长边不超过 `max_side` 像素。
pub fn rasterize_svg_rgba(svg: &str, max_side: u32) -> Result<PreviewImage, String> {
    // 显式拒绝空输入：部分 usvg 版本会给空文档套用默认尺寸而不报错，
    // 但这并不是一个可预览的图形。
    if svg.trim().is_empty() {
        return Err("SVG 内容为空，无法生成预览".into());
    }
    let max_side = max_side.max(16);
    let mut options = usvg::Options::default();
    // 文字通常已经转成轮廓，只有字体不可用时才会留下 <text>，此时才需要加载系统字体。
    if svg.contains("<text") {
        options.fontdb_mut().load_system_fonts();
    }
    let tree =
        usvg::Tree::from_str(svg, &options).map_err(|e| format!("无法解析生成的 SVG：{e}"))?;
    // 没有任何可渲染节点的 SVG（例如空的 <svg/>）同样视为无效输入。
    if tree.root().children().is_empty() {
        return Err("SVG 中没有可渲染的内容，无法生成预览".into());
    }
    let size = tree.size();
    let (width, height) = (size.width(), size.height());
    if !(width.is_finite() && height.is_finite()) || width <= 0.0 || height <= 0.0 {
        return Err("图形尺寸为空，无法生成预览".into());
    }
    let scale = max_side as f32 / width.max(height);
    let width_px = (width * scale).round().clamp(1.0, max_side as f32) as u32;
    let height_px = (height * scale).round().clamp(1.0, max_side as f32) as u32;
    let mut pixmap =
        Pixmap::new(width_px, height_px).ok_or_else(|| "无法分配预览画布".to_string())?;
    // 先铺满不透明白色：之后所有像素的 alpha 都是 255，
    // 预乘 RGBA 与 CPUI 需要的直接 RGBA 完全一致。
    pixmap.fill(Color::WHITE);
    resvg::render(
        &tree,
        Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    Ok(PreviewImage {
        width: width_px,
        height: height_px,
        rgba: pixmap.take(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2×1 比例的黑矩形：检查白底、尺寸和像素值。
    #[test]
    fn rasterizes_svg_on_white_paper_to_rgba() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40mm" height="20mm" viewBox="0 0 40 20"><rect x="5" y="5" width="30" height="10" fill="#000000"/></svg>"##;
        let image = rasterize_svg_rgba(svg, 200).unwrap();
        assert_eq!((image.width, image.height), (200, 100));
        assert_eq!(image.rgba.len(), 200 * 100 * 4);
        let pixel = |x: u32, y: u32| {
            let i = ((y * image.width + x) * 4) as usize;
            [
                image.rgba[i],
                image.rgba[i + 1],
                image.rgba[i + 2],
                image.rgba[i + 3],
            ]
        };
        // 角落是白纸，中心是黑色矩形，且所有像素不透明。
        assert!(pixel(2, 2)[..3].iter().all(|&c| c > 240));
        assert_eq!(pixel(2, 2)[3], 255);
        assert!(pixel(100, 50)[..3].iter().all(|&c| c < 30));
        assert_eq!(pixel(100, 50)[3], 255);
    }

    #[test]
    fn rejects_empty_or_invalid_svg() {
        assert!(rasterize_svg_rgba("<svg xmlns=\"http://www.w3.org/2000/svg\"/>", 200).is_err());
        assert!(rasterize_svg_rgba("not svg", 200).is_err());
        assert!(rasterize_svg_rgba("   ", 200).is_err());
    }
}
