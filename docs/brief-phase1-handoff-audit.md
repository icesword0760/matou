# 任务：独立审查第 1 期「跨 Agent 确定性现场交接」实现（意图达成度、用户故事还原与真机风险审计）

## 目标

以**独立第三方审查者（绝非原实现者）**视角，全面审计第 1 期「跨 Agent 确定性现场交接」的全部实现改动，重点核验：**实现是否真正达成用户的原始目的与产品意图、用户故事是否完整闭环无偏离、四家原厂记录解析是否与真实落盘格式一致（而非仅对合成单测有效）、UI 交互是否对齐定稿 Mockup**。

产出完整审计报告至 `/Users/icesword/Documents/AIProjects/matou/docs/review-phase1-handoff-audit.md`。
严格遵守只读审查纪律：**不改任何产品代码，不改任何用户本地 Agent 数据，只输出基于证据的疑点清单（按阻塞/高/中/低分级）与核验表，不下「通过 / 不通过」总评。**

## 实际场景

用户在 Matou 原生工作台中并行使用四家编程 Agent（Claude Code、Codex、Antigravity、DSH）：
1. 在某家 Agent（例如 Claude Code）里深度工作 20~30 轮后，想要切换到另一家 Agent（例如 Codex / Antigravity / DSH）或开一张同家新卡接着干；
2. 平时缓存还热着、上下文才 38% 时，就能直接点底栏唯一的轻量 **`交接 ↗`** 入口；当上下文告急或缓存变冷时，这枚 `交接 ↗` 按钮自己微亮提醒；
3. 点开浮层后，可选目标 Agent、可选填一句给下一任的补充交代、可展开看真实数据驱动的「会带走什么？」和「预览交接单」、可仅复制或直接交接建卡；
4. 交接时由 Matou 按预算只读抽取原厂记录中的「原始目标 + 最近 6 轮对话脉络 + 改动文件 + 工具状态 + 原会话只读回查指针」，脱敏后自动送入右侧新建的目标 Agent 兄弟卡，左侧原卡完整不动；
5. 底栏缓存浮层彻底瘦身，只保留缓存数据与手动续温，不再放重复的交接按钮。

## 开发者意图

用户本次审查原话：
> “先让 codex 审核下第一期的实现，重要审核是否达成原始的目的和意图，避免产品的用户故事实现产生偏离”

结合完整讨论与已确认的产品原则：
- **核心痛点**：解决“干到一半换 Agent 时，靠临时默写文档会漏掉思路和前提”的问题；
- **核心红线**：零后台 LLM、宁缺毋滥、诚实降级（不假装完整、不塞噪音污染新 Agent 上下文）；
- **交互拍板**：不要双入口（卡片右上角不放），也不要把交接按钮放进缓存浮层，只在底栏保留唯一的独立入口 `交接 ↗`；
- **实现基准**：已定稿的 Mockup `/Users/icesword/Documents/AIProjects/matou/docs/mockups/cross-agent-handoff.html`。

## 项目意图

- 项目：**码头（Matou）**，Rust + GPUI + `libghostty-vt` 原生桌面多 Agent 工作台。
- 必读基准文件：
  - `/Users/icesword/Documents/AIProjects/matou/AGENTS.md`
  - `/Users/icesword/Documents/AIProjects/matou/docs/mockups/cross-agent-handoff.html`（用户已确认的交互与感知基准）
  - `/Users/icesword/Documents/AIProjects/matou/docs/review-cross-agent-memory.md`（前期独立复核已指出的风险与约束）
  - `/Users/icesword/Documents/AIProjects/matou/docs/brief-cross-agent-handoff-runtime.md` 与 `/Users/icesword/Documents/AIProjects/matou/docs/brief-cross-agent-handoff-ui.md`

## 已经定下的决定（照做，不要改）

1. **严格只读审计**：不得修改任何源码、配置、测试或用户本地 `~/.claude` / `~/.codex` / `~/.gemini` / `~/.dsh` 数据；
2. **保护隐私**：核对本机真实四家 transcript 落盘格式时，**只允许检查 JSON 顶层键名、字段路径结构、类型形状（schema shape）和编码方式**，严禁把用户的私有对话文本、项目机密、凭据或账号内容写入审查报告；
3. **只交疑点与证据，不下总评**：每条疑点必须附精确源码 `file:line`、实测 schema/结构对照证据、对用户故事的具体影响，以及明确的修正建议；同时对“核验未发现偏离的核心用户故事项”单列核验表并附证据，方便监工抽查。

## 原因与方案（本次重点审计范围与 7 大核查清单）

当前第 1 期全部代码改动位于 `git diff`（15 个已追踪文件）+ 新增文件 `apps/native/runtime/src/context_guard/handoff.rs`。请逐一深挖以下 7 个维度，专抓**“单测绿了但真机一跑就偏离意图或失灵”**的问题：

### 1. 四家原厂 transcript 定位与字段解析的真实性核验（最高优先级！）
- 逐家检查 `owner.rs` + `handoff.rs`：
  - **路径定位**：在真实运行 Matou 时，Claude Code、Codex、Antigravity、DSH 四家会话的 `transcript_path` 和 `provider_session_id` 是如何获取的？**是否四家在真实运行时都真的拿得到落盘路径，还是某家只靠测试注入才通、真机一跑其实总是 `None` / `transcriptUnavailable`？**
  - **JSON 结构真实匹配**：将 `handoff.rs` 中的 `visible_message(provider, row)` 与本机真实落盘的四家文件（仅只读检查最新样本的 JSON 键名/字段结构！）逐一比对：
    - **Claude Code**（`~/.claude/projects/*/*.jsonl`）：真实 `user` / `assistant` 行的 `type`、`message.role`、`message.content`（字符串 vs content blocks 数组）、`isMeta`、tool_result / 系统注入行是否被正确识别和过滤？会不会把 hook 注入或 tool_result 当成用户“原始目标”？
    - **Codex**（`~/.codex/sessions/**/*.jsonl` 或 rollout 路径）：真实 rollout 文件里的消息行结构与 `handoff.rs` 写的是否一致？系统提示词 / `developer_instructions` / `AGENTS.md` / `ENVIRONMENT_CONTEXT` 会不会被误当成“原始目标”？
    - **Antigravity**（`~/.gemini/antigravity-cli/brain/*/.system_generated/logs/transcript.jsonl`）：真实行的键名与结构是否匹配 `handoff.rs`（它写的是 `row["type"] == "USER_INPUT"` / `PLANNER_RESPONSE` 和 `row["content"]`——请实查本机真实 `transcript.jsonl` 的键名结构，看看是不是完全对不上！）？
    - **DSH**（`~/.dsh/sessions/*/*/session.v3.jsonl.zstd` 和 `v4`）：真实解压后的 JSON 行结构是否匹配 `user/message` / `assistant/message` + `row["data"]["content"]`？`v3` 和 `v4` 两种格式是否都兼容？

### 2. 用户故事端到端闭环检查
- 顺着完整操作路径核查代码：点底栏 `交接 ↗` → 浮层弹出并发起预览请求 → 切换目标 Agent → 输入补充交代 → 展开「会带走什么？」和「预览交接单」→ 点「交给 X 接着干」或「仅复制交接单」→ 创建目标兄弟卡 → 等待就绪 → 自动投喂交接单 → 聚焦新卡且源卡不变。
- 重点查：
  - **预览 vs 实际发送 vs 复制三者一致性**：用户在浮层填了补充交代、切了目标 Agent，点「预览交接单」看到的、点「仅复制交接单」复制到剪贴板的、点「交给 X 接着干」真正发给新卡的，三份内容是否完全一致？有没有“输入补充交代后没触发刷新导致复制或预览漏掉补充交代”的问题？
  - **跨家建卡与首条 Prompt 投喂**：把 Claude 交接给 Codex / Antigravity / DSH，以及反向交接时，新卡在 `create_rescue_sibling` + `RescuePrompt` 里的权限模式、工作目录/Worktree、执行环境（`execution_context_id`）、启动等待和首条 prompt 粘贴提交，有没有隐蔽断链？
  - **大段多行 Markdown 粘贴提交到四家终端的安全性**：新版交接单变长了（最高可达 14,000 字符、含大量换行和代码块），`RescuePrompt` 往四家终端发这么长的多行 Markdown，会不会触发中途回车误发、bracketed paste 截断或超出各家输入限制？

### 3. 定稿 Mockup 感知一致性核对
- 逐项对照 `docs/mockups/cross-agent-handoff.html` 与 `context_rescue_ui.rs` / `footer_controls.rs` / `workspace.rs`：
  - 卡片右上角是否真的零新增入口？
  - 底栏 `交接 ↗` 的槽位顺序（缓存胶囊右侧、`Agents` 左侧）、平时中性态 vs 高上下文/冷缓存暖色态、DSH 无缓存胶囊时是否不跳位、普通 Shell 是否隐藏、只读模式是否隐藏？
  - 浮层锚定位置（紧贴底栏按钮上方不遮挡按钮）、展开「会带走什么？」和「预览交接单」时底部主按钮是否固定不被顶出可视区？
  - 缓存浮层是否彻底瘦身（不再有重复交接按钮，冷态仅留一行淡字引导）？
  - 文案（中英文双语）、动态主按钮文案（跨家 vs 同家新卡）、降级/脱敏/DSH 提示条是否与 Mockup 意图一致？

### 4. “宁缺毋滥”与防污染检查
- 抽取出来的“原始目标”和“近期轮次”会不会混入系统注入提示（如 Matou SessionStart 注入的指令、`<SYSTEM_MESSAGE>`、tool_result、skill 正文），导致交接单充满垃圾污染新 Agent 上下文？
- 凭据脱敏是否漏掉某些字段（如 `cwd`、tool targets、`supplement`、transcript path）？`redactionCount` 统计是否准确（比如重复统计或漏统）？

### 5. 交互细节、焦点/IME 与异常恢复检查
- 补充交代单行输入框：中文 IME 组合输入、`Esc` 关浮层、`Enter` 行为、`Tab` 切换、退格、复制粘贴，有没有被 `footer_popover_handles_key` 或终端焦点抢走？
- 连续快速切目标 Agent、刚开浮层立刻点交接或复制、交接请求失败/超时/运行时断连，会不会出现按钮永久卡在 `正在交接…`、竞态覆盖或 panic？
- 分屏模式、看板模式、切会话/切画布时浮层清理与新卡聚焦是否正常？

### 6. 皮肤兼容性与已有功能回归风险
- 浅色、深色与自定义 `.matouskin` 皮肤下，底栏 `交接 ↗` 两态和交接浮层的配色、对比度、边界是否都走了皮肤体系且可读？
- 瘦身缓存浮层后，原有的缓存热/冷胶囊、手动续温、既有底栏自适应优先级折叠有没有被破坏？

### 7. 改动范围与洁净度核查
- 核查现有改动中是否有 dead code、隐藏 panic（如 `unwrap()` / UTF-8 切片边界）、过重阻塞主线程（比如在 UI 或主事件循环里同步读大文件导致界面卡顿！——**请特别检查 `session_handoff_brief_with_options` 是在哪个线程执行的，同步流式读 35MB JSONL 或解压 zstd 会不会阻塞 runtime 主循环！**）。

## 范围

- 工作目录：`/Users/icesword/Documents/AIProjects/matou`
- 允许写的路径：仅允许创建/覆盖 `/Users/icesword/Documents/AIProjects/matou/docs/review-phase1-handoff-audit.md`
- 不能碰的：工作区所有源码、测试、既有文档和 mockup 全部只读，禁止修改；用户主目录下 `~/.claude` / `~/.codex` / `~/.gemini` / `~/.dsh` 严格只读。
- 不做的事：不改代码、不跑破坏性命令、不写入用户隐私内容、不下「通过 / 不通过」总评。

## 必须先问的地方

- 本次为纯只读独立审计，无需中途提问，直接产出完整、尖锐、有证据的报告即可。

## 失败与边界情况

- 读取本机四家真实 transcript 样本验证 schema shape 时，只读抽样（如用 `python3` 只打印每行 JSON 的键名路径和值类型，**绝不打印或摘录正文文本**）；若某家文件被占锁或不存在，如实记录「未能在当前机器抽样核验」。

## 关卡与交付物

- 共 1 关，交付完整独立审查报告至：`/Users/icesword/Documents/AIProjects/matou/docs/review-phase1-handoff-audit.md`，结构包含：
  1. **用户故事与意图对齐核验表**（逐条对照原始目的、Mockup 基准与源码实现，标明对齐/部分偏离/明显偏离及 `file:line` 证据）；
  2. **四家原厂 transcript 真实格式与路径定位核验表**（逐家比对 `owner.rs` + `handoff.rs` 与本机真实落盘 JSON 键名结构，绝不泄密正文）；
  3. **疑点与缺陷清单**（按 阻塞 / 高 / 中 / 低 排序，每条含：问题现象、源码 `file:line`、违反了哪个用户故事/意图、用户真机下会遇到什么后果、具体修法建议）；
  4. **性能与阻塞风险核查**（重点评估流式读取大文件、Git 400ms 快照、多行长交接单粘贴对运行流畅度与可靠性的影响）；
  5. **我自己做的决定**。

## 验收（校验标准）

1. `/Users/icesword/Documents/AIProjects/matou/docs/review-phase1-handoff-audit.md` 已生成且覆盖上述全部 5 部分；
2. 每条疑点均有精准的源码 `file:line` 或只读 schema 实测证据，无隐私正文泄露；
3. 未修改任何源码或已有文件（除新增审查报告外 `git diff` 保持原样），且未擅自下“通过 / 不通过”总评。
