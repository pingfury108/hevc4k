#!/usr/bin/env bash
# 上传本地文件/目录到 Windows 测试机
#
#   ./scripts/win-put.sh dist C:/Users/superman/hevc4k
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
export WIN_HOST=${WIN_HOST:-superman@192.168.31.233}
export WIN_PASS=${WIN_PASS:-superman}
export WIN_SRC=$1
export WIN_DST=$2
exec expect "$HERE/lib/win-put.exp"