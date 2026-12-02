//! `hevc4kctl` —— 现场诊断工具。
//!
//! probe / status / register / unregister / verify / selftest / ffmpeg

#![cfg(windows)]
#![allow(non_snake_case)]

mod selftest;

use std::path::{Path, PathBuf};
use std::time::Instant;

use hevcdecoder::{guids, mf_shutdown, mf_startup, probe, registry, types};
use windows::core::{HSTRING, Interface, PCWSTR, GUID};
use windows::Win32::Media::MediaFoundation::*;

fn main() {
    install_crash_logger();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("help");
    let code = match cmd {
        "probe" => with_mf(|| probe_cmd(&args[1..])),
        "status" => cmd_status(),
        "register" => with_mf(|| register_cmd(&args[1..])),
        "unregister" => with_mf(|| unregister_cmd(&args[1..])),
        "verify" => with_mf(|| verify_cmd(&args[1..])),
        "selftest" => with_mf(selftest::run),
        "ffmpeg" => cmd_ffmpeg(&args[1..]),
        "version" | "--version" | "-V" => {
            println!(
                "hevc4kctl {} ({}-{})",
                guids::VERSION,
                std::env::consts::OS,
                std::env::consts::ARCH
            );
            0
        }
        _ => {
            usage();
            2
        }
    };
    std::process::exit(code);
}

fn install_crash_logger() {
    unsafe {
        windows::Win32::System::Diagnostics::Debug::SetUnhandledExceptionFilter(Some(on_crash));
    }
}

unsafe extern "system" fn on_crash(
    info: *const windows::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
) -> i32 {
    let mut msg = String::from("[crash] ");
    if !info.is_null() {
        let rec = unsafe { (*info).ExceptionRecord };
        if !rec.is_null() {
            let code = unsafe { (*rec).ExceptionCode };
            let addr = unsafe { (*rec).ExceptionAddress };
            msg.push_str(&format!("code={:#x} addr={addr:?} ", code.0));
            if let Some(p) = hevcdecoder::module_path_of(addr as *const u16) {
                msg.push_str(&format!("module={}", p.display()));
            }
        }
    }
    hevc4k_ffmpeg::log::write_line(&msg);
    eprintln!("{msg}");
    // 调用栈：定位"调用地址 0"的凶手
    let mut frames = [std::ptr::null_mut::<core::ffi::c_void>(); 24];
    let n = unsafe {
        windows::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(
            0,
            &mut frames,
            None,
        )
    };
    for f in frames.iter().take(n as usize) {
        let addr = *f as usize;
        let module = hevcdecoder::module_path_of(addr as *const u16)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "?".into());
        let line = format!("  [{addr:#x}] {module}");
        hevc4k_ffmpeg::log::write_line(&line);
        eprintln!("{line}");
    }
    0
}

fn usage() {
    println!(
        "hevc4kctl {}\n\
         \n\
         用法:\n\
         \x20 probe                列出系统里所有 HEVC 解码 MFT\n\
         \x20 status               本组件注册状态\n\
         \x20 register [--machine] [--dll <path>] [--force]\n\
         \x20 unregister [--machine|--user]   注销（默认两边都清）\n\
         \x20 verify <file|url> [--frames N] [--cpu] [--hw] [--p010] [--seek N] [--position S]\n\
         \x20 selftest             跑一遍协议合规断言（需已注册）\n\
         \x20 ffmpeg [--dir <path>]  FFmpeg 加载与 ABI 偏移自检\n",
        guids::VERSION
    );
}

fn with_mf(f: impl FnOnce() -> i32) -> i32 {
    if let Err(e) = mf_startup() {
        eprintln!("MFStartup 失败: {e}");
        return 1;
    }
    let code = f();
    mf_shutdown();
    code
}

fn probe_cmd(rest: &[String]) -> i32 {
    let exit_code = rest.iter().any(|s| s == "--exit-code");
    let all = probe::hevc_decoders(MFT_ENUM_FLAG_ALL);
    let sync = probe::hevc_decoders(MFT_ENUM_FLAG_SYNCMFT);
    println!("HEVC 解码 MFT（MFT_ENUM_FLAG_ALL）: {} 个", all.len());
    for m in &all {
        println!(
            "  - {} {}{}",
            if m.name.is_empty() { "(无名)" } else { &m.name },
            registry::guid_to_reg(&m.clsid),
            if m.loads {
                String::new()
            } else {
                format!("  [激活失败: {}]", m.note)
            }
        );
    }
    println!("其中默认枚举（SYNCMFT）可见: {} 个", sync.len());
    let st = registry::status();
    println!(
        "HEVC4K: user={:?} machine={:?} transform(user={} machine={})",
        st.clsid_user, st.clsid_machine, st.transform_user, st.transform_machine
    );
    if exit_code {
        // 给安装器脚本用：3 = 系统里已有**别人的** HEVC 解码器（默认不覆盖）
        let ours = all
            .iter()
            .filter(|m| m.clsid == hevcdecoder::guids::CLSID_HEVC4K_MFT)
            .count();
        if all.len() > ours {
            return 3;
        }
    }
    0
}

fn cmd_status() -> i32 {
    let st = registry::status();
    println!("HEVC4K {}", guids::VERSION);
    match &st.clsid_user {
        Some(p) => println!("  每用户注册: {p}"),
        None => println!("  每用户注册: 无"),
    }
    match &st.clsid_machine {
        Some(p) => println!("  每机注册:   {p}"),
        None => println!("  每机注册:   无"),
    }
    println!(
        "  枚举项:     user={} machine={}",
        st.transform_user, st.transform_machine
    );
    if let Some(p) = st.dll_path() {
        let exists = Path::new(p).is_file();
        println!("  DLL:        {p} (存在={exists})");
        if let Some(dir) = Path::new(p).parent() {
            let ac = dir.join(hevc4k_ffmpeg::api::AVCODEC_DLL);
            println!(
                "  FFmpeg:     {} (存在={})",
                ac.display(),
                ac.is_file()
            );
        }
    }
    0
}

fn dll_path(rest: &[String]) -> PathBuf {
    if let Some(i) = rest.iter().position(|s| s == "--dll") {
        if let Some(p) = rest.get(i + 1) {
            return PathBuf::from(p);
        }
    }
    // 默认：exe 同目录的 hevcdecoder.dll
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    exe.parent()
        .unwrap_or(Path::new("."))
        .join("hevcdecoder.dll")
}

fn register_cmd(rest: &[String]) -> i32 {
    let machine = rest.iter().any(|s| s == "--machine");
    let force = rest.iter().any(|s| s == "--force");
    let dll = dll_path(rest);
    if !dll.is_file() {
        eprintln!("找不到 DLL: {}", dll.display());
        return 1;
    }
    let foreign = registry::foreign_hevc_decoders();
    if foreign > 0 && !force {
        eprintln!("检测到 {foreign} 个其它 HEVC 解码器（可能是商店扩展）。");
        eprintln!("默认不覆盖；确需安装请加 --force");
        return 3;
    }
    match registry::register(&dll, machine) {
        Ok(()) => {
            println!(
                "已注册（{}）: {}",
                if machine { "每机" } else { "每用户" },
                dll.display()
            );
            0
        }
        Err(e) => {
            eprintln!("注册失败: {e}");
            1
        }
    }
}

fn unregister_cmd(rest: &[String]) -> i32 {
    let scope = if rest.iter().any(|s| s == "--machine") {
        registry::Scope::Machine
    } else if rest.iter().any(|s| s == "--user") {
        registry::Scope::User
    } else {
        registry::Scope::Both
    };
    match registry::unregister(scope) {
        Ok(()) => {
            println!(
                "已注销（{}）",
                match scope {
                    registry::Scope::User => "每用户",
                    registry::Scope::Machine => "每机",
                    registry::Scope::Both => "每用户 + 每机",
                }
            );
            0
        }
        Err(e) => {
            eprintln!("注销失败: {e}");
            1
        }
    }
}

fn cmd_ffmpeg(rest: &[String]) -> i32 {
    let dir = if let Some(i) = rest.iter().position(|s| s == "--dir") {
        rest.get(i + 1).map(PathBuf::from)
    } else {
        None
    }
    .or_else(|| std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())))
    .unwrap_or_else(|| PathBuf::from("."));

    let api = match hevc4k_ffmpeg::Ffmpeg::load(&dir) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("FFmpeg 加载失败（{}）: {e}", dir.display());
            return 1;
        }
    };
    println!("FFmpeg avcodec {}", api.version_string());
    for name in ["yuv420p", "yuv420p10le", "nv12", "p010le", "d3d11"] {
        println!("  pix_fmt {name} = {:?}", api.pix_fmt(name));
    }
    println!(
        "  hw type 7 = {:?}",
        api.hw_type_name(hevc4k_ffmpeg::layout::AV_HWDEVICE_TYPE_D3D11VA)
    );
    let api = std::sync::Arc::new(api);
    match hevc4k_ffmpeg::decode::discover_offsets(&api) {
        Ok(o) => {
            println!(
                "  AVCodecContext 偏移自检通过: hw_device_ctx @ {}, thread_count @ {}, 锚点 {}/7",
                o.hw_device_ctx, o.thread_count, o.anchors_matched
            );
            0
        }
        Err(e) => {
            eprintln!("  偏移自检失败: {e}");
            1
        }
    }
}

fn log_tail(lines: usize) -> Vec<String> {
    let tmp = std::env::var("TEMP").unwrap_or_else(|_| "C:\\Windows\\Temp".into());
    let path = Path::new(&tmp).join("hevc4k.log");
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

fn verify_cmd(rest: &[String]) -> i32 {
    let Some(file) = rest.iter().find(|s| !s.starts_with("--")) else {
        eprintln!("用法: hevc4kctl verify <file.mp4> [--frames N] [--cpu]");
        return 2;
    };
    let path = Path::new(file);
    let is_url = file.starts_with("http://") || file.starts_with("https://");
    if !is_url && !path.is_file() {
        eprintln!("文件不存在: {file}");
        return 2;
    }
    let max_frames: usize = rest
        .iter()
        .position(|s| s == "--frames")
        .and_then(|i| rest.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    let force_cpu = rest.iter().any(|s| s == "--cpu");
    let hardware = rest.iter().any(|s| s == "--hw");
    let want_p010 = rest.iter().any(|s| s == "--p010");
    let seeks: usize = rest
        .iter()
        .position(|s| s == "--seek")
        .and_then(|i| rest.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let position: Option<f64> = rest
        .iter()
        .position(|s| s == "--position")
        .and_then(|i| rest.get(i + 1))
        .and_then(|s| s.parse().ok());

    // 打开诊断日志，稍后打印尾巴看用了哪个后端
    std::env::set_var("HEVC4K_LOG", "1");
    hevc4kdecoder_log_banner();

    match run_verify(
        path,
        max_frames,
        force_cpu,
        hardware,
        want_p010,
        seeks,
        position,
    ) {
        Ok(()) => {
            println!("\n--- 解码日志 ---");
            for l in log_tail(25) {
                println!("{l}");
            }
            0
        }
        Err(e) => {
            eprintln!("verify 失败: {e}");
            println!("\n--- 解码日志 ---");
            for l in log_tail(25) {
                println!("{l}");
            }
            1
        }
    }
}

/// 造一个 VT_I8 的 PROPVARIANT（SourceReader 的 seek 位置单位是 100ns）
fn propvariant_i8(v: i64) -> windows::Win32::System::Com::StructuredStorage::PROPVARIANT {
    let mut out: windows::Win32::System::Com::StructuredStorage::PROPVARIANT =
        unsafe { std::mem::zeroed() };
    let p = &mut out as *mut _ as *mut u8;
    unsafe {
        *(p as *mut u16) = 20; // VT_I8
        *(p.add(8) as *mut i64) = v;
    }
    out
}

fn hevc4kdecoder_log_banner() {
    hevc4k_ffmpeg::log::write_line("--- hevc4kctl verify ---");
}

/// 造一个 D3D11 设备管理器属性集，让 SourceReader 走 DXVA 通路。
fn make_hw_attributes() -> Result<IMFAttributes, String> {
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    };

    let mut raw: Option<ID3D11Device> = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut raw),
            None,
            None,
        )
    }
    .map_err(|e| format!("D3D11CreateDevice 失败: {e}"))?;
    let device = raw.ok_or_else(|| "D3D11CreateDevice 没有返回设备".to_string())?;

    // MF 的 DXGI 设备管理器要求设备开启多线程保护
    {
        use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
        if let Ok(mt) = device.cast::<ID3D10Multithread>() {
            let _ = unsafe { mt.SetMultithreadProtected(true) };
        }
    }

    let mut token = 0u32;
    let mut mgr: Option<IMFDXGIDeviceManager> = None;
    unsafe { MFCreateDXGIDeviceManager(&mut token, &mut mgr) }
        .map_err(|e| format!("MFCreateDXGIDeviceManager 失败: {e}"))?;
    let mgr = mgr.ok_or_else(|| "设备管理器为空".to_string())?;
    unsafe { mgr.ResetDevice(&device, token) }
        .map_err(|e| format!("ResetDevice 失败: {e}"))?;

    let mut attrs: Option<IMFAttributes> = None;
    unsafe { MFCreateAttributes(&mut attrs, 2) }.map_err(|e| e.to_string())?;
    let attrs = attrs.ok_or_else(|| "属性集为空".to_string())?;
    unsafe { attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &mgr) }
        .map_err(|e| format!("SetUnknown(D3D_MANAGER) 失败: {e}"))?;
    Ok(attrs)
}

fn run_verify(
    path: &Path,
    max_frames: usize,
    force_cpu: bool,
    hardware: bool,
    want_p010: bool,
    seeks: usize,
    position: Option<f64>,
) -> Result<(), String> {
    // 强制软解时通过环境变量让 MFT 不接受 D3D 设备
    if force_cpu {
        std::env::set_var("HEVC4K_FORCE_CPU", "1");
    }
    let url = HSTRING::from(path.to_string_lossy().to_string());

    // --hw：把 D3D11 设备交给 reader，下游解码器会收到 MFT_MESSAGE_SET_D3D_MANAGER
    let reader_attrs = if hardware {
        Some(make_hw_attributes()?)
    } else {
        None
    };
    let reader = unsafe {
        MFCreateSourceReaderFromURL(
            PCWSTR::from_raw(url.as_ptr()),
            reader_attrs.as_ref(),
        )
    }
    .map_err(|e| format!("MFCreateSourceReaderFromURL 失败: {e}"))?;

    unsafe {
        reader
            .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .map_err(|e| format!("关闭全部流失败: {e}"))?;
        reader
            .SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)
            .map_err(|e| format!("开启视频流失败: {e}"))?;
    }

    // 让 reader 输出未压缩帧：它会插解码器 + 转换器
    let out_mt = {
        let mt = unsafe { MFCreateMediaType() }.map_err(|e| e.to_string())?;
        unsafe {
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| e.to_string())?;
            mt.SetGUID(
                &MF_MT_SUBTYPE,
                if want_p010 {
                    &MFVideoFormat_P010
                } else {
                    &MFVideoFormat_NV12
                },
            )
            .map_err(|e| e.to_string())?;
        }
        mt
    };
    unsafe {
        reader
            .SetCurrentMediaType(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                None,
                &out_mt,
            )
            .map_err(|e| format!("设置输出类型失败: {e}"))?;
    }

    // 打印最终协商出的输出类型（颜色属性是 HDR 不发灰的关键证据）
    if let Ok(mt) = unsafe { reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32) } {
        let u32of = |k: &GUID| unsafe { mt.GetUINT32(k).ok().map(|v| v as i32) };
        let u64of = |k: &GUID| unsafe { mt.GetUINT64(k).ok() };
        let size = u64of(&MF_MT_FRAME_SIZE).map(types::unpack2);
        println!(
            "输出类型: size={size:?} stride={:?} matrix={:?} range={:?} primaries={:?} transfer={:?}",
            u32of(&MF_MT_DEFAULT_STRIDE),
            u32of(&MF_MT_YUV_MATRIX),
            u32of(&MF_MT_VIDEO_NOMINAL_RANGE),
            u32of(&MF_MT_VIDEO_PRIMARIES),
            u32of(&MF_MT_TRANSFER_FUNCTION),
        );
    }

    let mut frames = 0usize;
    let mut first_ts = None;
    let mut last_ts = 0i64;
    let mut seek_ok = 0usize;
    let position_start = if let Some(secs) = position {
        let pos = (secs * 10_000_000.0).round() as i64;
        let var = propvariant_i8(pos);
        let start = Instant::now();
        unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &var) }
            .map_err(|e| format!("定位到 {secs}s 失败: {e}"))?;
        println!("定位到 {secs}s，等待首帧...");
        Some((secs, pos, start))
    } else {
        None
    };
    let mut position_hit = position_start.is_none();

    // DoD：任意位置 seek N 次都能继续出帧
    for i in 0..seeks {
        let pos = (i as i64 + 1) * 5_000_000;
        let var = propvariant_i8(pos);
        unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &var) }
            .map_err(|e| format!("SetCurrentPosition 失败: {e}"))?;
        let mut flags = 0u32;
        let mut ts = 0i64;
        let mut sample: Option<IMFSample> = None;
        unsafe {
            reader
                .ReadSample(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )
                .map_err(|e| format!("seek 后 ReadSample 失败: {e}"))?;
        }
        if sample.is_some() {
            seek_ok += 1;
        }
    }
    loop {
        let mut flags = 0u32;
        let mut ts = 0i64;
        let mut sample: Option<IMFSample> = None;
        unsafe {
            reader
                .ReadSample(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )
                .map_err(|e| format!("ReadSample 失败: {e}"))?;
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            break;
        }
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return Err("ReadSample 报错".into());
        }
        if let Some(s) = sample {
            if let Some((secs, target_ts, start)) = position_start {
                if !position_hit {
                    if ts < target_ts {
                        continue;
                    }
                    position_hit = true;
                    println!(
                        "定位 {secs}s 目标帧耗时: {}ms",
                        start.elapsed().as_millis()
                    );
                }
            }
            let len = unsafe { s.GetBufferByIndex(0) }
                .and_then(|b| unsafe { b.GetCurrentLength() })
                .unwrap_or(0);
            if frames == 0 {
                first_ts = Some(ts);
                println!("首帧: ts={ts} 字节={len}");
            }
            last_ts = ts;
            frames += 1;
            if frames >= max_frames {
                break;
            }
        }
    }

    println!("解出 {frames} 帧");
    if let Some((secs, _, _)) = position_start {
        if !position_hit {
            return Err(format!("定位 {secs}s 后没有读到目标帧"));
        }
    }
    if seeks > 0 {
        println!("seek {seeks} 次，成功出帧 {seek_ok} 次");
        if seek_ok < seeks {
            return Err(format!("seek 后未能全部出帧: {seek_ok}/{seeks}"));
        }
    }
    if let (Some(first), true) = (first_ts, frames > 1) {
        println!(
            "时间跨度: {:.3}s（首帧 {} → 末帧 {}）",
            (last_ts - first) as f64 / 1e7,
            first,
            last_ts
        );
    }
    // 我们的 DLL 被加载 == 解码链路真的用到了它
    let loaded = unsafe {
        windows::Win32::System::LibraryLoader::GetModuleHandleW(windows::core::w!("hevcdecoder.dll"))
    };
    println!(
        "hevcdecoder.dll 已加载: {}",
        match loaded {
            Ok(_) => "是",
            Err(_) => "否（用了系统自带解码器？）",
        }
    );
    if frames == 0 {
        return Err("没有解出任何帧".into());
    }
    Ok(())
}

#[allow(dead_code)]
fn _unused(_: GUID) {}
