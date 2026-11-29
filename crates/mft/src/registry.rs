//! 注册 / 注销 / 状态。
//!
//! 注册需要**两套**东西（漏一个就是"注册了但枚举不到"）：
//!
//! ```text
//! HKCR\CLSID\{CLSID}\InprocServer32                       ← COM 创建实例
//! HKCR\MediaFoundation\Transforms\{clsid}                 ← MFTEnumEx 枚举
//!   (Default)   = 显示名
//!   InputTypes  = MFT_REGISTER_TYPE_INFO[]（每项 32 字节）
//!   OutputTypes = 同上
//!   MFTFlags    = DWORD，1 = MFT_ENUM_FLAG_SYNCMFT
//! HKCR\MediaFoundation\Transforms\Categories\{类别}\{clsid}  ← 空键，枚举索引
//! ```
//!
//! 键名是**不带花括号的小写** GUID（这是 `MFTRegister` 的实际行为，实测得来）。
//! `MFTRegister` 只会写 HKLM（需要管理员），所以每用户安装必须自己写 HKCU。

use std::path::{Path, PathBuf};

use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Registry::{HKEY, *};

use crate::guids::{CLSID_HEVC4K_MFT, MFT_FRIENDLY_NAME};
use crate::types;

const CATEGORY: GUID = MFT_CATEGORY_VIDEO_DECODER;

/// 注册表里的 GUID 写法：不带花括号、小写
pub fn guid_key(g: &GUID) -> String {
    let u = g.to_u128();
    let b = u.to_be_bytes();
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// CLSID 的常规写法：带花括号、大写
pub fn guid_to_reg(g: &GUID) -> String {
    format!("{{{}}}", guid_key(g).to_uppercase())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn ok(err: WIN32_ERROR) -> Result<(), String> {
    if err == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!("registry error {}", err.0))
    }
}

fn strip_extended(p: &Path) -> PathBuf {
    let s = p.display().to_string();
    match s.strip_prefix("\\\\?\\") {
        Some(rest) => PathBuf::from(rest),
        None => p.to_path_buf(),
    }
}

fn create(root: HKEY, subkey: &str) -> Result<HKEY, String> {
    let key = wide(subkey);
    let mut h = HKEY::default();
    let err = unsafe {
        RegCreateKeyExW(
            root,
            PCWSTR::from_raw(key.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            // 不指定 WOW64 视图：32 位进程就写/读 32 位视图，64 位进程就写/读 64 位视图。
            // "注册两份"正是靠这个 —— 两个 ctl 各跑一次，各写自己那一份。
            KEY_READ | KEY_WRITE,
            None,
            &mut h,
            None,
        )
    };
    ok(err)?;
    Ok(h)
}

fn open(root: HKEY, subkey: &str) -> Option<HKEY> {
    let key = wide(subkey);
    let mut h = HKEY::default();
    let err = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR::from_raw(key.as_ptr()),
            None,
            KEY_READ,
            &mut h,
        )
    };
    (err == ERROR_SUCCESS).then_some(h)
}

fn set_value(h: HKEY, name: Option<&str>, ty: REG_VALUE_TYPE, data: &[u8]) -> Result<(), String> {
    let n = name.map(wide);
    let pw = match &n {
        Some(v) => PCWSTR::from_raw(v.as_ptr()),
        None => PCWSTR::null(),
    };
    let err = unsafe { RegSetValueExW(h, pw, None, ty, Some(data)) };
    ok(err)
}

fn sz_bytes(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(|c| c.to_le_bytes())
        .collect()
}

fn set_string(h: HKEY, name: Option<&str>, value: &str) -> Result<(), String> {
    set_value(h, name, REG_SZ, &sz_bytes(value))
}

fn set_string_at(root: HKEY, subkey: &str, name: Option<&str>, value: &str) -> Result<(), String> {
    let h = create(root, subkey)?;
    let r = set_string(h, name, value);
    unsafe {
        let _ = RegCloseKey(h);
    }
    r
}

fn get_string(root: HKEY, subkey: &str, name: Option<&str>) -> Option<String> {
    let h = open(root, subkey)?;
    let n = name.map(wide);
    let pw = match &n {
        Some(v) => PCWSTR::from_raw(v.as_ptr()),
        None => PCWSTR::null(),
    };
    let mut buf = vec![0u8; 2048];
    let mut len = buf.len() as u32;
    let err = unsafe {
        RegQueryValueExW(
            h,
            pw,
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    };
    unsafe {
        let _ = RegCloseKey(h);
    }
    if err != ERROR_SUCCESS || len < 2 {
        return None;
    }
    let u16s: Vec<u16> = buf[..len as usize]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|c| *c != 0)
        .collect();
    Some(String::from_utf16_lossy(&u16s))
}

fn delete_tree(root: HKEY, subkey: &str) {
    let key = wide(subkey);
    unsafe {
        let _ = RegDeleteTreeW(root, PCWSTR::from_raw(key.as_ptr()));
    }
}

fn clsid_subkey() -> String {
    format!("Software\\Classes\\CLSID\\{}\\InprocServer32", guid_to_reg(&CLSID_HEVC4K_MFT))
}

fn clsid_root_subkey() -> String {
    format!("Software\\Classes\\CLSID\\{}", guid_to_reg(&CLSID_HEVC4K_MFT))
}

fn transform_subkey() -> String {
    format!(
        "Software\\Classes\\MediaFoundation\\Transforms\\{}",
        guid_key(&CLSID_HEVC4K_MFT)
    )
}

fn categories_subkey() -> String {
    format!(
        "Software\\Classes\\MediaFoundation\\Transforms\\Categories\\{}\\{}",
        guid_key(&CATEGORY),
        guid_key(&CLSID_HEVC4K_MFT)
    )
}

fn guid_bytes(g: &GUID) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&g.data1.to_le_bytes());
    out[4..6].copy_from_slice(&g.data2.to_le_bytes());
    out[6..8].copy_from_slice(&g.data3.to_le_bytes());
    out[8..16].copy_from_slice(&g.data4);
    out
}

fn type_info(major: GUID, subtype: GUID) -> MFT_REGISTER_TYPE_INFO {
    MFT_REGISTER_TYPE_INFO {
        guidMajorType: major,
        guidSubtype: subtype,
    }
}

/// 声明的输入/输出类型，注册表与 `MFTRegister` 用同一份
pub fn catalog() -> (Vec<MFT_REGISTER_TYPE_INFO>, Vec<MFT_REGISTER_TYPE_INFO>) {
    let inputs = vec![
        type_info(MFMediaType_Video, MFVideoFormat_HEVC),
        type_info(MFMediaType_Video, MFVideoFormat_HEVC_ES),
    ];
    let outputs = vec![
        type_info(MFMediaType_Video, MFVideoFormat_NV12),
        type_info(MFMediaType_Video, MFVideoFormat_P010),
    ];
    (inputs, outputs)
}

fn types_bytes(list: &[MFT_REGISTER_TYPE_INFO]) -> Vec<u8> {
    let mut out = Vec::with_capacity(list.len() * 32);
    for t in list {
        out.extend_from_slice(&guid_bytes(&t.guidMajorType));
        out.extend_from_slice(&guid_bytes(&t.guidSubtype));
    }
    out
}

/// 注册。`dll` 是 `hevcdecoder.dll` 的绝对路径。
///
/// `machine = false`：只写 HKCU，不弹 UAC。
/// 注册。`dll` 是 `hevcdecoder.dll` 的绝对路径。
///
/// `machine = false`：只写 HKCU，不弹 UAC。
///
/// 注意：**不用 `MFTRegister`**（虽然需求文档提到它）。原因：
/// `MFTRegister` 写的是 `HKCR`，而 HKCR 的写入会被 `HKCU\Software\Classes`
/// 里的同名键**重定向**（Windows 的 per-user class redirection）。
/// 一旦机器上已有一份每用户注册，`MFTRegister` 就会默默写进 HKCU，
/// 而 `MFTUnregister` 又会反过来把用户那份删掉 —— 实测踩过。
/// 所以我们按实测出的格式自己写两个根，两种模式互不干扰。
pub fn register(dll: &Path, machine: bool) -> Result<(), String> {
    let dll = dll
        .canonicalize()
        .map_err(|e| format!("DLL 路径不可用 {}: {e}", dll.display()))?;
    let dll = strip_extended(&dll);
    if !dll.is_file() {
        return Err(format!("DLL 不存在: {}", dll.display()));
    }
    let dll_str = dll.display().to_string();
    let root = if machine {
        HKEY_LOCAL_MACHINE
    } else {
        HKEY_CURRENT_USER
    };

    // ① COM CLSID
    set_string_at(root, &clsid_subkey(), None, &dll_str)?;
    set_string_at(root, &clsid_subkey(), Some("ThreadingModel"), "Both")?;

    // ② 枚举项（格式与 MFTRegister 写出来的完全一致）
    write_transform_key(root)?;
    Ok(())
}

/// 写枚举项（`(Default)`/`InputTypes`/`OutputTypes`/`MFTFlags` + Categories 索引）
fn write_transform_key(root: HKEY) -> Result<(), String> {
    let (inputs, outputs) = catalog();

    let h = create(root, &transform_subkey())?;
    let r = (|| -> Result<(), String> {
        set_string(h, None, MFT_FRIENDLY_NAME)?;
        set_value(h, Some("InputTypes"), REG_BINARY, &types_bytes(&inputs))?;
        set_value(h, Some("OutputTypes"), REG_BINARY, &types_bytes(&outputs))?;
        set_value(
            h,
            Some("MFTFlags"),
            REG_DWORD,
            &(MFT_ENUM_FLAG_SYNCMFT.0 as u32).to_le_bytes(),
        )?;
        Ok(())
    })();
    unsafe {
        let _ = RegCloseKey(h);
    }
    r?;

    // 枚举索引（空键）
    let cat = create(root, &categories_subkey())?;
    unsafe {
        let _ = RegCloseKey(cat);
    }
    Ok(())
}

/// 注销范围
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// 只动 HKCU（本用户）
    User,
    /// 只动 HKLM（需要管理员）
    Machine,
    /// 两边都动（默认，彻底回到 0 个）
    Both,
}

pub fn unregister(scope: Scope) -> Result<(), String> {
    let mut roots: Vec<HKEY> = Vec::new();
    match scope {
        Scope::User => roots.push(HKEY_CURRENT_USER),
        Scope::Machine => roots.push(HKEY_LOCAL_MACHINE),
        Scope::Both => {
            roots.push(HKEY_LOCAL_MACHINE);
            roots.push(HKEY_CURRENT_USER);
        }
    }
    // MFTUnregister 不调：它作用于 HKCR，会连带删掉另一个视图里的注册
    for root in roots {
        delete_tree(root, &categories_subkey());
        delete_tree(root, &transform_subkey());
        delete_tree(root, &clsid_root_subkey());
    }
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct Status {
    pub clsid_user: Option<String>,
    pub clsid_machine: Option<String>,
    pub transform_user: bool,
    pub transform_machine: bool,
}

impl Status {
    pub fn any(&self) -> bool {
        self.clsid_user.is_some() || self.clsid_machine.is_some()
    }

    pub fn dll_path(&self) -> Option<&str> {
        self.clsid_user
            .as_deref()
            .or(self.clsid_machine.as_deref())
    }
}

pub fn status() -> Status {
    Status {
        clsid_user: get_string(HKEY_CURRENT_USER, &clsid_subkey(), None),
        clsid_machine: get_string(HKEY_LOCAL_MACHINE, &clsid_subkey(), None),
        transform_user: open(HKEY_CURRENT_USER, &transform_subkey()).is_some(),
        transform_machine: open(HKEY_LOCAL_MACHINE, &transform_subkey()).is_some(),
    }
}

/// 注册前检查：系统里已有哪些 HEVC 解码器（含微软商店扩展）
pub fn foreign_hevc_decoders() -> usize {
    crate::probe::hevc_decoders(MFT_ENUM_FLAG_ALL)
        .into_iter()
        .filter(|m| m.clsid != CLSID_HEVC4K_MFT)
        .count()
}

#[allow(dead_code)]
fn _unused() {
    let _ = types::MIN_W;
}