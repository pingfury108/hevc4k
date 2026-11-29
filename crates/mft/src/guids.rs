//! 固定的 GUID 常量。

use windows::core::GUID;

/// HEVC4K HEVC 解码器 MFT 的 CLSID。**改它就等于换产品**：
/// 已安装的机器、注册表项、probe 的过滤都跟着它。
pub const CLSID_HEVC4K_MFT: GUID = GUID::from_u128(0x7c3a1e52_9d64_4f0b_8e2a_5b1d6c7e8f90);

/// MFT 在注册表里的显示名
pub const MFT_FRIENDLY_NAME: &str = "HEVC4K HEVC Decoder";

/// 版本号（打印用）
pub const VERSION: &str = env!("CARGO_PKG_VERSION");