#!/usr/bin/env bash
# 从构建机取回产物并回传（x64 + x86），逐个校验远端大小。
#
# 教训：scp 静默失败 / 旧 DLL 被占用时，会让人误以为新代码还在崩。
set -euo pipefail
cd "$(dirname "$0")/.."

TMP=$(mktemp -d)
rdev pull dist "$TMP" >/dev/null
rm -rf dist
cp -r "$TMP/dist" ./dist
rm -rf "$TMP"

REMOTE=${REMOTE:-C:/Users/superman/hevc4k/dist}
./scripts/win.sh "Get-Process hevc4kctl -EA 0 | Stop-Process -Force" >/dev/null 2>&1 || true

upload() {
  local local_path=$1 remote_path=$2
  local size
  size=$(wc -c < "$local_path" | tr -d ' ')
  ./scripts/win-put.sh "$local_path" "$remote_path" >/tmp/hevc4k-put.log 2>&1 || true
  local remote_size
  remote_size=$(./scripts/win.sh "if (Test-Path '$remote_path') { 'SIZE:' + (Get-Item '$remote_path').Length } else { 'SIZE:0' }" 2>/dev/null | grep -o 'SIZE:[0-9]*' | head -1 | cut -d: -f2 || true)
  if [ "$size" != "$remote_size" ]; then
    echo "!! $(basename "$local_path") 上传失败：本地 $size 远端 ${remote_size:-0}" >&2
    cat /tmp/hevc4k-put.log >&2
    exit 1
  fi
  echo "uploaded $local_path ($size bytes)"
}

for f in hevc4kctl.exe hevcdecoder.dll; do
  upload "dist/$f" "$REMOTE/$f"
done

# 32 位那一套放在 x86/ 子目录（它有自己的 FFmpeg DLL）
./scripts/win.sh "New-Item -ItemType Directory -Force '${REMOTE//\//\\}/x86' | Out-Null" >/dev/null 2>&1 || true
for f in hevc4kctl.exe hevcdecoder.dll; do
  upload "dist/x86/$f" "$REMOTE/x86/$f"
done

# FULL=1 时连 FFmpeg DLL 一起重传（换了 FFmpeg 构建后用）
if [ "${FULL:-0}" = "1" ]; then
  for f in avcodec-63.dll avutil-61.dll swresample-7.dll; do
    upload "dist/$f" "$REMOTE/$f"
    upload "dist/x86/$f" "$REMOTE/x86/$f"
  done
fi