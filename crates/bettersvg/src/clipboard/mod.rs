//! 剪贴板访问层。Windows 实现直接调用 Win32 API，其他平台提供可编译的降级实现。

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(not(windows))]
mod fallback;
#[cfg(not(windows))]
pub use fallback::*;

/// 从剪贴板读到的、可用于转换的原始数据。
///
/// 本软件只处理来自 CAD 的矢量图元文件（EMF / WMF），因此这里只保留矢量数据；
/// 普通位图（DIB / BITMAP / PNG / JPEG 等）不会进入转换流程，也不会被修改。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardData {
    /// EMF 字节。`origin` 说明来源格式（例如 `CF_ENHMETAFILE` 或由 `CF_METAFILEPICT` 转换）。
    Emf {
        bytes: Vec<u8>,
        origin: &'static str,
    },
}

impl ClipboardData {
    pub fn origin(&self) -> &'static str {
        match self {
            ClipboardData::Emf { origin, .. } => origin,
        }
    }

    pub fn byte_len(&self) -> usize {
        match self {
            ClipboardData::Emf { bytes, .. } => bytes.len(),
        }
    }
}

/// 某一时刻剪贴板的快照。
#[derive(Debug, Clone, Default)]
pub struct ClipboardSnapshot {
    /// `GetClipboardSequenceNumber` 返回的序号，用于监听剪贴板变化。
    pub sequence: u32,
    /// 剪贴板中所有格式的可读名称。
    pub formats: Vec<String>,
    /// 选出的最优先的可转换数据；没有 CAD 矢量元文件时就为 `None`。
    pub data: Option<ClipboardData>,
    /// 剪贴板中只有普通位图（DIB / DIBV5 / BITMAP / PNG / JPEG 等），没有任何 CAD 矢量元文件。
    /// 为 `true` 时上层应忽略该剪贴板内容：不生成 SVG，也不对位图做任何修改。
    pub non_cad: bool,
    /// 读取剪贴板时的错误（例如剪贴板被其它程序占用）。
    pub error: Option<String>,
}
