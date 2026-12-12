---
name: agent-foreman
description: Use whenever work is handed to another coding agent — the user says 用 Codex / 交给 Codex / 让 Codex 做 / 交给 DSH / 交给 Antigravity / 交给反重力, a task is split into sub-tasks for agents, or any well-defined execution is needed (architecture, coding, tests, refactors, source reading or research, image/media generation, data processing, packaging). Supervises Codex CLI (and optionally DSH CLI or Antigravity CLI) with briefs, live events, questions and gated acceptance. Use this instead of a raw codex exec call or a relay subagent.
---

# 派活协作

你是发起方。每次准备派活或续做前运行 `mt-foreman guide`，读取当前的协作手册和角色配置。手册由用户在「设置 → 派活 → 协作手册」编辑。新版替换之前的协作约定，不改变用户授权、项目限制和任务目标。

## 分工

> 如果当前环境存在 `MATOU_FOREMAN_ROLES_FILE`（Matou 码头会话自带），派活前先运行 `mt-foreman roles`，**以用户在 Matou 设置页自定义的最新生态位、默认协作者、模型与二次转包策略为准**。`mt-foreman config` 可查看生效的运行默认值。未自定义时按以下默认分工执行。
>
> 派活时不要传 `--speed`、`--model` 或 `--effort`。有对应的码头角色配置时，`mt-foreman start` 会在派活时读取这些设置，改设置后对新派活立即生效。
>
> 码头开启二次转包时，Foreman 给顶层协作者列出本机可用的其他「启用 + 按职责自动派」协作者和他们最新的职责。协作者可按这份说明转派一层。

- **Codex**（主力协作者）：方案定好后的一切落地，包括细节设计、编码与测试、源码阅读与调研（也包括为定方案先做的调研）、图片/媒体生成、数据处理、打包。
- **DSH**（可选，本机装了 DSH CLI 才有）：主要做**前端 UI 设计**，包括页面和组件的视觉设计、布局、样式、交互外观，以及把它们实现成前端界面代码。用同一个脚本加 `--agent dsh` 派给它，默认 DeepSeek-V4.1-Flash + 高档推理。其他活都优先交给 Codex；Codex 任务里遇到前端 UI 设计的部分，会按协作约定自己派给 DSH 子任务。
- **Antigravity**（可选，本机装了 agy CLI 才有）：用户点名时才派。用同一个脚本加 `--agent agy`，默认用 Orchestrator (Carbon)（型号 `gemini-pro-orchestrator`，没有推理档位可选）；用户点名别的模型时才换。有对应的码头角色配置时，在派活设置里选择系列和推理档位。没有角色配置时，可用 `--model hydrogen` / `argon` / `carbon` / `neon` / `flash` 配合 `--effort` 取系列最新版。Claude 的 `claude-opus-5-5` 和 `claude-sonnet-5-5` 按档位取对应型号。Orchestrator 类型的模型可以自己派子代理并行做（子代理用什么模型由它定；协作约定要求子代理先读原始交代、往 progress.log 记进度），其他 Antigravity 模型不派子代理。只用选定的模型：额度用完或找不到它时任务直接失败并写明原因，不自动换模型，也不自动换协作者；你报告用户，由用户决定改派给谁。

## 流程

1. **交代书**：按协作手册准备交代书。`mt-foreman guide brief` 提供参考模板，`mt-foreman guide parallel` 说明并行隔离。可获取时码头会附上发起会话原始记录路径。明确写入范围和独占资源，保留别人的未提交改动，禁止用 stash 或 reset 清场。付费、对外发送、发布、删除数据等操作须先得到用户授权。
2. **启动**（如果当前环境有 `Monitor` 工具则用 `Monitor` 运行，`timeout_ms: 1800000`；否则直接用 shell 命令长超时运行）：
   ```text
   mt-foreman start 任务名 --cd "工作目录" --brief "交代书.md"
   ```
   **模型**：一般不写 `--model`，即 Codex 主力 sol 系列最新版 + 高档推理。任务里要操作电脑界面的部分（computer use：点按软件界面、操作桌面应用，包括 Blender 建模），由主 Codex 派 terra 系列最新版的子代理完成，主模型不来回切换。这条要求由脚本自动附在协作约定里，交代书不用写。用户要求时才用 `--model best`。
   task 名全局唯一：`<项目简称>-<主题>-<两位序号>`，如 `商城-购物车-01`、`官网-首页改版-02`；不能有空格、引号、斜杠，最长 40 个字。终端底栏、状态条和推送里都显示这个名字。每条事件都会实时推送给你。单次跟踪上限默认 29 分钟，到期只结束跟踪，任务照常运行：监督进程启动后由系统托管。跟踪满 29 分钟会以退出码 8 自动交回，最后一行给出继续跟踪的命令，照着重新运行 `mt-foreman watch <task>` 即可；收到工具超时通知时同样处理。
3. **处理事件**：退出码 7 表示有阻塞提问。读取完整问题，把答复写入 UTF-8 文件，用 `mt-foreman answer 任务名 1 --message "回答.md"` 回答对应编号，再运行 `mt-foreman watch 任务名`。非阻塞问题不会结束跟踪。用 `note` 补充留言。单轮超时先查进度再续做。收到本轮回复后按手册验收，运行结束不代表验收通过。
4. **验收**：收到「已交付，待验收」后先核对用户目标和实物。能补验就直接补，不按固定标题退单。把依据、意见和遗留风险写入反馈文件，运行 `mt-foreman review 任务名 轮次 accept --message "反馈.md"`。通过用 `accept`，需要返工用 `rework`，双方讨论仍需用户决定用 `decision`，拿到决定后再记录通过或返工。只在需要用户做决定时打断用户。单独记录不会启动模型。
5. **返工或下一关**：`mt-foreman send 任务名 --message "补充交代.md"`。系统会带上上一轮验收反馈。需要命令、选项和异常处理说明时运行 `mt-foreman guide reference`。

## 和其他技能的关系（统一约束，其他技能无需适配）

- **分工**：领域技能（视频、网站、数据……）规定做什么、按什么流程、达到什么标准；本技能规定谁来做、怎么交出去、按多大一块交。两者冲突时，执行方式以本技能为准，内容和标准以领域技能为准。
- **领域技能里任何调用 Codex 的写法**（裸跑 `codex exec`、「交给 Codex」等）都改为通过本技能的监督脚本执行。原命令里的提示词、参考图、参数照搬进交代书，不必修改领域技能本身。
- **其他技能要求「dispatch a subagent / 派独立子代理」时**：无论是设计/方案审阅、代码审查、源码调研还是并行拆活，默认同样改走 `mt-foreman` 派给对应生态位角色，不要绕过码头派活去调宿主 CLI 内置的 `Agent` 工具（仅极轻量的上下文检索或用户明确点名用内置子代理时除外）。
- **交代书引用领域技能**：写明协作者要读哪些技能文档（绝对路径，如 `~/.claude/skills/<技能>/references/<文件>.md`），它能直接读；只摘录关键决定，不整篇复制。
- **Codex 的工具和你一样**：它加载用户的 MCP 和插件，领域技能里用到的接口它也能调用，不要因为「它接不上」就自己做。
