# HEVC4K

![build-installer](https://github.com/pingfury108/hevc4k/actions/workflows/build-installer.yml/badge.svg)

给 Windows 补一个**系统级**的 HEVC 解码器：装一次，任何走 Media Foundation 的程序
（电影和电视、照片、以及你自己基于 `MFCreateSourceReader` 的应用）都能播 4K HEVC，
不需要买商店里的「HEVC 视频扩展」。

* 组件：`hevcdecoder.dll` —— 注册为 `MFT_CATEGORY_VIDEO_DECODER` 的 `IMFTransform`
  （同步 MFT），解码核心是运行时加载的 FFmpeg（**自编译最小 LGPL 共享构建**，只含 HEVC 解码 + D3D11VA）。
* 工具：`hevc4kctl.exe` —— `probe` / `status` / `register` / `unregister` / `verify` / `selftest` / `ffmpeg`。
* 安装器：Inno Setup，每用户安装（不弹 UAC），**6.2 MB**，同时装 64 位与 32 位两套。
* 规格与设计：`docs/hevc4k-mft-requirements.md`、`docs/hevc4k-mft-implementation.md`；
  **实现进度、实测证据、逐条审计** 见 `docs/status.md`。

```
任何 MF 程序 ──MFTEnumEx(VIDEO_DECODER, HEVC→NV12/P010)──▶ hevcdecoder.dll
                                                             │ 纯 Rust：COM 层 + 状态机
                                                             │ LoadLibrary + GetProcAddress
                                                             ▼
                                       avcodec-63.dll / avutil-61.dll（最小构建，无 GPL）
                                                             │ D3D11VA（共享 MF 的设备）或 CPU
                                                             ▼
                                  ID3D11Texture2D（MF 的设备） / NV12·P010 内存缓冲
```

## 目录

```
crates/core      纯逻辑（NAL 归一化、位深转换），有单元测试，任何平台可跑
crates/ffmpeg    纯 Rust 的 FFmpeg 绑定：LoadLibraryEx + 结构体镜像 + 偏移运行时自检
crates/decoder   解码后端抽象（DecoderBackend）+ FFmpeg 实现（硬解/软解同构）
crates/mft       hevcdecoder.dll：IMFTransform / IMFAttributes / IMFGetService / ICodecAPI /
                 IMFQualityAdvise(2) / IMFRateControl(Support) / IMFRealTimeClient + 注册表
crates/ctl       hevc4kctl.exe
installer        Inno Setup 脚本（每用户安装、共存检测、自检、卸载）
scripts          构建、FFmpeg 最小构建、部署、样片生成
```

## 构建

只需要 Rust 工具链 + mingw（不需要 Visual Studio，也不需要 C 编译器）：

```bash
rustup target add x86_64-pc-windows-gnu i686-pc-windows-gnu
./scripts/build-ffmpeg-min.sh x64     # 最小 FFmpeg（只含 HEVC 解码 + D3D11VA，LGPL 共享）
./scripts/build-ffmpeg-min.sh x86
./scripts/build.sh                    # 产出 dist/（x64）与 dist/x86/（x86）
```

重负载构建建议丢到构建机上（`rdev`）：

```bash
rdev ./scripts/build-ffmpeg-min.sh x64
rdev ./scripts/build.sh
```

FFmpeg 源码与构建产物放在项目外的缓存目录（默认 `~/.cache/hevc4k-ffmpeg`），不进仓库。

### 安装器

需要 Inno Setup 6/7 的 `ISCC.exe`（只支持 Windows）：

```powershell
iscc installer\hevc4k.iss          # 产出 installer\out\hevc4k-setup-0.1.0.exe
```

### GitHub Actions

`.github/workflows/build-installer.yml` 在 push / PR 上构建 x64、x86 与自检样片，
再在 Windows runner 上用 Inno Setup 生成安装包。打 `v*` tag 时，安装包会自动附加到 GitHub Release。

## 在 Windows 上验证

```powershell
cd dist
.\hevc4kctl.exe probe                              # 安装前：0 个 HEVC 解码 MFT
.\hevc4kctl.exe register                           # 每用户注册（HKCU，不弹 UAC）
.\x86\hevc4kctl.exe register                       # 32 位那一份（32 位注册表视图）
.\hevc4kctl.exe selftest                           # 43 条协议合规断言
.\hevc4kctl.exe verify sample4k.mp4 --frames 30                 # 软解
.\hevc4kctl.exe verify sample4k.mp4 --frames 30 --hw            # 硬解（D3D11VA）
.\hevc4kctl.exe verify hdr10.mp4 --frames 30 --hw --p010        # 10bit HDR（P010）
.\hevc4kctl.exe verify sample4k.mp4 --frames 30 --hw --seek 20  # seek 稳定性
.\hevc4kctl.exe unregister                         # 回到 0
```

`HEVC4K_LOG=1` 会把解码路径（后端、NAL 格式、首帧颜色、hw 帧）写到 `%TEMP%\hevc4k.log`。

本地开发机 → Windows 测试机的部署/执行脚本（SSH + 密码）：

```bash
./scripts/gen-samples.sh    # 生成测试样片（在构建机上跑）
./scripts/deploy-win.sh     # 首次：上传 dist/ 与样片
./scripts/sync.sh           # 日常：只回传自研产物（FULL=1 连 FFmpeg 一起），并校验远端大小
./scripts/win.sh 'cd C:\Users\superman\dist; .\hevc4kctl.exe probe'
```

## 运行期开关

| 环境变量 | 作用 |
|---|---|
| `HEVC4K_LOG=1` | 打开诊断日志（`%TEMP%\hevc4k.log`） |
| `HEVC4K_FORCE_CPU=1` | 忽略客户端的 D3D 设备、也不自建硬件设备，强制软解 |
| `HEVC4K_DISABLE_HW=1` | 保留设备但不用硬解 |
| `HEVC4K_SHARED_HW=0` | 关闭零拷贝（仅 64 位默认开启），退回“自建 D3D11VA 设备 + 下载内存 + 上传纹理”（兼容模式） |
| `HEVC4K_PERF=1` | 记录每帧下载/重排/上传耗时（配合 `HEVC4K_LOG=1`） |
| `HEVC4K_SEEK_TRACE=1` | 记录 seek 后前 200 个输出帧的时间戳（配合 `HEVC4K_LOG=1`） |
| `HEVC4K_FFMPEG_DIR=<dir>` | 指定 FFmpeg DLL 目录（默认取 DLL 自身所在目录） |
| `HEVC4K_BIND=decoder\|shader` | 调试 D3D11VA 纹理 BindFlags（默认 `shader`） |

## 许可

本仓库胶水代码：MIT OR Apache-2.0。
随包分发的是**自编译的 FFmpeg 最小 LGPL 共享构建**（`avcodec-63.dll` 等独立文件，
`--disable-gpl --disable-version3`，源码获取方式：
`scripts/build-ffmpeg-min.sh` 固定用 ffmpeg.org 的 9.1 源码包）。
本项目**不授予任何 HEVC 专利许可**，使用者自行承担。
