#!/usr/bin/env bash
# 在 Windows 测试机上跑一条 PowerShell 命令
#
#   ./scripts/win.sh 'cd C:\Users\superman\hevc4k; .\hevc4kctl.exe probe'
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
export WIN_HOST=${WIN_HOST:-superman@192.168.31.233}
export WIN_PASS=${WIN_PASS:-superman}
export WIN_TIMEOUT=${WIN_TIMEOUT:-600}
export WIN_CMD_B64=$(printf '%s' "\$ProgressPreference='SilentlyContinue'; [Console]::OutputEncoding=[System.Text.Encoding]::UTF8; $*" | iconv -f UTF-8 -t UTF-16LE | base64 | tr -d '\n')
exec expect "$HERE/lib/win-run.exp"