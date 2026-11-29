#!/usr/bin/env bash
# 下载 BtbN 的 FFmpeg 9.1 win64 LGPL 共享构建（头文件 + DLL + .def 同源）
#
# ⚠️ 正常的构建流程用 scripts/build-ffmpeg-min.sh 自己编译（几十 MB → 3MB，且必须
# 显式打开 d3d11va/hevc_d3d11va2 才有硬解）。本脚本只作为**排障对照**：想确认
# "问题出在我们的最小构建还是我们的代码"时，把这里的完整构建拷到 dist/ 里再跑一遍。
#
# 为什么钉这个版本：avcodec 63.24.100 / avutil 61，与 crates/ffmpeg 里镜像的
# 结构体一一对应；LGPL 共享构建满足"动态链接"的许可要求（不含 GPL 部分）。
#
# 安装位置默认在项目外的缓存目录，避免 375MB 的二进制进仓库/进同步目录：
#   ${HEVC4K_FFMPEG_CACHE:-~/.cache/hevc4k-ffmpeg}/9.1/{bin,include,lib}
set -euo pipefail
cd "$(dirname "$0")/.."

VER=9.1
NAME="ffmpeg-n${VER}-latest-win64-lgpl-shared-${VER}"
URL="https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/${NAME}.zip"
CACHE=${HEVC4K_FFMPEG_CACHE:-$HOME/.cache/hevc4k-ffmpeg}

mkdir -p "$CACHE"
cd "$CACHE"

if [ ! -f "ffmpeg-n${VER}.zip" ]; then
  echo "== 下载 $URL"
  curl -L -o "ffmpeg-n${VER}.zip" "$URL"
fi

rm -rf "unzip-$VER" "$VER"
mkdir -p "unzip-$VER"
unzip -q -o "ffmpeg-n${VER}.zip" -d "unzip-$VER"
SRC="unzip-$VER/$NAME"
mkdir -p "$VER"
cp -r "$SRC/include" "$SRC/bin" "$SRC/lib" "$VER/"
cp "$SRC/LICENSE.txt" "$VER/" 2>/dev/null || true

echo "== $CACHE/$VER 就绪"
grep -h "LIBAVCODEC_VERSION_MAJOR\|LIBAVCODEC_VERSION_MINOR" "$VER"/include/libavcodec/version*.h | head -3