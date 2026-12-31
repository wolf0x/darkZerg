# Zerg — 基于 rpi 的单进程 CTF 解题编排系统

按 `zergsdd.md`（SDD v1.0）搭建的工程实现：**单 `rpi` 主进程 + DAG 编排 + 原生子进程子代理 + s6-overlay 守护**，运行在 Kali Linux 容器中。

```
┌──────────────────────── Kali Linux 容器（s6-overlay = PID 1）─────────────────────────┐
│  /etc/s6-overlay/s6-rc.d/rpi-orchestrator  (longrun, 依赖 base)                          │
│        │                                                                               │
│        ▼                                                                               │
│  rpi 主进程（RPI_CODING_AGENT_DIR=/data/pi/agent）                                       │
│   ├── rpi-orchestrator  (librpi_orchestrator.so)                                       │
│   │     ├── plan       建图 / 改图（ID 唯一、依赖存在、无环）                            │
│   │     ├── dispatch   推进一波 ready set，逐节点验收，失败传播，停滞检测                │
│   │     └── subagent   单次委派                                                        │
│   ├── rpi-goal          (librpi_goal.so)  目标 + 轮数/墙钟/token 预算，超限暂停          │
│   └── 角色定义 /data/pi/agent/agents/{recon,exploit,verify}.md   tools 白名单 + 提示词  │
│        │ dispatch 派生  rpi -p --no-session --exclude-tools ... --tools ...              │
│        ▼                                                                               │
│   child rpi 子进程（无编排工具，独立 stdin/stdout，进程组隔离，超时/取消整树 kill）       │
└────────────────────────────────────────────────────────────────────────────────────────┘
```

## 目录结构

```text
.
├── Cargo.toml / Cargo.lock           # Rust workspace
├── crates/
│   ├── rpi-orchestrator/             # DAG 编排扩展（cdylib）← 本项目增强
│   ├── rpi-goal/                     # 目标与预算扩展（cdylib，原样固定）
│   └── rpi-abi-test-support/         # 扩展集成测试用宿主桩
├── deploy/
│   ├── Dockerfile                    # 多阶段：编译扩展 + rpi-cli → Kali + s6-overlay
│   ├── docker-compose.yml            # 运行编排（卷、环境变量、安全选项）
│   └── rootfs/                       # 直接叠加进镜像的配置
│       ├── etc/s6-overlay/s6-rc.d/{rpi-orchestrator,user}/
│       └── data/pi/agent/{settings.json, models.json.example, agents/*.md}
│       └── data/workspace/{AGENTS.md, tools.md, tsec_boot.md}  # 自动加载的工作区须知、工具速查与启动提示
├── dashboard/
│   ├── server.py                     # 实时看板服务（只读容器内最新会话 jsonl，仅监听 127.0.0.1）
│   └── index.html                    # 单页看板：推理过程 / 工具调用 / 目标与统计
├── scripts/
│   ├── acceptance.sh                 # 容器级验收（AC-6 / AC-7 + 镜像自检）
│   └── testdata/fake-rpi.sh          # 离线验收用的哑 rpi
├── Makefile
├── TOOLING.md                        # 按 TSecBench 题型的工具清单与安装状态对照
└── zergsdd.md                        # 原始设计文档
```

## 快速开始

### 1. 本地构建与单元/集成测试（不需要 Docker）

```bash
cargo test --workspace          # 含 AC-1..AC-5 验收测试；Windows / Linux 均可
cargo build --release -p rpi-orchestrator -p rpi-goal
# Linux 产物：target/release/librpi_orchestrator.so、librpi_goal.so
```

### 2. 构建 Kali 容器镜像

```bash
docker build -f deploy/Dockerfile -t zerg-kali:latest .
# 或
docker compose -f deploy/docker-compose.yml build
```

镜像分三阶段：

| 阶段 | 基础镜像 | 产物 |
|---|---|---|
| `ext-builder` | `rust:1.88-bookworm`（扩展 MSRV） | `librpi_orchestrator.so`、`librpi_goal.so` |
| `rpi-builder` | `rust:1.101-bookworm`（`rpi-cli` 1.6.0 MSRV） | `/usr/local/bin/rpi` |
| 运行阶段 | `kalilinux/kali-rolling` + s6-overlay v3.2.3.2 | 镜像 `zerg-kali` |

> 首次构建需要在容器内 `cargo install rpi-cli`，耗时较长（约数分钟到十几分钟）。
> 可传 `--build-arg RPI_RUST_IMAGE=...` 指定带 Rust ≥1.101 的镜像，`RPI_VERSION` 指定 rpi 版本。

### 3. 运行

```bash
# 1) 准备模型配置（二选一）
#    a. 用环境变量：export ANTHROPIC_API_KEY=... / OPENAI_API_KEY=...
#    b. 网关：cp deploy/rootfs/data/pi/agent/models.json.example 到卷内 /data/pi/agent/models.json
#       并设置 RPI_GATEWAY_API_KEY
# 2) 起容器
docker compose -f deploy/docker-compose.yml up -d
docker compose -f deploy/docker-compose.yml logs -f
```

s6 作为 PID 1 拉起 `rpi-orchestrator` 服务（longrun）；`rpi` 崩溃会被自动拉起并 `--continue` 恢复最近会话（首次无会话时自动不带 `--continue`，见「与 SDD 的偏差」）。

**交互 / 下达任务：**

```bash
# 交互式控制台：独立会话，共享 /data/workspace 与 /data/pi/agent（推荐日常使用）
docker compose -f deploy/docker-compose.yml exec zerg-ctf \
    rpi --console --session-id admin --session-dir /data/sessions

# 一次性任务（写入工作区产物）
docker compose -f deploy/docker-compose.yml exec zerg-ctf \
    rpi -p "解题：/data/workspace/chal 下是题目附件，先侦察再利用，最终把 flag 写入 /data/workspace/flag.txt"
```

常驻服务本身在无 TTY 时由 `script(1)` 分配 pty，让 rpi 以 TUI 模式常驻并保持可恢复会话；日志可用 `docker logs` 查看（含 TUI 控制字符属正常）。

## 扩展行为说明

### rpi-orchestrator（`plan` / `dispatch` / `subagent`）

- `plan`: `set` / `update`（`addNodes`、`removeIds`、`setDeps`、`reset`）/ `show`。校验 ID 唯一、依赖存在、无环；`done` 只能由 `dispatch` 写入。
- `dispatch`: 一次推进一波（wave）就绪节点，批大小 `maxParallel`（1..16，默认 4）；每个子进程：
  `rpi -p --no-session --exclude-tools subagent,plan,dispatch,delegate_task,ask_user,goal,goal_complete,goal_blocked,goal_wait [--tools <role 白名单>] [--provider .. --model ..]`，
  环境变量 `RPI_MAX_TURNS_PER_RUN=<node.maxTurns>`（1..32，默认 8），墙钟超时（10..1800s，默认 300），取消/超时 kill 整个进程组。
- **逐节点验收**：子进程退出码 0 之后，若声明 `expectFile` 则检查文件存在；若声明 `verify` 则执行命令并要求 exit 0；不满足标记 `failed`。`failed` 的下游传递性 `skipped`。
- **无进展检测**：ready set 为空但仍有 `pending` 节点 → 返回 `no progress` 错误，不空转。
- **停滞检测（本项目新增，SDD §4.3 / 阶段二）**：连续 `RPI_ORCHESTRATOR_STALL_WAVES` 波（默认 3，`0` 关闭）没有新增 `done` 节点 → 注入 `STALLED` 通知；后续 `dispatch` 返回错误，直到：
  - `plan(action="set")` 重写计划（清除停滞计数），或
  - `dispatch(acknowledgeStall=true)` 显式确认（通常先 `plan(update ...)` 修订图）。
  `plan(action="update")` 不会清除计数——反复小改图重试正是要拦截的空转模式。
- 返回的 `details.stall = {streak, stalled, limit}` 可观测。

### 角色定义（SDD §5.4，本项目新增）

`/data/pi/agent/agents/*.md`（查找顺序：`$RPI_ORCHESTRATOR_AGENTS_DIR` → `$RPI_CODING_AGENT_DIR/agents` → `~/.rpi/agent/agents`）：

```markdown
---
name: recon
description: 侦察与信息收集（只读）
tools: read, bash
---
你是侦察子代理……
```

节点（或 `subagent` 工具）声明 `role: "recon"` 时：`tools` 列表成为子进程的 `--tools` 白名单（`--exclude-tools` 递归守卫始终生效），Markdown 正文前置到子进程 stdin 的任务之前。角色名无匹配定义时保持上游行为（仅作标签）。

CTF 角色见 `deploy/rootfs/data/pi/agent/agents/`：`recon`（read, bash）、`exploit`（read, bash, edit, write）、`verify`（read, bash）。

### rpi-goal

原样固定自上游：`goal` / `goal_complete` / `goal_blocked` / `goal_wait` 工具、`/goal` 命令与 AgentSettled 续跑；`maxTurns`、`maxMinutes`（`/goal time`）、tokens 预算耗尽后暂停并注入通知。编排层预算与子代理级 `RPI_MAX_TURNS_PER_RUN` 相互独立。

## 环境变量与配置

| 变量 | 镜像默认 | 说明 |
|---|---|---|
| `RPI_CODING_AGENT_DIR` | `/data/pi/agent` | agent 目录：`extensions/`、`settings.json`、`models.json`、`agents/` |
| `RPI_CODING_AGENT_SESSION_DIR` | `/data/sessions` | 会话持久化目录（卷） |
| `RPI_ORCHESTRATOR_AGENTS_DIR` | `/data/pi/agent/agents` | 角色定义目录 |
| `RPI_ORCHESTRATOR_GUIDE` | `1` | 向 system prompt 注入 plan/dispatch 编排引导 |
| `RPI_ORCHESTRATOR_STALL_WAVES` | `3` | 连续无新增 done 的波数阈值，`0` 关闭 |
| `RPI_MAX_TURNS_PER_RUN` | 由 dispatch 按节点注入 | 子进程轮数硬上限 |
| `RPI_WORKSPACE` | `/data/workspace` | 服务工作目录（卷） |
| `RPI_EXTRA_ARGS` | 空 | 追加给 `rpi` 的参数（空格分隔，如 `--model gateway/x --console`） |
| `RPI_BIN` | `/usr/local/bin/rpi` | 仅验收脚本注入哑进程用 |

扩展加载：`rpi` 启动时自动扫描 `$RPI_CODING_AGENT_DIR/extensions/*.so`，镜像内即 `/data/pi/agent/extensions/{librpi_orchestrator,librpi_goal}.so`。

## 验收标准对照（SDD §8）

| ID | 标准 | 验证方式 | 位置 |
|---|---|---|---|
| AC-1 | 链 a→b→c 三波各起 1 个子进程，顺序正确 | `sdd_ac1_chain_runs_one_wave_per_node_in_order`（注入 fixture 捕获每波 ready set） | `crates/rpi-orchestrator/src/lib.rs` |
| AC-2 | 子代理不产出 `expectFile` 但 exit 0 → `failed` | `sdd_ac2_exit_zero_without_expect_file_is_failed` | `crates/rpi-orchestrator/src/lib.rs` |
| AC-3 | ready set 空且 pending 存在 → no progress | `sdd_ac3_no_ready_node_with_pending_reports_no_progress` | `crates/rpi-orchestrator/src/lib.rs` |
| AC-4 | 递归守卫：子进程工具列表不含 subagent/plan/dispatch | `child_command_sets_recursion_guard_and_turn_budget`、`child_command_applies_role_tool_allowlist_without_losing_recursion_guard` | `crates/rpi-orchestrator/src/spawn.rs` |
| AC-5 | `maxTurns` 超限暂停并注入通知 | 编排层停滞：`sdd_ac5_stall_guard_pauses_and_recovers`；goal 预算：`cargo test -p rpi-goal`（`tests/verdicts.rs` 等官方用例） | `lib.rs` / `crates/rpi-goal/tests` |
| AC-6 | 崩溃恢复：kill 主进程，s6 拉起并 `--continue` | `scripts/acceptance.sh`（哑进程 + 预置会话文件） | 容器验收 |
| AC-7 | `docker stop` 后收到 TERM 并优雅退出 | `scripts/acceptance.sh`（检查哑进程 TERM 标记与容器退出码） | 容器验收 |

```bash
cargo test --workspace                # AC-1..AC-5
bash scripts/acceptance.sh            # AC-6 / AC-7 + 镜像自检（需 Docker）
```

## 与 SDD 的偏差与修正（对照 rpi v1.6.0 实际行为）

| SDD 写法 | 实际 rpi / s6 行为 | 本项目处理 |
|---|---|---|
| run 脚本 `rpi --continue --session-dir /data/sessions -c /data/workspace` | `-c` 是 `--continue` 短选项，不是 cwd | 用 `cd /data/workspace`；`--continue` 按需追加 |
| `--continue` 启动 | 无会话时以 `no session matches the most recent session` 退出 → s6 重启风暴 | 检测到 `*.jsonl` 会话才加 `--continue` |
| `PI_CODING_AGENT_DIR` / `PI_CODING_AGENT_SESSION_DIR` | rpi 使用 `RPI_` 前缀 | 改用 `RPI_CODING_AGENT_DIR` / `RPI_CODING_AGENT_SESSION_DIR` |
| `settings.json` 中 `"tools": {"enableSubagent": true}` | rpi 不存在该设置；扩展按目录自动加载 | 不写无效字段；`settings.json` 只保留 `sessionDir`、`defaultThinkingLevel` |
| 原生 `subagent` 工具 | rpi 无内置 subagent；`rpi-orchestrator` 提供子进程版 `subagent`，`rpi-subagents` 提供进程内 `delegate_task` | 使用 `rpi-orchestrator` 的 `subagent`（与 SDD 的“子进程”模型一致） |
| 子代理定义 `/data/pi/agent/agents/*.md` | rpi 不原生加载 agents/*.md | 由 `rpi-orchestrator` 的 `roles.rs` 加载：`tools:` → `--tools`，正文 → 任务前缀 |
| CTF 白名单 `read, bash, grep, find, ls` | rpi 内置工具只有 `read, bash, edit, write, docs`（+ Windows `powershell`），无 grep/find/ls | 角色白名单改用 `recon: read, bash`、`exploit: read, bash, edit, write`、`verify: read, bash`（检索用 `bash`） |
| `user-bundles.d/user/contents.d/` | s6-overlay v3 路径为 `/etc/s6-overlay/s6-rc.d/user/contents.d/` | 使用实际路径 |
| 子代理 `--no-session`、`--exclude-tools subagent,plan,dispatch` | 实际还排除 `delegate_task, ask_user, goal*` | 保留上游更严格列表 |
| `RPI_ORCHESTRATOR_GUIDE=1` 注入引导 | 上游仅在 `plan`+`dispatch` 均在工具清单时生效 | 保留；编排工具已由扩展注册 |

## 实时看板（工作轨迹与推理过程）

宿主机启动一个只读看板服务，通过 `docker exec` 增量读取容器内 `rpi` 会话 `*.jsonl`，浏览器打开 <http://127.0.0.1:8900> 即可实时观察：

```bash
python dashboard/server.py        # 或 make dashboard
# 浏览器访问 http://127.0.0.1:8900
```

- **时间线**：用户指令 → 每个助手回合（`thinking` 推理过程、正文、模型与 token 用量）→ 每次工具调用（命令/参数、运行中动画、结果输出、耗时、成功/失败）。
- **侧栏**：`goal` 目标状态（ACTIVE/PAUSED、轮次、tokens）、运行统计、token 分布、工具调用分布、工作区近期文件变动与运行中的子代理数。
- 服务每 0.7s 轮询容器内最新的 `*.jsonl`，前端每 0.8s 以 `/api/state?after=<rev>` 增量拉取；切到新会话自动清空重置。
- 参数：`--port`（默认 8900）、`--container`（`zerg-ctf`）、`--session-dir`（`/data/sessions`）、`--interval`（0.7）；也可用环境变量 `ZERG_DASHBOARD_PORT` / `ZERG_CONTAINER` / `ZERG_SESSION_DIR`。默认只绑定 `127.0.0.1`。
- 子代理由 `dispatch`/`subagent` 以 `--no-session` 启动，其过程不落入主会话日志；期间看板显示「子代理运行中 ×N」并以 `/data/workspace` 下文件变动体现活性，`dispatch` 返回后结果整体出现在主时间线。
- 调试参数：`?noauto=1` 关闭自动滚动。

## 安全说明（SDD §7）

- 每个子代理通过 `--tools` 只拿角色声明的白名单，且始终排除 `subagent/plan/dispatch/delegate_task/ask_user/goal*`。
- 子代理使用独立进程组，取消/超时 kill 整棵进程树；`--no-session` 不落会话文件。
- 容器默认不挂载 `docker.sock`，`no-new-privileges: true`，无特权端口与外露服务。
- 进一步加固（生产建议）：`read_only: true` + `tmpfs` + `S6_READ_ONLY_ROOT=1`；改用非 root 用户运行并调整 `/data` 属主；网络命名空间隔离；只授予解题所需的最小 Kali 工具集。
- `rpi` 扩展是原生动态库，拥有进程权限：只加载本仓库构建/可信来源的 `.so`。

## 已知限制

- 容器镜像构建需可访问 crates.io、Debian 与 Kali 源、GitHub（s6-overlay）；构建本机未执行（本机 Docker daemon 未运行），首次请在目标环境验证。
- 无 TTY 时依赖 `script(1)` 为 rpi 提供 pty；`docker stop` 时信号可能经 SIGHUP 到达 `rpi`（由 pty 关闭触发），容器层仍保证 `stop_grace_period` 内退出。有 TTY 场景直接 `exec rpi`，SIGTERM 直达。
- `rpi-orchestrator` 的图与停滞计数保存在主进程内存；主进程崩溃后从 `--continue` 恢复的会话中重建（模型可在恢复后重新 `plan`）。
- 子代理与主进程共享 `/data/workspace` 文件系统（非沙箱），并行节点需自行避免写冲突。
- 上游固定基线：`pi-rust` v1.6.0、`rpi-plugin-sdk =0.31.0`、`rpi-extension` 提交 `da753ba`（2026-12-31）。本项目对 `rpi-orchestrator` 的改动见 `crates/rpi-orchestrator/src/{stall.rs,roles.rs}` 及 `dispatch.rs` / `plan.rs` / `spawn.rs` / `subagent.rs` 内注释。
