# SDD：基于 pi-rust 的单进程 CTF 解题编排系统

**版本**：1.0  
**状态**：待评审  
**目标环境**：Linux 容器（s6-overlay 作为 PID 1）  
**核心依赖**：`rpi` 主进程、`rpi-orchestrator` 扩展、`rpi-goal` 扩展、原生 `subagent` 工具


## 1. 背景与问题陈述

CTF 自动解题场景中，单 agent 循环存在三类结构性失败：模型在长程任务中偏离目标、子任务失败被误记为成功、进程空转但操作系统层面“健康”。双独立 `rpi` 进程方案（A 执行 + B 监控）在故障域隔离上有优势，但引入了跨进程日志通道、信令 schema、两套配置漂移等胶水成本，且 B 的 LLM 诊断质量本身需要校准。

本方案采用**单进程 orchestrator + 原生 subagent 派生 + DAG 编排**：模型决定任务图结构，代码负责拓扑排序、就绪判定、并发起子进程、逐节点验收。外部仅用 `s6-overlay` 做进程级存活守护，不参与解题逻辑。


## 2. 架构决策

### 2.1 核心决策记录

| 决策 | 选择 | 理由 |
|---|---|---|
| 进程模型 | 单 `rpi` 主进程 + 子代理进程树 | 原生 `subagent` 零胶水；双进程方案的监控收益不足以抵消跨进程通信成本 |
| 监控实现 | 编排层确定性守卫（代码） | 空转检测不依赖 LLM 诊断质量；规则可测试、可限流 |
| 任务表示 | DAG（树形分解 + 依赖边） | 共享前置只执行一次；失败沿边精确传播而非整棵子树重试 |
| 进程守护 | `s6-overlay` longrun | 主进程崩溃自动拉起；容器生命周期与主服务绑定 |
| 预算控制 | 双层：编排层 `rpi-goal` + 子代理级 `RPI_MAX_TURNS_PER_RUN` | 防止模型 runaway 和单节点资源耗尽 |


## 3. 系统架构

### 3.1 静态布局

```text
┌─────────────────────────────────────────────────────────────────┐
│ 容器（s6-overlay PID 1）                                         │
│                                                                 │
│  ┌───────────────────────────────────────────────────────────┐  │
│  │  rpi 主进程（orchestrator / “工头”）                        │  │
│  │                                                           │  │
│  │  加载扩展：                                                │  │
│  │  ├── rpi-orchestrator                                     │  │
│  │  │   ├── tool: plan        （建图/改图）                   │  │
│  │  │   ├── tool: dispatch    （推进一波）                   │  │
│  │  │   └── tool: subagent    （单次委派，可选）              │  │
│  │  ├── rpi-goal                                             │  │
│  │  │   ├── tool: goal        （目标 + 预算）                 │  │
│  │  │   └── TurnEnd hook      （轮数计数）                    │  │
│  │  └── subagent 原生工具（enableSubagent: true）             │  │
│  │                                                           │  │
│  │  确定性守卫（代码，非 LLM）：                               │  │
│  │  ├── 环检测                                                │  │
│  │  ├── 无进展检测（ready set 为空且存在 pending 节点）        │  │
│  │  ├── 递归守卫（子进程 --exclude-tools）                    │  │
│  │  └── 逐节点验收（expectFile / verify）                     │  │
│  └───────────────────────────────────────────────────────────┘  │
│         │ dispatch 按 ready set 派生                             │
│         ▼                                                       │
│  ┌──────────┐ ┌──────────┐ ┌──────────┐ ┌──────────┐           │
│  │ child #1 │ │ child #2 │ │ child #3 │ │ child #4 │           │
│  │ 独立会话  │ │ 独立会话  │ │ 独立会话  │ │ 独立会话  │           │
│  │ 工具白名单│ │ 工具白名单│ │ 工具白名单│ │ 工具白名单│           │
│  │ 无编排工具│ │ 无编排工具│ │ 无编排工具│ │ 无编排工具│           │
│  └──────────┘ └──────────┘ └──────────┘ └──────────┘           │
│         │ stdout / exit code 回流到 dispatch                     │
│         ▼                                                       │
│  orchestrator context → 模型改图 → 下一波 dispatch               │
└─────────────────────────────────────────────────────────────────┘
```

### 3.2 角色分工

遵循 `rpi-orchestrator` 的核心原则：**模型决定图长什么样，代码决定怎么跑**。

| 组件 | 职责 | 关键约束 |
|---|---|---|
| `rpi` 宿主 | 运行 agent 循环、加载扩展、提供内置工具 | 提供硬轮数上限 `RPI_MAX_TURNS_PER_RUN` |
| `rpi-orchestrator` | 调度器：`plan` 建图，`dispatch` 推波，`subagent` 单次委派 | `done` 状态只由 `dispatch` 写入，模型不能手动标记 |
| `rpi-goal` | 目标与预算：轮数 + 墙钟双预算 | 超限自动暂停并注入通知 |
| 子代理进程 | 执行单个 DAG 节点 | `--exclude-tools subagent,plan,dispatch`，无递归能力 |


## 4. 功能规格

### 4.1 DAG 编排（`rpi-orchestrator`）

**`plan` 工具**：模型调用，定义或修改任务图。节点包含 `id`、`task`、`deps`（依赖节点 ID 列表）、可选 `expectFile`（产物文件路径）、可选 `verify`（验证命令）。代码验证：ID 唯一、依赖存在、无环。

**`dispatch` 工具**：模型调用，推进一波。行为：
1. 计算 ready set：`status=pending && deps 全部 done`
2. 在 `maxParallel` 上限内并行起子进程
3. 收集结果，逐节点验收
4. 标记 `done` / `failed`
5. 返回本波总结（新增 done 数、失败数、阻塞数）

**逐节点验收**（堵住假成功）：
- 若节点声明 `expectFile`：子进程退出后检查文件是否存在
- 若节点声明 `verify`：执行验证命令，检查 `exit 0`
- 不满足 → 标记 `failed`，而非 `done`

**失败传播**：`failed` 节点的下游依赖传递性跳过（`blocked`），不阻塞独立分支。

### 4.2 预算控制（`rpi-goal`）

**编排层预算**：
- `maxTurns`：agent 完成轮数上限
- `maxMinutes`：墙钟截止时间
- 任一耗尽 → 自动暂停，注入短通知到上下文

**子代理级预算**：
- 环境变量 `RPI_MAX_TURNS_PER_RUN=<node.maxTurns>` 传给子进程
- 宿主 `wait_timeout` / `tokio timeout` 到点 kill

**双层独立**：编排层预算耗尽时，正在运行的子代理已被宿主超时机制终止；子代理预算耗尽不影响编排层继续调度其他节点。

### 4.3 确定性守卫

| 守卫 | 触发条件 | 动作 |
|---|---|---|
| 环检测 | `plan` 时检测到依赖环 | 拒绝该图，返回错误 |
| 无进展检测 | `dispatch` 后 ready set 为空且存在 pending 节点 | 报告“no progress”，不空转 |
| 递归守卫 | 子进程启动参数含 `--exclude-tools subagent,plan,dispatch` | 子代理无法派生孙代理 |
| 停滞检测（增强） | 连续 N 波 dispatch 无新增 `done` 节点 | 暂停，注入通知，等待人工或自动降级 |

### 4.4 会话持久化与恢复

- 主会话：JSONL 文件，`pi --continue` 或 `--session <path>` 续跑
- 子代理会话：默认 `--no-session`（不在父项目目录产生会话文件）
- 崩溃恢复：`s6-overlay` 拉起新 `rpi` 进程后，使用 `--continue` 恢复最近会话。正在运行的 DAG 节点状态从会话记录中重建；若恢复不完整，`dispatch` 的无进展检测会捕获并报告


## 5. 容器部署规格

### 5.1 s6-overlay 服务定义

**目录结构**：
```text
/etc/s6-overlay/s6-rc.d/
├── rpi-orchestrator/
│   ├── type          # "longrun"
│   ├── run           # 启动脚本
│   └── dependencies.d/
│       └── base      # 依赖 base bundle，避免竞态
└── user-bundles.d/
    └── user/
        └── contents.d/
            └── rpi-orchestrator   # 空文件，加入 user bundle
```

**`run` 脚本**：
```bash
#!/command/execlineb -P
/usr/local/bin/rpi \
  --continue \
  --session-dir /data/sessions \
  -c /data/workspace
```

**关键配置**：
- `type` 内容为 `longrun`：s6 监督该进程，退出即重启
- 依赖 `base`：确保 s6 基础服务就绪后再启动，避免竞态
- 容器停止行为：`docker stop` 时 s6 先发 TERM 给 `rpi`，等待宽限期后 KILL

### 5.2 环境变量

| 变量 | 值 | 用途 |
|---|---|---|
| `RPI_ORCHESTRATOR_GUIDE` | `1` | 在 system prompt 注入编排引导（多步任务用 plan/dispatch） |
| `RPI_MAX_TURNS_PER_RUN` | 按节点覆盖 | 子代理轮数硬上限 |
| `PI_CODING_AGENT_DIR` | `/data/pi` | 扩展和 agent 定义目录 |
| `PI_CODING_AGENT_SESSION_DIR` | `/data/sessions` | 会话持久化目录 |

### 5.3 扩展加载

`~/.pi/agent/settings.json`（或 `/data/pi/agent/settings.json`）：
```json
{
  "tools": {
    "enableSubagent": true
  }
}
```

扩展目录 `/data/pi/agent/extensions/` 下放置：
- `rpi-orchestrator`（cdylib）
- `rpi-goal`（cdylib）

### 5.4 子代理定义（CTF 专用）

`/data/pi/agent/agents/` 下按解题阶段定义：

| Agent 名称 | 工具白名单 | 用途 |
|---|---|---|
| `recon` | `read, bash, grep, find, ls` | 侦察、信息收集 |
| `exploit` | `read, bash, edit, write, grep, find, ls` | 利用开发 |
| `verify` | `read, bash, grep, find, ls` | 验证 flag / 产物 |

每个定义 Markdown 文件声明 `tools:` 列表，不包含 `subagent`。


## 6. 稳定性、自愈性、鲁棒性规格

### 6.1 稳定性

| 风险 | 缓解措施 | 验证方式 |
|---|---|---|
| 子代理撞轮数上限但 `exit 0` 被记为 `done` | `expectFile` / `verify` 逐节点验收 | 构造子代理不产出文件但退出 0 的用例，确认标记 `failed` |
| 编排层自身无限改图 | `rpi-goal` 轮数 + 墙钟双预算 | 设置 `maxTurns=5`，确认超限后暂停 |
| DAG 依赖环 | `plan` 时环检测 | 提交含环的图，确认拒绝 |

### 6.2 自愈性

| 故障 | 自愈机制 | 恢复粒度 |
|---|---|---|
| `rpi` 主进程崩溃 | s6 `longrun` 自动重启 + `--continue` 恢复会话 | 会话级；DAG 节点状态从会话重建 |
| 子代理进程挂死 | 宿主 `wait_timeout` kill | 节点级；`dispatch` 标记 `failed`，下游 `blocked` |
| 空转（ready set 空但 pending 存在） | 无进展检测报告 | 编排层收到错误，模型可改图或终止 |
| 连续多波无进展 | 停滞检测（增强）暂停并注入通知 | 等待人工或自动降级 |

### 6.3 鲁棒性

| 场景 | 行为 |
|---|---|
| 子代理试图递归派生 | `--exclude-tools subagent,plan,dispatch` 阻止 |
| 子代理工具白名单越权 | 原生 `subagent` 只授予声明的 allowlist，默认排除 `subagent` |
| 工作区不受信任 | 项目级 agent 定义需 workspace trust 才生效 |
| 取消运行 | 宿主 kill 子进程整棵进程树 |


## 7. 安全规格

### 7.1 工具隔离

- 每个子代理只获得声明的工具白名单，不继承父代理的完整工具集
- 子代理默认排除 `subagent`，防止意外递归委派
- 编排工具（`plan`、`dispatch`）仅主 agent 可用，子代理不可见

### 7.2 工作区信任

- 项目级 `.pi/agents/*.md` 和 `.pi/settings.json` 需要 workspace trust 才生效
- 不受信任的工作区保留全局和内置 agent 定义，项目定义被忽略

### 7.3 容器层

- `s6-overlay` 不提供沙箱隔离。若 CTF 解题需执行不可信二进制或网络操作，容器层面应加：非特权用户、只读根文件系统（除 `/data` 和 `/tmp`）、网络命名空间隔离
- `rpi` 主进程不挂载 `docker.sock`；如需操作外部容器，通过令牌鉴权的代理完成


## 8. 验收标准

| ID | 标准 | 验证方法 |
|---|---|---|
| AC-1 | DAG 依赖门控：链 a→b→c 三波各起 1 个子进程，顺序正确 | e2e 测试，检查各节点产物文件内容 |
| AC-2 | 逐节点验收：子代理不产出 `expectFile` 但 `exit 0`，标记 `failed` | 构造用例，检查节点状态 |
| AC-3 | 无进展检测：ready set 空且 pending 存在时报告错误，不空转 | 构造全 `blocked` 图，确认 `dispatch` 返回 no progress |
| AC-4 | 递归守卫：子代理尝试调用 `subagent` 失败 | 检查子进程工具列表不含 `subagent` |
| AC-5 | 预算耗尽：`maxTurns` 超限后 `rpi-goal` 暂停并注入通知 | 设置 `maxTurns=2`，运行 3 轮，检查暂停状态 |
| AC-6 | 进程崩溃恢复：kill `rpi` 主进程，s6 拉起后 `--continue` 恢复会话 | 检查新进程启动参数含 `--continue` |
| AC-7 | 容器停止：`docker stop` 后 `rpi` 收到 TERM 并优雅退出 | 检查退出码和日志 |


## 9. 实施阶段

### 阶段一：最小可用（MVP）

- 启用 `subagent` + `rpi-orchestrator`（`plan` / `dispatch`）
- 配置 `rpi-goal` 轮数 + 墙钟预算
- 部署 s6-overlay longrun 服务
- DAG 仅用树形结构（单父依赖）
- 验收 AC-1、AC-2、AC-4

### 阶段二：空转加固

- 增加编排层级停滞检测（连续 N 波无新 `done`）
- 配置 CTF 专用 agent 定义（`recon` / `exploit` / `verify`）
- 验收 AC-3、AC-5

### 阶段三：DAG 增强（按需）

- 放宽单父约束为 DAG 边，支持共享前置
- 若 `rpi-orchestrator` 的动态图能力（`dispatch` 返回运行句柄）就绪，接入以支持波间改图
- 验收 AC-6、AC-7


## 10. 已知限制与风险

| 限制 | 影响 | 缓解 |
|---|---|---|
| 主进程崩溃时编排层与子代理一起失效 | 监控层短暂缺失 | s6 重启 + 会话恢复；停滞检测在恢复后捕获异常 |
| DAG 节点状态恢复依赖会话记录完整性 | 极端情况下部分节点状态丢失 | `dispatch` 无进展检测报告异常；人工介入 |
| `rpi-orchestrator` 动态图（阶段二）未实现 | 波间无法改图，只能等本波结束 | 当前用“一波一同步”模式，模型在每波后改图 |
| `s6-overlay` 不是安全沙箱 | CTF 工具可能逃逸 | 容器层加固（非特权、只读根、网络隔离） |


**结论**：本方案以单 `rpi` 进程为核心，用 `rpi-orchestrator` 的 DAG 编排替代双进程架构中的 LLM 监督者，用编排层确定性守卫实现空转检测，用 `s6-overlay` 做进程级兜底。在稳定性、自愈性、鲁棒性、快捷性、方便性、安全性六个维度上均有明确机制覆盖，且比双进程方案少一层跨进程胶水代码、少一个需要校准的诊断器。唯一需要接受的代价是主进程崩溃时监控层短暂失效，用会话恢复和自动重启补偿。