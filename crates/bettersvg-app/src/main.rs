#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! betterSVG 的 CPUI 全功能版入口（二进制名 `betterSVG`）。
//!
//! 功能：读取剪贴板/文件、完整转换选项（含 ACI 颜色映射表）、
//! 后台生成 SVG 与预览、复制/保存 SVG、快捷键 Ctrl+R/O/S/C。
//! 支持命令行首个参数直接打开文件，便于冒烟测试。

mod app;
mod model;
mod render;
mod settings;
mod updater;

use std::path::PathBuf;
use std::sync::mpsc;

use cpui::{Keymap, Locale, Options};

use app::{BetterSvgApp, Command};

fn main() -> Result<(), cpui::Error> {
    let initial_path = std::env::args_os().nth(1).map(PathBuf::from);
    let (tx, rx) = mpsc::channel();
    let application = BetterSvgApp::new(initial_path, tx, rx);

    let keymap = Keymap::new()
        .bind("ctrl-r", Command::ReadClipboard)
        .bind("ctrl-o", Command::OpenFile)
        .bind("ctrl-s", Command::SaveSvg)
        .bind("ctrl-c", Command::CopySvg);

    let mut options = Options::new("betterSVG - CAD 剪贴板转 SVG")
        .size(1180, 780)
        .min_size(920, 620)
        .centered()
        .locale(Locale::zh_cn())
        .keymap(keymap);
    if let Ok(icon) = cpui::Bitmap::from_png(include_bytes!("../assets/icon.png")) {
        options = options.icon(icon);
    }

    cpui::run(options, application)
}
