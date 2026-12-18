//! 非 Windows 平台的占位实现，保证库可以在其他系统上编译。

use super::{ClipboardData, ClipboardSnapshot};

pub fn sequence_number() -> u32 {
    0
}

pub fn copy_svg(_svg: &str) -> Result<(), String> {
    Err("当前系统不支持写入 Windows 剪贴板".into())
}

pub fn snapshot() -> ClipboardSnapshot {
    ClipboardSnapshot {
        sequence: 0,
        formats: Vec::new(),
        data: None,
        non_cad: false,
        error: Some("当前系统不支持读取 Windows 剪贴板".into()),
    }
}

pub fn read_clipboard() -> ClipboardSnapshot {
    snapshot()
}

pub fn wmf_to_emf(_wmf: &[u8]) -> Option<Vec<u8>> {
    None
}

/// 避免未使用警告：保留与 Windows 版本一致的常量说明。
#[allow(dead_code)]
pub const EMPTY_DATA: Option<ClipboardData> = None;
