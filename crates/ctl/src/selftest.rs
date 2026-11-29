//! `hevc4kctl selftest` —— 对微软规格的**协议合规**断言。
//!
//! 播放器不看日志，只看 HRESULT；所以这里逐条断言"非法调用返回什么"，
//! 以及必须暴露的接口/属性是否齐全。跑完打印 通过/失败 清单。
//!
//! 对应需求文档 §3.2（接口集合）、§3.3（属性）、§3.4（媒体类型）、
//! §9（协议合规测试）。

use windows::core::{GUID, Interface, Result as WinResult};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use hevcdecoder::guids::CLSID_HEVC4K_MFT;
use hevcdecoder::types;

pub fn run() -> i32 {
    let mut pass = 0u32;
    let mut fail = 0u32;
    let mut check = |name: &str, ok: bool, detail: String| {
        if ok {
            pass += 1;
            println!("  ok   {name}");
        } else {
            fail += 1;
            println!("  FAIL {name}  {detail}");
        }
    };

    let mft: IMFTransform = match unsafe {
        CoCreateInstance(&CLSID_HEVC4K_MFT, None, CLSCTX_INPROC_SERVER)
    } {
        Ok(m) => m,
        Err(e) => {
            println!("CoCreateInstance 失败（先 hevc4kctl register）: {e}");
            return 1;
        }
    };

    // ---- 必须暴露的接口（§3.2）----
    macro_rules! has {
        ($($t:ty),*) => {$({
            check(
                stringify!($t),
                mft.cast::<$t>().is_ok(),
                "QI 失败".to_string(),
            );
        })*};
    }
    has!(
        IMFTransform,
        IMFAttributes,
        IMFGetService,
        ICodecAPI,
        IMFRealTimeClient,
        IMFQualityAdvise,
        IMFQualityAdvise2,
        IMFRateControl,
        IMFRateSupport
    );

    // ---- 流数与流信息 ----
    let mut imin = 0u32;
    let mut imax = 0u32;
    let mut omin = 0u32;
    let mut omax = 0u32;
    unsafe { mft.GetStreamLimits(&mut imin, &mut imax, &mut omin, &mut omax) }.ok();
    check(
        "GetStreamLimits = 1/1/1/1",
        (imin, imax, omin, omax) == (1, 1, 1, 1),
        format!("{imin}/{imax}/{omin}/{omax}"),
    );

    let mut cin = 0u32;
    let mut cout = 0u32;
    unsafe { mft.GetStreamCount(&mut cin, &mut cout) }.ok();
    check(
        "GetStreamCount = 1/1",
        (cin, cout) == (1, 1),
        format!("{cin}/{cout}"),
    );

    let mut info = MFT_INPUT_STREAM_INFO::default();
    match unsafe { mft.GetInputStreamInfo(0, &mut info) } {
        Ok(()) => {
            let want = (MFT_INPUT_STREAM_WHOLE_SAMPLES.0
                | MFT_INPUT_STREAM_SINGLE_SAMPLE_PER_BUFFER.0) as u32;
            check(
                "GetInputStreamInfo 声明整包/一帧一包",
                info.dwFlags & want == want,
                format!("flags={:#x}", info.dwFlags),
            );
        }
        Err(e) => check("GetInputStreamInfo", false, e.message()),
    }

    match unsafe { mft.GetOutputStreamInfo(0) } {
        Ok(info) => {
            let want = MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32;
            check(
                "GetOutputStreamInfo 自己分配样本",
                info.dwFlags & want == want,
                format!("flags={:#x}", info.dwFlags),
            );
        }
        Err(e) => check("GetOutputStreamInfo", false, e.message()),
    }

    // 非法流号
    let mut junk = MFT_INPUT_STREAM_INFO::default();
    check(
        "GetInputStreamInfo(1) → MF_E_INVALIDSTREAMNUMBER",
        hr(unsafe { mft.GetInputStreamInfo(1, &mut junk) }) == MF_E_INVALIDSTREAMNUMBER,
        String::new(),
    );

    // ---- 输入类型模板（§3.1：HEVC + HEVC_ES）----
    let t0 = unsafe { mft.GetInputAvailableType(0, 0) }.ok();
    let t1 = unsafe { mft.GetInputAvailableType(0, 1) }.ok();
    let sub0 = t0.as_ref().and_then(types::read_subtype);
    let sub1 = t1.as_ref().and_then(types::read_subtype);
    check(
        "GetInputAvailableType(0) = HEVC",
        sub0 == Some(MFVideoFormat_HEVC),
        format!("{sub0:?}"),
    );
    check(
        "GetInputAvailableType(1) = HEVC_ES",
        sub1 == Some(MFVideoFormat_HEVC_ES),
        format!("{sub1:?}"),
    );
    check(
        "GetInputAvailableType(2) → MF_E_NO_MORE_TYPES",
        hr(unsafe { mft.GetInputAvailableType(0, 2) }) == MF_E_NO_MORE_TYPES,
        String::new(),
    );

    // ---- 未设类型时的非法调用 ----
    // 注意：Sample 为空时 E_INVALIDARG 优先，所以这里给一个真样本
    let dummy = dummy_sample();
    check(
        "ProcessInput 未设输入类型 → MF_E_TRANSFORM_TYPE_NOT_SET",
        hr(unsafe { mft.ProcessInput(0, dummy.as_ref(), 0) }) == MF_E_TRANSFORM_TYPE_NOT_SET,
        String::new(),
    );
    check(
        "ProcessInput(sample=NULL) → E_INVALIDARG",
        hr(unsafe { mft.ProcessInput(0, None, 0) }) == E_INVALIDARG_HR,
        String::new(),
    );
    check(
        "GetOutputAvailableType 未设输入类型 → MF_E_TRANSFORM_TYPE_NOT_SET",
        hr(unsafe { mft.GetOutputAvailableType(0, 0) }) == MF_E_TRANSFORM_TYPE_NOT_SET,
        String::new(),
    );

    // ---- 拒绝错误的输入类型 ----
    let audio = media_type(&MFMediaType_Audio, &MFAudioFormat_PCM, (0, 0), None);
    check(
        "SetInputType(音频) → MF_E_INVALIDMEDIATYPE",
        hr(unsafe { mft.SetInputType(0, audio.as_ref(), 0) }) == MF_E_INVALIDMEDIATYPE,
        String::new(),
    );

    let vp9 = media_type(&MFMediaType_Video, &MFVideoFormat_VP90, (1920, 1080), None);
    check(
        "SetInputType(VP9) → MF_E_INVALIDMEDIATYPE",
        hr(unsafe { mft.SetInputType(0, vp9.as_ref(), 0) }) == MF_E_INVALIDMEDIATYPE,
        String::new(),
    );

    // 太小（< 48x48）
    let tiny = media_type(&MFMediaType_Video, &MFVideoFormat_HEVC, (16, 16), None);
    check(
        "SetInputType(16x16) → MF_E_INVALIDMEDIATYPE",
        hr(unsafe { mft.SetInputType(0, tiny.as_ref(), 0) }) == MF_E_INVALIDMEDIATYPE,
        String::new(),
    );

    // Range Extension profile 必须拒绝
    let rext = media_type(
        &MFMediaType_Video,
        &MFVideoFormat_HEVC,
        (1920, 1080),
        Some(eAVEncH265VProfile_Main_444_10.0 as u32),
    );
    check(
        "SetInputType(4:4:4 profile) → MF_E_INVALIDMEDIATYPE",
        hr(unsafe { mft.SetInputType(0, rext.as_ref(), 0) }) == MF_E_INVALIDMEDIATYPE,
        String::new(),
    );

    // ---- 正常输入类型 ----
    let input = media_type(
        &MFMediaType_Video,
        &MFVideoFormat_HEVC,
        (1920, 1080),
        Some(eAVEncH265VProfile_Main_420_8.0 as u32),
    );
    check(
        "SetInputType(Main 8bit 1080p) 成功",
        unsafe { mft.SetInputType(0, input.as_ref(), 0) }.is_ok(),
        String::new(),
    );

    // ---- 输出类型（§3.4：四个颜色属性 + 正数 stride）----
    match unsafe { mft.GetOutputAvailableType(0, 0) } {
        Ok(mt) => {
            let subtype = types::read_subtype(&mt);
            check(
                "GetOutputAvailableType(0) 是 NV12 或 P010",
                subtype == Some(MFVideoFormat_NV12) || subtype == Some(MFVideoFormat_P010),
                format!("{subtype:?}"),
            );
            let size = types::read_frame_size(&mt);
            check(
                "输出类型带 MF_MT_FRAME_SIZE",
                size == Some((1920, 1080)),
                format!("{size:?}"),
            );
            let stride = unsafe { mt.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.unwrap_or(0) as i32;
            check(
                "MF_MT_DEFAULT_STRIDE 为正数",
                stride > 0,
                format!("stride={stride}"),
            );
            let mut missing = Vec::new();
            for (name, key) in [
                ("YUV_MATRIX", &MF_MT_YUV_MATRIX),
                ("NOMINAL_RANGE", &MF_MT_VIDEO_NOMINAL_RANGE),
                ("PRIMARIES", &MF_MT_VIDEO_PRIMARIES),
                ("TRANSFER_FUNCTION", &MF_MT_TRANSFER_FUNCTION),
            ] {
                if unsafe { mt.GetUINT32(key) }.is_err() {
                    missing.push(name);
                }
            }
            check(
                "输出类型写全四个颜色属性",
                missing.is_empty(),
                format!("缺: {missing:?}"),
            );

            // 错误的输出 subtype 必须拒绝
            let bad = media_type(&MFMediaType_Video, &MFVideoFormat_RGB32, (1920, 1080), None);
            check(
                "SetOutputType(RGB32) → MF_E_INVALIDMEDIATYPE",
                hr(unsafe { mft.SetOutputType(0, bad.as_ref(), 0) }) == MF_E_INVALIDMEDIATYPE,
                String::new(),
            );
            check(
                "SetOutputType(NV12/P010) 成功",
                unsafe { mft.SetOutputType(0, Some(&mt), 0) }.is_ok(),
                String::new(),
            );
        }
        Err(e) => check("GetOutputAvailableType", false, e.message()),
    }

    // ---- 输出状态与空输出 ----
    check(
        "GetOutputStatus 初始为 0",
        unsafe { mft.GetOutputStatus() }.map(|s| s == 0).unwrap_or(false),
        String::new(),
    );
    let mut status = 0u32;
    check(
        "ProcessOutput 无缓冲 → E_INVALIDARG",
        hr(unsafe { mft.ProcessOutput(0, &mut [], &mut status) }) == E_INVALIDARG_HR,
        String::new(),
    );
    let mut one = [MFT_OUTPUT_DATA_BUFFER::default()];
    check(
        "ProcessOutput 队列空 → MF_E_TRANSFORM_NEED_MORE_INPUT",
        hr(unsafe { mft.ProcessOutput(0, &mut one, &mut status) })
            == MF_E_TRANSFORM_NEED_MORE_INPUT,
        String::new(),
    );

    // ---- ICodecAPI（§3.3）----
    if let Ok(codec) = mft.cast::<ICodecAPI>() {
        for (name, guid) in [
            ("AVLowLatencyMode", CODECAPI_AVLowLatencyMode),
            ("AVDecNumWorkerThreads", CODECAPI_AVDecNumWorkerThreads),
            (
                "AVDecVideoThumbnailGenerationMode",
                CODECAPI_AVDecVideoThumbnailGenerationMode,
            ),
        ] {
            check(
                &format!("ICodecAPI::IsSupported({name})"),
                unsafe { codec.IsSupported(&guid) }.is_ok(),
                String::new(),
            );
        }
        let unknown = GUID::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888);
        check(
            "ICodecAPI::IsSupported(未知) 返回失败",
            unsafe { codec.IsSupported(&unknown) }.is_err(),
            String::new(),
        );
    }

    // ---- IMFRateSupport（§6.3 F14：0.5x~2x）----
    if let Ok(rate) = mft.cast::<IMFRateSupport>() {
        check(
            "RateSupport 支持 1.0x",
            unsafe { rate.IsRateSupported(false.into(), 1.0, std::ptr::null_mut()) }.is_ok(),
            String::new(),
        );
        let mut nearest = 0f32;
        let r = unsafe { rate.IsRateSupported(false.into(), 8.0, &mut nearest) };
        check(
            "RateSupport 拒绝 8.0x 并给出最近 2.0",
            r.is_err() && (nearest - 2.0).abs() < 0.01,
            format!("nearest={nearest}"),
        );
    }

    // ---- IMFAttributes（必须能看到 MF_SA_D3D11_AWARE）----
    if let Ok(attrs) = mft.cast::<IMFAttributes>() {
        check(
            "IMFAttributes 里有 MF_SA_D3D11_AWARE",
            unsafe { attrs.GetUINT32(&MF_SA_D3D11_AWARE) }.is_ok(),
            String::new(),
        );
    }

    // ---- 清空输入类型 ----
    check(
        "SetInputType(NULL) 清空成功",
        unsafe { mft.SetInputType(0, None, 0) }.is_ok(),
        String::new(),
    );
    check(
        "清空后 GetInputCurrentType → MF_E_TRANSFORM_TYPE_NOT_SET",
        hr(unsafe { mft.GetInputCurrentType(0) }) == MF_E_TRANSFORM_TYPE_NOT_SET,
        String::new(),
    );

    println!("\nselftest: {pass} 通过, {fail} 失败");
    if fail == 0 {
        0
    } else {
        1
    }
}

const E_INVALIDARG_HR: windows::core::HRESULT = windows::Win32::Foundation::E_INVALIDARG;

fn hr<T>(r: WinResult<T>) -> windows::core::HRESULT {
    match r {
        Ok(_) => windows::core::HRESULT(0),
        Err(e) => e.code(),
    }
}

/// 一个只装了几个字节的样本（够走到"未设输入类型"的检查）
fn dummy_sample() -> Option<IMFSample> {
    let buffer = unsafe { MFCreateMemoryBuffer(16) }.ok()?;
    let mut ptr = std::ptr::null_mut();
    unsafe {
        buffer.Lock(&mut ptr, None, None).ok()?;
        std::ptr::write_bytes(ptr, 0, 16);
        let _ = buffer.Unlock();
        buffer.SetCurrentLength(16).ok()?;
        let sample = MFCreateSample().ok()?;
        sample.AddBuffer(&buffer).ok()?;
        Some(sample)
    }
}

fn media_type(
    major: &GUID,
    subtype: &GUID,
    size: (u32, u32),
    profile: Option<u32>,
) -> Option<IMFMediaType> {
    let mt = unsafe { MFCreateMediaType() }.ok()?;
    unsafe {
        mt.SetGUID(&MF_MT_MAJOR_TYPE, major).ok()?;
        mt.SetGUID(&MF_MT_SUBTYPE, subtype).ok()?;
        if size.0 > 0 {
            mt.SetUINT64(&MF_MT_FRAME_SIZE, types::pack2(size.0, size.1))
                .ok()?;
        }
        if let Some(p) = profile {
            mt.SetUINT32(&MF_MT_MPEG2_PROFILE, p).ok()?;
        }
    }
    Some(mt)
}