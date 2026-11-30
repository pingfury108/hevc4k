//! FFmpeg 结构体镜像。
//!
//! 字段顺序与类型**逐字**取自 `vendor/ffmpeg/include`（BtbN n9.1，
//! avcodec 63.24.100 / avutil 61.19.100），只镜像到用得到的字段为止。
//! `AVCodecContext` 不镜像（字段太多、且纯写指针），见 [`crate::offsets`]。

use std::ffi::{c_char, c_int, c_void};

/// 不透明类型别名
pub type AVCodec = c_void;
pub type AVCodecContext = c_void;

/// `libavcodec/packet.h` 的开头。
///
/// 只用前几个字段：`buf`/`pts`/`dts`/`data`/`size`。`av_packet_from_data`
/// 之后会用 `buf != NULL && data == 预期 && size == 预期` 做一次自检，
/// 偏移不对会当场发现，不会写下时才发现。
#[repr(C)]
pub struct AVPacket {
    pub buf: *mut AVBufferRef,
    pub pts: i64,
    pub dts: i64,
    pub data: *mut u8,
    pub size: c_int,
}

pub const AV_NUM_DATA_POINTERS: usize = 8;

/// `AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA`
pub const AV_HWDEVICE_TYPE_D3D11VA: c_int = 7;

#[repr(C)]
pub struct AVBufferRef {
    /// opaque `AVBuffer*`（只用来对齐后面的字段）
    pub buffer: *mut c_void,
    pub data: *mut u8,
    pub size: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AVRational {
    pub num: c_int,
    pub den: c_int,
}

/// `AVOption` 的开头（`libavutil/opt.h`）。只用 `name` 与 `offset`，
/// 迭代时把整个指针再传回 `av_opt_next` 即可。
#[repr(C)]
pub struct AVOption {
    pub name: *const c_char,
    pub help: *const c_char,
    pub offset: c_int,
}

#[repr(C)]
pub struct AVChannelLayout {
    pub order: c_int,
    pub nb_channels: c_int,
    /// `union { uint64_t mask; AVChannelCustom *map; }`
    pub u: u64,
    pub opaque: *mut c_void,
}

/// `libavutil/frame.h`
#[repr(C)]
pub struct AVFrame {
    pub data: [*mut u8; AV_NUM_DATA_POINTERS],
    pub linesize: [c_int; AV_NUM_DATA_POINTERS],
    pub extended_data: *mut *mut u8,
    pub width: c_int,
    pub height: c_int,
    pub nb_samples: c_int,
    pub format: c_int,
    pub pict_type: c_int,
    pub sample_aspect_ratio: AVRational,
    pub pts: i64,
    pub pkt_dts: i64,
    pub time_base: AVRational,
    pub quality: c_int,
    pub opaque: *mut c_void,
    pub repeat_pict: c_int,
    pub sample_rate: c_int,
    pub buf: [*mut AVBufferRef; AV_NUM_DATA_POINTERS],
    pub extended_buf: *mut *mut AVBufferRef,
    pub nb_extended_buf: c_int,
    pub side_data: *mut *mut c_void,
    pub nb_side_data: c_int,
    pub flags: c_int,
    pub color_range: c_int,
    pub color_primaries: c_int,
    pub color_trc: c_int,
    pub colorspace: c_int,
    pub chroma_location: c_int,
    pub best_effort_timestamp: i64,
    pub metadata: *mut c_void,
    pub decode_error_flags: c_int,
    pub hw_frames_ctx: *mut AVBufferRef,
    pub opaque_ref: *mut AVBufferRef,
    pub crop_top: usize,
    pub crop_bottom: usize,
    pub crop_left: usize,
    pub crop_right: usize,
    pub private_ref: *mut c_void,
    pub ch_layout: AVChannelLayout,
    pub duration: i64,
    pub alpha_mode: c_int,
}

/// `libavutil/hwcontext.h`
#[repr(C)]
pub struct AVHWFramesContext {
    pub av_class: *const c_void,
    pub device_ref: *mut AVBufferRef,
    pub device_ctx: *mut AVHWDeviceContext,
    pub hwctx: *mut c_void,
    pub free: Option<unsafe extern "C" fn(*mut AVHWFramesContext)>,
    pub user_opaque: *mut c_void,
    pub pool: *mut c_void,
    pub initial_pool_size: c_int,
    pub format: c_int,
    pub sw_format: c_int,
    pub width: c_int,
    pub height: c_int,
}

/// `libavutil/hwcontext.h`
#[repr(C)]
pub struct AVHWDeviceContext {
    pub av_class: *const c_void,
    pub type_: c_int,
    pub hwctx: *mut c_void,
    pub free: Option<unsafe extern "C" fn(*mut AVHWDeviceContext)>,
    pub user_opaque: *mut c_void,
}

/// `libavutil/hwcontext_d3d11va.h`（n9.1 起不再内嵌 `AVHWDeviceContext`，
/// 由 `AVHWDeviceContext::hwctx` 单独指向它）
#[repr(C)]
pub struct AVD3D11VADeviceContext {
    pub device: *mut c_void,
    pub device_context: *mut c_void,
    pub video_device: *mut c_void,
    pub video_context: *mut c_void,
    pub lock: Option<unsafe extern "C" fn(*mut c_void)>,
    pub unlock: Option<unsafe extern "C" fn(*mut c_void)>,
    pub lock_ctx: *mut c_void,
    pub bind_flags: u32,
    pub misc_flags: u32,
}

/// 从 MF 共享设备拿 `ID3D11DeviceContext`（FFmpeg 的锁保护的就是它）
pub unsafe fn get_immediate_context(device: *mut c_void) -> Option<*mut c_void> {
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D11::ID3D11Device;

    if device.is_null() {
        return None;
    }
    let device = unsafe { ID3D11Device::from_raw_borrowed(&device) }?;
    let context = unsafe { device.GetImmediateContext() }.ok()?;
    Some(context.into_raw() as *mut c_void)
}

// AVColorSpace
pub const AVCOL_SPC_BT709: c_int = 1;
pub const AVCOL_SPC_UNSPECIFIED: c_int = 2;
pub const AVCOL_SPC_BT470BG: c_int = 5;
pub const AVCOL_SPC_SMPTE170M: c_int = 6;
pub const AVCOL_SPC_BT2020_NCL: c_int = 9;
pub const AVCOL_SPC_BT2020_CL: c_int = 10;

// AVColorRange
pub const AVCOL_RANGE_UNSPECIFIED: c_int = 0;
pub const AVCOL_RANGE_MPEG: c_int = 1;
pub const AVCOL_RANGE_JPEG: c_int = 2;

// AVColorPrimaries
pub const AVCOL_PRI_BT709: c_int = 1;
pub const AVCOL_PRI_BT2020: c_int = 9;

// AVColorTransferCharacteristic
pub const AVCOL_TRC_BT709: c_int = 1;
pub const AVCOL_TRC_SMPTE2084: c_int = 16;
pub const AVCOL_TRC_ARIB_STD_B67: c_int = 18;
