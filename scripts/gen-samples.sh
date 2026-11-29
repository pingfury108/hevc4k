#!/usr/bin/env bash
# 生成测试样片（在构建机上跑：需要带 libx265 的 ffmpeg）
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p tests/fixtures
cd tests/fixtures

gen() {
  local out=$1; shift
  if [ -f "$out" ]; then echo "== $out 已存在"; return; fi
  echo "== 生成 $out"
  ffmpeg -hide_banner -loglevel error -y "$@" "$out"
}

# 1080p Main 8bit：基本路径
gen 1080p_main.mp4 -f lavfi -i testsrc2=size=1920x1080:rate=30 -t 3 \
  -c:v libx265 -preset ultrafast -x265-params "keyint=30:log-level=error" -pix_fmt yuv420p

# 4K Main 8bit：NV12 输出 + 硬解验证
gen 4k8bit.mp4 -f lavfi -i testsrc2=size=3840x2160:rate=30 -t 3 \
  -c:v libx265 -preset ultrafast -x265-params "keyint=30:log-level=error" -pix_fmt yuv420p

# 4K Main10 HDR (PQ / BT.2020)：P010 输出，验证不发灰
gen 4k10bit_hdr.mp4 -f lavfi -i testsrc2=size=3840x2160:rate=30 -t 3 \
  -c:v libx265 -preset ultrafast \
  -x265-params "keyint=30:log-level=error:hdr-opt=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc" \
  -pix_fmt yuv420p10le -color_primaries bt2020 -colorspace bt2020nc -color_trc smpte2084

# 4K 20 秒（600 帧）：性能对比与长跑稳定性用
gen 4k8bit_20s.mp4 -f lavfi -i testsrc2=size=3840x2160:rate=30 -t 20 \
  -c:v libx265 -preset ultrafast -x265-params "keyint=30:log-level=error" -pix_fmt yuv420p

# 安装器自检样片（小体积，随包分发）
mkdir -p ../installer/sample
cp -f 1080p_main.mp4 ../installer/sample/sample1080p.mp4

ls -la