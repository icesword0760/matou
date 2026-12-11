# 第 1 期「跨 Agent 确定性现场交接」独立审计报告

审计对象是当前工作区中第 1 期交接实现的 15 个已追踪改动文件与新增 `apps/native/runtime/src/context_guard/handoff.rs`。审计基准是 `AGENTS.md`、`docs/mockups/cross-agent-handoff.html`、`docs/review-cross-agent-memory.md`、`docs/brief-cross-agent-handoff-runtime.md` 和 `docs/brief-cross-agent-handoff-ui.md`。

本报告只列证据、核验结果、疑点和修法建议，不给出整体通过或不通过结论。报告没有写入四家原厂 transcript 的对话正文、项目机密、凭据、账号内容或完整私有路径。

## 1. 用户故事与意图对齐核验表

| 用户故事 / 产品意图 | 对照证据 | 状态 | 真机影响或边界 |
|---|---|---|---|
| 只保留底栏唯一的 `交接 ↗` 入口 | Mockup `cross-agent-handoff.html:696,792-795`。生产代码在 `workspace.rs:22034-22051` 设置入口，`FooterSlot::DISPLAY_ORDER` 在 `workspace.rs:25702-25712` 将它放在缓存之后、Agents 之前。旧缓存操作在 `context_rescue_ui.rs` 中被移除 | 对齐 | 普通受管 Agent 显示入口。普通 Shell 和只读模式由 `workspace.rs:22035-22038` 隐藏 |
| 平时安静，中下文压力或缓存冷时微亮 | `workspace.rs:22039-22047` 根据 `show_handoff_button` 或 `CacheDrop` 传入提醒态。配色通过 `CacheTone::color` 和皮肤色板生成 | 部分对齐 | 状态逻辑已接上。没有真实浅色、深色、自定义皮肤的桌面截图验收，视觉对比度和窄窗口折叠仍待实机验证 |
| DSH 没有缓存胶囊时入口位置仍稳定 | 入口和缓存分别写入独立 `FooterSlot`，`workspace.rs:22009-22051` 没有把入口嵌套在缓存条件中 | 对齐 | 代码层满足。真实 DSH 底栏未打开验收 |
| 卡片右上角不增加第二入口 | 当前卡片渲染只保留 `render_handoff_source` 状态条，`context_rescue_ui.rs:173-243`。没有卡片右上角交接动作 | 对齐 | 没有发现双入口 |
| 点击后展开浮层，能选四家 Agent | `footer_controls.rs:591-628` 创建状态，`context_rescue_ui.rs:504-540` 以 Codex、Antigravity、DSH、Claude Code 顺序渲染目标 | 对齐 | 目标选择会清除 `brief` 并重新请求。用户快速切换时旧请求仍可能在 runtime 队列中堆积 |
| 补充交代支持中文 IME、退格、粘贴、Esc、Tab | 输入复用 `RenameInput`，`footer_controls.rs:601-617` 订阅变更，`footer_controls.rs:1705-1749` 放行 Tab 和聚焦输入 | 部分偏离 | `RenameInput` 的单行模式在 `rename_input.rs:312-329` 以 20 个 UTF-16 单元为上限，Mockup 输入框是 `maxlength=120`，见 `cross-agent-handoff.html:860-864`。Enter 发出 `Confirm`，交接状态没有订阅该事件。Esc 的真实传播和 IME 组合态尚未在桌面验收 |
| 展开「会带走什么？」和「预览交接单」时底部主按钮固定 | `context_rescue_ui.rs:475-482` 为正文设置滚动区，`context_rescue_ui.rs:756-800` 将主按钮放到固定底部区域 | 部分对齐 | 结构上有独立正文滚动区。没有真实窗口高度、长 Markdown、中文 IME 下的视觉验收。Mockup 还要求显示本地打包提示和只读脱敏状态，生产面板未完整复现，见 `cross-agent-handoff.html:913-927` |
| 预览、复制、实际发送内容一致 | 预览取 `brief.markdown`，见 `context_rescue_ui.rs:680-694`。实际发送重新读取当前补充交代，见 `context_rescue_ui.rs:703-724`。复制从旧 `markdown` 开始并自行追加补充，见 `context_rescue_ui.rs:729-749` | 明显偏离 | 复制路径把原始补充交代直接写进剪贴板，未走 runtime 脱敏。复制标题是 `## 补充交代`，runtime 标题是 `## 本次交接补充交代` / `## Handoff instructions`。用户会看到三份不同内容，且复制可能泄露凭据 |
| 原始目标、最近 6 轮、文件、工具、只读回查指针均为真实数据 | `handoff.rs:36-200`、`context_guard/mod.rs:593-684`、`host.rs:2691-2715` | 部分偏离 | 抽取器有预算和结构化字段。真实 Claude 样本存在未过滤的 `<task-notification>` 用户行，见第 2 节和疑点 H4。DSH v3 无法通过现有路径定位，Antigravity 有路径回退断链 |
| 源卡不动，右侧创建目标兄弟卡 | `owner.rs:1563-1596` 使用源卡 cwd 创建 sibling，`canvas.rs:314-329` 默认继承源 execution context，`host.rs:12089-12111` 创建后建立首条 prompt | 对齐 | 结构上保留源卡并复用 cwd、execution context。权限模式没有从源卡显式传入，见 M3 |
| 等目标终端就绪后自动投喂交接单 | `host_control.rs:788-915` 等待终端、读取 bracketed paste 状态并写入。`host.rs:8898-8927` 轮询送达结果 | 部分偏离 | 有 20 秒截止时间，见 `host_control.rs:826-830,848-865`。长启动或首条写入超过截止时间会转剪贴板回退。四家真实终端对 14K 长文本、非 bracketed paste 行为没有实机验证 |
| 交接异常时不会永久卡住 | UI 请求状态保存在 `HandoffMenu.brief_request`，见 `footer_controls.rs:40-49,669-717`。救援请求保存在 `context_rescue_requests`，见 `workspace_wiring.rs:2983-3010` | 明显偏离 | 预览请求无客户端超时。runtime 断连或响应丢失时，浮层会长期停留在无 brief 状态。实际交接请求只在收到结果时清除，见 `workspace_wiring.rs:3241-3276`，无超时回收 |
| 零后台 LLM，宁缺毋滥，诚实降级 | 抽取和 Markdown 都是确定性 Rust 逻辑，`handoff.rs:215-316` 流式读行，`context_guard/mod.rs:1029-1087` 写降级提示 | 部分对齐 | 没有发现后台 LLM 调用。transcript 读取仍在 runtime owner 调用链同步执行，长文件会阻塞其他 runtime 命令，见第 4 节 |
| 缓存浮层只保留缓存数据和手动续温 | `context_rescue_ui.rs:247-412` 保留缓存统计、续温和冷态引导，旧交接动作已删除 | 对齐 | 代码符合 Mockup `cross-agent-handoff.html:801-824`。真实视觉未验收 |

### 未发现明显偏离的核心项

- 入口没有回到卡片右上角，也没有重新塞进缓存浮层。
- 目标 Agent 顺序和同家新卡文案与 Mockup 基准一致，见 `context_rescue_ui.rs:504-540`、`697-727`。
- 源卡、工作目录和 execution context 的继承链存在，见 `owner.rs:1582-1595` 与 `canvas.rs:314-329`。
- source、target、transcript、turn、文件、工具、日志、降级和脱敏计数均已进入 runtime 返回 JSON，见 `host.rs:2691-2715`。
- `git diff --check` 与 `pnpm check:identifiers` 本轮均退出 0。没有运行 Cargo 构建或真实桌面操作，因此这两项不能替代产品行为验收。

## 2. 四家原厂 transcript 真实格式与路径定位核验表

本机抽样脚本只输出文件数量、JSON 顶层键、字段路径、值类型、行类型计数和压缩格式，没有输出任何正文。抽样时间为 2026-12-08。

| Provider | 本机 schema shape 证据 | 当前定位与解析 | 结论与风险 |
|---|---|---|---|
| Claude Code | 在 `~/.claude/projects/*/*.jsonl` 抽样。真实行包含 `type`、`message.role`、`message.content`、`isMeta`、`isSidechain`、`isCompactSummary` 等。`message.content` 同时出现 string 和 array。array item 形状包含 `text`、`thinking`、`tool_use`、`tool_result`、`image`。最新样本集合中有 `user`、`assistant`、`system` 等多种行类型 | 通过 `owner.rs:449-481` 从 hook 的 `transcript_path` 记住主文件。`handoff.rs:349-364` 按 `type` 和 `message.role` 识别，`366-379` 同时支持 string 和数组 | 主路径字段形状基本匹配。过滤只排除 `isMeta`、sidechain、compact summary、API error 和四个固定前缀，见 `handoff.rs:355-392`。真实抽样中出现 311 个包含 `<task-notification>` 的用户行，这类行没有 `isMeta` 或 `isCompactSummary` 标记，当前实现会把它们当近期用户轮次。另有 5 个 `<system-reminder>` 行，虽在样本中带 compact 标记，过滤依赖供应方标记而非正文规则 |
| Codex | 在 `~/.codex/sessions/**/*.jsonl` 抽样。真实顶层行类型包含 `event_msg`、`response_item`、`session_meta`、`turn_context`、`world_state`、`token_usage_record`。`response_item.payload` 是 object。`payload.type=message` 的行同时出现 developer、user、assistant 角色。消息 content 为 array，item 形状含 `type`、`text`，真实类型有 `input_text`、`output_text` | `codex_events::Run` 只在 rollout 被确认后保存路径，见 `codex_events.rs:160-231,268-277`。handoff 通过 `owner.rs:1521-1524` 读取 `run.transcript_path()`。`handoff.rs:337-348` 只收 `response_item`、`payload.type=message`、user/assistant | 解析形状匹配，developer/system 注入不会直接进入 visible_message。路径在 rollout 尚未确认或 hook 没带有效 transcript 时会是 `None`，交接只能降级。当前没有真实运行 Matou 后对四种启动时序逐一核对路径首次出现的时机 |
| Antigravity | 在 `~/.gemini/antigravity-cli/brain/*/.system_generated/logs/transcript.jsonl` 抽样。真实行类型包括 `USER_INPUT`、`PLANNER_RESPONSE`、`SYSTEM_MESSAGE`、`GENERIC`。`content` 是 string，`source` 是 string | hook 只把 `transcriptPath` 事件字段带入 `owner.rs:5614-5632` 的 `agy.transcript_path`。`handoff.rs:318-327` 识别 `USER_INPUT`、`PLANNER_RESPONSE`，也额外接受 `source=USER_EXPLICIT`、`source=MODEL` | 主要行形状匹配，但存在路径回退断链。HUD 轮询在 `owner.rs:5704-5742` 会根据 conversation ID 和 catalog root 拼出默认 transcript 路径。handoff 在 `owner.rs:1524-1527` 只读取 `agy.transcript_path`，没有使用同一回退路径。真实事件没有 `transcriptPath` 时，UI 能看到 HUD 已读文件，交接仍会标记 transcript unavailable |
| DSH | `~/.dsh/sessions` 中有 92 个 `session.v3.jsonl.zstd`、189 个 `session.v4.jsonl.zstd` 和 21 个未带版本的 `session.jsonl.zstd`。解压抽样的 v3/v4 行均是 JSONL，行类型含 `user/message`、`assistant/message`、`system/message`、`tool/call`、`tool/result` 等。`data.content` 是 array，item 形状含 `type`、`text` | handoff 在 `owner.rs:1528-1531` 通过 `default_session_root` 和 `transcript_for_session` 找路径。`handoff.rs:329-335` 识别 `user/message`、`assistant/message` | 字段形状匹配，但路径解析明确只接受 v4。`dsh_catalog.rs:788-801` 的 `find_transcript` 只检查 `session.v4.jsonl.zstd` 和未压缩 v4，v3 样本无法被 `transcript_for_session` 返回。若使用自定义 `dsh_session_root`，owner 已保存的配置在 `host.rs:4878-4883` 也没有被 `owner.rs:1528-1531` 使用，仍回到环境变量默认根目录 |

### 合成单测与真实样本的差异

`handoff.rs:467-518` 的四家 fixture 只覆盖了理想化的两行 user/assistant。它没有覆盖 Claude 的工具结果块、task notification、system 注入行，Codex developer 行，Antigravity SYSTEM_MESSAGE/GENERIC，DSH v3 resolver，也没有覆盖真实 237MB 级别 Claude 文件中的混合行比例。因此单测通过不能证明四家真机字段过滤已闭环。

## 3. 疑点与缺陷清单

### 阻塞级

本轮没有把任何单项证据升级为“所有用户均必然无法使用”的阻塞级结论。以下高风险项会使部分 provider 或关键路径降级、泄露或卡住。

### 高级

#### H1. DSH v3 transcript 永远无法进入交接脉络

- **现象**：本机存在 92 个 v3 压缩 transcript。resolver 只查 v4。
- **源码证据**：`apps/native/runtime/src/dsh_catalog.rs:788-801`；调用 `apps/native/runtime/src/owner.rs:1528-1531`。
- **违反的意图**：四家真实落盘格式兼容，DSH 也要带上当前原厂现场。
- **真机后果**：DSH v3 会生成 `transcriptUnavailable=true`，目标 Agent 只收到文件、工具和运行时观察，用户以为“完整带走当前现场”却缺少对话脉络。
- **修法建议**：resolver 明确支持 v3、v4 和未带版本的 legacy 文件，按目录内实际存在的稳定文件选择。增加 v3/v4 只读 fixture 和真实样本 shape 检查。

#### H2. Antigravity 有可用 transcript，但 handoff 路径可能仍为 None

- **现象**：HUD 轮询使用默认相对路径回退，handoff 只使用事件缓存的绝对路径。
- **源码证据**：`apps/native/runtime/src/owner.rs:5614-5632` 只在 `transcriptPath` 事件出现时保存。`owner.rs:5704-5742` 另有 fallback。`owner.rs:1524-1527` 没有复用 fallback。
- **违反的意图**：真实运行时四家都要尽可能拿到落盘路径，未落盘时才诚实降级。
- **真机后果**：同一张 Antigravity 卡的 HUD 已能读 transcript，交接浮层却显示未落盘，导致用户拿到不完整交接单。
- **修法建议**：将 catalog root、conversation ID 和相对 transcript path 的回退封装成单一函数，handoff 与 HUD 轮询共用。路径仍需保留现有 canonical root 安全校验。

#### H3. 大 transcript 解析在 runtime owner 线程同步执行

- **现象**：Git 快照放到线程，但 transcript 读取、zstd 解压、JSON 解析和 Markdown 拼接均在 owner 调用链内完成。
- **源码证据**：`apps/native/runtime/src/owner.rs:1478-1547` 在 owner 内调用 `build_handoff_with_options`。`handoff.rs:215-228` 虽逐行读取，仍会完整遍历文件。当前本机 Claude 最新样本约 237MB。
- **违反的意图**：交接不阻塞工作台，原卡仍可继续工作，宁缺毋滥而不制造主循环停顿。
- **真机后果**：点击浮层或切换目标时，runtime 可能长时间不处理其他 Agent 的输入、HUD 和窗口命令。大文件越大，阻塞越明显。逐行读取只降低峰值内存，不能消除等待。
- **修法建议**：把 transcript 抽取放到独立只读 worker，按 request ID 回传结果。owner 只负责快照状态和取消过期请求。UI 先显示轻量元数据，再异步替换 brief。

#### H4. Claude 真实 task notification 会污染近期轮次与原始目标计数

- **现象**：真实样本中抽到 311 个包含 `<task-notification>` 的 user 行，这些行没有 `isMeta` 或 compact 标记。`visible_message` 只按 role 和少量前缀过滤。
- **源码证据**：`apps/native/runtime/src/context_guard/handoff.rs:349-379`、`383-392`。`turn_count` 在 `83-105` 对每个可见 user 行计数。
- **违反的意图**：宁缺毋滥，交接单只放原始目标和最近关键对话，避免系统注入、工具噪音和技能正文污染下一任上下文。
- **真机后果**：后台任务通知可能占据最近 6 轮窗口，真正的用户决策和助手结论被挤掉。`turnCount` 也会被放大，用户看到的轮数和交接内容不一致。
- **修法建议**：按 Claude 行 metadata、content block 类型和已知注入包络组合过滤。至少把 task notification、system-reminder、tool_result、技能和 compact summary 作为独立类别排除。对过滤后的 user/assistant pair 做 fixture 和真实 shape 回归。

#### H5. “仅复制交接单”绕过脱敏，并与预览、实际发送不一致

- **现象**：复制从缓存的 `brief.markdown` 开始，读取输入框原文并直接追加。
- **源码证据**：`apps/native/desktop/src/context_rescue_ui.rs:729-749`。runtime 的 supplement 脱敏在 `apps/native/runtime/src/context_guard/mod.rs:587-591,1037-1045`。
- **违反的意图**：三种出口内容一致，补充交代和路径统一脱敏。
- **真机后果**：输入框中的 token、密码或私密路径可能只在复制路径泄露到系统剪贴板。复制内容的标题和位置也与预览及自动投喂不同。
- **修法建议**：复制只能使用 runtime 返回的最终 `brief.markdown`。补充交代变化后先等待对应 request ID 的新 brief，再允许复制。禁止前端自行拼 Markdown。

#### H6. 预览和交接请求没有超时回收

- **现象**：浮层 brief 请求只设置 `brief_request`，没有 deadline。救援请求只在 runtime 结果返回时从 `context_rescue_requests` 删除。
- **源码证据**：`footer_controls.rs:669-717`、`workspace_wiring.rs:2983-3010`、`workspace_wiring.rs:3241-3276`。
- **违反的意图**：请求失败、运行时断连和超时都要可恢复，按钮不能永久停留在“正在交接”。
- **真机后果**：runtime 重启、丢包或 owner 阻塞时，预览浮层没有 brief，主按钮保持禁用。实际交接入口可能长期显示“正在交接…”，同一源卡无法再次发起。
- **修法建议**：为 brief 和 rescue 分别设定 UI deadline。超时清除 request，显示可重试错误。runtime 端也应以 request ID 做取消或过期丢弃，避免旧请求覆盖新状态。

#### H7. `sourceBusy` 把所有存活终端都判成“仍在输出”

- **现象**：只要 worker 未结束且 shell 未结束就置 true。
- **源码证据**：`apps/native/runtime/src/owner.rs:1541-1544`。
- **违反的意图**：只有原卡正在活跃输出时，才提示“截取到上一稳定轮次”。
- **真机后果**：用户在空闲卡上打开交接，也会看到琥珀色活跃输出警告。警告与真实状态不符，削弱诚实降级提示的可信度。
- **修法建议**：使用 hook 的 work status、最近输出时间和 active tool 状态组合判断。空闲但进程存活应保持中性态。

### 中级

#### M1. 补充交代输入长度与定稿 Mockup 不一致

- **现象**：Mockup 允许 120 字符。生产复用 `RenameInput` 单行模式。
- **源码证据**：`docs/mockups/cross-agent-handoff.html:860-864`。`apps/native/desktop/src/rename_input.rs:312-329` 在非 document 模式按 20 个 UTF-16 单元裁剪。
- **违反的意图**：用户可留一句完整交代，中文 IME 输入不应被过早截断。
- **真机后果**：中文交代很快达到上限，用户看不到明确的“120”提示，却发现后续文字无法输入。交接单中的补充说明可能不完整。
- **修法建议**：为 handoff supplement 使用明确的 120 字符限制和计数提示，或给 `RenameInput` 增加受控最大长度参数。保持 IME 组合态按最终字符裁剪。

#### M2. 补充交代变化期间预览可能显示旧 brief

- **现象**：`Changed` 每次都发请求，但没有在请求发出时清空旧 `brief`。`can_submit` 只检查旧 markdown 是否存在。
- **源码证据**：`footer_controls.rs:610-617,669-717`、`context_rescue_ui.rs:700-728`。
- **违反的意图**：用户填写补充交代后，预览、复制和发送应对应当前输入。
- **真机后果**：用户刚输入新交代时，预览仍显示旧交接单，主按钮仍可点击。自动发送路径会重新构造新 brief，视觉预览与用户点击前看到的内容不同。
- **修法建议**：每次输入变化先清空 brief 并进入 loading，按最新 request ID 回填。主按钮和复制按钮只接受当前 generation 的结果。

#### M3. source permission mode 没有显式传入目标卡

- **现象**：`SessionSiblingProfile` 的 permission mode 传 None。
- **源码证据**：`apps/native/runtime/src/owner.rs:1582-1595`、`apps/native/core/src/hierarchy/canvas.rs:390-406`。
- **违反的意图**：交接新卡应明确继承或选择合适的权限模式、工作目录和执行环境。
- **真机后果**：目标 Agent 可能按自己的默认权限启动。跨家交接时，用户没有在浮层中看到权限变化，自动投喂可能遇到额外审批或权限不足。
- **修法建议**：产品先明确“继承源卡”还是“使用目标 Agent 默认”。将选择写入结构化结果和目标卡创建记录，并为四家分别做真实启动验证。

#### M4. DSH 自定义 session root 可能被忽略

- **现象**：owner 已保存 wiring 注入的 `dsh_session_root`，handoff 却调用无参数的 `default_session_root`。
- **源码证据**：`apps/native/runtime/src/host.rs:4878-4883`、`apps/native/runtime/src/owner.rs:1528-1531`、`apps/native/runtime/src/dsh_catalog.rs:97-108`。
- **违反的意图**：路径定位应与当前 Matou 实际启动环境和 catalog 使用同一根目录。
- **真机后果**：使用自定义 DSH_HOME 或测试隔离根时，目录扫描可能落到另一份默认数据，交接报告成 transcript unavailable。
- **修法建议**：从 owner 使用的 `dsh_session_root` 传给 handoff。统一路径根来源，避免一个功能读 fixture、另一个功能读环境变量。

#### M5. 长交接单以一次终端 body 写入，四家真实输入上限未验证

- **现象**：`RescuePrompt` 将清洗后的整段 Markdown 一次放入 `InputStep::Body`。bracketed paste 只按当前终端模式选择，非 bracketed 模式把换行替换为 `⏎` 文本。
- **源码证据**：`apps/native/runtime/src/host_control.rs:873-928`，尤其 `917-927`。
- **违反的意图**：最高约 14,000 字符的交接单应可靠送入四家终端，不能中途提交或截断。
- **真机后果**：终端实现、输入缓冲或 provider 启动阶段不接受长 paste 时，交接可能回退剪贴板或出现不完整首条 prompt。非 bracketed 模式的 Markdown 换行结构也会丢失。
- **修法建议**：对四家真实终端分别做 14K、多行、代码块、中文和 IME 场景实测。必要时分块写入并在最终 Enter 前等待输入回显和长度确认。

#### M6. 创建 sibling 后才创建 RescuePrompt，后续失败会留下残卡

- **现象**：`start_context_rescue` 先调用 `owner.create_rescue_sibling`，随后才调用 `RescuePrompt::new`。
- **源码证据**：`apps/native/runtime/src/host.rs:12099-12111`。
- **违反的意图**：目标不可用或参数错误时不创建残缺空白卡片。
- **真机后果**：控制存储写入失败、prompt receipt 冲突或其他初始化错误时，目标兄弟卡可能已经落盘，但 UI 收到的是错误。
- **修法建议**：先完成可失败的 prompt receipt 预检或建立可回滚事务。若后续失败，明确归档或回滚新卡并保留可重试状态。

### 低级

#### L1. 脱敏计数可能重复计算 transcript path

- **现象**：`build_handoff_with_options` 先脱敏 `options.transcript_path`，`handoff::extract` 又对同一路径脱敏并返回计数。
- **源码证据**：`apps/native/runtime/src/context_guard/mod.rs:582-599,653-656,671-682`、`handoff.rs:43-47`。
- **违反的意图**：`redactionCount` 应准确反映最终交接单发生的替换次数。
- **真机后果**：私密路径恰好含自定义 secret 时，徽章数量可能大于最终文本替换数量。
- **修法建议**：路径只在一个层级脱敏并计数，最终 Markdown 做一次统一校验。

#### L2. 生产浮层缺少 Mockup 的部分感知细节

- **现象**：Mockup 有 `matou://handoff/...` 回查指针头、`只读 · 脱敏后` 状态、`打包在本地完成，不调用模型` 脚注和分步打包状态，见 `cross-agent-handoff.html:904-927`。生产只渲染 Markdown、统计和按钮，见 `context_rescue_ui.rs:648-800`。
- **违反的意图**：让用户明确知道内容来源、脱敏状态和本地确定性打包状态。
- **真机后果**：用户仍能操作，但对“为什么正在加载、是否调用模型、回查指针是什么”的感知弱于定稿基准。
- **修法建议**：补上真实字段驱动的 pointer、脱敏 chip、本地打包说明和加载状态，不引入假数据。

#### L3. 窄窗口下 handoff 可能和 Agents 一起被丢弃

- **现象**：`fit_footer_primary` 按 `DISPLAY_ORDER` 遇到第一个放不下的 slot 就停止，见 `workspace.rs:25717-25749`。handoff 位于 Cache 后、Agents 前，见 `25702-25712`。
- **违反的意图**：独立入口应保持稳定，既有底栏自适应不应意外吞掉入口。
- **真机后果**：窄窗口、长模型名或同时显示配额时，入口可能消失，用户只能先调整布局才能交接。
- **修法建议**：为 handoff 设定与缓存标记相同的保留优先级，或在窄布局提供稳定图标态。补充真实窗口宽度验收。

## 4. 性能与阻塞风险核查

### Transcript 流式读取

`handoff.rs:215-316` 已避免一次性把整个文件读进内存，单行保护为 512KB，并对末尾半行和坏行做降级。这个方向符合长会话边界要求。当前问题是调用线程。`owner.rs:1478-1547` 在 runtime owner 处理命令时同步调用抽取，流式读取仍会遍历完整文件。实机样本中存在约 237MB Claude JSONL。交接请求期间会延迟同一 runtime 的输入、HUD、窗口状态和其他会话命令。

建议把抽取拆为只读后台任务，返回 request ID、文件 stamp、结果和 warning。源文件变化或请求过期时丢弃旧结果。owner 线程保留 400ms Git 快照语义与状态快照，避免把 IO 责任重新放回主循环。

### Git 400ms 快照

`rescue.rs:42-51` 把 Git 查询放进 `context-handoff-git` 线程，`owner.rs:1489-1493` 在 owner 上最多等待 400ms。这避免无限等待，但一次交接仍可能占用 owner 400ms。超时只标记 `gitSnapshotTimedOut` 并保留运行时记录，语义正确。应在真实大型仓库、Git 锁和多个并发交接下测量 UI 反馈，不把 400ms 等待与 transcript 读取叠加到同一同步命令里。

### 长 Markdown 粘贴

`host_control.rs:917-927` 对控制字符做清洗，bracketed paste 以一整个 body 写入，非 bracketed 模式把换行替换为可见符号。这个实现避免了把每个 Markdown 换行当成 Enter，却没有证明四家终端对一次 14K body 的缓冲、回显、截断和 provider 输入限制。`RescuePrompt` 的 20 秒期限见 `host_control.rs:826-830`，长启动和写入会触发 clipboard fallback。该行为需要四家真实终端的 release-shaped 验收。

### 预览请求风暴

补充交代每次 `Changed` 都调用 `request_footer_handoff_brief`，见 `footer_controls.rs:610-617`。中文 IME 组合、快速粘贴和连续切换目标会在 runtime 形成多个同步 transcript 读取请求。旧结果虽通过 request ID 匹配避免直接覆盖，但旧工作仍可能占用 owner。应采用短 debounce、generation 取消和异步抽取。

## 5. 我自己做的决定

1. 将当前工作区中与本任务无关的未跟踪文档、mockup、生成目录和既有 `问题.md` 视为任务开始前状态，没有清理、暂存、回滚、覆盖或纳入报告。
2. 遵守只读审查纪律。四家 transcript 只检查文件计数、压缩格式、JSON 顶层键、字段路径、值类型和行类型计数，没有把正文或私有路径写入报告。
3. 将真实样本中观察到的 `<task-notification>` 作为结构过滤证据记录，因为它是决定是否污染交接内容的行类别标记，没有摘录其正文。
4. 将没有运行 Cargo 构建、没有启动真实桌面和没有操作真实四家终端明确记录为验证边界。`git diff --check` 和 `pnpm check:identifiers` 已运行并退出 0，但它们不替代功能和视觉验收。
5. 对于权限模式继承、四家长输入限制、IME Esc/Enter 传播和自定义皮肤对比度，保留为带源码证据的待实机核验项，没有把推测写成已复现故障。
6. 没有修改产品代码、配置、测试、既有文档或用户本地 Agent 数据，没有提交、推送、打包或发布。

