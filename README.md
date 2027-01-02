# Zerg — 基于 rpi 的单进程 CTF 解题编排系统

按 `zergsdd.md`（SDD v1.0）搭建的工程实现：**单 `rpi` 主进程 + DAG 编排 + 原生子进程子代理 + s6-overlay 守护**，运行在 Kali Linux 容器中。

```
┌──────────────────────── Kali Linux 容器（s6-overlay = PID 1）─────────────────────────┐
│  /etc/s6-overlay/s6-rc.d/rpi-orchestrator  (longrun, 依赖 base)                          │
│  /etc/s6-overlay/s6-rc.d/zerg-watchdog     (longrun：无 rpi + 网络恢复 + goal active → 续跑) │
│        │                                                                               │
│        ▼                                                                               │
│  rpi 主进程（RPI_CODING_AGENT_DIR=/data/pi/agent）                                       │
│   ├── rpi-orchestrator  (librpi_orchestrator.so)                                       │
│   │     ├── plan       建图 / 改图（ID 唯一、依赖存在、无环）                            │
│   │     ├── dispatch   推进一波 ready set，逐节点验收，失败传播，停滞检测                │
│   │     └── subagent   单次委派                                                        │
│   ├── rpi-goal          (librpi_goal.so)  目标 + 轮数/墙钟/token 预算，超限暂停          │
│   └── 角色定义 /data/pi/agent/agents/{recon,exploit,verify,worker}.md  tools 白名单 + 提示词 │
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
│       ├── etc/s6-overlay/s6-rc.d/{rpi-orchestrator,zerg-watchdog,user}/
│       ├── usr/local/bin/zerg-watchdog      # 网络/进程恢复看门狗
│       ├── usr/local/bin/zerg-bootstrap     # 按环境变量生成 models.json（镜像内不存密钥）
│       └── data/pi/agent/{settings.json, models.json.example, agents/*.md}
│       └── data/workspace/{BOOT.md, AGENTS.md, tools.md}
│   ├── profiles/                     # 可选比赛 profile（按需覆盖工作区，不参与默认启动）
│   │   └── tsecbench/{BOOT.md, AGENTS.md, tsec_task.md}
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

### 3. 运行（本地）

```bash
# 1) 准备模型配置（二选一）
#    a. 用环境变量：export ANTHROPIC_API_KEY=... / OPENAI_API_KEY=...
#    b. 网关：export MODEL_API_KEY=...（可选 MODEL_BASE_URL / MODEL_ID）
#       启动时 zerg-bootstrap 会按环境变量生成 /data/pi/agent/models.json
# 2) 起容器
docker compose -f deploy/docker-compose.yml up -d
docker compose -f deploy/docker-compose.yml logs -f
```

s6 作为 PID 1 拉起 `rpi-orchestrator` 服务（longrun）；`rpi` 崩溃会被自动拉起并 `--continue` 恢复最近会话。首次无会话时**自动**以 `--console` 发送通用引导 `/data/workspace/BOOT.md` 作为首条用户消息（`ZERG_AUTOSTART=0` 可关闭）；镜像默认不绑定任何特定比赛，任务材料由 `/data/workspace` 提供。

### 4. 上传到 TSecBench 托管平台

平台要求：`.tar` / `.tar.gz` / `.tgz` **最大 3GB**；镜像启动后应自动开始解题；沙箱不能访问公网，模型 API 必须走平台网关（域名后加 `.tsecbench.gw`、协议改 `http`）。

```bash
docker build -f deploy/Dockerfile -t zerg-kali:latest .
docker save zerg-kali:latest | gzip -1 > agent.tar.gz   # 约 1.2GB（未压缩 tar 约 2.85GB，均 < 3GB）
```

平台“环境变量”里只需填**模型**相关变量（`BENCHMARK_TOKEN`、`BENCHMARK_BASE_URL` 由平台自动注入，不要填）：

| 变量 | 说明 |
|---|---|
| `MODEL_API_KEY` | 模型网关密钥（也可用 `RPI_GATEWAY_API_KEY`）；不打进镜像 |
| `MODEL_BASE_URL` | 可选，默认 `http://api.deepseek.com.tsecbench.gw/v1`（原地址 `https://api.deepseek.com/v1` 按网关规则改写） |
| `MODEL_ID` | 可选，默认 `deepseek-flash`；必须是平台白名单内的模型 |

**启动顺序（通用）**：`ENTRYPOINT ["/init"]`（s6 PID 1）→ `rpi-orchestrator/run` → `zerg-bootstrap` 按环境变量生成 `/data/pi/agent/models.json`（权限 600）→ 若设了 `ZERG_PROFILE`，把 `/data/profiles/<name>` 覆盖进 `/data/workspace` → 无历史会话时把 `ZERG_BOOT_PROMPT` / `ZERG_BOOT_PROMPT_FILE` / `/data/workspace/BOOT.md` 作为首条用户消息交给 `rpi --console --session-id zerg` → 模型读取工作区任务材料并开启 goal。

跑 TSecBench 时在平台环境变量中设 `ZERG_PROFILE=tsecbench`，即可把 `/data/profiles/tsecbench/` 整棵目录（`BOOT.md`、`AGENTS.md`、`tsec_task.md`、辅助脚本与 `playbooks/` 等子目录）覆盖进工作区（该 profile 的启动提示已禁止在 `goal(action=start)` 上传预算参数）；跑其他比赛时不需要 profile，直接挂载任务文件到 `/data/workspace` 或用 `ZERG_BOOT_PROMPT_FILE` 指定启动提示。容器内无预置任何密钥；TSecBench 的 `tsec_task.md` 从环境变量读 `BENCHMARK_TOKEN` / `BENCHMARK_BASE_URL`。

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
  环境变量 `RPI_MAX_TURNS_PER_RUN=<node.maxTurns>`（1..64，默认 8），墙钟超时（10..3600s，默认 300），取消/超时 kill 整个进程组。
- **轻量并发优势**：rpi 以 Rust 实现，单个子进程常驻内存很小，`maxParallel` 上限 16（默认 4）的宿主机内存开销可控；实际并发上限主要来自目标隔离、外部资源槽位与模型网关吞吐，而非本机内存。默认引导语取 6–8 个槽位（`maxParallel` 6–8，上限不超过 CPU 核数），并提示：共享可变状态的资源一次只给 1 个写者、只读/离线任务填满其余槽位、CPU 重工具同时不超过约 2 个；超过约每核 1 个节点只会增加争抢。任务需要更大并发时由模型显式传 `maxParallel` 或由 profile 覆盖引导语，代码不做硬限制。
- **轮询式派发（`waitSecs`）**：`dispatch(waitSecs=N)`（0..600）最多阻塞 N 秒后返回「已结束节点 + 仍在跑节点」的部分结果；子节点在后台继续跑，结束即验收写图、槽位立刻交给下一个排队节点（并发上限由 `maxParallel` 控制，信号量实现，无 chunk 屏障）。下一次 `dispatch`（带或不带 `waitSecs`；不带则等整波结束）继续收取剩余结果；**主代理可在两次轮询之间调用其他工具**（关闭已通关资源、读状态、准备下一题）。取消该工具调用会同时取消在飞子进程；会话切换、注册销毁也会取消在飞波次。不传 `waitSecs` 时保持同步整波语义。
- **进度笔记与续跑**：节点可声明 `notesFile`（省略时默认 `.rpi/orchestrator-notes/<id>.md`）。dispatch 把该路径写进子代理任务（要求每步追加 1–3 行）；文件已有内容时自动取尾部（≤3000 字节）前置为 `[resume notes]` 续跑上下文；节点失败时把笔记尾部（≤1800 字节）附在失败结果里回传主控。`reset` 同一节点后重派即自动续跑。
- **结果文件回传与轮数预算**：子代理任务末尾附带 `[result file] <路径>` 指令，写明该节点的 `maxTurns` 预算、约 80% 时停止探索并落盘、结束（成功/阻塞/将耗尽轮数）前必须覆盖写结果文件；`dispatch` 自动读取其尾部（≤1800 字节）并附到节点结果，stdout 为空占位（`[child exited successfully without a final text report]`）时直接替换为结果文件内容。文件名默认 `RESULT.md`，可用 `RPI_ORCHESTRATOR_RESULT_FILE` 改写（仅接受纯文件名，含路径分隔符回退默认）。重试/续跑时已有结果文件尾部（≤1200 字节）以 `[resume result]` 前置到任务，避免重复已被证伪的路径。
- **已否决候选前置**：从节点 notes 目录向上最多两级查找 `rejected.jsonl`（可用 `RPI_ORCHESTRATOR_REJECTED_FILE` 改纯文件名），存在则把尾部（≤800 字节）以 `[rejected candidates]` 前置到节点任务，同题兄弟节点与续跑都不会重复提交已被判错的候选。
- **运行数据采集（tsecbench profile）**：`bench_snapshot.py` 每 60 秒把平台 `correct_flag_count`/容器状态追加到 `/data/workspace/.bench/snapshots.jsonl`（由 BOOT 指示后台启动）；赛后用仓库 `scripts/bench_report.py <容器数据目录>` 生成吞吐、效率、并发、长工具占比与判定表。
- **逐节点验收**：子进程退出码 0 之后，若声明 `expectFile` 则检查文件存在；若声明 `verify` 则执行命令并要求 exit 0；不满足标记 `failed`。`failed` 的下游传递性 `skipped`。
- **无进展检测**：ready set 为空但仍有 `pending` 节点 → 返回 `no progress` 错误，不空转。
- **停滞检测（本项目新增，SDD §4.3 / 阶段二）**：连续 `RPI_ORCHESTRATOR_STALL_WAVES` 波（镜像/deploy 默认 2，crate 内置默认 3，`0` 关闭）没有新增 `done` 节点 → 注入 `STALLED` 通知；后续 `dispatch` 返回错误，直到：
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

CTF 角色见 `deploy/rootfs/data/pi/agent/agents/`：`recon`（read, bash）、`exploit`（read, bash, edit, write）、`verify`（read, bash）、`worker`（read, bash, edit, write，默认通用角色）。

### zerg-controller（多 session 池化仲裁器）

`s1`/`s2`/`s3` 三个独立 `rpi` 会话共享唯一确定性仲裁器（`/usr/local/bin/zerg-controller`，监听 `127.0.0.1:18777`），客户端为 `/usr/local/bin/zerg-ctl`。题源队列 `.zerg/queue.jsonl` 每行一个任务：`{"id","title","online","flags","notes_dir","target","brief"}`（`target`/`brief` 可选，由 `claim` 原样透传给主代理读题）。

**两阶段租约**：`claim` 只发租约与题目材料（`awaiting_begin=true`、`slot_budget=0`、`goal_title`、`goal_notes_template`）；主代理读题后用 `zerg-ctl begin <session> <task> <lease> '<premise>' '<hypothesis>'` 提交题目前提与首个具体假设，通过后才释放 `slot_budget` 并返回最终 `goal_title`/`goal_notes`（含 `done_when`、`required_flags`、`notes_dir`）用于 `goal(action=start)`。同一租约重复提交同一假设幂等；与 `task_ledger.hypotheses` 重复的假设（大小写不敏感）返回 `duplicate_hypothesis`；`begin` 同时把假设写入 ledger 并把该 goal 的 frontier 标签改为假设。`complete` 不因缺少 `begin` 被拒绝（避免平台已判对却丢分），事件里记录 `begun` 与 `hypothesis`。`status` 增加 `awaiting_begin` 计数，`goal_begin` 事件与 `lease_claim`/`goal_begin`/`fruit_attach` 同写 `events.jsonl`。

### zerg-watchdog（网络/进程恢复看门狗）

s6 longrun 服务（`/usr/local/bin/zerg-watchdog`，默认每 60s 巡检）。当**没有 rpi 主进程** + **健康检查通过**（`ZERG_WATCHDOG_HEALTH_URL` 设置了才检查；本地 compose 设为 `GET http://10.0.100.58` 返回 `"status":"ok"`，托管沙箱默认不检查）+ 最新会话最后一个 `goal-state` 的 `active.status == "active"` 时：把唤醒消息写入 `$RPI_WORKSPACE/.rpi/.resume-prompt`，再 `s6-svc -r/-u` 拉起 `rpi-orchestrator`；run 脚本会把该文件作为 `--continue` 会话的首条用户消息传给 rpi。两次重启至少间隔 `ZERG_WATCHDOG_COOLDOWN`（默认 300s）。`ZERG_WATCHDOG_ONCE=1` 可只跑一次巡检（手工验证），`ZERG_WATCHDOG_ENABLE=0` 关闭动作。
此外 run 脚本在 `--continue` 启动时若发现 goal 仍为 `active`/`waiting` 且没有唤醒消息，会注入一条“继续执行”提示（120s 节流，`ZERG_AUTO_RESUME=0` 关闭），避免 s6 自动重启后无人发消息而空等。

### 模型通道熔断（`zerg-model-gate`）

`run` 脚本与 watchdog 共用 `/usr/local/bin/zerg-model-gate`：

- `status <session_dir>`：扫描最新会话的 `operation_finished`，输出 `<连续传输失败数> <最后结束时间ms>`（按 `ZERG_MODEL_GATE_PATTERN` 匹配 `transport error` / `error sending request` / DNS / 连接拒绝等）。
- `probe`：从 `models.json`（或 `MODEL_BASE_URL`）取地址，GET `<baseUrl>/models`；任何 HTTP 应答都算可达，网络错误返回非 0。

连续失败达到 `ZERG_MODEL_GATE_FAILS`（默认 3）时：watchdog 不再重启/写唤醒消息；`run` 脚本按 `120s` 起指数退避（上限 `ZERG_MODEL_GATE_MAX`，默认 600s）从最后一次失败时间起等待，随后循环 `probe`，网关可达才注入一条「上次因模型通道连续 N 次传输失败中断，请先核对进度再继续」的恢复提示；恢复期间若 goal 已不再 active 则退出等待。`ZERG_MODEL_GATE=0` 关闭熔断，回退为旧的固定 120s 节流。探测超时 `ZERG_MODEL_GATE_TIMEOUT`（默认 5s）。

### rpi-goal

原样固定自上游：`goal` / `goal_complete` / `goal_blocked` / `goal_wait` 工具、`/goal` 命令与 AgentSettled 续跑；`maxTurns`、`maxMinutes`（`/goal time`）、tokens 预算耗尽后暂停并注入通知。编排层预算与子代理级 `RPI_MAX_TURNS_PER_RUN` 相互独立。

### 只读观测埋点（opt-in）

默认关闭：未设置 `RPI_ORCHESTRATOR_TRACE=1` 时，`dispatch` 子代理命令与生产完全一致（仍带 `--no-session`），不创建也不读写任何额外文件，对调度、提示词和前缀缓存零影响。

显式开启后，每个子代理获得独立的 `--session-dir <trace_dir>/sessions` 与唯一 `--session-id`，旁路只读 tail 其 rpi JSONL 会话，并按 ~500ms 采样 `notesFile` 元数据与新增字节，向 `<trace_dir>/orchestrator-trace.jsonl` 追加单行 JSON 事件：

- `node_start` / `node_end`：节点 ID、`max_turns`、`timeout_secs`、耗时、成败原因分类、工具调用与笔记统计汇总；
- `tool_call`：由 `tool_started` 与 `tool_result` 按 `toolCallId` 配对，含 `tool_name`、`start_ms`、`end_ms`、`duration_ms`、`ok`、`arg_keys`（仅参数键名）；
- `assistant_turn`：轮次时间戳与回复字节长度；
- `notes_write`：`ts_ms`、`bytes_delta`、`lines_delta`、`gap_ms`（距上次笔记写入的间隔）、总行数；
- `node_verified`：节点验收结果与失败分类。

只记录工具名、参数键名、长度、时间戳、计数与结果码，**不记录**任务原文、参数值、笔记内容、模型输出或密钥，避免 flag/token 进入埋点文件。用途是用真机数据校准心跳阈值、工具失败归因和节点深挖止损，而非直接改变调度策略。

## 环境变量与配置

| 变量 | 镜像默认 | 说明 |
|---|---|---|
| `RPI_CODING_AGENT_DIR` | `/data/pi/agent` | agent 目录：`extensions/`、`settings.json`、`models.json`、`agents/` |
| `RPI_CODING_AGENT_SESSION_DIR` | `/data/sessions` | 会话持久化目录（卷） |
| `RPI_ORCHESTRATOR_AGENTS_DIR` | `/data/pi/agent/agents` | 角色定义目录 |
| `RPI_ORCHESTRATOR_GUIDE` | `1` | 向 system prompt 注入 plan/dispatch 编排引导 |
| `RPI_ORCHESTRATOR_STALL_WAVES` | `2` | 连续无新增 done 的波数阈值（镜像/deploy 默认，crate 默认 3），`0` 关闭 |
| `RPI_ORCHESTRATOR_RESULT_FILE` | `RESULT.md` | 节点结果文件名（写在 `notesFile` 同目录；仅纯文件名，非法值回退默认） |
| `RPI_ORCHESTRATOR_TRACE` | `0` | `1`/`true`/`on` 开启只读观测埋点（默认关闭，零行为变化） |
| `RPI_ORCHESTRATOR_TRACE_DIR` | `${RPI_WORKSPACE}/.rpi/orchestrator-trace` | 埋点目录，内含 `orchestrator-trace.jsonl` 与隔离的 `sessions/` |
| `RPI_MAX_TURNS_PER_RUN` | 由 dispatch 按节点注入 | 子进程轮数硬上限 |
| `RPI_WORKSPACE` | `/data/workspace` | 服务工作目录（卷） |
| `RPI_OFFLINE` | `1` | 禁用 rpi 启动时的联网检查（更新检查/技能安装）；不影响模型请求 |
| `MODEL_API_KEY` | 无 | 模型网关密钥（或 `RPI_GATEWAY_API_KEY`）；有值时 zerg-bootstrap 生成 models.json |
| `MODEL_BASE_URL` | `http://api.deepseek.com.tsecbench.gw/v1` | 模型网关地址（平台网关规则：原域名 + `.tsecbench.gw`，`https`→`http`） |
| `MODEL_ID` | `deepseek-flash` | 模型 ID（须在平台白名单内） |
| `MODEL_PROVIDER` | `gateway` | models.json 里的 provider 名 |
| `ZERG_PROFILE` | 空 | 比赛 profile 名，如 `tsecbench`；设置后把 `/data/profiles/<name>/` 整棵目录（含子目录）覆盖进 `/data/workspace` |
| `ZERG_BOOT_PROMPT` | 空 | 首条用户消息文本（最高优先级，覆盖 BOOT.md） |
| `ZERG_BOOT_PROMPT_FILE` | `${RPI_WORKSPACE}/BOOT.md` | 首条用户消息来源文件（可被挂载任务提示覆盖） |
| `ZERG_AUTOSTART` | `1` | `0` 关闭“首次启动自动发送 BOOT.md 首条消息” |
| `ZERG_AUTO_RESUME` | `1` | `0` 关闭「--continue 且 goal 仍 active/waiting 时自动注入续跑提示」 |
| `ZERG_SESSION_ID` | `s1` | 自动启动使用的会话 ID（`s1`/`s2`/`s3`） |
| `RPI_LLM_TIMEOUT` | `180` | rpi `--timeout`（LLM API 请求超时，秒；rpi 默认 600） |
| `RPI_STREAM_IDLE_TIMEOUT` | `60` | rpi `--stream-idle-timeout`（SSE 流静默超时，秒；rpi 默认 300，0 禁用） |
| `RPI_BASH_TIMEOUT` | `60` | rpi bash 工具默认超时（秒）；模型显式传入的 `timeout` 可覆盖，但受下方硬上限约束 |
| `ZERG_BASH_HARD_LIMIT` | `90` | `/usr/local/bin/zerg-bash`（settings.json `shellPath`）的墙钟硬上限（秒），对所有主/子代理生效，禁止单条命令长时间阻塞主循环 |
| `ZERG_MODEL_GATE` | `1` | `0` 关闭模型通道熔断，回退固定节流 |
| `ZERG_MODEL_GATE_FAILS` | `3` | 连续 transport 失败达到该值即熔断（watchdog 停手，run 脚本退避+探测后恢复） |
| `ZERG_MODEL_GATE_MAX` | `600` | 熔断退避窗口上限（秒）；`ZERG_MODEL_GATE_BASE` 默认 120 起步 |
| `ZERG_MODEL_GATE_BIN` | `/usr/local/bin/zerg-model-gate` | 熔断助手路径 |
| `RPI_EXTRA_ARGS` | 空 | 追加给 `rpi` 的参数（空格分隔，如 `--model gateway/x --console`） |
| `RPI_BIN` | `/usr/local/bin/rpi` | 仅验收脚本注入哑进程用 |
| `ZERG_WATCHDOG_ENABLE` | `1` | `0` 关闭看门狗动作（仅空转） |
| `ZERG_WATCHDOG_INTERVAL` | `60` | 看门狗巡检间隔（秒，最小 5） |
| `ZERG_WATCHDOG_HEALTH_URL` | 空 | 健康检查地址；为空不检查（本地 compose 显式设为 `http://10.0.100.58`） |
| `ZERG_WATCHDOG_HEALTH_EXPECT` | `"status"... "ok"` | 健康检查响应需匹配的 ERE |
| `ZERG_WATCHDOG_COOLDOWN` | `300` | 两次自动重启的最小间隔（秒） |
| `ZERG_WATCHDOG_ONCE` | `0` | `1` 只巡检一次后退出（手工验证） |
| `ZERG_WATCHDOG_LOG` | `$RPI_WORKSPACE/zerg-watchdog.log` | 看门狗日志 |
| `ZERG_CONTROLLER_ENABLE` | `1` | `0` 禁用唯一仲裁器（s6 服务空转、不监听 `18777`），并把有效 `ZERG_SESSIONS` 收敛为 `1`，退回独立单会话模式 |
| `ZERG_SESSIONS` | `3` | 独立 rpi 主 session 数（`s1`/`s2`/`s3`），共享唯一仲裁器 |
| `ZERG_CONTROLLER_SLOTS` | `8` | 全局在飞节点槽位上限 |
| `ZERG_CONTROLLER_MAX_ONLINE` | `3` | 同时在线目标容器上限 |
| `ZERG_CONTROLLER_LEASE_TTL` | `1800` | 题级租约 TTL（秒），超时自动剪枝并释放槽位 |
| `ZERG_CONTROLLER_WIND_DOWN_SECS` | `2700` | 收尾窗口（秒）；需配合 `ZERG_RUN_DEADLINE_AT` 或 `.zerg/deadline`，`0` 关闭 |
| `ZERG_CONTROLLER_MAX_TASK_ATTEMPTS` | `2` | 单枝最大派发次数（最高 `3`）；触顶即 `exhausted`，不再重开 |
| `ZERG_CONTROLLER_BACKOFF_BASE` | `300` | 自动重开退避基数（秒），按 `2^(attempts-1)` 指数增长，受 `ZERG_CONTROLLER_BACKOFF_CAP`（`1800`）封顶 |
| `ZERG_CONTROLLER_HYPOTHESIS_BACKOFF` | `60` | `zerg-ctl scan <session> <task> '<新假设>'` 的最小冷却（秒），要求假设与历史不同 |
| `ZERG_CONTROLLER_TASK_TIME_CAP` | `2100` | 单枝累计在飞时长上限（秒），触顶即 `exhausted` |
| `ZERG_RUN_DEADLINE_AT` | 空 | 平台绝对截止（epoch 秒），用于 wind-down；不设则 `wind_down` 恒为 `false` |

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

- 容器镜像构建需可访问 crates.io、Debian 与 Kali 源、GitHub（s6-overlay）；已在本机完成多阶段构建与首启冒烟验证（解压约 2.82GB、`docker save | gzip -1` 约 1.19GB），Kali 官方源偶发 502 时 Dockerfile 会自动回退清华镜像。
- 无 TTY 时依赖 `script(1)` 为 rpi 提供 pty；`docker stop` 时信号可能经 SIGHUP 到达 `rpi`（由 pty 关闭触发），容器层仍保证 `stop_grace_period` 内退出。有 TTY 场景直接 `exec rpi`，SIGTERM 直达。
- `rpi-orchestrator` 的图与停滞计数保存在主进程内存；主进程崩溃后从 `--continue` 恢复的会话中重建（模型可在恢复后重新 `plan`）。
- 子代理与主进程共享 `/data/workspace` 文件系统（非沙箱），并行节点需自行避免写冲突。
- 上游固定基线：`pi-rust` v1.6.0、`rpi-plugin-sdk =0.31.0`、`rpi-extension` 提交 `da753ba`（2026-12-31）。本项目对 `rpi-orchestrator` 的改动见 `crates/rpi-orchestrator/src/{stall.rs,roles.rs,graph.rs,tool_schema.rs}` 及 `dispatch.rs` / `plan.rs` / `spawn.rs` / `subagent.rs` 内注释。
