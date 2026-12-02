//! 把 FFmpeg 的 D3D11 纹理包成 `IMFSample` 的 buffer。
//!
//! 这里不能直接用 `MFCreateDXGISurfaceBuffer`：那样纹理的所有权留在 FFmpeg
//! 的帧池里，样本被 MF 释放之前纹理可能已经被复用（画面撕裂）。所以自己实现
//! `IMFMediaBuffer` / `IMF2DBuffer` / `IMFDXGIBuffer`，把 `FrameHold` 揣在
//! 里面 —— 样本析构 → `FrameHold` 析构 → 纹理回到 FFmpeg 的池，时机正好。

use hevc4k_ffmpeg::decode::FrameHold;
use windows::core::{implement, GUID, Interface, Ref, Result as WinResult, BOOL};
use windows::Win32::Foundation::{E_NOTIMPL, E_POINTER};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMF2DBuffer_Impl, IMFDXGIBuffer, IMFDXGIBuffer_Impl, IMFMediaBuffer,
    IMFMediaBuffer_Impl,
};

#[implement(IMFMediaBuffer, IMF2DBuffer, IMFDXGIBuffer)]
pub struct DxgiFrameBuffer {
    texture: ID3D11Texture2D,
    slice: u32,
    width: u32,
    height: u32,
    /// 持有 AVFrame，避免纹理被解码器回收；我们自己上传的纹理则为 None
    _hold: Option<FrameHold>,
}

// 纹理与 AVFrame 的访问都由 MF 的样本生命周期串行化
unsafe impl Send for DxgiFrameBuffer {}
unsafe impl Sync for DxgiFrameBuffer {}

/// 只用来把 AVFrame 的生命周期挂到 `IMFSample` 上。
///
/// 共享 MF 设备解码时，纹理来自 FFmpeg 的帧池；MF 释放样本之前不能回收。
/// 标准 `MFCreateDXGISurfaceBuffer` 不持有 AVFrame，所以把它作为一个
/// `IUnknown` 属性挂在样本上。
#[implement(IMFMediaBuffer)]
pub struct FrameKeepAlive {
    _hold: FrameHold,
}

unsafe impl Send for FrameKeepAlive {}
unsafe impl Sync for FrameKeepAlive {}

impl FrameKeepAlive {
    pub fn new(hold: FrameHold) -> windows::core::IUnknown {
        let obj: IMFMediaBuffer = FrameKeepAlive { _hold: hold }.into();
        obj.cast::<windows::core::IUnknown>()
            .expect("IMFMediaBuffer → IUnknown")
    }
}

impl IMFMediaBuffer_Impl for FrameKeepAlive_Impl {
    fn Lock(
        &self,
        _ppbbuffer: *mut *mut u8,
        _pcbmaxlength: *mut u32,
        _pcbcurrentlength: *mut u32,
    ) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn Unlock(&self) -> WinResult<()> {
        Ok(())
    }

    fn GetCurrentLength(&self) -> WinResult<u32> {
        Ok(0)
    }

    fn SetCurrentLength(&self, _cbcurrentlength: u32) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetMaxLength(&self) -> WinResult<u32> {
        Ok(0)
    }
}

impl DxgiFrameBuffer {
    pub fn new(
        texture: ID3D11Texture2D,
        slice: u32,
        width: u32,
        height: u32,
        hold: Option<FrameHold>,
    ) -> Self {
        Self {
            texture,
            slice,
            width,
            height,
            _hold: hold,
        }
    }
}

impl IMFMediaBuffer_Impl for DxgiFrameBuffer_Impl {
    fn Lock(
        &self,
        _ppbbuffer: *mut *mut u8,
        _pcbmaxlength: *mut u32,
        _pcbcurrentlength: *mut u32,
    ) -> WinResult<()> {
        // 显存里的帧不支持线性 Lock，客户端应该走 IMF2DBuffer/IMFDXGIBuffer
        Err(E_NOTIMPL.into())
    }

    fn Unlock(&self) -> WinResult<()> {
        Ok(())
    }

    fn GetCurrentLength(&self) -> WinResult<u32> {
        Ok(self.width * self.height * 3)
    }

    fn SetCurrentLength(&self, _cbcurrentlength: u32) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetMaxLength(&self) -> WinResult<u32> {
        Ok(self.width * self.height * 3)
    }
}

impl IMF2DBuffer_Impl for DxgiFrameBuffer_Impl {
    fn Lock2D(&self, _ppbscanline0: *mut *mut u8, _plpitch: *mut i32) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn Unlock2D(&self) -> WinResult<()> {
        Ok(())
    }

    fn GetScanline0AndPitch(&self, _pbscanline0: *mut *mut u8, _plpitch: *mut i32) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn IsContiguousFormat(&self) -> WinResult<BOOL> {
        Ok(false.into())
    }

    fn GetContiguousLength(&self) -> WinResult<u32> {
        Ok(self.width * self.height * 3)
    }

    fn ContiguousCopyTo(&self, _pbdestbuffer: *mut u8, _cbdestbuffer: u32) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn ContiguousCopyFrom(&self, _pbsrcbuffer: *const u8, _cbsrcbuffer: u32) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }
}

impl IMFDXGIBuffer_Impl for DxgiFrameBuffer_Impl {
    fn GetResource(&self, riid: *const GUID, ppvobject: *mut *mut core::ffi::c_void) -> WinResult<()> {
        if ppvobject.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { (*ppvobject) = std::ptr::null_mut() };
        let wanted = unsafe { *riid };
        // IMFDXGIBuffer::GetResource 只接受 ID3D11Texture2D
        if wanted != ID3D11Texture2D::IID {
            return Err(windows::Win32::Foundation::E_NOINTERFACE.into());
        }
        let unk: windows::core::IUnknown = self.texture.cast()?;
        unsafe { (*ppvobject) = unk.into_raw() };
        Ok(())
    }

    fn GetSubresourceIndex(&self) -> WinResult<u32> {
        Ok(self.slice)
    }

    fn GetUnknown(
        &self,
        _guid: *const GUID,
        _riid: *const GUID,
        ppvobject: *mut *mut core::ffi::c_void,
    ) -> WinResult<()> {
        if !ppvobject.is_null() {
            unsafe { (*ppvobject) = std::ptr::null_mut() };
        }
        Err(E_NOTIMPL.into())
    }

    fn SetUnknown(&self, _guid: *const GUID, _punkdata: Ref<windows::core::IUnknown>) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }
}
