//! 单个 HEVC 解码器实例：打开 / 喂 Annex B 包 / 取帧 / flush。

use std::ffi::{c_char, c_void, CString};
use std::sync::Arc;

use crate::api::Ffmpeg;
use crate::layout::{
    AVBufferRef, AVCodec, AVCodecContext, AVD3D11VADeviceContext, AVFrame, AVHWDeviceContext,
    AVPacket, AV_HWDEVICE_TYPE_D3D11VA,
};
use crate::offsets::{self, CtxOffsets};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_DECODER, D3D11_BIND_SHADER_RESOURCE,
};
use crate::{AVERROR_EAGAIN, AVERROR_EOF};

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("找不到 hevc 解码器")]
    NoDecoder,
    #[error("avcodec_alloc_context3 失败")]
    NoContext,
    #[error("偏移自检失败: {0}")]
    Offsets(#[from] offsets::OffsetError),
    #[error("D3D11 设备上下文初始化失败: {0}")]
    HwDevice(i32),
    #[error("hw_device_ctx 写入被拒: {0}")]
    HwWrite(&'static str),
    #[error("avcodec_open2 失败: {0}")]
    Open(String),
    #[error("av_packet_from_data 失败")]
    Packet,
    #[error("AVPacket 结构体镜像与实际不符，拒绝继续（ABI 版本不匹配？）")]
    PacketLayout,
    #[error("avcodec_send_packet 失败: {0}")]
    Send(String),
    #[error("avcodec_receive_frame 失败: {0}")]
    Receive(String),
    #[error("硬件帧下载失败: {0}")]
    Transfer(String),
    #[error("内存耗尽")]
    OutOfMemory,
}

#[derive(Debug, Clone)]
pub struct DecoderOptions {
    /// 客户进程（Media Foundation）提供的 `ID3D11Device`；`None` 表示软解
    pub d3d11_device: Option<*mut c_void>,
    /// 共享设备时的锁回调 `(lock, unlock, ctx)`。
    /// MF 的设备管理器要求任何对设备的使用都在 `LockDevice`/`UnlockDevice` 之间，
    /// 否则会和视频处理器抢同一个 device context —— 表现为退出时崩溃。
    pub device_lock: Option<(
        unsafe extern "C" fn(*mut c_void),
        unsafe extern "C" fn(*mut c_void),
        *mut c_void,
    )>,
    /// 与 `device_lock.2` 绑定的存活保障：只要解码器活着，它就不能被释放
    /// （否则 FFmpeg 回调到的 lock_ctx 就是野指针）。
    pub keep_alive: Option<std::sync::Arc<dyn std::any::Any + Send + Sync>>,
    /// FFmpeg 工作线程数；0 = 让 FFmpeg 自己决定
    pub threads: u32,
    /// 客户端没有 D3D 设备时，允许我们自己建硬件设备（帧下载回内存）
    pub own_hw: bool,
}

impl Default for DecoderOptions {
    fn default() -> Self {
        Self {
            d3d11_device: None,
            device_lock: None,
            keep_alive: None,
            own_hw: false,
            threads: 0,
        }
    }
}

/// `avcodec_receive_frame` 的三种结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recv {
    Frame,
    NeedMoreInput,
    Eof,
}

pub struct Decoder {
    api: Arc<Ffmpeg>,
    ctx: *mut AVCodecContext,
    pkt: *mut AVPacket,
    hw: *mut AVBufferRef,
    /// 锁回调的上下文活在它里面，必须比解码器活得久
    _keep: Option<std::sync::Arc<dyn std::any::Any + Send + Sync>>,
    /// 设备锁回调：释放显存纹理时也必须持锁（MF 的视频处理器可能同时在用）
    lock: Option<(
        unsafe extern "C" fn(*mut c_void),
        unsafe extern "C" fn(*mut c_void),
        *mut c_void,
    )>,
    /// 是否真的挂上了硬解设备
    pub hw_active: bool,
    /// 硬解帧需要先下载到内存（自建设备、与 MF 不同设备时）
    pub download: bool,
    /// 偏移自检结果（MF 共享设备路径成功时有值）
    pub offsets: Option<CtxOffsets>,
    next_pts: i64,
}

// 解码器只在 MFT 的一把锁里使用；`AVCodecContext` 不能被多线程同时碰。
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn open(api: Arc<Ffmpeg>, opts: DecoderOptions) -> Result<Self, DecodeError> {
        let name = CString::new("hevc").unwrap();
        let codec: *const AVCodec = unsafe { (api.avcodec_find_decoder_by_name)(name.as_ptr()) };
        if codec.is_null() {
            return Err(DecodeError::NoDecoder);
        }
        let ctx = unsafe { (api.avcodec_alloc_context3)(codec) };
        if ctx.is_null() {
            return Err(DecodeError::NoContext);
        }

        let mut dec = Decoder {
            api,
            ctx,
            pkt: std::ptr::null_mut(),
            hw: std::ptr::null_mut(),
            _keep: opts.keep_alive,
            lock: opts.device_lock,
            hw_active: false,
            download: false,
            offsets: None,
            next_pts: 0,
        };

        if let Some(device) = opts.d3d11_device {
            match dec.try_enable_d3d11va(device, opts.device_lock) {
                Ok(()) => dec.hw_active = true,
                Err(e) => {
                    // 硬解失败不是错误：退回软解，"至少能播"
                    crate::hlog!("MF 共享 D3D11 设备不可用，尝试其它后端: {e}");
                    dec.teardown_hw();
                }
            }
        }

        // 客户端没有 D3D 设备时，可以自建硬件设备解码再把帧下载回内存。
        // 顺序：D3D11VA → NVDEC(CUDA) → QSV → AMF；全部失败就纯软解。
        if !dec.hw_active && opts.own_hw {
            for name in ["d3d11va", "cuda", "qsv", "amf"] {
                match dec.try_enable_own_device(name) {
                    Ok(()) => {
                        crate::hlog!("自建 {name} 设备成功（帧将下载到内存）");
                        dec.hw_active = true;
                        dec.download = true;
                        break;
                    }
                    Err(e) => crate::hlog!("后端 {name} 不可用: {e}"),
                }
            }
        }

        if opts.threads > 0 {
            dec.set_threads(opts.threads);
        }

        let rc = unsafe { (dec.api.avcodec_open2)(dec.ctx, codec, std::ptr::null_mut()) };
        if rc < 0 {
            let msg = dec.api.error_string(rc);
            return Err(DecodeError::Open(msg));
        }

        dec.pkt = unsafe { (dec.api.av_packet_alloc)() };
        if dec.pkt.is_null() {
            return Err(DecodeError::OutOfMemory);
        }
        Ok(dec)
    }

    fn try_enable_d3d11va(
        &mut self,
        device: *mut c_void,
        device_lock: Option<(
            unsafe extern "C" fn(*mut c_void),
            unsafe extern "C" fn(*mut c_void),
            *mut c_void,
        )>,
    ) -> Result<(), DecodeError> {
        // 校验写死的枚举值确实是 d3d11va
        let type_name = unsafe { (self.api.av_hwdevice_get_type_name)(AV_HWDEVICE_TYPE_D3D11VA) };
        if type_name.is_null() {
            return Err(DecodeError::HwDevice(-1));
        }
        let name = unsafe { std::ffi::CStr::from_ptr(type_name) }.to_string_lossy();
        if name != "d3d11va" {
            return Err(DecodeError::HwDevice(-2));
        }

        let hw = unsafe { (self.api.av_hwdevice_ctx_alloc)(AV_HWDEVICE_TYPE_D3D11VA) };
        if hw.is_null() {
            return Err(DecodeError::HwDevice(-3));
        }
        self.hw = hw;
        crate::hlog!("hw_ctx_alloc ok {hw:p}");

        // 把客户进程的设备塞进 AVD3D11VADeviceContext，再初始化
        let dev_ctx = unsafe { (*hw).data } as *mut AVHWDeviceContext;
        if dev_ctx.is_null() {
            return Err(DecodeError::HwDevice(-4));
        }
        let d3d11 = unsafe { (*dev_ctx).hwctx } as *mut AVD3D11VADeviceContext;
        if d3d11.is_null() {
            return Err(DecodeError::HwDevice(-5));
        }
        let context =
            unsafe { crate::layout::get_immediate_context(device) }.ok_or(DecodeError::HwDevice(-7))?;
        crate::hlog!(
            "hw dev_ctx type={} hwctx={d3d11:p} device_in={device:p} context_in={context:p}",
            unsafe { (*dev_ctx).type_ }
        );
        unsafe { (*d3d11).device = device };
        unsafe { (*d3d11).device_context = context };
        // 纹理要能被 MF 的视频处理器直接采样：仅 BIND_DECODER 不够，
        // 但 BindFlags 组合不当会让 FFmpeg 的 hwaccel 初始化失败，
        // 可用 HEVC4K_BIND=decoder|shader|full 调试。
        let bind_mode = std::env::var("HEVC4K_BIND").unwrap_or_default();
        let bind = match bind_mode.as_str() {
            "decoder" => D3D11_BIND_DECODER.0,
            "shader" => D3D11_BIND_DECODER.0 | D3D11_BIND_SHADER_RESOURCE.0,
            // 默认：解码器 + 可被着色器采样。
            // 实测 RENDER_TARGET 会让 FFmpeg 的 d3d11va 初始化直接失败，
            // 于是静默回退软解（日志里后端写着 d3d11va 却一张硬解帧都没有）。
            _ => D3D11_BIND_DECODER.0 | D3D11_BIND_SHADER_RESOURCE.0,
        } as u32;
        unsafe { (*d3d11).bind_flags = bind };
        if let Some((lock, unlock, ctx)) = device_lock {
            unsafe {
                (*d3d11).lock = Some(lock);
                (*d3d11).unlock = Some(unlock);
                (*d3d11).lock_ctx = ctx;
            }
        }

        let rc = unsafe { (self.api.av_hwdevice_ctx_init)(hw) };
        crate::hlog!("hw_ctx_init rc={rc}");
        if rc < 0 {
            return Err(DecodeError::HwDevice(rc));
        }

        let offsets = offsets::discover(&self.api, self.ctx as *mut AVCodecContext)?;
        crate::hlog!(
            "offsets hw_device_ctx={} anchors={}",
            offsets.hw_device_ctx,
            offsets.anchors_matched
        );
        let hw_ref = unsafe { (self.api.av_buffer_ref)(hw) };
        if hw_ref.is_null() {
            return Err(DecodeError::OutOfMemory);
        }
        // SAFETY: ctx 来自 avcodec_alloc_context3；偏移经 AVOption 表交叉校验
        unsafe { offsets::write_hw_device_ctx(self.ctx, &offsets, hw_ref as *mut c_void) }
            .map_err(DecodeError::HwWrite)?;
        crate::hlog!("hw_device_ctx 已写入，准备 avcodec_open2");

        self.offsets = Some(offsets);
        Ok(())
    }

    /// 自己建一个硬件设备（客户端没给设备时用），帧后续要下载回内存。
    fn try_enable_own_device(&mut self, name: &str) -> Result<(), DecodeError> {
        let ty = self
            .api
            .hw_type_by_name(name)
            .ok_or(DecodeError::HwDevice(-6))?;
        let mut hw: *mut AVBufferRef = std::ptr::null_mut();
        let rc = unsafe {
            (self.api.av_hwdevice_ctx_create)(
                &mut hw,
                ty,
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
            )
        };
        if rc < 0 || hw.is_null() {
            if !hw.is_null() {
                unsafe { (self.api.av_buffer_unref)(&mut hw) };
            }
            return Err(DecodeError::HwDevice(rc));
        }
        if !self.hw.is_null() {
            unsafe { (self.api.av_buffer_unref)(&mut self.hw) };
        }
        self.hw = hw;

        let offsets = offsets::discover(&self.api, self.ctx as *mut AVCodecContext)?;
        let hw_ref = unsafe { (self.api.av_buffer_ref)(hw) };
        if hw_ref.is_null() {
            return Err(DecodeError::OutOfMemory);
        }
        unsafe { offsets::write_hw_device_ctx(self.ctx, &offsets, hw_ref as *mut c_void) }
            .map_err(DecodeError::HwWrite)?;
        self.offsets = Some(offsets);
        Ok(())
    }

    /// 把一个硬件帧下载到内存帧（不同设备间无法共享纹理时用）
    pub fn transfer(&mut self, src: *mut AVFrame, dst: *mut AVFrame) -> Result<(), DecodeError> {
        let rc = unsafe { (self.api.av_hwframe_transfer_data)(dst, src, 0) };
        if rc < 0 {
            return Err(DecodeError::Transfer(self.api.error_string(rc)));
        }
        Ok(())
    }

    fn teardown_hw(&mut self) {
        if !self.hw.is_null() {
            unsafe { (self.api.av_buffer_unref)(&mut self.hw) };
            self.hw = std::ptr::null_mut();
        }
        self.hw_active = false;
        self.offsets = None;
    }

    /// `CODECAPI_AVDecNumWorkerThreads` 落地点。
    /// FFmpeg 只在 `avcodec_open2` 之前认这个值。
    pub fn set_threads(&mut self, n: u32) {
        let key = CString::new("threads").unwrap();
        unsafe {
            (self.api.av_opt_set_int)(self.ctx as *mut c_void, key.as_ptr(), n as i64, 0);
        }
    }

    /// 预卷时跳过非参考帧。`AVDISCARD_NONREF = 8`，`AVDISCARD_DEFAULT = 0`。
    /// 这是解码器级跳过，非参考帧不会产生输出，也不会进入后面的下载/上传。
    pub fn set_skip_frame(&mut self, skip: bool) {
        let key = CString::new("skip_frame").unwrap();
        let value = if skip { 8 } else { 0 };
        let rc = unsafe {
            (self.api.av_opt_set_int)(self.ctx as *mut c_void, key.as_ptr(), value, 0)
        };
        crate::hlog!("skip_frame={value} rc={rc}");
    }

    /// 喂一个 Annex B access unit。`pts` 用 MF 的 100ns 单位直接透传，
    /// FFmpeg 会原样放回 `AVFrame::pts`，所以不需要 time_base。
    pub fn send(&mut self, data: &[u8], pts: i64) -> Result<(), DecodeError> {
        if data.is_empty() {
            // 空包表示 flush
            let rc = unsafe { (self.api.avcodec_send_packet)(self.ctx, std::ptr::null()) };
            return if rc < 0 {
                Err(DecodeError::Send(self.api.error_string(rc)))
            } else {
                Ok(())
            };
        }
        let buf = self
            .api
            .alloc_packet_buffer(data.len())
            .ok_or(DecodeError::OutOfMemory)?;
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len()) };
        let rc = unsafe { (self.api.av_packet_from_data)(self.pkt, buf, data.len() as i32) };
        if rc < 0 {
            unsafe { (self.api.av_free)(buf as *mut c_void) };
            return Err(DecodeError::Packet);
        }
        // AVPacket 镜像自检：字段写错在 FFmpeg 里表现为随机崩溃，
        // 这里当场发现并拒绝。
        let pkt = unsafe { &mut *(self.pkt as *mut AVPacket) };
        if pkt.buf.is_null() || pkt.data != buf || pkt.size != data.len() as i32 {
            unsafe { (self.api.av_packet_unref)(self.pkt) };
            return Err(DecodeError::PacketLayout);
        }
        pkt.pts = pts;
        pkt.dts = pts;
        let rc = unsafe { (self.api.avcodec_send_packet)(self.ctx, self.pkt) };
        unsafe { (self.api.av_packet_unref)(self.pkt) };
        if rc < 0 && rc != AVERROR_EAGAIN {
            return Err(DecodeError::Send(self.api.error_string(rc)));
        }
        Ok(())
    }

    /// 取一帧，写入调用方提供的 `AVFrame`（不要传已 ref 的帧进来）。
    pub fn receive(&mut self, frame: *mut AVFrame) -> Result<Recv, DecodeError> {
        let rc = unsafe { (self.api.avcodec_receive_frame)(self.ctx, frame) };
        match rc {
            0 => Ok(Recv::Frame),
            AVERROR_EAGAIN => Ok(Recv::NeedMoreInput),
            AVERROR_EOF => Ok(Recv::Eof),
            other => Err(DecodeError::Receive(self.api.error_string(other))),
        }
    }

    /// seek 之后清空参考帧
    pub fn flush(&mut self) {
        unsafe { (self.api.avcodec_flush_buffers)(self.ctx) };
        if !self.pkt.is_null() {
            unsafe { (self.api.av_packet_unref)(self.pkt) };
        }
    }

    /// 给下一帧分配的时钟（MFT 侧只用来做 sample time，不参与解码）
    pub fn set_next_pts(&mut self, pts: i64) {
        self.next_pts = pts;
    }

    pub fn next_pts(&self) -> i64 {
        self.next_pts
    }

    pub fn api(&self) -> &Arc<Ffmpeg> {
        &self.api
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        crate::hlog!("Decoder::drop ctx={:p}", self.ctx);
        // 释放显存纹理要在设备锁里做
        if let Some((lock, _unlock, ctx)) = self.lock {
            unsafe { lock(ctx) };
        }
        if !self.pkt.is_null() {
            unsafe { (self.api.av_packet_free)(&mut self.pkt) };
        }
        if !self.ctx.is_null() {
            unsafe { (self.api.avcodec_free_context)(&mut self.ctx) };
        }
        crate::hlog!("Decoder::drop ctx freed");        // 注意：hw 引用在 avcodec_free_context 之后才释放，因为
        // ctx->hw_device_ctx 持有它的一份 ref。
        if !self.hw.is_null() {
            unsafe { (self.api.av_buffer_unref)(&mut self.hw) };
        }
        if let Some((_lock, unlock, ctx)) = self.lock {
            unsafe { unlock(ctx) };
        }
    }
}

/// `AVFrame` 的一帧所有权；`Drop` 时 unref 并释放结构体。
///
/// 同时持一份解码器的共享句柄：D3D11 纹理属于解码器的帧池，
/// 若解码器先死、帧后回收，回收时就会踩到已释放的池（表现为跳到地址 0）。
pub struct FrameHold {
    pub frame: *mut AVFrame,
    api: Arc<Ffmpeg>,
    _decoder: Option<crate::decode::SharedDecoder>,
}

impl FrameHold {
    pub fn alloc(
        api: Arc<Ffmpeg>,
        decoder: Option<crate::decode::SharedDecoder>,
    ) -> Option<Self> {
        let frame = unsafe { (api.av_frame_alloc)() };
        (!frame.is_null()).then_some(Self {
            frame,
            api,
            _decoder: decoder,
        })
    }

    pub fn view(&self) -> &AVFrame {
        unsafe { &*self.frame }
    }
}

impl Drop for FrameHold {
    fn drop(&mut self) {
        if !self.frame.is_null() {
            unsafe { (self.api.av_frame_free)(&mut self.frame) };
        }
        // `_decoder` 在这之后才析构（字段按声明顺序），顺序不能反
    }
}

unsafe impl Send for FrameHold {}

/// 解码器的共享句柄：帧/后端共持，最后一个持有者释放时才销毁解码器与纹理池
pub type SharedDecoder = Arc<std::sync::Mutex<Decoder>>;

impl Decoder {
    pub fn shared(self) -> SharedDecoder {
        Arc::new(std::sync::Mutex::new(self))
    }
}

/// 把 `*mut c_char` 名字拷成 String（内部用）
#[allow(dead_code)]
fn cstr_name(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { std::ffi::CStr::from_ptr(p) }
        .to_string_lossy()
        .into_owned()
}
/// 只为自检：在真机上验证 `AVOption` 反推出来的偏移是否自洽。
///
/// `hevc4kctl ffmpeg` 用它来确认"A/B 版本绑定没有偏移"——
/// 这一步不需要 GPU，也不需要 Media Foundation。
pub fn discover_offsets(api: &Arc<Ffmpeg>) -> Result<CtxOffsets, DecodeError> {
    let name = CString::new("hevc").unwrap();
    let codec: *const AVCodec = unsafe { (api.avcodec_find_decoder_by_name)(name.as_ptr()) };
    if codec.is_null() {
        return Err(DecodeError::NoDecoder);
    }
    let ctx = unsafe { (api.avcodec_alloc_context3)(codec) };
    if ctx.is_null() {
        return Err(DecodeError::NoContext);
    }
    let r = offsets::discover(api, ctx);
    let mut ctx = ctx;
    unsafe { (api.avcodec_free_context)(&mut ctx) };
    r.map_err(DecodeError::Offsets)
}
