#!/usr/bin/env bash
# 从 Windows 测试机下载文件
#
#   ./scripts/win-get.sh C:/Users/superman/shot.png /tmp/shot.png
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
export WIN_HOST=${WIN_HOST:-superman@192.168.31.233}
export WIN_PASS=${WIN_PASS:-superman}
export WIN_SRC=$1
export WIN_DST=$2
exec expect "$HERE/lib/win-get.exp"
