#!/bin/bash
# 离线验收用哑 rpi：记录启动参数，收到 SIGTERM 时写标记并优雅退出。
# 由 scripts/acceptance.sh 通过 RPI_BIN 注入，不进入生产镜像。
set -euo pipefail

echo "START $*" >> "${FAKE_RPI_LOG:-/data/workspace/fake-rpi.log}"

# 容器无 TTY 时 run 脚本用 script(1) 包一层 pty；docker stop 时 SIGHUP 也可能先到。
trap 'echo "TERM $*" >> "${FAKE_RPI_LOG:-/data/workspace/fake-rpi.log}"; exit 0' TERM INT HUP

while true; do
    sleep 1 &
    wait $! || true
done
