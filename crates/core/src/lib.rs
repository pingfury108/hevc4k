//! 平台无关的纯逻辑：NAL 打包格式归一化、profile/颜色推导等。
//!
//! 之所以单独成 crate：这些逻辑必须有单元测试，而 COM/FFmpeg 那两层
//! 只能在 Windows 上跑。放在这里 `cargo test -p hevc4k-core` 就能随处验证。

#![deny(unsafe_op_in_unsafe_fn)]

pub mod depth;
pub mod nal;
