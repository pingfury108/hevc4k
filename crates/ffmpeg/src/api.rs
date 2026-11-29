//! DLL 加载与函数指针表。

use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::path::{Path, PathBuf};

use windows::core::{s, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW};

use crate::layout::{AVBufferRef, AVFrame, AVOption, AVPacket, AVCodec, AVCodecContext};

// 只让依赖项在同目录里查找：不污染进程的搜索路径，也不受工作目录影响。
const LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR: u32 = 0x0000_0100;
const LOAD_LIBRARY_SEARCH_DEFAULT_DIRS: u32 = 0x0000_1000;

pub const AVCODEC_DLL: &str = "avcodec-63.dll";
pub const AVUTIL_DLL: &str = "avutil-61.dll";
pub const SWRESAMPLE_DLL: &str = "swresample-7.dll";

/// 本绑定所针对的 `avcodec_version()`；不匹配时视为未知 ABI。
pub const EXPECTED_AVCODEC_VERSION: u32 = 63 << 16 | 24 << 8 | 100;

#[derive(Debug, thiserror::Error)]
pub enum FfmpegError {
    #[error("找不到 FFmpeg 目录: {0}")]
    DirNotFound(PathBuf),
    #[error("加载 {dll} 失败: {source}")]
    Load {
        dll: String,
        #[source]
        source: windows::core::Error,
    },
    #[error("{dll} 缺少导出符号 {symbol}")]
    MissingSymbol { dll: String, symbol: String },
    #[error("FFmpeg 版本不匹配: 需要 {expected:#x}，实际 {actual:#x}")]
    VersionMismatch { expected: u32, actual: u32 },
}

type FnMalloc = unsafe extern "C" fn(usize) -> *mut c_void;
type FnFree = unsafe extern "C" fn(*mut c_void);
type FnStrError = unsafe extern "C" fn(c_int, *mut c_char, usize) -> c_int;
type FnOptNext =
    unsafe extern "C" fn(*const c_void, *const AVOption) -> *const AVOption;
type FnOptSetInt =
    unsafe extern "C" fn(*mut c_void, *const c_char, i64, c_int) -> c_int;
type FnLogSetLevel = unsafe extern "C" fn(c_int);
type FnHwCtxAlloc = unsafe extern "C" fn(c_int) -> *mut AVBufferRef;
type FnHwCtxInit = unsafe extern "C" fn(*mut AVBufferRef) -> c_int;
type FnBufferUnref = unsafe extern "C" fn(*mut *mut AVBufferRef);
type FnBufferRef = unsafe extern "C" fn(*mut AVBufferRef) -> *mut AVBufferRef;
type FnHwTypeName = unsafe extern "C" fn(c_int) -> *const c_char;
type FnHwTypeByName = unsafe extern "C" fn(*const c_char) -> c_int;
type FnHwCtxCreate = unsafe extern "C" fn(
    *mut *mut AVBufferRef,
    c_int,
    *const c_char,
    *mut c_void,
    c_int,
) -> c_int;
type FnHwTransfer = unsafe extern "C" fn(*mut AVFrame, *const AVFrame, c_int) -> c_int;
type FnGetPixFmt = unsafe extern "C" fn(*const c_char) -> c_int;

type FnVersion = unsafe extern "C" fn() -> c_uint;
type FnFindDecoderByName = unsafe extern "C" fn(*const c_char) -> *const AVCodec;
type FnAllocCtx = unsafe extern "C" fn(*const AVCodec) -> *mut AVCodecContext;
type FnFreeCtx = unsafe extern "C" fn(*mut *mut AVCodecContext);
type FnOpen2 = unsafe extern "C" fn(
    *mut AVCodecContext,
    *const AVCodec,
    *mut *mut c_void,
) -> c_int;
type FnSendPacket =
    unsafe extern "C" fn(*mut AVCodecContext, *const AVPacket) -> c_int;
type FnReceiveFrame =
    unsafe extern "C" fn(*mut AVCodecContext, *mut AVFrame) -> c_int;
type FnFlush = unsafe extern "C" fn(*mut AVCodecContext);
type FnPacketAlloc = unsafe extern "C" fn() -> *mut AVPacket;
type FnPacketFree = unsafe extern "C" fn(*mut *mut AVPacket);
type FnPacketUnref = unsafe extern "C" fn(*mut AVPacket);
type FnPacketFromData = unsafe extern "C" fn(*mut AVPacket, *mut u8, c_int) -> c_int;
type FnFrameAlloc = unsafe extern "C" fn() -> *mut AVFrame;
type FnFrameFree = unsafe extern "C" fn(*mut *mut AVFrame);
type FnFrameUnref = unsafe extern "C" fn(*mut AVFrame);

/// 已解析的 FFmpeg 函数表。`Ffmpeg` 被 `Arc` 共享；只要还有帧引用它就不能卸载。
pub struct Ffmpeg {
    _avutil: Lib,
    _avcodec: Lib,
    _avcodec_dll: &'static str,

    // avutil
    pub av_malloc: FnMalloc,
    pub av_free: FnFree,
    pub av_strerror: FnStrError,
    pub av_opt_next: FnOptNext,
    pub av_opt_set_int: FnOptSetInt,
    pub av_log_set_level: FnLogSetLevel,
    pub av_hwdevice_ctx_alloc: FnHwCtxAlloc,
    pub av_hwdevice_ctx_create: FnHwCtxCreate,
    pub av_hwdevice_find_type_by_name: FnHwTypeByName,
    pub av_hwframe_transfer_data: FnHwTransfer,
    pub av_hwdevice_ctx_init: FnHwCtxInit,
    pub av_hwdevice_get_type_name: FnHwTypeName,
    pub av_get_pix_fmt: FnGetPixFmt,
    pub av_buffer_unref: FnBufferUnref,
    pub av_buffer_ref: FnBufferRef,

    // avcodec
    pub avcodec_version: FnVersion,
    pub avcodec_find_decoder_by_name: FnFindDecoderByName,
    pub avcodec_alloc_context3: FnAllocCtx,
    pub avcodec_free_context: FnFreeCtx,
    pub avcodec_open2: FnOpen2,
    pub avcodec_send_packet: FnSendPacket,
    pub avcodec_receive_frame: FnReceiveFrame,
    pub avcodec_flush_buffers: FnFlush,
    pub av_packet_alloc: FnPacketAlloc,
    pub av_packet_free: FnPacketFree,
    pub av_packet_unref: FnPacketUnref,
    pub av_packet_from_data: FnPacketFromData,
    pub av_frame_alloc: FnFrameAlloc,
    pub av_frame_free: FnFrameFree,
    pub av_frame_unref: FnFrameUnref,
}

struct Lib(HMODULE);

// FFmpeg 的函数表只在加载后读取；每个 `Decoder` 独占自己的 `AVCodecContext`。
unsafe impl Send for Ffmpeg {}
unsafe impl Sync for Ffmpeg {}

impl Drop for Lib {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = FreeLibrary(self.0);
            }
        }
    }
}

macro_rules! sym {
    ($lib:expr, $dll:expr, $name:literal, $ty:ty) => {{
        let proc = unsafe { GetProcAddress($lib.0, s!($name)) }
            .ok_or_else(|| FfmpegError::MissingSymbol {
                dll: $dll.to_string(),
                symbol: $name.to_string(),
            })?;
        unsafe { std::mem::transmute::<_, $ty>(proc) }
    }};
}

impl Ffmpeg {
    /// 从 `dir` 里加载 `avcodec-63.dll` / `avutil-61.dll`。
    ///
    /// 依赖项（`swresample-7.dll` 等）由 `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR`
    /// 在同目录里找到，不依赖进程的 DLL 搜索路径。
    pub fn load(dir: &Path) -> Result<Self, FfmpegError> {
        if !dir.is_dir() {
            return Err(FfmpegError::DirNotFound(dir.to_path_buf()));
        }
        let load = |dll: &str| -> Result<Lib, FfmpegError> {
            let path = dir.join(dll);
            let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
            wide.push(0);
            let handle = unsafe {
                LoadLibraryExW(
                    PCWSTR::from_raw(wide.as_ptr()),
                    None,
                    windows::Win32::System::LibraryLoader::LOAD_LIBRARY_FLAGS(
                        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
                    ),
                )
            }
            .map_err(|e| FfmpegError::Load {
                dll: path.display().to_string(),
                source: e,
            })?;
            Ok(Lib(handle))
        };

        let avcodec = load(AVCODEC_DLL)?;
        let avutil = load(AVUTIL_DLL)?;

        let api = Ffmpeg {
            av_malloc: sym!(avutil, AVUTIL_DLL, "av_malloc", FnMalloc),
            av_free: sym!(avutil, AVUTIL_DLL, "av_free", FnFree),
            av_strerror: sym!(avutil, AVUTIL_DLL, "av_strerror", FnStrError),
            av_opt_next: sym!(avutil, AVUTIL_DLL, "av_opt_next", FnOptNext),
            av_opt_set_int: sym!(avutil, AVUTIL_DLL, "av_opt_set_int", FnOptSetInt),
            av_log_set_level: sym!(
                avutil,
                AVUTIL_DLL,
                "av_log_set_level",
                FnLogSetLevel
            ),
            av_hwdevice_ctx_alloc: sym!(
                avutil,
                AVUTIL_DLL,
                "av_hwdevice_ctx_alloc",
                FnHwCtxAlloc
            ),
            av_hwdevice_ctx_init: sym!(
                avutil,
                AVUTIL_DLL,
                "av_hwdevice_ctx_init",
                FnHwCtxInit
            ),
            av_hwdevice_ctx_create: sym!(
                avutil,
                AVUTIL_DLL,
                "av_hwdevice_ctx_create",
                FnHwCtxCreate
            ),
            av_hwdevice_find_type_by_name: sym!(
                avutil,
                AVUTIL_DLL,
                "av_hwdevice_find_type_by_name",
                FnHwTypeByName
            ),
            av_hwframe_transfer_data: sym!(
                avutil,
                AVUTIL_DLL,
                "av_hwframe_transfer_data",
                FnHwTransfer
            ),
            av_hwdevice_get_type_name: sym!(
                avutil,
                AVUTIL_DLL,
                "av_hwdevice_get_type_name",
                FnHwTypeName
            ),
            av_get_pix_fmt: sym!(avutil, AVUTIL_DLL, "av_get_pix_fmt", FnGetPixFmt),
            av_buffer_unref: sym!(avutil, AVUTIL_DLL, "av_buffer_unref", FnBufferUnref),
            av_buffer_ref: sym!(avutil, AVUTIL_DLL, "av_buffer_ref", FnBufferRef),

            avcodec_version: sym!(avcodec, AVCODEC_DLL, "avcodec_version", FnVersion),
            avcodec_find_decoder_by_name: sym!(
                avcodec,
                AVCODEC_DLL,
                "avcodec_find_decoder_by_name",
                FnFindDecoderByName
            ),
            avcodec_alloc_context3: sym!(
                avcodec,
                AVCODEC_DLL,
                "avcodec_alloc_context3",
                FnAllocCtx
            ),
            avcodec_free_context: sym!(
                avcodec,
                AVCODEC_DLL,
                "avcodec_free_context",
                FnFreeCtx
            ),
            avcodec_open2: sym!(avcodec, AVCODEC_DLL, "avcodec_open2", FnOpen2),
            avcodec_send_packet: sym!(
                avcodec,
                AVCODEC_DLL,
                "avcodec_send_packet",
                FnSendPacket
            ),
            avcodec_receive_frame: sym!(
                avcodec,
                AVCODEC_DLL,
                "avcodec_receive_frame",
                FnReceiveFrame
            ),
            avcodec_flush_buffers: sym!(
                avcodec,
                AVCODEC_DLL,
                "avcodec_flush_buffers",
                FnFlush
            ),
            av_packet_alloc: sym!(avcodec, AVCODEC_DLL, "av_packet_alloc", FnPacketAlloc),
            av_packet_free: sym!(avcodec, AVCODEC_DLL, "av_packet_free", FnPacketFree),
            av_packet_unref: sym!(avcodec, AVCODEC_DLL, "av_packet_unref", FnPacketUnref),
            av_packet_from_data: sym!(
                avcodec,
                AVCODEC_DLL,
                "av_packet_from_data",
                FnPacketFromData
            ),
            // av_frame_* 属于 libavutil（不是 libavcodec）
            av_frame_alloc: sym!(avutil, AVUTIL_DLL, "av_frame_alloc", FnFrameAlloc),
            av_frame_free: sym!(avutil, AVUTIL_DLL, "av_frame_free", FnFrameFree),
            av_frame_unref: sym!(avutil, AVUTIL_DLL, "av_frame_unref", FnFrameUnref),

            _avutil: avutil,
            _avcodec: avcodec,
            _avcodec_dll: AVCODEC_DLL,
        };
        Ok(api)
    }

    pub fn version(&self) -> u32 {
        unsafe { (self.avcodec_version)() }
    }

    pub fn version_string(&self) -> String {
        let v = self.version();
        format!("{}.{}.{}", v >> 16, (v >> 8) & 0xFF, v & 0xFF)
    }

    /// 把 AVERROR 转成可读文本。
    pub fn error_string(&self, err: i32) -> String {
        let mut buf = [0 as c_char; 256];
        let r = unsafe { (self.av_strerror)(err, buf.as_mut_ptr(), buf.len()) };
        if r < 0 {
            return format!("ffmpeg error {err}");
        }
        unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    }

    /// 按名字取 `AVPixelFormat` 数值（避免手抄 enum 序号）。
    pub fn pix_fmt(&self, name: &str) -> Option<i32> {
        let c = std::ffi::CString::new(name).ok()?;
        let v = unsafe { (self.av_get_pix_fmt)(c.as_ptr()) };
        (v >= 0).then_some(v)
    }

    /// `AVHWDeviceType` 的名字，用来校验我们写死的枚举值。
    pub fn hw_type_name(&self, ty: i32) -> Option<String> {
        let p = unsafe { (self.av_hwdevice_get_type_name)(ty) };
        if p.is_null() {
            None
        } else {
            Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
        }
    }

    /// 按名字取 `AVHWDeviceType`（cuda / d3d11va / qsv / amf …）
    pub fn hw_type_by_name(&self, name: &str) -> Option<i32> {
        let c = std::ffi::CString::new(name).ok()?;
        let v = unsafe { (self.av_hwdevice_find_type_by_name)(c.as_ptr()) };
        (v >= 0).then_some(v)
    }

    /// 分配一段带 AV_INPUT_BUFFER_PADDING_SIZE 尾部零填充的包数据。
    pub fn alloc_packet_buffer(&self, size: usize) -> Option<*mut u8> {
        const PADDING: usize = 64;
        let p = unsafe { (self.av_malloc)(size + PADDING) } as *mut u8;
        if p.is_null() {
            return None;
        }
        unsafe { std::ptr::write_bytes(p.add(size), 0, PADDING) };
        Some(p)
    }

    pub fn set_log_level(&self, level: i32) {
        unsafe { (self.av_log_set_level)(level) };
    }
}

use std::os::windows::ffi::OsStrExt;