# HEVC4K · 实现方案

> 配套需求见 [`hevc4k-mft-requirements.md`](./hevc4k-mft-requirements.md)。
> 本文只讲「怎么做」和「为什么这么选」，所有规格点都标注对应的微软文档。

---

## 0. 一句话方案

**一个 Rust 写的 cdylib（`HevcDecoder.dll`），实现完整的 `IMFTransform` 解码器，注册为 `MFT_CATEGORY_VIDEO_DECODER`；解码核心在运行时用 `libloading` 加载已有的 FFmpeg DLL（`avcodec-63` 等），走 D3D11VA 硬解输出 NV12/P010。配一个每用户安装器。**

```
┌──────────────────────────────────────────────────────────────┐
│  任何 MF 程序（电影和电视 / NSH Video / MyGo ui/video / …）    │
│         │ MFTEnumEx(VIDEO_DECODER, HEVC→NV12)                 │
│         ▼                                                     │
│  ┌──────────────────────────────────────────┐                 │
│  │  HevcDecoder.dll  (Rust, cdylib)         │                 │
│  │  ├─ DllGetClassObject / IClassFactory    │  ← COM 层       │
│  │  ├─ IMFTransform (24 方法)               │                 │
│  │  ├─ IMFGetService → DXVA                 │  ← 硬解入口     │
│  │  ├─ IMFRealTimeClient / ICodecAPI        │                 │
│  │  ├─ IMFQualityAdvise2 / IMFRateControl   │                 │
│  │  └─ DecoderBackend trait                 │  ← 可替换       │
│  │       ├─ D3d11vaBackend  (libavcodec)    │                 │
│  │       ├─ CpuBackend      (libavcodec)    │                 │
│  │       └─ (预留) NvdecBackend / QsvBackend│                 │
│  └──────────────────────────────────────────┘                 │
│         │ libloading                                          │
│         ▼                                                     │
│  avcodec-63.dll / avformat-63.dll / avutil-61.dll             │
│         │                                                     │
│         ▼                                                     │
│  GPU: ID3D11Device → ID3D11Texture2D (NV12/P010)              │
└──────────────────────────────────────────────────────────────┘
```

---

## 1. 工程结构

```
hevc4k-mft/
├─ Cargo.toml                  workspace
├─ crates/
│  ├─ mft/                     ← HevcDecoder.dll（cdylib）
│  │  ├─ src/
│  │  │  ├─ lib.rs             DllMain / DllGetClassObject / DllRegisterServer
│  │  │  ├─ com.rs             IUnknown 手写 vtable 宏
│  │  │  ├─ transform.rs       IMFTransform 24 方法
│  │  │  ├─ types.rs           输入/输出 media type 构造与校验
│  │  │  ├─ dxva.rs            IMFGetService + DXGI/DXVA
│  │  │  ├─ codecapi.rs        ICodecAPI / IMFRealTimeClient / QualityAdvise / RateControl
│  │  │  ├─ async_mft.rs       IMFMediaEventGenerator + NeedInput/HaveOutput
│  │  │  └─ registry.rs        MFTRegister / MFTUnregister / CLSID 双写
│  │  └─ build.rs              生成 CLSID 头、嵌入版本资源
│  ├─ decoder/                 ← 解码后端（纯 Rust，无 COM）
│  │  ├─ src/
│  │  │  ├─ lib.rs             trait DecoderBackend
│  │  │  ├─ ffi.rs             手写 FFmpeg ABI 声明（libloading）
│  │  │  ├─ d3d11va.rs         AV_HWDEVICE_TYPE_D3D11VA
│  │  │  └─ cpu.rs             AV_PIX_FMT_YUV420P10LE
│  │  └─ src/loader.rs         按需 dlopen，DLL 缺失给出可读错误
│  └─ ctl/                     ← hevc4kctl.exe（probe/status/register/verify）
├─ installer/                  ← Inno Setup 脚本（非 MSIX）
├─ runtime/                    ← 随包分发的 FFmpeg DLL（LGPL，动态链接）
│  ├─ x64/avcodec-63.dll …
│  └─ x86/avcodec-*.dll
├─ tests/
│  ├─ conformance/             对微软规格的逐条断言
│  ├─ fixtures/                4K HEVC 8bit / 10bit HDR 样片（各 5 秒）
│  └─ harness/                 用 MFCreateSourceReader 跑真实管线
└─ docs/
```

**为什么拆 `decoder` 和 `mft` 两个 crate**：解码后端要被 `mft` 和将来的播放器复用；MFT 层是 COM 脏活，单独隔离便于测试（COM 层用 mock backend 测协议合规，不走真解码）。

---

## 2. 依赖选型

| crate | 用途 | 说明 |
|---|---|---|
| `windows` | 全部 Win32/MF/COM 绑定 | 官方，`windows::Win32::Media::MediaFoundation` 覆盖 `IMFTransform` 等 |
| `libloading` | 运行时加载 FFmpeg | **不引入 C 工具链**，这是"纯 Rust"的关键 |
| `thiserror` | 错误类型 | HRESULT 转换 |
| ~~`ffmpeg-sys-next`~~ | ❌ **不用** | 需要 C 编译器，破坏 Windows 交叉构建 |

> **构建要求**：只有 Rust 工具链 + Windows SDK 导入库（`windows` crate 自带链接指令）。**不需要 Visual Studio C++ 工作负载，不需要 cgo。**

---

## 3. COM 层：`IMFTransform` 的 Rust 实现

### 3.1 依赖自动化（不手写 vtable）

`windows` crate 提供 `windows::core::implement!` 宏，对 `#[implement(IMFTransform)]` 的结构体自动生成 vtable：

```rust
use windows::core::{implement, Result, GUID};
use windows::Win32::Media::MediaFoundation::*;

#[implement(IMFTransform,
            IMFAttributes, IMFGetService, ICodecAPI,
            IMFRealTimeClient, IMFQualityAdvise2,
            IMFRateControl, IMFRateSupport)]
pub struct HevcDecoderMft {
    /// 状态机：见 §3.2
    inner: Mutex<MftState>,
    /// 输出样本由本 MFT 分配（见 §3.4）
    out_allocator: Option<IMFSample>,
}
```

### 3.2 状态机（MF 客户端会严格按顺序调）

```
            SetInputType ──▶ InputSet ──▶ SetOutputType ──▶ Ready
                 ▲                ▲                          │
                 │                │                    ProcessInput
                 │                │                          ▼
                 └── 清空 ◀── (SetInputType NULL) ◀── ProcessMessage(FLUSH)
                                                                │
                                                            ProcessOutput ──▶ EOS
```

**必须在每个非法转换上返回明确的 HRESULT**：

| 情况 | 返回 |
|---|---|
| 未设输入类型就 `ProcessInput` | `MF_E_NOTACCEPTING` 或 `E_UNEXPECTED` |
| 未设输出类型就 `ProcessOutput` | `MF_E_TRANSFORM_TYPE_NOT_SET` |
| 缓冲区太小 | `MF_E_BUFFERTOOSMALL` |
| 输入不是 Annex B | `MF_E_INVALIDSTREAMNUMBER` / `MF_E_INVALIDMEDIATYPE` |

> **这是最容易被忽略、也最容易让播放器"静默失效"的一层**：播放器往往不看日志，直接根据 HRESULT 决定"换下一个解码器"。

### 3.3 异步模式（关键决策）

**选择：异步 MFT，但不在枚举里标记为"硬件 MFT"。**

| 选项 | 后果 |
|---|---|
| 同步 MFT（`MFT_ENUM_FLAG_SYNCMFT`） | `MFTEnumEx` 默认**能枚举到**，但硬解会被塞在一个线程里同步等，4K 容易掉帧 |
| **异步 MFT（我们选这个）** | 播放器会做 `IMFMediaEventGenerator` 握手；`MFTEnumEx` 默认**排除异步 MFT** → 必须**不设** `MFT_ENUM_HARDWARE_URL_Attribute` 让它出现在默认枚举里 |
| 标记 `MFT_ENUM_FLAG_HARDWARE` | 默认枚举**直接排除**，只能靠 `MFT_ENUM_FLAG_HARDWARE` 才看得到 → **不做** |

**实现 `IMFMediaEventGenerator`**：

```rust
// 每处理完一个输入包，若内部队列有输出帧，必须发：
//   METransformHaveOutput   —— 通知"有帧可出"
// 当解码器还需要输入时发：
//   METransformNeedInput    —— 通知"继续喂"

impl IMFMediaEventGenerator for HevcDecoderMft_Impl {
    fn GetEvent(&self, flags: u32) -> Result<IMFMediaEvent> { /* 带超时等待 */ }
    fn BeginGetEvent(&self, cb: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> { … }
    fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> { … }
    fn QueueEvent(&self, met: u32, ext: &GUID, value: &PROPVARIANT) -> Result<()> { … }
}
```

> 用 `MFCreateEventQueue()` 拿现成的队列实现，**不要自己造事件队列**；这是微软推荐做法，也少踩坑。

### 3.4 输出样本分配（`GetOutputStreamInfo`）

**选择 `MFT_OUTPUT_STREAM_PROVIDES_SAMPLES`**（我们自己分配 `IMFSample`）：

```rust
fn GetOutputStreamInfo(&self, _id: u32) -> Result<MFT_OUTPUT_STREAM_INFO> {
    Ok(MFT_OUTPUT_STREAM_INFO {
        dwFlags: MFT_OUTPUT_STREAM_PROVIDES_SAMPLES
               | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
        cbSize: 0,               // 自己分配时恒为 0
        cbAlignment: 0,
    })
}
```

> **理由**：硬解输出直接是 D3D11 纹理 + `IMFDXGIBuffer`，走 MF 托管分配会多一次拷贝。自己分配能**让纹理直接落在 GPU 上**，也是唯一能保证"零拷贝"的写法。

### 3.5 输入侧（`GetInputStreamInfo`）

```rust
MFT_INPUT_STREAM_INFO {
    dwFlags: MFT_INPUT_STREAM_WHOLE_SAMPLES
           | MFT_INPUT_STREAM_SINGLE_SAMPLE_PER_BUFFER,   // 一帧一包，Annex B
    cbMaxLookahead: 0,
    cbAlignment: 0,
    cbSize: 0,             // 动态：SetInputType 后按分辨率估算
}
```

> 微软规格明确"输入必须是 Annex B、每个 sample 一帧"。**因此我们声明 `SINGLE_SAMPLE_PER_BUFFER`**，与微软 HEVC 解码器行为一致。

---

## 4. 媒体类型（媒体类型是"能不能被选中"的命门）

### 4.1 输入类型（`GetInputAvailableType`）

提供 2 个模板，客户端 `SetInputType` 时补齐：

| index | `MF_MT_SUBTYPE` | 说明 |
|---|---|---|
| 0 | `MFVideoFormat_HEVC` | 带 start code，帧内交错 SPS/PPS（**主流 MP4 路径**） |
| 1 | `MFVideoFormat_HEVC_ES` | 裸流，一帧可切多个 picture |

两者都设 `MF_MT_MAJOR_TYPE = MFMediaType_Video`。**其它属性（`MF_MT_FRAME_SIZE` 等）由客户端填，我们在 `SetInputType` 里校验**。

**不接受的输入**（返回 `MF_E_INVALIDMEDIATYPE`）：
- 4:2:2 / 4:4:4（微软规格：只支持 4:2:0）
- Range Extension profiles（Main 12、Main 4:4:4 等）—— 明确报错而不是"解出错帧"

### 4.2 输出类型（`GetOutputAvailableType`）

| index | `MF_MT_SUBTYPE` | 用于 |
|---|---|---|
| 0 | `MFVideoFormat_NV12` | 8bit |
| 1 | `MFVideoFormat_P010` | 10bit / HDR |

**必须写全的属性**（顺序也是错的常见点）：

```rust
fn make_output_type(w: u32, h: u32, fps: (u32, u32), hdr: bool) -> Result<IMFMediaType> {
    let t = unsafe { MFCreateMediaType()? };
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    t.SetGUID(&MF_MT_SUBTYPE, if hdr { &MFVideoFormat_P010 } else { &MFVideoFormat_NV12 })?;
    t.SetUINT64(&MF_MT_FRAME_SIZE, pack2(w, h))?;
    t.SetUINT64(&MF_MT_FRAME_RATE, pack2(fps.0, fps.1))?;
    t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack2(1, 1))?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;

    // ← 下面这几条决定"会不会发灰"
    t.SetUINT32(&MF_MT_YUV_MATRIX, matrix)?;                    // BT.601/709/2020
    t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, nominal_range)?;    // 16-235 / 0-255
    t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, primaries)?;            // 709 / BT.2020
    t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, transfer)?;           // 709 / PQ / HLG

    // NV12/P010 必须给正数 stride
    t.SetUINT32(&MF_MT_DEFAULT_STRIDE, w)?;                     // 注意：不是 w*1.5
    Ok(t)
}
```

> `MF_MT_DEFAULT_STRIDE`：**必须是正数**（自顶向下），统一用法是 `w`（NV12 的 Y 行）与 `w*2`（P010 的 Y 行）。**写负数或 0 会导致播放器画面上下一半错位。**

### 4.3 动态输出类型（`SetOutputType` 的 NULL 语义）

`SetOutputType(0, NULL, 0)` 表示"清空输出类型，等解码器自己决定"。

**我们的处理**：清空后，**在下一次 `ProcessOutput` 能产帧时**，用 `MFT_MESSAGE_NOTIFY_START_OF_STREAM` 之后的首帧 SPS 更新 `out_type`，并通过 `METransformHaveOutput` 通知播放器。

> 这是唯一能让"内容中途换分辨率"正确显示的做法；微软规格也明确"解码器可检测 in-flight 输出格式变化"。

---

## 5. DXVA：硬解的唯一入口

### 5.1 `IMFGetService` 契约

播放器（如 MF 媒体引擎）要硬解时，会这样做：

```
IMFGetService::GetService(MR_VIDEO_ACCELERATION_SERVICE, IID_IDirect3DDeviceManager9)  // DXVA2
  或
GetService(MR_VIDEO_ACCELERATION_SERVICE, IID_IMFVideoDeviceID)
```

**必须返回正确对象**，否则播放器认为"这 MFT 不支持硬解"，退回软解或换别的解码器。

### 5.2 实现要点

| 步骤 | 说明 |
|---|---|
| 1. `MFGetService` 拿到 **`ID3D11Device` / `ID3D11DeviceContext`** 对应的 DXGI 设备 | 播放器用 `MFGetAttributeUnknown(MR_VIDEO_ACCELERATION_ATTRIBUTES, MFT_ENUM_HARDWARE_URL_Attribute)` 传入 |
| 2. 我们的 `decoder` 用**同一个 ID3D11Device** 去创建 `av_hwdevice_ctx_create` | **必须共享同一个 Device**，否则纹理无法互相访问 |
| 3. `AV_PIX_FMT_D3D11` 输出的纹理 → 包成 `IMFDXGIBuffer` → 放进 `IMFSample` | 这一步让"帧根本不出显存" |

**关键代码骨架**：

```rust
// 从 MF 拿到的设备创建 FFmpeg 的 hwdevice
let hw_ctx = unsafe {
    av_hwdevice_ctx_create_with_device(
        AV_HWDEVICE_TYPE_D3D11VA,
        d3d11_device_ptr,          // ← 必须来自 MF，不是自己新建
    )
}?;

// 输出纹理 → IMFSample
let dxgi_buffer: IMFDXGIBuffer = sample
    .AddBuffer(&mf_buf)?
    .cast()?;
dxgi_buffer.SetResource(&texture as *const _ as *mut c_void)?;
dxgi_buffer.SetSubresourceIndex(slice_index)?;
```

### 5.3 硬解不可用时的降级

```
尝试顺序：D3D11VA → (可选) CUDA / QSV / AMF → CPU (YUV420P / YUV420P10LE)
```

**每次降级都要 `QueueEvent(MEError, MF_E_PLUGIN_NOT_ENABLED)` 之外的一条自定义诊断日志**（不发事件给播放器，避免它直接放弃）。播放器只关心"`ProcessOutput` 有没有帧出来"。

---

## 6. 解码后端抽象

```rust
pub trait DecoderBackend: Send + Sync {
    /// 用输入 media type 初始化；返回实际选用的输出格式
    fn configure(&mut self, input: &InputInfo) -> Result<OutputInfo>;
    /// 喂一个 Annex B 包
    fn send(&mut self, pkt: &[u8], pts: i64, duration: i64) -> Result<()>;
    /// 取出一帧：GPU 纹理（含 slice index）或 CPU plane
    fn receive(&mut self) -> Result<Option<Frame>>;
    /// 清空（seek 后）
    fn flush(&mut self);
    /// 当前后端类型，用于输出媒体类型与日志
    fn kind(&self) -> BackendKind;
}

pub enum Frame {
    D3D11 { texture: ID3D11Texture2D, slice: u32, w: u32, h: u32 },
    Cpu   { planes: [Plane; 2], w: u32, h: u32, p010: bool },
}
```

### 6.1 `D3d11vaBackend`

**直接复用 mygo-video 的 C 逻辑**（`internal/gpudecode/decoder_windows.c`）：

| C 函数 | Rust 对应 |
|---|---|
| `dec_open` | `D3d11vaBackend::new` |
| `pick_d3d11` | `get_format` 回调（只接受 `AV_PIX_FMT_D3D11`） |
| `dec_next` | `receive` |
| `dec_seek_us` | `flush` + `seek` |
| `dec_skip` | `set_skip_nonref`（QualityAdvise 用） |

**注意**：MFT 版**不需要** `bgra_windows.c` 的 NV12→BGRA 转换。**MFT 的输出就是 NV12/P010**，转换是播放器渲染器的事。**这比现有播放器简单一个数量级。**

### 6.2 `CpuBackend`

`AV_PIX_FMT_YUV420P` / `YUV420P10LE` → 按 MF 的 NV12/P010 布局逐行拷贝。用于：
- 显卡不支持 HEVC 解码
- 虚拟机 / 无 GPU 环境
- 用户主动选"软解"（低功耗模式）

### 6.3 FFmpeg ABI 绑定（手写，不用 `-sys`）

只声明用到的函数与 struct，`avcodec.h` 里需要的字段用 `#[repr(C)]` 精确镜像：

```rust
pub struct FFmpegApi {
    pub av_hwdevice_ctx_create: unsafe extern "C" fn(…) -> c_int,
    pub avcodec_send_packet: unsafe extern "C" fn(…) -> c_int,
    pub avcodec_receive_frame: unsafe extern "C" fn(…) -> c_int,
    pub avcodec_flush_buffers: unsafe extern "C" fn(*mut AVCodecContext),
    pub av_frame_alloc: unsafe extern "C" fn() -> *mut AVFrame,
    pub av_frame_unref: unsafe extern "C" fn(*mut AVFrame),
    // …约 15 个
}

impl FFmpegApi {
    pub fn load() -> Result<Self> {
        // 从 DLL 所在目录加载；缺失时返回 Err 并写日志，而不是 panic
        let lib = unsafe { Library::new(exe_dir()?.join("avcodec-63.dll"))? };
        // …
    }
}
```

> **ABI 稳定性**：FFmpeg 的 **版本号即 ABI 版本**（`avcodec-63`）。绑定必须和随包的 DLL 大版本一致；升级 DLL 就等于重新验证绑定。

### 6.4 为将来预留

`DecoderBackend` 抽象天然支持加 AV1（`av1_receive`）——**但本期不做**，避免范围膨胀。

---

## 7. 注册与安装

### 7.1 注册（双写，不要漏）

```rust
pub fn register(machine: bool) -> Result<()> {
    // ① 枚举项：MFTRegister（放进 MFT_CATEGORY_VIDEO_DECODER）
    unsafe {
        MFTRegister(
            CLSID_HEVC4K_MFT,
            MFT_CATEGORY_VIDEO_DECODER,
            PCWSTR(w!("HEVC4K HEVC Decoder").as_ptr()),
            0,
            inputs.len() as u32, inputs.as_ptr(),
            outputs.len() as u32, outputs.as_ptr(),
            None,
        )?;
    }

    // ② COM CLSID（MFTRegister 不会做这一步）
    //   每用户: HKCU\Software\Classes\CLSID\{…}
    //   每机  : HKLM\Software\Classes\CLSID\{…}
    //   \InprocServer32 → 默认值 = DLL 绝对路径, ThreadingModel = Both
    write_com_class(clsid, dll_path, machine)?;
    Ok(())
}
```

**注册表位置**：

| 模式 | 路径 | 是否需管理员 |
|---|---|---|
| 每用户 | `HKCU\Software\Classes\MediaFoundation\Transforms\{CLSID}` | ❌ 不需要 |
| 每用户 | `HKCU\Software\Classes\CLSID\{CLSID}\InprocServer32` | ❌ 不需要 |
| 每机 | `HKLM\Software\Classes\...`（同名） | ✅ 需要 |

> **⚠️ `MFTRegister` 默认写 HKLM**。要写 HKCU，需要**自己实现**等价的注册表写入（即上面两处），或者临时提权。**方案：`mft` crate 里自己实现 `register_per_user()`，直接写 HKCU**，这样默认安装不弹 UAC。

### 7.2 与微软 HEVC 扩展的共存

```rust
fn existing_hevc_mfts() -> Vec<IMFActivate> {
    // MFTEnumEx(VIDEO_DECODER, ALL, HEVC→NV12)
}

// 安装器逻辑：
match existing_hevc_mfts().len() {
    0 => register(default),
    n => {
        eprintln!("已检测到 {n} 个 HEVC 解码器（可能是商店扩展）");
        eprintln!("默认不覆盖。如需强制安装，使用 --force");
        if force { register() } else { return Ok(()) }
    }
}
```

### 7.3 位数（32 + 64）

| 进程 | 需要注册的节点 |
|---|---|
| 64 位程序 | `HKLM/HKCU\Software\Classes\...`（64 位视图） |
| **32 位程序** | **相同键名，但由 32 位进程写入 → 32 位视图** |

**做法**：`hevc4kctl` 编成两个版本（x64/x86），安装器**两个都跑一遍**。**漏掉这一步，32 位播放器就完全看不到你的解码器。**

### 7.4 安装器（Inno Setup，非 MSIX）

见需求文档 §5.2 R3：**MSIX 的注册表虚拟化会让别的进程看不到 `MediaFoundation\Transforms`**，所以用传统 exe 安装器。

```ini
[Setup]
PrivilegesRequired=lowest          ; 默认每用户，不弹 UAC
PrivilegesRequiredOverridesAllowed=dialog   ; 允许用户选"为所有用户安装"

[Files]
Source: "runtime\x64\*.dll"; DestDir: "{app}"
Source: "crates\mft\target\release\HevcDecoder.dll"; DestDir: "{app}"

[Run]
Filename: "{app}\hevc4kctl.exe"; Parameters: "register"; Flags: runhidden
Filename: "{app}\hevc4kctl.exe"; Parameters: "verify {%TEMP}\sample4khevc.mp4"; Flags: postinstall
```

---

## 8. 工具 `hevc4kctl`

| 命令 | 实现要点 |
|---|---|
| `probe` | `MFTEnumEx(VIDEO_DECODER, MFT_ENUM_FLAG_ALL, HEVC, NV12)`，打印名称、CLSID、输入/输出类型；**这是第一步该写的程序** |
| `status` | 读 HKCU/HKLM 两处的 CLSID + 版本 |
| `register [--machine]` | 见 §7.1 |
| `unregister` | `MFTUnregister` + 删 CLSID；**先 `FreeLibrary` 确认没被占用** |
| `verify <file>` | `MFCreateSourceReaderFromURL` → `SetCurrentMediaType(HEVC)` → 读 10 帧 → 断言分辨率/像素格式 |

---

## 9. 测试方案

| 层 | 方法 | 工具 |
|---|---|---|
| **单元** | `DecoderBackend` 用假实现 | `cargo test` |
| **协议合规** | 对 `IMFTransform` 每个非法调用断言 HRESULT | `tests/conformance` |
| **真实管线** | `MFCreateSourceReaderFromURL` 解我们的样片 | `tests/harness`（Rust 调 MF） |
| **端到端** | 「电影和电视」/ NSH / MyGo 各播一次 | 手动 + 录制 |
| **性能** | 4K60 连续 10 分钟，统计丢帧 | `MYGO_FRAME_STATS` 思路 + ETW |
| **回归** | 每次 CI 跑 `probe` + `verify` | GitHub Actions (windows-latest) |

**测试样片**（各 5 秒，放 `tests/fixtures/`）：

| 文件 | 规格 | 验证点 |
|---|---|---|
| `4k8bit.mp4` | 3840×2160 Main 8bit | 能播、NV12、CPU < 25% |
| `4k10bit_hdr.mp4` | 3840×2160 Main10 PQ BT.2020 | **P010、颜色不发灰** |
| `1080p_main.mp4` | 1920×1080 Main | 基本路径 |
| `dims_change.mp4` | 中途换分辨率 | 动态输出类型 |
| `32bit_caller.exe` | 32 位测试程序 | 32 位注册 |

---

## 10. 实施计划

| 阶段 | 内容 | 交付 | 估时 |
|---|---|---|---|
| **P0-1** | `hevc4kctl probe`（30–100 行） | 组装机现状报告 | 半天 |
| **P0-2** | MFT 骨架：`DllGetClassObject` + `IMFTransform` 空实现 + `MFTRegister` | `probe` 能枚举到 | 1–2 天 |
| **P0-3** | CPU 软解打通：Annex B → NV12 → SourceReader 出帧 | **能播** | 3–5 天 |
| **P1-1** | D3D11VA 后端（复用 mygo-video） | 4K 硬解 | 3–5 天 |
| **P1-2** | `IMFGetService` + DXVA + `IMFDXGIBuffer` 输出 | 零拷贝 | 3–5 天 |
| **P2** | 安装器（每用户/每机）、`status`/`verify`、卸载、共存检测 | **可交付** | 3–5 天 |
| **P3** | P010 + HDR 色彩标签 | 观感对齐收费版 | 3–5 天 |
| **P4** | SPS 变化、seek/flush、`IMFRealTimeClient`、`QualityAdvise` | 稳定性 | 1 周 |

> **最早可用时间**：P0-3 完成（约 1 周），就已能解决"装不了扩展的组装机播 HEVC"。

---

## 11. 与现有资产的关系

| 现有 | 复用方式 |
|---|---|
| `mygo-video/internal/gpudecode/decoder_windows.c` | **解码逻辑原样移植**（`dec_open/dec_next/pick_d3d11`） |
| `mygo-video/internal/gpudecode/bgra_windows.c` | ❌ **不需要**（MFT 输出 NV12，不做 BGRA 转换） |
| `mygo-video` 的 FFmpeg DLL（`resources/windows-amd64/bin`） | **同一套 DLL**，可共用，不用重复打包 |
| `mygo-video` 的 `streamproxy` 探测 `-hwaccels` | 借用来做后端探测 |

---

## 12. 参考文档

| 主题 | 链接 |
|---|---|
| H.265 / HEVC Video Decoder | <https://learn.microsoft.com/en-us/windows/win32/medfound/h-265---hevc-video-decoder> |
| IMFTransform | <https://learn.microsoft.com/en-us/windows/win32/api/mftransform/nn-mftransform-imftransform> |
| Registering and Enumerating MFTs | <https://learn.microsoft.com/en-us/windows/win32/medfound/registering-and-enumerating-mfts> |
| Media Type Attributes | <https://learn.microsoft.com/en-us/windows/win32/medfound/media-type-attributes> |
| MFT_CATEGORY | <https://learn.microsoft.com/en-us/windows/win32/medfound/mft-category> |
| Codec Objects（MF 内置编解码器清单） | <https://learn.microsoft.com/en-us/windows/win32/medfound/codecobjects> |
| 参考实现 FFmpegMFT（LGPL，结构参考，非生产可用） | <https://github.com/asafk/FFmpegMFT> |