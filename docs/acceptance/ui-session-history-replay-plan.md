# 会话恢复后的主时间线历史回放

静态调研基线为 `feat/ui-session-01` 的 `b5e7793c`。下文引用中，`R/` 表示 `apps/native/runtime/src/`，`D/` 表示 `apps/native/desktop/src/`，`RT/` 表示 `apps/native/runtime/tests/`。本轮没有修改生产代码、启动 provider 或重新做桌面验收。

## 结论摘要

1. Windows 已验证 DSH 同 ID 重启、终端来回切换和继续发送均可用。旧消息缺在显示链路，主时间线只接事件，「会话历史」的持久化读取目前只接 Claude。DSH v4 记录已有现成解析器。证据见 `docs/acceptance/ui-session-windows-real-visual.md:342–352`、`R/owner.rs:1513–1528,2085–2125`。
2. Claude `--resume` 可以恢复上下文。当前 Matou 没有从该连接回填 transcript 的路径，冷恢复的主时间线预期从本次连接收到的可显示事件开始，独立「会话历史」能读此前内容。官方没有承诺 `--resume` 会往 stream-json 重发历史，确切的真实 CLI 版本输出本轮未抓取。证据见 `R/conversation/claude/process.rs:49–65`、`R/conversation/claude/adapter.rs:118–181,250–309,531–573`。
3. 推荐主时间线显示「只读历史前段 + 实时消息」，两段使用同一个可滚动列表。两个历史入口共用 provider 无关的只读分页读取。历史记录不占用实时事件序号，旧审批不会出现可点击按钮。
4. 按 Foreman 回答 #1，先验收 DSH 的两个入口都可见、可滚动、可翻页。Claude 首期保留已有历史体验，Codex 和 Antigravity 首期维持原有可用范围。四家接入只扩展历史来源。Antigravity 现有 ACP `session/load` 回放是特例，接入时必须认出它的来源，避免重复显示。

## 当前行为与证据

### Claude 恢复后究竟会显示什么？

- Claude 子进程使用 `--print`、双向 `stream-json` 和 `--include-partial-messages`。恢复调用 `connect("--resume", session_id)`，清空本次连接的流处理状态、把 sequence 置零、发 initialize，校验回包后发 Ready。等待初始化时会路由输入，但只用 `system/init` 核对身份，其他事件在初始化完成前被过滤。初始化之后，助手与部分流帧可进 live 时间线，带 `isReplay=true` 的用户帧被忽略，其他用户帧只取工具结果，用户气泡来自本地发消息成功后的 `MessageDone`。代码没有逐条回放历史的初始化步骤。见 `R/conversation/claude/process.rs:49–65`、`R/conversation/claude/adapter.rs:133–175,199–225,250–309,531–573`。
- 本仓库离线测试规定正常的 Claude resume 启动只收到一个 envelope。fixture 发送 session init 与 initialize 回包，并未模拟历史。官方把 `--replay-user-messages` 定义为对 stdin 用户消息的 stdout 回执，当前启动参数也未启用它。由此可以确认 Matou 不能依赖 CLI 回填历史。特定版本在 initialize 完成后是否额外发出个别旧帧，仍需真实 stream-json 确认。见 `RT/claude_adapter_contract.rs:156–166`、`RT/fixtures/claude/fake-claude.cjs:85–97`。[Claude CLI 参数](https://code.claude.com/docs/en/cli-reference)
- 桌面新建一个空 Timeline，再通过 `apply` 消费 envelope。Ready 本身不产生消息行。主列表按 `timeline.items()` 渲染，ready 的空态也取这个长度。只有打开独立「会话历史」时才发 `ReadHistory`，收回的 page 只在历史页打开时入视图。留在同一桌面 view 的恢复可能仍看见此前内存行。重启或终端往返导致 view 新建时，没有这份内存行。见 `D/conversation_view.rs:76–107,130–156,251–273,365–385,411–445,1109–1114,1185–1198`、`D/conversation_wiring.rs:51–60,145–187`、`R/conversation/timeline.rs:305–329`。

### DSH、Codex、Antigravity 目前有哪些例外？

- **DSH** 发送 `session/resume`，成功后发 Ready。该回包未被投影成消息。持久身份修复已优先使用当前 DSH binding，并检查 transcript 存在性。读历史应沿用这次启动的实际身份与 root。见 `R/conversation/dsh/adapter.rs:136–156,200–212,801–811`、`R/owner.rs:2174–2221,2856–2877`。
- **Codex** 会取 `thread/resume` 的 `thread.turns`。`Stream::restore` 用它记录已终止的 turn、恢复仍在进行的 turn 状态，并过滤已知旧回合的通知。它没有把回包中的旧消息或工具投成行。仓库既有 smartc 冒烟确认同 ID 能继续追问，未显示此前回合。见 `R/conversation/codex/adapter.rs:129–141,172–197`、`R/conversation/codex/stream.rs:30–47,61–74`、`docs/acceptance/ui-session-real-codex-smartc-tools.md:31–38`。
- **Antigravity** 优先使用 ACP `session/resume`，仅在不支持 resume 且允许 load 时走 `session/load`。ACP 要求前者恢复上下文，后者在响应前通过 `session/update` 回放。现有 `OpenKind::Load` 分支确实把聚合后的人/助手文本及已完成、失败的工具转成事件，且有同适配器去重和离线测试。这个分支可能已让主时间线看到旧行，和磁盘历史必须二选一。既有真实记录显示 `loadSession=true` 和追问成功，报告没有明确给出此次选择的方法名或单独确认桌面旧行。见 `R/conversation/antigravity/protocol.rs:53–95`、`R/conversation/antigravity/adapter.rs:321–361,832–864`、`R/conversation/antigravity/session.rs:107–111,214–236,294–333,336–423`、`RT/antigravity_adapter_contract.rs:213`、`docs/acceptance/ui-session-real-agy-resume.md:28–37`。[ACP 会话打开与恢复](https://agentclientprotocol.com/protocol/v1/session-setup)
- 当前独立历史从 `owner` 取 Claude transcript。没有磁盘条目时，可退到以 card ID 缓存的运行时 Timeline，`HistoryOffset.byte` 在此退路实际是行号。进程重启后该缓存从空开始。读只读数据库时从 `host.rs` 直接走磁盘读取，没有内存退路。因此「独立历史一定为空」只适用于没有可用磁盘读取且没有内存行的场景，ACP load 或当前运行产生的行会改变结果。见 `R/owner.rs:1531–1552,1574–1580,1987,2085–2125,2265–2286`、`R/conversation/timeline.rs:404–436`、`R/host.rs:4503–4521`。

## 四家历史来源

| Provider | 文件与既有解析器 | 当前可映射字段 | 缺口与分页 |
| --- | --- | --- | --- |
| Claude | `$CLAUDE_CONFIG_DIR/projects/<project>/<session-id>.jsonl`，默认 `~/.claude/projects/…`。现有 owner 从 Claude binding 定位同工作区文件，`ClaudeHistory` 按只读 transcript 解析。见 `R/owner.rs:1513–1528,10362–10387`、`R/provider_catalog.rs:532–548`。 | 文件顺序、行 UUID + byte/block、用户/助手文本、`tool_use` 原块（ID/名称/输入）、`tool_result` 原块（关联 ID/内容，实际字段存在时可用）、显式权限记录与压缩边界/摘要。见 `R/conversation/history.rs:31–50,207–240,312–355`。 | 文本的历史项没有统一 timestamp，原行如有时间需显式保留。权限决策只在记录提供时可信，缺决定有现成 gap。读页已有 byte/block、完整行 tail、记录和扫描上限。当前 latest 只扫约最近 1 MiB，取尾部最多 100 项并受 128 KiB 响应预算约束。为主线补向前游标时，要能跨过首屏裁掉的记录以及只有 gap 的区间。见 `R/conversation/history.rs:12–23,73–99,113–128,215–240,251–278`、`R/owner.rs:1599–1625,2265–2278`。 |
| Codex | `$CODEX_HOME/sessions/**/rollout-*.jsonl`，默认 `~/.codex/sessions`，另有 `session_index.jsonl` 用于标签等元数据。现有 Catalog 按 UUID 和工作区选记录，支持 `history_base` 祖先界限和警告。见 `R/codex_catalog.rs:457–488,565–575,633–692,736–805`。 | 现有索引读 `event_msg/item_completed` 的 `UserMessage`、`AgentMessage`、`CommandExecution`，以及 `response_item/message` 的 user/assistant。命令和 `aggregated_output` 合成工具预览，内部已有可选 item ID、ordinal、文件位置和时间，detail 给 1-based 序号及时间。结构化项和兼容项已有去重。见 `R/codex_catalog.rs:321–370,983–1071,1082–1149`。 | 通用工具 `function_call` / `function_call_output` 等在上游 rollout 可持久化，Matou 的 `visible` 当前未解析；扩展需按版本、call ID 和样本验证，审批、状态、输出完整度不能从命令文本推断。detail 已有 start/around/limit 和祖先缺失警告，导入需要冻结祖先链/位置，保留现有筛选与顺序。读取活跃 turn 时需区分静态记录与恢复后仍在输出的同一项。见 `R/codex_catalog.rs:321–370,633–692,1082–1122`。[Codex rollout 持久化规则](https://github.com/openai/codex/blob/main/codex-rs/rollout/src/policy.rs) |
| Antigravity | `$MATOU_ANTIGRAVITY_HOME/brain/<id>/.system_generated/logs/transcript.jsonl`，默认根为 `~/.gemini/antigravity-cli`。`cache/conversation_metadata.json` 和 `conversation_summaries.db` 提供索引/摘要，正文来自日志；项目过滤及路径包含检查沿用 catalog。见 `R/antigravity_catalog.rs:26–32,262–276,386–433,770–850`。 | `USER_INPUT/USER_EXPLICIT` 文本，`PLANNER_RESPONSE/MODEL` 的正文与工具名/参数，第一项工具名、事件索引、可选 `created_at/timestamp`。当前混合条目会被标记为 Tool，保留整段文本，未来想分别画气泡与工具时需从已选原行拆分。见 `R/antigravity_catalog.rs:122–153,964–1047`。 | 现有磁盘解析未提取工具结果、状态、审批或成对 call ID。日志缺失时有些版本只剩摘要，应显示历史不可用。已有 latest/before/around + earlier/later；需要标识缺失和被跳过的大行，不以空数组判断会话没发生过。现有 ACP load 可提供更完整的已完成工具，但与磁盘是两条来源。见 `R/antigravity_catalog.rs:425–470,937–960,1065–1076`。 |
| DSH | `<root>/<projectKey(cwd)>/<id>/session.v4.jsonl[.zstd]`。root 优先用 owner 的显式路径和启动环境下的 `DSH_TUI_SESSION_ROOT`，其次 `DSH_HOME/sessions`，默认 `~/.dsh/sessions`。既有 `DshSessionCatalog::detail` 支持普通文件和 zstd 帧，并校验工作区、v4 header 和单调的来源 seq。见 `R/owner.rs:2856–2877`、`R/dsh_catalog.rs:97–107,522–532,780–835,909–949,1102–1129`。 | `PreviewEvent` 提供 1-based 事件索引、user/assistant role、数值 time、工具名与正文。现有索引可显示 `tool/result`，内容是上限内的字符串或文本块，保留 `surfaceOp` 最终展示序。面向回放应从内部引用补上原始 seq 作稳定行 ID，继续把页内序号当游标。见 `R/dsh_catalog.rs:232–252,402–467,951–989,996–1018,1377–1390`。 | `tool/call`、`approval/asked`、`approval/decided` 目前只识别并跳过，preview 不暴露审批结论、调用/结果关联和结构化完成状态。首期展示已保存的人/助手文本和有可读内容的工具结果摘要，缺证据的字段留空。已有 latest/before/around，限制页宽和读取字节；冻结同一文件版本和 event 序列，避免后续 append/replace 改动页的位置。见 `R/dsh_catalog.rs:402–467,1023–1044,1348–1361`。 |

## 候选方案与取舍

### A · 把文件历史合成实时事件

技术上可行的最小变体，是绕过 controller，在只用于渲染的 reducer 里用保留的旧 generation 写入 `MessageDone` 和成对的 `ToolStarted/ToolEnded`。但这样还需要独立的幂等键、边界和只读约束，用户得到的仍是一个历史前段。

- `EventMeta` 包含 provider/card/session/generation/sequence。controller 的 `NEXT_GENERATION` 是进程级递增号，新 worker 也要拿新的号，以拒绝旧按钮；controller 只接受当前身份和未处理的 `(generation, sequence)`。历史 generation 注入 worker 会被拒；注入当前 generation 会参与引擎状态和请求注册。普通 Timeline 也用这对值防重，Ready 即使无可视行也会占已见 sequence。见 `R/conversation/events.rs:12–25`、`R/conversation/controller.rs:15,131–170,400–451`、`R/conversation/timeline.rs:115–134,305–329`。
- `Timeline` 用 `(generation, sequence)` 排序。同一 generation 的有效实时序号从小值开始，DSH、Claude、Codex 都把计数置零后递增，ACP 也如此。正数历史序号与 live 碰撞，较高序号排到 live 后面，且无足够的空档可插入。偏移 live 序号会牵连审批元数据、已有排序和缓冲。再分配一个 generation 通常拿到的是较大号，同样排到后面。保留 generation 0 可让旧行排在前面，但必须在 controller 外处理，且无法识别原本在 host/view 中的旧 generation 行；同一段话可能以两套键出现。终端切换会移除会话 worker 和桌面 view，owner 的每卡 Timeline 仍可用于独立历史退路。见 `R/conversation/timeline.rs:104–112,443–487`、`R/conversation/dsh/adapter.rs:136–155,755–769`、`R/conversation/claude/adapter.rs:147–175,445–456`、`R/conversation/codex/adapter.rs:129–139,601–612`、`R/conversation/antigravity/session.rs:63–69,99–105`、`R/conversation/owner_switch.rs:436–450`、`D/conversation_wiring.rs:51–60`。
- 工具的输出和终态要求同 generation 的 `tool_id` 先出现并能关联。启动事件缺终态时会显示成进行中。审批或提问会创建 Pending 并绑定可操作的 EventMeta，孤立的 `RequestResolved` 则找不到请求。文档快照不足以恢复这些操作与状态。见 `R/conversation/timeline.rs:192–283,339–363`、`D/conversation_view.rs:147–203,755–808,885–981`。

### B · 一个列表内拼接只读历史和实时消息（推荐）

保留一个虚拟列表和滚动条，前面是分页的历史条目，后面继续用现有 `TimelineItem`。历史人/助手文本复用当前气泡与 Markdown 呈现，工具单独走只读折叠详情。已有「会话历史」的行渲染可复用提取逻辑。当前主列表持有 streaming、工具详情、交互请求和锚点；历史页是替换整个主视图的只读页面，当前近期页还会反转条目顺序。主列表要按源的正序显示，不能直接把 panel 的列表组件嵌进来。见 `D/conversation_view.rs:436–557,817–844,852–981,1109–1119,1185–1210`。

仅在桌面挂载后复用现有 `ReadHistory` 并显示，能快速做出原型，但当前回包没有请求标识、用途或身份，读到的 tail 也可能已含用户刚发送的回合。当前 fallback 还会把磁盘 byte 游标解释为内存行号。这些都会在切换、慢磁盘或首次发消息时产生重复或错页。见 `R/protocol.rs:58–62,88–98`、`R/owner.rs:2085–2112`、`R/conversation/timeline.rs:407–436`。

### C · 给 B 接上统一的 provider 历史读取

仓库已有 `ConversationHistory` trait，服务 Claude 的 append-only byte/block 阅读及终端回填；应保留它的含义。以现有 `HistoryPage` 的条目、下一游标和缺口为基础，给两个桌面历史入口新增一个小的只读分页约定，例如 `ProviderHistory`，接口只需打开已确认的会话快照、读取 latest/earlier，必要时支持历史页目前使用的从头/向后查询。首期可用枚举分派既有 reader/catalog，后续按实现需要再定是否使用 trait 对象。调用方只处理统一历史行、游标和缺口。避免把 DSH、Codex 或 agy 的事件索引强塞进 Claude 的 byte/block，也不重写已上线的目录解析器。见 `R/conversation/history.rs:17–29,71–100`、`R/conversation/owner_switch.rs:1290–1302`。

## 推荐实施方案

### 用户会看到什么？

- 恢复卡片或从终端切回时，打开就是一条可读时间线。首屏显示最近一页旧消息，按由旧到新排列，默认定位到列表底部。上滚可看旧消息，到顶部使用「加载更早消息」继续。旧段落可以选中文字和展开有内容的工具摘要，历史条目没有审批、重试工具等执行按钮。
- 历史读取与会话可用性分别反馈。Ready 后输入可用，历史尚未返回时在列表内显示轻量加载状态。只有两段都为空且历史确认无内容时才显示「还没有消息」。已确认恢复但无本地可读记录、记录损坏、或未接入时，用简短的历史提示，正文、输入和实时回合照常工作。已有消息时可在历史边缘显示局部缺口。
- 「会话历史」仍在原入口打开，仍可返回聊天和输入框，对 DSH 使用同一套只读行和游标。主列表保留当前跟随状态和阅读位置。首次加载成功后，后续分页失败保留已经显示的内容并允许重试。

### 数据流与生命周期

1. **用真实开启目标确定历史身份。** Host 从现有 launch plan、binding 和工作目录取得 provider、card ID、实际 provider session ID、定位配置。沿用 DSH 修复后的绑定优先级。新建会话无自动回放，找不到旧记录而走新会话时不挂旧历史。恢复失败可由独立的只读入口查询已保存身份，失败不会静默改换 provider 或 transcript。以 `R/owner.rs:1133–1180,2174–2221,2635–2649` 为接入点。
2. **先固定恢复边界，再后台解码。** 在旧写入者已停止、确认即将 resume 的身份后，先捕获文件身份及读取的尾端范围，再放行该会话新写入。DSH 可在现有存在检查附近定位同一文件，固定已打开的文件或经核验的版本和文件长度，后台索引只消费该长度内的完整记录或完整 zstd 帧。避免在 `.zstd` 与普通文件轮转时混用游标。Claude 用最后完整记录边界，其他 reader 用等价的固定窗口。查找、索引和解压放在有界后台任务，启动线程只协调边界；若定位太慢或版本变更，允许本次回放显示缺口或不可用，继续恢复，不用可能已经包含新消息的文件尾冒充旧边界。深扫描不拦 Ready，也不阻塞发送。终端往返在 handoff 后取本次范围，不复用供终端输出的 `backfill` 区间。见 `R/owner.rs:2185–2206,2783–2812`、`R/conversation/owner_switch.rs:436–450,1127–1192,1290–1302`。
3. **用 Ready 确认属于同一次打开。** Host 把准备好的历史身份/快照与匹配的 Ready 和已提交的会话模式绑定，存一份可重新请求的状态。首屏只拿固定 tail 之前的最近一页。桌面 mount 后通过现有 `Inspect` 拿到当前历史绑定，再请求或接收首屏；Ready 已经先到、历史先到、切换期间 view 尚未建立，都能通过状态重读补齐。使用连接 epoch、card ID、provider session ID、运行 generation 或等价的打开标识，以及请求 ID/用途校验回包。离开旧 view、重新换身份或新 host 后，过期响应作废。History 读失败经专用结果返回，不走让输入失效的引擎错误。见 `D/conversation_wiring.rs:136–187`、`R/owner.rs:2319–2411`、`R/protocol.rs:39–62,73–98`、`D/conversation_view.rs:379–404`。
4. **主列表合并只发生在显示层。** 历史页在已确认快照内用稳定源记录 ID 去重。DSH 为 `(provider, provider_session_id, disk_seq)`，拆块时再带块序号。Claude 用 UUID/byte/block；Codex 用祖先或当前 thread 与确有的原生 ID，缺时用其快照内位置；agy 磁盘同理，ACP 用该快照的原生项目 ID 或转换时生成的条目 ID。游标和锚点另外携带快照标识或受它约束。实时段沿用每次运行的 `(generation, sequence)`、实时行 ID 和请求注册。历史与实时的主要防重机制是快照边界和当前显示范围；同样的文字可以真实出现多次，不按文本全局去重，不假设 DSH 盘上 seq 等于 SDK 或 EventMeta sequence。
5. **切回同一张卡时按类型处理。** 只换焦点继续使用原 view 和快照，不发第二次首屏请求。App 重启或终端切回会话创建新 view 时，以本次快照覆盖旧历史前段，捕获边界之前的内容以磁盘为准，live 段只收本次恢复开端后的事件，不把 owner 缓存中的旧 generation 再整段拼进来。切换失败且原 view 仍在时保留原列表与草稿。对同一 view 的同身份 worker 重连，保留已显示前段和这次 view 已看到的 live 行，继续追加新 generation；若需要补断线期间的缺口，仅导入能用可靠 ID 或原快照可证范围区分的记录。无法匹配时保留现有内存内容并标记缺口，避免静默删掉未落盘的回复。新会话身份清除旧快照；旧审批仍按原规则过期。已有 `Inspect` 只重发当前状态和未排空事件。若首屏测试证实新 view 在挂载前会丢失已接收的当前 generation 行，在同一绑定内补有界的当前 live 显示快照和现有待处理请求状态，凭原 ID/序号对齐；不重投所有旧代际的事件，也不以磁盘新 tail 填补这类丢失。见 `R/owner.rs:2115–2125,2376–2387`、`D/conversation_wiring.rs:51–60,145–187`。
6. **分页与滚动。** 首屏建议沿用最多约 100 条、128 KiB 响应预算，采用有界索引和读取。服务端返回向前游标、是否还有更早记录、快照标识和缺口，历史页另可用向后游标。只要游标前进，空页或纯缺口页也可继续。主列表以历史行数为偏移定位 live 行；将锚点改为能指向历史行或 live 行的稳定 key，保留行内像素偏移。现有 `follow_tail` 为真时定位合成列表末尾，离底阈值按新列表计算。用户离开底部后，上方插入一页或下方持续 streaming 都恢复同一锚点；回到底部后恢复自动追尾。历史面板打开与关闭单独保存其页状态和主列表位置。见 `D/conversation_view.rs:144–146,205–231,422–485,817–844,1185–1206`。
7. **两个入口共用同一来源和明确的读范围。** 会话模式下，「会话历史」复用同一冻结前段和此后同一身份、同一显示范围的只读 live 投影，打开时固定 end 以便分页。独立历史从终端或只读模式打开时，可取该身份的独立磁盘快照。现有内存 fallback 可保留给未接入或缺盘的场景，必须独立标记来源并用自己的游标；不在翻页中隐式跨到另一来源。现有 Claude panel 首期沿用旧读法，等 Claude 迁移后再纳入统一读范围。

### 改动文件

| 文件 | 计划改动 |
| --- | --- |
| `R/conversation/history.rs` | 定义 provider 无关的只读分页行、快照和游标状态，复用 `HistoryItemKind` 与缺口表达。需要时加可选时间、可靠原生 ID 和精简工具信息。优先从现有类型扩展，保持 Claude 终端回填用的 byte/block 接口。 |
| `R/dsh_catalog.rs` | 从现有选中索引投影 DSH 历史，暴露稳定 seq 和可冻结的读范围。复用项目校验、普通文件/zstd 与 `surfaceOp`，保留目录预览原接口和顺序。过滤 system/developer 等非用户对话内容。 |
| `R/owner.rs`、`R/conversation/owner_switch.rs`、`R/host.rs`、`R/protocol.rs` | 复用真实 launch identity，捕获历史边界，挂接恢复和切换的状态投递；新增或扩展关联请求和只读结果。Host 的可写/只读入口用同一分页读取，分别解析实际 provider 根目录。可复用 `R/history_worker.rs` 的异步投递方式，但 transcript 分页不使用终端日志的游标或数据模型。 |
| `D/conversation_wiring.rs`、`D/conversation_view.rs`、`D/conversation_states.rs` | mount/恢复订阅历史状态，列表分派历史/实时行，统一锚点和空态，处理失败与分页。保留现有历史入口、草稿、焦点和审批操作路径。 |
| 后续 `R/conversation/history.rs`、`R/codex_catalog.rs`、`R/antigravity_catalog.rs`、`R/conversation/antigravity/` | 接入 Claude、Codex 和 Antigravity 的只读页，并把 agy `session/load` 已识别的回放送入历史前段。无 provider 专用桌面组件。首期不修改实时 `Timeline::apply`、generation 分配和审批协议。 |

### 分批范围与工作量

| Provider | DSH 首期用户体验 | 接齐统一入口时的工作量 |
| --- | --- | --- |
| DSH | 恢复/切回后主线与历史入口都能读此前人/助手消息和可靠的工具结果摘要，支持滚动和分页。无可用记录时区分新会话与旧记录不可读。 | 中等。现有解析可复用，主要工作是冻结普通/zstd 文件、处理 `surfaceOp` 和接通首次通用 UI/快照契约。四家共用的桌面、协议、滚动与验收成本在这批完成。 |
| Claude | 主线继续按现有运行事件显示，独立历史维持既有 transcript 行、分页、工具和压缩展示。 | 较小。复用 `ClaudeHistory`，补主线向前分页、快照游标以及可选字段，保留终端回填、损坏记录和 Claude 历史页旧用法的覆盖。 |
| Codex | 冷恢复仍只可靠看到恢复后的新消息；独立历史可能只看到本次进程已有的行。提示旧历史尚不可用。 | 中等。复用 UUID 工作区筛选、去重和祖先链。先支持文字与已解析命令，核对历史版本和活跃 turn 的同项重叠后再承诺结构化工具结果。 |
| Antigravity | 继续保留现有 ACP 行为。`session/resume` 冷恢复时缺旧历史，`session/load` 可有协议回放，内存退路也可能已有行。旧历史不可用时给出准确提示。 | 中等偏高。磁盘入口复用现有目录和解析，额外需要明确 ACP 两种开启路径的归属。若 `session/load` 提供可用内容，用当前开会话回包边界前的只读条目作为该次主线的唯一旧段来源，并供历史入口复用。走 `session/resume` 或单独读历史时使用磁盘。保持 ACP 消息身份归并，避免读两份再猜重叠。完整历史覆盖以真实 agy 版本的 transcript 和协议样本为准。 |

### 测试与验收

- **Runtime 离线。** 用既有 DSH v4 普通及 zstd fixture 验证最近页、向前翻页、页稳定性、超长记录和结果预算。模拟在固定 tail 后 append/replace、未完成记录、文件轮转、失败后重试、旧 binding 与新 binding、错工作区、缺权限、磁盘缺失、只读 host。验证盘上行 ID 与页索引独立、游标不能串来源，审批与系统提示不误投影。现有 DSH 目录预览对照 fixture 的展示条目和顺序继续保持。基线见 `RT/dsh_catalog_contract.rs:94,212,266,540,634`。
- **恢复与切换契约。** 验证 Ready 前后到达顺序、历史读慢时立即发送、恢复失败/回滚、同 ID 终端往返、进程重启和同 view 重连、两张卡快速切换时的迟到结果。构造两个文本相同的真实消息，验证两个都保留、新回合只出现一次。验收既看历史行，也看实时首包、草稿、允许/拒绝和旧按钮过期。已有 Claude `conversation_history_contract`、通用 `conversation_switch_contract`、`conversation_e2e_contract` 继续覆盖各自原语义。原生 adapter 的启动和审批预期保持，新增断言记录单独投递的历史数据。见 `RT/conversation_history_contract.rs:19,64,89,109`、`RT/conversation_switch_contract.rs:190,355,497,658`、`RT/conversation_e2e_contract.rs:593–663`。
- **GPUI 回归。** 扩展真实滚动/锚点测试，覆盖首屏历史先于/晚于 live、纯历史空态、顶部预插入及加载失败、用户上翻时 live 流和工具详情改变高度、底部追尾、开关历史独立页和输入焦点。已有「历史页替换主区并返回输入框」「空历史页内容区」测试保留原行为；数据字段改变时更新 fixture，不放松断言。见 `D/conversation_view.rs:1394,1536,1627,1676,1731–1767`。
- **实机交付门。** 先用 Windows 真机按已有卡片路径，发送含重复短消息和工具结果的一段对话 → 重启 → 看主线和历史页 → 向上读至少两页 → 发新回合 → 切回终端继续一轮 → 再切回会话。逐条记录预期、实际、截图与身份/状态证据。另测中文路径和输入法、鼠标滚轮/键盘、窄窗口、消息间距、折叠详情、读旧页过程中 live 连续到来，并与改前的可用性与输入响应对比。macOS 单独验收键盘、滚动和视觉。后续三家各测真实已落盘有内容的卡，agy 分开记录 load/resume，Codex 加 fork/祖先缺失。以上均为后续验收项。

## 风险、回退和未决问题

- **文件读到一半被改写、重命名或压缩。** DSH 按快照内展示顺序分页；如果无法维护原版本，报告缺口，保留已经显示的行，由用户重试。先验收常规 append 和完整帧读取，轮转不做自动跨版本拼接。解析只读、限记录数和字节数，避免窗口冻结。需要用真实长 DSH v4 记录确认首屏耗时及每卡索引开销。
- **Provider 能恢复，上一次末尾却没及时落盘。** 跨进程的主线只能恢复可验证的内容。先做对恢复边界、损坏与缺失的可见反馈。历史摘要不能证明已允许、成功执行或失败。DSH 的审批和工具结构化结果、Codex 的通用调用输出、Antigravity 的日志覆盖率仍需采样确认。Claude 特定 CLI 的完整 resume 帧仍需实机记录。
- **回退成本。** 运行时按 provider 是否已接入决定是否返回主动回放能力。若某个来源出现重复、慢读或错会话，撤下该来源的主动前段接入，保留现有 live 和旧历史入口；也可以单独停用主线自动读页，保留已通过验证的独立历史。方案无新增依赖、全局设置、历史迁移或 provider 文件写入。

## 我自己做的决定

- 在 Foreman 确认的范围内，用 B 配合 C。把首期 DSH 回放边界定在本次恢复可写之前，Ready 用来确认身份并投递，保留实时 generation 和 sequence 的既有语义。
- 首屏采用最近一页，向前按需加载。沿用现有响应预算作起点，条数与字节上限在实机验收时调整。
- DSH 首期呈现已解析的人/助手文本与有证据的工具结果摘要，省略现有预览未提供决定的历史审批。Antigravity 后续按本次开启方式选择唯一的旧段来源。
