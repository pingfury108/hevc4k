# 更新记录

## 0.2.0 - 2026-12-02

### 性能优化
- 64 位默认共享 Media Foundation 的 D3D11 设备，HEVC 零拷贝解码；4K HEVC resume 首帧从 4.2–4.4 秒降到 0.64–0.70 秒（WebDAV 4K，seek 1887s）。
- 共享路径改用 MF 标准 DXGI buffer，并把 AVFrame 生命周期挂到输出样本上，修复 NVIDIA 上约 120 帧后的 `0xC0000005`。
- `SetOutputBounds` 预卷：目标前跳过非参考帧，并丢弃目标前的输出。

### 修复
- `hevc4kctl verify` 支持 URL 和 `--position`，可直接测 seek 到目标帧耗时。
- 日志带 epoch 时间戳；新增 `HEVC4K_PERF`、`HEVC4K_SEEK_TRACE` 诊断开关。

### 兼容性
- `HEVC4K_SHARED_HW=0` 可退回“自建设备 + 下载/上传”路径；x86 仍默认走自建设备/软解。
