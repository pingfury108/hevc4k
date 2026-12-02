//! 解码后端抽象。
//!
//! `DecoderBackend` 把"喂 Annex B 包 / 取一帧"这件事从 COM 层隔离出来：
//! MFT 层只认 `Frame`，将来要加 AV1 只需再写一个实现。

use std::ffi::c_void;

pub mod ffmpeg_backend;

pub use ffmpeg_backend::FfmpegBackend;

/// 帧里的颜色信息（决定输出 media type 的四个颜色属性）
#[derive(Debug, Clone, Copy, Default)]
pub struct ColorInfo {
    /// FFmpeg `AVColorSpace`
    pub colorspace: i32,
    /// FFmpeg `AVColorRange`
    pub range: i32,
    /// FFmpeg `AVColorPrimaries`
    pub primaries: i32,
    /// FFmpeg `AVColorTransferCharacteristic`
    pub transfer: i32,
}

#[derive(Debug, Clone, Copy)]
pub struct FrameMeta {
    pub width: u32,
    pub height: u32,
    /// 10bit（P010）还是 8bit（NV12）
    pub p010: bool,
    pub color: ColorInfo,
}

/// 一帧解码结果的像素载体
pub enum FrameData {
    /// 落在 GPU 上：D3D11 纹理 + 数组切片下标。
    /// `_hold` 保证纹理在样本被 MF 释放前不被 FFmpeg 的池回收。
    D3d11 {
        texture: *mut c_void,
        slice: u32,
        _hold: hevc4k_ffmpeg::decode::FrameHold,
    },
    /// 在内存里：紧凑的 NV12 / P010 平面（Y 后紧跟交错的 UV）
    Cpu { data: Vec<u8>, stride: u32 },
}

pub struct Frame {
    pub meta: FrameMeta,
    /// MF 100ns 时间戳（原样透传自输入样本）
    pub pts: i64,
    pub data: FrameData,
}

impl Frame {
    pub fn is_d3d11(&self) -> bool {
        matches!(self.data, FrameData::D3d11 { .. })
    }
}

unsafe impl Send for Frame {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    D3d11Va,
    Cpu,
}

impl BackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BackendKind::D3d11Va => "d3d11va",
            BackendKind::Cpu => "cpu",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("解码器打开失败: {0}")]
    Open(String),
    #[error("送包失败: {0}")]
    Send(String),
    #[error("取帧失败: {0}")]
    Receive(String),
    #[error("不支持的像素格式 {0}")]
    UnsupportedFormat(i32),
    #[error("帧尺寸非法 ({0}x{1})")]
    BadSize(i32, i32),
}

pub trait DecoderBackend: Send {
    fn kind(&self) -> BackendKind;
    /// 喂一个 Annex B access unit，`pts` 为 MF 的 100ns 时间戳
    fn send(&mut self, au: &[u8], pts: i64) -> Result<(), Error>;
    /// 取一帧：`Ok(None)` 表示还需要更多输入
    fn receive(&mut self) -> Result<Option<Frame>, Error>;
    /// seek 后清空
    fn flush(&mut self);
    /// `ICodecAPI::CODECAPI_AVDecNumWorkerThreads`
    fn set_threads(&mut self, n: u32);
    /// 预卷：pts 小于该值的输出帧只解码、不下载/重排/上传
    fn set_drop_before(&mut self, _pts: Option<i64>) {}
    /// 预卷：让解码器跳过非参考帧（参考帧仍然解码）
    fn set_skip_nonref(&mut self, _skip: bool) {}
    /// 诊断描述（probe/verify 打印用）
    fn describe(&self) -> String;
}
