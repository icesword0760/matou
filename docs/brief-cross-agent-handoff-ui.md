# 任务：加固交接抽取边界 + 落地原生 GPUI 底栏单一「交接 ↗」入口、交接浮层与缓存浮层瘦身（阶段 2）

## 目标

1. **后端收口加固**：修复阶段 1 `apps/native/runtime/src/context_guard/handoff.rs` 中大文件（>8MB）与活跃写入末尾半行 JSONL 会导致整文件判损坏的两个边界问题，并清理阶段 1 引入的 5 个编译警告；
2. **原生 GPUI 界面落地**：严格以已定稿的 `/Users/icesword/Documents/AIProjects/matou/docs/mockups/cross-agent-handoff.html` 为用户感知基准，在 `apps/native/desktop` 实现：
   - 底栏唯一独立入口 `交接 ↗`（不放卡片右上角，平时安静中性，上下文高/缓存已冷时自动暖色微亮）；
   - 点击底栏 `交接 ↗` 向上展开的轻量化 **「交接当前现场」浮层**（目标 Agent 4 选 1、可选补充交代输入框含中文 IME 支持、动态降级提示条、真实数据驱动的「会带走什么？」与「预览交接单」、动态文案主按钮与「仅复制交接单」）；
   - **缓存浮层彻底瘦身**（移除重复的「带摘要开新卡」「会带走什么？」按钮，冷缓存时仅留一行极淡文字引导）。

## 实际场景

用户在 Matou 原生桌面应用里并行跑 Claude Code、Codex、Antigravity、DSH：
- 卡片右上角保持干净，不堆额外按钮；
- 需要换 Agent 或换新卡时（哪怕缓存还热着、上下文才 38%），点底栏 `交接 ↗` 打开交接浮层，选目标 Agent（可选补一句交代、可选点开看「会带走什么？」和实时交接单预览），点主按钮即在右侧建一张目标 Agent 兄弟卡并自动喂入脱敏交接单，原卡完整留在左侧；
- 上下文告急或缓存变冷时，底栏 `交接 ↗` 自动微亮提醒；点开底栏「缓存」胶囊只看缓存数据与手动续温，干净清爽。

## 开发者意图

- 用户已正式拍板定稿 Mockup `/Users/icesword/Documents/AIProjects/matou/docs/mockups/cross-agent-handoff.html`；
- 明确要求：**不要双入口（卡片右上角不放），也不要把交接按钮放进缓存浮层，只在底栏保留唯一独立的 `交接 ↗` 入口**；
- 遵循 Matou 协作规则：体验优先、皮肤兼容、中英文双语与中文 IME 完整可用、无多余弹窗或假数据。

## 项目意图

- 项目：**码头（Matou）**，纯原生 Rust + GPUI + `libghostty-vt` 多 Agent 桌面工作台。
- 必读文件：
  - `/Users/icesword/Documents/AIProjects/matou/AGENTS.md`（用户体验优先、Mockup 是用户感知实现基准、命名卫生）；
  - `/Users/icesword/Documents/AIProjects/matou/docs/mockups/cross-agent-handoff.html`（本阶段唯一视觉与交互基准）；
  - `/Users/icesword/Documents/AIProjects/matou/apps/native/desktop/src/context_rescue_ui.rs`（现有缓存浮层与旧交接按钮）；
  - `/Users/icesword/Documents/AIProjects/matou/apps/native/desktop/src/footer_controls.rs`（底栏浮层 `FooterMenu`、锚定、键盘与 IME 文本输入模式）；
  - `/Users/icesword/Documents/AIProjects/matou/apps/native/desktop/src/workspace.rs`（`FooterSlot` 布局、触发器、弹出层挂载）；
  - `/Users/icesword/Documents/AIProjects/matou/apps/native/desktop/src/workspace_wiring.rs`（`request_context_rescue` / `request_session_handoff` 及结果回调）；
  - `/Users/icesword/Documents/AIProjects/matou/apps/native/runtime/src/context_guard/handoff.rs`（需加固大文件与半行容错）。

## 已经定下的决定（照做，不要改）

### 一、后端收口加固（`apps/native/runtime`）
1. **流式支持超大 transcript（解决长会话 15MB~35MB 误判损坏）**：
   - `handoff.rs` 不能把 >8MB 的文件直接判 `Err("read limit")`；
   - 改为流式逐行读取（对普通 JSONL 和 `.zstd` 均使用 `BufReader` 逐行读取，单行设保护上限如 512KB，超长单行跳过不崩溃，整文件读取只保存**首条有效用户请求** + 长度上限 `RECENT_TURNS` 的滑动窗口 `VecDeque` 与总轮数计数），内存占用恒定极小，支持几十 MB 的长会话无损抽取「原始目标 + 最近 6 轮」。
2. **活跃写入半行容错**：
   - 逐行解析 JSON 遇到个别不完整/损坏行（尤其是文件末尾正在写入的半行）时，**不直接整文件返回 `Err`**；跳过该行并在 `warnings` 中记一条提示（中文：`原厂记录末尾有未写完数据，已截取至上一稳定轮次` / 英文：`Incomplete trailing transcript data was skipped; truncated to the last stable turn.`）。仅当文件完全无法打开或全程未解析出任何可读轮次时，才标记 `unavailable = true`。
3. **清零阶段 1 引入的 5 个编译警告**：
   - 清理 `handoff.rs`（unused `BufRead`、unused `mut`）、`context_guard/mod.rs`（unused `mut markdown`）、`rescue.rs`（unused `start_git_snapshot`）、`owner.rs`（unused `build_handoff`）。

### 二、底栏单一入口与「交接当前现场」浮层（`apps/native/desktop`）
1. **底栏唯一入口 `交接 ↗`（`FooterSlot::Handoff` + 新增 `FooterMenu::Handoff`）**：
   - 只要当前聚焦会话是四家受管 Agent 之一（`claude-code` / `codex` / `antigravity` / `dsh`）且非只读，底栏显示 `交接 ↗` / `Handoff ↗`（普通 Shell 不显示）；
   - 放在缓存胶囊右侧、`Agents` 胶囊左侧（保持与底栏其他胶囊等高、同视觉重量；当当前 Agent 无缓存胶囊如 DSH 时，`交接 ↗` 依然正常显示且位置稳定）；
   - **两种视觉状态**：
     - 平时（常规状态）：中性淡色胶囊，复用皮肤底栏/浮层配色，安静不抢眼；
     - 提醒态（当 `ContextGuardHudView::from_live_hud` 提示上下文压力 `show_handoff_button` 为真，**或**缓存胶囊处于 `CacheDrop` 非 `None` 变冷态时）：自动切换为柔和暖色提醒样式（与皮肤兼容，保持对比度可读）；
   - 正在交接中（`context_rescue_requests` 含当前 session）时文案切为 `正在交接…` / `Handing off…` 且淡化防连点；
   - 点击底栏 `交接 ↗` 打开/关闭 `FooterMenu::Handoff` 浮层（锚定在底栏触发按钮上方，不遮挡底栏按钮本身）。
2. **「交接当前现场」浮层内容与交互（严格对齐定稿 Mockup）**：
   - 打开浮层时，自动向 runtime 发一次 `Command::GetSessionHandoffBrief { session_id, target_kind, supplement }` 拉取当前实时结构化数据（加载期间显示轻盈占位，不闪跳、不阻断选目标）；
   - **头部**：标题 `交接当前现场` / `Handoff session` + 副标签 `保留原卡 · 同目录` / `Keep original · Same folder` + 若 `redactionCount > 0` 显示绿色小徽章 `{n} 处已脱敏` / `{n} redacted` + 关闭按钮；
   - **来源摘要行**：源 Agent 色点 + 名称 + 轮次（如 `turnCount > 0` 显示 `{n} 轮`）+ 上下文占比（如有）；
   - **目标 Agent 4 选 1 胶囊**：顺序为 `Codex`、`Antigravity`、`DSH`、`Claude Code`（带四家柔和辨识色点：Claude `#d97757`、Codex `#10a37f`、Antigravity `#3a63e8`、DSH `#7c5cff`）；与源会话同家的那项下方带小字 `同家新卡` / `Same agent`。打开浮层时的默认选中规则：源为 `claude-code` 默认选 `codex`，源为其他三家默认选 `claude-code`。切换目标时刷新交接单预览与主按钮文案；
   - **一句话补充（可选）**：复用 `footer_controls.rs` 中已有的原生单行输入框组件（确保中文 IME、光标、退格、粘贴全部正常，且在 `footer_popover_handles_key` 中放行输入框键盘输入，`Esc` 仍可关闭浮层），placeholder：`可选：交代下一任先做什么（留空自动接续）` / `Optional: tell the next agent what to do first`；
   - **动态状态提示条**（仅命中时显示，保持简洁）：
     - 若 `sourceBusy || gitSnapshotTimedOut || transcriptUnavailable || !warnings.is_empty()`：琥珀色提示条，展示真实降级信息（如原卡仍在输出、Git 快照超时、transcript 未落盘等）；
     - 若 `redactionCount > 0`：绿色小提示条 `预检发现 {n} 处凭据，打包时已自动替换为 [REDACTED]`；
     - 若选中目标为 `dsh`（且无更紧急警告）：中性提示条 `本次交接完整带走当前现场；DSH 暂无原厂长期记忆`；
   - **可折叠「会带走什么？」**（默认折叠，点击展开）：沿用 Matou 既有 `会带走` / `会甩掉` / `不丢原卡` 三色徽章样式，正文用实时拉回来的 `includedTurns`、`modifiedFileCount`、`recentToolCount`、`estimatedChars` 渲染真实数据（例如格式化为 `6.2K`）；
   - **可折叠「预览交接单」**（默认折叠，点击展开）：展示真实脱敏后的 `brief.markdown`（用户若输入了补充交代，切换展开或点击刷新/实时拼接确保预览与最终发出一致），限制最大高度支持滚动，**不把底部主操作栏顶出浮层可视区域**；
   - **底部操作栏（固定在浮层底部不被滚走）**：
     - 主按钮（随选中目标动态文案）：`交给 Codex 接着干` / `交给 Antigravity 接着干` / `交给 DSH 接着干` / `开一张新 Claude Code 卡`（同家时用 `开一张新 {Agent} 卡`；英文 `Hand off to {Agent}` / `Start a new {Agent} card`）；点击后发送 `Command::RescueSessionWithHandoff { session_id, target_kind: Some(target), supplement }`，收起浮层并沿用现有的右侧建卡聚焦动画；
     - 次按钮：`仅复制交接单` / `Copy brief`（调用剪贴板写入当前含目标和补充交代的脱敏 Markdown，并弹 toast 确认）。
3. **缓存浮层彻底瘦身（`apps/native/desktop/src/context_rescue_ui.rs`）**：
   - 从 `cache_panel` 中彻底移除「带摘要开新卡」「会带走什么？」按钮、旧 `cache_compare` 与旧 `cache_pack_list` 展开区（同步清理不再使用的 dead code，避免编译警告）；
   - 保留本轮缓存标题/剩余时间、复用/新读/省下重读三卡、手动续温面板、缓存变化原因；
   - 仅当 `heat.drop != CacheDrop::None` 时，在底部追加一行极淡纯文字提示：`需要换新卡或换 Agent 时，点底栏「交接 ↗」` / `Use “Handoff ↗” in the footer to start a new card or switch agents.`（不放重复按钮）。
4. **保持既有皮肤兼容性与 `FooterMenu` 行为一致性**：
   - 切换活动会话、切画布、开设置或看板、点击外部遮罩或按 `Esc` 时，自动正确收起 `FooterMenu::Handoff`；
   - 兼容浅色、深色与自定义 `.matouskin` 皮肤配色变量（`popover_workspace_palette()` / `self.skin()`），无硬编码死白死黑背景。

## 范围

- 工作目录：`/Users/icesword/Documents/AIProjects/matou`
- 允许写的路径：
  - `apps/native/runtime/src/context_guard/**`、`apps/native/runtime/src/owner.rs`（后端大文件/半行修复、清 warning 与补测试）
  - `apps/native/desktop/src/**` 与 `apps/native/desktop/examples/**`（底栏入口、交接浮层、缓存浮层瘦身、探针与测试更新）
- 不能碰的：工作区所有已有未追踪文档、mockup 和 `问题.md` 等原样保留，禁止 `git stash` / `git reset`；禁止触碰 `~/.claude`、`~/.codex`、`~/.gemini`、`~/.dsh` 真实数据。
- 不做的事：不加卡片右上角交接按钮、不做二期“原厂联邦记忆”、不改版本号、不做打包发布、不做 git commit、不新增外部 crate 依赖。

## 必须先问的地方

- 仅当遇到与现有 GPUI 布局/输入法/既有功能产生实质产品冲突、需要用户做产品取舍时通过 `ask` 提问；常规组件拆分、宽度/高度细节、防抖策略直接参考定稿 Mockup 自主决策并写入「我自己做的决定」。

## 失败与边界情况

- 刚打开浮层但 runtime 尚未返回 `sessionHandoffBriefResult`：主按钮与复制按钮仍可安全等待或触发请求，不会因空 preview 崩溃；请求超时或失败时显示清晰错误提示，不永久卡死 `正在交接…` 状态；
- 用户快速在 4 个目标 Agent 间连续点击切换，或快速输入补充交代：用 `request_id` 丢弃过期回包，避免旧目标的预览覆盖新目标；
- 极窄窗口下，底栏 `FooterSlot::Handoff` 遵守既有底栏优先级排版，不会把底栏挤出窗口外，浮层自动钳制在视口内不被裁切；
- 复制到剪贴板时保证带入当前所选目标与补充交代，且 100% 经过脱敏。

## 关卡与交付物

- 共 1 关，完成后端加固 + 桌面端 GPUI 落地 + 全量测试更新并验证通过：
  1. 后端补测：超大（>8MB 合成流）JSONL 正常抽取出原始目标 + 最近 6 轮、末尾半行损坏 JSONL 正常保留前序轮次并出降级 warning；
  2. 桌面端测试/探针：覆盖底栏 `交接 ↗` 在四家 Agent 常驻、普通 Shell 隐藏、缓存冷/高上下文微亮、点击打开 `FooterMenu::Handoff` 选目标并提交跨家交接、缓存浮层不再含重复交接按钮。

## 验收（校验标准）

1. `cargo test --manifest-path apps/native/Cargo.toml -p matou-native-runtime rescue` 与 `handoff` 测试全绿且零新增编译警告；
2. `cargo test --manifest-path apps/native/Cargo.toml -p matou-native-desktop --lib`（以及受影响的 desktop 测试/examples）全绿；
3. `cargo check --manifest-path apps/native/Cargo.toml --workspace --tests` 全绿；
4. `pnpm check:identifiers` 退出码 0；
5. 汇报清楚列出改动文件、测试命令与结果、关键交互验证点及「我自己做的决定」。
