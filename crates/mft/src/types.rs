//! 输入/输出 media type 的构造与解析。
//!
//! 输出类型必须把四个颜色属性写全（`MF_MT_YUV_MATRIX`、
//! `MF_MT_VIDEO_NOMINAL_RANGE`、`MF_MT_VIDEO_PRIMARIES`、
//! `MF_MT_TRANSFER_FUNCTION`），否则渲染器按默认值猜，10bit HDR 会发灰。

use hevc4k_decoder::ColorInfo;
use windows::core::{GUID, Result as WinResult};
use windows::Win32::Media::MediaFoundation::*;

use crate::ffi_err;

pub const MIN_W: u32 = 48;
pub const MIN_H: u32 = 48;
/// 声明能力上限（覆盖 8K 素材与超宽裁切），超出后由后端自动降级
pub const MAX_W: u32 = 8192;
pub const MAX_H: u32 = 4352;

pub fn pack2(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

pub fn unpack2(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

pub fn is_hevc(g: &GUID) -> bool {
    *g == MFVideoFormat_HEVC || *g == MFVideoFormat_HEVC_ES
}

pub fn is_nv12(g: &GUID) -> bool {
    *g == MFVideoFormat_NV12
}

pub fn is_p010(g: &GUID) -> bool {
    *g == MFVideoFormat_P010
}

pub fn subtype_name(g: &GUID) -> &'static str {
    if *g == MFVideoFormat_HEVC {
        "HEVC"
    } else if *g == MFVideoFormat_HEVC_ES {
        "HEVC_ES"
    } else if *g == MFVideoFormat_NV12 {
        "NV12"
    } else if *g == MFVideoFormat_P010 {
        "P010"
    } else {
        "?"
    }
}

/// 输入类型模板：`index` 0 = `MFVideoFormat_HEVC`，1 = `MFVideoFormat_HEVC_ES`
pub fn input_template(index: u32) -> WinResult<IMFMediaType> {
    let mt = unsafe { MFCreateMediaType()? };
    unsafe {
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        let subtype = match index {
            0 => MFVideoFormat_HEVC,
            1 => MFVideoFormat_HEVC_ES,
            _ => return Err(ffi_err(MF_E_NO_MORE_TYPES)),
        };
        mt.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    }
    Ok(mt)
}

/// 输出类型：写全尺寸、帧率、像素比、扫描方式、四个颜色属性和 stride。
pub fn output_template(
    w: u32,
    h: u32,
    fps: (u32, u32),
    p010: bool,
    color: ColorInfo,
    par: (u32, u32),
) -> WinResult<IMFMediaType> {
    let mt = unsafe { MFCreateMediaType()? };
    let subtype = if p010 {
        MFVideoFormat_P010
    } else {
        MFVideoFormat_NV12
    };
    unsafe {
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        mt.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        mt.SetUINT64(&MF_MT_FRAME_SIZE, pack2(w, h))?;
        mt.SetUINT64(&MF_MT_FRAME_RATE, pack2(fps.0.max(1), fps.1.max(1)))?;
        mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack2(par.0.max(1), par.1.max(1)))?;
        mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        mt.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;

        let (matrix, primaries, transfer, range) = mf_color(color, p010, h);
        mt.SetUINT32(&MF_MT_YUV_MATRIX, matrix)?;
        mt.SetUINT32(&MF_MT_VIDEO_PRIMARIES, primaries)?;
        mt.SetUINT32(&MF_MT_TRANSFER_FUNCTION, transfer)?;
        mt.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, range)?;

        // NV12 的 Y 行字节数就是宽；P010 是宽 * 2。负数或 0 会让画面上下错位。
        let stride = if p010 { w * 2 } else { w };
        mt.SetUINT32(&MF_MT_DEFAULT_STRIDE, stride)?;
    }
    Ok(mt)
}

/// FFmpeg 的颜色信息 → MF 的四个颜色属性；拿不到时按分辨率猜（HD 用 709，SD 用 601）。
fn mf_color(color: ColorInfo, p010: bool, height: u32) -> (u32, u32, u32, u32) {
    let hd = height >= 720;
    let matrix = match color.colorspace {
        5 | 6 => MFVideoTransferMatrix_BT601.0 as u32,
        9 | 10 => MFVideoTransferMatrix_BT2020_10.0 as u32,
        1 => MFVideoTransferMatrix_BT709.0 as u32,
        _ => {
            if hd {
                MFVideoTransferMatrix_BT709.0 as u32
            } else {
                MFVideoTransferMatrix_BT601.0 as u32
            }
        }
    };
    let primaries = match color.primaries {
        9 if p010 => MFVideoPrimaries_BT2020.0 as u32,
        _ => MFVideoPrimaries_BT709.0 as u32,
    };
    let transfer = match color.transfer {
        16 => MFVideoTransFunc_2084.0 as u32,
        18 => MFVideoTransFunc_HLG.0 as u32,
        _ => MFVideoTransFunc_709.0 as u32,
    };
    let range = match color.range {
        2 => MFNominalRange_0_255.0 as u32,
        _ => MFNominalRange_16_235.0 as u32,
    };
    (matrix, primaries, transfer, range)
}

/// 从输入类型里读颜色标签（MP4 解复用器会把 SPS 的 VUI 写进来）
pub fn color_from_input(mt: &IMFMediaType) -> ColorInfo {
    let get = |key: &GUID| unsafe { mt.GetUINT32(key).ok() };
    let mut c = ColorInfo::default();
    // MF 的枚举值和 FFmpeg 的不同名，这里做反查
    c.colorspace = match get(&MF_MT_YUV_MATRIX) {
        Some(m) if m == MFVideoTransferMatrix_BT601.0 as u32 => 6,
        Some(m) if m == MFVideoTransferMatrix_BT709.0 as u32 => 1,
        Some(m) if m == MFVideoTransferMatrix_BT2020_10.0 as u32 => 9,
        _ => 2,
    };
    c.primaries = match get(&MF_MT_VIDEO_PRIMARIES) {
        Some(p) if p == MFVideoPrimaries_BT2020.0 as u32 => 9,
        _ => 1,
    };
    c.transfer = match get(&MF_MT_TRANSFER_FUNCTION) {
        Some(t) if t == MFVideoTransFunc_2084.0 as u32 => 16,
        Some(t) if t == MFVideoTransFunc_HLG.0 as u32 => 18,
        _ => 1,
    };
    c.range = match get(&MF_MT_VIDEO_NOMINAL_RANGE) {
        Some(r) if r == MFNominalRange_0_255.0 as u32 => 2,
        _ => 1,
    };
    c
}

pub fn read_frame_size(mt: &IMFMediaType) -> Option<(u32, u32)> {
    let v = unsafe { mt.GetUINT64(&MF_MT_FRAME_SIZE).ok()? };
    let (w, h) = unpack2(v);
    (w > 0 && h > 0).then_some((w, h))
}

pub fn read_frame_rate(mt: &IMFMediaType) -> (u32, u32) {    match unsafe { mt.GetUINT64(&MF_MT_FRAME_RATE) } {
        Ok(v) => {
            let (num, den) = unpack2(v);
            if num > 0 && den > 0 {
                (num, den)
            } else {
                (30, 1)
            }
        }
        Err(_) => (30, 1),
    }
}

pub fn read_subtype(mt: &IMFMediaType) -> Option<GUID> {    unsafe { mt.GetGUID(&MF_MT_SUBTYPE).ok() }
}

/// 颜色信息是否"有明确值"（0/2 都是 unspecified）
pub fn color_is_specified(c: &ColorInfo) -> bool {
    let ok = |v: i32| v != 0 && v != 2;
    ok(c.colorspace) || ok(c.primaries) || ok(c.transfer)
}

/// 输入的像素宽高比（默认 1:1）
pub fn read_par(mt: &IMFMediaType) -> (u32, u32) {
    match unsafe { mt.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO) } {
        Ok(v) => {
            let (num, den) = unpack2(v);
            if num > 0 && den > 0 {
                (num, den)
            } else {
                (1, 1)
            }
        }
        Err(_) => (1, 1),
    }
}

/// 输入是否声明为长度前缀（`MF_NALU_LENGTH_SET`）
///
/// 这是客户端告诉我们"包里是 4 字节长度 + NALU"的官方方式；
/// 没有这个属性时我们靠嗅探（见 `hevc4k_core::nal`）。
pub fn declares_nalu_length(mt: &IMFMediaType) -> bool {
    unsafe { mt.GetUINT32(&MF_NALU_LENGTH_SET) }
        .map(|v| v != 0)
        .unwrap_or(false)
}

/// HEVC profile 白名单：Main / Main10 / Main Still Picture（都是 4:2:0）。
///
/// Range Extension（4:2:2 / 4:4:4 / 12bit）必须明确拒绝，
/// 否则会"解出错帧"而不是报错。
pub fn check_profile(mt: &IMFMediaType) -> Result<u32, &'static str> {
    let profile = match unsafe { mt.GetUINT32(&MF_MT_MPEG2_PROFILE) } {
        Ok(p) => p,
        Err(_) => return Ok(0),
    };
    match profile {
        0 | 1 => Ok(profile),                            // 未声明 / Main 4:2:0 8bit
        p if p == eAVEncH265VProfile_Main_420_10.0 as u32 => Ok(profile), // Main10
        p if p == eAVEncH265VProfile_MainStill_420_8.0 as u32 => Ok(profile),
        _ => Err("不支持的 HEVC profile（只支持 Main / Main10 / Main Still Picture，4:2:0）"),
    }
}

/// 输入声明的最小/最大尺寸校验（48x48 ~ 8192x4352）
pub fn size_in_range(w: u32, h: u32) -> bool {
    w >= MIN_W && h >= MIN_H
}

/// 声明能力上限之外（大于 MAX_*）：接受但由后端降级，绝不因此报错
pub fn size_over_declared(w: u32, h: u32) -> bool {
    w > MAX_W || h > MAX_H
}