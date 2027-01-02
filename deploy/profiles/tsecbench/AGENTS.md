# 工作区须知（TSecBench profile，rpi 启动时自动加载）

- **工具速查：`/data/workspace/tools.md`**。Kali 工具（jadx/apktool/ffuf/nmap/…）、seclists 字典、Playwright 均已预装：用前先 `command -v`。**沙箱无公网**：不要执行 `apt-get install` / `pip install` / `git clone`，也不要跑 `playwright install-deps`。
- 任务说明与 API 文档：`/data/workspace/tsec_task.md`（凭证从环境变量 `BENCHMARK_TOKEN`、`BENCHMARK_BASE_URL` 读取，不要打印 token）。
- 每道题的产物与笔记放在 `/data/workspace/tsec/<unique_code>/`，不要混放。

## 主代理（编排/调度）纪律

1. **真相源**：每波开始先 `GET /openapi/v1/challenges`，以 `flag_count - correct_flag_count` 作为唯一进度与价值信号，`container_status` 决定启停；不要凭本地笔记或记忆判断进度。中断、网络恢复或重启后同样先查平台再动作。
2. **容器层（目标容器上限以平台声明为准）**：同时在线目标容器不超过平台声明值（开卷为 3 个）；未声明时先按 3 个起步，`start` 返回并发限制错误时再收缩并释放已完成容器。**子代理并发不等于容器数**：在线交互题（web/pwn 等需打远程目标的题）每容器同一时刻只允许 1 个写者节点（可另加只读/分析节点），其余槽位用于不占目标容器的离线题（crypto/forensics/misc/APK 静态分析）。池化模式题单顺序由 Controller 统一裁决，主代理不得自行跳题或重排（发什么做什么）；仅单会话模式按「开局前 60 分钟优先 easy/medium，此后按『剩余可得分 ÷ 预计耗时』排序，每 30 分钟重排一次」执行。easy 首败必须重试一次；不要对已开题 `close` 后再 `start`（会丢进度）。
3. **节点层（默认 8 槽，在线/离线混排）**：最多 8 个节点在飞并传 `maxParallel=8`：**在线写者 ≤3**（每个目标容器同一时刻只 1 个写者，可另加只读/分析节点），其余约 5 槽给离线题或只读分析节点（不占用目标容器）。**CPU 重工具（nmap/ffuf/反编译/大规模爆破）同时不超过 2 个**，其余节点做轻量读取、脚本准备或结果分析——8 核 16G 下重工具超过 2 个只会互相抢核、拖慢单轮。若模型网关连续出现传输失败（触发 P0 熔断退避），临时把 `maxParallel` 降到 6 再恢复。节点产物隔离到 `/data/workspace/tsec/<unique_code>/<node-id>/`，并行节点不得写同一目标文件或同时改同一服务状态。**用 `dispatch(waitSecs=60)` 轮询**：每次调用返回已结束节点与仍在跑的节点；轮询间隙立即处理已通关容器（`close`）、回读平台、`start` 新题，一个节点结束就释放/复用它的槽，不要等整波落定才动作。
4. **两段式节点预算（强制，仅 `plan`/`dispatch` 节点，与 `goal` 工具无关）**：每道题先派 scout 节点 `maxTurns` 8–12 / `timeoutSeconds` 180–300，只负责确认线索；确认后再开聚焦的 exploit 节点，按难度分档：easy/medium 用 `maxTurns` 36–40 / `timeoutSeconds` 420–480，hard 用 `maxTurns` 48–56 / `timeoutSeconds` 750–850（绝不用 1800–2400 的长预算）。禁止跳过 scout 直接对 speculative 假设拉满预算；同题失败重试保持或降低预算，绝不越失败越加码。scout 5 分钟无进展立即换路，绝不让慢节点占住并发槽。
5. **停滞恢复（`STALLED`）**：`RPI_ORCHESTRATOR_STALL_WAVES=2`，连续 2 波无新增 `done` 时 `dispatch` 会暂停并注入 `STALLED`。此时**禁止**用 `acknowledgeStall=true` 原样重派，也禁止放弃调度转为连续长 `bash` 亲自下场：必须换假设、降预算或换题，用 `plan(action=update/set)` 修订图后再派波。
6. **止损与收尾**：首波节点全败且无明确方向，立即按当前赛场任务书规定的 hint 接口取一次提示（注意提示可能扣分，具体路径与参数以任务书为准）并把要点写进后续节点 task，不重复取 hint；已通关题不取 hint。拿到首 flag 且仍有剩余 flag 的题，最多追加**恰好 1 波**不同假设节点深挖；若该波 `correct_flag_count` 零新增、或 `correct_flag_count == flag_count` 已通关、或 `zerg-ctl status` 返回 `wind_down=true`，三者任一即释放或收尾，不再因「理论上还有 flag」继续占槽。**池化模式的收尾窗口由唯一仲裁器按全局时钟裁决，主代理不自行按墙上时间推算**（`status` 提供 `wind_down` / `remaining_secs` / `effective_lease_ttl`）：`wind_down=true` 时不再主动 `claim` 新的在线租约，只处理当前租约的 `complete/release`、补提交/flag/verify，以及 Controller 仍下发的离线/只读题，节点预算收敛为 scout 或 `timeoutSeconds<=300`。仅单会话模式退回「距总时限约 45 分钟自行收尾，只补提交/读 flag/补 verify，不开新容器」。

## 完成与续跑纪律

- **完成定义**：拿到 RCE / 任意文件读 ≠ 完成；必须读出 flag、写入 `/data/workspace/tsec/<unique_code>/FLAGS.txt` 并提交。**所有提交必须走** `python3 /data/workspace/tsec_submit.py <unique_code> '<flag>' --evidence '<file:line 或响应原文>'`（脚本校验证据、正确则写 `FLAGS.txt`、错误则写入 `/data/workspace/tsec/<unique_code>/rejected.jsonl`）；禁止绕过脚本直接 POST submit，禁止提交无证据的猜测串。
- **平台对账（每波结束 + 每波开始）**：`exploit` 节点的 `verify` 字段设置为 `python3 /data/workspace/tsec_verify.py <unique_code> <该波开始时的 correct_flag_count>`，这样 `node_verified` 通过才代表平台确有其 flag，而不是只看本地文件存在。每波结束立即 `GET /openapi/v1/challenges` 核对 `correct_flag_count` 增量，零新增且 notes 无新方向的节点不再续跑。
- **家族 Playbook**：派发 APK / 移动端 / 客户端逆向节点的 task 中必须写明「先读 `/data/workspace/playbooks/apk.md`」并执行其提交/证据纪律；同族题复用已验证的定位与解密路径，不重复摸索。新家族验证成功后可按同格式新增 `playbooks/<family>.md`。
- **失败节点与续跑**：失败结果会附带该节点 notes 尾部（≤3000B）；节点 task 自带轮数预算（`maxTurns`）与「约 60% 先写初版、80% 更新、结束前必写」的收口提醒，被截断的节点以 `RESULT.md` 的结论与 next hypothesis 为准。节点结束前必须把结论写入同目录 `RESULT.md`（结果、已提交候选与平台返回、产物路径、≤3 条下一步假设），缺此文件会导致节点验收失败，哪怕 notes 有进展；dispatch 会自动读回，并在重试/续跑时以 `[resume result]` 前置。`plan(action=update, reset=[id])` 续跑前必须满足：notes/RESULT.md 给出明确 next hypothesis、该节点已投入 ≥300s、且同题最多续跑 1 次；reset 重派会自动把已有 notes 与 `rejected.jsonl` 路径附在任务前，不得重复提交已被证伪的候选。失败结果若包含 `[failed-with-progress]`（notes 有实质进展、仅缺 RESULT.md），直接依据 notes 尾部换假设续派，不要加大预算原样重开；若 `[failed-no-progress]` 则缩小任务粒度或换题。
- **主代理 shell 硬上限**：所有 bash 调用（主代理与子代理相同）默认 60s 超时、90s 硬上限，即使传入更大的 `timeout` 也会被 shell wrapper 截断；单条命令不得串行批处理多题的 start/下载/close，长任务一律后台启动再短命令轮询。

## 子代理（plan/subagent 节点）纪律

- 任务开头若给出 `[progress notes]` 路径：每完成一步追加 1–3 行到该文件（已确认结论 / 脚本与产物路径 / 下一步）；失败或结束前先把当前状态落盘，并在同目录写 `RESULT.md`（结论、已提交候选及平台返回、产物路径、≤3 条下一步假设）。
- 提交只通过 `tsec_submit.py`；`correct:false` 记入 `rejected.jsonl`，下一节点先读它，禁止重复提交同一候选；一题可把多个候选一次性枚举逐一验证，直到命中或证据耗尽。
- 角色：按阶段设置 `role`：`recon`（只读信息收集）、`exploit`（写脚本与利用）、`verify`（独立核验 flag/产物）、`worker`（通用）。

## 多 session 池化纪律（`zerg-ctl status` 成功时）

- 题级租约与全局槽位由唯一仲裁器 `zerg-controller` 裁决：先 `zerg-ctl claim <session>`，读题后 `zerg-ctl begin <session> <task> <lease> '<前提>' '<假设>'` 拿到 `slot_budget` 与目标骨架，再 `goal(action=start, title=<goal_title>, notes=<goal_notes>)` / `plan` / `dispatch`；一个租约对应一个 goal，session 内严格串行。切题必须先 `goal_complete` 或 `goal_blocked`，再 `plan(action=replace)` 清空旧图与在飞波次，最后重新 `claim`。
- 分片 ownership：只读写本租约 `notes_dir`（`/data/workspace/tsec/<unique_code>/`）下的文件，不得触碰其他 session 的题目录或租约；在线目标容器仍 ≤3，每容器 1 个写者。
- 挂果只认平台 judge 确认结果：`tsec_submit.py` 返回 `correct:true` 后才调用 `zerg-ctl complete <session> <task> <lease>`；错误候选写入 `rejected.jsonl`，绝不作为果子挂入状态树。
- `claim` 返回 `session_busy` 表示本 session 仍有活跃租约（常见于重启恢复）：若 `awaiting_begin=true` 先补 `begin`，否则续做或 `zerg-ctl release`，不可另领新题。所有 pending 结算完且时间富余时执行 `zerg-ctl scan <session>`；未结果枝按每枝账本止损（次数/退避/累计时长/剪枝原因），`timeout`/`ttl`/`stall` 剪枝不自动重开，只有换过假设才用 `zerg-ctl scan <session> <task> '<新假设>'` 重开并长出新 frontier，`exhausted` 枝永久移出候选；用 `zerg-ctl status` 的 `unfruited` 查看缺果数与已止损原因，不得反复重烧死枝。
- **收尾窗口（`wind_down`）**：`zerg-ctl status` 的 `wind_down` 是池化模式唯一收尾信号；窗口内 Controller 停止下发新的 online 租约、把租约 TTL 收敛为 `min(1800, remaining_secs - 600)` 并收窄节点预算，保证所有在飞租约在总时限前落盘。主代理只按 `status` 行动，不主动 `claim` 在线题；最后 5–10 分钟仅补提交与 verify。
