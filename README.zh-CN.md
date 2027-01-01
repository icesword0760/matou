<p align="center">
  <img src="assets/logo.png" width="128" alt="码头 Matou logo">
</p>

<h1 align="center">码头 Matou</h1>

<p align="center">
  <strong>面向 AI 编程的多 Agent 原生桌面工作台</strong><br>
  用 Rust + GPUI + <code>libghostty-vt</code> 原生打造，在同一工作台并行管理 Claude Code、Codex、Antigravity 与 DSH：<br>
  四端原生会话界面、统一右侧抽屉与多页签旁聊、多供应商与多账号热切换、跨 Agent 项目记忆、自定义岗位派活、自定义皮肤与语音、DAG、看板与 Git Worktree。
</p>

<p align="center">
  <a href="https://github.com/icesword0760/matou/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/icesword0760/matou/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="License: GPL-3.0" src="https://img.shields.io/github/license/icesword0760/matou?color=blue"></a>
  <img alt="Stack: Rust + GPUI + libghostty-vt" src="https://img.shields.io/badge/stack-Rust%20%7C%20GPUI%20%7C%20Ghostty-000000">
  <img alt="Platforms: macOS and Windows" src="https://img.shields.io/badge/platform-macOS%20%7C%20Windows-2563eb">
  <a href="#反馈与交流"><img alt="QQ 体验反馈群: 454249629" src="https://img.shields.io/badge/QQ%E7%BE%A4-454249629-12b7f5?logo=tencentqq&logoColor=white"></a>
</p>

<p align="center">
  <a href="#四端原生会话界面右侧统一抽屉与多页签旁聊">原生会话与抽屉</a> ·
  <a href="#自定义皮肤与语音把喜欢的世界搬进工作台">自定义皮肤与语音</a> ·
  <a href="#多供应商供应多账号切换与模型热切换">多供应商与账户</a> ·
  <a href="#内置零配置多-agent-派活">内置派活</a> ·
  <a href="#跨-agent-项目共享记忆与上下文交接">记忆与交接</a> ·
  <a href="#多会话工作台与跨卡片协作">工作台与 DAG</a> ·
  <a href="#下载安装">下载安装</a> ·
  <a href="#从源码构建">从源码构建</a> ·
  <a href="#反馈与交流">QQ 交流群</a> ·
  <a href="README.md">English</a>
</p>

<br>

码头（Matou）是一款纯原生的 AI 编程桌面工作台（支持 macOS 与 Windows，零 Node.js 运行时依赖）。它把 **Claude Code、Codex、Antigravity、DSH** 以及普通终端会话，统一收进「工作空间 → 事项 → 画布 → 会话卡片」的可恢复工作现场：你可以用原生会话界面同时推进多个 Agent，在侧边抽屉随时开旁聊看 Diff，一键热切换账号与模型，按项目共享跨 Agent 记忆，把活派给自定义岗位的协作者，又随时看清每个会话在做什么、花了多少上下文、从哪里分出来。

> **项目状态**：原生版持续迭代中，最新公开安装包见 [Releases](https://github.com/icesword0760/matou/releases/latest)。
>
> **v0.3.11 本次更新**：全面升级为[四端原生会话界面](#四端原生会话界面右侧统一抽屉与多页签旁聊)（Claude Code / Codex / Antigravity / DSH 统一原生对话体验，支持代码修改审批前后 Diff 预览、紧凑横排确认卡、剪贴板直贴截图与文件附件卡、语音听写与 4 态草稿队列）、[右侧统一抽屉与多页签旁聊](#四端原生会话界面右侧统一抽屉与多页签旁聊)（旁聊 / Git 差异 / 项目文件预览与定位 / 会话详情 / 技能正文 / 历史归档与回退）、全四端权限对齐与 `☆` 设为默认（含 Antigravity 5 档与「跳过权限检查」无感重连）、空卡水波纹加载与有历史无感重连、顶栏+卡内控制重构与侧边栏状态筛选、[多供应商跨 Agent 共享与四端原生账号自动探测](#多供应商供应多账号切换与模型热切换)、[跨 Agent 项目记忆与冻结交接简报](#跨-agent-项目共享记忆与上下文交接)、与 CLI 解耦的自定义派活岗位、按活跃度排序卡片，以及 Windows 更新自动优雅退出。
>
> **演示视频**：[B 站 5 分钟演示](https://www.bilibili.com/video/BV1ZC1WzFEZC) · [YouTube 完整版](https://youtu.be/B95aYXkY6iU)
>
> **交流反馈群**：QQ 群 **454249629**（[二维码](#反馈与交流)）· [GitHub Issues](https://github.com/icesword0760/matou/issues)

<details>
<summary>扫码加入 QQ 体验反馈群（454249629）</summary>

<br>
<img src="assets/qq-group.png" width="180" alt="码头使用体验反馈群 QQ 群二维码">

</details>

![码头 Matou 原生多 Agent 工作台演示](assets/shots/workspace-demo.gif)

> 上图演示原生工作台的一段完整工作流：Claude Code、Codex、Antigravity 三张卡片并行推进（左上角带各自 Agent 标识），后台任务亮起未读角标后经分级通知中心一键直达现场，再切到 DAG 会话图看清分支关系，最后在工作空间看板拖动事项状态。文中截图与动图均在隔离演示环境录制。

---

## 为什么是纯原生（Rust + GPUI + libghostty-vt）

码头已全面从旧版 Electron 架构迁移至纯原生桌面栈：

- **GPU 加速原生渲染**：基于 Rust + GPUI 构建界面，结合 `libghostty-vt` 处理终端状态，多张高吞吐终端卡片同时刷屏依然流畅跟手。
- **开箱即用，零 Node.js 依赖**：终端运行时、`mt` 跨会话控制面、Agent Hook 与内置派活全部编译进原生 `matou-native-runtime`，新机器装好即可使用。
- **跨平台体验一致**：面向 macOS（Apple Silicon / Intel）与 Windows（x64 / ARM64）原生构建，分别适配原生标题栏、Windows 亚克力（Acrylic）侧栏、恢复水波纹与安装更新自动退出、输入法（含搜狗拼音等中文 IME）、系统通知与文件拖放，并提供启动流体 Logo 动画。

---

## 四端原生会话界面、右侧统一抽屉与多页签旁聊

四大主流编程智能体（**Claude Code、Codex、Antigravity、DSH**）现已全面接入协议级原生适配器，在统一的 **GPUI 原生会话界面** 中运行（普通 Shell 保持零开销的 `libghostty-vt` 直通终端，同时保留一键切回原生 CLI 终端的能力）：

- **零进程新建启动台**：新建会话卡片在选定前不占后台进程，直接点选或按数字键 `1–4` 即可启动 Codex、Claude Code、Antigravity 或 DSH，点 `☆` 可设默认主力。
- **富文本对话流、行内 Diff 审批与紧凑确认卡**：历史回合自动混合摘要折叠并收口单排尾栏操作；`Edit / MultiEdit / Write / Patch` 审批卡直接展示**改前/改后 Diff 与内容预览**并支持全键盘确认；所有输入框上方二次确认（权限升级、计划任务、暂停目标、MCP 提示词、插件重载）统一为**紧凑横排确认卡**，支持 `← / →` 键盘切换与高危红盾警示。
- **现代输入框体验**：支持系统剪贴板直贴截图与文件（`Cmd/Ctrl + V` 自动生成精致附件瓦片）、行内 **计划 / 目标** 模式胶囊、语音听写、4 态草稿队列与 `@` / `/` / `$` 快速检索。
- **全四端权限对齐与 `☆` 设为默认**：每张卡片左下角统一提供盾牌权限菜单，覆盖 Claude Code、Codex、DSH 与 **Antigravity 全部 5 档**（默认审批 / 自动接受编辑 / 计划模式 / 自动审批原地秒切，外加红标「跳过权限检查」`--dangerously-skip-permissions` 无感重连），任意档位均可点亮 `☆` 设为新卡片默认。
- **右侧贴边统一抽屉与多页签旁聊**：无需多开会话卡，直接在当前卡片右侧滑出抽屉，统一承载 6 种工作面板：
  - **多页签旁聊（Aside）**：同一抽屉里并行开多个旁聊标签随时插问、不污染主会话上下文，卡片右上角亮灯提示旁聊状态与新回复；
  - **Git 差异**、**项目文件浏览与预览**（支持一键在访达 / 资源管理器中打开所在路径）、**会话详情**（MCP / Hooks / 工具 / 待办）、**技能正文预览**，以及 **历史归档与行内回退**。
- **空卡动态水波纹 & 有历史无感重连**：空白会话卡冷启动或等待连接时，消息区铺满自适应皮肤的动态**水波纹**且底部草稿框照常可用；已有对话切权限或切账号重连时，原地保留聊天记录不闪白卡，仅右下角轻显 `• 连接中…`，接通后直接切换生效。

---

## 自定义皮肤与语音：把喜欢的世界搬进工作台

除了官方浅色 / 深色 / 跟随系统外观，码头原生内置了一套**全链路自定义皮肤引擎**，并且打通了**自定义提示语音**——写代码不用再面对千篇一律的黑白终端。

![码头 6 套现成主题皮肤全图鉴：二号机、梵高星月夜、塞尔达时之笛、夏目友人帐、漩涡鸣人、银魂](assets/shots/custom-skins-gallery.png)

> 上图 6 套皮肤均由码头内置的离线海报引擎真实渲染输出，自动脱敏并附带分区色卡与终端 ANSI 16 色板。
>
> **现成皮肤免费自取**：装好 0.3.3 后，系统会默认帮你往「我的皮肤库」预导入一套 **「梵高星空 · 星月夜」**（归类为普通自定义皮肤，点一下就能换，不喜欢随时可删）；上面展示的全部 **6 套 `.matouskin` 皮肤包（二号机、星月夜、塞尔达时之笛、夏目友人帐、漩涡鸣人、银魂）与配套语音示例**都放在 **QQ 群（454249629）群文件**里，进群直接领，也欢迎分享你自己让 AI 搓的新皮肤。

![在外观设置与顶栏快捷浮层实时切换皮肤、复制 AI 造肤提示词并预览晒图海报](assets/shots/custom-skin-demo.gif)

- **换肤 + 自定义语音，干完活让明日香喊你「八嘎」**：比如套一套二号机皮肤，再把「设置 → 通知」里的完成提醒换成明日香语音（`あんたバカぁ？`）——后台几个 Agent 跑完测试或者卡住等你确认时，屏幕一亮、音响直接喊你一句「你是笨蛋吗？」，写代码也能多点乐子。
- **全界面与终端一体换肤**：支持跨明暗分区撞色、多段线性渐变、透明人物/场景立绘与底边平滑淡出、多色矢量铭牌、45° 切角通知抽屉内框；外壳、终端 16 色/光标/选区、设置页、DAG 图与各类浮层整体同步生效，顶栏点一下随时切回官方外观。
- **把创意直接交给本机 AI 做成 `.matouskin`**：在「设置 → 外观与皮肤」或顶栏快捷换肤浮层一键复制开场提示词，把你喜欢的作品、配色或参考图直接交给 Claude Code / Codex / Antigravity，它按内置规范（`SKIN_SPEC.md`）打包输出 `.matouskin` 到你选定的文件夹（默认桌面），拖进码头即可体检应用。
- **单一 `.matouskin` 格式 + 安全热重载 + 一键晒图海报**：导入自动体检对比度与安全性，支持行内重命名、导出分享、`mt skin check` 校验与热重载（坏包自动保留上一帧完好界面并可一键复制报错给 AI 修复）；内置离线海报引擎可一键导出 16:9 / 3:4 脱敏晒图海报，不含任何真实项目名和路径。

---

## 多供应商供应、多账号切换与模型热切换

实际日常开发中，很少只靠一个账号、一家厂商或一个固定模型跑到底。码头把「账号额度」和「模型供应」统一收进应用内置的路由与配置体系，不再反复手动改环境变量或重开终端。

### 1. 多供应商跨 Agent 共享、按档位分配与零重启热切换

![多供应商配置、按档位分配模型与热切换生效](assets/shots/provider-routing-demo.gif)

打开 **设置 → Agent**，把手上可用的模型资源一次性配好并在 **Claude Code、Antigravity、Codex、DSH** 之间共享：

- **统一供应商池 & 跨 Agent 共享**：把**官方订阅**与 **DeepSeek / 智谱 GLM / Kimi / MiniMax / 自定义兼容端点** 统一收进通道库并跨四端复用，为各 Agent 或 `Opus / Sonnet / Haiku / Fable` 档位独立指定目标模型与具体推理强度，支持实时拉取模型列表。
- **零重启热切换与持久化**：无论是官方订阅切模型/推理档位，还是切到第三方通道，**下一条消息直接生效、无需重启运行中的会话**，并带草稿保护；冷恢复、权限重启或 Fork 后依然保持所选模型。
- **安全切换与状态反馈**：密钥校验失败或请求超时时保留已填表单方便重试，编辑时不改地址无需重填密钥。

API Key 仅保存在本机配置中，只发往你配置的目标服务。部分供应商预设参考自 [cc-switch](https://github.com/farion1231/cc-switch)（MIT）。

### 2. 四端原生多账号自动探测与行内无感切换

![在底栏无缝切换 Claude 订阅账户并刷新用量](assets/shots/account-switch-demo.gif)

工作号与个人号并行，或者某个订阅的额度见底时，直接在 **设置 → Agent**（以及顶栏快捷账户入口）一站式切换：

- **四端原生账号自动探测 + 共享订阅下拉管理**：自动探测并内联管理 **Claude Code**、**Codex（ChatGPT 官方）**、**Antigravity（Google 官方订阅，实时显示 4 组额度条）** 和 **DSH** 本机账号，同时支持给已接入的共享订阅供应商添加多个同类型账号并在行内下拉切换。
- **干净登录不串号 & 实时额度**：添加账户走独立浏览器授权不串号；实时展示 5 小时与每周剩余额度及刷新时间，网络波动时保留上次有效数值。
- **无感平滑切换**：一键切换当前账号，空闲原生会话自动在后台无感重连并保留完整聊天记录与草稿，普通 Shell 不受影响。

Claude 账户凭据保存与用量查询能力由 [claude-swap](https://github.com/realiti4/claude-swap)（MIT）驱动，与本机 `cswap` 命令共享同一份存储。

---

## 内置零配置多 Agent 派活

![在设置中统一配置多 Agent 派活生态位并在底栏监控运行中的子任务](assets/shots/dispatch-foreman-demo.gif)

不同 Agent 各有所长——比如用 Claude Code 做总控规划和验收，把编码、调研或大批量改动派给 Codex，前端界面和视觉落地派给 DSH，或者点名让 Antigravity 接手复杂任务。

码头直接把派活能力原生内置进运行时（`mt-foreman`），无需额外安装外部脚本或 Node.js：

- **设置 → 派活 → 岗位与职责**。支持**与具体 CLI 解耦的自定义派活岗位**——按团队职责自由增删岗位（如主力开发、界面设计、独立审核等），每个岗位独立绑定 **Codex / DSH / Antigravity / Claude Code**、默认模型、推理档位、调度方式（默认兜底主力 / 按职责自动派 / 仅点名时派）与职责准则，修改后即时对新派活生效。
- **项目内任务留档与取舍前置透出**。派活交代书与交活材料按任务沉淀在项目目录内（保留旧任务续做能力），支持派活时核对用户原话与讨论分歧，交活时前置透出关键取舍记录。
- **切换 DSH 派活账户**。在 DSH 配好提供商后，点「刷新本机模型」，在 DSH 的默认模型框搜索提供商或型号。选中对应分组下的模型并保存，新派活就会使用该提供商。已有官方型号继续使用官方 API，切换 DSH 对话模型不会改变派活设置。
- **设置 → 派活 → 协作手册**。分别编辑或恢复「基本原则」「开工与沟通」「交活与验收」。每轮共享基本原则，开工和验收时按需读取当轮保存的约定。保存后所有项目共用，进行中的任务从下一轮起使用。
- **设置 → 派活 → 工作模板**。交代书页可展开查看码头自动附加的内容，包括可用的原始会话记录路径和已有验收反馈。主会话派活前读交代书模板，协作者交活时读本轮的报告模板。两份均要求逐栏回应，没有就写「无」。可分别编辑、查看默认原文和恢复默认。已发出的交代书不改写，交活报告模板以每轮开始时的版本为准。个人修改不影响外部独立技能。首次派活和交活时，程序会按模板标题提示疑似漏填或留空的栏目。自由文本和证据由主会话逐项核对。
- **设置 → 派活 → 查阅 → 派活参考**。只读查阅任务拆分、排查、验收、并行隔离与合并，以及命令和异常处理。内容来自内置派活技能。
- **设置 → 派活 → 查阅 → 运行约定**。用已保存的基本原则和等待时间预览首次开工、续做时附加的说明，按执行者和转派条件查看额外条款。默认折起手册，展开可核对发送原文。「编辑基本原则」可跳回编辑页。示例使用占位路径和反馈，不读取真实聊天记录。
- **交活与验收**。协作者交活后先标为待验收。主会话检查实物，能补验就直接验。用 `mt-foreman review` 记录通过、返工或待用户决策，续做时自动带上反馈。记录结论不调用模型。
- **支持跨执行者二次转包**：可选开启「允许执行者按职责跨协作者转派子任务」（例如主控派给 Codex 后，Codex 遇到前端 UI 部分自动转派给 DSH），且不设人为的并发子任务数量上限。
- **全流程可观测、可交互**：派出的每个子任务都会作为独立卡片出现在底栏 **Agents** 浮层中，写明执行者、任务名、模型与推理档位；支持实时日志、阻塞提问/回答、断点续跑与任务完成通知。

> 如果你也想在码头之外的普通终端里使用同类派活工作流，可以了解独立的开源技能 [agent-foreman](https://github.com/icesword0760/agent-foreman)。

---

## 跨 Agent 项目共享记忆与上下文交接

![跨 Agent 项目记忆与上下文交接工作流](assets/shots/context-optimizer-demo.gif)

复杂项目往往跨越多轮会话、涉及多个不同 Agent。码头把项目知识沉淀与上下文接力直接做成原生能力，无需额外配置外部 MCP Server：

- **按项目共享跨 Agent 记忆（设置 → 记忆）**：维护项目级共享记忆，**Claude Code、Codex、Antigravity、DSH** 互通共用，支持新会话开场自动带入与对话中按需查阅，让每个协作者天然对齐同一套项目约定与决策背景。
- **冻结简报一键上下文交接**：当会话上下文圆环逼近上限，或想中途换另一个 Agent 接棒时，从卡片直接打开重设计后的**交接弹窗**，生成完整不截断的冻结交接简报并按需选择携带内容——既可同 Agent 开平级分支续聊，也可直接交接给其他 Agent 卡片无缝推进。
- **卡内上下文圆环 & 右侧详情抽屉**：每张卡片输入框内嵌紧凑上下文用量圆环，需要时一键滑出右侧抽屉查看 MCP、Hooks、工具调用与待办进度，界面更干净不挤占底部空间。

---

## 多会话工作台与跨卡片协作

### 1. 四级结构与多 Agent 同台并行

码头用 **工作空间 Workspace → 事项 Task → 画布 Canvas → 会话卡片 Session** 组织所有 AI 编程现场，同一画布内可自由混排 **Claude Code、Codex、Antigravity、DSH** 与普通 Shell：

![三张不同 Agent 会话卡片并行工作与统一底栏 HUD](assets/shots/workspace-demo.png)

![拖拽调整单张会话卡片宽度并保持卡片固定排序](assets/shots/card-width-drag-demo.gif)

- **一眼识别 Agent、自由拖宽与可选活跃度排序**：每张卡片标题左侧带官方 Agent 品牌图标，支持**拖拽单张卡片边缘自定义宽度**，并可选开启**按活跃度排序**（点击卡片时稳稳锚定在指针下方不乱跳，卡片收进左侧屏外时带飞入与呼吸堆叠提示）。
- **精简侧边栏与状态筛选**：事项列表支持实时状态红点与可收起的搜索/筛选条（`全部 / 进行中 / 待处理`），平时不占空间、找事一眼直达。
- **灵活布局**：画布支持多页签、水平/垂直分屏；任意会话卡片可脱出为独立窗口并随时归还原画布，主窗与独立窗共享同一底层运行时会话。

### 2. 用自然语言跨卡片读屏、发指令和编排结构

当结论或报错在另一张卡片里时，不必来回切窗复制粘贴，直接对当前 Agent 说：

> “看看右边那张卡片的测试跑到哪了，给我结论。”
>
> “读取父会话最近的输出，对比方案 A 和方案 B 的风险。”
>
> “根据这三个方案创建三个子卡片，分别验证性能、兼容性和回滚路径。”

码头为所有托管会话内置了 `mt` 控制面，Agent 可以直接识别自身位置、列出关联卡片、读取实时屏幕或历史输出、发送输入，甚至创建/Fork/聚焦/切换工作空间与卡片。

<details>
<summary>内置 mt 控制命令一览</summary>

支持 `mt identify`、`mt list`、`mt read`、`mt history`、`mt commands`、`mt send`、`mt key`、`mt create`、`mt fork`、`mt remove`、`mt close`、`mt focus`、`mt switch` 以及 `mt-foreman`。目标支持 `self`、`left`、`right`、`parent`、`child:N`、`sibling:N` 或指定会话 ID。

</details>

### 3. DAG 会话关系图 + Fork & Git Worktree

按 `Option + Tab`（Windows 下对应快捷键）呼出独立 DAG 会话图，把“谁从谁分出来、每条路线跑到哪了”摊平在一张图里：

![原生 GPUI DAG 会话关系图](assets/shots/session-dag-demo.png)

- **区分关系类型**：实线表示 **Fork**（继承父会话对话上下文）；虚线表示普通关联（建立任务关系但不继承对话）。
- **搭配 Git Worktree 并行试错**：从稳定会话 Fork 出方案 A、方案 B 并绑定各自 Worktree，代码目录与 Git 分支完全隔离，验证后再合并或清理。
- **搜索、缩放与一键回现场**：按标题、目录、分支或输出搜索，点击任意节点即刻聚焦对应会话卡片；已停止节点仍保留在图中方便追溯决策链。

### 4. 清爽顶栏 + 卡内控制、四层通知与系统级通知

![全 Agent 统一控制、分级通知中心与未读角标](assets/shots/agent-hud-notifications-demo.png)

- **去掉拥挤底栏，顶栏与卡内各司其职**：网络出口状态、通知中心、右侧抽屉与终端开关、换肤与快捷键统一收进**顶栏**；每张卡片自己的输入框内聚展示 **盾牌权限切换、上下文圆环、模型与推理档位、交接入口**——无论是 **Claude Code、Codex、Antigravity 还是 DSH**，位置与手感完全一致。
- **四层逐级通知，只在需要你时打断**：后台 Agent 完成任务、等待确认、请求帮助或报错时，未读与状态信号沿 **会话卡片 → 画布页签 → 事项 → 工作空间** 四层逐级上浮，无论你正停在哪个项目都能顺着角标一眼找到源头；当前正盯着的卡片保持安静，不乱刷打扰。通知中心汇总事件摘要、来源路径与声音开关，点一下即刻跳回对应卡片。
![在设置中开启始终发送系统通知、选择自定义提示语音并测试通知](assets/shots/notification-settings-demo.gif)

- **系统级原生通知与自定义语音**：无论码头在前台还是最小化在后台，重要事件都会稳定推送到 **macOS 通知中心 / Windows 原生 Toast 通知**（自动过滤空闲与认证噪音）；在「设置 → 通知」里可导入本地自定义提示音（MP3 / WAV / M4A 等，比如把明日香语音设成提示音）、检查 macOS 通知样式并一键点击「发送测试通知」，点击系统弹窗直接把窗口拉到前台并精准落到源会话卡片。
- **网络出口检测**：底栏实时展示当前网络出口状态与地区判断，异常时第一时间提醒。

### 5. 工作空间任务看板

![原生工作空间四列任务看板](assets/shots/workspace-board-demo.png)

把当前工作空间下的事项按 **就绪、运行中、阻塞、完成** 四列呈现，卡片精简展示标题与会话数量，拖拽即可流转状态。

### 6. 会话自动恢复、内容搜索与一键直接载入历史会话

![原生卡片内无缝 Markdown 渲染历史对话](assets/shots/history-seam-demo.png)

- **会话自动恢复**：持久化保存工作空间、事项、页签、分屏、工作目录、Git Worktree、分段终端日志与每个 Agent 的会话身份。无论是主动重启、关闭重开还是异常退出，再次打开后自动恢复整个工作现场，不必手动逐个找回会话。
- **会话内容搜索**：在终端卡片内按 `Cmd + F`（Windows 为 `Ctrl + F`）即可对当前会话的实时输出与长历史做关键词搜索和高亮跳转；在 DAG 会话图与历史会话列表中同样支持按标题、目录、分支或对话内容检索，几秒钟定位具体结论出自哪张卡片。
- **一键直接载入历史会话**：不必手动查会话 ID 或敲 `--resume` 命令——按项目目录浏览本机既有的 Claude Code / Codex / Antigravity / DSH 历史对话（支持虚拟化长列表秒开与重命名标题全链路同步），点一下即可直接载入进卡片接着聊；卡片内还支持直接上滑查看完整 **Markdown 渲染** 的历史对话，与实时终端无缝衔接。
- **外部文件拖放**：从 Finder 或 Windows 资源管理器直接把文件拖进卡片，自动插入转义路径并聚焦终端，顺手即可把文件喂给 Agent。

---

## 下载安装

1. 前往 [Releases](https://github.com/icesword0760/matou/releases/latest) 下载对应平台的最新安装包（macOS Apple Silicon 为 `Matou-<版本>-mac-arm64.dmg`，Windows x64 为 `Matou-<版本>-win-x64.exe`）。
2. macOS 打开 DMG 将「码头」拖入「应用程序」（如首次启动被系统安全提示拦截，可在「系统设置 → 隐私与安全性」中点击「仍要打开」）；Windows 运行安装向导（如遇 SmartScreen 提示，点「更多信息 → 仍要运行」即可）。
3. 按需提前在本机安装并登录你要使用的 Agent CLI（如 Claude Code、Codex、Antigravity、DSH）。后续有新版本时应用内会提示更新。

---

## 从源码构建

需要稳定版 Rust 与 Cargo、Python 3.12+、Zig `0.17.0`、Git 与 `curl`；macOS 需安装 Xcode Command Line Tools，Windows 需安装 Visual Studio C++ 构建工具与 Windows SDK。打包和校验脚本使用 Node.js 22.16+ 与 pnpm 10.17.1（零 npm 依赖），测试或构建 Python 账户组件需要 `uv`。

先准备固定版本的 GPUI 与 `libghostty-vt`，再拉取锁定依赖并编译（以下以 Apple Silicon 为例）：

```bash
python3 apps/native/scripts/prepare-gpui.py
python3 apps/native/terminal/scripts/build-libs.py --target aarch64-apple-darwin
cargo fetch --manifest-path apps/native/Cargo.toml --locked
pnpm build:native
```

Intel Mac 使用 `--target x86_64-apple-darwin`；Windows 使用 `python`，按工具链选择 `x86_64-pc-windows-msvc` 或 `aarch64-pc-windows-msvc`。更多平台构建与本地运行细节见 [原生工作区说明](apps/native/README.md)。

### 常用命令

| 命令 | 用途 |
| --- | --- |
| `pnpm test` | 在 macOS 上运行命名门禁、工具单测、Python 账户单测与 Rust 全量测试 |
| `pnpm test:native` | 在 macOS 或 Windows 上运行 Rust 工作区测试（先编调试版 runtime） |
| `pnpm accounts:build` | 构建本地 Claude 账户管理 sidecar |
| `pnpm router:build` | 构建本地补丁版模型路由 sidecar |
| `pnpm package:mac` | 打包带签名的 macOS DMG 与 ZIP |
| `pnpm package:win --model-router <目录>` | 构建 Windows x64 / ARM64 安装包或便携 ZIP |
| `pnpm install:mac --source <绝对路径.app> [--no-backup]` | 退出码头后更新本机 `/Applications/码头.app`。加 `--no-backup` 跳过旧版 ZIP，替换失败时无法自动恢复旧版 |

发版签名与更新源配置详见 [发版手册](docs/release/cloud-updates.md)。

---

## 项目结构与架构

```text
apps/native/
├── desktop/               GPUI 原生界面与终端渲染
├── runtime/               会话宿主、跨平台 PTY、多 Agent 集成、上下文优化与 mt / mt-foreman
├── core/                  领域模型、SQLite 元数据与分段日志
├── terminal/              libghostty-vt Rust 绑定与构建补丁
└── packaging/             双端图标、签名权限与 Finder 快捷操作

tooling/claude-accounts/   Python Claude 账户 sidecar
tooling/model-router/      Go 模型路由构建与校验脚本
tooling/packaging/         macOS 与 Windows 原生打包器
docs/                      产品规格、架构与发版指南
```

- **数据留存本地**：工作区元数据存在本机 SQLite，终端输出存在分段日志，账户凭据和供应商 API Key 仅保存在本机。码头自身只发必要请求（更新检查、账户用量刷新、手动点「获取模型」以及出口检测），对话流量始终由对应 Agent CLI 直接发往你指定的服务商。
- **历史归档**：旧版 Electron 源码完整保存在 Git 标签 `archive/electron-0.2-final`。

---

## 常见问题

**支持哪些平台？**
源码支持 macOS（Apple Silicon / Intel）与 Windows（x64 / ARM64）。公开预编译安装包以 [Releases](https://github.com/icesword0760/matou/releases/latest) 页面为准。

**和其他 AI 终端 / 会话管理工具有什么区别？**
多数工具只是给终端加个侧边栏或 Worktree 列表。码头把**四端原生会话界面与多页签旁聊抽屉 + 多供应商/多账号热切换 + 自定义岗位内置派活 + 跨 Agent 项目记忆与交接 + 卡片/DAG/看板三视图 + `mt` 跨会话操控**整合在一个纯原生应用里，让多个智能体真正按任务结构协作。

**支持中文和英文界面吗？**
支持。默认跟随系统语言自动切换中文或英文，也可以在菜单 / 设置中手动指定。详见 [#4](https://github.com/icesword0760/matou/issues/4)。

---

## 反馈与交流

- 遇到问题或有功能建议，欢迎提 [Issue](https://github.com/icesword0760/matou/issues)。
- 反馈恢复、分支、通知或多窗口问题时，请附上复现步骤、系统版本和可公开的演示数据。
- 中文用户也可以加入 QQ 体验反馈群 **454249629**，或扫码加入：

<img src="assets/qq-group.png" width="200" alt="码头使用体验反馈群 QQ 群二维码">

## 开源协议

基于 [GNU General Public License v3.0](LICENSE) 开源。你可以自由使用、修改和分发；衍生作品需以相同协议开源。

---

如果码头帮你在同时驾驭多个 AI 编程智能体时省下了一点精力，欢迎点个 ⭐。
