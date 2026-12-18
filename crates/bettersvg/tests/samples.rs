//! 用随项目附带的 EMF 样例做端到端测试，并把 SVG 渲染成 PNG 供人工比对。

use std::path::PathBuf;

use bettersvg::converter::{
    BackgroundMode, ConvertOptions, FillColorMode, ImageSizeMode, LineWidthMode, UnitSystem,
    convert_emf, convert_wmf, parse_emf, parse_wmf, render_svg,
};

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("读取样例 {} 失败：{e}", path.display()))
}

fn out_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-output");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn render_png(svg: &str, path: &std::path::Path, width_px: u32) {
    let mut options = resvg::usvg::Options::default();
    options.fontdb_mut().load_system_fonts();
    let tree = resvg::usvg::Tree::from_str(svg, &options).expect("SVG 应当能被 usvg 解析");
    let size = tree.size();
    let scale = width_px as f32 / size.width();
    let height_px = (size.height() * scale).round().max(1.0) as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width_px, height_px).unwrap();
    pixmap.fill(resvg::tiny_skia::Color::WHITE);
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap.save_png(path).unwrap();
}

#[test]
fn converts_samples_and_dumps_output() {
    for (name, stem) in [
        ("sample_emfonly.emf", "sample_emfonly"),
        ("sample_dual.emf", "sample_dual"),
    ] {
        let bytes = fixture(name);
        let drawing = parse_emf(&bytes).expect("样例应当可以解析");
        println!(
            "[{stem}] source={:?} page={:.2}x{:.2}mm items={} shapes={} fills={} strokes={} texts={} outlines={} fallback={} skipped={} warnings={:?} unsupported={:?}",
            drawing.source,
            drawing.page_width_mm,
            drawing.page_height_mm,
            drawing.items.len(),
            drawing.stats.shapes,
            drawing.stats.fills,
            drawing.stats.strokes,
            drawing.stats.texts,
            drawing.stats.text_outlines,
            drawing.fallback_texts,
            drawing.stats.skipped_records,
            drawing.warnings,
            drawing.stats.unsupported,
        );
        let options = ConvertOptions {
            trim: false,
            background: BackgroundMode::White,
            ..Default::default()
        };
        let output = render_svg(&drawing, &options);
        assert!(output.shape_count > 0, "应该至少有一条图形");
        assert_eq!(drawing.fallback_texts, 0, "系统字体可用时不应退回 SVG 文本");
        assert_eq!(output.image_count, 0, "纯 EMF 样例不应包含位图");
        let svg_path = out_dir().join(format!("{stem}.svg"));
        std::fs::write(&svg_path, &output.svg).unwrap();
        render_png(&output.svg, &out_dir().join(format!("{stem}.png")), 1200);
    }
}

#[test]
fn converts_wmf_sample_natively() {
    let bytes = fixture("sample.wmf");
    let drawing = parse_wmf(&bytes).expect("样例应当能被原生 WMF 解析器解析");
    println!(
        "[sample.wmf 原生] page={:.2}x{:.2}mm items={} shapes={} fills={} strokes={} texts={} outlines={} fallback={} skipped={} warnings={:?} unsupported={:?}",
        drawing.page_width_mm,
        drawing.page_height_mm,
        drawing.items.len(),
        drawing.stats.shapes,
        drawing.stats.fills,
        drawing.stats.strokes,
        drawing.stats.texts,
        drawing.stats.text_outlines,
        drawing.fallback_texts,
        drawing.stats.skipped_records,
        drawing.warnings,
        drawing.stats.unsupported,
    );
    assert!(drawing.stats.shapes > 0, "WMF 样例应当包含矢量图形");
    assert!(drawing.stats.texts > 0, "WMF 样例应当包含文字");
    assert_eq!(drawing.stats.skipped_records, 0, "WMF 样例不应跳过任何记录");
    // 放置头记录了 120 × 80 mm 的页面外框。
    assert!(
        (drawing.page_width_mm - 120.0).abs() < 1.0 && (drawing.page_height_mm - 80.0).abs() < 1.0,
        "WMF 页面尺寸应接近 120 × 80 mm，实际为 {:.2} × {:.2} mm",
        drawing.page_width_mm,
        drawing.page_height_mm,
    );
    let full = convert_wmf(
        &bytes,
        &ConvertOptions {
            trim: false,
            background: BackgroundMode::White,
            ..Default::default()
        },
    )
    .expect("原生 WMF 应当能生成 SVG");
    assert!(full.svg.contains("<svg"));
    assert!(full.shape_count > 0);
    let trimmed = convert_wmf(&bytes, &ConvertOptions::default()).expect("裁剪渲染应当成功");
    assert!(trimmed.trimmed);
    std::fs::write(out_dir().join("sample_wmf_native.svg"), &full.svg).unwrap();
}

#[cfg(windows)]
#[test]
fn converts_wmf_sample_via_system_conversion() {
    let bytes = fixture("sample.wmf");
    let emf = bettersvg::clipboard::wmf_to_emf(&bytes).expect("WMF 应当能通过系统 API 转成 EMF");
    let drawing = parse_emf(&emf).expect("转换后的 EMF 应当可以解析");
    println!(
        "[sample.wmf] page={:.2}x{:.2}mm shapes={} texts={} fallback={} warnings={:?}",
        drawing.page_width_mm,
        drawing.page_height_mm,
        drawing.stats.shapes,
        drawing.stats.texts,
        drawing.fallback_texts,
        drawing.warnings,
    );
    assert!(drawing.stats.shapes > 0, "WMF 样例应当包含矢量图形");
    assert!(drawing.stats.texts > 0, "WMF 样例应当包含文字");
    // 放置头记录了 120 × 80 mm 的页面外框，转换后应当保留物理尺寸。
    assert!(
        (drawing.page_width_mm - 120.0).abs() < 1.0 && (drawing.page_height_mm - 80.0).abs() < 1.0,
        "WMF 页面尺寸应接近 120 × 80 mm，实际为 {:.2} × {:.2} mm",
        drawing.page_width_mm,
        drawing.page_height_mm,
    );
    let output = convert_emf(
        &emf,
        &ConvertOptions {
            trim: false,
            background: BackgroundMode::White,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(output.shape_count > 0);
    let trimmed = convert_emf(&emf, &ConvertOptions::default()).unwrap();
    assert!(trimmed.trimmed);
    std::fs::write(out_dir().join("sample_wmf.svg"), &trimmed.svg).unwrap();
    render_png(&trimmed.svg, &out_dir().join("sample_wmf.png"), 900);
}

#[test]
fn betterwmf_options_render_real_sample() {
    let bytes = fixture("sample_emfonly.emf");
    let drawing = parse_emf(&bytes).unwrap();
    let options = ConvertOptions {
        line_width_mode: LineWidthMode::Advanced,
        fill_color_mode: FillColorMode::Advanced,
        image_size_mode: ImageSizeMode::TargetWidthInch(6.0),
        rotation_deg: 15.0,
        white_line_to_black: true,
        remove_unneeded_lines: true,
        margin_percent: 0.5,
        unit_system: UnitSystem::Metric,
        ..Default::default()
    };
    let output = render_svg(&drawing, &options);
    assert!(output.shape_count > 0);
    assert!(output.svg.contains("rotate(15 "), "应包含旋转变换");
    assert!(
        (output.width_mm - 152.4).abs() < 0.01,
        "指定宽度应为 6 英寸 = 152.4 mm，实际 {}",
        output.width_mm
    );
    // 生成的 SVG 必须仍可被标准 SVG 渲染器解析。
    let mut usvg_options = resvg::usvg::Options::default();
    usvg_options.fontdb_mut().load_system_fonts();
    resvg::usvg::Tree::from_str(&output.svg, &usvg_options).expect("高级选项生成的 SVG 应可解析");
}

#[test]
fn trim_keeps_margin_around_content() {
    let bytes = fixture("sample_emfonly.emf");
    let drawing = parse_emf(&bytes).unwrap();
    let options = ConvertOptions {
        trim: true,
        margin_mm: 2.0,
        ..Default::default()
    };
    let trimmed = convert_emf(&bytes, &options).unwrap();
    assert!(trimmed.trimmed);
    let bounds = drawing.content_bounds().unwrap();
    println!(
        "content bounds: {bounds:?}, page: {}x{}",
        drawing.page_width_mm, drawing.page_height_mm
    );
    assert!((trimmed.view_width_mm - (bounds.width() + 4.0)).abs() < 0.01);
    assert!((trimmed.view_height_mm - (bounds.height() + 4.0)).abs() < 0.01);
    assert!(
        bounds.width() < drawing.page_width_mm,
        "样例内容宽度应小于页面宽度"
    );
    let full = convert_emf(
        &bytes,
        &ConvertOptions {
            trim: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!full.trimmed);
    assert!((full.width_mm - drawing.page_width_mm).abs() < 0.01);
    render_png(
        &trimmed.svg,
        &out_dir().join("sample_emfonly_trimmed.png"),
        1200,
    );
}
