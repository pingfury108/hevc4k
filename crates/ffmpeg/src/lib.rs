//! 纯 Rust 的 FFmpeg 运行时绑定。
//!
//! 只绑定本项目用到的函数（约 25 个），用 `LoadLibraryExW` + `GetProcAddress`
//! 在运行时解析；DLL 缺失时返回可读错误而不是 panic。
//!
//! ABI 版本钉在 BtbN `n9.1` 构建：`avcodec 63.24.100` / `avutil 61.19.100`，
//! 也就是本仓库 `vendor/ffmpeg/include` 里的头文件。`AVFrame` 等结构体镜像
//! 见 [`layout`]，`AVCodecContext` 的字段偏移不镜像，改为从 DLL 自己的
//! `AVOption` 表反推（见 [`offsets`]），并在启动时做一致性自检。

#![cfg(windows)]
#![deny(unsafe_op_in_unsafe_fn)]

pub mod api;
pub mod decode;
pub mod layout;
pub mod log;
pub mod offsets;

pub use api::{Ffmpeg, FfmpegError};
pub use decode::{DecodeError, Decoder, DecoderOptions, Recv};
pub use layout::{AVBufferRef, AVD3D11VADeviceContext, AVFrame, AVHWDeviceContext};
pub use offsets::CtxOffsets;

/// FFmpeg 期望的 `AVERROR(EAGAIN)`
pub const AVERROR_EAGAIN: i32 = -11;
/// FFmpeg 的 `AVERROR_EOF`
pub const AVERROR_EOF: i32 = -0x2046_4F45;

/// `ENOMEM` 的 AVERROR
pub const AVERROR_ENOMEM: i32 = -12;