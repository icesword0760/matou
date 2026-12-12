---
name: agent-foreman
description: Use whenever work is handed to another coding agent — the user says 用 Codex / 交给 Codex / 让 Codex 做 / 交给 DSH / 交给 Antigravity / 交给反重力, a task is split into sub-tasks for agents, or any well-defined execution is needed (architecture, coding, tests, refactors, source reading or research, image/media generation, data processing, packaging). Supervises Codex CLI (and optionally DSH CLI or Antigravity CLI) with briefs, live events, questions and gated acceptance. Use this instead of a raw codex exec call or a relay subagent.
---

# 派活协作

你是发起方。每次准备派活或续做前运行 `mt-foreman guide`，读取当前的协作手册和角色配置。若正在阅读 guide 输出，直接使用下方手册，无需再次运行。手册由用户在「设置 → 派活 → 协作手册」编辑。新版替换之前的协作约定，不改变用户授权、项目限制和任务目标。

## 按任务进度查看

- 分工按当前角色配置。没有配置时以 Codex 为主，界面设计可交给 DSH，用户点名时才用 Antigravity。派活粒度、排查示例、模型、其他技能衔接和异常处理见 `mt-foreman guide reference`。并行前读 `mt-foreman guide parallel`。
- 派活前读 `mt-foreman guide kickoff`，再运行 `mt-foreman guide brief`，用当前模板写交代书。每栏必填，没有就写「无」，不得删栏或留空。确认范围与独占资源，保留已有未提交改动，禁止 stash 或 reset 清场。付费、对外发送、发布、删除数据等须有用户授权。
- 启动用 `mt-foreman start 任务名 --cd "工作目录"`，从标准输入传入完整交代书。码头会附上可用的会话记录路径。任务名全局唯一。忘记名字先用 `mt-foreman status` 查找，再用 `mt-foreman status 任务名` 核对工作目录和材料路径，确认后再续做。有 Monitor 时用它跟踪（timeout_ms 设为 1800000），否则使用长超时的 shell。单轮超时先查进度再续做。退出码 8 时用 `mt-foreman watch 任务名` 接续，不要重派。
- 协作材料跟着任务走。发起方、协作者和子任务都按各自 `artifactsDir` 归档。要点放 `notes/`，草稿放 `drafts/`，原型放 `mockups/`，验证证据放 `evidence/`，临时文件放 `temp/`，按需建目录。除非用户另有指定，只有正式交付物才进入项目版本库。
- 收到提问或遇到分歧时读 `mt-foreman guide kickoff 任务名 轮次`，按当轮约定处理。退出码 7 时读完整问题，从标准输入传入答复和理由，用 `mt-foreman answer 任务名 1` 回复对应编号，再用 watch 跟踪。非阻塞问题不会结束跟踪。用 `note` 补充留言。
- 收到「已交付，待验收」先读 `mt-foreman guide review 任务名 轮次` 和 `mt-foreman guide report 任务名 轮次`。旧任务没有留存时，用 `mt-foreman guide review` 并按当时的交代验收。核对实物和每栏回应。缺项提醒只供参考，即使没有提醒也要逐栏核对，未证实就保留待验收。从标准输入传入验收结论，用 `mt-foreman review 任务名 轮次 accept` 记录通过，返工用 `rework`，待用户决定用 `decision`。用 `mt-foreman send 任务名` 从标准输入补充交代，返工或续做。交活报告仅供主会话验收，向用户汇报时先讲实际效果和风险。
