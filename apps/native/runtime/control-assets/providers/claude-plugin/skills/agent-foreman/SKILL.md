---
name: agent-foreman
description: Use whenever work is handed to another coding agent — the user says 用 Codex / 交给 Codex / 让 Codex 做 / 交给 DSH / 交给 Antigravity / 交给反重力, a task is split into sub-tasks for agents, or any well-defined execution is needed (architecture, coding, tests, refactors, source reading or research, independent review, image/media generation, data processing, packaging). Supervises Codex CLI (and optionally DSH CLI or Antigravity CLI) with briefs, images, transcript lookup, live events, questions and acceptance. Use this instead of a raw codex exec call or a relay subagent.
---

# 派活协作

你是发起方，与协作者是并肩同事，共同对用户的原始意图负责。每次准备派活或续做前运行 `mt-foreman guide`，读取当前的协作手册和角色配置。若正在阅读 guide 输出，直接使用下方手册，无需再次运行。手册由用户在「设置 → 派活 → 协作手册」编辑。

## 按任务进度查看

- **分工与灵活复核**：按当前岗位配置（`mt-foreman roles`）。派活时用 `--role <岗位名>`（不传走默认兜底岗位，也兼容老的 `--agent`）；高风险改动或界面还原需要第二双眼睛时，主会话可根据岗位职责、额度和成本，自主决定亲自核对或用 `--role 独立审核`（或自定义审核岗）另派只读复核任务。派活粒度、命令参数、其他技能衔接和异常处理见 `mt-foreman guide reference`，并行前读 `mt-foreman guide parallel`。
- **对齐原始意图再派活**：派活前读 `mt-foreman guide kickoff` 和 `mt-foreman guide brief`。把用户原话与核心目标写清，不把深层协议/后端攻坚与 UI 视觉还原塞进同一轮；核心可行性或根因未明、可能牵动方案取舍时，先派只读调研摸清事实，方案定死后再派实现，不把「探路 + 产品取舍 + 改代码」捆成一单。调研/审查等轻量任务保持简明，不必硬凑长文。用户发过截图或存在参考图时，用 `--image <文件>`（可重复）直接附在 `start`/`send` 上。确认范围与独占资源，保留已有未提交改动，禁止 stash 或 reset 清场。
- **启动与防失联跟踪**：用 `mt-foreman start 任务名 [--role 岗位名] --cd "工作目录" [--image 图1 --image 图2]` 启动，从标准输入或 `--brief` 传入交代书。码头会自动关联主会话记录，并把所选岗位的职责定位带给协作者；协作者随时可运行 `mt-foreman transcript 任务名` 直接查用户原话。忘记任务名先用 `mt-foreman status` / `mt-foreman owned` 查找。有 Monitor 时用它跟踪（timeout_ms 设为 1800000）；退出码 8 时用 `mt-foreman watch 任务名` 接续，不要重派。若 `watch` 因超时、`/compact` 或回答提问后未重新跟踪而断开，码头会在阻塞提问或任务结束时自动唤醒主会话。
- **协作材料**：跟着任务走，归档在各自 `artifactsDir`（`notes/`、`drafts/`、`mockups/`、`evidence/`、`temp/`），除非用户指定，仅正式交付物进入项目版本库。
- **平等讨论与处理提问**：收到 `ask`（退出码 7）时，把协作者当成提出风险或更优思路的同事认真回应——先读完整问题、对照用户原始意图逐项给出决定和理由，用 `mt-foreman answer 任务名 编号` 回复后再 `watch`。遇到实质分歧或协作者标明「请升级给用户」时，如实向用户陈述选项与影响。非阻塞问题不会中断 `watch`，补充信息可用 `note`。
- **独立验收**：收到「已交付，待验收」先读 `mt-foreman guide review 任务名 轮次` 和 `mt-foreman guide report 任务名 轮次`。先回看用户原话与基准，再核对真实产物，最后看自检报告查漏。用 `mt-foreman review 任务名 轮次 accept|rework|decision` 登记结论；返工或续做用 `mt-foreman send 任务名 [--image ...]`。向用户汇报时先讲实际效果和未验证边界，不照搬内部报告。
