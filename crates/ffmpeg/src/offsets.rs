//! 用 DLL 自己的 `AVOption` 表反推 `AVCodecContext` 的字段偏移。
//!
//! 为什么要这么绕：纯 Rust 路线不能靠 C 编译器帮我们算 `offsetof`，
//! 而 `AVCodecContext` 有上百个字段、手抄一遍等于埋内存破坏的地雷。
//! 但 FFmpeg 把很多字段的偏移**以数据形式**存在自己的 `AVOption` 表里
//! （`av_opt_next` 返回的 `AVOption.offset`），而 `hw_device_ctx` 后面紧跟着
//! `hwaccel_flags`，它正好是有 AVOption 的字段：
//!
//! ```text
//! AVCodecContext:  ... | hw_frames_ctx (ptr) | hw_device_ctx (ptr) | hwaccel_flags (int) | ...
//! ```
//!
//! 于是 `offset(hw_device_ctx) = offset(hwaccel_flags) - 8`。
//! 再用后面几个同样有 AVOption 的字段（`dct`/`idct`/`bits_per_*`/`threads`/
//! `thread_type`）的相对距离做**交叉校验**：这些距离只依赖
//! `vendor/ffmpeg/include/libavcodec/avcodec.h` 里那 8 个小字段的排列，
//! 全对得上才认为偏移可信。

use std::collections::HashMap;
use std::ffi::c_void;

use crate::api::Ffmpeg;
use crate::layout::{AVCodecContext, AVOption};

/// `hwaccel_flags` 之后每个锚点选项到它的字节距离，
/// 取自 avcodec.h 里 `hwaccel_flags` → `extra_hw_frames`(4) →
/// `error[8]`(64) → 各 int 字段(4 each)。
const ANCHORS: &[(&str, i32)] = &[
    ("hwaccel_flags", 0),
    ("dct", 72),
    ("idct", 76),
    ("bits_per_coded_sample", 80),
    ("bits_per_raw_sample", 84),
    ("threads", 88),
    ("thread_type", 92),
];

/// `hw_device_ctx` 与 `hwaccel_flags` 的距离（一个指针 + 对齐后正好 8）
const HW_BEFORE_HWACCEL_FLAGS: i32 = 8;

#[derive(Debug, Clone)]
pub struct CtxOffsets {
    /// `AVCodecContext::hw_device_ctx` 的字节偏移
    pub hw_device_ctx: usize,
    /// `AVCodecContext::thread_count` 的字节偏移
    pub thread_count: usize,
    /// 校验通过的锚点数量（调试用）
    pub anchors_matched: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum OffsetError {
    #[error("AVOption 表里找不到任何锚点（{found}/{total}），无法定位 hw_device_ctx")]
    NoAnchors { found: usize, total: usize },
    #[error("锚点偏移互相矛盾：{0:?}")]
    Inconsistent(Vec<(&'static str, i32)>),
    #[error("推得的 hw_device_ctx 偏移 {0} 不是 8 字节对齐")]
    Unaligned(usize),
}

/// 枚举 `ctx` 的 AVOption 表，返回 (名字 → 偏移) 中我们关心的那些。
fn option_offsets(api: &Ffmpeg, ctx: *mut AVCodecContext) -> HashMap<&'static str, i32> {
    let want: HashMap<&str, ()> = ANCHORS.iter().map(|(n, _)| (*n, ())).collect();
    let mut out = HashMap::new();
    let mut prev: *const AVOption = std::ptr::null();
    loop {
        let cur = unsafe { (api.av_opt_next)(ctx as *const c_void, prev) };
        if cur.is_null() {
            break;
        }
        let name_ptr = unsafe { (*cur).name };
        if !name_ptr.is_null() {
            let name = unsafe { std::ffi::CStr::from_ptr(name_ptr) }.to_string_lossy();
            if want.contains_key(name.as_ref()) {
                if let Some((canon, _)) = ANCHORS.iter().find(|(n, _)| *n == name) {
                    out.entry(*canon).or_insert(unsafe { (*cur).offset });
                }
            }
        }
        prev = cur;
    }
    out
}

/// 从已分配（但尚未 `avcodec_open2`）的上下文里推导偏移。
pub fn discover(api: &Ffmpeg, ctx: *mut AVCodecContext) -> Result<CtxOffsets, OffsetError> {
    let found = option_offsets(api, ctx);
    if found.is_empty() {
        return Err(OffsetError::NoAnchors {
            found: 0,
            total: ANCHORS.len(),
        });
    }

    let hw_accel_aligned = |off: i32| (off as usize) % 8 == 0;

    let mut samples: Vec<(&'static str, i32)> = Vec::new();
    for (name, distance) in ANCHORS {
        if let Some(off) = found.get(name) {
            // hwaccel_flags 自身：hw = off - 8；其它：hw = off - distance - 8
            let hw = *off - distance - HW_BEFORE_HWACCEL_FLAGS;
            samples.push((name, hw));
        }
    }
    let first = samples.first().map(|(_, v)| *v).unwrap_or(-1);
    let all_same = samples.iter().all(|(_, v)| *v == first);
    if !all_same || first < 0 {
        return Err(OffsetError::Inconsistent(samples));
    }

    // 位置合理性与对齐：hw_device_ctx 是结构体里的一个指针字段
    let hw = first as usize;
    if hw % 8 != 0 || !hw_accel_aligned(found["hwaccel_flags"]) || hw > 4096 {
        return Err(OffsetError::Unaligned(hw));
    }

    let thread_count = found
        .get("threads")
        .map(|off| *off as usize)
        .unwrap_or(hw);

    Ok(CtxOffsets {
        hw_device_ctx: hw,
        thread_count,
        anchors_matched: samples.len(),
    })
}

/// 写入 `hw_device_ctx`（`av_buffer_ref` 后的 `AVBufferRef*`）。
///
/// 调用前 [`discover`] 已保证偏移的自洽性；这里再要求目标槽位是 NULL
/// （`avcodec_alloc_context3` 出来必然是 NULL），避免写坏别的字段。
///
/// # Safety
/// `ctx` 必须是 `avcodec_alloc_context3` 返回的有效上下文；
/// `hw_ref` 必须是 `av_buffer_ref` 得到的、类型为 D3D11VA 的设备引用。
pub unsafe fn write_hw_device_ctx(
    ctx: *mut AVCodecContext,
    offsets: &CtxOffsets,
    hw_ref: *mut c_void,
) -> Result<(), &'static str> {
    let slot = unsafe { (ctx as *mut u8).add(offsets.hw_device_ctx) as *mut *mut c_void };
    let current = unsafe { *slot };
    if !current.is_null() {
        return Err("hw_device_ctx 槽位非空，疑似偏移错位");
    }
    unsafe { *slot = hw_ref };
    Ok(())
}