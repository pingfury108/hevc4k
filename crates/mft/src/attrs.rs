//! `IMFAttributes` 的转发实现。
//!
//! 我们的属性存储本身就是 `MFCreateAttributes` 造的真对象；`GetAttributes()`
//! 返回它。但 `IMFTransform` 的规格要求解码器对象**同时**能 QI 到
//! `IMFAttributes`，所以这里把整套接口转发到那个对象上。
//!
//! 转发走的是 vtable（原始签名与 `IMFAttributes_Impl` 完全一致），
//! 避免 typed 包装在 slice/指针上的形态差异。

use windows::core::{Interface, GUID, Ref, Result as WinResult, BOOL, PWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;

use crate::mft::DecoderMft_Impl;

macro_rules! fwd {
    ($self:ident, $name:ident ( $($arg:expr),* )) => {{
        let vt = Interface::vtable(&$self.attributes);
        let raw = Interface::as_raw(&$self.attributes);
        unsafe { (vt.$name)(raw, $($arg),*) }
    }};
}

macro_rules! fwd_get {
    ($self:ident, $name:ident ( $($arg:expr),* ), $ty:ty) => {{
        let mut out: $ty = unsafe { std::mem::zeroed() };
        fwd!($self, $name($($arg,)* &mut out)).ok()?;
        Ok(out)
    }};
}

impl IMFAttributes_Impl for DecoderMft_Impl {
    fn GetItem(&self, guidkey: *const GUID, pvalue: *mut PROPVARIANT) -> WinResult<()> {
        fwd!(self, GetItem(guidkey, pvalue)).ok()
    }

    fn GetItemType(&self, guidkey: *const GUID) -> WinResult<MF_ATTRIBUTE_TYPE> {
        fwd_get!(self, GetItemType(guidkey), MF_ATTRIBUTE_TYPE)
    }

    fn CompareItem(&self, guidkey: *const GUID, value: *const PROPVARIANT) -> WinResult<BOOL> {
        fwd_get!(self, CompareItem(guidkey, value), BOOL)
    }

    fn Compare(
        &self,
        ptheirs: Ref<IMFAttributes>,
        matchtype: MF_ATTRIBUTES_MATCH_TYPE,
    ) -> WinResult<BOOL> {
        let raw = match ptheirs.as_ref() {
            Some(a) => Interface::as_raw(a) as *mut core::ffi::c_void,
            None => std::ptr::null_mut(),
        };
        fwd_get!(self, Compare(raw, matchtype), BOOL)
    }

    fn GetUINT32(&self, guidkey: *const GUID) -> WinResult<u32> {
        fwd_get!(self, GetUINT32(guidkey), u32)
    }

    fn GetUINT64(&self, guidkey: *const GUID) -> WinResult<u64> {
        fwd_get!(self, GetUINT64(guidkey), u64)
    }

    fn GetDouble(&self, guidkey: *const GUID) -> WinResult<f64> {
        fwd_get!(self, GetDouble(guidkey), f64)
    }

    fn GetGUID(&self, guidkey: *const GUID) -> WinResult<GUID> {
        fwd_get!(self, GetGUID(guidkey), GUID)
    }

    fn GetStringLength(&self, guidkey: *const GUID) -> WinResult<u32> {
        fwd_get!(self, GetStringLength(guidkey), u32)
    }

    fn GetString(
        &self,
        guidkey: *const GUID,
        pwszvalue: PWSTR,
        cchbufsize: u32,
        pcchlength: *mut u32,
    ) -> WinResult<()> {
        fwd!(self, GetString(
            guidkey,
            pwszvalue,
            cchbufsize,
            pcchlength
        ))
        .ok()
    }

    fn GetAllocatedString(
        &self,
        guidkey: *const GUID,
        ppwszvalue: *mut PWSTR,
        pcchlength: *mut u32,
    ) -> WinResult<()> {
        fwd!(self, GetAllocatedString(guidkey, ppwszvalue, pcchlength)).ok()
    }

    fn GetBlobSize(&self, guidkey: *const GUID) -> WinResult<u32> {
        fwd_get!(self, GetBlobSize(guidkey), u32)
    }

    fn GetBlob(
        &self,
        guidkey: *const GUID,
        pbuf: *mut u8,
        cbbufsize: u32,
        pcbblobsize: *mut u32,
    ) -> WinResult<()> {
        fwd!(self, GetBlob(guidkey, pbuf, cbbufsize, pcbblobsize)).ok()
    }

    fn GetAllocatedBlob(
        &self,
        guidkey: *const GUID,
        ppbuf: *mut *mut u8,
        pcbsize: *mut u32,
    ) -> WinResult<()> {
        fwd!(self, GetAllocatedBlob(guidkey, ppbuf, pcbsize)).ok()
    }

    fn GetUnknown(
        &self,
        guidkey: *const GUID,
        riid: *const GUID,
        ppv: *mut *mut core::ffi::c_void,
    ) -> WinResult<()> {
        fwd!(self, GetUnknown(guidkey, riid, ppv)).ok()
    }

    fn SetItem(&self, guidkey: *const GUID, value: *const PROPVARIANT) -> WinResult<()> {
        fwd!(self, SetItem(guidkey, value)).ok()
    }

    fn DeleteItem(&self, guidkey: *const GUID) -> WinResult<()> {
        fwd!(self, DeleteItem(guidkey)).ok()
    }

    fn DeleteAllItems(&self) -> WinResult<()> {
        fwd!(self, DeleteAllItems()).ok()
    }

    fn SetUINT32(&self, guidkey: *const GUID, unvalue: u32) -> WinResult<()> {
        fwd!(self, SetUINT32(guidkey, unvalue)).ok()
    }

    fn SetUINT64(&self, guidkey: *const GUID, unvalue: u64) -> WinResult<()> {
        fwd!(self, SetUINT64(guidkey, unvalue)).ok()
    }

    fn SetDouble(&self, guidkey: *const GUID, fvalue: f64) -> WinResult<()> {
        fwd!(self, SetDouble(guidkey, fvalue)).ok()
    }

    fn SetGUID(&self, guidkey: *const GUID, guidvalue: *const GUID) -> WinResult<()> {
        fwd!(self, SetGUID(guidkey, guidvalue)).ok()
    }

    fn SetString(&self, guidkey: *const GUID, wszvalue: &windows::core::PCWSTR) -> WinResult<()> {
        fwd!(self, SetString(guidkey, *wszvalue)).ok()
    }

    fn SetBlob(&self, guidkey: *const GUID, pbuf: *const u8, cbbufsize: u32) -> WinResult<()> {
        fwd!(self, SetBlob(guidkey, pbuf, cbbufsize)).ok()
    }

    fn SetUnknown(
        &self,
        guidkey: *const GUID,
        punknown: Ref<windows::core::IUnknown>,
    ) -> WinResult<()> {
        let raw = match punknown.as_ref() {
            Some(u) => Interface::as_raw(u) as *mut core::ffi::c_void,
            None => std::ptr::null_mut(),
        };
        fwd!(self, SetUnknown(guidkey, raw)).ok()
    }

    fn LockStore(&self) -> WinResult<()> {
        fwd!(self, LockStore()).ok()
    }

    fn UnlockStore(&self) -> WinResult<()> {
        fwd!(self, UnlockStore()).ok()
    }

    fn GetCount(&self) -> WinResult<u32> {
        fwd_get!(self, GetCount(), u32)
    }

    fn GetItemByIndex(
        &self,
        unindex: u32,
        pguidkey: *mut GUID,
        pvalue: *mut PROPVARIANT,
    ) -> WinResult<()> {
        fwd!(self, GetItemByIndex(unindex, pguidkey, pvalue)).ok()
    }

    fn CopyAllItems(&self, pdest: Ref<IMFAttributes>) -> WinResult<()> {
        let raw = match pdest.as_ref() {
            Some(a) => Interface::as_raw(a) as *mut core::ffi::c_void,
            None => std::ptr::null_mut(),
        };
        fwd!(self, CopyAllItems(raw)).ok()
    }
}