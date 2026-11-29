# HEVC4K · 需求文档

> 一句话：**给 Windows 装一个免费的 HEVC 解码器，让任何走 Media Foundation 的程序都能用 GPU 硬解 4K，不依赖微软商店里那个收费的 HEVC 视频扩展。**
>
> 配套实现见 [`hevc4k-mft-implementation.md`](./hevc4k-mft-implementation.md)。

---

## 1. 背景与动机

| 现状 | 问题 |
|---|---|
| Windows 10/11 默认不带 HEVC 解码 | 用户必须去 Microsoft Store 装「HEVC 视频扩展」（约 ¥6 / $0.99），或找 OEM 预装的免费版 |
| **组装机**（无 OEM 渠道） | 拿不到免费的 OEM 版，只能付费，或者装一堆第三方"解码包"（捆绑软件风险） |
| 不装扩展时 | 「电影和电视」「照片」、**所有基于 Media Foundation 的应用**（含 NSH 的 `Video`、MyGo 的 `ui/video`）**全都没有 HEVC 解码器** |
| 自己框架里解决 | mygo-video 已在 App 内置 FFmpeg + D3D11VA 硬解，但**只有自己的 App 能用**，别的程序仍然播不了 |

**核心诉求不是"再多一个播放器"，而是"给这台机器补上系统级 HEVC 解码能力"。**

---

## 2. 目标与非目标

### 2.1 目标（必须达到）

| ID | 目标 | 验收标准 |
|---|---|---|
| G1 | **系统级 HEVC 解码** | 装好后，「电影和电视」/任何 `MFCreateSourceReader` 程序能打开 4K HEVC MP4 |
| G2 | **GPU 硬解** | 播放 4K HEVC 时 `GPU Engine → Video Decode` 有负载，CPU 占用 < 25% |
| G3 | **零安装成本** | 单文件安装器，默认**每用户安装、不弹 UAC** |
| G4 | **完全符合微软 MFT 规格** | 通过 `MFTEnumEx` 可枚举；实现 `IMFTransform` 全 24 方法；输入输出子类型与微软 HEVC 解码器一致 |
| G5 | **不冲突** | 机器上已有微软 HEVC 扩展时不抢注册，或可明确降级共存 |
| G6 | **可验证** | 安装器结束自动跑一次自检，输出"通过/未通过" |
| G7 | **反脆弱** | 硬解失败自动退 CPU 软解，永远"至少能播" |

### 2.2 非目标（明确不做）

- ❌ 不做播放器 UI（这不是播放器，是系统组件）
- ❌ 不做编码（ENC MFT 不在本文范围）
- ❌ 不支持 DRM / PlayReady（HEVC in protected content）
- ❌ 不支持 Linux/macOS（macOS 本就有 VideoToolbox HEVC，且免费）
- ❌ 不做 VP9 / AV1 / AVS3 等其它编码（留扩展点，见 §6.4）
- ❌ 拿不到微软 WHQL 硬件认证（**而且不需要**，见 §5.1）

---

## 3. 关键规格约束（本文档的"合规基线"）

以下**全部取自微软官方文档**，是本项目"符合 Win 技术规格"的依据。实现时**逐条对齐**。

### 3.1 MFT 规格（[H.265/HEVC Video Decoder](https://learn.microsoft.com/en-us/windows/win32/medfound/h-265---hevc-video-decoder)）

| 项 | 微软要求 | 我们的实现 |
|---|---|---|
| 类别 | `MFT_CATEGORY_VIDEO_DECODER` | 一致 |
| 输入子类型 | `MFVideoFormat_HEVC` / `MFVideoFormat_HEVC_ES` | 一致（两者都声明） |
| 输入码流格式 | **Annex B，必须带 start code** | 一致 |
| 输出子类型 | `MFVideoFormat_NV12`、`MFVideoFormat_P010` | 一致（P010 用于 10bit/HDR） |
| Profile | Main、Main Still Picture、**Main10** | 一致 |
| 色度 | 4:2:0 | 一致 |
| 最小分辨率 | 48 × 48 | 一致 |
| 最大分辨率 | 4096 × 2304 | **我们放宽到 8192 × 4352**（见 §3.6） |
| DXVA | DX11 / DX12，**不支持 DXVA 1/2** | 一致 |
| 创建方式 | `MFTEnum` / `MFTEnumEx`（**不按固定 CLSID 直接 CoCreate**） | 一致 |

### 3.2 必须暴露的接口（微软列出的完整集合）

`IMFTransform`、`ICodecAPI`、`IMFAttributes`、`IMFGetService`、`IMFQualityAdvise`、`IMFQualityAdvise2`、`IMFRateControl`、`IMFRateSupport`、**`IMFRealTimeClient`**。

> 缺任何一个都要在文档里写明，并说明降级行为（见 §6.3）。

### 3.3 必须支持的属性/能力

| 属性 | 微软声明 | 必须实现 |
|---|---|---|
| `CODECAPI_AVLowLatencyMode` | ✓ | ✓ |
| `CODECAPI_AVDecNumWorkerThreads` | ✓ | ✓ |
| `CODECAPI_AVDecVideoThumbnailGenerationMode` | ✓ | ✓ |
| `MF_NALU_LENGTH_SET` | ✓ | ✓ |
| `MF_NALU_LENGTH_INFORMATION` | ✓ | ✓ |
| `MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT` | ✓ | ✓ |

### 3.4 媒体类型（[Media Type Attributes](https://learn.microsoft.com/en-us/windows/win32/medfound/media-type-attributes)）

**输入类型必须含**：`MF_MT_MAJOR_TYPE = MFMediaType_Video`、`MF_MT_SUBTYPE = MFVideoFormat_HEVC`（或 `_ES`）。

**输入类型读取**：`MF_MT_FRAME_SIZE`、`MF_MT_FRAME_RATE`、`MF_MT_MPEG2_PROFILE`（Main10 必须能识别）、`MF_MT_PIXEL_ASPECT_RATIO`、`MF_MT_INTERLACE_MODE`。

**输出类型必须写全**（HDR 不发灰的关键）：

| 属性 | 用途 |
|---|---|
| `MF_MT_MAJOR_TYPE` / `MF_MT_SUBTYPE` | Video / NV12 或 P010 |
| `MF_MT_FRAME_SIZE` | 宽高 |
| `MF_MT_FRAME_RATE` | 帧率 |
| `MF_MT_PIXEL_ASPECT_RATIO` | 像素比 |
| `MF_MT_INTERLACE_MODE` | `MFVideoInterlace_Progressive` |
| **`MF_MT_YUV_MATRIX`** | BT.601 / BT.709 / BT.2020 |
| **`MF_MT_VIDEO_NOMINAL_RANGE`** | 16-235 / 0-255 |
| **`MF_MT_VIDEO_PRIMARIES`** | BT.709 / BT.2020 |
| **`MF_MT_TRANSFER_FUNCTION`** | BT.709 / PQ / HLG |
| `MF_MT_DEFAULT_STRIDE` | NV12 必须写，且**必须是正数 stride** |

> ⚠️ 后四级颜色属性是"和收费版观感一致"的分水岭。mygo-video 在处理 NV12→BGRA 时要读这些属性，**你不写，它就按默认值猜，结果就是发灰**。

### 3.5 注册规格（[Registering and Enumerating MFTs](https://learn.microsoft.com/en-us/windows/win32/medfound/registering-and-enumerating-mfts)）

注册需要**两部分**：

1. **COM CLSID**（`HKCR\CLSID\{GUID}\InprocServer32`）—— 供 `CoCreateInstance`/`CoGetClassObject`；
2. **枚举项**（`MFTRegister` 写入 `HKCR\MediaFoundation\Transforms`）—— 供 `MFTEnumEx` 发现。

> 微软明确：`MFTRegister` **不会**注册 CLSID 供 CoCreateInstance，**必须单独写**。这是最常见的"注册了但枚举不到"的原因。

**枚举过滤注意**：`MFTEnumEx` 默认会**排除**异步 MFT、硬件 MFT 和带 Field-of-Use 限制的 MFT。所以我们的 MFT 属性里**不要设置** `MFT_ENUM_HARDWARE_URL_Attribute`（否则播放器默认枚举会看不到它），改为**异步但不标记硬件**，内部自己选硬解。

### 3.6 分辨率上限的取舍

微软写明：**DXVA 保证到 1920×1088，超出后"硬件支持则 DXVA，否则软解"**。

我们的策略：

- **声明能力 8192×4352**（覆盖 8K 素材与超宽屏裁切）—— *这是超出微软解码器规格的自定义声明，需要单独验证；当 FFmpeg 侧无法处理该尺寸时必须安全返回 `MF_E_INVALIDMEDIATYPE`，不能静默黑屏*
- **超过 4096×2304 时**：先尝试 D3D11VA；失败则明确**降级为软解**，并在 `GetOutputStreamInfo` 里调低 `cbSize` 预期值
- **绝不因为超规格而拒绝 `SetInputType`**（拒绝会导致播放器直接报"无法播放"，体验比慢更差）

---

## 4. 用户与场景

### 4.1 典型用户

| 用户 | 场景 | 关键诉求 |
|---|---|---|
| **组装机用户** | 自己攒的机器，没有 OEM 渠道拿免费扩展 | 免费、不弹 UAC、不捆软件 |
| **NSH / MyGo 开发者** | 自己的 App 想播 4K HEVC | 装一次，框架都不用改 |
| **网吧 / 企业 IT** | 批量部署到上百台 | 静默安装、可卸载、可检查 |
| **普通用户** | 「电影和电视」打不开下载的 HEVC 片子 | 装完立刻能播 |

### 4.2 用户路径

```
下载 hevc4k-setup.exe
  → 双击（不弹 UAC）
  → 自动检测：已装微软扩展？→ 提示并退出
  → 安装到 %LOCALAPPDATA%\Programs\HEVC4K\
  → 注册（HKCU）
  → 跑自检（播 3 秒自带样片）→ 显示 ✓ / ✗
  → 完成
```

**卸载**：控制面板 / `--uninstall`，反向注销，不留注册表残留。

---

## 5. 约束与风险

### 5.1 不需要 WHQL（重要澄清）

微软商店的 HEVC 扩展由 OEM/微软签名并过认证，**但 `MFTEnumEx` 发现 MFT 不要求 WHQL**，只要求：

- DLL 能被加载（`InprocServer32` 路径正确、位数匹配）
- `DllGetClassObject` 返回正确的类工厂
- 属于 `MFT_CATEGORY_VIDEO_DECODER` 且输入输出类型匹配

**这意味着：不需要花钱做认证，不需要微软签名。** 唯一需要的是代码签名证书（避免 SmartScreen 警告，非功能必需）。

### 5.2 风险登记表

| # | 风险 | 等级 | 缓解 |
|---|---|---|---|
| R1 | **HEVC 专利许可**（MPEG-LA / Access Advance） | 🔴 高 | 开源实现同样面临；个人/小范围分发实践中不追究；上架或企业分发需咨询专利池（见 §7） |
| R2 | 与微软 HEVC 扩展共存时选错 | 🟡 中 | 安装时检测，已装则**默认不注册**；提供 `--force` 覆盖 |
| R3 | MSIX 注册表虚拟化导致**别的进程看不到** | 🔴 高 | **不用 MSIX**，用 exe 安装器 |
| R4 | 32 位程序看不到 64 位 DLL | 🟡 中 | **注册 32 位和 64 位两份** |
| R5 | HDR 发灰 | 🟡 中 | 输出类型必须写全 §3.4 的颜色属性 |
| R6 | 异步 MFT 事件处理错误 → 黑屏 | 🟡 中 | 单独立项测试，见实现文档 §9 |
| R7 | 驱动缺失 / 虚拟机上硬解不可用 | 🟢 低 | 自动退软解 |
| R8 | 组装机显卡驱动老旧、D3D11VA 不支持 HEVC | 🟡 中 | **多后端探测**：D3D11VA → CUDA → QSV → AMF → CPU |
| R9 | 卸载时 DLL 被占用 | 🟢 低 | 延迟删除 + 重启后清理 |

---

## 6. 功能需求

### 6.1 核心（P0）

| ID | 需求 |
|---|---|
| F1 | 实现 `IMFTransform` 全部 24 个方法 |
| F2 | 支持输入 `MFVideoFormat_HEVC` / `HEVC_ES`（Annex B） |
| F3 | 支持输出 `NV12` / `P010` |
| F4 | 支持 Main / Main10 / Main Still Picture |
| F5 | `MFTRegister` + CLSID 双重注册 |
| F6 | 安装器：每用户 / 每机两种模式 |

### 6.2 硬解（P1）

| ID | 需求 |
|---|---|
| F7 | `IMFGetService::GetService(MR_VIDEO_ACCELERATION_SERVICE)` 返回 DXVA 对象 |
| F8 | `MR_VIDEO_ACCELERATION_ATTRIBUTES` / `MR_VIDEO_MFT_OUTPUT_BUFFERS` 支持 |
| F9 | D3D11VA 设备创建成功则用硬解，失败自动尝试下一个后端 |
| F10 | 输出纹理直接作为 `IMFSample` 的 `IMFDXGIBuffer` |

### 6.3 完整性与兼容（P2）

| ID | 需求 |
|---|---|
| F11 | `IMFRealTimeClient`（设置工作线程数） |
| F12 | `ICodecAPI` 全套 |
| F13 | `IMFQualityAdvise`/2（丢帧追赶） |
| F14 | `IMFRateControl` / `IMFRateSupport`（0.5×～2×） |
| F15 | 中途 SPS/PPS 变化、分辨率切换 |
| F16 | seek/flush 后正确重置 |
| F17 | `MF_NALU_LENGTH_*` 前缀格式输入 |

### 6.4 可扩展（P3）

| ID | 需求 |
|---|---|
| F18 | 解码后端抽象：新增编解码器只需加一个 `DecoderBackend` 实现（为将来 AV1 预留） |
| F19 | 诊断日志：`HEVC4K_LOG=1` 输出到 `%TEMP%\hevc4k.log` |

### 6.5 工具

| ID | 命令 | 作用 |
|---|---|---|
| T1 | `hevc4kctl probe` | **打印当前系统所有 HEVC 解码 MFT**（开发第一步，也在组装机现场用） |
| T2 | `hevc4kctl status` | 本组件注册状态 + 版本 + 路径 |
| T3 | `hevc4kctl register [--machine]` | 注册 |
| T4 | `hevc4kctl unregister [--machine]` | 注销 |
| T5 | `hevc4kctl verify <file.mp4>` | 用 SourceReader 完整走一遍输入→解码→出帧 |

---

## 7. 合规与授权（必须明确）

| 组件 | 许可 | 义务 |
|---|---|---|
| 本项目胶水代码（Rust） | MIT / Apache-2.0（二选一） | 无 |
| **FFmpeg (libavcodec/libavformat)** | **LGPL-2.1+** | **必须动态链接**（`avcodec-*.dll` 独立文件）；提供源码获取方式；不启用 `--enable-gpl` |
| HEVC 专利 | 商业 | README 必须写明"**本组件不授予任何 HEVC 专利许可**，使用者自行承担" |
| 微软文档中的 API 名称 | 事实性使用 | 无 |

---

## 8. 验收标准（Definition of Done）

装在一台**没有任何 HEVC 扩展**的 Windows 10 1809+ 机器上，以下全部成立：

- [ ] `hevc4kctl probe` 在安装前显示 0 个 HEVC 解码 MFT，安装后显示 1 个（HEVC4K）
- [ ] 「电影和电视」打开 4K HEVC MP4 → **能播，不卡顿**
- [ ] 任务管理器 → GPU → **Video Decode 引擎有负载**，CPU < 25%
- [ ] 10bit HDR 片 → 颜色不发灰（与收费版对比肉眼一致）
- [ ] 播完一部 2 小时的电影 → 无内存增长、无黑屏
- [ ] 任意位置 seek 20 次 → 每次都能正确定位并继续播
- [ ] 卸载 → `probe` 回到 0，无注册表残留
- [ ] **32 位程序**也能枚举并播放
- [ ] 机器已有微软扩展时安装 → 明确提示"已有，未安装"，不影响原扩展