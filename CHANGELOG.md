# Changelog

## 0.2.0 - 2026-12-02

### Performance
- 64-bit builds now share the Media Foundation D3D11 device for zero-copy HEVC decode. 4K HEVC resume first frame drops from 4.2–4.4s to 0.64–0.70s (WebDAV 4K, seek 1887s).
- The shared path now uses the standard MF DXGI buffer and attaches the AVFrame lifetime to the output sample, fixing the `0xC0000005` after about 120 frames on NVIDIA.
- `SetOutputBounds` preroll: skip non-reference frames and drop output before the seek target.

### Fixes
- `hevc4kctl verify` accepts URLs and `--position` to measure seek-to-target latency.
- Log lines now carry epoch timestamps; add `HEVC4K_PERF` and `HEVC4K_SEEK_TRACE` diagnostics.

### Compatibility
- Set `HEVC4K_SHARED_HW=0` to fall back to the own-device download/upload path. x86 still defaults to the own-device/software path.
