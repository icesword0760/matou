# Orca 桌面 Chat 如何接续 CLI

## 一页摘要

**同一句“继续”，在 Orca 里会产生三种不同结果。** 码头要保同卡、同一个服务商会话 ID，先要分清用户点了哪个入口。

1. **原终端换视图。** 在已识别的 Claude Code、Codex 分屏上，右键 Continue in chat 可把 Chat 盖在活终端上。消息仍写给原进程，历史主要读会话文件。输入 Codex 裸 `/theme` 后，Chat 先替用户逐键输入并回车，收到写入确认才露出终端，无第二次确认。它没验证主题面板真开了。带参数的 `/review 内容` 不会自动切。
2. **在新 Chat 恢复。** 四家都有接入代码。按原服务商 ID 找回历史，有条件地关闭原终端，再创建结构化会话。Antigravity、DSH 在这四家里只有这种桌面 CLI 转 Chat 的接续证据。不能据此承诺未提交的终端输入、所有进程状态都跟过去。
3. **独立 Chat 去终端。** Claude、Codex 标题栏同样写 Continue in terminal，实际新开分支，产生新 ID，两个窗口各写各的。Antigravity、DSH 没通过该按钮的分支能力检查。独立 Chat 手打 `/theme` 走普通发送，不会代点这个按钮。

**默认也分层。** 设置底值为终端，首次引导推荐 Chat，单 Agent 偏好及本次选择还能覆盖。不能推断大多数人走哪条。独立结构化 Chat 有自己的命令、模型、权限、附件和恢复机制。Codex `/compact` 有真实接口，`/permissions` 没有对应的斜杠分派，即使旁边有权限控件。菜单搜不到仍可能把原文交给模型。

**给码头的判断。** 现有切换会停旧写入者，最接近第 2 条。优先补“当前会话能处理什么、发送前怎么辨别、失败后文字还在不在、哪里看到结果”。只有要在 Chat 里给原 TUI 输命令并回到它的原屏幕，才需要保活终端。复制第 3 条会破坏同 ID，复制第 1 条的清行、自动回车和提前清草稿也有风险。

**证据范围。** 本机 Orca `962090a9`、码头 `5220f291`，只读静态追踪，未实机、未运行测试、未读个人配置或对话。Orca 是仅一条提交的浅克隆，唯一日志 #63711 为浏览器设置，不能还原两套模式引入顺序或 PR 动机。以下“会”指代码分支，在版本、主机、账户及可用性条件满足时可达。未把测试意图当现场通过。

---

### 证据索引

下文路径以 Orca `src/` 为根。为方便检索，前缀 **C/** = `renderer/src/components/native-chat/`，**T/** = `renderer/src/components/terminal-pane/`，**F/** = `renderer/src/components/tab-bar/session-actions/`，**A/** = `shared/agent-session/`，**P/** = `shared/native-chat/input/commands/`，**X/** = `main/codex/structured/`。码头 **M/** = `apps/native/`，**V/** = `apps/native/runtime/src/conversation/`。

## 1　从哪进决定谁在运行

- `shared/settings/default-global-settings.ts:161-176`、`renderer/src/components/onboarding/use-onboarding-agent-surface.ts:87-116`、`renderer/src/components/onboarding/onboarding-flow-state.ts:127-131` 区分底值、推荐、保存。新建菜单 `renderer/src/lib/agent-session/launch/routing/agent-menu-selection.ts:42-59` 先看显式选择，等待设置/主机，只有 yes 才走结构化，缺 CLI 且落终端时不可启动。相同目录 `agent-launch-routing.ts:35-75` 对显式恢复允许越过默认偏好。
- `shared/agent-launch/choices/structured-native-chat-launch-route.ts:57-121` 按 Agent 布尔覆盖全局。复用已有终端、工作区外起始目录、SSH 中继、WSL/待修项目、能力未明或拒绝均不能直接走该结构化路由。配对 runtime 要双方声明能力。内建 Claude/Codex 见 `A/lifecycle/provider-handles/agent-session-provider-handle.ts:21-34`，其余还查主机注册清单及能力。自定义参数本身不等于切换模式。菜单等待、路由回落和显式恢复不可用要分开。
- 原位切换看分屏身份，检测优先于启动记录和标题。见 `T/context-menu/TerminalContextMenu.tsx:263-274` → `T/chat/use-terminal-pane-chat-projection.ts:140-189` → `T/chat/use-terminal-pane-chat-state.ts:99-115,165-225`、`shared/native-chat/native-chat-availability.ts:25-55`、`shared/native-chat/native-chat-agent-support.ts:6-34`。已有 Chat 可退，确认退出重新选视图。遮盖是 `T/chat/TerminalPaneNativeChatPortal.tsx:72-89` 的 portal，绑定 tab、leaf、PTY，不重启。已有进程可切与“新建偏好是 Chat”彼此独立。

### 使用结果矩阵

|Agent 与入口|命令、技能来源及刷新|识别、执行、结果与失败|回退和码头成本|
|---|---|---|---|
|Claude Code 已有 CLI 原位|精选 clear/compact/init/review/help/resume，另扫技能|已知命令写 PTY，裸 resume 有切屏标记。工具和正文依赖文件，菜单反馈可能只在终端|可直接退回原屏。需保 PTY、追文件，不能把精选表当安装清单|
|Codex 已有 CLI 原位|静态 TUI 表，技能用 $，可搜磁盘|斜杠逐键，裸标记项提交后自动切。未知项仍可能写入但无普通气泡|模型另有例外。码头现有 Chat 无此活进程|
|Claude Code 新建/恢复 Chat|SDK 初始化描述和运行帧，未报时扫盘|主机命令先行，其他文本进 Claude。支持压缩指示、模型、提问。插件同名有遮挡|拒绝走 Chat 错误，手动转终端是分支。码头可利用初始化目录，仍要处理更新|
|Codex 新建/恢复 Chat|主机选项加 skills/list，旧版或未就绪保留扫描|app-server 收文本、图片、技能，另有压缩、目标、模式接口。未知命令可误发|手动转终端是分支。码头需接目录和专用动作、回执|
|Antigravity CLI → 新 Chat 或新建|主机注册 ACP，保留磁盘扫描，另读 Gemini 根，动态命令|agy acp，按方言处理提问、权限、模型。支持裸压缩，参数拒绝|无原位覆盖和上述反向分支按钮。码头已有动态命令事件，需送到界面|
|DSH CLI → 新 Chat 或新建|主机注册 ACP，保留 DSH 和共享根扫描，/name 文本展开|dsh --profile acp，恢复与历史导入分离。当前主机未开压缩能力，即使手打也可被拦|无上述两种切屏。码头另有 query 通路，不能拿普通 prompt 代替验证|

对应 `P/native-chat-slash-commands.ts:30-94,166-202`、`P/native-chat-agent-profiles.ts:47-59,75-80,156-161`、`main/acp/launch/acp-launch-registry.ts:196-212`、`shared/agent-launch/catalog/acp-chat-command-display.ts:10-11`。ACP 是 Agent 与客户端交换请求和事件的协议，两家都有专用启动和方言，不能归为没支持的通用终端。

### 恢复和反向跳转

- 标题和右键条件不同。标题依据当前非 Chat 分屏，右键在不能原位切换时才给恢复项。`T/titles/TerminalPaneHeaderOverlay.tsx:307`、`T/chat/use-terminal-pane-chat-projection.ts:161-201` → `F/tab-session-history-switch.ts:86-125` 检查最近对话、主机、可启动性，旧主机可能需升级。四家映射见 `A/view/structured-agent-cli-conversation-adoption.ts:8-16,34-55`。来源按主机、工作区、pane、providerSessionId 复核，agy 额外等身份稳定，见 `F/cli-chat-resume-source.ts:43-131`。
- `F/cli-chat-resume-run.ts:57-129,144-210,226-305` 防重复、监听源变化，准备阶段 30 秒；带 providerSessionId 做 resumeFrom。先出现临时标签不等于已启动。需要关闭时等确认退出才放行创建，关闭临时标签可取消，失败撤临时页或报告失败。已退出保留 shell，不相关前台工作走询问，同类进程可能直接进入关闭流程，另查其他写入者。旧主机不能关时走独立分支，不能保证所有版本都先杀进程。见 `A/view/cli-chat-resume-close-verdict.ts:1-25`、`F/cli-chat-resume-close-admission.ts:101-194`。没有普遍迁移未提交终端行的证据。
- Codex 有 `X/threads/codex-structured-thread-open.ts:149` 的 thread/resume，Claude 启动区分恢复记录 `main/claude/structured/startup/claude-structured-session-startup.ts:62-76,140-167`。agy 用历史导入、优先 resume 避免 load 全量重放，账户目录不同仍需检查。DSH resume 不回放，用独立导入器按 cwd、日志代次找记录，已有活动会话与找不到分别处理。见 `main/antigravity/antigravity-acp-launch-spec.ts:76-87,202-212`、`main/dsh/dsh-acp-launch-spec.ts:16-24,108-148`、`main/dsh/dsh-transcript-import.ts:39-101`、`main/acp/acp-dialects/dsh-dialect.ts:115-117`。重启续作另有设置，新配置默认开，旧配置可能关，见 `shared/settings/global-settings-types.ts:205-206`。不能据此推定结构化子进程永驻。
- 反向按钮 `C/pane/actions/NativeChatPaneHeader.tsx:123-130` → `C/pane/actions/NativeChatResumeInCliButton.tsx:74-104` → `F/tab-session-history-switch.ts:148-160` → `F/native-chat-cli-fork-run.ts:164-232`。非 bot 页、身份和主机满足才准备并新开终端，记首个新 ID 的来源。`shared/agent-launch/startup/agent-resume-argv.ts:117-149` 明说分支防双写，Claude 用 --resume ID --fork-session，Codex 用 fork ID。agy、DSH 虽有普通历史恢复参数（60、102 行），不在分支表。特殊未保存分支可找回原页和代存草稿（run 文件 78-112），不代表普遍双向同步。

## 2　一个命令从按键到结果

### 链 A　原位 Codex → /theme → 原终端

1. 上述分屏 portal → `C/NativeChatView.tsx:53-82` → `C/NativeChatResolvedView.tsx:351-362` → `C/composer/NativeChatComposerPane.tsx:111-123,143-154,214-257,337-340,400`。必须有目标 PTY、canSend 且没有交互卡占用输入。`C/composer/pickers/use-native-chat-composer-catalog.ts:19-51` 在没有 structuredTransport 时取精选表，theme 第 83 行。普通编辑、新建首条、队列编辑不同，后两者另过滤，见 `C/composer/pickers/use-native-chat-composer-command-picker.ts:53-86`。
2. 触发符在开头、命令高亮且可分派，Enter 立即执行高亮项，可能是前缀命中。Tab、普通点击或嵌入位置主要补全，技能也先插入。见 `shared/native-chat/input/composer/native-chat-composer-autocomplete.ts:131-173`、`C/composer/editor/use-native-chat-composer-keydown.ts:96-131`、`C/composer/pickers/use-native-chat-picker-completion.ts:90-113`。编辑器分流 `C/queue/editing/use-native-chat-composer-edit-session.ts:178-184` → `C/composer/pickers/use-native-chat-picker-command-dispatch.ts:61-104`，拼裸命令、入队、记标记、清框和图片。此入口没有把普通发送的多行清除计划传下去。
3. 若收起菜单后发送，`C/composer/submit/use-native-chat-composer-submit.ts:221-262` → `C/composer/submit/use-native-chat-pty-composer-send.ts:88-128,149-180,198-217`。首词区分大小写，前导空白影响识别，选中技能的来源标记优先。无图的已知命令和未知斜杠都可进 Codex typed 路径，但只有已知 command 触发 onCommandSent。见 `P/native-chat-slash-commands.ts:239-241,267-289`。带图片实际进图片发送，后续仍按 classification 做命令回调，不能保证附件令切屏失效。
4. `C/session/terminal/send/native-chat-runtime-send.ts:121-169` → `shared/agent-launch/startup/agent-tui-command-typing.ts:5-42` 按 PTY 排队，清行、逐字符、回车，间隔 16ms。此路径逐键验证布尔值，异常按拒投，失败尝试清未提交行。通用结果虽有 uncertain，这个逐键回调只返回 accepted/rejected。Claude 普通入口走另一条分帧正文和延迟 Enter（runtime-send 30-100）。
5. `P/native-chat-agent-profiles.ts:231-236` 要求去两端空白后精确等于带标记的裸命令。`C/composer/controls/use-native-chat-composer-session-options.ts:60-88` 等 outcome 为 submitted 才回调，避免离开视图取消剩余写入。最终 `T/chat/use-terminal-pane-chat-state.ts:220-225` 清覆盖分屏并设 terminal。**已代按回车，未读到命令成功、面板打开或设置变更。** 不需再次确认，用户仍需在面板里选择。标记或 “sent” 埋点更早，不能作为成功证据。

### 链 B　独立 Codex Chat → /compact → 结果行

新建 Chat 路由见第 1 节。选中或直接发送 → 上述编辑器分流 → `C/composer/submit/use-native-chat-structured-composer-send.ts:88-156,209-272` → `C/composer/submit/native-chat-structured-composer-dispatch.ts:48-87` 先试主机命令 → `C/composer/submit/use-native-chat-structured-composer-transport.ts:173-225` → `A/view/structured-agent-session-composer.ts:186-251`。当前主机有 compact 能力（`X/launch/codex-structured-agent-definition.ts:13-25`），调用 `C/session/structured/writes/use-structured-agent-session-command-write.ts:91-98` 的 agentSession.conversationCommand。适配器 `X/prompts/codex-structured-prompt-ownership.ts:249-274` 发 thread/compact/start，拒绝会忘掉对应命令，接受仅表示开始。之后 `X/journal/codex-structured-journal-compactions.ts:15-22,44-84` 看压缩事件，按 thread/turn 合并旧事件与正式条目，生成结果行。不能从 accepted 推出节省了多少上下文。

### 链 C　看起来相同，失败位置不同

- 同一 Chat 输入 `/compact 保留接口`，Codex 未声明 compactInstructions，在上述 composer 228-245 返回 commandTakesNoArguments。DSH 的 spec 未开 compaction，裸命令也可到 commandUnsupportedByHost。主机动作携图片会先提示移除，上传未完会等待。拒绝后仅在仍属原草稿且不覆盖新输入时恢复（structured-composer-send 119-134、209-294）。Claude 明确允许指示，agy 明确关闭，因尾随文字可能另起一轮。见 `main/claude/structured/claude-structured-agent-definition.ts:15-26`、`main/acp/session/acp-structured-agent-definitions.ts:39-46`、`main/antigravity/antigravity-acp-launch-spec.ts:202-205`。ACP 即便 prompt 正常结束，compaction_update 也可能报告失败，`main/acp/turns/acp-compaction-turn.ts:47-74`。
- 原位发送时无目标、交互卡占用或设置操作互斥会提前退回。普通发送按输入行规划清除，过高拒发；读不到不必然拒发。见 `C/drafts/native-chat-launch-draft-send.ts:35-69`。入队后拒投不会触发 theme 切换，但之前已清框，普通消息有待发记录，命令没有同等恢复保证。忙碌、排队、拒投、收到回车、真正执行是五件事。尤其不能用 PTY 写队列空推断 Agent 空闲。
- **模型反例。** Codex 的 model 行没有 opensInTerminal。活 PTY 仍有另一条路径，`A/options/catalog-providers/agent-session-option-catalog-claude-codex.ts:238-252` 将 /model 定义为 agent-picker。手打或菜单 Enter 在上述两个发送器分别第 173、92 行同步 recordOutgoingCommand → `shared/native-chat/input/session-options/native-chat-session-option-commands.ts:42-49,140-171` → 同目录 `native-chat-pty-session-options.ts:172-185` 立即 onAgentPicker。回调由 composer-session-options 65 行接到切屏。**这条没有等待 submitted**，有取消未完成按键的风险，未实机复现。直接点模型控件则由同目录 `native-chat-session-option-apply.ts:126-136` 先 await dispatch 再切。Claude 部分模型变更还观察终端输出（`C/session/options/terminal/use-native-chat-session-option-command.ts:76-130`、同目录 `claude-model-switch-confirmation.ts:65-80`），不能外推给所有命令。

### Codex 逐项对照

以下按已进入正常编辑、避开误选高亮项、无附图比较。结构化目录由 `A/view/structured-agent-session-slash-menu.ts:33-104` 组合，运行时上报可以增项。**“发文本”表示进入普通发送，不能当作 CLI 解释成功，也不保证模型会答。**

|输入|已有终端上的 Chat|独立结构化 Chat|
|---|---|---|
|/theme、/feedback、/plugins|有行，裸发后等 submitted 切屏|默认主机表无对应项，手打可发文本。没有找到代开 TUI 或提交反馈的分派|
|/review|裸命令同上|默认无该主机动作，手打发文本|
|/review 检查改动|按命令键入但不切，结果看 CLI 是否写会话记录|发文本，未见转 review/start|
|/compact|发给 CLI，留在 Chat，标记不能证明压缩完成|链 B，带参数见链 C|
|/model、/model ID|裸命令走独立 picker，带参不匹配裸 picker，交给 CLI|裸命令 invokeAction，有参匹配值/标签，未匹配也交 setOption，拒绝显示错误|
|/permissions|裸发后切 TUI|手打发文本。权限另走模式控件，不能把控件存在推成命令可用|
|/plan|交给 CLI，未标自动切|有 interactionMode 时精确裸命令 setOption，菜单选项可直接改模式；带参或缺能力不命中此分派|
|/goal、/goal 目标|交给 CLI，不自动切|有 hostChanges 时裸命令进目标输入，带参走目标变更。关闭目标或旧端缺能力时须区分拒绝、保稿与文本回落|
|未知、卸载后残留、拼错|无匹配仍可能输入 CLI，无自动切、无普通乐观气泡；旧精选项即使 CLI 已删也可能切|无主机匹配可发文本，已识别但主机不支持的 compact 等则明确拒绝。不能把目录空当作已禁发|

证据补充：`A/view/structured-agent-session-composer.ts:63-115,186-292` 仅部分命令转小写，多行参数另有限制；`A/options/permissions/agent-session-interaction-mode.ts:41-49` 单独精确匹配。目标见 `C/composer/submit/use-native-chat-composer-submit.ts:94-130,180-205,243-253`、`X/threads/codex-structured-thread-goal.ts:20-58,89-109`。**注释冲突**：`P/native-chat-agent-profiles.ts:50-51` 说目标作为 prose，但当前 Codex 能力为真时实际可走 thread/goal/set、clear。另 `P/native-chat-slash-commands.ts:20-25` 的 reply 提示也不能作为桌面过滤依据，桌面直接取 verified，mobile 的 agentAnswered 只排除 composer。反馈窗口可能只有终端看得到。

## 3　为什么发了却看不到，怎么避免重复和错答

**终端支撑。** `C/NativeChatView.tsx:53-82` 从 pane 状态解析 agent/sessionId/transcriptPath；`C/session/terminal/read/native-chat-session-transport.ts:45-75` 本地 preload 或远端 RPC；`main/native-chat/transcript-reader.ts:38-79` 按路径或 ID 找文件并选逐行解码器。正文、工具及结果是否出现取决于记录。读端 `C/session/terminal/read/use-native-chat-live-session.ts:80-166,189-221,246-252` 先读与订阅并行，权威流优先，缺文件重试，切身份、路径、主机废弃旧分页。没有 ID 时不能指望历史立即出现。

- `C/NativeChatResolvedView.tsx:72-121,190-200` 从 hook 补工作/待答状态与临时回复，工具 stdout 有单独标志。`C/session/terminal/assembly/native-chat-session-assembler.ts:20-52,136-162` 先 ID，再跨来源按轮次或内容去重，偏好文件高于 hook 高于抓屏。但同目录 `native-chat-live-message-preparation.ts:11-21` 实传 transcript，没找到生产调用 scrapeScrollbackToMessages 生成整段聊天。存在终端解析器不代表聊天靠抓屏。命令标记缓存按 pane、agent、session 分隔（`C/session/terminal/delivery/native-chat-command-marker.ts:27-57`），普通待发另有超时、编辑及重试（同目录 `use-native-chat-pending-delivery.ts:139-208`）。
- `shared/native-chat/input/native-chat-interactive-prompt.ts:112-148` 先解析状态里的问题，再看审批封装和启动菜单，无选项可能只锁输入并引导去终端。`C/prompts/NativeChatInteractiveCard.tsx:59-142` → `C/session/terminal/send/use-native-chat-interactive-send.ts:61-80,96-144` 审批发对应按键，启动框可附预期内容；Claude/Codex 选择题按菜单步进，要求文本的走消息，换 pane/PTY 取消残余写入。它没有为所有按键提供协议级请求 ID 保证，同一 PTY 上菜单已换仍须测，不能自动代答。

**结构化普通消息。** 未命中主机动作 → 链 B dispatch 60-87 → transport 173-196 → `C/session/structured/delivery/structured-agent-session-message-sender.ts:61-75,101-120,170-180` 串行预留，阻塞可拒，上传与交付分离。该目录 `structured-agent-session-send-runtime.ts:233-256` 记 clientMessageId 与起始序号，`structured-agent-session-send-attempt.ts:56-71,136-190` 普通本机/配对会话取 fence（当前写入代次），共享 bot 另有分支。→ `main/runtime/rpc/methods/structured-sessions/structured-agent-session.ts:139-145` → `main/native-chat/agent-session-wire/operations/structured-agent-session-mutation-plans.ts:127-151` 将操作 ID 对齐消息 ID，已记录时重放回执，避免重新投递。收到 recorded 不等于模型已完成。

- Codex `X/turns/codex-structured-turn-start.ts:33-52,126-150` 先登记回显再请求，运行中可走同目录 `codex-structured-turn-steer.ts:13-39`。工具、文本、图片从 provider item 转换，见 `X/items/codex-structured-item-translation.ts:42-65`。审批/问答/MCP 请求按 requestId、approvalId、问题 ID 和可选决策登记（`X/prompts/codex-prompt-registry.ts:27-46,83-96`），回答先认领 itemId 和 kind，提交后再核 session、fence，失效即拒（`X/prompts/codex-structured-prompt-ownership.ts:221-241`）。
- Claude 走 SDK/stream-json，`main/claude/structured/permissions/claude-prompt-registry.ts:26-59` 和同目录 `claude-structured-inbound-control.ts:37-84` 关联工具调用和问题。**权限反例**：全局初始值可为 full-access，此分支可能自动允许非必须人答的工具请求。它不证明现有用户开启，更不能照搬到码头。模式控件与每次审批分开，见 `A/options/permissions/structured-agent-session-permission-option.ts:43-59`、`shared/agent-launch/permissions/agent-chat-permission-support.ts:84-98`。
- agy、DSH 共同走 `main/acp/protocol/acp-session-runtime.ts:57-74,180-200` 的 session/prompt，`main/acp/timeline/acp-timeline-translator.ts:77-118` 关联会话、工具所有者与当前轮。agy 另接表单/权限问题（`main/acp/acp-dialects/antigravity-dialect.ts:52-54,216-226`），DSH 不据此推定相同。ACP 由 Orca 层执行权限策略，是否可注入忙碌轮由方言决定，否则排队，见 acp-structured-agent-definitions 39-46。
- `C/session/structured/read/use-structured-agent-session-read.ts:35-59` 可见时激活，远端恢复联系触发重试；同目录 `structured-agent-session-read-owner-transport.ts:60-81` 保留历史按游标续读，明确拒绝展示错误，`structured-agent-session-older-page-read.ts:27-59` 复核分页锚点。**反例**：`renderer/src/runtime/native-chat/status/structured-agent-session-turn-completion-feed.ts:1,60-66` 仅直播完成/提问提示，断线期间的提示不补发。不能用弹没弹通知判断历史丢失，也不能因没看到回复就重复发送。

## 4　技能、插件、引用和附件

|操作|真实入口、执行与边界|码头代价|
|---|---|---|
|搜 / 或 $|C/composer/pickers/ 下 `use-native-chat-picker-state.ts:113-124,183-198` 开菜单触发需求或刷新，`use-native-chat-skills.ts:107-124,186-223,238-240` 复用扫描，显式重试绕缓存，SSH 扫描可不可用。P/native-chat-skill-visibility.ts:39-58 区分未报告和已报空，agy/DSH 保留扫描。Codex `X/catalog/codex-structured-skill-report.ts:17-31,53-72` 旧版未成功时回落，`X/turns/codex-structured-message-options.ts:120-142` 挑选技能按名字和路径，已知未加载路径不发 skill 块。ACP 实收 available_commands_update 见 `main/acp/session/acp-structured-acquire.ts:151`|目录要按主机、工作目录、Agent、会话代次隔离，显示正在查、失败、已查为空；不要把装在本机当已加载|
|Claude 重名|SDK 启动 new catalog 后，`main/claude/command-catalog/claude-slash-command-catalog.ts:53-119,132-148,201-219,246-279` 合并描述和 slash_commands，按 skills 交集定类，未标 builtin 的同名项影响标记，处理账户前缀与 cd。仅出现于 skills 不等于这个交集已列出。Claude 默认排除未链接的共享根|保留来源、类型，测试加载前后同名，不凭名称直接执行|
|谁赢| `shared/native-chat/input/composer/native-chat-picker-items.ts:98-151` 同 / 前缀下明确普通命令压掉同名技能并标冲突，未定类可让位；orcaOwned 行可与技能共存。/review 和 $review 分开。选中技能记录来源，结构化 dispatch 48-55 对模式同名技能另有豁免，不能推断所有主机保留字都可被技能覆盖|分开“可搜、能插、能按该身份发送”。避免 Enter 偷换用户完整输入|
|MCP、插件|同目录 `native-chat-composer-autocomplete.ts:181-199` 扫描插件技能用 插件名:目录名。结构化 transport 138、198-225 和 composer 201-204 有面板才本地开 /mcp，甚至该分支不校验参数。Codex PTY /plugins 另开 TUI。未证实可把所有插件命令、MCP 工具自动变成 / 行|工具、管理面板、技能分开。安装/卸载后何时热刷新待验|
|@ 文件、目录、会话| `C/composer/pickers/use-native-chat-mention-files.ts:14-55` 按工作区文件和历史排序，目录补 /，加载中吞掉过早 Enter。文件是带引号处理的 @路径（`shared/native-chat/input/composer/agent-image-paste.ts:30-42`）。会话另见 `C/composer/pickers/use-native-chat-mention-chat-drill.ts:111-148`、`C/native-chat-mention-chats.ts:49-89`，是 bot 可联系的聊天，按 ID 检查，不能携带就阻止发送。未证明能任意引入其他 CLI 历史|文件补全成本较低，跨会话需要目标与授权，不应偷偷拼私聊|
|+、普通文件和拖放| `C/composer/controls/NativeChatComposerActions.tsx:212-233` → 同目录 `NativeChatAttachButton.tsx:6-27` → `C/attachments/intake/use-native-chat-file-attachment-actions.ts:3-13` 打开文件选择。该目录 `use-native-chat-resolved-path-attachments.ts:77-86,125-163,239-260` 检查归属和数量，非内联项插文件引用；`native-chat-session-attachment-drop.ts:13-44` 区分服务端文件与需暂存上传的本地文件。远端结构化尚未建会话时 + 禁用（ComposerPane 111-116）|文字引用不保证 Agent 能读内容，远程路径不能直接照发|
|图片粘贴、拖图| `C/paste/use-native-chat-paste-bridge.ts:75-115,162-190` 分流答题和编辑框，`C/paste/use-native-chat-clipboard-image-paste.ts:173-221` 异步保存后复核目标。PTY `C/session/terminal/send/native-chat-runtime-image-send.ts:34-63,86-116` 模拟图片路径粘贴；结构化 dispatch 17-25 插序号，Codex 转 localImage/image，ACP 看握手。主机命令拒带图，PTY 快选可能先清图|要补文件归属、预览、上传失败重试、切换后落点和真正的模型输入，不能只画加号|

**Claude MCP 技能另有完整通路。** `C/composer/pickers/NativeChatAutocompleteMenus.tsx:62-134` 区分检查中、空、出错和可重试；`shared/native-chat/input/composer/native-chat-composer-autocomplete.ts:147-163` 把 MCP 会话技能限于开头。底层 `main/claude/structured/claude-structured-session-adapter.ts:210` 绑定 refreshCommands；`main/claude/structured/mcp-skills/claude-mcp-skills.ts:65-86,109-117,139-154,191-221` 做服务器命名空间、重名消歧，Claude 原生同名优先，连接中或需要登录可显示不可用行。该目录 `claude-mcp-skill-session.ts:24,87-110,163-237` 有 CLI 2.1.248 版本门槛、重新查验与已撤销拒绝，不归它的名称可透传。实际 `main/claude/structured/dispatch/claude-structured-dispatch.ts:149-178` 发前展开技能内容，失败返回 rejected，另设队列上限并按提交身份生成 UUID。对应静态测试 `main/claude/structured/mcp-skills/claude-mcp-skills.test.ts:99-205`。码头若只做扫描和补全，不能承诺这类技能也能执行；读取、验证、附加内容还有时间与上下文成本。

**移动端单列。** 从仓库根看 `mobile/src/session/native-chat/composer/menus/mobile-native-chat-composer-menu.ts:80-96`、`mobile/src/session/native-chat/transcript/sending/use-mobile-native-chat-message-send.ts:212-235`，拒投可还稿，不确定有提示，接受后才记录控制命令。移动端 `mobile/src/session/native-chat/input/session-options/use-mobile-native-chat-session-options.ts:291-305` 还核当前 scope 和 Agent 才调可选回调。不能反推桌面模型快选也等确认，更不能用配对远端证明 SSH 支持。

## 5　码头现场与可验证的路线

**现场。** `M/desktop/src/conversation_wiring.rs:76-92` 发 SetMode，`M/runtime/src/protocol.rs:39-76` 有确认 nonce、草稿代次和版本。`V/owner_switch.rs:114-188,222-257,437-448,511-558,727-879,967-1125,1180-1245` 在切换时抑制写入、检查活动、保存草稿和历史尾部，停旧端再开目标，核实身份后提交，清理未确认有专门状态。反向按绑定重启 CLI，见 `V/terminal_relaunch.rs:180-265`，例如 agy 从保存值恢复权限。不能保证四家每种权限、模型都完整继承。历史提交 8638d976 处理身份和历史误报，ee24f187 保护新草稿，121cdb89 修 DSH 持久身份，说明这些限制有实际来由。

**真实发送。** `M/desktop/src/conversation_input.rs:231-277` → `M/runtime/src/owner.rs:2761-2800` 校验版本、等待状态和发送意图 → 同文件 1308-1328 send_checked，attachments 为空，1477-1491 只在接受且版本未变时清稿。2813-2828 的目录发送受 conversation-fake 限制。`V/provider.rs:98-125` 区分真实与夹具，`V/launch.rs:108-141,516-529` 四家专用计划。`V/adapter.rs:11-42` 有接口，但在 runtime/src、desktop/src 未找到生产调用 .list_commands() 或 Codex refresh_catalogs()。这不否认设置页另有全局配置。

|适配器（均在 V/）|已接与缺口|
|---|---|
|V/claude/adapter.rs:568-594,650-672|User 文本，拒附件和重叠新轮。目录读初始化 commands，有选项方法，未见这条草稿链调用|
|V/codex/adapter.rs:260-315,351-388,653-660,728-750|可列模型和 skills/list，缓存初始为空。发送走 start/steer，拒附件、排队。设置模型先存值，不能据此显示服务商已生效|
|V/antigravity/adapter.rs:333,651-705,771-785|有动态目录，代次匹配才读。Prompt 入桥接队列即返回 accepted，忙、取消未确认、附件会拒，实时模型/权限方法明确不支持|
|V/dsh/adapter.rs:27-30,742-763,839-871,1038-1058|四项静态 query 白名单含 /compact、/permission、/plan、/goal。普通发送却走 session/prompt 并要求 messageId，见 V/dsh/mod.rs:12-13,23。没找到生产草稿转 query 的接线。附件、运行时设置另有限制|

### 三个可分开决策的实验，均未执行

1. **先保留所有权，做安全分派。** 只用现有会话，先把来源、刷新状态和实际执行能力送到搜索框。首测同名 Claude 技能、过期技能、Codex /theme、/review 参数、DSH /compact。核对实际出站方法和结果行。没有等价动作时保稿提示，可明确选择按文字发，绝不默发。收益是立刻减少误发；代价是逐家接目录、专用动作和结果。建议优先。
2. **沿用现有同卡重启。** 对纯 TUI 操作只明确提供切回 CLI，切前说明会停止什么，成功核同 ID、权限、工作目录后再让用户选择是否带入文字，不自动回车。验收忙碌、审批悬挂、未确认退出、恢复错 ID、切换中新打字、回滚。代价是等待启动，无法保住旧屏幕和未存的终端行。普通附件引用可先单测，图片需另接协议。
3. **仅在必须保留原屏时试活 PTY。** 单一进程拥有写入，Chat 做视图和输入代理，禁并行结构化写入。先在隔离样例比较 /theme、/model、带图命令、半行输入、拒投、切分屏、断线和重复提问。分别记录按键、提交、真实面板、设置读回、会话历史。成本最高，需终端状态识别、输入互斥、文件跟读和跨版本维护；四家不能假定通用。不要把 fork 当同卡恢复，也不要复制全权限初值。

### 复核边界

静态回归用例见 `A/view/structured-agent-session-composer.test.ts:38-106`（裸压缩、别名与重名），`P/native-chat-skill-visibility.test.ts:56-70`（Claude/DSH 根差异），`C/session/structured/delivery/structured-agent-session-message-sender.test.ts:99-144,285,763`（排队、回执后继续显示、退稿），`C/drafts/native-chat-draft-attachment-staging.test.ts:99-202`（上传与重试），`M/runtime/tests/conversation_switch_contract.rs:224,329,378,405,523`（假会话、版本和失败清理）。没有运行，未找到能直接证明本版本桌面裸 theme 全链成功的实机证据。

仍待验：四家具体安装版本、首次引导最终选择、插件热变更、主机旧协议、同名保留字实际执行者、原位切换时未提交行、运行中键入、跨主机上传、恢复后历史完整度和每项权限读回。只读材料能证明分派和保护条件，无法证明实际 CLI 接受、界面可用性或延迟。以上为调研建议，未作产品决定。
