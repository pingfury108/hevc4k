//! `MFTEnumEx` 封装：列出系统里所有 HEVC 解码器。

use windows::core::GUID;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

#[derive(Debug, Clone)]
pub struct MftInfo {
    pub name: String,
    pub clsid: GUID,
    /// `ActivateObject` 是否成功（DLL 能否加载、CLSID 是否正确）
    pub loads: bool,
    pub note: String,
}

fn type_info(major: GUID, subtype: GUID) -> MFT_REGISTER_TYPE_INFO {
    MFT_REGISTER_TYPE_INFO {
        guidMajorType: major,
        guidSubtype: subtype,
    }
}

/// 枚举 HEVC 解码 MFT。
///
/// `flags` 用 `MFT_ENUM_FLAG_ALL` 才能看到硬件/异步 MFT；
/// 默认枚举（`MFT_ENUM_FLAG_SYNCMFT`）看不到异步硬件解码器。
pub fn hevc_decoders(flags: MFT_ENUM_FLAG) -> Vec<MftInfo> {
    let inputs = [
        type_info(MFMediaType_Video, MFVideoFormat_HEVC),
        type_info(MFMediaType_Video, MFVideoFormat_HEVC_ES),
    ];
    let outputs = [
        type_info(MFMediaType_Video, MFVideoFormat_NV12),
        type_info(MFMediaType_Video, MFVideoFormat_P010),
    ];
    let mut out: Vec<MftInfo> = Vec::new();
    for i in &inputs {
        for o in &outputs {
            let mut acts: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            let r = unsafe {
                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_DECODER,
                    flags,
                    Some(i),
                    Some(o),
                    &mut acts,
                    &mut count,
                )
            };
            if r.is_err() || acts.is_null() {
                continue;
            }
            let slice = unsafe { std::slice::from_raw_parts(acts, count as usize) };
            for a in slice {
                let Some(a) = a else { continue };
                let clsid = unsafe { a.GetGUID(&MFT_TRANSFORM_CLSID_Attribute) }.unwrap_or_default();
                if out.iter().any(|m| m.clsid == clsid) {
                    continue;
                }
                let name = {
                    let mut buf = vec![0u16; 256];
                    let mut len = 0u32;
                    match unsafe {
                        a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, Some(&mut len))
                    } {
                        Ok(()) => String::from_utf16_lossy(&buf[..len.min(buf.len() as u32) as usize]),
                        Err(_) => String::new(),
                    }
                };
                let (loads, note) = match unsafe { a.ActivateObject::<IMFTransform>() } {
                    Ok(_) => (true, String::new()),
                    Err(e) => (false, e.message()),
                };
                out.push(MftInfo {
                    name,
                    clsid,
                    loads,
                    note,
                });
            }
            unsafe { CoTaskMemFree(Some(acts as *const _)) };
        }
    }
    out
}