# 会话卡片内部 DSH 桌面端样式对照

日期：2026-12-10
分支：`feat/ui-session-01`
范围：只对齐 Matou 原生桌面「会话卡片内部」的组件样式；不改审批、提问、工具详情、历史分页、滚动锚点、输入焦点、草稿与模式切换的行为。

## 基准来源

| 来源 | 路径 | 用途 |
| --- | --- | --- |
| DSH 消息列/滚动区 | `dsh-client-ui-chat/src/client/chat/ChatView.module.css` | 列宽、居中、滚动 padding、块间距 |
| DSH 用户气泡 | `dsh-client-ui-chat/src/client/chat/MessageItem.module.css`、打包 CSS `._bubble_1sgyj_1` | 气泡尺寸、最大宽度、圆角、内边距 |
| DSH 用户操作行 | `dsh-client-ui-chat/src/client/chat/MessageIconActions.module.css` | 时间/复制行 28px、13px 三级灰 |
| DSH 助手正文 | `dsh-client-ui-chat/src/client/chat/AssistantMarkdown.module.css` | 14/24、块间距 16、颜色 |
| DSH 工具行 | `dsh-client-ui-tool/src/client/tool/components/ToolRow.module.css`、`ToolDetails.module.css` | 24px 摘要行、展开体 16px 圆角 |
| DSH 审批卡 | `dsh-client-ui-approval/src/client/ApprovalPanel.module.css` | 20px 圆角、警示条、操作区 |
| DSH 输入卡 | `dsh-client-ui-conversation/src/client/skeleton/InputBar.module.css` | 28px 圆角、白底、soft 阴影、12px 内部间距 |
| DSH 统计 pill | `dsh-client-ui-chat/src/client/chat/StatsPills.module.css` | 12px、三级灰、8px 圆角、透明底 |
| DSH token | `dsh-client-ui-theme/src/styles/design-platform.css`、`gradient-shadow-text.css`、`base.css` | 浅/深色文字、边框、背景、圆角、阴影 |
| Matou 现状 | `apps/native/desktop/src/conversation_view.rs`、`conversation_view/replay.rs`、`conversation_input.rs`、`conversation_cards.rs`、`conversation_skin.rs`、`skin_engine.rs` | 当前实现 |

## 组件 → DSH 源码位置 → 当前值 → 目标值

### 1. 消息列与滚动区

| 项 | DSH 源码位置 | Matou 当前值 | 目标值 |
| --- | --- | --- | --- |
| 内容列最大宽度 | `ChatView.module.css` `.column { max-width: var(--dsh-chat-content-width) }`，交接基准 748 | 无列容器，行直接铺满卡片 | 748px，水平居中 |
| 滚动区左右留白 | `ChatView.module.css` `.scroll { padding: 16px calc(clearance + 16px) }` | 行 `px(12)` | 列外 16px；窄卡片时按可用宽度收缩 |
| 滚动区上下留白 | 同上 `16px` | 行 `py(6)` | 首尾 16px，消息块之间 16px |
| 消息块间距 | `ChatView.module.css` flow gap 12/16，正文块 16 | 行上下各 6 → 12 | 16px |
| 列背景 | `--dsw-alias-bg-base` 浅 `#FFFFFF` / 深 `#151517` | 皮肤 Document 背景 | 皮肤 Document 背景（内置皮肤映射到 DSH 值） |

### 2. 用户消息

| 项 | DSH 源码位置 | Matou 当前值 | 目标值 |
| --- | --- | --- | --- |
| 对齐 | `MessageItem.module.css` `.userRow { align-items: flex-end }` | 右对齐 | 右对齐 |
| 最大宽度 | `MessageItem.module.css` `.userStack { max-width: min(748 * 0.702, 82%) }` | `max_w(relative(0.9))` | `max_w(relative(0.702))` |
| 背景 | `--dsw-specific-bubble`，浅 `rgb(237,243,254)` / 深 `rgb(44,44,46)` | `colors.accent_soft`（皮肤派生，非固定浅蓝） | 内置浅/深皮肤用 DSH 精确值；其他皮肤从 accent + background 派生淡色 |
| 圆角 | `--dsw-radius-xl` = 20px | `colors.radius_md`（内置 10px） | 20px |
| 内边距 | `padding: 10px 16px` | `10px 8px` | `10px 16px` |
| 字号/行高 | `font-size: 14px; line-height: 22px` | 继承 13/20 | 14/22 |
| 换行 | `white-space: pre-wrap; word-break: break-word` | 普通文本换行 | 保留换行、任意位置断行 |
| 时间/复制行 | `MessageIconActions.module.css`：13px 三级灰、28px 行、复制 15px、间距 8 | 无时间数据；无复制行 | **不造数据**。时间/复制只在数据存在时显示；本轮不加假时间或假复制按钮 |
| 用户文本渲染 | `UserContent.tsx` 使用 `UserMessageBubble` | 普通 `conversation_text` | 保持普通文本渲染（不改选择行为） |

### 3. 助手正文

| 项 | DSH 源码位置 | Matou 当前值 | 目标值 |
| --- | --- | --- | --- |
| 逐条角色标签 | DSH 的 assistant 节点没有「助手」标签（截图与 `AssistantNodeView` 一致） | `assistant_row` 固定显示「助手」/「助手 · 正在回复」11px | 不显示角色标签；流式状态不新增文字标签 |
| 正文字号/行高 | `AssistantMarkdown.module.css` `.root { font-size: 14px; line-height: 24px }` | 根容器 13/20 | 14/24 |
| 文字颜色 | `--dsw-alias-label-primary` 浅 `#0F1115` / 深 `#F9FAFB` | 皮肤 Document `text` | 内置皮肤用 DSH 值；其他皮肤用可读主文字色 |
| 块间距 | `.body { gap: 16px }`；Markdown `p` margin 16 | `paragraph_gap(rems(0.35))` ≈ 5.6px | `paragraph_gap(rems(1.0))` = 16px |
| 标题阶梯 | `gradient-shadow-text.css` h1 21/30、h2 19/28、h3 18/26，700 | 组件默认阶梯 | 以 14px 为 base 的 21/19/18 阶梯 |
| 列表 | `ul/ol` margin 16、padding-left 18、li 间距 6 | 组件默认 | 保持组件默认，依赖 16px 段落节奏 |
| 行内代码 | `--dsw-alias-markdown-inline-code`、0.5px 边框、4px 圆角 | 主题默认 | 主题默认色 + 4px 圆角（由皮肤派生） |
| 代码块 | `--dsw-alias-markdown-code-block` 浅 `#F9FAFB` / 深 `#1B1B1C`、16px 圆角 | 皮肤 `surface_sunken` + `radius_sm` | 皮肤 code 背景 + 16px 圆角 |
| 表格 | `th/td` padding 10/16、发丝线 | 组件默认 | 保持组件默认，不实现 breakout（Matou 卡片宽度有限） |
| 链接 | `--dsw-alias-link` 浅 `#4176E6` / 深 `#7AAAFF` | 主题 link | 使用皮肤 accent/link |

### 4. 工具卡与审批/提问卡

| 项 | DSH 源码位置 | Matou 当前值 | 目标值 |
| --- | --- | --- | --- |
| 工具摘要行高度 | `ToolRow.module.css` 24px 单行；13/24 标题与摘要 | `framed_panel`：9px padding、6px gap、1px 边框 | 24px 摘要行，无外框；13/24 标题/摘要 |
| 工具图标/状态 | `ToolRow` leading 16px + 状态点 | 无图标，状态文字 11px | 保留现有状态语义；状态文字 12px 三级灰，行高 24 |
| 工具展开/收起 | `DisclosureRow` 行点击 + `aria-expanded` | 右侧「详情/收起」按钮 | 保留按钮与行为；按钮改为 12px 三级灰文本/小图标位，行本身仍可展开 |
| 工具展开体 | `ToolDetails.module.css` / `ioCard`：16px 圆角、0.5px l1 边框、code 背景、12/16 padding、11/16 等宽 | 11px 等宽、最大 180px、无独立卡片 | 16px 圆角、code 背景、1px l1 边框、12/16 padding、11/16 等宽、最大 260px |
| 审批卡圆角/边框 | `ApprovalPanel.module.css` `.card`：20px 圆角、1px warn-secondary 边框、soft shadow | `framed_panel`：8px 圆角、普通边框 | 20px 圆角、warn-secondary 边框、soft shadow |
| 审批警示条 | `.strip`：10/16 padding、warn-tertiary 底、warn-primary 字、13/18 | 无独立警示条 | 警示条 + 正文分层 |
| 审批标题/正文 | `.headline` 15/24 500；`.description` 13/20 | 标题 semibold 13；正文 12 | 15/24 500；13/20 |
| 审批操作区 | `.actionRow` 右对齐、gap 8、padding 14/16 | 顶部 6px 分隔线 + 左对齐按钮 | 右对齐、gap 8、14/16 padding；保留按钮可用性与键盘操作 |
| 提问卡 | 复用同一 request 面板家族；选项按钮 13/20、28px 行 | framed panel + small buttons | 同一 20px 面板、警示条、13/20 选项与操作区 |

> 说明：DSH 的普通工具调用是「无边框 disclosure 行」，而工具结果详情是有底色的详情卡。Matou 当前把两者都画成带框面板。本轮把摘要行改为 disclosure 行，展开体改为有底色的详情卡，保持「详情/收起」行为不变。

### 5. 输入区

| 项 | DSH 源码位置 | Matou 当前值 | 目标值 |
| --- | --- | --- | --- |
| 卡片宽度 | `InputBar.module.css` `max-width: chat + 32px` | 贴卡片左右 10px | 最大 780px，随可用宽度收缩，水平居中 |
| 圆角 | `--dsw-radius-panel` = 28px | `colors.radius_sm`（6px） | 28px |
| 背景 | `--dsw-specific-input-major` 浅 `#FFFFFF` / 深 `#2C2C2E` | `colors.input_bg`（皮肤 sunken） | 内置皮肤用 DSH 精确值；其他皮肤用 `surface_elevated` |
| 描边 | `--dsw-elevation-stroke-color: border-l2` 0.5px | 1px `input_border` | 1px 近似 0.5px 发丝，颜色 l2 |
| 阴影 | `--dsw-elevation-soft`：0.5px 描边 + 4/16 3% + 0/24 3% | 无 | 两层柔和阴影 |
| 顶部留白 | `padding-top: 8px` | 卡片无顶部概念，固定高 57 | 8px |
| 内部间距 | `gap: 12px` | 6px | 12px |
| textarea | 最小高 36、padding 4/8/0/14、14/24 | 固定卡片高 57，编辑器 13/20.8 | 最小高 36、文本区 14/24，内部 4/14/8 |
| 底部一行 | `.row`：左 tools/modes，右 model + 34px 圆形发送；padding 2/8/6 | 提示文字 + 文本「发送」按钮 | 左侧 12/18 提示/状态，右侧停止/恢复/34px 圆形发送 |
| 发送按钮 | 34px 圆形、`--dsw-alias-button-info-fill` 浅 `#4176E6` / 深 `#7AAAFF`、白箭头、禁用 0.4 | 文本按钮，primary 背景 | 34px 圆形、白 ↑、禁用 0.4；debug selector 与点击行为不变 |
| 占位符 | `--dsw-alias-label-caption` 14/24，inset 4/8/auto/14 | 11px muted，left 9 top 8 | 14/24 caption，left 14 top 4 |
| 停止/恢复 | DSH 工具栏 28px 控件、13/20 | small button | 28px 高、13/20、边框 l3 |
| 附件/工作区/模型 | DSH 底部有 attach/workspace/model | Matou 无对应数据与入口 | **不造控件**；仅保留 Matou 已有提示、停止、恢复、发送 |

### 6. 底部统计

| 项 | DSH 源码位置 | Matou 当前值 | 目标值 |
| --- | --- | --- | --- |
| pill 字号/行高 | `StatsPills.module.css` 12px / 20px | 无 | 12/20 |
| 颜色 | `--dsw-alias-label-tertiary` | 无 | 内置浅 `#81858C` / 深 `#ADB2B8`；其他皮肤 muted |
| 圆角 | `--dsw-radius-sm` = 8px | 无 | 8px |
| 内边距 | `padding: 1px 8px` | 无 | 1px 8px |
| 背景 | 透明；hover 才 `interactive-bg-hover` | 无 | 透明静态；hover 浅底 |
| 数据 | DSH 有轮次/步数/token/缓存/上下文 | runtime 会收到 `UsageUpdated { input_tokens, output_tokens }`，Timeline 未保存 | 仅展示实际收到的 token 合计（`N tok`）；轮次/步数/缓存/上下文无数据，不造数据 |

### 7. 颜色、圆角、滚动条

| token | DSH 浅色 | DSH 深色 | Matou 映射 |
| --- | --- | --- | --- |
| label primary | `#0F1115` | `#F9FAFB` | 内置皮肤精确值；其他皮肤 `palette.text` |
| label secondary | `#61666B` | `#CFD3D6` | 内置精确；其他皮肤 `palette.muted` |
| label tertiary | `#81858C` | `#ADB2B8` | 内置精确；其他皮肤 muted 提亮/压暗派生 |
| label caption | `#ADB2B8` | `#81858C` | 内置精确；其他皮肤 muted 混合背景 |
| border l1 | `rgba(0,0,0,.04)` | `rgba(255,255,255,.06)` | 皮肤 border 降低透明度 |
| border l2 | `rgba(0,0,0,.10)` | `rgba(255,255,255,.12)` | 皮肤 border |
| border l3 | `rgba(0,0,0,.12)` | `rgba(255,255,255,.16)` | 皮肤 border_strong |
| hover | `rgba(38,49,72,.06)` | `rgba(255,255,255,.08)` | 皮肤 hover_bg |
| radius xs/sm/md/lg/xl/panel | 4/8/12/16/20/28 | 同左 | 会话内固定 DSH 阶梯；皮肤原有 radius 不删 |
| code block | `#F9FAFB` | `#1B1B1C` | 内置精确；其他皮肤 `surface_sunken` |
| 滚动条 | 细、仅 hover 加深 | 同左 | `ScrollbarShow::Always` 改为 hover/自动显示，thumb 用皮肤 muted 低透明 |

## 实现约束与不变量

- 行为不变：审批/提问按钮的 id、debug selector、键盘操作、提交状态、错误文案、焦点逻辑、历史分页、滚动锚点、草稿同步、模式切换全部保持。
- 不新增依赖；不引入 DSH 的侧栏、顶部标签、窗口外框、会话列表。
- 内置 Light/Dark 使用 DSH 精确色；自定义皮肤从 `SurfaceRolePalette` 派生同一套层级，不硬编码成只适配浅色。
- 没有数据的时间、复制、缓存、上下文、附件、工作区、模型控件不创建假数据/假入口。
- 不宣称真机/视觉验收通过；最终同宽截图由监工复核。

## 待视觉复核项

1. 748px 列宽在 Matou 卡片较窄时的实际观感（是否过窄/居中留白是否合适）。
2. 用户气泡浅蓝在自定义皮肤上的派生色是否足够接近 DSH 的轻柔感。
3. 工具 disclosure 行与展开详情卡的层级是否与 DSH 一致，尤其是长输出滚动。
4. 输入卡 28px 圆角 + soft 阴影在 Matou 卡片边缘是否被裁剪。
5. 12px 统计 pill 与输入卡底部提示同排时的视觉密度。
6. 深色皮肤下边框和气泡的对比度。
7. 滚动条 hover 显隐在 GPUI 中的实际手感（当前仅能配置显示策略）。

## 实现说明（本轮已落地）

### 新增样式层

- 新增 `apps/native/desktop/src/conversation_style.rs`，把会话卡片内部的颜色、字号、行高、圆角、间距、阴影集中为 `ConversationStyle`。
- 内置 Light/Dark 皮肤使用 DSH 精确值；自定义皮肤从 `SurfaceRolePalette` 派生（用户气泡 = accent 8% 混入背景，输入卡 = `surface_elevated`，代码底 = `surface_sunken`，三级灰用 muted 与背景混合）。
- 新增 3 个单元测试：内置浅色、内置深色、自定义皮肤派生与对比度。

### 消息列与消息

- `conversation_view.rs` 新增 `message_row` / `message_column`：每行 16px 侧向留白、8px 上下留白（相邻行合计 16px），内容列 `max_w(748)` 并水平居中。
- 用户气泡：最大宽度 70.2% 列宽、20px 圆角、10/16 内边距、14/22 正文、内置浅色 `#EDF3FE`。
- 助手正文：移除逐条「助手」标签，正文 14/24；Markdown 段落间距 16px，标题阶梯 21/19/18，代码块 16px 圆角、16px 内边距。
- 历史消息行复用同一套列宽、行距、气泡和正文样式；面板式历史仍保留原有标签卡。

### 工具与请求卡

- 工具摘要改为 24px disclosure 行：16px 图标位、13/24 名称、状态点、12px 状态与摘要、右侧「详情/收起」。
- 工具展开体：左缩进 22px、16px 圆角、l1 发丝边框、code 背景、12/16 内边距、11/16 等宽、最大高 260px。
- 审批/提问卡：20px 圆角、warn-secondary 1px 边框、浅色 soft 阴影、warn-tertiary 警示条（10/16，13/18）、正文 12/16、标题 15/24 500、操作区右对齐 14/16。按钮高度 28px。所有既有 id、debug selector、键盘操作、焦点与提交状态保持。

### 输入区与统计

- 输入卡：最大宽 780px、28px 圆角、内置浅色白底 / 深色 `#2C2C2E`、l2 描边、两层 soft 阴影、顶部 8px、内部间距 12px。
- textarea：通过 `RenameInput::set_document_typography` 在会话输入中启用 14/24；其他文档输入保持原 13/20.8。
- 底部行：左侧 12/18 状态/提示，右侧 28px 停止/恢复和 34px 圆形发送；发送填充 `#4176E6`（深色 `#7AAAFF`）、白色 ↑、禁用 0.4。
- 统计：仅在 runtime 实际发出 `UsageUpdated` 后显示 `N tok`（≥1000 显示一位小数 K），12/20、三级灰、8px 圆角、1/8 内边距、透明底、hover 浅底。轮次/步数/缓存/上下文无数据，不展示。
- 滚动条从 `Always` 改为 `Hover`，不再常驻。

### 自检结果

- `cargo test --manifest-path apps/native/Cargo.toml -p matou-native-desktop --offline --locked`：`608 passed; 0 failed; 4 ignored`（本轮新增 6 个测试：3 个样式 token、1 个发送按钮/输入卡宽度、1 个用户气泡宽度、1 个 token 标签）。
- `pnpm check:identifiers`：通过。
- 变更文件：`conversation_style.rs`（新增）、`conversation_view.rs`、`conversation_view/replay.rs`、`conversation_input.rs`、`conversation_cards.rs`、`conversation_skin.rs`、`rename_input.rs`、`lib.rs`、本文件。

## 自行做的决定

1. **不伪造时间/复制行**：Timeline 没有时间戳，复制没有现成入口；只对齐气泡本体，不新增假数据。
2. **底部统计只显示 token**：runtime 只送 `UsageUpdated`；轮次/步数/缓存/上下文没有数据，按「没有就不造」处理。
3. **工具卡采用 disclosure 摘要行 + 详情卡**：保留 Matou 原有「详情/收起」按钮和展开状态，不改成整行点击，避免行为变化。
4. **保留 Matou 自己的顶部「会话历史」条和输入提示**：它们不是 DSH 的会话卡片内部结构，但属于 Matou 已有功能入口，本轮只调样式不删入口。
5. **列宽固定 748 上限**：按交接基准；DSH 实际还有 680–920 的自适应 clamp，本轮未实现可拖拽列宽。
6. **新增 `UsageUpdated` 展示**：只读取已存在的事件，不改变发送/接收/持久化契约。

## 未解决问题 / 待视觉复核

1. **CJK 无空格长段落的换行**：GPUI vendored 文本换行只在空格处断行，纯中文长段落可能单行溢出。该限制在改动前已存在（旧测试用「助手」标签撑高掩盖）；本轮没有修改 vendored GPUI。需要监工用真实长中文回复裁决是否单开一轮修文本换行。对应测试已改为验证消息行 16px 节奏，不再以「中文自动换行」作为通过条件。
2. 748px 列宽在 Matou 较窄卡片中的实际留白和居中观感。
3. 自定义皮肤气泡派生色是否足够接近 DSH 的浅蓝；深色边框/气泡对比度。
4. 28px 输入圆角 + 阴影是否被卡片边缘裁剪。
5. 工具展开详情卡的长输出滚动和 260px 上限。
6. 统计 pill 与输入卡底部提示同排的密度。
7. 本轮未启动 GUI、未做真机截图对比，以上均待监工用 computer use 复核。
