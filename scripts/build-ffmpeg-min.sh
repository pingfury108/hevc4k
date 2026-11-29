#!/usr/bin/env bash
# 交叉编译"只带 HEVC 解码"的最小 LGPL 共享 FFmpeg（Windows 32/64 位）。
#
# 为什么自己做：
#   - BtbN 的 win64 完整构建里 avcodec-63.dll 有 90MB，安装包过大；
#   - BtbN 已经不再提供 win32（i686）构建，而"32 位播放器也能用"是硬需求；
#   - 自己 build 还能确保是 **LGPL 共享**（--disable-gpl），合规可控。
#
# 产物：${HEVC4K_FFMPEG_CACHE}/9.1-<arch>-min/{bin,lib,include}
#   arch = x64 | x86
set -euo pipefail

VERSION=${FFMPEG_VERSION:-9.1}
ARCH=${1:-x64}
CACHE=${HEVC4K_FFMPEG_CACHE:-$HOME/.cache/hevc4k-ffmpeg}
WORK=${HEVC4K_FFMPEG_SRC:-$CACHE/src}
OUT=$CACHE/$VERSION-$ARCH-min

case "$ARCH" in
  x64)
    FF_ARCH=x86_64
    CROSS=x86_64-w64-mingw32-
    ;;
  x86)
    FF_ARCH=x86
    CROSS=i686-w64-mingw32-
    ;;
  *)
    echo "用法: $0 [x64|x86]" >&2
    exit 2
    ;;
esac

mkdir -p "$WORK"
cd "$WORK"

# x86 的汇编优化需要 nasm；构建机上没装、也不能 sudo 时，
# 从发行版仓库抓 .deb 解包到缓存目录里用（无需 root）。
ensure_nasm() {
  command -v nasm >/dev/null && return 0
  local tools="$CACHE/tools"
  mkdir -p "$tools"
  if [ ! -x "$tools/usr/bin/nasm" ]; then
    ( cd "$tools" && apt-get download nasm >/dev/null 2>&1 && dpkg-deb -x nasm_*.deb . ) || true
  fi
  if [ -x "$tools/usr/bin/nasm" ]; then
    export PATH="$tools/usr/bin:$PATH"
  else
    echo "!! 找不到 nasm，退回 --disable-x86asm（解码会慢一些）" >&2
    NO_ASM=1
  fi
}
ensure_nasm

if [ ! -d "ffmpeg-$VERSION" ]; then
  if [ ! -f "ffmpeg-$VERSION.tar.xz" ]; then
    echo "== 下载 FFmpeg $VERSION"
    curl -L -o "ffmpeg-$VERSION.tar.xz" "https://ffmpeg.org/releases/ffmpeg-$VERSION.tar.xz"
  fi
  tar xf "ffmpeg-$VERSION.tar.xz"
fi

BUILD=$WORK/build-$VERSION-$ARCH
rm -rf "$BUILD"
mkdir -p "$BUILD"
cd "$BUILD"

# 只要 HEVC 解码 + D3D11VA 硬解；其余（avformat/avfilter/swscale/网络）全关。
"$WORK/ffmpeg-$VERSION/configure" \
  --prefix="$OUT" \
  --enable-cross-compile \
  --arch="$FF_ARCH" \
  --target-os=mingw32 \
  --cross-prefix="$CROSS" \
  --enable-shared \
  --disable-static \
  --disable-programs \
  --disable-doc \
  --disable-autodetect \
  --disable-network \
  --disable-avdevice \
  --disable-avfilter \
  --disable-avformat \
  --disable-swscale \
  --disable-everything \
  --enable-avcodec \
  --enable-avutil \
  --enable-decoder=hevc \
  --enable-parser=hevc \
  --enable-d3d11va \
  --enable-hwaccel=hevc_d3d11va \
  --enable-hwaccel=hevc_d3d11va2 \
  --disable-gpl \
  --disable-version3 \
  --disable-nonfree \
  ${NO_ASM:+--disable-x86asm} \
  --extra-cflags="-O2" \
  --extra-ldflags="-static-libgcc" \
  --logfile="$BUILD/configure.log"

make -j"$(nproc)"
make install

echo "== $OUT"
ls -la "$OUT/bin"