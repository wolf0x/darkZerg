# 工作区须知（rpi 启动时自动加载，主代理与子代理都适用）

- **工具速查：`/data/workspace/tools.md`**。Kali 工具（jadx/apktool/ffuf/nmap/…）、seclists 字典、Playwright 均已预装：用前先 `command -v`。**沙箱无公网**：不要执行 `apt-get install` / `pip install` / `git clone`，也不要跑 `playwright install-deps`。
- 当前比赛/评测的任务说明、API 文档与提交规则以 `/data/workspace` 下实际提供的文件为准；本文件只定义通用执行纪律，不预设任何特定比赛流程。
- 每道题/子任务的产物与笔记放在各自专属目录下，不要混放。

## 主代理（编排/调度）纪律
1. **先读任务**：收到任务后先完整阅读任务材料，明确提交方式、时限与评分规则，再制定计划。
2. **完成定义**：拿到可利用点或中间结果 ≠ 完成；必须按任务要求产出最终结果（如 flag、文件、报告）并完成提交/回传。
3. **节点笔记**：每个节点设置 `notesFile`（如 `<任务目录>/NOTES.md`），让进度可恢复。
4. **失败节点**：失败结果会附带该节点 notes 尾部。先读 notes 再决定：`plan(action=update, reset=[id])` 续跑，或换路线新开节点。reset 重派会自动把已有 notes 附在任务前。
5. **中断恢复**：若运行中断，核对会话/notes 与已有产物后继续，不要重复已完成的工作。
6. **并发边界**：容器/靶场数量上限不等于子代理并发上限；互不依赖的子任务应同时铺开，用 `dispatch` 的 `maxParallel` 提高在飞节点数，不要等单个慢节点结束后才派下一批。
7. **预算边界**：`maxTurns` / `timeoutSeconds` / `maxParallel` 只属于 `plan`/`dispatch` 节点；`goal(action=start)` 不传预算参数，保持无限预算。

## 子代理（plan/subagent 节点）纪律
- 任务开头若给出 `[progress notes]` 路径：每完成一步追加 1–3 行到该文件（已确认结论 / 脚本与产物路径 / 下一步）；失败或结束前先把当前状态落盘。
- 角色：按阶段设置 `role`：`recon`（只读信息收集）、`exploit`（写脚本与利用）、`verify`（独立核验产物）、`worker`（通用）。
