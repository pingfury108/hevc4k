# 实现进度 · 逐条审计与实测记录

> 配套：`hevc4k-mft-requirements.md`（要什么）、`hevc4k-mft-implementation.md`（怎么设计）。
> 本文记录：**需求逐条对账**、**实测证据**、**审计中发现的实现错误（已修）**、**仍未做/受限**。

## 0. 验证环境

| 项 | 值 |
|---|---|
| 系统 | Windows 10 企业版 22H2 (19045) x64 |
| CPU / GPU | Xeon E5-2660 / **GTX 1050 Ti**（支持 HEVC 8/10bit 硬解） |
| 已装 HEVC 扩展 | **无**（只有 VP9）→ 理想的"组装机"验收环境 |
| 构建机 | Debian 12 + rustc 1.99 + mingw-w64 14（`x86_64/i686-pc-windows-gnu`） |
| FFmpeg | **自编译最小 LGPL 共享构建**：ffmpeg 9.1，只含 hevc 解码 + `d3d11va`/`hevc_d3d11va2`；`avcodec-63.dll` 2.4MB |
| 安装器 | Inno Setup 7.1.1（在测试机上编译），产物 **6.2MB** |

## 1. 需求逐条对账

图例：✅ 代码+真机验证　🟡 代码已实现但只能人工确认　❌ 未做

### §2.1 目标

| ID | 目标 | 状态 | 证据 |
|---|---|---|---|
| G1 | 系统级 HEVC 解码 | ✅ | `probe` 0→1；`MFCreateSourceReaderFromURL` 真实管线解出帧且进程内加载了 `hevcdecoder.dll`；电影和电视本身见 🟡 |
| G2 | GPU 硬解 | ✅ | FFmpeg 输出 `AV_PIX_FMT_D3D11`（日志 `hw frame: fmt=171 … slice=N`）；4K 600 帧 **42.1s → 3.8s（11×）**，进程 CPU 时间 33.7s → 3.6s |
| G3 | 零安装成本 | ✅ | 单文件安装器 6.2MB，`PrivilegesRequired=lowest`，静默安装 exit 0，装到 `%LOCALAPPDATA%\Programs\HEVC4K` |
| G4 | 符合 MFT 规格 | ✅ | `hevc4kctl selftest` **43 条断言全过**（接口集合/媒体类型/HRESULT/枚举/属性） |
| G5 | 不冲突 | ✅ | 伪造一个"其它 HEVC 解码器"后：`probe` 看到 2 个，`register` 退出码 3，安装器静默安装 **exit 7 并中止**，`/FORCE` 才装 |
| G6 | 可验证 | ✅ | 安装器 postinstall 跑 `verify` 自带 3 秒样片；另有 `selftest` + `verify --frames/--hw/--p010/--seek` |
| G7 | 反脆弱 | ✅ | 硬解初始化失败→软解；位深不匹配→CPU 转码；DXGI 模式下软解帧会**上传成纹理**再交给下游 |

### §3 规格约束

| 项 | 状态 | 说明 |
|---|---|---|
| 类别 `MFT_CATEGORY_VIDEO_DECODER` | ✅ | 注册与枚举都按此类别 |
| 输入 `MFVideoFormat_HEVC` / `HEVC_ES` | ✅ | 两个模板都声明；`selftest` 断言 index 0/1 |
| 输入 Annex B（带起始码） | ✅ | 同时**兼容长度前缀**（MF 的 MP4 通路实际给的是 Annex B，但保留归一化） |
| 输出 `NV12` / `P010` | ✅ | 4K8 输出 NV12（stride=3840）；4K10 HDR 用 `--p010` 输出 P010（stride=7680） |
| Profile Main / Main10 / Main Still | ✅ | `check_profile()` 白名单，4:4:4/12bit 直接 `MF_E_INVALIDMEDIATYPE` |
| 色度 4:2:0 | ✅ | 通过 profile 白名单保证 |
| 最小 48×48 | ✅ | 小于则拒绝（selftest 断言 16×16 被拒） |
| 最大声明 8192×4352 | ✅ | 超声明只记日志、照收（按 §3.6 要求不拒绝） |
| DXVA 仅 DX11/12 | ✅ | 只走 `d3d11va`，不碰 DXVA1/2 |
| 通过 `MFTEnum`/`MFTEnumEx` 被发现 | ✅ | 64/32 位都在各自的默认枚举里可见 |
| §3.2 接口集合 9 个 | ✅ | `IMFTransform`、`IMFAttributes`、`IMFGetService`、`ICodecAPI`、`IMFQualityAdvise`、**`IMFQualityAdvise2`**、`IMFRateControl`、`IMFRateSupport`、`IMFRealTimeClient` —— selftest 逐个 QI |
| §3.3 `AVLowLatencyMode` / `AVDecNumWorkerThreads` / `AVDecVideoThumbnailGenerationMode` | ✅ | `ICodecAPI::IsSupported` 三项均为真；工作线程数落到底层 `threads` |
| §3.3 `MF_NALU_LENGTH_SET` | ✅ | 读输入类型上的该属性，决定是否按 4 字节长度前缀归一化 |
| §3.3 `MF_NALU_LENGTH_INFORMATION` | 🟡 | 不逐样本读长度数组——我们用等价的 Annex B 归一化（结果一致，少一次解析） |
| §3.3 `MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT` | ✅ | 客户端设了就用它决定输出队列上限（4~64） |
| §3.4 输入读 `FRAME_SIZE/FRAME_RATE/MPEG2_PROFILE/PIXEL_ASPECT_RATIO/INTERLACE` | ✅ | 全部读取；PAR 透传到输出；交错信号只记日志（输出固定 Progressive） |
| §3.4 输出四个颜色属性 + 正数 stride | ✅ | HDR 实测 `matrix=4(BT2020_10) range=2(16-235) primaries=9(BT2020) transfer=15(PQ)` |
| §3.5 注册双写（CLSID + 枚举项） | ✅ | 枚举项按**实测出的格式自写**（键名是不带花括号的小写 GUID + `InputTypes/OutputTypes/MFTFlags` + 空的 `Categories\{类别}\{clsid}` 索引）。没用 `MFTRegister`，原因见 §2 第 17 条 |
| §3.5 不设 `MFT_ENUM_HARDWARE_URL_Attribute` | ✅ | 只设 `MF_SA_D3D11_AWARE` |
| §4 用户路径 | ✅ | 下载→双击（最低权限）→共存检测→装到 `%LOCALAPPDATA%`→注册 HKCU→自检→卸载，全流程实测 |

### §5 风险

| # | 风险 | 状态 | 处理 |
|---|---|---|---|
| R1 | HEVC 专利 | ✅ | README 明确"不授予专利许可" |
| R2 | 与微软扩展共存 | ✅ | 见 G5 |
| R3 | MSIX 注册表虚拟化 | ✅ | 用传统 exe 安装器 |
| R4 | 32 位看不到 64 位 DLL | ✅ | x86/x64 双构建 + 各写自己视图；32 位 `probe`=1、`selftest` 43/43、4K 硬解 20 帧 |
| R5 | HDR 发灰 | ✅ | 颜色属性全写且**优先用容器的 colr 标签**（见 §3.4 证据） |
| R6 | 异步 MFT 事件黑屏 | ✅ | 采用同步 MFT，无此路径 |
| R7 | 无 GPU/虚拟机 | ✅ | 自动退软解 |
| R8 | 驱动不支持 D3D11VA | ✅ | 后端顺序：共享 MF 设备 D3D11VA →（客户端没有设备时）自建 d3d11va → cuda → qsv → amf → CPU；自建后端的帧会下载回内存 |
| R9 | 卸载时 DLL 被占用 | ✅ | 另一进程 LoadLibrary 占用 DLL 时静默卸载仍是 exit 0、目录清空、`probe` 回到 0 |

### §6 功能需求

| ID | 需求 | 状态 | 说明 |
|---|---|---|---|
| F1 | `IMFTransform` 24 方法 | ✅ | 全部实现，非法调用给明确 HRESULT（selftest 覆盖 10 条） |
| F2 | HEVC / HEVC_ES | ✅ | |
| F3 | NV12 / P010 | ✅ | |
| F4 | Main / Main10 / MSP | ✅ | profile 白名单 + 实测 8/10bit |
| F5 | 双写注册 | ✅ | 自己写 CLSID 与枚举项（不用 `MFTRegister`，见 §2 第 17 条）；每用户/每机可共存 |
| F6 | 安装器每用户/每机 | ✅ | `PrivilegesRequiredOverridesAllowed=dialog`；每机模式注册 `--machine` |
| F7 | `IMFGetService(MR_VIDEO_ACCELERATION_SERVICE)` | ✅ | 返回 `IMFDXGIDeviceManager` |
| F8 | `MR_VIDEO_ACCELERATION_ATTRIBUTES` / `MR_VIDEO_MFT_OUTPUT_BUFFERS` | 🟡 | 这是 DXVA2 时代的契约；DX11 路径下客户端用 `MFT_MESSAGE_SET_D3D_MANAGER` 传设备（我们已实现）。这两个属性我们不解释，文档记录 |
| F9 | 硬解失败自动探测下一个后端 | ✅ | 见 R8 |
| F10 | 输出纹理作为 `IMFDXGIBuffer` | ✅ | 自实现 `IMFMediaBuffer`/`IMF2DBuffer`/`IMFDXGIBuffer`，把 AVFrame 的所有权揣在样本里 |
| F11 | `IMFRealTimeClient` | ✅ | |
| F12 | `ICodecAPI` 全套 | ✅ | 方法齐全；支持 3 个 GUID，其余返回 `E_NOTIMPL`/`E_INVALIDARG`（合法） |
| F13 | `IMFQualityAdvise`/2 | ✅ | `DropTime` 会丢队头一帧；`IMFQualityAdvise2::NotifyQualityEvent` 返回 0 |
| F14 | `IMFRateControl`/`IMFRateSupport` 0.5×~2× | ✅ | `IsRateSupported(8.0)` 拒绝并给出最近 2.0（selftest 断言） |
| F15 | 中途 SPS/PPS / 分辨率变化 | 🟡 | 代码按 `MF_E_TRANSFORM_STREAM_CHANGE` 请求重新协商（每尺寸只请求一次，避免死循环）；**没有可用样本验证**：MP4 单轨不能表达中途换分辨率，需要 TS/裸流构造，本期未做 |
| F16 | seek/flush 后正确重置 | ✅ | `--seek 20` → 20/20 次成功出帧 |
| F17 | `MF_NALU_LENGTH_*` 前缀输入 | ✅ | 见 §3.3 |
| F18 | 解码后端可替换 | ✅ | `DecoderBackend` trait + `Frame` 抽象；AV1 只需再实现一个 backend |
| F19 | 诊断日志 | ✅ | `HEVC4K_LOG=1` → `%TEMP%\hevc4k.log` |

### §6.5 工具

| 命令 | 状态 | 说明 |
|---|---|---|
| `probe` | ✅ | 列出所有 HEVC 解码 MFT；`--exit-code` 供安装器判断共存 |
| `status` | ✅ | 两处注册状态 + DLL/FFmpeg 是否存在 |
| `register [--machine] [--force]` | ✅ | 默认每用户；`--machine` 走 `MFTRegister` |
| `unregister [--machine\|--user]` | ✅ | 默认两边都清；单一范围已实现并验证 |
| `verify <file>` | ✅ | `--frames/--cpu/--hw/--p010/--seek`；打印协商出的输出类型与颜色属性 |
| `selftest`（新增） | ✅ | 43 条协议合规断言 |
| `ffmpeg`（新增） | ✅ | FFmpeg 加载 + 版本 + AVCodecContext 偏移自检 |

### §8 验收清单

| 项 | 状态 | 证据 |
|---|---|---|
| 安装前 0 个、安装后 1 个 | ✅ | `probe` 输出 |
| 「电影和电视」能播 4K | 🟡 | 需要人手点开 GUI；同一条 MF 管线已用 SourceReader 打通 |
| GPU Video Decode 有负载 / CPU < 25% | 🟡 | 硬解帧数是确证、速度 11×；**任务管理器的 GPU 引擎计数器在这台机器上通过 SSH 采样恒为 0**（连 3d/copy 也是 0），只能人工看 |
| 10bit HDR 不发灰 | 🟡 | 输出类型属性正确（BT2020/PQ/16-235/P010）；肉眼对比需人工 |
| 2 小时播放无内存增长 | 🟡 | 20 秒/600 帧的峰值工作集有界（软解 158MB、硬解 307MB，队列上限 24 帧），未做 2 小时长跑 |
| seek 20 次 | ✅ | 20/20 |
| 卸载 → `probe` 回到 0、无残留 | ✅ | 卸载 exit 0，目录消失，两处注册表状态均为 None |
| 32 位程序能枚举并播放 | ✅ | x86 `probe`=1、`selftest` 43/43、4K 硬解 20 帧 |
| 已有微软扩展时明确提示 | ✅ | 伪造一个 HEVC 解码器后：`register` exit 3、安装器 exit 7 中止、`/FORCE` 可覆盖 |

## 2. 审计中发现的**实现错误**（均已修复）

这一节是"逐个检查"的真实产出，按发现顺序：

1. **自编译的最小 FFmpeg 静默丢掉了硬解**：`--disable-everything` 不会自动启用 `d3d11va`（`_deps` 不自动开启），
   而且只开 `hevc_d3d11va` 不够——`avcodec_default_get_format` 走的是 `HW_DEVICE_CTX` 配置，
   需要 `hevc_d3d11va2`。表现极具迷惑性：日志里后端写着 `d3d11va`，实际一张硬解帧都没有。
   **修**：`--enable-d3d11va --enable-hwaccel=hevc_d3d11va --enable-hwaccel=hevc_d3d11va2`，并用"hw 帧计数"回归。
2. **32 位解密崩溃（0xC0000005）**：FFmpeg 导出是 cdecl，我们的 FFI 全写成 `extern "system"`（x86 = stdcall）→ 每个调用都失衡。
   **修**：所有 FFmpeg 函数指针与回调改 `extern "C"`（COM 入口保持 `extern "system"`）。
3. **32 位注册写错视图**：注册表操作硬编码了 `KEY_WOW64_64KEY`，导致 32 位进程把项写到 64 位视图里（64 位那条被覆盖、32 位自己看不到）。
   **修**：去掉该标志，每个进程写自己的视图 —— "注册两份"正是靠 x64/x86 各跑一次。
4. **x86 版 avcodec 依赖 `libgcc_s_dw2-1.dll`**：目标机上没有 → 加载失败 `0x8007007E`。
   **修**：FFmpeg 构建加 `-static-libgcc`。
5. **`AVBufferRef` 镜像少了一个字段**（`buffer`/`data`/`size` 三个，只抄了两个）→ `hw_frames_ctx->sw_format` 读到垃圾，
   8bit 片被当成 10bit。
6. **MF 的输入样本可能是多 buffer 拼的**：只读 `GetBufferByIndex(0)` 只能拿到 4 字节起始码，解码器报 "No start code"。
7. **MF 把 VPS/SPS/PPS 拆成单独样本**：需要攒到出现 VCL NAL 再整体送。
8. **FFmpeg 会 Release 外部传入的 D3D11 设备**（头文件明说）→ 必须给一份自己的引用，否则设备提前销毁，退出时崩在 `d3d11.dll`。
9. **纹理 BindFlags 加 `RENDER_TARGET` 会让 d3d11va 初始化失败**（静默回退软解）；正确是 `DECODER|SHADER_RESOURCE`。
10. **共享 MF 设备必须走 `LockDevice/UnlockDevice`**（接到 FFmpeg 的 lock 钩子），且 `LockDevice` 的 `riid` 与输出指针都不能给 NULL。
11. **解码器必须比帧活得久**：帧持有 `Arc<Mutex<Decoder>>`，否则帧回收时踩已释放的纹理池（表现是"调用地址 0"）。
12. **1080p 的 1088 vs 1080 被当成"分辨率变化"**：CTU 对齐会让编码高度比显示高度多几行，比较尺寸时加了 ≤64 行的容差。
13. **输入 PAR 没透传**（输出永远 1:1）→ 非方形像素会变形。
14. **输入颜色标签没被优先使用**：容器的 colr 标签比码流 VUI 更可靠，现在优先用输入类型的颜色属性（HDR 不再发灰）。
15. **`unregister --machine` 参数被忽略**、**`probe` 缺可脚本化退出码**（安装器需要）→ 都已实现。
16. **工程性**：`scp` 静默失败 + 旧 DLL 被占用，曾让我误判"新代码还在崩"；`scripts/sync.sh` 现在**逐文件校验远端大小**。
17. **`MFTRegister` 会被 HKCU 重定向**：`MFTRegister` 写的是 `HKCR`，而 HKCR 的写入在
    `HKCU\Software\Classes` 已有同名键时会**重定向到 HKCU**（per-user class redirection）。
    后果：机器上已有一份每用户注册时，`register --machine` 默默写进用户视图（`machine=false`），
    而 `MFTUnregister` 又会把用户那份删掉。**修**：两种模式都按实测格式自己写目标根
    （HKCU / HKLM），不再调 `MFTRegister`/`MFTUnregister`；实测每用户与每机可共存，
    `unregister --machine` 只清 HKLM。

## 3. 仍未做 / 受限（明确记录，不含糊）

| 项 | 原因 / 后续 |
|---|---|
| 「电影和电视」GUI 播放 | 需要人在 Windows 上点；同一 MF 管线已用 SourceReader 验证 |
| GPU `Video Decode` 数值 | 该机上 `\GPU Engine(*)` 计数器对本进程恒为 0（3d/copy 亦然），只能人工看任务管理器 |
| HDR 肉眼观感对比 | 属性链已验证；观感需人眼与收费版对比 |
| 2 小时长跑 | 600 帧/20 秒峰值内存有界；长跑建议后续用 `verify --frames 100000` 压 |
| F15 中途换分辨率 | MP4 单轨表达不了，需要 TS/裸流样本；代码路径（STREAM_CHANGE + 尺寸重协商）已在 |
| F8 `MR_VIDEO_ACCELERATION_ATTRIBUTES`/`MR_VIDEO_MFT_OUTPUT_BUFFERS` | DXVA2 时代契约；DX11 下用 `SET_D3D_MANAGER`（已实现），这两个不解释 |
| `MF_NALU_LENGTH_INFORMATION` 逐样本长度 | 用等价的 Annex1/长度前缀归一化替代 |
| 异步 MFT | 当前是同步 MFT（默认枚举可见、实现简单）；需要时再补 `IMFMediaEventGenerator` |
| 代码签名 | 未买证书；SmartScreen 会提示（功能不受影响） |

## 4. 复现命令（真机）

```powershell
# 安装（每用户，静默）
.\hevc4k-setup-0.2.0.exe /VERYSILENT
cd $env:LOCALAPPDATA\Programs\HEVC4K
.\hevc4kctl.exe probe                    # 1 个
.\hevc4kctl.exe selftest                 # 43 通过
.\x86\hevc4kctl.exe selftest             # 43 通过（32 位）
.\hevc4kctl.exe verify <4k.mp4> --frames 20 --hw | Select-String '输出类型|解出'
.\hevc4kctl.exe verify <hdr.mp4> --frames 20 --hw --p010
.\hevc4kctl.exe verify <4k20s.mp4> --frames 30 --hw --seek 20
# 卸载
& "$env:LOCALAPPDATA\Programs\HEVC4K\unins000.exe" /VERYSILENT
```

关键日志样例（硬解 + HDR）：

```
SetInputType HEVC 3840x2160 @30/1
SetOutputType P010
输入颜色标签: spc=9 range=1 pri=9 trc=16（已声明=true）
offsets hw_device_ctx=560 anchors=7
后端: ffmpeg 63.24.100 d3d11va(hw_device_ctx@560, anchors=7)
hw frame: fmt=171 w=3840 h=2160 sw_format=158 tex=... slice=19
输出类型: size=Some((3840, 2160)) stride=Some(7680) matrix=Some(4) range=Some(2) primaries=Some(9) transfer=Some(15)
```

## 5. 4K resume 首帧优化（2026-12）

问题：WebDAV 4K HEVC（3840×2160@25，2690s）拖到 1887s，首帧要 5～7 秒。

定位：

- MediaEngine seek 只发 `MFT_MESSAGE_COMMAND_FLUSH`，**不调用** `SetOutputBounds`，
  也不调用 `IMFQualityAdvise`；解码器拿不到目标时间。
- 首个输入包是目标前的关键帧 1882.24s，到 1887s 还要解码 119 帧，渲染器再把这
  119 帧丢掉。
- 默认后端是 FFmpeg 自建 D3D11VA → `av_hwframe_transfer_data` 下载 → CPU 重排
  → `CreateTexture2D` 上传；4K NV12 每帧约 27～38ms（download 15～25ms，
  repack 6～8ms，upload 5ms）。

修复：

1. 64 位默认共享 MF 的 D3D11 设备，解码纹理不出显存；`HEVC4K_SHARED_HW=0`
   退回“自建设备 + 下载/上传”兼容路径。
2. 共享路径改用 MF 标准 `MFCreateDXGISurfaceBuffer(…, slice, …)`，并用样本的
   私有 `IUnknown` 属性托管 AVFrame 生命周期。旧的自写 `IMFDXGIBuffer` 在
   NVIDIA 上约 120 帧后会 `0xC0000005`，这次一并修掉。
3. `SetOutputBounds` → 预卷：目标前 1 秒开 `AVDISCARD_NONREF`，目标前的输出帧
   直接丢；会调用该接口的管线（SourceReader/部分播放器）可进一步省解码。
4. 诊断：日志带 epoch ms；`HEVC4K_SEEK_TRACE=1` 记录 seek 后前 200 帧；
   `HEVC4K_PERF=1` 记录下载/重排/上传耗时。

同一台 GTX 1050 Ti、同一 WebDAV 文件、同一 1887s 目标：

| 路径 | 修复前 | 修复后 |
|---|---|---|
| SourceReader `verify --position 1887` | 4225ms | **696ms** |
| MediaEngine（NSH 自研播放器） | 4365ms | **641ms** |

- 连续播放 60 秒稳定；连续 seek 99 次无崩溃；1080p / 10bit HDR 也能正常解。
- x86 的 FFmpeg `ctx->hw_device_ctx` 偏移自检仍失败，32 位继续走自建设备/软解；
  零拷贝只在 x64 默认开启。
