//! HEVC4K MFT：解码器 COM 组件 + 注册/枚举辅助。
//!
//! 导出 `DllGetClassObject`/`DllCanUnloadNow`，编译成 `hevcdecoder.dll`。

#![cfg(windows)]
#![allow(non_snake_case)]

pub mod attrs;
pub mod dxgi;
pub mod guids;
pub mod mft;

pub mod probe;
pub mod registry;
pub mod types;

pub use mft::DecoderMft;

use std::ffi::c_void;
use std::path::PathBuf;

use windows::core::{GUID, HRESULT, Interface, IUnknown, PCWSTR};
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, E_NOINTERFACE, E_POINTER, HMODULE, S_FALSE, S_OK};
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::IClassFactory;

/// `MF_E_PLUGIN_NOT_ENABLED`（windows crate 没导出这个 HRESULT）
pub const MF_E_PLUGIN_NOT_ENABLED: HRESULT = HRESULT(0xC00D_36E6_u32 as i32);

/// `HRESULT` → `windows::core::Error`（内部错误转换）
pub(crate) fn ffi_err(hr: HRESULT) -> windows::core::Error {
    windows::core::Error::from_hresult(hr)
}

/// 启动/关闭 Media Foundation（调用方负责配对）
pub fn mf_startup() -> windows::core::Result<()> {
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }
}

pub fn mf_shutdown() {
    unsafe {
        let _ = MFShutdown();
    }
}

/// 本模块（DLL 或 exe）所在目录 —— FFmpeg DLL 就放在这里
pub fn runtime_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("HEVC4K_FFMPEG_DIR") {
        return Some(PathBuf::from(dir));
    }
    module_path().and_then(|p| p.parent().map(|d| d.to_path_buf()))
}

pub fn module_path() -> Option<PathBuf> {
    module_path_of(DllGetClassObject as *const u16)
}

/// 某个地址属于哪个模块（崩溃时定位用）
pub fn module_path_of(address: *const u16) -> Option<PathBuf> {
    unsafe {
        let mut h = HMODULE::default();
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR::from_raw(address),
            &mut h,
        )
        .ok()?;
        let mut buf = vec![0u16; 1024];
        let n = GetModuleFileNameW(Some(h), &mut buf);
        if n == 0 {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..n as usize])))
    }
}

#[no_mangle]
pub extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        if rclsid.is_null() || riid.is_null() || ppv.is_null() {
            return E_POINTER;
        }
        *ppv = std::ptr::null_mut();
        if *rclsid != guids::CLSID_HEVC4K_MFT {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IClassFactory = mft::ClassFactory.into();
        let unknown: IUnknown = factory.into();
        match cast_to(&unknown, &*riid) {
            Some(p) => {
                *ppv = p;
                S_OK
            }
            None => E_NOINTERFACE,
        }
    }
}

/// 永远不卸载：MFT 被枚举出来后客户端可能长期持有，卸载判断的收益
/// 远小于"进程里还有谁的指针"这件事的风险。
#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

/// 按 `riid` 动态取接口指针（`+1` 引用）
pub(crate) fn cast_to(unknown: &IUnknown, riid: &GUID) -> Option<*mut c_void> {
    macro_rules! try_iface {
        ($($t:ty),*) => {$(
            if *riid == <$t as Interface>::IID {
                return Some(unknown.cast::<$t>().ok()?.into_raw());
            }
        )*};
    }
    if *riid == IUnknown::IID {
        return Some(unsafe { std::mem::transmute_copy(unknown) });
    }
    try_iface!(
        IMFTransform,
        IMFAttributes,
        IMFGetService,
        ICodecAPI,
        IMFRealTimeClient,
        IMFQualityAdvise,
        IMFQualityAdvise2,
        IMFRateControl,
        IMFRateSupport,
        IClassFactory
    );
    None
}
