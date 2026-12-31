#!/usr/bin/env bash
# 容器级验收：AC-6（进程崩溃恢复）、AC-7（docker stop 优雅退出）+ 镜像内扩展/配置自检。
#
# 用法（仓库根目录，需可用的 Docker）：
#   scripts/acceptance.sh            # 先构建镜像再验收
#   SKIP_BUILD=1 scripts/acceptance.sh
#
# 说明：AC-1..AC-5 是编排/预算逻辑，由 `cargo test --workspace` 覆盖，见 README。
# 本脚本用 RPI_BIN 注入哑进程验证 s6 监督与信号链路，不依赖真实 LLM 凭据。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IMAGE="${IMAGE:-zerg-kali:latest}"
NAME="${NAME:-zerg-acceptance}"
FAKE_RPI="$ROOT/scripts/testdata/fake-rpi.sh"
DATA_DIR="$ROOT/target/acceptance-data"
LOG="$DATA_DIR/fake-rpi.log"
mkdir -p "$ROOT/target"

pass() { printf '  \033[32mPASS\033[0m %s\n' "$1"; }
fail() { printf '  \033[31mFAIL\033[0m %s\n' "$1"; exit 1; }
step() { printf '\n== %s ==\n' "$1"; }

cleanup() {
    docker rm -f "$NAME" >/dev/null 2>&1 || true
}
trap cleanup EXIT

if [[ "${SKIP_BUILD:-0}" != "1" ]]; then
    step "构建镜像 $IMAGE"
    docker build -f "$ROOT/deploy/Dockerfile" -t "$IMAGE" "$ROOT"
fi

step "镜像自检：rpi 版本 / 扩展 / s6 服务定义 / 角色定义"
docker run --rm --entrypoint bash "$IMAGE" -ec '
    rpi --version
    test -f /data/pi/agent/extensions/librpi_orchestrator.so
    test -f /data/pi/agent/extensions/librpi_goal.so
    test -f /data/pi/agent/settings.json
    test -f /data/pi/agent/agents/recon.md
    test -f /data/pi/agent/agents/exploit.md
    test -f /data/pi/agent/agents/verify.md
    test -x /etc/s6-overlay/s6-rc.d/rpi-orchestrator/run
    test "$(cat /etc/s6-overlay/s6-rc.d/rpi-orchestrator/type)" = longrun
    test -e /etc/s6-overlay/s6-rc.d/rpi-orchestrator/dependencies.d/base
    test -e /etc/s6-overlay/s6-rc.d/user/contents.d/rpi-orchestrator
'
pass "镜像内文件齐全"

step "启动容器（RPI_BIN=哑进程，日志落宿主机 target/acceptance-data）"
rm -rf "$DATA_DIR"
mkdir -p "$DATA_DIR/workspace" "$DATA_DIR/sessions"
chmod +x "$FAKE_RPI"
docker rm -f "$NAME" >/dev/null 2>&1 || true
docker run -d --name "$NAME" -t \
    -e RPI_BIN=/opt/zerg/fake-rpi.sh \
    -e FAKE_RPI_LOG=/data/workspace/fake-rpi.log \
    -v "$FAKE_RPI:/opt/zerg/fake-rpi.sh:ro" \
    -v "$DATA_DIR/workspace:/data/workspace" \
    -v "$DATA_DIR/sessions:/data/sessions" \
    "$IMAGE" >/dev/null

for _ in $(seq 1 40); do
    grep -q "^START" "$LOG" 2>/dev/null && break
    sleep 0.5
done
if ! grep -q "^START" "$LOG" 2>/dev/null; then
    docker logs "$NAME" || true
    fail "s6 未拉起 rpi-orchestrator 服务"
fi
first_line="$(grep "^START" "$LOG" | head -1)"
echo "  首次启动参数: $first_line"
[[ "$first_line" == *"--session-dir /data/sessions"* ]] \
    && pass "启动参数包含 --session-dir /data/sessions" \
    || fail "启动参数不符合预期: $first_line"
[[ "$first_line" != *"--continue"* ]] \
    && pass "首次无会话时不带 --continue" \
    || fail "无会话时不应带 --continue: $first_line"

step "AC-6 进程崩溃恢复：kill -9 后由 s6 拉起并自动 --continue"
# 模拟崩溃前已有会话文件。
printf '{"type":"session"}\n' > "$DATA_DIR/sessions/fake-session.jsonl"
docker exec "$NAME" sh -c 'pkill -KILL -f fake-rpi.sh || true'
for _ in $(seq 1 40); do
    starts="$(grep -c "^START" "$LOG" 2>/dev/null || true)"
    [[ "${starts:-0}" -ge 2 ]] && break
    sleep 0.5
done
starts="$(grep -c "^START" "$LOG" 2>/dev/null || true)"
[[ "${starts:-0}" -ge 2 ]] || { docker logs "$NAME" || true; fail "s6 未在崩溃后重启服务 (starts=$starts)"; }
last_line="$(grep "^START" "$LOG" | tail -1)"
echo "  重启后启动参数: $last_line"
[[ "$last_line" == *"--continue"* ]] \
    && pass "重启后自动续跑 (--continue)" \
    || fail "重启后缺少 --continue: $last_line"

step "AC-7 docker stop：rpi 收到 SIGTERM 并优雅退出"
docker stop -t 20 "$NAME" >/dev/null
stop_code="$(docker inspect -f '{{.State.ExitCode}}' "$NAME")"
grep -q "^TERM" "$LOG" \
    && pass "哑进程收到 SIGTERM 并写入了退出标记" \
    || fail "未观察到 TERM 标记（docker stop 退出码 $stop_code）"
[[ "$stop_code" -eq 0 || "$stop_code" -eq 143 ]] \
    && pass "容器在宽限期内退出（exit code $stop_code）" \
    || fail "容器退出码异常: $stop_code"

echo
echo "容器级验收完成（AC-6 / AC-7）。AC-1..AC-5 见 cargo test --workspace。"
