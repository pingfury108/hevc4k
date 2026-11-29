#!/usr/bin/env bash
# 交叉编译到 Windows（x64 为主，附带 x86 便于 32 位播放器）。
#
# 产物：
#   dist/                         64 位主程序 + 64 位 FFmpeg
#   dist/x86/                     32 位主程序 + 32 位 FFmpeg
#   dist/ffmpeg-minimal/          64 位 FFmpeg（供安装器/排障单独拷贝）
set -euo pipefail
cd "$(dirname "$0")/.."

CACHE=${HEVC4K_FFMPEG_CACHE:-$HOME/.cache/hevc4k-ffmpeg}
OUT=dist
rm -rf "$OUT"
mkdir -p "$OUT/x86"

build_arch() {
  local target=$1 arch=$2
  echo "== 构建 $target"
  cargo build --release --target "$target"
  cp "target/$target/release/hevcdecoder.dll" "$3/"
  cp "target/$target/release/hevc4kctl.exe" "$3/"
  local ff=${HEVC4K_FFMPEG_DIR:-$CACHE/9.1-$arch-min}
  if [ -d "$ff/bin" ]; then
    cp "$ff/bin/avcodec-63.dll" "$ff/bin/avutil-61.dll" "$ff/bin/swresample-7.dll" "$3/"
  else
    echo "!! 找不到 FFmpeg: $ff（先跑 scripts/build-ffmpeg-min.sh $arch）"
  fi
}

build_arch x86_64-pc-windows-gnu x64 "$OUT"
build_arch i686-pc-windows-gnu x86 "$OUT/x86"

cp "$CACHE/9.1-x64-min/LICENSE.txt" "$OUT/FFMPEG-LICENSE.txt" 2>/dev/null || true
echo "== $OUT"
ls -la "$OUT" "$OUT/x86"