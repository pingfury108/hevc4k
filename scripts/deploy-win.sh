#!/usr/bin/env bash
# 首次部署：把 dist/ 与样片传到 Windows 测试机
set -euo pipefail
cd "$(dirname "$0")/.."

BASE=${BASE:-C:/Users/superman}
FIXTURES=$BASE/fixtures

if [ ! -f dist/hevc4kctl.exe ]; then
  echo "dist/ 还没有产物，先跑 ./scripts/build.sh（构建机上）或 rdev ./scripts/build.sh"
  exit 1
fi

echo "== 准备远程目录"
./scripts/win.sh "New-Item -ItemType Directory -Force '$BASE/dist','$BASE/fixtures' | Out-Null" >/dev/null 2>&1 || true
./scripts/win.sh "Remove-Item -Recurse -Force '$BASE/dist' -EA 0; New-Item -ItemType Directory -Force '$BASE/dist' | Out-Null" >/dev/null 2>&1

echo "== 上传 dist（x64 + x86 + FFmpeg）"
./scripts/win-put.sh dist "$BASE/" >/tmp/hevc4k-put.log 2>&1 || true
# 上一步会把 dist 目录放进 $BASE/dist
if [ ! -f tests/fixtures/1080p_main.mp4 ]; then
  echo "!! 缺样片，先跑 scripts/gen-samples.sh"
  exit 1
fi

echo "== 上传样片"
./scripts/win-put.sh tests/fixtures "$BASE/" >/tmp/hevc4k-put2.log 2>&1 || true
./scripts/win.sh "if (Test-Path '$BASE/fixtures/fixtures') { Move-Item -Force '$BASE/fixtures/fixtures/*.mp4' '$BASE/fixtures/'; Remove-Item -Recurse -Force '$BASE/fixtures/fixtures' }" >/dev/null 2>&1 || true

echo "== probe"
./scripts/win.sh "cd '$BASE/dist'; .\\hevc4kctl.exe probe"