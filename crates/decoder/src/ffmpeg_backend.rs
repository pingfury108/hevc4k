//! FFmpeg 解码后端（D3D11VA 硬解 + CPU 软解同构）。

use std::ffi::c_void;
use std::sync::Arc;
use std::time::Instant;

use hevc4k_ffmpeg::decode::FrameHold;
use hevc4k_ffmpeg::layout::{AVBufferRef, AVFrame, AVHWFramesContext};
use hevc4k_ffmpeg::{Decoder, DecoderOptions, Ffmpeg, Recv};

use crate::{BackendKind, ColorInfo, DecoderBackend, Error, Frame, FrameData, FrameMeta};

/// 需要的像素格式编号，全部由 `av_get_pix_fmt(name)` 在运行时查，
/// 不手抄 `AVPixelFormat` 的枚举序号。
struct PixFmts {
    d3d11: i32,
    nv12: i32,
    yuv420p: i32,
    p010le: i32,
    yuv420p10le: i32,
}

pub struct FfmpegBackend {
    api: Arc<Ffmpeg>,
    /// 帧还持有它的共享句柄，所以销毁时序安全
    dec: hevc4k_ffmpeg::decode::SharedDecoder,
    kind: BackendKind,
    pix: PixFmts,
    threads: u32,
    /// 预卷目标：pts 小于它的帧只解码，不下载/重排/上传
    drop_before: Option<i64>,
    skip_nonref: bool,
    preroll_dropped: u64,
    perf: bool,
    hw_logged: u64,
}

/// 共享 D3D11 设备时的锁回调（由 MFT 提供 `LockDevice`/`UnlockDevice`）
pub type DeviceLock = (
    unsafe extern "C" fn(*mut std::ffi::c_void),
    unsafe extern "C" fn(*mut std::ffi::c_void),
    *mut std::ffi::c_void,
);

/// 锁上下文的存活保障，随解码器一起释放
pub type KeepAlive = std::sync::Arc<dyn std::any::Any + Send + Sync>;

pub use hevc4k_ffmpeg::decode::SharedDecoder;

impl FfmpegBackend {
    /// `device` 为 Media Foundation 提供的 `ID3D11Device`；`None` 表示纯软解。
    pub fn open(
        api: Arc<Ffmpeg>,
        device: Option<*mut c_void>,
        device_lock: Option<DeviceLock>,
        keep_alive: Option<KeepAlive>,
        allow_own_hw: bool,
        threads: u32,
    ) -> Result<Self, Error> {
        let own_hw = device.is_none() && allow_own_hw;
        let pix = PixFmts {
            d3d11: api.pix_fmt("d3d11").unwrap_or(-1),
            nv12: api.pix_fmt("nv12").unwrap_or(-1),
            yuv420p: api.pix_fmt("yuv420p").unwrap_or(-1),
            p010le: api.pix_fmt("p010le").unwrap_or(-1),
            yuv420p10le: api.pix_fmt("yuv420p10le").unwrap_or(-1),
        };
        let dec = Decoder::open(
            api.clone(),
            DecoderOptions {
                d3d11_device: device,
                device_lock,
                keep_alive,
                own_hw,
                threads,
            },
        )
        .map_err(|e| Error::Open(e.to_string()))?;
        let kind = if dec.hw_active {
            BackendKind::D3d11Va
        } else {
            BackendKind::Cpu
        };
        Ok(Self {
            api,
            dec: dec.shared(),
            kind,
            pix,
            threads,
            drop_before: None,
            skip_nonref: false,
            preroll_dropped: 0,
            perf: std::env::var_os("HEVC4K_PERF").is_some(),
            hw_logged: 0,
        })
    }

    fn meta(f: &AVFrame) -> Result<FrameMeta, Error> {
        if f.width <= 0 || f.height <= 0 {
            return Err(Error::BadSize(f.width, f.height));
        }
        Ok(FrameMeta {
            width: f.width as u32,
            height: f.height as u32,
            p010: false,
            color: ColorInfo {
                colorspace: f.colorspace,
                range: f.color_range,
                primaries: f.color_primaries,
                transfer: f.color_trc,
            },
        })
    }

    /// D3D11 帧：`data[0]` 是纹理指针，`data[1]` 是数组切片下标。
    /// 8/10bit 由 `hw_frames_ctx->sw_format` 决定。
    fn d3d11_frame(&mut self, hold: FrameHold, pts: i64) -> Result<Frame, Error> {
        let f = hold.view();
        let mut meta = Self::meta(f)?;
        let sw_format = unsafe { hw_sw_format(f) };
        if self.hw_logged < 3 {
            self.hw_logged += 1;
            hevc4k_ffmpeg::hlog!(
                "hw frame: fmt={} w={} h={} hw_frames_ctx={:p} sw_format={} tex={:p} slice={}",
                f.format,
                f.width,
                f.height,
                f.hw_frames_ctx,
                sw_format,
                f.data[0],
                f.data[1] as usize
            );
        }
        meta.p010 = sw_format == self.pix.p010le || sw_format == self.pix.yuv420p10le;
        let texture = f.data[0] as *mut c_void;
        if texture.is_null() {
            return Err(Error::Receive("硬解帧没有纹理指针".into()));
        }
        let slice = f.data[1] as usize as u32;
        Ok(Frame {
            meta,
            pts,
            data: FrameData::D3d11 {
                texture,
                slice,
                _hold: hold,
            },
        })
    }

    /// CPU 帧：把 planar 的 YUV 拼成 MF 要的 NV12 / P010（Y 后紧跟交错 UV）。
    fn cpu_frame(&self, hold: FrameHold, pts: i64) -> Result<Frame, Error> {
        let f = hold.view();
        let mut meta = Self::meta(f)?;
        let w = meta.width as usize;
        let h = meta.height as usize;
        let h2 = h.div_ceil(2);
        let fmt = f.format;

        let is_8bit = fmt == self.pix.yuv420p || fmt == self.pix.nv12;
        let is_10bit = fmt == self.pix.yuv420p10le || fmt == self.pix.p010le;
        if !is_8bit && !is_10bit {
            return Err(Error::UnsupportedFormat(fmt));
        }
        meta.p010 = is_10bit;

        let y_src = f.data[0];
        let y_stride = f.linesize[0] as usize;
        if y_src.is_null() || y_stride == 0 {
            return Err(Error::Receive("CPU 帧没有 Y 平面".into()));
        }
        let bytes = if is_10bit { 2 } else { 1 };
        let stride = w * bytes;
        let mut out = vec![0u8; stride * (h + h2)];
        let dst_y = out.as_mut_ptr();
        let dst_uv = unsafe { dst_y.add(stride * h) };

        // Y 平面
        for row in 0..h {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    y_src.add(row * y_stride),
                    dst_y.add(row * stride),
                    stride,
                );
            }
        }

        // UV 平面
        let uv_src = f.data[1];
        let uv_stride = f.linesize[1] as usize;
        if uv_src.is_null() {
            return Err(Error::Receive("CPU 帧没有 UV 平面".into()));
        }
        if is_8bit && fmt == self.pix.nv12 {
            for row in 0..h2 {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        uv_src.add(row * uv_stride),
                        dst_uv.add(row * stride),
                        stride,
                    );
                }
            }
        } else if is_8bit {
            let v_src = f.data[2];
            if v_src.is_null() {
                return Err(Error::Receive("CPU 帧没有 V 平面".into()));
            }
            for row in 0..h2 {
                let u = unsafe { uv_src.add(row * uv_stride) };
                let v = unsafe { v_src.add(row * f.linesize[2] as usize) };
                let dst = unsafe { dst_uv.add(row * stride) };
                for col in 0..(w / 2) {
                    unsafe {
                        *dst.add(2 * col) = *u.add(col);
                        *dst.add(2 * col + 1) = *v.add(col);
                    }
                }
            }
        } else {
            // 10bit → P010：FFmpeg 低 10 位对齐，MF 要高位对齐（左移 6）
            let shift_left = fmt == self.pix.yuv420p10le;
            let sample = |p: *mut u8, stride_bytes: usize, row: usize, col: usize| -> u16 {
                let v = unsafe { *(p.add(row * stride_bytes) as *const u16).add(col) };
                if shift_left {
                    v << 6
                } else {
                    v
                }
            };
            for row in 0..h {
                for col in 0..w {
                    let v = sample(y_src, y_stride, row, col);
                    unsafe { *(dst_y.add(row * stride) as *mut u16).add(col) = v };
                }
            }
            let v_plane = f.data[2];
            let interleaved = fmt == self.pix.p010le;
            if interleaved && !shift_left {
                for row in 0..h2 {
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            uv_src.add(row * uv_stride),
                            dst_uv.add(row * stride),
                            stride,
                        );
                    }
                }
            } else {
                if v_plane.is_null() {
                    return Err(Error::Receive("CPU 帧没有 V 平面".into()));
                }
                for row in 0..h2 {
                    let dst = unsafe { dst_uv.add(row * stride) as *mut u16 };
                    for col in 0..(w / 2) {
                        let u = sample(uv_src, uv_stride, row, col);
                        let v = sample(v_plane, f.linesize[2] as usize, row, col);
                        unsafe {
                            *dst.add(2 * col) = u;
                            *dst.add(2 * col + 1) = v;
                        }
                    }
                }
            }
        }

        Ok(Frame {
            meta,
            pts,
            data: FrameData::Cpu {
                data: out,
                stride: stride as u32,
            },
        })
    }
}

impl DecoderBackend for FfmpegBackend {
    fn kind(&self) -> BackendKind {
        self.kind
    }

    fn send(&mut self, au: &[u8], pts: i64) -> Result<(), Error> {
        let mut dec = self.dec.lock().unwrap_or_else(|e| e.into_inner());
        dec.send(au, pts).map_err(|e| Error::Send(e.to_string()))
    }

    fn receive(&mut self) -> Result<Option<Frame>, Error> {
        loop {
            let hold = FrameHold::alloc(self.api.clone(), Some(self.dec.clone()))
                .ok_or_else(|| Error::Receive("av_frame_alloc 失败".into()))?;
            let (fmt, pts, download) = {
                let mut dec = self.dec.lock().unwrap_or_else(|e| e.into_inner());
                match dec
                    .receive(hold.frame)
                    .map_err(|e| Error::Receive(e.to_string()))?
                {
                    Recv::Frame => (hold.view().format, hold.view().pts, dec.download),
                    Recv::NeedMoreInput | Recv::Eof => return Ok(None),
                }
            };

            if let Some(before) = self.drop_before {
                if pts >= 0 && pts < before {
                    // 参考帧的像素已经由 FFmpeg 解码并留在 DPB 里；这里只丢掉
                    // 不需要显示的 AVFrame，避免一次 GPU→CPU→GPU 搬运。
                    self.preroll_dropped += 1;
                    if self.preroll_dropped <= 3 || self.preroll_dropped % 30 == 0 {
                        hevc4k_ffmpeg::hlog!(
                            "预卷丢帧 pts={pts} < {before}，累计={}",
                            self.preroll_dropped
                        );
                    }
                    drop(hold);
                    continue;
                }
            }

            let is_sw = fmt == self.pix.yuv420p
                || fmt == self.pix.yuv420p10le
                || fmt == self.pix.nv12
                || fmt == self.pix.p010le;

            if download && !is_sw {
                // 自建设备解出的帧：先下载到内存，再走 CPU 路径
                let cpu = FrameHold::alloc(self.api.clone(), Some(self.dec.clone()))
                    .ok_or_else(|| Error::Receive("av_frame_alloc 失败".into()))?;
                let t0 = Instant::now();
                {
                    let mut dec = self.dec.lock().unwrap_or_else(|e| e.into_inner());
                    dec.transfer(hold.frame, cpu.frame)
                        .map_err(|e| Error::Receive(e.to_string()))?;
                }
                let transfer_us = t0.elapsed().as_micros();
                drop(hold);
                let t1 = Instant::now();
                let frame = self.cpu_frame(cpu, pts);
                if self.perf {
                    hevc4k_ffmpeg::hlog!(
                        "perf backend pts={pts} transfer={transfer_us}us repack={}us",
                        t1.elapsed().as_micros()
                    );
                }
                return frame.map(Some);
            }

            if fmt == self.pix.d3d11 && self.kind == BackendKind::D3d11Va {
                return self.d3d11_frame(hold, pts).map(Some);
            } else {
                return self.cpu_frame(hold, pts).map(Some);
            }
        }
    }

    fn flush(&mut self) {
        self.dec.lock().unwrap_or_else(|e| e.into_inner()).flush();
        self.preroll_dropped = 0;
    }

    fn set_threads(&mut self, n: u32) {
        self.threads = n;
        self.dec
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_threads(n);
    }

    fn set_drop_before(&mut self, pts: Option<i64>) {
        self.drop_before = pts;
        self.preroll_dropped = 0;
        hevc4k_ffmpeg::hlog!("预卷目标 pts_drop_before={pts:?}");
    }

    fn set_skip_nonref(&mut self, skip: bool) {
        if self.skip_nonref == skip {
            return;
        }
        self.skip_nonref = skip;
        self.dec
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_skip_frame(skip);
        hevc4k_ffmpeg::hlog!("预卷 skip_nonref={skip}");
    }

    fn describe(&self) -> String {
        let hw = if self.kind == BackendKind::D3d11Va {
            let offsets = self
                .dec
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .offsets
                .clone();
            match offsets {
                Some(o) => format!(
                    "d3d11va(hw_device_ctx@{}, anchors={})",
                    o.hw_device_ctx, o.anchors_matched
                ),
                None => "d3d11va".to_string(),
            }
        } else {
            "cpu".to_string()
        };
        format!("ffmpeg {} {hw}", self.api.version_string())
    }
}

/// `AVFrame::hw_frames_ctx` → `AVHWFramesContext::sw_format`
unsafe fn hw_sw_format(f: &AVFrame) -> i32 {
    let frames_ref: *mut AVBufferRef = f.hw_frames_ctx;
    if frames_ref.is_null() {
        return -1;
    }
    let ctx = unsafe { (*frames_ref).data } as *mut AVHWFramesContext;
    if ctx.is_null() {
        return -1;
    }
    unsafe { (*ctx).sw_format }
}
