//! `IMFTransform` 解码器实现（同步 MFT）。
//!
//! 状态机：`SetInputType` → `SetOutputType` → `ProcessInput`/`ProcessOutput`，
//! 非法调用一律返回明确的 HRESULT —— 播放器不看日志，只按 HRESULT 决定
//! "换下一个解码器"。

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use hevc4k_decoder::{ColorInfo, DecoderBackend, FfmpegBackend, Frame, FrameData, FrameMeta};
use hevc4k_ffmpeg::Ffmpeg;
use windows::core::{
    implement, Error as WinError, GUID, Interface, Ref, Result as WinResult, BOOL,
};
use windows::Win32::Foundation::{
    E_INVALIDARG, E_NOTIMPL, E_NOINTERFACE, E_POINTER, HANDLE, S_OK,
};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::System::Variant::VARIANT;

use hevc4k_ffmpeg::hlog;

use crate::guids::CLSID_HEVC4K_MFT;
use crate::{ffi_err, types, MF_E_PLUGIN_NOT_ENABLED};

/// 解码队列上限：超过就让客户端等（`MF_E_NOTACCEPTING`），别把内存吃满
const MAX_QUEUE: usize = 24;
const MAX_DRAIN_PER_CALL: usize = 8;
/// 攒包上限：超过就硬送，防止只有参数集时无限攒
const MAX_PENDING: usize = 4 * 1024 * 1024;

/// 挂在输出样本上的私有属性：值是持有 AVFrame 的 `IUnknown`。
const FRAME_KEEPALIVE_GUID: GUID = GUID::from_u128(0x2f6b8a41_7c3d_4e59_9b21_5d8e4a6c0f13);

struct State {
    in_type: Option<IMFMediaType>,
    /// 上一次成功设置的输入类型：`SetInputType(None)` 后如果又是同一类型，
    /// 可以复用已经打开的解码器，不必在每次 seek 时重开 FFmpeg + D3D11。
    cached_in_type: Option<IMFMediaType>,
    out_type: Option<IMFMediaType>,
    backend: Option<Box<dyn DecoderBackend>>,
    api: Option<Arc<Ffmpeg>>,
    queue: VecDeque<Frame>,
    threads: u32,
    /// 客户进程的 D3D 设备 + 设备管理器句柄
    hw: Option<std::sync::Arc<HwDevice>>,
    draining: bool,
    /// 首帧解出来的(是否 10bit, 颜色)，用于让客户端重新协商输出类型
    detected: Option<(bool, ColorInfo)>,
    prefer_p010: bool,
    frame_rate: (u32, u32),
    /// 输入的像素宽高比（输出类型要透传，否则非方形像素会变形）
    par: (u32, u32),
    /// 输入媒体类型里的颜色标签（来自容器，优先使用）
    input_color: ColorInfo,
    /// 解出来的帧尺寸（分辨率中途变化时用它重新协商输出类型）
    size_override: Option<(u32, u32)>,
    /// 已经为哪个尺寸发过 `MF_E_TRANSFORM_STREAM_CHANGE`（防止死循环）
    size_change_notified: Option<(u32, u32)>,
    low_latency: bool,
    /// NAL 打包格式（长度前缀的宽度 + hvcC 里的参数集）
    nal: hevc4k_core::nal::NalConfig,
    /// 攒着的 NALU（MF 可能把参数集单独成样本）
    pending: Vec<u8>,
    /// 下一个包要不要先注入 VPS/SPS/PPS（open / flush 之后为 true）
    need_params: bool,
    /// 客户端坚持的格式无法在显存里转 → 强制走软解
    force_cpu: bool,
    /// 队列上限（可被客户端用 MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT 调大）
    queue_cap: usize,
    queue_cap_fixed: bool,
    logged_bytes: bool,
    quality: MF_QUALITY_LEVEL,
    drop_mode: MF_QUALITY_DROP_MODE,
    rate: f32,
    produced: u64,
    /// 管线给出的输出范围下界；预卷时用它决定丢帧/跳非参考帧
    preroll_target: Option<i64>,
    preroll_skip: bool,
    seek_start: Option<Instant>,
    first_input_after_flush: bool,
    first_frame_after_flush: bool,
    first_output_after_flush: bool,
    after_flush_outputs: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            in_type: None,
            cached_in_type: None,
            out_type: None,
            backend: None,
            api: None,
            queue: VecDeque::new(),
            threads: 0,
            hw: None,
            draining: false,
            detected: None,
            prefer_p010: false,
            frame_rate: (30, 1),
            par: (1, 1),
            input_color: ColorInfo::default(),
            size_override: None,
            size_change_notified: None,
            low_latency: false,
            nal: hevc4k_core::nal::NalConfig::default(),
            pending: Vec::new(),
            need_params: true,
            force_cpu: false,
            queue_cap: MAX_QUEUE,
            queue_cap_fixed: false,
            logged_bytes: false,
            quality: MF_QUALITY_NORMAL,
            drop_mode: unsafe { std::mem::zeroed() },
            rate: 1.0,
            produced: 0,
            preroll_target: None,
            preroll_skip: false,
            seek_start: None,
            first_input_after_flush: true,
            first_frame_after_flush: true,
            first_output_after_flush: true,
            after_flush_outputs: 0,
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        // 先干掉后端与挂着的帧，再放设备（见 HwDevice::drop）
        drop_backend(self);
        self.queue.clear();
        self.hw = None;
    }
}

// 所有字段只在 `Mutex` 里访问；COM 接口的线程约束由 Media Foundation
// 保证（MFT 以 free-threaded 方式创建）。
unsafe impl Send for State {}

#[implement(
    IMFTransform,
    IMFAttributes,
    IMFGetService,
    ICodecAPI,
    IMFRealTimeClient,
    IMFQualityAdvise,
    IMFQualityAdvise2,
    IMFRateControl,
    IMFRateSupport
)]
pub struct DecoderMft {
    inner: Mutex<State>,
    /// 由 `MFCreateAttributes` 造的真对象；`GetAttributes()` 与 `IMFAttributes` 都转发它
    pub(crate) attributes: IMFAttributes,
}
impl DecoderMft {
    pub fn new() -> WinResult<Self> {
        let mut attrs: Option<IMFAttributes> = None;
        unsafe { MFCreateAttributes(&mut attrs, 4)? };
        let attributes = attrs.ok_or_else(|| WinError::from_hresult(E_POINTER))?;
        // DX11 感知：告诉顶层在这里可以走 D3D11 通路
        unsafe {
            attributes.SetUINT32(&MF_SA_D3D11_AWARE, 1)?;
        }
        Ok(Self {
            inner: Mutex::new(State::default()),
            attributes,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 打开解码后端（懒加载：第一次 ProcessInput 时才知道要多大的机器）
fn ensure_backend(st: &mut State) -> WinResult<()> {
    if st.backend.is_some() {
        return Ok(());
    }
    let api = match &st.api {
        Some(a) => a.clone(),
        None => {
            let dir = crate::runtime_dir()
                .ok_or_else(|| ffi_err(MF_E_PLUGIN_NOT_ENABLED))?;
            let api = Ffmpeg::load(&dir).map_err(|e| {
                hlog!("FFmpeg 加载失败: {e}");
                ffi_err(MF_E_PLUGIN_NOT_ENABLED)
            })?;
            api.set_log_level(if hevc4k_ffmpeg::log::enabled() { 24 } else { 16 });
            hlog!("FFmpeg {} 从 {} 加载", api.version_string(), dir.display());
            let api = Arc::new(api);
            st.api = Some(api.clone());
            api
        }
    };
    // 默认让 FFmpeg 直接使用 MF 的 D3D11 设备：解码纹理不出显存，4K resume
    // 时省掉每帧 GPU→CPU→GPU 的搬运。之前 NVIDIA 上崩溃的根因是自写
    // IMFDXGIBuffer 的生命周期/包装方式，已改为 MF 标准 DXGI buffer +
    // 样本属性托管 AVFrame。若某些驱动仍有问题，可设 HEVC4K_SHARED_HW=0
    // 退回“自建设备 + 下载到内存 + 上传”的兼容路径。
    //
    // x86 的 FFmpeg 构建目前过不了 `ctx->hw_device_ctx` 偏移自检，共享设备
    // 会退回软解；32 位继续走“自建设备硬解 + 下载/上传”。
    let shared_hw = cfg!(target_pointer_width = "64")
        && std::env::var_os("HEVC4K_SHARED_HW").map_or(true, |v| v != "0");
    let (device, lock, keep) = if st.force_cpu || !shared_hw {
        (None, None, None)
    } else {
        match st.hw.as_ref() {
            Some(hw) => (
                Some(hw.device_for_ffmpeg()),
                Some(hw.lock_callbacks()),
                Some(hw.clone() as hevc4k_decoder::ffmpeg_backend::KeepAlive),
            ),
            None => (None, None, None),
        }
    };
    let allow_own_hw = std::env::var_os("HEVC4K_FORCE_CPU").is_none();
    let backend = FfmpegBackend::open(api, device, lock, keep, allow_own_hw, st.threads).map_err(|e| {
        hlog!("后端打开失败: {e}");
        ffi_err(MF_E_PLUGIN_NOT_ENABLED)
    })?;
    hlog!("后端: {}", backend.describe());
    st.backend = Some(Box::new(backend));
    let target = st.preroll_target;
    if let Some(b) = st.backend.as_mut() {
        b.set_drop_before(target);
        if st.preroll_skip {
            b.set_skip_nonref(true);
        }
    }
    Ok(())
}

/// 释放后端（含解码器）。帧还活着时解码器不会真的销毁（见 `SharedDecoder`）。
fn drop_backend(st: &mut State) {
    st.backend = None;
}

fn drain(st: &mut State, max: usize) {
    let Some(backend) = st.backend.as_mut() else {
        return;
    };
    for _ in 0..max {
        if st.queue.len() >= st.queue_cap {
            break;
        }
        match backend.receive() {
            Ok(Some(frame)) => {
                if !st.first_frame_after_flush {
                    st.first_frame_after_flush = true;
                    if let Some(t0) = st.seek_start {
                        hlog!(
                            "seek: 首帧解码完成 +{}ms pts={}",
                            t0.elapsed().as_millis(),
                            frame.pts
                        );
                    }
                }
                if st.detected.is_none() {
                    st.detected = Some((frame.meta.p010, frame.meta.color));
                    hlog!(
                        "首帧 {}x{} p010={} color(spc={} range={} pri={} trc={})",
                        frame.meta.width,
                        frame.meta.height,
                        frame.meta.p010,
                        frame.meta.color.colorspace,
                        frame.meta.color.range,
                        frame.meta.color.primaries,
                        frame.meta.color.transfer
                    );
                }
                st.queue.push_back(frame);
            }
            Ok(None) => break,
            Err(e) => {
                hlog!("解码错误: {e}");
                break;
            }
        }
    }
}

/// 把内存里的 NV12/P010 上传到 MF 设备上的一张新纹理
fn upload_texture(
    hw: &std::sync::Arc<HwDevice>,
    meta: &FrameMeta,
    data: &[u8],
) -> WinResult<ID3D11Texture2D> {
    use windows::Win32::Graphics::Direct3D11::{
        ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
        D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC,
    };

    let stride = if meta.p010 { meta.width * 2 } else { meta.width };
    let y_size = (stride * meta.height) as usize;
    if data.len() < y_size {
        return Err(ffi_err(E_INVALIDARG));
    }
    let desc = D3D11_TEXTURE2D_DESC {
        Width: meta.width,
        Height: meta.height,
        MipLevels: 1,
        ArraySize: 1,
        Format: if meta.p010 {
            DXGI_FORMAT_P010
        } else {
            DXGI_FORMAT_NV12
        },
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };

    // NV12/P010 在 D3D11 里是两个 plane：plane0 = Y，plane1 = 交错的 UV
    let uv = &data[y_size..];
    let subs = [
        D3D11_SUBRESOURCE_DATA {
            pSysMem: data.as_ptr() as *const c_void,
            SysMemPitch: stride,
            SysMemSlicePitch: 0,
        },
        D3D11_SUBRESOURCE_DATA {
            pSysMem: uv.as_ptr() as *const c_void,
            SysMemPitch: stride,
            SysMemSlicePitch: 0,
        },
    ];
    let mut texture: Option<ID3D11Texture2D> = None;
    unsafe { hw.device.CreateTexture2D(&desc, Some(subs.as_ptr()), Some(&mut texture)) }?;
    texture.ok_or_else(|| WinError::from_hresult(E_POINTER))
}

/// 内存样本（不在 DXGI 模式时的输出）
fn memory_buffer(sample: &IMFSample, data: &[u8]) -> WinResult<()> {
    let buffer = unsafe { MFCreateMemoryBuffer(data.len() as u32)? };
    let mut ptr = std::ptr::null_mut();
    unsafe {
        buffer.Lock(&mut ptr, None, None)?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        let _ = buffer.Unlock();
        buffer.SetCurrentLength(data.len() as u32)?;
        sample.AddBuffer(&buffer)?;
    }
    Ok(())
}

fn sample_duration(st: &State) -> i64 {
    let (num, den) = st.frame_rate;
    if num == 0 {
        return 0;
    }
    10_000_000i64 * den as i64 / num as i64
}

fn same_media_type(a: &IMFMediaType, b: &IMFMediaType) -> bool {
    // IMFMediaType::IsEqual 返回哪些部分相等；四类都相等才算同一类型。
    let flags = unsafe { a.IsEqual(b) }.unwrap_or(0);
    flags & 0xF == 0xF
}

/// seek 预卷：目标前 1 秒开始恢复正常解码，目标前的输出帧由后端丢弃。
fn apply_preroll(st: &mut State, pts: i64) {
    let Some(target) = st.preroll_target else {
        return;
    };
    let threshold = target.saturating_sub(10_000_000);
    if st.preroll_skip {
        if pts >= threshold {
            st.preroll_skip = false;
            if let Some(b) = st.backend.as_mut() {
                b.set_skip_nonref(false);
            }
            hlog!("预卷结束：跳过非参考帧=false pts={pts} target={target}");
        }
    } else if pts < threshold {
        st.preroll_skip = true;
        if let Some(b) = st.backend.as_mut() {
            b.set_skip_nonref(true);
        }
        hlog!("预卷开始：跳过非参考帧=true pts={pts} target={target}");
    }
}

/// 造一个输出样本
fn make_sample(st: &mut State, frame: Frame) -> WinResult<IMFSample> {
    let sample = unsafe { MFCreateSample()? };
    let meta = frame.meta;
    let pts = frame.pts;
    match frame.data {
        FrameData::Cpu { data, .. } => {
            // 客户端在 DXGI 模式（给过 D3D manager）时，只接受显存样本。
            // FFmpeg 可能在 hwaccel 初始化失败后自己回退软解，这里把软解帧
            // 上传到自己创建的纹理上，保证下游拿到的是 IMFDXGIBuffer。
            if let Some(hw) = st.hw.clone() {
                let t0 = Instant::now();
                match upload_texture(&hw, &meta, &data) {
                    Ok(texture) => {
                        if std::env::var_os("HEVC4K_PERF").is_some() {
                            hlog!("perf upload pts={pts} {}us", t0.elapsed().as_micros());
                        }
                        // 纹理由我们自己持有，交给 MF 的 DXGI buffer 即可；
                        // 不把简单上传路径也塞进自定义 buffer。
                        let buffer = unsafe {
                            MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &texture, 0, false)
                        }?;
                        unsafe { sample.AddBuffer(&buffer)? };
                    }
                    Err(e) => {
                        hlog!("上传纹理失败，退回内存样本: {e}");
                        memory_buffer(&sample, &data)?;
                    }
                }
            } else {
                memory_buffer(&sample, &data)?;
            }
        }
        FrameData::D3d11 {
            texture,
            slice,
            _hold,
        } => {
            let texture = unsafe { ID3D11Texture2D::from_raw_borrowed(&texture) }
                .ok_or_else(|| WinError::from_hresult(E_POINTER))?
                .clone();
            let buffer = unsafe {
                MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &texture, slice, false)
            }?;
            unsafe { sample.AddBuffer(&buffer)? };
            // 标准 DXGI buffer 不持有 FFmpeg 的 AVFrame；把帧池的引用
            // 挂到样本上，样本释放前纹理不会被解码器复用。
            let keep = crate::dxgi::FrameKeepAlive::new(_hold);
            unsafe { sample.SetUnknown(&FRAME_KEEPALIVE_GUID, &keep)? };
        }
    }
    unsafe {
        sample.SetSampleTime(frame.pts)?;
        sample.SetSampleDuration(sample_duration(st))?;
    }
    st.produced += 1;
    Ok(sample)
}

fn read_out_p010(mt: &IMFMediaType) -> bool {
    types::read_subtype(mt).map(|g| types::is_p010(&g)).unwrap_or(false)
}

fn out_size(mt: &IMFMediaType) -> Option<(u32, u32)> {
    types::read_frame_size(mt)
}

/// 从输入媒体类型里读 `MF_MT_MPEG_SEQUENCE_HEADER`（hvcC），
/// 拿不到就按 4 字节长度前缀、无参数集处理（FFmpeg 会从码流里自己找）。
fn read_nal_config(mt: &IMFMediaType) -> hevc4k_core::nal::NalConfig {
    let nalu_length = types::declares_nalu_length(mt);
    let size = match unsafe { mt.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) } {
        Ok(n) if n > 23 => n as usize,
        _ => {
            hlog!(
                "输入类型没有 MPEG_SEQUENCE_HEADER；NAL 长度前缀声明={nalu_length}，按 4 字节长度前缀处理"
            );
            return hevc4k_core::nal::NalConfig::default();
        }
    };
    let mut buf = vec![0u8; size];
    if unsafe { mt.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut buf, None) }.is_err() {
        return hevc4k_core::nal::NalConfig::default();
    }
    match hevc4k_core::nal::parse_hvcc(&buf) {
        Some(cfg) => {
            hlog!(
                "hvcC: 长度宽度={} 参数集={} 字节",
                cfg.length_size,
                cfg.params.len()
            );
            cfg
        }
        None => {
            hlog!("hvcC 解析失败（{size} 字节），按 4 字节长度前缀处理");
            hevc4k_core::nal::NalConfig::default()
        }
    }
}

/// 把一个帧变成一个输出样本交给客户端
fn finish_output(
    st: &mut State,
    frame: Frame,
    poutputsamples: *mut MFT_OUTPUT_DATA_BUFFER,
    pdwstatus: *mut u32,
) -> WinResult<()> {
    let sample = make_sample(st, frame)?;
    st.after_flush_outputs += 1;
    if !st.first_output_after_flush {
        st.first_output_after_flush = true;
        if let Some(t0) = st.seek_start {
            hlog!(
                "seek: 首个输出样本交给 MF +{}ms",
                t0.elapsed().as_millis()
            );
        }
    }
    if std::env::var_os("HEVC4K_SEEK_TRACE").is_some() && st.after_flush_outputs <= 200 {
        if let Some(t0) = st.seek_start {
            let pts = unsafe { sample.GetSampleTime() }.unwrap_or(0);
            hlog!(
                "seek 输出#{} +{}ms pts={pts}",
                st.after_flush_outputs,
                t0.elapsed().as_millis()
            );
        }
    }
    unsafe {
        std::ptr::write(
            &mut (*poutputsamples).pSample,
            std::mem::ManuallyDrop::new(Some(sample)),
        );
        (*poutputsamples).dwStatus = 0;
        *pdwstatus = 0;
    }
    Ok(())
}

impl IMFTransform_Impl for DecoderMft_Impl {
    fn GetStreamLimits(
        &self,
        pdwinputminimum: *mut u32,
        pdwinputmaximum: *mut u32,
        pdwoutputminimum: *mut u32,
        pdwoutputmaximum: *mut u32,
    ) -> WinResult<()> {
        unsafe {
            *pdwinputminimum = 1;
            *pdwinputmaximum = 1;
            *pdwoutputminimum = 1;
            *pdwoutputmaximum = 1;
        }
        Ok(())
    }

    fn GetStreamCount(&self, pcinputstreams: *mut u32, pcoutputstreams: *mut u32) -> WinResult<()> {
        unsafe {
            *pcinputstreams = 1;
            *pcoutputstreams = 1;
        }
        Ok(())
    }

    fn GetStreamIDs(
        &self,
        _dwinputidarraysize: u32,
        _pdwinputids: *mut u32,
        _dwoutputidarraysize: u32,
        _pdwoutputids: *mut u32,
    ) -> WinResult<()> {
        // 单流 MFT 用隐式 ID，按文档返回 E_NOTIMPL
        Err(E_NOTIMPL.into())
    }

    fn GetInputStreamInfo(
        &self,
        dwinputstreamid: u32,
        pstreaminfo: *mut MFT_INPUT_STREAM_INFO,
    ) -> WinResult<()> {
        if dwinputstreamid != 0 {
            return Err(ffi_err(MF_E_INVALIDSTREAMNUMBER));
        }
        if pstreaminfo.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *pstreaminfo = MFT_INPUT_STREAM_INFO {
                hnsMaxLatency: 0,
                dwFlags: (MFT_INPUT_STREAM_WHOLE_SAMPLES.0
                    | MFT_INPUT_STREAM_SINGLE_SAMPLE_PER_BUFFER.0) as u32,
                cbSize: 0,
                cbMaxLookahead: 0,
                cbAlignment: 0,
            };
        }
        Ok(())
    }

    fn GetOutputStreamInfo(&self, dwoutputstreamid: u32) -> WinResult<MFT_OUTPUT_STREAM_INFO> {
        if dwoutputstreamid != 0 {
            return Err(ffi_err(MF_E_INVALIDSTREAMNUMBER));
        }
        Ok(MFT_OUTPUT_STREAM_INFO {
            dwFlags: (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32,
            cbSize: 0,
            cbAlignment: 0,
        })
    }

    fn GetAttributes(&self) -> WinResult<IMFAttributes> {
        Ok(self.attributes.clone())
    }

    fn GetInputStreamAttributes(&self, _dwinputstreamid: u32) -> WinResult<IMFAttributes> {
        Err(E_NOTIMPL.into())
    }

    fn GetOutputStreamAttributes(&self, _dwoutputstreamid: u32) -> WinResult<IMFAttributes> {
        Err(E_NOTIMPL.into())
    }

    fn DeleteInputStream(&self, _dwstreamid: u32) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn AddInputStreams(&self, _cstreams: u32, _adwstreamids: *const u32) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetInputAvailableType(
        &self,
        dwinputstreamid: u32,
        dwtypeindex: u32,
    ) -> WinResult<IMFMediaType> {
        if dwinputstreamid != 0 {
            return Err(ffi_err(MF_E_INVALIDSTREAMNUMBER));
        }
        types::input_template(dwtypeindex)
    }

    fn GetOutputAvailableType(
        &self,
        dwoutputstreamid: u32,
        dwtypeindex: u32,
    ) -> WinResult<IMFMediaType> {
        if dwoutputstreamid != 0 {
            return Err(ffi_err(MF_E_INVALIDSTREAMNUMBER));
        }
        let st = self.lock();
        let in_type = st
            .in_type
            .as_ref()
            .ok_or_else(|| ffi_err(MF_E_TRANSFORM_TYPE_NOT_SET))?;
        let (w, h) = match st.size_override {
            Some(s) => s,
            None => types::read_frame_size(in_type).unwrap_or((1920, 1080)),
        };
        let fps = types::read_frame_rate(in_type);
        let (p010, detected_color) = match st.detected {
            Some((p010, color)) => (p010, color),
            None => (st.prefer_p010, types::color_from_input(in_type)),
        };
        // 容器（MP4 的 colr atom）里的颜色标签比码流 VUI 更靠谱：
        // 输入类型给了明确值就用它，否则用解码器从 SPS 读到的值。
        let color = if types::color_is_specified(&st.input_color) {
            st.input_color
        } else {
            detected_color
        };
        let want_p010 = match dwtypeindex {
            0 => p010,
            1 => !p010,
            _ => return Err(ffi_err(MF_E_NO_MORE_TYPES)),
        };
        types::output_template(w, h, fps, want_p010, color, st.par)
    }

    fn SetInputType(
        &self,
        dwinputstreamid: u32,
        ptype: Ref<IMFMediaType>,
        _dwflags: u32,
    ) -> WinResult<()> {
        if dwinputstreamid != 0 {
            return Err(ffi_err(MF_E_INVALIDSTREAMNUMBER));
        }
        let mut st = self.lock();
        match ptype.as_ref() {
            None => {
                // 先保留旧类型和后端：MediaEngine 在 seek 时经常先 SetInputType(None)
                // 再设置同一个类型；如果直接 drop，就会重开 FFmpeg/D3D11。
                if let Some(old) = st.in_type.take() {
                    st.cached_in_type = Some(old);
                }
                st.queue.clear();
                st.pending.clear();
                st.detected = None;
                st.need_params = true;
                st.preroll_skip = false;
                if let Some(b) = st.backend.as_mut() {
                    b.set_skip_nonref(false);
                }
                Ok(())
            }
            Some(mt) => {
                let major = unsafe { mt.GetGUID(&MF_MT_MAJOR_TYPE) }.unwrap_or_default();
                if major != MFMediaType_Video {
                    return Err(ffi_err(MF_E_INVALIDMEDIATYPE));
                }
                let subtype = unsafe { mt.GetGUID(&MF_MT_SUBTYPE) }
                    .map_err(|_| ffi_err(MF_E_INVALIDMEDIATYPE))?;
                if !types::is_hevc(&subtype) {
                    return Err(ffi_err(MF_E_INVALIDMEDIATYPE));
                }
                if let Some((w, h)) = types::read_frame_size(mt) {
                    if !types::size_in_range(w, h) {
                        hlog!("输入尺寸 {w}x{h} 小于最小值 {}x{}", types::MIN_W, types::MIN_H);
                        return Err(ffi_err(MF_E_INVALIDMEDIATYPE));
                    }
                    if types::size_over_declared(w, h) {
                        hlog!("输入尺寸 {w}x{h} 超出声明上限，仍然接受（硬解失败就退软解）");
                    }
                }
                // 交错信号：HEVC 基本都是逐行；声明交错的只记一笔（输出仍写 Progressive）
                if let Ok(mode) = unsafe { mt.GetUINT32(&MF_MT_INTERLACE_MODE) } {
                    if mode != MFVideoInterlace_Progressive.0 as u32 {
                        hlog!("输入声明交错模式 {mode}，按逐行处理");
                    }
                }
                // Range Extension（4:2:2 / 4:4:4 / 12bit）必须明确拒绝，
                // 否则会解出错帧而不是报错
                types::check_profile(mt).map_err(|why| {
                    hlog!("拒绝输入类型: {why}");
                    ffi_err(MF_E_INVALIDMEDIATYPE)
                })?;
                let same = st
                    .in_type
                    .as_ref()
                    .or(st.cached_in_type.as_ref())
                    .is_some_and(|old| same_media_type(mt, old));
                if same && st.backend.is_some() {
                    st.in_type = Some(mt.clone());
                    st.cached_in_type = Some(mt.clone());
                    st.size_override = None;
                    st.size_change_notified = None;
                    st.need_params = true;
                    st.logged_bytes = false;
                    st.queue.clear();
                    st.pending.clear();
                    st.preroll_skip = false;
                    let target = st.preroll_target;
                    if let Some(b) = st.backend.as_mut() {
                        b.set_skip_nonref(false);
                        b.set_drop_before(target);
                    }
                    hlog!("SetInputType 相同，复用已打开的解码器");
                    return Ok(());
                }
                st.frame_rate = types::read_frame_rate(mt);
                st.par = types::read_par(mt);
                st.input_color = types::color_from_input(mt);
                hlog!(
                    "输入颜色标签: spc={} range={} pri={} trc={}（已声明={}）",
                    st.input_color.colorspace,
                    st.input_color.range,
                    st.input_color.primaries,
                    st.input_color.transfer,
                    types::color_is_specified(&st.input_color)
                );
                st.size_override = None;
                st.size_change_notified = None;
                st.nal = read_nal_config(mt);
                st.need_params = true;
                st.logged_bytes = false;
                st.force_cpu = false;
                st.in_type = Some(mt.clone());
                st.cached_in_type = Some(mt.clone());
                st.backend = None;
                st.preroll_target = None;
                st.preroll_skip = false;
                st.queue.clear();
                st.pending.clear();
                st.detected = None;
                hlog!(
                    "SetInputType {} {}x{} @{}/{}",
                    types::subtype_name(&subtype),
                    types::read_frame_size(mt).map(|s| s.0).unwrap_or(0),
                    types::read_frame_size(mt).map(|s| s.1).unwrap_or(0),
                    st.frame_rate.0,
                    st.frame_rate.1
                );
                Ok(())
            }
        }
    }

    fn SetOutputType(
        &self,
        dwoutputstreamid: u32,
        ptype: Ref<IMFMediaType>,
        _dwflags: u32,
    ) -> WinResult<()> {
        if dwoutputstreamid != 0 {
            return Err(ffi_err(MF_E_INVALIDSTREAMNUMBER));
        }
        let mut st = self.lock();
        match ptype.as_ref() {
            None => {
                st.out_type = None;
                Ok(())
            }
            Some(mt) => {
                let subtype = unsafe { mt.GetGUID(&MF_MT_SUBTYPE) }
                    .map_err(|_| ffi_err(MF_E_INVALIDMEDIATYPE))?;
                if !types::is_nv12(&subtype) && !types::is_p010(&subtype) {
                    return Err(ffi_err(MF_E_INVALIDMEDIATYPE));
                }
                hlog!("SetOutputType {}", types::subtype_name(&subtype));
                st.out_type = Some(mt.clone());
                Ok(())
            }
        }
    }

    fn GetInputCurrentType(&self, dwinputstreamid: u32) -> WinResult<IMFMediaType> {
        if dwinputstreamid != 0 {
            return Err(ffi_err(MF_E_INVALIDSTREAMNUMBER));
        }
        self.lock()
            .in_type
            .clone()
            .ok_or_else(|| ffi_err(MF_E_TRANSFORM_TYPE_NOT_SET))
    }

    fn GetOutputCurrentType(&self, dwoutputstreamid: u32) -> WinResult<IMFMediaType> {
        if dwoutputstreamid != 0 {
            return Err(ffi_err(MF_E_INVALIDSTREAMNUMBER));
        }
        self.lock()
            .out_type
            .clone()
            .ok_or_else(|| ffi_err(MF_E_TRANSFORM_TYPE_NOT_SET))
    }

    fn GetInputStatus(&self, dwinputstreamid: u32) -> WinResult<u32> {
        if dwinputstreamid != 0 {
            return Err(ffi_err(MF_E_INVALIDSTREAMNUMBER));
        }
        let st = self.lock();
        if st.in_type.is_some() && st.queue.len() < st.queue_cap {
            Ok(MFT_INPUT_STATUS_ACCEPT_DATA.0 as u32)
        } else {
            Ok(0)
        }
    }

    fn GetOutputStatus(&self) -> WinResult<u32> {
        let st = self.lock();
        if st.queue.is_empty() {
            Ok(0)
        } else {
            Ok(MFT_OUTPUT_STATUS_SAMPLE_READY.0 as u32)
        }
    }

    fn SetOutputBounds(&self, hnslowerbound: i64, hnsupperbound: i64) -> WinResult<()> {
        let mut st = self.lock();
        let target = (hnslowerbound > 0).then_some(hnslowerbound);
        if st.preroll_target != target {
            hlog!(
                "SetOutputBounds lower={hnslowerbound} upper={hnsupperbound} → 预卷目标={target:?}"
            );
            st.preroll_target = target;
            st.preroll_skip = false;
            if let Some(b) = st.backend.as_mut() {
                b.set_skip_nonref(false);
                b.set_drop_before(target);
            }
        } else {
            hlog!("SetOutputBounds lower={hnslowerbound} upper={hnsupperbound}（未变化）");
        }
        Ok(())
    }

    fn ProcessEvent(
        &self,
        _dwinputstreamid: u32,
        _pevent: Ref<IMFMediaEvent>,
    ) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn ProcessMessage(&self, emessage: MFT_MESSAGE_TYPE, ulparam: usize) -> WinResult<()> {
        // NOTIFY_* 每帧都来，不刷日志；其余命令（FLUSH/DRAIN/MARKER…）都记。
        if emessage.0 < 0x1000_0000 {
            hlog!("ProcessMessage {:?} param={:#x}", emessage.0, ulparam);
        }
        let mut st = self.lock();
        if emessage == MFT_MESSAGE_SET_D3D_MANAGER {
            return set_d3d_manager(&mut st, ulparam);
        }
        if emessage == MFT_MESSAGE_COMMAND_FLUSH {
            hlog!("ProcessMessage FLUSH");
            let target = st.preroll_target;
            if let Some(b) = st.backend.as_mut() {
                b.flush();
                b.set_skip_nonref(false);
                b.set_drop_before(target);
            }
            st.queue.clear();
            st.pending.clear();
            st.draining = false;
            st.need_params = true;
            st.preroll_skip = false;
            st.seek_start = Some(Instant::now());
            st.first_input_after_flush = false;
            st.first_frame_after_flush = false;
            st.first_output_after_flush = false;
            st.after_flush_outputs = 0;
            return Ok(());
        }
        if emessage == MFT_MESSAGE_COMMAND_DRAIN {
            hlog!("ProcessMessage DRAIN");
            st.draining = true;
            let leftover = std::mem::take(&mut st.pending);
            if let Some(b) = st.backend.as_mut() {
                if !leftover.is_empty() {
                    let _ = b.send(&leftover, 0);
                }
                // 空包让解码器把缓存的帧吐出来
                let _ = b.send(&[], 0);
            }
            let cap = st.queue_cap.max(MAX_DRAIN_PER_CALL);
            drain(&mut st, cap);
            return Ok(());
        }
        if emessage == MFT_MESSAGE_NOTIFY_START_OF_STREAM {
            st.draining = false;
        }
        Ok(())
    }

    fn ProcessInput(
        &self,
        dwinputstreamid: u32,
        psample: Ref<IMFSample>,
        _dwflags: u32,
    ) -> WinResult<()> {
        if dwinputstreamid != 0 {
            return Err(ffi_err(MF_E_INVALIDSTREAMNUMBER));
        }
        let sample = psample
            .ok()
            .map_err(|_| WinError::from_hresult(E_INVALIDARG))?;
        let mut st = self.lock();
        if st.in_type.is_none() {
            return Err(ffi_err(MF_E_TRANSFORM_TYPE_NOT_SET));
        }
        if !st.queue_cap_fixed {
            // 客户端可以要求"至少能存这么多帧"（MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT）
            st.queue_cap = unsafe { self.attributes.GetUINT32(&MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT) }
                .map(|v| (v as usize).clamp(4, 64))
                .unwrap_or(MAX_QUEUE);
            st.queue_cap_fixed = true;
            hlog!("输出队列上限 = {}", st.queue_cap);
        }
        if st.queue.len() >= st.queue_cap {
            return Err(ffi_err(MF_E_NOTACCEPTING));
        }

        // MF 的样本可能是多个 buffer 拼起来的（起始码、切片数据分开放）。
        // 只读 buffer 0 会只拿到 4 字节起始码 —— 这是最容易踩的坑。
        let count = unsafe { sample.GetBufferCount()? };
        let mut raw: Vec<u8> = Vec::with_capacity(1024);
        for i in 0..count {
            let buffer = unsafe { sample.GetBufferByIndex(i)? };
            let len = unsafe { buffer.GetCurrentLength()? };
            if len == 0 {
                continue;
            }
            let mut ptr = std::ptr::null_mut();
            unsafe { buffer.Lock(&mut ptr, None, None)? };
            if ptr.is_null() {
                unsafe {
                    let _ = buffer.Unlock();
                }
                continue;
            }
            raw.extend_from_slice(unsafe { std::slice::from_raw_parts(ptr, len as usize) });
            unsafe {
                let _ = buffer.Unlock();
            }
        }
        let len = raw.len();
        let pts = unsafe { sample.GetSampleTime() }.unwrap_or(0);

        if !st.first_input_after_flush {
            st.first_input_after_flush = true;
            if let Some(t0) = st.seek_start {
                hlog!(
                    "seek: 首个输入包 +{}ms pts={pts}",
                    t0.elapsed().as_millis()
                );
            }
        }

        if len == 0 {
            return Ok(());
        }
        if !st.logged_bytes {
            st.logged_bytes = true;
            let hex: String = raw
                .iter()
                .take(16)
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(" ");
            hlog!(
                "首个输入包 {len} 字节，前 16 字节: {hex}，长度宽度={}，参数集 {} 字节",
                st.nal.length_size,
                st.nal.params.len()
            );
        }

        // MF 可能把 VPS/SPS/PPS 拆成单独的样本，先攒到出现切片再一起送
        let au = hevc4k_core::nal::prepare(&raw, &st.nal, st.need_params);
        let has_vcl = hevc4k_core::nal::contains_vcl(&au);
        st.pending.extend_from_slice(&au);
        if st.pending.len() < 512 * 1024 || st.queue.len() == 0 {
            static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n < 12 {
                let hex: String = raw
                    .iter()
                    .take(24)
                    .map(|b| format!("{b:02x}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                hlog!(
                    "输入#{n}: {len} 字节 nal={:?} vcl={has_vcl} pending={} raw=[{hex}]",
                    hevc4k_core::nal::first_type(&au),
                    st.pending.len()
                );
            }
        }
        if !has_vcl && st.pending.len() < MAX_PENDING {
            return Ok(());
        }
        let packet = std::mem::take(&mut st.pending);
        hlog!("送包 {} 字节 vcl={has_vcl} pts={pts}", packet.len());
        let take_params = st.need_params;
        let result = ensure_backend(&mut st).and_then(|_| {
            apply_preroll(&mut st, pts);
            st.backend
                .as_mut()
                .expect("backend 已创建")
                .send(&packet, pts)
                .map_err(|e| {
                    hlog!("送包失败（{} 字节）: {e}", packet.len());
                    ffi_err(MF_E_INVALIDSTREAMNUMBER)
                })
        });
        if result.is_ok() && take_params {
            st.need_params = false;
        }
        result?;
        drain(&mut st, MAX_DRAIN_PER_CALL);
        Ok(())
    }

    fn ProcessOutput(
        &self,
        _dwflags: u32,
        coutputbuffercount: u32,
        poutputsamples: *mut MFT_OUTPUT_DATA_BUFFER,
        pdwstatus: *mut u32,
    ) -> WinResult<()> {
        if poutputsamples.is_null() || pdwstatus.is_null() {
            return Err(E_POINTER.into());
        }
        if coutputbuffercount != 1 {
            return Err(E_INVALIDARG.into());
        }
        let mut st = self.lock();
        let out_type = st
            .out_type
            .clone()
            .ok_or_else(|| ffi_err(MF_E_TRANSFORM_TYPE_NOT_SET))?;

        if st.queue.is_empty() {
            drain(&mut st, MAX_DRAIN_PER_CALL);
        }
        let Some(frame) = st.queue.pop_front() else {
            return Err(ffi_err(MF_E_TRANSFORM_NEED_MORE_INPUT));
        };

        // 分辨率中途变化：已经协商的输出尺寸跟帧不符时，按规格请客户端重新协商。
        // 每个尺寸只请求一次，避免 STREAM_CHANGE 死循环。
        // 注意：编码高度是 CTU 对齐的（1080 → 1088），与输出类型的显示高度
        // 差几行是正常的，不算分辨率变化。
        if let Some((ow, oh)) = out_size(&out_type) {
            let (fw, fh) = (frame.meta.width, frame.meta.height);
            let same = fw == ow && fh.abs_diff(oh) <= 64;
            if !same {
                if st.size_change_notified != Some((fw, fh)) {
                    hlog!(
                        "分辨率变化 {ow}x{oh} → {fw}x{fh}，请求重新协商输出类型"
                    );
                    st.size_change_notified = Some((fw, fh));
                    st.size_override = Some((fw, fh));
                    st.prefer_p010 = frame.meta.p010;
                    st.detected = Some((frame.meta.p010, frame.meta.color));
                    st.queue.clear();
                    return Err(ffi_err(MF_E_TRANSFORM_STREAM_CHANGE));
                }
                // 客户端不接受新尺寸：丢掉这帧，别把错尺寸的样本发出去
                hlog!("客户端拒绝新尺寸 {fw}x{fh}，丢弃该帧");
                return Err(ffi_err(MF_E_TRANSFORM_NEED_MORE_INPUT));
            }
        }

        // 首帧告诉我们的位深/颜色可能和已协商的 subtype 不一致。
        // 这里不发 MF_E_TRANSFORM_STREAM_CHANGE —— SourceReader 不一定配合，
        // 而且它会把"重新协商"变成死循环。直接按客户端要的格式转。
        let want_p010 = read_out_p010(&out_type);
        if frame.meta.p010 != want_p010 {
            match frame.data {
                FrameData::Cpu { data, stride } => {
                    let meta = frame.meta;
                    let converted = if meta.p010 {
                        hevc4k_core::depth::p010_to_nv12(&data)
                    } else {
                        hevc4k_core::depth::nv12_to_p010(&data)
                    };
                    let stride = if meta.p010 { stride / 2 } else { stride * 2 };
                    hlog!(
                        "位深转换（CPU）：p010={} → p010={}",
                        meta.p010,
                        !meta.p010
                    );
                    let frame = Frame {
                        meta: FrameMeta {
                            p010: !meta.p010,
                            ..meta
                        },
                        pts: frame.pts,
                        data: FrameData::Cpu {
                            data: converted,
                            stride,
                        },
                    };
                    return finish_output(&mut st, frame, poutputsamples, pdwstatus);
                }
                FrameData::D3d11 { .. } => {
                    // 显存里的帧没法在 CPU 上转：改走软解，后面的帧自然就对了
                    hlog!(
                        "客户端要的位深 p010={} 与硬解帧 p010={} 不一致 → 改用软解",
                        want_p010,
                        frame.meta.p010
                    );
                    drop_backend(&mut st);
                    st.queue.clear();
                    st.pending.clear();
                    st.force_cpu = true;
                    return Err(ffi_err(MF_E_TRANSFORM_NEED_MORE_INPUT));
                }
            }
        }
        finish_output(&mut st, frame, poutputsamples, pdwstatus)
    }
}

/// `MFT_MESSAGE_SET_D3D_MANAGER`：拿到客户进程的 D3D11 设备，
/// 之后解码就直接落在它上面（零拷贝的前提）。
fn set_d3d_manager(st: &mut State, ulparam: usize) -> WinResult<()> {
    if std::env::var_os("HEVC4K_FORCE_CPU").is_some() {
        hlog!("HEVC4K_FORCE_CPU：忽略 D3D manager，保持软解");
        return Ok(());
    }
    // 默认用硬解；出问题时可用 HEVC4K_FORCE_CPU=1 退回软解。
    if std::env::var_os("HEVC4K_DISABLE_HW").is_some() {
        if ulparam != 0 {
            hlog!("HEVC4K_DISABLE_HW：保持软解");
        }
        return Ok(());
    }
    if ulparam == 0 {
        // 客户端收回设备：先释放后端和挂着的纹理，再放设备
        drop_backend(st);
        st.queue.clear();
        st.pending.clear();
        st.hw = None;
        hlog!("D3D manager 被撤销，退回软解");
        return Ok(());
    }
    let raw = ulparam as *mut c_void;
    let manager = unsafe { IMFDXGIDeviceManager::from_raw_borrowed(&raw) }
        .ok_or_else(|| ffi_err(E_NOINTERFACE))?
        .clone();
    let handle = unsafe { manager.OpenDeviceHandle()? };
    let mut device: *mut c_void = std::ptr::null_mut();
    // 按文档用 LockDevice 取设备（GetVideoService 拿到的是借用语义，
    // 直接交给 FFmpeg 会在它 Release 时崩在 d3d11.dll 里）
    unsafe { manager.LockDevice(handle, &ID3D11Device::IID, &mut device, true)? };
    unsafe { manager.UnlockDevice(handle, false)? };
    if device.is_null() {
        return Err(ffi_err(E_NOINTERFACE));
    }
    let device: ID3D11Device = unsafe { ID3D11Device::from_raw(device) };
    let same = st.hw.as_ref().is_some_and(|hw| {
        hw.manager.as_raw() == raw && hw.device.as_raw() == device.as_raw()
    });
    if same {
        hlog!("SET_D3D_MANAGER 相同，复用已打开的解码器");
        return Ok(());
    }
    hlog!("拿到 D3D11 设备，下一帧起尝试硬解");

    // 换设备前先把旧后端与挂着的纹理释放干净
    drop_backend(st);
    st.queue.clear();
    st.pending.clear();
    st.hw = Some(std::sync::Arc::new(HwDevice {
        device,
        manager,
        handle,
    }));
    Ok(())
}

/// 客户进程的 D3D 设备 + 设备管理器句柄。
///
/// FFmpeg 和 MF 的视频处理器共用同一个 device context，**必须**走
/// `LockDevice`/`UnlockDevice`，否则并发使用会在退出时崩在驱动里。
struct HwDevice {
    device: ID3D11Device,
    manager: IMFDXGIDeviceManager,
    handle: HANDLE,
}

impl HwDevice {
    /// 交给 FFmpeg 的设备指针。
    ///
    /// 注意：`AVD3D11VADeviceContext` 的文档明确说「销毁 AVHWDeviceContext 时
    /// 会 Release 这个接口」，所以要交出去一份**我们自己的引用**，
    /// 不能把别处借来的那一个直接给 —— 否则引用计数被多减一次，
    /// 设备提前销毁，后续一切都在踩废弃内存。
    fn device_for_ffmpeg(&self) -> *mut c_void {
        self.device.clone().into_raw()
    }

    /// 交给解码器的锁回调：`ctx` 就是 `self`
    fn lock_callbacks(&self) -> hevc4k_decoder::ffmpeg_backend::DeviceLock {
        (
            hw_lock,
            hw_unlock,
            self as *const HwDevice as *mut c_void,
        )
    }
}

// COM 接口的线程约束由 MF 的设备管理器保证：所有使用都在 LockDevice 之内。
unsafe impl Send for HwDevice {}
unsafe impl Sync for HwDevice {}
impl Drop for HwDevice {
    fn drop(&mut self) {
        // 只放自己持有的引用：句柄由 MF 的设备管理器在它自己生命周期里回收，
        // 我们主动 CloseDeviceHandle 会在管理器已销毁时崩在 mfplat 里。
        if let Ok(ctx) = unsafe { self.device.GetImmediateContext() } {
            unsafe { ctx.Flush() };
        }
    }
}

unsafe extern "C" fn hw_lock(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    let hw = unsafe { &*(ctx as *const HwDevice) };
    // riid + 输出指针都必须给：DXGI 设备管理器的 LockDevice 会直接写 ppUnkDevice
    let mut device: *mut c_void = std::ptr::null_mut();
    let hr = unsafe {
        hw.manager
            .LockDevice(hw.handle, &ID3D11Device::IID, &mut device, true)
    };
    if hr.is_ok() && !device.is_null() {
        // 回调只负责拿锁，设备引用用不上
        drop(unsafe { ID3D11Device::from_raw(device) });
    }
}

unsafe extern "C" fn hw_unlock(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    let hw = unsafe { &*(ctx as *const HwDevice) };
    unsafe {
        let _ = hw.manager.UnlockDevice(hw.handle, false);
    }
}

impl IMFGetService_Impl for DecoderMft_Impl {
    fn GetService(
        &self,
        guidservice: *const GUID,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> WinResult<()> {
        if guidservice.is_null() || riid.is_null() || ppvobject.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *ppvobject = std::ptr::null_mut() };
        let service = unsafe { *guidservice };
        let iid = unsafe { *riid };
        if service != MR_VIDEO_ACCELERATION_SERVICE {
            return Err(ffi_err(MF_E_UNSUPPORTED_SERVICE));
        }
        let st = self.lock();
        if iid == IMFDXGIDeviceManager::IID {
            if let Some(hw) = &st.hw {
                unsafe { *ppvobject = hw.manager.clone().into_raw() };
                return Ok(());
            }
        }
        Err(ffi_err(MF_E_UNSUPPORTED_SERVICE))
    }
}

// ---- ICodecAPI ----

const VT_I4: u16 = 3;
const VT_BOOL: u16 = 11;
const VT_UI4: u16 = 19;

fn variant_of_u32(v: u32) -> VARIANT {
    let mut out: VARIANT = unsafe { std::mem::zeroed() };
    let p = &mut out as *mut VARIANT as *mut u8;
    unsafe {
        *(p as *mut u16) = VT_UI4;
        *(p.add(8) as *mut u32) = v;
    }
    out
}

fn variant_of_bool(v: bool) -> VARIANT {
    let mut out: VARIANT = unsafe { std::mem::zeroed() };
    let p = &mut out as *mut VARIANT as *mut u8;
    unsafe {
        *(p as *mut u16) = VT_BOOL;
        *(p.add(8) as *mut i16) = if v { -1 } else { 0 };
    }
    out
}

fn variant_as_i64(v: &VARIANT) -> Option<i64> {
    let p = v as *const VARIANT as *const u8;
    let vt = unsafe { *(p as *const u16) };
    let raw = unsafe { *(p.add(8) as *const i64) };
    match vt {
        VT_UI4 => Some(raw as u32 as i64),
        VT_I4 => Some(raw as i32 as i64),
        VT_BOOL => Some(if raw != 0 { 1 } else { 0 }),
        _ => None,
    }
}

fn is_supported_guid(g: &GUID) -> bool {
    *g == CODECAPI_AVLowLatencyMode
        || *g == CODECAPI_AVDecNumWorkerThreads
        || *g == CODECAPI_AVDecVideoThumbnailGenerationMode
}

impl ICodecAPI_Impl for DecoderMft_Impl {
    fn IsSupported(&self, api: *const GUID) -> WinResult<()> {
        if api.is_null() {
            return Err(E_POINTER.into());
        }
        if is_supported_guid(unsafe { &*api }) {
            Ok(())
        } else {
            Err(E_NOTIMPL.into())
        }
    }

    fn IsModifiable(&self, api: *const GUID) -> windows::core::HRESULT {
        if api.is_null() {
            return E_POINTER;
        }
        if is_supported_guid(unsafe { &*api }) {
            S_OK
        } else {
            E_NOTIMPL
        }
    }

    fn GetParameterRange(
        &self,
        _api: *const GUID,
        _valuemin: *mut VARIANT,
        _valuemax: *mut VARIANT,
        _steppingdelta: *mut VARIANT,
    ) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetParameterValues(
        &self,
        _api: *const GUID,
        _values: *mut *mut VARIANT,
        _valuescount: *mut u32,
    ) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetDefaultValue(&self, api: *const GUID) -> WinResult<VARIANT> {
        if api.is_null() {
            return Err(E_POINTER.into());
        }
        let g = unsafe { *api };
        if g == CODECAPI_AVLowLatencyMode {
            return Ok(variant_of_bool(false));
        }
        if g == CODECAPI_AVDecNumWorkerThreads {
            return Ok(variant_of_u32(0));
        }
        Err(E_NOTIMPL.into())
    }

    fn GetValue(&self, api: *const GUID) -> WinResult<VARIANT> {
        if api.is_null() {
            return Err(E_POINTER.into());
        }
        let g = unsafe { *api };
        let st = self.lock();
        if g == CODECAPI_AVLowLatencyMode {
            return Ok(variant_of_bool(st.low_latency));
        }
        if g == CODECAPI_AVDecNumWorkerThreads {
            return Ok(variant_of_u32(st.threads));
        }
        Err(E_NOTIMPL.into())
    }

    fn SetValue(&self, api: *const GUID, value: *const VARIANT) -> WinResult<()> {
        if api.is_null() || value.is_null() {
            return Err(E_POINTER.into());
        }
        let g = unsafe { *api };
        let v = unsafe { &*value };
        let n = variant_as_i64(v).ok_or_else(|| WinError::from_hresult(E_INVALIDARG))?;
        let mut st = self.lock();
        if g == CODECAPI_AVLowLatencyMode {
            st.low_latency = n != 0;
            // 低延迟模式意味着不要缓存一堆帧
            hlog!("CODECAPI_AVLowLatencyMode = {}", st.low_latency);
            return Ok(());
        }
        if g == CODECAPI_AVDecNumWorkerThreads {
            st.threads = n.max(0) as u32;
            let n = st.threads;
            if let Some(b) = st.backend.as_mut() {
                b.set_threads(n);
            }
            hlog!("CODECAPI_AVDecNumWorkerThreads = {n}");
            return Ok(());
        }
        if g == CODECAPI_AVDecVideoThumbnailGenerationMode {
            return Ok(());
        }
        Err(E_NOTIMPL.into())
    }

    fn RegisterForEvent(&self, _api: *const GUID, _userdata: isize) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn UnregisterForEvent(&self, _api: *const GUID) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn SetAllDefaults(&self) -> WinResult<()> {
        let mut st = self.lock();
        st.low_latency = false;
        st.threads = 0;
        Ok(())
    }

    fn SetValueWithNotify(
        &self,
        api: *const GUID,
        value: *const VARIANT,
        changedparam: *mut *mut GUID,
        changedparamcount: *mut u32,
    ) -> WinResult<()> {
        if !changedparam.is_null() {
            unsafe { *changedparam = std::ptr::null_mut() };
        }
        if !changedparamcount.is_null() {
            unsafe { *changedparamcount = 0 };
        }
        self.SetValue(api, value)
    }

    fn SetAllDefaultsWithNotify(
        &self,
        changedparam: *mut *mut GUID,
        changedparamcount: *mut u32,
    ) -> WinResult<()> {
        if !changedparam.is_null() {
            unsafe { *changedparam = std::ptr::null_mut() };
        }
        if !changedparamcount.is_null() {
            unsafe { *changedparamcount = 0 };
        }
        self.SetAllDefaults()
    }

    fn GetAllSettings(&self, _stream: Ref<windows::Win32::System::Com::IStream>) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn SetAllSettings(&self, _stream: Ref<windows::Win32::System::Com::IStream>) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn SetAllSettingsWithNotify(
        &self,
        _stream: Ref<windows::Win32::System::Com::IStream>,
        changedparam: *mut *mut GUID,
        changedparamcount: *mut u32,
    ) -> WinResult<()> {
        if !changedparam.is_null() {
            unsafe { *changedparam = std::ptr::null_mut() };
        }
        if !changedparamcount.is_null() {
            unsafe { *changedparamcount = 0 };
        }
        Err(E_NOTIMPL.into())
    }
}

// ---- IMFRealTimeClient / IMFQualityAdvise / IMFRateControl / IMFRateSupport ----

impl IMFRealTimeClient_Impl for DecoderMft_Impl {
    fn RegisterThreads(&self, _dwtaskindex: u32, _wszclass: &windows::core::PCWSTR) -> WinResult<()> {
        Ok(())
    }

    fn UnregisterThreads(&self) -> WinResult<()> {
        Ok(())
    }

    fn SetWorkQueue(&self, _dwworkqueueid: u32) -> WinResult<()> {
        Ok(())
    }
}

impl IMFQualityAdvise_Impl for DecoderMft_Impl {
    fn SetDropMode(&self, edropmode: MF_QUALITY_DROP_MODE) -> WinResult<()> {
        hlog!("QualityAdvise SetDropMode={}", edropmode.0);
        self.lock().drop_mode = edropmode;
        Ok(())
    }

    fn SetQualityLevel(&self, equalitylevel: MF_QUALITY_LEVEL) -> WinResult<()> {
        hlog!("QualityAdvise SetQualityLevel={}", equalitylevel.0);
        self.lock().quality = equalitylevel;
        Ok(())
    }

    fn GetDropMode(&self) -> WinResult<MF_QUALITY_DROP_MODE> {
        Ok(self.lock().drop_mode)
    }

    fn GetQualityLevel(&self) -> WinResult<MF_QUALITY_LEVEL> {
        Ok(self.lock().quality)
    }

    fn DropTime(&self, hnsamounttodrop: i64) -> WinResult<()> {
        hlog!("QualityAdvise DropTime={hnsamounttodrop}");
        // 从队头丢一帧（MF 要求"丢帧追赶"时）
        let mut st = self.lock();
        if st.queue.len() > 1 {
            st.queue.pop_front();
        }
        Ok(())
    }
}

impl IMFQualityAdvise2_Impl for DecoderMft_Impl {
    fn NotifyQualityEvent(&self, _pevent: Ref<IMFMediaEvent>) -> WinResult<u32> {
        // 我们不做质量回退决策；告诉客户端"还能继续"
        Ok(0)
    }
}

impl IMFRateControl_Impl for DecoderMft_Impl {
    fn SetRate(&self, _fthin: BOOL, flrate: f32) -> WinResult<()> {
        self.lock().rate = flrate;
        Ok(())
    }

    fn GetRate(&self, pfthin: *mut BOOL, pflrate: *mut f32) -> WinResult<()> {
        if pfthin.is_null() || pflrate.is_null() {
            return Err(E_POINTER.into());
        }
        let st = self.lock();
        unsafe {
            *pfthin = BOOL::from(false);
            *pflrate = st.rate;
        }
        Ok(())
    }
}

impl IMFRateSupport_Impl for DecoderMft_Impl {
    fn GetSlowestRate(&self, _edirection: MFRATE_DIRECTION, _fthin: BOOL) -> WinResult<f32> {
        Ok(0.5)
    }

    fn GetFastestRate(&self, _edirection: MFRATE_DIRECTION, _fthin: BOOL) -> WinResult<f32> {
        Ok(2.0)
    }

    fn IsRateSupported(
        &self,
        _fthin: BOOL,
        flrate: f32,
        pflnearestsupportedrate: *mut f32,
    ) -> WinResult<()> {
        let nearest = flrate.clamp(0.5, 2.0);
        if !pflnearestsupportedrate.is_null() {
            unsafe { *pflnearestsupportedrate = nearest };
        }
        if (0.5..=2.0).contains(&flrate) {
            Ok(())
        } else {
            Err(E_INVALIDARG.into())
        }
    }
}

// ---- IClassFactory ----

#[implement(IClassFactory)]
pub struct ClassFactory;

impl IClassFactory_Impl for ClassFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Ref<windows::core::IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> WinResult<()> {
        if ppvobject.is_null() || riid.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *ppvobject = std::ptr::null_mut() };
        if punkouter.is_some() {
            return Err(ffi_err(windows::Win32::Foundation::CLASS_E_NOAGGREGATION));
        }
        let mft = DecoderMft::new()?;
        let unknown: windows::core::IUnknown = mft.into();
        match crate::cast_to(&unknown, unsafe { &*riid }) {
            Some(p) => {
                unsafe { *ppvobject = p };
                Ok(())
            }
            None => Err(ffi_err(E_NOINTERFACE)),
        }
    }

    fn LockServer(&self, _flock: BOOL) -> WinResult<()> {
        Ok(())
    }
}

#[allow(dead_code)]
fn _keep_guids() -> GUID {
    CLSID_HEVC4K_MFT
}
