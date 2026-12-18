//! betterSVG 的 CPUI 全功能界面。
//!
//! CPUI 是即时模式框架：每帧在 `App::ui` 里重新声明整个界面，控件直接读写状态字段。
//! 后台线程（读取剪贴板/文件、转换 SVG、栅格化预览）通过 `std::sync::mpsc` 把结果送回
//! 界面线程，并用 CPUI 的 `Waker` 唤醒重绘；所有结果都带版本号，过期结果直接丢弃。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use bettersvg::clipboard;
use bettersvg::converter::svg::SvgOutput;
use bettersvg::converter::{
    BackgroundMode, ColorMode, ConvertOptions, Drawing, FillColorMode, ImageSizeMode,
    LineWidthMode, Rgb, SourceKind, render_svg,
};
use cpui::{
    Align, App, Bitmap, Color, CursorIcon, FileDialog, FileDialogOutcome, IconName, Key, Place,
    Rect, Scrollbar, Sizing, Style, Ui, Window,
};

use crate::model::{
    AutoConvertDecision, LoadOutcome, PREVIEW_MAX_SIDE, ParsedDoc, ViewState,
    auto_convert_decision, collect_warnings, color_mode_hint, embedded_png_dims, format_bytes,
    inch_text, length_text, options_differ_from_default, round2, summarize_formats,
};
use crate::render::{PreviewImage, rasterize_svg_rgba};
use crate::settings::{self, Settings};

cpui::actions! {
    /// 窗口级快捷键动作（Ctrl+R/O/S/C）。
    pub enum Command {
        CopySvg = "copy-svg",
        SaveSvg = "save-svg",
        OpenFile = "open-file",
        ReadClipboard = "read-clipboard",
    }
}

/// 拖动滑块/修改选项时合并连续渲染请求的等待时间（毫秒）。
const RENDER_DEBOUNCE_MS: u64 = 50;
/// 监听剪贴板变化的轮询间隔（毫秒）。
const WATCH_INTERVAL_MS: u64 = 350;
/// 选项变化后合并写盘的等待时间（毫秒）；避免拖动滑块时每帧写配置文件。
const SETTINGS_SAVE_DEBOUNCE_MS: u64 = 400;
/// 记录最近失败过的剪贴板序列号上限（跳过重试，避免死循环）。
const MAX_FAILED_SEQUENCES: usize = 64;
/// AutoCAD ACI 颜色索引上限（1..=255；256 为 ByLayer，不参与映射）。
const ACI_MAX: u8 = 255;
/// 高级选项弹窗与窗口边缘的间距。
const ADVANCED_MARGIN: f32 = 16.0;
/// 高级选项弹窗的最大宽度与最大高度（实际尺寸还会随窗口缩小）。
const ADVANCED_MAX_W: f32 = 660.0;
const ADVANCED_MAX_H: f32 = 700.0;
/// 高级选项弹窗标题栏高度（可按住拖动）。
const ADVANCED_TITLE_H: f32 = 40.0;

const TOOLBAR_H: f32 = 54.0;
const STATUS_H: f32 = 30.0;
const PREVIEW_PAD: f32 = 16.0;
/// 左侧设置面板宽度：单栏布局更紧凑，随窗口增大而加宽，但夹在 [300, 380] 之间。
/// 窗口 920 时取 300，1180 时约 366，大屏封顶 380，给右侧预览留足空间。
const SETTINGS_MIN_W: f32 = 300.0;
const SETTINGS_MAX_W: f32 = 380.0;
const SETTINGS_W_RATIO: f32 = 0.31;
/// 右侧下方「来源 / 输出」信息区高度（两卡片并排，内容超出时各自滚动）。
const INFO_H: f32 = 204.0;
/// 右侧太窄时信息卡片改为上下堆叠，此时信息区更高。
const INFO_H_STACKED: f32 = 170.0;

/// 计算左侧设置面板在该窗口宽度下的实际宽度。
fn settings_width(win_w: f32) -> f32 {
    (win_w * SETTINGS_W_RATIO).clamp(SETTINGS_MIN_W, SETTINGS_MAX_W)
}

/// 右侧信息区是否窄到需要把两张卡片上下堆叠。
fn info_stacked(win_w: f32) -> bool {
    win_w - settings_width(win_w) < 240.0
}

/// 给定窗口宽度与是否已有文档，返回右侧下方信息区占用的高度（无文档时为 0）。
fn info_height(win_w: f32, has_doc: bool) -> f32 {
    if !has_doc {
        0.0
    } else if info_stacked(win_w) {
        INFO_H_STACKED
    } else {
        INFO_H
    }
}

// ---- 统一配色（低饱和，仅为视觉层次，不打包任何字体/图片资源）----
/// 主强调色：与 CPUI 默认主按钮一致，用于标题强调条、图标与选中态。
const ACCENT: Color = Color::hex(0x2563eb);
/// 强调色浅底：选中行、空状态图标底，避免高饱和大色块。
const ACCENT_TINT: Color = Color::hex(0x2563eb).alpha(0.08);
/// 预览画布底色：比纯灰更柔和的浅蓝灰，衬托白纸。
const PREVIEW_BG: Color = Color::hex(0xf2f4f8);
/// 检查器卡片底色：在白底上给出极轻的层次。
const CARD_BG: Color = Color::hex(0xfafbfc);
/// 卡片/纸张的细边框色。
const CARD_BORDER: Color = Color::hex(0xe6e9ee);
/// 状态栏状态点：成功（低饱和绿）与进行中（蓝）。
const STATUS_OK: Color = Color::hex(0x2f9e63);
const STATUS_BUSY: Color = Color::hex(0x2563eb);

/// ACI 颜色选择器的常用预设色。
static ACI_PRESETS: [Color; 16] = [
    Color::hex(0x000000),
    Color::hex(0xff0000),
    Color::hex(0xffff00),
    Color::hex(0x00ff00),
    Color::hex(0x00ffff),
    Color::hex(0x0000ff),
    Color::hex(0xff00ff),
    Color::hex(0xffffff),
    Color::hex(0x808080),
    Color::hex(0xc0c0c0),
    Color::hex(0x800000),
    Color::hex(0x008000),
    Color::hex(0x000080),
    Color::hex(0x808000),
    Color::hex(0x800080),
    Color::hex(0x008080),
];

fn cpui_color(rgb: Rgb) -> Color {
    Color::hex(((rgb.r as u32) << 16) | ((rgb.g as u32) << 8) | rgb.b as u32)
}

fn rgb_from_color(color: Color) -> Rgb {
    let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Rgb::new(to_u8(color.r), to_u8(color.g), to_u8(color.b))
}

/// 分区标题：左侧强调条 + 可选图标 + 标题（+ 副标题），统一检查器的视觉层次。
/// 两栏布局下字号收紧：标题 13px、副标题 11px。
fn section_header(ui: &mut Ui<'_>, icon: Option<IconName>, title: &str, subtitle: Option<&str>) {
    ui.column().w_fill().gap(2).children(|ui| {
        ui.row().w_fill().gap(6).items_center().children(|ui| {
            // 3px 圆角竖条：只用软件渲染已支持的 rounded，不引入阴影/裁剪。
            ui.canvas(3.0, 13.0).pointer_events_none().paint(|p| {
                let (w, h) = p.size();
                p.rounded(Rect::new(0.0, 0.0, w, h), 1.5, ACCENT);
            });
            if let Some(name) = icon {
                ui.icon(name).size(13.0).text_color(ACCENT);
            }
            ui.text(title.to_owned()).text_size(13.0).font_semibold();
        });
        if let Some(subtitle) = subtitle {
            ui.text(subtitle.to_owned()).text_size(11.0).muted();
        }
    });
}

/// 保留原调用点：普通分区标题也获得强调条与更清晰的层级。
fn section_title(ui: &mut Ui<'_>, text: &str) {
    section_header(ui, None, text, None);
}

/// 内容卡片：统一的浅底、细边框、圆角与内边距，把一组相关控件收拢成块。
/// 两栏内每张卡片使用相同内边距与间距，保证左右两栏卡片整齐对齐。
/// 用函数指针传入分区方法，让卡片的闭包只有一处实例化，避免增大可执行文件。
fn section_card(
    ui: &mut Ui<'_>,
    fill: Color,
    app: &mut BetterSvgApp,
    section: fn(&mut BetterSvgApp, &mut Ui<'_>),
) {
    let border = ui.theme().border;
    let style = Style::column()
        .w_fill()
        .p(8)
        .gap(6)
        .rounded(8)
        .bg(fill)
        .border(1, border);
    ui.container(style).children(|ui| section(app, ui));
}

/// 高级弹窗内的分组卡片：与左侧常规卡片相同的浅底、细边框、圆角与内边距。
fn option_card(ui: &mut Ui<'_>, body: impl FnOnce(&mut Ui<'_>)) {
    let t = ui.theme();
    let fill = if t.is_dark() {
        t.surface.mix(t.muted, 0.4)
    } else {
        CARD_BG
    };
    let border = t.border;
    let style = Style::column()
        .w_fill()
        .p(8)
        .gap(6)
        .rounded(8)
        .bg(fill)
        .border(1, border);
    ui.container(style).children(body);
}

/// 小圆点：用圆角矩形绘制的纯色点，用于状态栏/空状态的轻量强调。
fn status_dot(ui: &mut Ui<'_>, color: Color, size: f32) {
    ui.canvas(size, size).pointer_events_none().paint(move |p| {
        let (w, h) = p.size();
        p.rounded(Rect::new(0.0, 0.0, w, h), size / 2.0, color);
    });
}

fn info_row(ui: &mut Ui<'_>, label: &str, value: impl Into<String>) {
    ui.row().w_fill().gap(6).items_start().children(|ui| {
        // 固定标签宽度，让多行信息的取值右对齐成一列；标签 11px、取值 12px，紧凑排布。
        ui.text(label.to_owned()).text_size(10.0).muted().w(44);
        ui.text(value.into())
            .text_size(11.0)
            .w_fill()
            .text_align(Align::End);
    });
}

/// 一行滑块：上方是标题与当前值，下方是 CPUI 滑块；返回本帧是否有用户改动。
#[allow(clippy::too_many_arguments)]
fn slider_row(
    ui: &mut Ui<'_>,
    title: &str,
    value: &mut f64,
    range: std::ops::RangeInclusive<f64>,
    step: f64,
    display: String,
    disabled: bool,
) -> bool {
    let mut changed = false;
    ui.column().w_fill().gap(3).children(|ui| {
        ui.row()
            .w_fill()
            .justify_between()
            .items_center()
            .children(|ui| {
                ui.text(title.to_owned()).text_size(12.0);
                ui.text(display).text_size(11.0).muted();
            });
        changed = ui
            .slider(value, range)
            .step(step)
            .disabled(disabled)
            .changed();
    });
    changed
}

/// 高级选项里显示 ACI 映射颜色的小色块。
fn color_swatch(ui: &mut Ui<'_>, rgb: Rgb, width: f32) {
    let color = cpui_color(rgb);
    let border = ui.theme().border;
    ui.canvas(width, 14.0)
        .pointer_events_none()
        .paint(move |p| {
            let (w, h) = p.size();
            p.rounded(Rect::new(0.0, 0.0, w, h), 2.0, border);
            let inner = Rect::new(1.0, 1.0, (w - 2.0).max(0.0), (h - 2.0).max(0.0));
            p.rounded(inner, 1.0, color);
        });
}

/// 后台线程送回界面线程的事件。
pub enum BgEvent {
    ClipboardLoaded {
        rev: u64,
        outcome: LoadOutcome,
        sequence: u32,
        from_watch: bool,
    },
    FileLoaded {
        rev: u64,
        name: String,
        result: Result<ParsedDoc, String>,
    },
    RenderDone {
        rev: u64,
        output: SvgOutput,
        preview: Result<PreviewImage, String>,
        elapsed_ms: f64,
    },
    UpdateChecked {
        result: Result<crate::updater::UpdateCheckResult, String>,
    },
}

/// 等待防抖到期的渲染请求。
struct PendingRender {
    rev: u64,
    due: Instant,
    drawing: Arc<Drawing>,
    options: ConvertOptions,
}

/// 高级选项弹窗内的临时副本。弹窗里的编辑只改草稿，点「确定」才写回 `self.options`。
struct AdvancedDraft {
    options: ConvertOptions,
    // 尺寸模式各分支的当前值，切换模式时保留用户上次输入（仅高级弹窗使用）。
    percent_value: f64,
    target_width_inch: f64,
    target_height_inch: f64,
    ratio_units: f64,
    selected_aci: u8,
    help_open: bool,
    /// 下一帧把 ACI 列表滚动到当前选中的颜色行（上一色/下一色/恢复全部默认后）。
    scroll_to_selected: bool,
    /// 本次弹窗内是否点过「恢复全部默认」，用于确定时直接走全局默认恢复与立即落盘。
    reset_pending: bool,
}

/// 高级选项弹窗的尺寸：随窗口适配，四周留出边距并设置上限。
fn advanced_panel_size(win_w: f32, win_h: f32) -> (f32, f32) {
    let w = (win_w - 2.0 * ADVANCED_MARGIN)
        .max(120.0)
        .min(ADVANCED_MAX_W);
    let h = (win_h - 2.0 * ADVANCED_MARGIN)
        .max(140.0)
        .min(ADVANCED_MAX_H);
    (w, h)
}

/// 高级选项弹窗底部按钮的动作。
enum AdvancedAction {
    Ok,
    Cancel,
    ResetAll,
    /// 本帧没有点击任何按钮。
    None,
}

pub struct BetterSvgApp {
    // 输出选项及其界面状态
    options: ConvertOptions,
    /// 高级选项弹窗的草稿；为 `None` 表示弹窗未打开或已丢弃。
    advanced_draft: Option<AdvancedDraft>,
    /// 高级选项弹窗左上角位置（逻辑像素，记录拖动后的位置并限制在窗口内）。
    advanced_pos: (f32, f32),
    /// 正在拖动高级弹窗标题栏时，指针相对弹窗左上角的偏移。
    advanced_drag: Option<(f32, f32)>,
    selected_aci: u8,

    // 当前文档与输出
    doc: Option<Arc<ParsedDoc>>,
    output: Option<SvgOutput>,
    preview: Option<Bitmap>,
    preview_error: Option<String>,
    state: ViewState,
    status: String,
    render_elapsed_ms: Option<f64>,

    // 异步与剪贴板监听
    tx: Sender<BgEvent>,
    rx: Receiver<BgEvent>,
    started: bool,
    initial_path: Option<PathBuf>,
    auto_read: bool,
    /// 检测到新的 CAD 剪贴板内容时，自动转换并写回剪贴板。
    auto_convert: bool,
    last_sequence: u32,
    own_sequence: Option<u32>,
    /// 待写回的自动转换所对应的剪贴板序列号；写回前用它确认剪贴板未被再次更新。
    pending_auto_copy: Option<u32>,
    /// 自动转换失败（解析失败或写回失败）过的序列号，跳过避免死循环。
    failed_sequences: Vec<u32>,
    loading_clipboard: bool,
    load_rev: u64,
    render_rev: u64,
    rendering: bool,
    pending_render: Option<PendingRender>,

    last_dir: Option<PathBuf>,

    // 默认设置持久化
    settings_path: PathBuf,
    settings_dirty: bool,
    settings_due: Option<Instant>,

    // 检查更新状态
    checking_update: bool,
    update_status: Option<String>,
    /// 发现新版本时的 Release 页面链接；仅 Available 时存在。
    update_url: Option<String>,
}

impl BetterSvgApp {
    pub fn new(initial_path: Option<PathBuf>, tx: Sender<BgEvent>, rx: Receiver<BgEvent>) -> Self {
        // 启动时加载上次保存的默认选项与界面开关；文件缺失或损坏时使用默认设置。
        let saved = settings::load_default();
        let mut options = saved.options;
        // 白线转黑由主界面颜色模式联动控制（核心仍保留独立字段以兼容旧配置与转换逻辑）。
        options.white_line_to_black = options.color_mode == ColorMode::WhiteToBlack;
        Self {
            options,
            advanced_draft: None,
            advanced_pos: (0.0, 0.0),
            advanced_drag: None,
            selected_aci: 1,
            doc: None,
            output: None,
            preview: None,
            preview_error: None,
            state: ViewState::Loading {
                label: "正在读取剪贴板…".into(),
            },
            status: "就绪".into(),
            render_elapsed_ms: None,
            tx,
            rx,
            started: false,
            initial_path,
            auto_read: saved.auto_read,
            auto_convert: saved.auto_convert,
            last_sequence: clipboard::sequence_number(),
            own_sequence: None,
            pending_auto_copy: None,
            failed_sequences: Vec::new(),
            loading_clipboard: false,
            load_rev: 0,
            render_rev: 0,
            rendering: false,
            pending_render: None,
            last_dir: None,
            settings_path: settings::default_settings_path(),
            settings_dirty: false,
            settings_due: None,
            checking_update: false,
            update_status: None,
            update_url: None,
        }
    }

    // -----------------------------------------------------------------------
    // 默认设置持久化
    // -----------------------------------------------------------------------

    fn current_settings(&self) -> Settings {
        Settings {
            options: self.options.clone(),
            auto_read: self.auto_read,
            auto_convert: self.auto_convert,
        }
    }

    /// 标记配置已变化，稍后合并写盘（防抖，避免滑块拖动时每帧写文件）。
    fn mark_settings_dirty(&mut self, ui: &mut Ui<'_>) {
        let delay = Duration::from_millis(SETTINGS_SAVE_DEBOUNCE_MS);
        self.settings_dirty = true;
        self.settings_due = Some(Instant::now() + delay);
        ui.request_repaint_after(delay);
    }

    /// 立即把当前设置写入配置文件。
    fn save_settings_now(&mut self) {
        let settings = self.current_settings();
        match settings::save_to_path(&self.settings_path, &settings) {
            Ok(()) => {
                self.settings_dirty = false;
                self.settings_due = None;
            }
            Err(err) => {
                // 保留脏标记并退避重试（5 秒后），避免临时锁文件导致变更静默丢失。
                self.settings_dirty = true;
                self.settings_due = Some(Instant::now() + Duration::from_secs(5));
                self.status = format!("无法保存默认选项（稍后重试）：{err}");
            }
        }
    }

    /// 防抖到期时落盘。
    fn tick_settings(&mut self, ui: &mut Ui<'_>) {
        if !self.settings_dirty {
            return;
        }
        let Some(due) = self.settings_due else {
            self.save_settings_now();
            return;
        };
        let now = Instant::now();
        if now >= due {
            self.save_settings_now();
        } else {
            ui.request_repaint_after(due - now);
        }
    }

    /// 退出前落盘（用于窗口关闭与 Drop）。
    fn flush_settings(&mut self) {
        if self.settings_dirty {
            self.save_settings_now();
        }
    }

    fn record_failed_sequence(&mut self, sequence: u32) {
        if !self.failed_sequences.contains(&sequence) {
            if self.failed_sequences.len() >= MAX_FAILED_SEQUENCES {
                self.failed_sequences.remove(0);
            }
            self.failed_sequences.push(sequence);
        }
    }

    // -----------------------------------------------------------------------
    // 异步事件与后台任务
    // -----------------------------------------------------------------------

    fn poll_async(&mut self, ui: &mut Ui<'_>) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                BgEvent::ClipboardLoaded {
                    rev,
                    outcome,
                    sequence,
                    from_watch,
                } => {
                    if rev != self.load_rev {
                        continue;
                    }
                    self.loading_clipboard = false;
                    self.apply_clipboard_outcome(ui, outcome, sequence, from_watch);
                }
                BgEvent::FileLoaded { rev, name, result } => {
                    if rev != self.load_rev {
                        continue;
                    }
                    match result {
                        Ok(doc) => {
                            let summary =
                                format!("已打开 {name}（{}）", format_bytes(doc.byte_len));
                            self.install_doc(ui, doc, summary);
                        }
                        Err(message) => {
                            let had_doc = self.doc.is_some() && self.output.is_some();
                            if had_doc {
                                self.state = ViewState::Ready;
                            } else {
                                self.clear_doc();
                                self.state = ViewState::Error {
                                    title: "无法打开文件".into(),
                                    message: format!("{name}：{message}"),
                                    retry_clipboard: false,
                                };
                            }
                            self.status = format!("打开失败：{message}");
                            ui.toast(format!("无法打开 {name}：{message}")).danger();
                        }
                    }
                }
                BgEvent::RenderDone {
                    rev,
                    output,
                    preview,
                    elapsed_ms,
                } => {
                    if rev != self.render_rev {
                        continue;
                    }
                    self.output = Some(output);
                    self.render_elapsed_ms = Some(elapsed_ms);
                    match preview {
                        Ok(image) => match Bitmap::from_rgba(image.width, image.height, image.rgba)
                        {
                            Some(bitmap) => {
                                self.preview = Some(bitmap);
                                self.preview_error = None;
                            }
                            None => {
                                self.preview = None;
                                self.preview_error = Some("预览像素尺寸无效，无法显示".into());
                            }
                        },
                        Err(err) => {
                            self.preview = None;
                            self.preview_error = Some(err);
                        }
                    }
                    self.rendering = false;
                    if matches!(self.state, ViewState::Loading { .. }) {
                        self.state = ViewState::Ready;
                    }
                    if let Some(trigger_sequence) = self.pending_auto_copy.take() {
                        if self.preview_error.is_some() {
                            self.record_failed_sequence(trigger_sequence);
                            self.status = "预览生成失败，已跳过自动写回剪贴板".into();
                        } else {
                            let svg = self
                                .output
                                .as_ref()
                                .map(|o| o.svg.clone())
                                .unwrap_or_default();
                            self.finish_auto_copy(ui, trigger_sequence, &svg);
                        }
                    }
                }
                BgEvent::UpdateChecked { result } => {
                    self.checking_update = false;
                    match result {
                        Ok(crate::updater::UpdateCheckResult::UpToDate { current }) => {
                            let msg = format!("已是最新版本（v{current}）");
                            self.update_status = Some(msg.clone());
                            self.update_url = None;
                            self.status = msg;
                        }
                        Ok(crate::updater::UpdateCheckResult::Available {
                            current,
                            latest,
                            url,
                        }) => {
                            let msg = format!("发现新版本 {latest}（当前 v{current}）");
                            self.update_status = Some(msg.clone());
                            self.update_url = Some(url);
                            self.status = msg;
                            ui.toast(format!("发现新版本 {latest}")).success();
                        }
                        Err(err) => {
                            let msg = format!("检查更新失败：{err}");
                            self.update_status = Some(msg.clone());
                            self.update_url = None;
                            self.status = msg;
                        }
                    }
                }
            }
        }
    }

    fn spawn_render(
        &self,
        rev: u64,
        drawing: Arc<Drawing>,
        options: ConvertOptions,
        ui: &mut Ui<'_>,
    ) {
        let tx = self.tx.clone();
        let waker: cpui::Waker = ui.waker();
        std::thread::spawn(move || {
            let started = Instant::now();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let output = render_svg(drawing.as_ref(), &options);
                let preview = rasterize_svg_rgba(&output.svg, PREVIEW_MAX_SIDE);
                (output, preview)
            }));
            let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            let (output, preview) = match outcome {
                Ok(pair) => pair,
                Err(_) => (
                    SvgOutput::default(),
                    Err("后台渲染发生异常，已中止本次预览".into()),
                ),
            };
            let _ = tx.send(BgEvent::RenderDone {
                rev,
                output,
                preview,
                elapsed_ms,
            });
            waker.wake();
        });
    }

    /// 按当前选项重新生成 SVG 并栅格化预览（后台线程完成，带版本号丢弃过期结果）。
    fn schedule_render(&mut self, ui: &mut Ui<'_>, delay_ms: u64) {
        let Some(doc) = self.doc.clone() else {
            return;
        };
        self.render_rev += 1;
        let rev = self.render_rev;
        self.rendering = true;
        let drawing = doc.drawing.clone();
        let options = self.options.clone();
        if delay_ms == 0 {
            self.pending_render = None;
            self.spawn_render(rev, drawing, options, ui);
        } else {
            let delay = Duration::from_millis(delay_ms);
            self.pending_render = Some(PendingRender {
                rev,
                due: Instant::now() + delay,
                drawing,
                options,
            });
            ui.request_repaint_after(delay);
        }
    }

    fn on_options_changed(&mut self, ui: &mut Ui<'_>) {
        self.schedule_render(ui, RENDER_DEBOUNCE_MS);
        self.mark_settings_dirty(ui);
    }

    /// 把自动转换得到的 SVG 写回剪贴板。
    ///
    /// 写回前再次检查剪贴板序列号：只有仍是我们触发转换时读到的那份 CAD 内容才写入，
    /// 否则放弃写回，避免覆盖用户随后复制的新内容。
    fn finish_auto_copy(&mut self, ui: &mut Ui<'_>, trigger_sequence: u32, svg: &str) {
        // 转换期间用户可能已关闭自动转换：不再改写剪贴板。
        if !self.auto_convert {
            self.status = "已关闭自动转换，未改写剪贴板".into();
            return;
        }
        if svg.trim().is_empty() {
            self.record_failed_sequence(trigger_sequence);
            self.status = "自动转换失败：生成的 SVG 为空，剪贴板保持原内容".into();
            ui.toast("自动转换失败：生成的 SVG 为空").danger();
            return;
        }
        let current = clipboard::sequence_number();
        if current != trigger_sequence || self.own_sequence == Some(current) {
            self.status = "剪贴板已变化，已放弃自动写回（避免覆盖新的复制内容）".into();
            return;
        }
        match clipboard::copy_svg(svg) {
            Ok(()) => {
                let new_sequence = clipboard::sequence_number();
                self.last_sequence = new_sequence;
                self.own_sequence = Some(new_sequence);
                self.status = "已自动转换并写入剪贴板，可直接在 Word 或 OnlyOffice 中粘贴".into();
                ui.toast("已自动转换并写入剪贴板，可在 Word 或 OnlyOffice 中直接粘贴")
                    .success();
            }
            Err(message) => {
                self.record_failed_sequence(trigger_sequence);
                self.status = format!("自动转换写回剪贴板失败：{message}（剪贴板保持原内容）");
                ui.toast(format!("自动转换写回剪贴板失败：{message}"))
                    .danger();
            }
        }
    }

    fn tick_pending_render(&mut self, ui: &mut Ui<'_>) {
        let Some((rev, due, expired)) = self
            .pending_render
            .as_ref()
            .map(|p| (p.rev, p.due, p.rev != self.render_rev))
        else {
            return;
        };
        if expired {
            self.pending_render = None;
            return;
        }
        let now = Instant::now();
        if now >= due {
            if let Some(p) = self.pending_render.take() {
                self.spawn_render(rev, p.drawing, p.options, ui);
            }
        } else {
            ui.request_repaint_after(due - now);
        }
    }

    fn install_doc(&mut self, ui: &mut Ui<'_>, doc: ParsedDoc, status: String) {
        self.doc = Some(Arc::new(doc));
        self.output = None;
        self.preview = None;
        self.preview_error = None;
        self.render_elapsed_ms = None;
        self.state = ViewState::Loading {
            label: "正在生成预览…".into(),
        };
        self.status = status;
        self.rendering = false;
        self.pending_render = None;
        self.schedule_render(ui, 0);
    }

    fn clear_doc(&mut self) {
        self.pending_auto_copy = None;
        self.doc = None;
        self.output = None;
        self.preview = None;
        self.preview_error = None;
        self.render_elapsed_ms = None;
        self.rendering = false;
        self.pending_render = None;
        // 让仍在后台运行的旧渲染结果失效。
        self.render_rev += 1;
    }

    fn clear_doc_keep_rev(&mut self) {
        self.pending_auto_copy = None;
        self.doc = None;
        self.output = None;
        self.preview = None;
        self.preview_error = None;
        self.render_elapsed_ms = None;
        self.rendering = false;
        self.pending_render = None;
    }

    // -----------------------------------------------------------------------
    // 剪贴板与文件
    // -----------------------------------------------------------------------

    fn begin_clipboard_load(&mut self, ui: &mut Ui<'_>, trigger_sequence: Option<u32>) {
        self.load_rev += 1;
        let rev = self.load_rev;
        self.render_rev += 1;
        self.pending_render = None;
        self.rendering = false;
        self.loading_clipboard = true;
        // 新的剪贴板读取会让之前尚未写回的自动转换失效。
        self.pending_auto_copy = None;
        let from_watch = trigger_sequence.is_some();
        self.state = ViewState::Loading {
            label: "正在读取剪贴板…".into(),
        };
        self.status = if from_watch {
            "检测到剪贴板变化，正在读取…".into()
        } else {
            "正在读取剪贴板…".into()
        };
        let tx = self.tx.clone();
        let waker: cpui::Waker = ui.waker();
        std::thread::spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let snapshot = clipboard::read_clipboard();
                let sequence = snapshot.sequence;
                if let Some(expected) = trigger_sequence
                    && sequence != expected
                {
                    return (
                        sequence,
                        LoadOutcome::Busy("剪贴板在读取期间已变化，将等待下次变化重试".into()),
                    );
                }
                let outcome = crate::model::outcome_from_snapshot(snapshot);
                (sequence, outcome)
            }));
            let (sequence, outcome) = match res {
                Ok(pair) => pair,
                Err(_) => (
                    trigger_sequence.unwrap_or(0),
                    LoadOutcome::Error("读取剪贴板时发生异常".into()),
                ),
            };
            let _ = tx.send(BgEvent::ClipboardLoaded {
                rev,
                outcome,
                sequence,
                from_watch,
            });
            waker.wake();
        });
    }

    fn apply_clipboard_outcome(
        &mut self,
        ui: &mut Ui<'_>,
        outcome: LoadOutcome,
        sequence: u32,
        from_watch: bool,
    ) {
        match outcome {
            LoadOutcome::Doc(doc) => {
                let summary = format!(
                    "已从剪贴板读取 {}（{}）",
                    doc.drawing.source.label(),
                    format_bytes(doc.byte_len)
                );
                let decision = auto_convert_decision(
                    self.auto_convert,
                    from_watch,
                    true,
                    sequence,
                    self.own_sequence,
                    &self.failed_sequences,
                );
                self.install_doc(ui, doc, summary);
                self.last_sequence = sequence;
                if decision == AutoConvertDecision::Trigger {
                    // 预览渲染完成后在同一后台任务的结果里拿到 SVG，再回到界面线程写回剪贴板。
                    self.pending_auto_copy = Some(sequence);
                    self.status = "检测到 CAD 剪贴板内容，正在自动转换并写回剪贴板…".into();
                }
            }
            LoadOutcome::Empty { formats } => {
                self.clear_doc_keep_rev();
                self.state = ViewState::Empty {
                    hint: None,
                    formats,
                };
                self.status = "剪贴板里没有可转换的图形".into();
                self.last_sequence = sequence;
            }
            LoadOutcome::NotCad { formats } => {
                // 只有普通位图：不生成 SVG、不改动位图，也尽量保留当前文档。
                self.status = "剪贴板中未找到 CAD 矢量图（EMF/WMF），已忽略普通图片".into();
                if self.doc.is_some() && self.output.is_some() {
                    self.state = ViewState::Ready;
                } else {
                    self.clear_doc_keep_rev();
                    self.state = ViewState::Empty {
                        hint: Some("剪贴板里是普通图片，不是 CAD 矢量图；本软件只处理 EMF / WMF 图元文件。".into()),
                        formats,
                    };
                }
                self.last_sequence = sequence;
            }
            LoadOutcome::OwnSvg => {
                if self.doc.is_some() && self.output.is_some() {
                    self.state = ViewState::Ready;
                    self.status = "剪贴板里是已复制的 SVG，可在 Word 或 OnlyOffice 中粘贴".into();
                } else {
                    self.clear_doc_keep_rev();
                    self.state = ViewState::Empty {
                        hint: Some("剪贴板里是 SVG 数据，可在 Word 或 OnlyOffice 中按 Ctrl+V 粘贴为矢量图。".into()),
                        formats: Vec::new(),
                    };
                    self.status = "剪贴板里是 SVG 数据".into();
                }
                self.last_sequence = sequence;
            }
            LoadOutcome::Busy(message) => {
                if from_watch {
                    // 监听触发时剪贴板被占用：保持原状，下一个周期自动重试。
                    self.status = "剪贴板暂时被占用，稍后自动重试…".into();
                    self.state = if self.doc.is_some() && self.output.is_some() {
                        ViewState::Ready
                    } else {
                        ViewState::Loading {
                            label: "正在重试读取剪贴板…".into(),
                        }
                    };
                } else if self.doc.is_some() && self.output.is_some() {
                    self.state = ViewState::Ready;
                    self.status = format!("读取剪贴板失败：{message}");
                } else {
                    self.clear_doc_keep_rev();
                    self.state = ViewState::Error {
                        title: "无法读取剪贴板".into(),
                        message: message.clone(),
                        retry_clipboard: true,
                    };
                    self.status = format!("读取剪贴板失败：{message}");
                }
            }
            LoadOutcome::Error(message) => {
                if from_watch {
                    // 该序列号内容转换失败：记录下来，不再对同一序列号反复自动重试。
                    self.record_failed_sequence(sequence);
                }
                self.clear_doc_keep_rev();
                self.state = ViewState::Error {
                    title: "无法转换剪贴板内容".into(),
                    message: message.clone(),
                    retry_clipboard: true,
                };
                self.status = format!("转换失败：{message}");
                self.last_sequence = sequence;
            }
        }
    }

    fn begin_open_file(&mut self, ui: &mut Ui<'_>, path: PathBuf) {
        if let Some(dir) = path.parent() {
            self.last_dir = Some(dir.to_path_buf());
        }
        self.load_rev += 1;
        let rev = self.load_rev;
        self.render_rev += 1;
        self.pending_render = None;
        self.rendering = false;
        self.loading_clipboard = false;
        // 打开文件不触发也不影响自动写回剪贴板。
        self.pending_auto_copy = None;
        let display_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        self.state = ViewState::Loading {
            label: format!("正在打开 {display_name}…"),
        };
        self.status = format!("正在打开 {display_name}…");
        let tx = self.tx.clone();
        let waker: cpui::Waker = ui.waker();
        let open_path = path;
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let meta =
                    std::fs::metadata(&open_path).map_err(|e| format!("无法读取文件信息：{e}"))?;
                if meta.len() > crate::model::MAX_INPUT_FILE_BYTES {
                    return Err(format!(
                        "文件过大（超过 {} MB 上限）",
                        crate::model::MAX_INPUT_FILE_BYTES / (1024 * 1024)
                    ));
                }
                let bytes = std::fs::read(&open_path).map_err(|e| format!("读取文件失败：{e}"))?;
                crate::model::parse_file_bytes(&open_path, &bytes)
            }))
            .unwrap_or_else(|_| Err("解析文件时发生内部异常".into()));
            let _ = tx.send(BgEvent::FileLoaded {
                rev,
                name: display_name,
                result,
            });
            waker.wake();
        });
    }

    fn open_file_dialog(&mut self, ui: &mut Ui<'_>) {
        let mut dialog = FileDialog::open_file()
            .title("打开图形文件")
            .filter("图元文件", &["emf", "wmf"])
            .filter("位图", &["png", "bmp", "dib"])
            .filter("所有文件", &["*"]);
        if let Some(dir) = &self.last_dir {
            dialog = dialog.directory(dir.clone());
        }
        ui.show_file_dialog("open-file", dialog);
    }

    fn save_svg_dialog(&mut self, ui: &mut Ui<'_>) {
        let Some(doc) = self.doc.clone() else {
            return;
        };
        if self.output.is_none() {
            return;
        }
        let mut dialog = FileDialog::save_file()
            .title("保存为 SVG")
            .filter("SVG 矢量图", &["svg"])
            .file_name(format!("{}.svg", doc.suggested_name));
        if let Some(dir) = &self.last_dir {
            dialog = dialog.directory(dir.clone());
        }
        ui.show_file_dialog("save-svg", dialog);
    }

    /// 处理上一帧打开的文件对话框结果（CPUI 的文件对话框是非阻塞的）。
    fn handle_file_dialogs(&mut self, ui: &mut Ui<'_>) {
        let mut open_path: Option<PathBuf> = None;
        let mut open_unavailable = false;
        if let Some(outcome) = ui.file_dialog_outcome("open-file") {
            match outcome {
                FileDialogOutcome::Chosen(paths) => open_path = paths.first().cloned(),
                FileDialogOutcome::Unavailable => open_unavailable = true,
                _ => {}
            }
        }
        let mut save_path: Option<PathBuf> = None;
        let mut save_unavailable = false;
        if let Some(outcome) = ui.file_dialog_outcome("save-svg") {
            match outcome {
                FileDialogOutcome::Chosen(paths) => save_path = paths.first().cloned(),
                FileDialogOutcome::Unavailable => save_unavailable = true,
                _ => {}
            }
        }
        if open_unavailable {
            self.status = "系统文件对话框不可用".into();
            ui.toast("系统文件对话框不可用").danger();
        }
        if save_unavailable {
            self.status = "系统文件对话框不可用".into();
            ui.toast("系统文件对话框不可用").danger();
        }
        if let Some(path) = open_path {
            self.begin_open_file(ui, path);
        }
        if let Some(path) = save_path {
            self.write_svg(ui, path);
        }
    }

    fn write_svg(&mut self, ui: &mut Ui<'_>, mut path: PathBuf) {
        let Some(output) = self.output.clone() else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension("svg");
        }
        if let Some(dir) = path.parent() {
            self.last_dir = Some(dir.to_path_buf());
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        match std::fs::write(&path, output.svg.as_bytes()) {
            Ok(()) => {
                self.status = format!("已保存到 {}", path.display());
                ui.toast(format!("已保存 {name}")).success();
            }
            Err(err) => {
                self.status = format!("保存失败：{err}");
                ui.toast(format!("保存 {name} 失败：{err}")).danger();
            }
        }
    }

    fn copy_svg(&mut self, ui: &mut Ui<'_>) {
        let Some(output) = self.output.clone() else {
            return;
        };
        // 手动复制优先，取消尚未完成的自动写回。
        self.pending_auto_copy = None;
        match clipboard::copy_svg(&output.svg) {
            Ok(()) => {
                let sequence = clipboard::sequence_number();
                self.last_sequence = sequence;
                self.own_sequence = Some(sequence);
                self.status = "已复制 SVG，可在 Word 或 OnlyOffice 中按 Ctrl+V 粘贴为矢量图".into();
                ui.toast("已复制 SVG，可在 Word 或 OnlyOffice 中粘贴为矢量图")
                    .success();
            }
            Err(message) => {
                self.status = format!("复制失败：{message}");
                ui.toast(format!("复制失败：{message}")).danger();
            }
        }
    }

    fn reset_options(&mut self, ui: &mut Ui<'_>) {
        self.options = ConvertOptions::default();
        self.selected_aci = 1;
        self.advanced_drag = None;
        self.on_options_changed(ui);
        // 恢复默认后立刻保存：之后再次打开也保持默认选项。
        self.save_settings_now();
    }

    fn handle_actions(&mut self, ui: &mut Ui<'_>) {
        let modal_open = self.advanced_draft.is_some();
        let has_output = self.output.is_some() && !modal_open;
        ui.set_action_enabled(Command::CopySvg, has_output);
        ui.set_action_enabled(Command::SaveSvg, has_output);
        ui.set_action_enabled(Command::ReadClipboard, !modal_open);
        ui.set_action_enabled(Command::OpenFile, !modal_open);
        if modal_open {
            // 高级弹窗打开时主界面不可交互，快捷键也不触发。
            return;
        }
        if ui.action(Command::ReadClipboard) {
            self.begin_clipboard_load(ui, None);
        }
        if ui.action(Command::OpenFile) {
            self.open_file_dialog(ui);
        }
        if ui.action(Command::SaveSvg) {
            self.save_svg_dialog(ui);
        }
        if ui.action(Command::CopySvg) {
            self.copy_svg(ui);
        }
    }

    fn startup(&mut self, ui: &mut Ui<'_>) {
        if self.started {
            return;
        }
        self.started = true;
        if let Some(path) = self.initial_path.take() {
            self.begin_open_file(ui, path);
        } else {
            self.begin_clipboard_load(ui, None);
        }
    }

    fn poll_clipboard_watch(&mut self, ui: &mut Ui<'_>) {
        // 开启自动转换时也必须监听剪贴板（即使用户关闭了仅预览的自动读取）。
        if !self.auto_read && !self.auto_convert {
            return;
        }
        ui.request_repaint_after(Duration::from_millis(WATCH_INTERVAL_MS));
        if !self.started || self.loading_clipboard {
            return;
        }
        let sequence = clipboard::sequence_number();
        if sequence == self.last_sequence {
            return;
        }
        if self.own_sequence == Some(sequence) {
            // 这是本程序刚写入的 SVG，保持当前预览不变。
            self.last_sequence = sequence;
            return;
        }
        self.begin_clipboard_load(ui, Some(sequence));
    }

    // -----------------------------------------------------------------------
    // 界面：顶部操作栏
    // -----------------------------------------------------------------------

    fn toolbar(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let has_output = self.output.is_some();
        let loading_first = self.rendering && !has_output;
        // 两档收紧：compact 隐藏副标题（沿用原行为），tight 进一步只留图标，
        // 保证 920×620（CPUI 逻辑宽度约 526）下工具栏不溢出。
        let compact = ui.window_size().0 < 1060.0;
        let tight = ui.window_size().0 < 620.0;
        let (read_label, open_label, save_label, copy_label, auto_read_label, auto_convert_label) =
            if tight {
                ("", "", "", "", "读取", "转换")
            } else if compact {
                ("读取", "打开…", "保存…", "复制", "自动读取", "自动转换")
            } else {
                (
                    "读取剪贴板",
                    "打开文件…",
                    "保存 SVG…",
                    "复制 SVG",
                    "自动读取剪贴板",
                    "自动转换剪贴板",
                )
            };
        let style = Style::row()
            .w_fill()
            .h(TOOLBAR_H)
            .px(if compact { 6 } else { 10 })
            .gap(if compact { 3 } else { 5 })
            .items_center()
            .bg(t.surface)
            .border(1, t.border);
        ui.container(style).children(|ui| {
            // 品牌标识：强调条 + 名称 + 副标题，建立视觉起点。
            ui.canvas(3.0, 20.0).pointer_events_none().paint(|p| {
                let (w, h) = p.size();
                p.rounded(Rect::new(0.0, 0.0, w, h), 1.5, ACCENT);
            });
            ui.text("betterSVG").font_semibold().text_size(16);
            if !compact {
                ui.text("CAD 剪贴板转 SVG").text_sm().muted();
            }
            ui.spacer();
            let read_btn = ui
                .button(read_label)
                .icon(IconName::Clipboard)
                .outline()
                .small()
                .tooltip("重新读取剪贴板中的图形（Ctrl+R）");
            if (if tight { read_btn.icon_only() } else { read_btn }).clicked() {
                self.begin_clipboard_load(ui, None);
            }
            let open_btn = ui
                .button(open_label)
                .icon(IconName::FolderOpen)
                .outline()
                .small()
                .tooltip("打开 EMF、WMF 或位图文件（Ctrl+O）");
            if (if tight { open_btn.icon_only() } else { open_btn }).clicked() {
                self.open_file_dialog(ui);
            }
            // 自动行为开关收进浅底分组，排列更整齐。
            ui.container(
                Style::row().gap(if compact { 4 } else { 8 }).px(if compact { 5 } else { 8 }).py(4).rounded(6).bg(t.muted),
            )
            .children(|ui| {
                let mut auto_read = self.auto_read;
                if ui
                    .switch(&mut auto_read, auto_read_label)
                    .tooltip("复制新的 CAD 图形后自动更新预览")
                    .changed()
                {
                    self.auto_read = auto_read;
                    self.save_settings_now();
                }
                let mut auto_convert = self.auto_convert;
                if ui
                    .switch(&mut auto_convert, auto_convert_label)
                    .tooltip("检测到新的 CAD 复制内容时自动转为 SVG 并写回剪贴板，随后可在 Word 或 OnlyOffice 中直接 Ctrl+V")
                    .changed()
                {
                    self.auto_convert = auto_convert;
                    if !auto_convert {
                        // 关闭开关时取消尚未写回的自动转换。
                        self.pending_auto_copy = None;
                    }
                    self.save_settings_now();
                    self.status = if auto_convert {
                        "已开启自动转换：在 CAD 中 Ctrl+C 后自动转为 SVG 并写回剪贴板，可在 Word / OnlyOffice 中直接粘贴".into()
                    } else {
                        "已关闭自动转换：自动读取只更新预览，不修改剪贴板".into()
                    };
                }
            });
            let save_btn = ui
                .button(save_label)
                .icon(IconName::Save)
                .outline()
                .small()
                .disabled(!has_output)
                .tooltip("保存为 SVG 文件（Ctrl+S）");
            if (if tight { save_btn.icon_only() } else { save_btn }).clicked() {
                self.save_svg_dialog(ui);
            }
            let copy_btn = ui
                .button(copy_label)
                .icon(IconName::Copy)
                .primary()
                .small()
                .disabled(!has_output)
                .loading(loading_first)
                .tooltip("复制 SVG 到剪贴板，可粘贴到 Word 或 OnlyOffice（Ctrl+C）");
            if (if tight { copy_btn.icon_only() } else { copy_btn }).clicked() {
                self.copy_svg(ui);
            }
            let help = ui
                .button("关于/帮助")
                .icon(IconName::Help)
                .ghost()
                .small()
                .tooltip("关于/帮助");
            if (if compact { help.icon_only() } else { help }).clicked() {
                ui.open_dialog("about");
            }
        });
    }

    // -----------------------------------------------------------------------
    // 界面：预览区
    // -----------------------------------------------------------------------

    fn preview_area(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let (win_w, win_h) = ui.window_size();
        // 左侧设置面板现在位于左边；有文档时右侧下方还要预留信息区高度。
        let settings_w = settings_width(win_w);
        let info_h = info_height(win_w, self.doc.is_some());
        let avail_w = (win_w - settings_w - 2.0 * PREVIEW_PAD - 8.0).max(64.0);
        let avail_h = (win_h - TOOLBAR_H - STATUS_H - info_h - 2.0 * PREVIEW_PAD - 8.0).max(64.0);
        let state = self.state.clone();
        let preview = self.preview.clone();
        let preview_error = self.preview_error.clone();
        // 浅色下用柔和蓝灰画布；深色下退回主题色，避免刺眼浅底。
        let canvas_bg = if t.is_dark() { t.muted } else { PREVIEW_BG };
        let style = Style::column()
            .w_fill()
            .h_fill()
            .center()
            .p(PREVIEW_PAD)
            .bg(canvas_bg);
        ui.container(style).children(|ui| match state {
            ViewState::Loading { label } => {
                ui.container(
                    Style::column()
                        .items_center()
                        .gap(12)
                        .p(20)
                        .rounded(10)
                        .bg(t.surface)
                        .border(1, CARD_BORDER),
                )
                .children(|ui| {
                    ui.spinner().size(28);
                    ui.text(label).text_sm().muted();
                });
            }
            ViewState::Empty { hint, formats } => {
                // 窄预览区（920 窗口下仅约 146 逻辑像素宽）改用紧凑空状态，避免文案与按钮被裁切。
                let narrow = avail_w < 220.0;
                let mut description = if narrow {
                    "在 CAD 中复制图形，或打开 EMF / WMF 文件。".to_string()
                } else {
                    hint.unwrap_or_else(|| "在 CAD 中复制图形（Ctrl+C），或打开已有的 EMF / WMF 文件；也可以直接打开位图。".into())
                };
                if !formats.is_empty() && !narrow {
                    description.push_str(&format!(" 检测到剪贴板格式：{}", summarize_formats(&formats)));
                }
                let icon_side = if narrow { 40.0 } else { 64.0 };
                ui.column().items_center().gap(if narrow { 6 } else { 14 }).children(|ui| {
                    // 图标底衬：浅色圆角块 + 内置图标，层次优于单色图标。
                    ui.canvas(icon_side, icon_side).pointer_events_none().paint(move |p| {
                        let (w, h) = p.size();
                        p.rounded(Rect::new(0.0, 0.0, w, h), 16.0, ACCENT_TINT);
                        let side = icon_side * 0.5;
                        p.icon(
                            IconName::Clipboard,
                            Rect::new((w - side) / 2.0, (h - side) / 2.0, side, side),
                            ACCENT,
                        );
                    });
                    ui.text(if narrow { "剪贴板里没有可转换的图形" } else { "剪贴板里还没有可转换的图形" })
                        .text_size(if narrow { 12.0 } else { 17.0 })
                        .font_semibold();
                    ui.container(Style::column().w_fill().max_w(if narrow { avail_w } else { 460.0 }))
                        .children(|ui| {
                            ui.text(description)
                                .text_size(if narrow { 10.0 } else { 13.0 })
                                .muted()
                                .w_fill()
                                .text_align(Align::Center);
                        });
                    if narrow {
                        // 窄区按钮上下堆叠，标题不再并排溢出。
                        ui.column().gap(6).items_center().children(|ui| {
                            if ui.button("读取剪贴板").primary().icon(IconName::Clipboard).small().clicked() {
                                self.begin_clipboard_load(ui, None);
                            }
                            if ui.button("打开文件…").outline().icon(IconName::FolderOpen).small().clicked() {
                                self.open_file_dialog(ui);
                            }
                        });
                    } else {
                        ui.row().gap(10).children(|ui| {
                            if ui.button("读取剪贴板").primary().icon(IconName::Clipboard).clicked() {
                                self.begin_clipboard_load(ui, None);
                            }
                            if ui.button("打开文件…").outline().icon(IconName::FolderOpen).clicked() {
                                self.open_file_dialog(ui);
                            }
                        });
                    }
                });
            }
            ViewState::Error {
                title,
                message,
                retry_clipboard,
            } => {
                let width = avail_w.min(560.0);
                ui.container(Style::column().w(width).gap(12)).children(|ui| {
                    ui.alert(message).title(title).danger();
                    ui.row().gap(8).children(|ui| {
                        if retry_clipboard
                            && ui.button("重试").icon(IconName::Refresh).clicked()
                        {
                            self.begin_clipboard_load(ui, None);
                        }
                        if ui.button("打开文件…").icon(IconName::FolderOpen).clicked() {
                            self.open_file_dialog(ui);
                        }
                    });
                });
            }
            ViewState::Ready => {
                if let Some(bitmap) = preview {
                    let (pw, ph) = bitmap.size();
                    let (pw_f, ph_f) = (pw.max(1) as f32, ph.max(1) as f32);
                    let scale = (avail_w / pw_f).min(avail_h / ph_f).max(0.01);
                    let disp_w = (pw_f * scale).max(1.0);
                    let disp_h = (ph_f * scale).max(1.0);
                    let paper = Style::column()
                        .bg(Color::hex(0xffffff))
                        .border(1, CARD_BORDER)
                        .rounded(6)
                        .p(2)
                        .shadow(12, 3, t.shadow);
                    ui.container(paper).children(|ui| {
                        ui.image(&bitmap).size(disp_w, disp_h);
                    });
                } else if let Some(err) = preview_error {
                    let width = avail_w.min(560.0);
                    ui.container(Style::column().w(width).gap(8)).children(|ui| {
                        ui.alert(err).title("无法生成预览（仍可复制或保存 SVG）").warning();
                    });
                } else {
                    ui.container(
                        Style::column()
                            .items_center()
                            .gap(12)
                            .p(20)
                            .rounded(10)
                            .bg(t.surface)
                            .border(1, CARD_BORDER),
                    )
                    .children(|ui| {
                        ui.spinner().size(28);
                        ui.text("正在生成预览…").text_sm().muted();
                    });
                }
            }
        });
    }

    // -----------------------------------------------------------------------
    // 界面：左侧常规设置面板（单栏）/ 右侧下方信息区
    // -----------------------------------------------------------------------

    /// 左侧设置面板：单栏布局，只放常规选项；宽度随窗口自适应，其余选项收入高级弹窗。
    /// 空/加载/错误状态下依然完整显示，方便读取前调整默认选项。
    fn settings_panel(&mut self, ui: &mut Ui<'_>, settings_w: f32, mid_h: f32) {
        let t = ui.theme();
        let container = Style::column()
            .w(settings_w)
            .h(mid_h)
            .bg(t.background)
            .border(1, t.border);
        // 浅色下用极浅卡片底，深色下由主题色派生，保持一致的卡片层次。
        let card_fill = if t.is_dark() {
            t.surface.mix(t.muted, 0.4)
        } else {
            CARD_BG
        };
        ui.container(container).children(|ui| {
            // 固定标题栏：滚动常规选项时标题始终可见。
            ui.container(Style::row().w_fill().px(10).py(7).gap(6).items_center())
                .children(|ui| {
                    ui.canvas(3.0, 13.0).pointer_events_none().paint(|p| {
                        let (w, h) = p.size();
                        p.rounded(Rect::new(0.0, 0.0, w, h), 1.5, ACCENT);
                    });
                    ui.text("常规选项").text_size(13.0).font_semibold();
                    ui.spacer();
                    ui.text("自动保存默认值").text_size(11.0).muted();
                });
            ui.separator();
            ui.scroll()
                .w_fill()
                .h_fill()
                .scrollbar(Scrollbar::Auto)
                .children(|ui| {
                    ui.column().w_fill().p(8).gap(8).children(|ui| {
                        let this = &mut *self;
                        // 单栏卡片：常规 / 线和文本 / 填充颜色 / 旋转。
                        section_card(ui, card_fill, this, BetterSvgApp::general_section);
                        section_card(ui, card_fill, this, BetterSvgApp::lines_section);
                        section_card(ui, card_fill, this, BetterSvgApp::fill_section);
                        section_card(ui, card_fill, this, BetterSvgApp::rotation_section);
                    });
                });
            ui.separator();
            // 高级选项唯一入口：固定在常规选项下方，滚动时也始终可见。
            ui.container(Style::column().w_fill().p(8).gap(4))
                .children(|ui| {
                    if ui
                        .button("高级选项…")
                        .icon(IconName::Settings)
                        .outline()
                        .w_fill()
                        .tooltip("页边距、线宽数值、图像尺寸、ACI 颜色 / 线宽映射与恢复默认")
                        .clicked()
                    {
                        self.open_advanced_dialog(ui);
                    }
                    ui.text("线宽数值、图像尺寸、ACI 颜色映射与恢复默认")
                        .text_size(10.0)
                        .muted();
                });
        });
    }

    /// 右侧下方信息区：来源与输出结果两张卡片，内容各自可滚动。
    /// 右侧够宽时并排，窄时上下堆叠；无文档时由 `ui()` 跳过，预览区空状态照常显示。
    fn info_area(&mut self, ui: &mut Ui<'_>, info_h: f32, stacked: bool) {
        let t = ui.theme();
        let doc = self.doc.clone();
        // 浅色下用极浅卡片底，深色下由主题色派生，保持一致的卡片层次。
        let card_fill = if t.is_dark() {
            t.surface.mix(t.muted, 0.4)
        } else {
            CARD_BG
        };
        let container_style = if stacked {
            Style::column()
        } else {
            Style::row()
        }
        .w_fill()
        .h(info_h)
        .gap(8)
        .px(8)
        .py(6)
        .bg(t.surface)
        .border(1, t.border);
        ui.container(container_style).children(|ui| {
            let Some(doc) = doc else {
                return;
            };
            // 并排时两张卡片各占一半宽度；堆叠时各占一半高度。
            let (cw, ch) = if stacked {
                (Sizing::FILL, Sizing::FILL)
            } else {
                (Sizing::Percent(0.5), Sizing::FILL)
            };
            // 来源卡片。
            ui.container(
                Style::column()
                    .w(cw)
                    .h(ch)
                    .p(8)
                    .gap(4)
                    .rounded(8)
                    .bg(card_fill)
                    .border(1, CARD_BORDER),
            )
            .children(|ui| {
                // 信息卡片不预留滚动条槽位：窄卡片里把宽度尽量让给取值文字。
                ui.scroll()
                    .w_fill()
                    .h_fill()
                    .scrollbar(Scrollbar::Never)
                    .children(|ui| {
                        self.source_section(ui, &doc);
                    });
            });
            // 输出结果卡片：渲染尚未完成时显示简短占位。
            ui.container(
                Style::column()
                    .w(cw)
                    .h(ch)
                    .p(8)
                    .gap(4)
                    .rounded(8)
                    .bg(card_fill)
                    .border(1, CARD_BORDER),
            )
            .children(|ui| {
                // 信息卡片不预留滚动条槽位：窄卡片里把宽度尽量让给取值文字。
                ui.scroll()
                    .w_fill()
                    .h_fill()
                    .scrollbar(Scrollbar::Never)
                    .children(|ui| {
                        if self.output.is_some() {
                            self.output_section(ui, &doc);
                        } else {
                            ui.text("正在生成 SVG…").text_size(11.0).muted();
                        }
                    });
            });
        });
    }

    fn source_section(&self, ui: &mut Ui<'_>, doc: &ParsedDoc) {
        let drawing = &doc.drawing;
        section_header(
            ui,
            Some(IconName::FileInfo),
            "来源",
            Some("当前图形的基础信息"),
        );
        let kind_text = match drawing.source {
            SourceKind::Emf => "EMF 矢量图",
            SourceKind::Wmf => "WMF 矢量图",
            SourceKind::Raster => "位图(PNG)",
        };
        info_row(ui, "类型", kind_text);
        info_row(
            ui,
            if doc.from_file { "文件" } else { "来源" },
            doc.origin.clone(),
        );
        info_row(ui, "原始大小", format_bytes(doc.byte_len));
        info_row(
            ui,
            "页面尺寸",
            format!(
                "{:.2} × {:.2} mm",
                drawing.page_width_mm, drawing.page_height_mm
            ),
        );
        match drawing.source {
            SourceKind::Raster => {
                let pixels = embedded_png_dims(drawing)
                    .map(|(w, h)| format!("{w} × {h} 像素"))
                    .unwrap_or_else(|| "未知".into());
                info_row(ui, "位图", pixels);
            }
            _ => {
                info_row(ui, "图形", format!("{} 个矢量图形", drawing.stats.shapes));
                if drawing.stats.texts > 0 {
                    let text_value = if drawing.fallback_texts == 0 {
                        format!("{} 段(轮廓)", drawing.stats.texts)
                    } else {
                        format!(
                            "{} 段({} 轮廓/{} 文本)",
                            drawing.stats.texts,
                            drawing.stats.text_outlines,
                            drawing.fallback_texts
                        )
                    };
                    info_row(ui, "文字", text_value);
                }
                if drawing.stats.raster_images > 0 {
                    info_row(
                        ui,
                        "嵌入位图",
                        format!("{} 张", drawing.stats.raster_images),
                    );
                }
            }
        }
    }

    /// 左侧卡片：常规（仅保留清除背景色与按实体范围裁剪）。
    fn general_section(&mut self, ui: &mut Ui<'_>) {
        section_title(ui, "常规");
        let mut clear_background = self.options.background == BackgroundMode::Transparent;
        if ui
            .checkbox(&mut clear_background, "清除 AutoCAD 背景色")
            .changed()
        {
            let mode = if clear_background {
                BackgroundMode::Transparent
            } else {
                BackgroundMode::White
            };
            if self.options.background != mode {
                self.options.background = mode;
                self.on_options_changed(ui);
            }
        }
        let mut trim = self.options.trim;
        if ui.checkbox(&mut trim, "按实体范围裁剪图像").changed() {
            if self.options.trim != trim {
                self.options.trim = trim;
                self.on_options_changed(ui);
            }
        }
    }

    /// 左侧卡片：线和文本（颜色三选 + 线宽两项；数值与高级模式在高级弹窗中）。
    fn lines_section(&mut self, ui: &mut Ui<'_>) {
        section_title(ui, "线和文本");
        let mut color_index = match self.options.color_mode {
            ColorMode::Monochrome => 0,
            ColorMode::WhiteToBlack => 1,
            ColorMode::Preserve => 2,
        };
        let color_changed = ui
            .radio_group(&mut color_index)
            .aria_label("颜色模式")
            .children(|group| {
                group.item(0, "全部修改为黑色");
                group.item(1, "把白线改为黑色");
                group.item(2, "保持原色");
            });
        if color_changed {
            let mode = match color_index {
                0 => ColorMode::Monochrome,
                1 => ColorMode::WhiteToBlack,
                _ => ColorMode::Preserve,
            };
            if self.options.color_mode != mode {
                self.options.color_mode = mode;
                // 核心的 white_line_to_black 与颜色模式联动，保持旧配置兼容与转换行为一致。
                self.options.white_line_to_black = mode == ColorMode::WhiteToBlack;
                self.on_options_changed(ui);
            }
        }
        // 线宽仅保留两项常规模式：线宽不变(细线) / 倍率(原版)。
        // 若当前为固定线宽或高级(ACI 映射)，用越界索引让两项均不选中，并显示提示引导去高级选项。
        let advanced_width = matches!(
            self.options.line_width_mode,
            LineWidthMode::FixedInch | LineWidthMode::Advanced
        );
        let mut line_width_index = match self.options.line_width_mode {
            LineWidthMode::KeepThin => 0,
            LineWidthMode::Multiplier => 1,
            LineWidthMode::FixedInch | LineWidthMode::Advanced => 2,
        };
        let lw_changed = ui
            .radio_group(&mut line_width_index)
            .aria_label("线宽模式")
            .children(|group| {
                group.item(0, "线宽不变(细线)");
                group.item(1, "倍率(原版)");
            });
        if lw_changed {
            let mode = if line_width_index == 0 {
                LineWidthMode::KeepThin
            } else {
                LineWidthMode::Multiplier
            };
            if self.options.line_width_mode != mode {
                self.options.line_width_mode = mode;
                self.on_options_changed(ui);
            }
        }
        if advanced_width {
            let hint = match self.options.line_width_mode {
                LineWidthMode::FixedInch => "当前为固定线宽模式，请在「高级选项…」中调整。",
                _ => "当前为高级线宽（ACI 映射），请在「高级选项…」中调整。",
            };
            ui.text(hint).text_size(11.0).muted();
        }
        ui.text(color_mode_hint(self.options.color_mode))
            .text_size(11.0)
            .muted();
    }

    /// 左侧卡片：填充颜色（仅两项；高级 ACI 映射在高级弹窗中选择）。
    fn fill_section(&mut self, ui: &mut Ui<'_>) {
        section_title(ui, "填充颜色");
        let advanced_fill = self.options.fill_color_mode == FillColorMode::Advanced;
        let mut fill_index = match self.options.fill_color_mode {
            FillColorMode::AllBlack => 0,
            FillColorMode::Keep => 1,
            // 越界索引：高级模式不对应左侧两项，避免错误高亮某一项。
            FillColorMode::Advanced => 2,
        };
        let fill_changed = ui
            .radio_group(&mut fill_index)
            .aria_label("填充颜色")
            .children(|group| {
                group.item(0, "全部修改为黑色");
                group.item(1, "颜色不变");
            });
        if fill_changed {
            let mode = if fill_index == 0 {
                FillColorMode::AllBlack
            } else {
                FillColorMode::Keep
            };
            if self.options.fill_color_mode != mode {
                self.options.fill_color_mode = mode;
                self.on_options_changed(ui);
            }
        }
        if advanced_fill {
            ui.text("当前为高级填充颜色（ACI 映射），请在「高级选项…」中调整。")
                .text_size(11.0)
                .muted();
        }
    }

    /// 左侧卡片：旋转。
    fn rotation_section(&mut self, ui: &mut Ui<'_>) {
        section_title(ui, "旋转");
        let mut rotation = self.options.rotation_deg;
        if slider_row(
            ui,
            "旋转角度",
            &mut rotation,
            0.0..=360.0,
            1.0,
            format!("{}°", round2(self.options.rotation_deg)),
            false,
        ) {
            let v = round2(rotation);
            if (self.options.rotation_deg - v).abs() > 1e-9 {
                self.options.rotation_deg = v;
                self.on_options_changed(ui);
            }
        }
        let mut preset_rotation: Option<f64> = None;
        ui.row().w_fill().gap(6).children(|ui| {
            for (label, deg) in [("0°", 0.0), ("90°", 90.0), ("180°", 180.0), ("270°", 270.0)] {
                if ui.button(label).outline().small().clicked() {
                    preset_rotation = Some(deg);
                }
            }
        });
        if let Some(deg) = preset_rotation {
            if (self.options.rotation_deg - deg).abs() > 1e-9 {
                self.options.rotation_deg = deg;
                self.on_options_changed(ui);
            }
        }
    }

    /// 打开高级选项弹窗：先把当前选项复制为草稿，弹窗内的编辑只改草稿。
    fn open_advanced_dialog(&mut self, ui: &mut Ui<'_>) {
        if self.advanced_draft.is_some() {
            return;
        }
        let options = self.options.clone();
        let (percent_value, target_width_inch, target_height_inch, ratio_units) =
            scratch_from_options(&options);
        self.advanced_draft = Some(AdvancedDraft {
            options,
            percent_value,
            target_width_inch,
            target_height_inch,
            ratio_units,
            selected_aci: self.selected_aci.clamp(1, ACI_MAX),
            help_open: false,
            scroll_to_selected: false,
            reset_pending: false,
        });
        let (win_w, win_h) = ui.window_size();
        let (panel_w, panel_h) = advanced_panel_size(win_w, win_h);
        // 首次打开居中显示；之后保留用户拖动的位置。
        if self.advanced_pos == (0.0, 0.0) {
            self.advanced_pos = (
                ((win_w - panel_w) / 2.0).max(0.0),
                ((win_h - panel_h) / 2.0).max(0.0),
            );
        }
        self.advanced_drag = None;
    }

    /// 把草稿中的全部选项恢复默认（只改草稿；由「确定」统一写回）。
    fn reset_advanced_draft(draft: &mut AdvancedDraft) {
        draft.options = ConvertOptions::default();
        let (percent_value, target_width_inch, target_height_inch, ratio_units) =
            scratch_from_options(&draft.options);
        draft.percent_value = percent_value;
        draft.target_width_inch = target_width_inch;
        draft.target_height_inch = target_height_inch;
        draft.ratio_units = ratio_units;
        draft.selected_aci = 1;
        draft.scroll_to_selected = true;
        draft.reset_pending = true;
    }

    /// 高级选项模态浮层：全窗口半透明遮罩 + 可拖动卡片，位置存于 App 状态并限制在窗口内。
    fn advanced_dialog(&mut self, ui: &mut Ui<'_>) {
        if self.advanced_draft.is_none() {
            self.advanced_drag = None;
            return;
        }
        let (win_w, win_h) = ui.window_size();
        let (panel_w, panel_h) = advanced_panel_size(win_w, win_h);
        // 窗口变化时把卡片位置夹回窗口内。
        let max_x = (win_w - panel_w).max(0.0);
        let max_y = (win_h - panel_h).max(0.0);
        self.advanced_pos.0 = self.advanced_pos.0.clamp(0.0, max_x);
        self.advanced_pos.1 = self.advanced_pos.1.clamp(0.0, max_y);

        // 标题栏拖动：按下时记录指针相对卡片左上角的偏移，按住移动期间更新位置。
        let (pressed, down, pointer) = {
            let input = ui.input();
            (input.pressed, input.down, input.pointer)
        };
        if pressed {
            if let Some((px, py)) = pointer {
                let in_title = px >= self.advanced_pos.0
                    && px < self.advanced_pos.0 + panel_w
                    && py >= self.advanced_pos.1
                    && py < self.advanced_pos.1 + ADVANCED_TITLE_H;
                // 右上角留给关闭按钮，不在按钮上启动拖动。
                let in_close = px >= self.advanced_pos.0 + panel_w - 40.0
                    && py < self.advanced_pos.1 + ADVANCED_TITLE_H;
                if in_title && !in_close {
                    self.advanced_drag = Some((px - self.advanced_pos.0, py - self.advanced_pos.1));
                }
            }
        }
        if !down {
            self.advanced_drag = None;
        }
        if down {
            if let (Some((grab_x, grab_y)), Some((px, py))) = (self.advanced_drag, pointer) {
                self.advanced_pos.0 = (px - grab_x).clamp(0.0, max_x);
                self.advanced_pos.1 = (py - grab_y).clamp(0.0, max_y);
            }
        }
        let pos = self.advanced_pos;

        let t = ui.theme();
        // 标题栏上显示抓取光标，让“可拖动”更容易被发现。
        if self.advanced_drag.is_some() {
            ui.set_cursor(CursorIcon::Grabbing);
        } else if let Some((px, py)) = pointer {
            let in_title =
                px >= pos.0 && px < pos.0 + panel_w && py >= pos.1 && py < pos.1 + ADVANCED_TITLE_H;
            let in_close = px >= pos.0 + panel_w - 40.0 && py < pos.1 + ADVANCED_TITLE_H;
            if in_title && !in_close {
                ui.set_cursor(CursorIcon::Grab);
            }
        }

        // 全窗口遮罩：点击遮罩等同「取消」。
        let ((), scrim_response) = ui
            .overlay(Place::Fill)
            .style(Style::default().bg(t.scrim))
            .children_with_response(|_| {});
        let scrim_clicked = scrim_response.clicked();

        let mut close_clicked = false;
        let mut help_clicked = false;
        let mut reset_clicked = false;
        let mut cancel_clicked = false;
        let mut ok_clicked = false;

        let card_style = Style::column()
            .w(panel_w)
            .h(panel_h)
            .gap(0)
            .rounded(10)
            .bg(t.surface)
            .border(1, t.border)
            .shadow(40, 12, t.shadow)
            .overflow_hidden();
        ui.overlay(Place::At(pos.0, pos.1))
            .style(card_style)
            .children(|ui| {
                // 标题栏：整条区域可按住拖动，右侧是关闭按钮。
                ui.container(
                    Style::row()
                        .w_fill()
                        .h(ADVANCED_TITLE_H)
                        .px(14)
                        .gap(8)
                        .items_center(),
                )
                .children(|ui| {
                    ui.canvas(3.0, 16.0).pointer_events_none().paint(|p| {
                        let (w, h) = p.size();
                        p.rounded(Rect::new(0.0, 0.0, w, h), 1.5, ACCENT);
                    });
                    ui.text("高级选项").text_size(14.0).font_semibold();
                    ui.spacer();
                    close_clicked = ui
                        .button("")
                        .icon(IconName::Close)
                        .ghost()
                        .small()
                        .icon_only()
                        .tooltip("关闭（等同取消）")
                        .clicked();
                });
                ui.separator();
                // 内容区：常规项、ACI 表与选中行编辑都在滚动容器内。
                ui.scroll()
                    .w_fill()
                    .h_fill()
                    .p(14)
                    .gap(10)
                    .scrollbar(Scrollbar::Auto)
                    .children(|ui| {
                        if let Some(draft) = self.advanced_draft.as_mut() {
                            Self::advanced_dialog_content(ui, draft);
                        }
                    });
                ui.separator();
                // 底部动作按钮固定在卡片底部。
                ui.container(
                    Style::row()
                        .w_fill()
                        .px(14)
                        .py(10)
                        .gap(6)
                        .items_center()
                        .justify_between(),
                )
                .children(|ui| {
                    help_clicked = ui.button("帮助").ghost().small().clicked();
                    ui.row().gap(6).items_center().children(|ui| {
                        reset_clicked = ui
                            .button("恢复全部默认")
                            .ghost()
                            .small()
                            .tooltip("把所有选项恢复为默认值，点击「确定」后生效")
                            .clicked();
                        cancel_clicked = ui.button("取消").small().clicked();
                        ok_clicked = ui.button("确定").primary().clicked();
                    });
                });
            });

        if help_clicked {
            if let Some(draft) = self.advanced_draft.as_mut() {
                draft.help_open = !draft.help_open;
            }
        }

        let mut action = AdvancedAction::None;
        if ok_clicked {
            action = AdvancedAction::Ok;
        } else if cancel_clicked || close_clicked || scrim_clicked {
            action = AdvancedAction::Cancel;
        } else if reset_clicked {
            action = AdvancedAction::ResetAll;
        } else if ui.key_pressed(Key::Escape) {
            // 颜色选择器等内部弹出控件未占用 Esc 时关闭弹窗（等同取消）。
            action = AdvancedAction::Cancel;
        }
        match action {
            AdvancedAction::Ok => {
                if let Some(draft) = self.advanced_draft.take() {
                    // 点过「恢复全部默认」且未再改动：走现有全局重置逻辑（立即落盘）。
                    if draft.reset_pending && !options_differ_from_default(&draft.options) {
                        let selected = draft.selected_aci.clamp(1, ACI_MAX);
                        self.reset_options(ui);
                        self.selected_aci = selected;
                    } else {
                        let changed = crate::model::options_differ(&self.options, &draft.options);
                        self.selected_aci = draft.selected_aci;
                        if changed {
                            self.options = draft.options;
                            self.on_options_changed(ui);
                        }
                    }
                }
                self.advanced_drag = None;
            }
            AdvancedAction::Cancel => {
                self.advanced_draft = None;
                self.advanced_drag = None;
            }
            AdvancedAction::ResetAll => {
                // 只在草稿内重置全部选项并保持弹窗打开，由「确定」统一应用。
                if let Some(draft) = self.advanced_draft.as_mut() {
                    Self::reset_advanced_draft(draft);
                }
            }
            AdvancedAction::None => {}
        }
    }

    /// 弹窗滚动内容：常规 / 线宽 / 填充高级 / 推荐图像尺寸 / ACI 1..=255 虚拟列表与编辑。
    fn advanced_dialog_content(ui: &mut Ui<'_>, draft: &mut AdvancedDraft) {
        // ---- 常规（页边距、留白比例、TILEMODE 置灰项、删除不需要的线）----
        option_card(ui, |ui| {
            section_title(ui, "常规");
            let unit = draft.options.unit_system;
            let mut margin_mm = draft.options.margin_mm;
            if slider_row(
                ui,
                "页边距",
                &mut margin_mm,
                0.0..=10.0,
                0.25,
                length_text(draft.options.margin_mm, unit),
                !draft.options.trim,
            ) {
                let v = round2(margin_mm);
                if (draft.options.margin_mm - v).abs() > 1e-9 {
                    draft.options.margin_mm = v;
                }
            }
            // 保留页边的空白(%)：仅在「按实体范围裁剪图像」开启时生效。
            let mut margin_percent = draft.options.margin_percent;
            if slider_row(
                ui,
                "保留页边的空白(%)（修剪时）",
                &mut margin_percent,
                0.0..=10.0,
                0.1,
                format!("{:.2}%", round2(draft.options.margin_percent)),
                !draft.options.trim,
            ) {
                let v = round2(margin_percent);
                if (draft.options.margin_percent - v).abs() > 1e-9 {
                    draft.options.margin_percent = v;
                }
            }
            // 本 SVG 版本不依赖 AutoCAD 视口，置灰仅作说明。
            let mut tilemode = false;
            ui.checkbox(&mut tilemode, "合并图纸空间与视口")
                .disabled(true)
                .tooltip("TILEMODE=0 时合并图纸空间和视口（本版本置灰）");
            let mut paper_after_viewport = false;
            ui.checkbox(&mut paper_after_viewport, "在视口之后绘制图纸空间(灰)")
                .disabled(true)
                .tooltip("本 SVG 版本没有 AutoCAD 视口宿主，该选项置灰不可用。");
            let mut remove_unneeded = draft.options.remove_unneeded_lines;
            if ui
                .checkbox(&mut remove_unneeded, "删除不需要的线")
                .changed()
            {
                draft.options.remove_unneeded_lines = remove_unneeded;
            }
        });
        // ---- 线和文本 / 线宽：全部 4 种模式 + 数值调整 ----
        option_card(ui, |ui| {
            section_title(ui, "线和文本 · 线宽");
            let mut lw_index = match draft.options.line_width_mode {
                LineWidthMode::KeepThin => 0,
                LineWidthMode::FixedInch => 1,
                LineWidthMode::Multiplier => 2,
                LineWidthMode::Advanced => 3,
            };
            if ui
                .radio_group(&mut lw_index)
                .aria_label("线宽模式")
                .children(|group| {
                    group.item(0, "线宽不变(细线)");
                    group.item(1, "固定线宽(英寸)");
                    group.item(2, "倍率(原版)");
                    group.item(3, "高级(ACI 映射)");
                })
            {
                draft.options.line_width_mode = match lw_index {
                    0 => LineWidthMode::KeepThin,
                    1 => LineWidthMode::FixedInch,
                    2 => LineWidthMode::Multiplier,
                    _ => LineWidthMode::Advanced,
                };
            }
            let mut fixed_width = draft.options.fixed_width_inch;
            if slider_row(
                ui,
                "固定线宽",
                &mut fixed_width,
                0.001..=0.1,
                0.001,
                inch_text(draft.options.fixed_width_inch, draft.options.unit_system),
                draft.options.line_width_mode != LineWidthMode::FixedInch,
            ) {
                let v = round2(fixed_width);
                if (draft.options.fixed_width_inch - v).abs() > 1e-9 {
                    draft.options.fixed_width_inch = v;
                }
            }
            let mut line_scale = draft.options.line_scale;
            if slider_row(
                ui,
                "线宽倍率",
                &mut line_scale,
                0.25..=4.0,
                0.05,
                format!("{:.2}×", draft.options.line_scale),
                draft.options.line_width_mode != LineWidthMode::Multiplier,
            ) {
                let v = round2(line_scale);
                if (draft.options.line_scale - v).abs() > 1e-9 {
                    draft.options.line_scale = v;
                }
            }
            let min_width_text = if draft.options.min_line_width_mm <= 0.0 {
                "不限制".into()
            } else {
                length_text(draft.options.min_line_width_mm, draft.options.unit_system)
            };
            let mut min_width = draft.options.min_line_width_mm;
            if slider_row(
                ui,
                "最小线宽",
                &mut min_width,
                0.0..=0.5,
                0.01,
                min_width_text,
                draft.options.line_width_mode != LineWidthMode::Multiplier,
            ) {
                let v = round2(min_width);
                if (draft.options.min_line_width_mm - v).abs() > 1e-9 {
                    draft.options.min_line_width_mm = v;
                }
            }
            ui.text("线宽不变 / 倍率与左侧常规选项同步；固定线宽与 ACI 高级在此调整。")
                .text_size(11.0)
                .muted();
        });
        // ---- 填充颜色高级（Advanced 选择与 ACI 表配合）----
        option_card(ui, |ui| {
            section_title(ui, "填充颜色");
            let mut fill_index = match draft.options.fill_color_mode {
                FillColorMode::AllBlack => 0,
                FillColorMode::Keep => 1,
                FillColorMode::Advanced => 2,
            };
            if ui
                .radio_group(&mut fill_index)
                .aria_label("填充颜色")
                .children(|group| {
                    group.item(0, "全部修改为黑色");
                    group.item(1, "颜色不变");
                    group.item(2, "高级（ACI 映射）");
                })
            {
                draft.options.fill_color_mode = match fill_index {
                    0 => FillColorMode::AllBlack,
                    1 => FillColorMode::Keep,
                    _ => FillColorMode::Advanced,
                };
            }
            if draft.options.fill_color_mode == FillColorMode::Advanced {
                ui.text("使用下方 ACI 颜色映射表中的「填充」颜色。")
                    .text_size(11.0)
                    .muted();
            }
        });
        // ---- 推荐图像尺寸与输出尺寸 ----
        option_card(ui, |ui| {
            let unit = draft.options.unit_system;
            section_title(ui, "推荐图像尺寸与输出尺寸");
            let mut size_index = match draft.options.image_size_mode {
                ImageSizeMode::DontChange => 0,
                ImageSizeMode::ScalePercent(_) => 1,
                ImageSizeMode::TargetWidthInch(_) => 2,
                ImageSizeMode::TargetHeightInch(_) => 3,
                ImageSizeMode::Ratio { .. } => 4,
            };
            if ui
                .radio_group(&mut size_index)
                .aria_label("推荐图像尺寸")
                .children(|group| {
                    group.item(0, "不修改");
                    group.item(1, "按比例缩放");
                    group.item(2, "指定宽度(英寸)");
                    group.item(3, "指定高度(英寸)");
                    group.item(4, "比例(单位/英寸)");
                })
            {
                draft.options.image_size_mode = match size_index {
                    0 => ImageSizeMode::DontChange,
                    1 => ImageSizeMode::ScalePercent(draft.percent_value),
                    2 => ImageSizeMode::TargetWidthInch(draft.target_width_inch),
                    3 => ImageSizeMode::TargetHeightInch(draft.target_height_inch),
                    _ => ImageSizeMode::Ratio {
                        wmf_inch: 1.0,
                        drawing_units: draft.ratio_units,
                    },
                };
            }
            let mut percent = draft.percent_value;
            if slider_row(
                ui,
                "缩放比例",
                &mut percent,
                1.0..=200.0,
                1.0,
                format!("{}%", round2(draft.percent_value)),
                size_index != 1,
            ) {
                let v = round2(percent);
                if (draft.percent_value - v).abs() > 1e-9 {
                    draft.percent_value = v;
                    if let ImageSizeMode::ScalePercent(p) = &mut draft.options.image_size_mode {
                        *p = v;
                    }
                }
            }
            let mut target_width = draft.target_width_inch;
            if slider_row(
                ui,
                "宽度",
                &mut target_width,
                1.0..=12.0,
                0.5,
                inch_text(draft.target_width_inch, unit),
                size_index != 2,
            ) {
                if (draft.target_width_inch - target_width).abs() > 1e-9 {
                    draft.target_width_inch = target_width;
                    if let ImageSizeMode::TargetWidthInch(inch) = &mut draft.options.image_size_mode
                    {
                        *inch = target_width;
                    }
                }
            }
            let mut target_height = draft.target_height_inch;
            if slider_row(
                ui,
                "高度",
                &mut target_height,
                1.0..=12.0,
                0.5,
                inch_text(draft.target_height_inch, unit),
                size_index != 3,
            ) {
                if (draft.target_height_inch - target_height).abs() > 1e-9 {
                    draft.target_height_inch = target_height;
                    if let ImageSizeMode::TargetHeightInch(inch) =
                        &mut draft.options.image_size_mode
                    {
                        *inch = target_height;
                    }
                }
            }
            let mut ratio_units = draft.ratio_units;
            if slider_row(
                ui,
                "比例(N 图形单位/英寸)",
                &mut ratio_units,
                0.1..=5.0,
                0.1,
                format!("{}", round2(draft.ratio_units)),
                size_index != 4,
            ) {
                let v = round2(ratio_units);
                if (draft.ratio_units - v).abs() > 1e-9 {
                    draft.ratio_units = v;
                    if let ImageSizeMode::Ratio { drawing_units, .. } =
                        &mut draft.options.image_size_mode
                    {
                        *drawing_units = v;
                    }
                }
            }
            let mut output_scale = draft.options.output_scale;
            if slider_row(
                ui,
                "输出尺寸倍率",
                &mut output_scale,
                0.25..=4.0,
                0.05,
                format!("{:.2}×", draft.options.output_scale),
                false,
            ) {
                let v = round2(output_scale);
                if (draft.options.output_scale - v).abs() > 1e-9 {
                    draft.options.output_scale = v;
                }
            }
        });
        // ---- ACI 颜色映射表 ----
        option_card(ui, |ui| {
            section_header(
                ui,
                Some(IconName::Settings),
                "ACI 颜色 / 线宽",
                Some("颜色 1..255 的线色、填充色与线宽（256 为 ByLayer，不参与映射）"),
            );
            let unit = draft.options.unit_system;

            // ACI 颜色映射表：完整 1..=255，用 CPUI 虚拟列表只构建可见行，避免一次生成 255 个控件。
            let list_h = (ui.window_size().1 * 0.34).clamp(150.0, 240.0);
            let entry_count = draft.options.aci_table.entries.len().min(ACI_MAX as usize);
            let selected_before = draft.selected_aci.clamp(1, ACI_MAX);
            let mut new_selected: Option<u8> = None;
            let list_response = {
                let entries = &draft.options.aci_table.entries;
                ui.list(entry_count)
                    .row_height(24.0)
                    .h(list_h)
                    .bordered()
                    .rounded_md()
                    .scrollbar(Scrollbar::Auto)
                    .show(|ui, row| {
                        let Some(entry) = entries.get(row).copied() else {
                            return;
                        };
                        let aci = ((row + 1).min(ACI_MAX as usize)) as u8;
                        let selected = aci == selected_before;
                        let mut style = Style::row()
                            .w_fill()
                            .gap(4)
                            .items_center()
                            .px(6)
                            .py(2)
                            .rounded(4);
                        if selected {
                            style = style.bg(ACCENT_TINT);
                        }
                        let bar_color = if selected {
                            ACCENT
                        } else {
                            Color::hex(0x000000).alpha(0.0)
                        };
                        let ((), response) = ui.container(style).children_with_response(|ui| {
                            ui.canvas(3.0, 14.0).pointer_events_none().paint(move |p| {
                                let (w, h) = p.size();
                                p.rounded(Rect::new(0.0, 0.0, w, h), 1.5, bar_color);
                            });
                            if selected {
                                ui.text(format!("颜色 {aci}"))
                                    .text_size(11.0)
                                    .font_semibold()
                                    .text_color(ACCENT)
                                    .w(62);
                            } else {
                                ui.text(format!("颜色 {aci}")).text_size(11.0).w(62);
                            }
                            ui.text(format!("{:.3}″", entry.width_inch))
                                .text_size(11.0)
                                .muted()
                                .w(58)
                                .text_align(Align::End);
                            ui.spacer();
                            color_swatch(ui, entry.line_color, 18.0);
                            color_swatch(ui, entry.fill_color, 18.0);
                        });
                        if response.clicked() {
                            new_selected = Some(aci);
                        }
                    })
            };
            if let Some(aci) = new_selected {
                draft.selected_aci = aci;
            }
            if draft.scroll_to_selected {
                let row = (draft.selected_aci.clamp(1, ACI_MAX) as usize)
                    .saturating_sub(1)
                    .min(entry_count.saturating_sub(1));
                ui.scroll_to_row(&list_response, row);
                draft.scroll_to_selected = false;
            }

            let selected = draft.selected_aci.clamp(1, ACI_MAX);
            if let Some(entry) = draft.options.aci_table.get(selected).copied() {
                let mut prev_clicked = false;
                let mut next_clicked = false;
                ui.row()
                    .w_fill()
                    .justify_between()
                    .items_center()
                    .children(|ui| {
                        ui.text(format!("编辑颜色 {selected}"))
                            .text_size(12.0)
                            .font_medium();
                        ui.row().gap(4).items_center().children(|ui| {
                            prev_clicked = ui.button("上一色").ghost().small().clicked();
                            next_clicked = ui.button("下一色").ghost().small().clicked();
                        });
                    });
                if prev_clicked {
                    draft.selected_aci = if draft.selected_aci > 1 {
                        draft.selected_aci - 1
                    } else {
                        ACI_MAX
                    };
                    draft.scroll_to_selected = true;
                }
                if next_clicked {
                    draft.selected_aci = if draft.selected_aci < ACI_MAX {
                        draft.selected_aci + 1
                    } else {
                        1
                    };
                    draft.scroll_to_selected = true;
                }
                let selected_now = draft.selected_aci.clamp(1, ACI_MAX);
                let entry_now = draft
                    .options
                    .aci_table
                    .get(selected_now)
                    .copied()
                    .unwrap_or(entry);

                // 线颜色与填充色（CPUI 内置颜色选择器：色板 + 饱和度/明度 + 色相 + 十六进制输入）。
                let mut line_color = cpui_color(entry_now.line_color);
                let mut line_changed = false;
                ui.row().w_fill().gap(10).items_center().children(|ui| {
                    ui.text("线色").text_size(12.0);
                    line_changed = ui
                        .color_picker(&mut line_color)
                        .presets(&ACI_PRESETS)
                        .changed();
                });
                if line_changed {
                    let rgb = rgb_from_color(line_color);
                    if let Some(e) = draft.options.aci_table.get_mut(selected_now) {
                        e.line_color = rgb;
                    }
                }
                let mut fill_color = cpui_color(entry_now.fill_color);
                let mut fill_changed = false;
                ui.row().w_fill().gap(10).items_center().children(|ui| {
                    ui.text("填充").text_size(12.0);
                    fill_changed = ui
                        .color_picker(&mut fill_color)
                        .presets(&ACI_PRESETS)
                        .changed();
                });
                if fill_changed {
                    let rgb = rgb_from_color(fill_color);
                    if let Some(e) = draft.options.aci_table.get_mut(selected_now) {
                        e.fill_color = rgb;
                    }
                }

                let mut aci_width = entry_now.width_inch;
                if slider_row(
                    ui,
                    "编辑值（英寸）",
                    &mut aci_width,
                    0.001..=0.1,
                    0.001,
                    inch_text(entry_now.width_inch, unit),
                    false,
                ) {
                    let v = (aci_width * 1000.0).round() / 1000.0;
                    if let Some(e) = draft.options.aci_table.get_mut(selected_now) {
                        if (e.width_inch - v).abs() > 1e-9 {
                            e.width_inch = v;
                        }
                    }
                }
            }

            ui.text("颜色映射基于 AutoCAD ACI 调色板（1..255；256 为 ByLayer）")
                .text_size(11.0)
                .muted();
            if draft.help_open {
                ui.container(Style::column().w_fill().gap(2).bg(ACCENT_TINT).p(8).rounded(6)).children(|ui| {
                    ui.text("ACI 颜色：AutoCAD 颜色索引 1..255 的线色、填充色与线宽映射，按颜色号覆盖；256 为 ByLayer，不参与映射。")
                        .text_size(11.0)
                        .muted();
                    ui.text("编辑值（英寸）：当前选中 ACI 颜色的线宽，按英寸输入。")
                        .text_size(11.0)
                        .muted();
                    ui.text("保留页边的空白(%)：仅在「按实体范围裁剪图像」开启时，按页面较长边百分比留白。")
                        .text_size(11.0)
                        .muted();
                    ui.text("线宽模式：线宽不变 / 固定线宽 / 倍率 / 高级(ACI 映射)；数值在高级选项中调整。")
                        .text_size(11.0)
                        .muted();
                    ui.text("颜色模式里的「把白线改为黑色」已控制白线转黑，不再在此重复提供开关。")
                        .text_size(11.0)
                        .muted();
                    ui.text("视口相关选项：本 SVG 版本无 AutoCAD 视口宿主，置灰不可用。")
                        .text_size(11.0)
                        .muted();
                    ui.text("恢复全部默认：把所有选项恢复默认值，点击「确定」后写回并保存。")
                        .text_size(11.0)
                        .muted();
                });
            }
        });
    }

    fn output_section(&self, ui: &mut Ui<'_>, doc: &ParsedDoc) {
        let Some(output) = self.output.as_ref() else {
            return;
        };
        section_header(
            ui,
            Some(IconName::Image),
            "输出结果",
            Some("转换后的 SVG 概况"),
        );
        info_row(
            ui,
            "输出尺寸",
            format!("{:.2} × {:.2} mm", output.width_mm, output.height_mm),
        );
        let view_text = if output.trimmed {
            format!("已裁剪·留白 {:.2} mm", self.options.margin_mm)
        } else {
            "整页（未裁剪）".to_string()
        };
        info_row(ui, "输出范围", view_text);
        info_row(ui, "SVG 大小", format_bytes(output.svg.len()));
        if let Some(ms) = self.render_elapsed_ms {
            info_row(ui, "转换耗时", format!("{:.1} ms", ms));
        }
        let warnings = collect_warnings(&doc.drawing, output);
        if !warnings.is_empty() {
            // 紧凑信息区：提示用单行文字代替告警卡片，避免撑高右下区域。
            for warning in warnings.iter().take(2) {
                ui.text(format!("• {warning}"))
                    .text_size(11.0)
                    .muted()
                    .w_fill();
            }
            if warnings.len() > 2 {
                ui.text(format!("另有 {} 条提示未显示", warnings.len() - 2))
                    .text_size(11.0)
                    .muted();
            }
        }
    }

    // -----------------------------------------------------------------------
    // 界面：状态栏与关于/帮助对话框
    // -----------------------------------------------------------------------

    fn status_bar(&self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let right_text: String = match &self.output {
            Some(output) => {
                let middle = if output.image_count > 0 && output.shape_count == 0 {
                    "位图".to_string()
                } else {
                    format!("{} 个图形", output.shape_count)
                };
                format!(
                    "{:.2} × {:.2} mm · {} · {} SVG",
                    output.width_mm,
                    output.height_mm,
                    middle,
                    format_bytes(output.svg.len())
                )
            }
            None => {
                if self.doc.is_some() {
                    String::new()
                } else {
                    "支持 EMF · WMF · PNG · BMP".to_string()
                }
            }
        };
        let style = Style::row()
            .w_fill()
            .h(STATUS_H)
            .px(14)
            .gap(8)
            .items_center()
            .bg(t.surface)
            .border(1, t.border);
        ui.container(style).children(|ui| {
            // 状态点：进行中蓝、就绪绿、空闲灰，颜色低饱和不刺眼。
            let dot = if self.rendering {
                STATUS_BUSY
            } else if self.output.is_some() {
                STATUS_OK
            } else {
                t.muted_foreground
            };
            status_dot(ui, dot, 8.0);
            if self.rendering && self.output.is_some() {
                ui.spinner().size(12);
                ui.text("正在按新选项更新预览…").text_sm().muted().w_fill();
            } else {
                ui.text(self.status.clone())
                    .text_sm()
                    .muted()
                    .w_fill()
                    .truncate();
            }
            if !right_text.is_empty() {
                ui.vertical_separator();
                ui.text(right_text).text_sm().muted();
            }
        });
    }

    fn begin_update_check(&mut self, ui: &mut Ui<'_>) {
        if self.checking_update {
            return;
        }
        self.checking_update = true;
        self.update_status = Some("正在检查更新…".into());
        self.update_url = None;
        self.status = "正在检查更新…".into();
        let tx = self.tx.clone();
        let waker: cpui::Waker = ui.waker();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(crate::updater::check_for_updates)
                .unwrap_or_else(|_| Err("检查更新线程发生异常".into()));
            let _ = tx.send(BgEvent::UpdateChecked { result });
            waker.wake();
        });
    }

    fn about_dialog(&mut self, ui: &mut Ui<'_>) {
        if !ui.is_dialog_open("about") {
            return;
        }
        let mut start_update = false;
        let mut open_url_request: Option<String> = None;
        ui.dialog("about").title("关于 / 帮助").children(|ui| {
            ui.column().w(460).gap(8).children(|ui| {
                ui.text("betterSVG").text_size(18).font_semibold();
                ui.text(
                    "把 CAD 剪贴板中的 EMF / WMF 矢量图转换为 SVG，便于粘贴到 Word 或 OnlyOffice。",
                )
                .text_sm();
                ui.separator();
                ui.text(format!("版本：{}", env!("CARGO_PKG_VERSION")))
                    .text_sm();
                ui.text("界面框架：CPUI 0.4.0（Apache-2.0 许可）").text_sm();
                ui.text("转换核心：bettersvg（EMF / WMF → SVG）").text_sm();
                if let Some(msg) = self.update_status.as_deref() {
                    ui.text(msg).text_sm().muted();
                }
                if let Some(url) = self.update_url.as_deref() {
                    ui.row().w_fill().gap(6).items_center().children(|ui| {
                        if ui.button("打开更新页面").primary().clicked() {
                            open_url_request = Some(url.to_string());
                        }
                    });
                    // URL 可能很长：占满行宽并截断，保证按钮始终在 460 宽的弹窗内可见。
                    ui.text(url).text_sm().muted().w_fill().truncate();
                }
                ui.separator();
                ui.text("快捷键").text_sm().font_semibold();
                ui.text("Ctrl+R 读取剪贴板　Ctrl+O 打开文件　Ctrl+S 保存 SVG　Ctrl+C 复制 SVG")
                    .text_sm()
                    .muted();
                ui.text("支持 EMF、WMF、PNG、BMP、DIB 文件；剪贴板仅处理 CAD 矢量图（EMF/WMF）。")
                    .text_sm()
                    .muted();
                ui.row().w_fill().justify_end().gap(6).children(|ui| {
                    if ui.button("GitHub Releases").outline().clicked() {
                        open_url_request = Some(crate::updater::RELEASES_PAGE_URL.to_string());
                    }
                    let update_label = if self.checking_update {
                        "检查中…"
                    } else {
                        "检查更新"
                    };
                    let update_btn = ui
                        .button(update_label)
                        .outline()
                        .disabled(self.checking_update);
                    if update_btn.clicked() {
                        start_update = true;
                    }
                    if ui.button("关闭").primary().clicked() {
                        ui.close_dialog("about");
                    }
                });
            });
        });
        if start_update {
            self.begin_update_check(ui);
        }
        if let Some(url) = open_url_request {
            match crate::updater::open_url(&url) {
                Ok(()) => {
                    self.status = "已在浏览器中打开更新页面".into();
                    ui.toast("已在浏览器中打开更新页面").success();
                }
                Err(err) => {
                    let msg = format!("无法打开浏览器：{err}");
                    self.status = msg.clone();
                    ui.toast(msg).danger();
                }
            }
        }
    }
}

impl App for BetterSvgApp {
    fn close_requested(&mut self, _window: Window) -> bool {
        // 关闭窗口/退出前把尚未落盘的默认选项写入配置。
        self.flush_settings();
        true
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        // 先处理后台结果、文件对话框结果与快捷键，再构建当前界面。
        self.poll_async(ui);
        self.tick_settings(ui);
        self.handle_file_dialogs(ui);
        self.handle_actions(ui);
        self.startup(ui);
        self.tick_pending_render(ui);
        self.poll_clipboard_watch(ui);

        let t = ui.theme();
        // 高级选项弹窗打开时禁用主界面全部控件，保证模态：遮罩挡住指针，控件也不响应键盘。
        let modal_open = self.advanced_draft.is_some();
        let root = Style::column().fill().bg(t.background);
        ui.container(root).disabled(modal_open).children(|ui| {
            self.toolbar(ui);
            // 左侧设置面板宽度随窗口自适应；右侧占满剩余空间并纵向拆分。
            // 中间行与两栏都给显式高度，避免 Grow 子节点被内容测量高度撑大后溢出窗口。
            let (win_w, win_h) = ui.window_size();
            let settings_w = settings_width(win_w);
            let mid_h = (win_h - TOOLBAR_H - STATUS_H).max(64.0);
            ui.row().w_fill().h(mid_h).items_stretch().children(|ui| {
                // 左：转换选项（两栏、可滚动），空/加载/错误状态始终可见。
                self.settings_panel(ui, settings_w, mid_h);
                // 右：上方 SVG 预览 + 下方来源/输出信息。
                // 右侧用定宽而非 FILL：FILL 会被内容的测量宽度撑大，920 窄窗口下会溢出屏幕。
                ui.column().w(win_w - settings_w).h(mid_h).children(|ui| {
                    self.preview_area(ui);
                    let info_h = info_height(win_w, self.doc.is_some());
                    if info_h > 0.0 {
                        self.info_area(ui, info_h, info_stacked(win_w));
                    }
                });
            });
            self.status_bar(ui);
        });
        self.advanced_dialog(ui);
        self.about_dialog(ui);
    }
}

impl Drop for BetterSvgApp {
    fn drop(&mut self) {
        // 进程正常退出时的最后一道保存。
        self.flush_settings();
    }
}

/// 从已保存的图像尺寸模式恢复各分支的界面输入值。
fn scratch_from_options(options: &ConvertOptions) -> (f64, f64, f64, f64) {
    let mut percent = 100.0;
    let mut width = 6.0;
    let mut height = 9.0;
    let mut ratio_units = 1.0;
    match options.image_size_mode {
        ImageSizeMode::ScalePercent(v) => percent = v,
        ImageSizeMode::TargetWidthInch(v) => width = v,
        ImageSizeMode::TargetHeightInch(v) => height = v,
        ImageSizeMode::Ratio { drawing_units, .. } => ratio_units = drawing_units,
        ImageSizeMode::DontChange => {}
    }
    (percent, width, height, ratio_units)
}
