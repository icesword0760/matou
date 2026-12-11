# 会话卡片内部 DSH 桌面端样式对照

日期：2026-12-10
分支：`feat/ui-session-01`
范围：只对齐 Matou 原生桌面「会话卡片内部」的组件样式；不改审批、提问、工具详情、历史分页、滚动锚点、输入焦点、草稿与模式切换的行为。

## 第 19 轮 · 会话消息区的滚轮与触控板（2026-12-11）

开发版诊断记录显示，消息区中心（650, 300）收到 macOS 的 `NSEvent`，阶段为 `Moved`，纵向位移 780pt。列表已经注册处理器，捕获阶段的 `should_handle_scroll=true` 表示鼠标命中了列表。随后外层工作区把这次纵向滚动交给横向卡片带，并停止事件传播；列表实际滚动所用的冒泡阶段没有收到事件。单卡时卡片带已在边界，于是界面完全静止。

工作区现在把最上层已绘制卡片消息区内的纵向滚动交给原有列表处理器。消息区处理完后结束传播，避免同一手势又移动外层卡片。横向手势和 Shift 滚动沿用卡片带的规则。另一个会影响慢滚的问题是，距末尾不到 24pt 时，原逻辑每次都会立即滚回末行。现在继续记录是否应该跟随新消息，等有新内容时再贴底，连续的小位移可以累积。

无窗口回归从五张卡片的真实工作区入口派发滚轮事件。它检查命中的卡片、消息向上滚动后的实际偏移、阅读时退出跟随、卡片带的横向位置，以及回到末尾后四次 8pt 慢滚能否累积。修复前，160pt 纵向滚动后列表仍在末尾；仅放行事件后，8pt 慢滚仍被贴底逻辑抵消。

重新构建并签名的开发版使用原生窗口合成滚轮复核：在消息正文向上滚动一页，底部的 `OK` 换成较早的插件列表，滑块从底部移到中段；向下滚动一页回到底部。点击轨道、从底部向上拖动滑块，也都能读到更早的内容。最后用向下滚轮回到末尾。窗口截图保存在本机 `/tmp/matou-mac-review/evidence/verify-5x-wheel-before.png` 和 `verify-5x-wheel-after.png`（同目录）。真实触控板待用户复验。

## 第 18 轮 · 编辑草稿时保留可见历史（2026-12-11）

在开发版同一张卡片内，空草稿时消息视口宽 622pt、高 505pt。粘贴会折成两行的 B 后，仍有 25 行历史，滚动起点仍是第 17 项（从 0 计）、项内偏移 1106pt，但视口变成 **0 × 481pt**。虚拟列表按这个边界裁剪，整列消息和滑块都消失了。

消息区外层同时指定了占满宽高和弹性布局。在真实卡片的裁剪容器内，多行草稿参与内容测量时，百分比宽度可以解析为零。修正后，由会话的纵向弹性布局把消息区横向拉伸至卡片全宽、纵向分配剩余高度，继续为消息保留至少 48pt。列表本身仍填满消息区。

无窗口回归测试把 60 行回放历史装入与卡片相同的容器，确认末行贴底后输入两行、三行，再清空；每一步均检查行数、视口宽度和已绘制用户气泡与视口的交集。改前两行草稿触发宽度断言，实得 0pt，预期 620pt。

开发版复核使用重新构建并签名的两个 debug 可执行文件。在 1200×780 的真实会话窗口底部粘贴两行 B 后，仍能读到 `ask_user_question` 及两组 `Reply with OK only.` / `OK`。清空草稿后相同历史仍可见。两张窗口截图均为 2400×1560 像素，保存在本机 `/tmp/matou-mac-review/evidence/verify-4x-draft-two-lines.png` 和 `verify-4x-draft-cleared.png`。本轮没有发送消息。

自动验收结果为桌面 620 项通过、4 项按既有标记忽略，相关 runtime 合同 33 项通过。首次并行跑合同时，工具适配器的一项回合状态测试未读到预期的结束事件；相同代码串行复跑四组合同全部通过。

## 第 17 轮 · 开发版前台实测（2026-12-11）

- 拖动滑块和点击轨道都能移动消息列表，滑块位置随正文移动。
- A → 删除 → B 后，两次从编辑器复制读回完整的 92 字符 B。反向替换也读回完整 A。计时复测在粘贴后约 155ms 的截图中看到 B，约 2 秒时读回 B。
- 在 1200×780 窗口内，单行、折成三行和 20 行时，输入卡外框分别为 99pt、147pt、399pt。20 行草稿的文本区封顶 336pt，末行光标可见；移到首行后仅文本滚动，外框高度保持 399pt。
- 原始报告位于 `/tmp/matou-mac-review/evidence/gui-verify-report.md`，窗口截图以 `verify-3x-` 开头。

### 刻意行为

用户在消息列表中段发送后，视图跳到末尾，让刚发送的消息和回复可见；从底部发送则继续跟随末尾。本轮保留这两种行为。

### 未验证

物理滚轮与触控板滚动留给用户实机验收。第 17 轮自动化滚轮事件未产生可见位移，已验证的操作为拖动滑块和点击轨道。

## 第 16 轮 · 草稿乱序与多行输入（2026-12-11）

- 用户复现了先粘贴 A、删除、再粘贴 B，约一秒后编辑器和发送气泡都变回 A。同一代草稿现在只接受当前版本或更高版本。迟到的普通快照不会重建编辑器、降低权威版本或提示冲突。编辑回执继续释放在途标记，接受后立即用最新权威版本补发期间输入的文本，拒绝时保留本地文本和原有冲突选择。跨代和输入法组合沿用原有处理。
- 普通编辑由运行时 owner 更新内存草稿并返回当时的版本。故障恢复时的历史读取和状态检查也能返回磁盘草稿，切换完成时还会发布缓冲的启动事件。这些入口过滤同代旧版本。用运行时合同构造磁盘版本落后于内存版本，检查历史读取和状态检查返回的都是最新文本。本次可核对的材料没有用户复现当时的逐帧通知，无法指定那一次来自哪个入口。
- 输入框按实际编辑宽度测量文字，换行和软折行都占 24pt。顶部 4pt、底部 8pt，空或单行 36pt、三行 84pt，最高 336pt。内容继续增加时在编辑区内滚动。短窗口保留至少 48pt 消息区，待答卡的正文与草稿各自滚动。第 16 轮无窗口测试覆盖了 360×360 下长待答卡与长草稿共存、删除后缩回单行、末行光标完整可见。桌面全量 619 项通过，4 项按原有标记忽略。运行时端到端、历史、主机控制及模式切换合同共 28 项通过。

## 第 15 轮 · 待答卡操作区、消息滚动条与用量（2026-12-11）

用户在开发版真实会话中依次发消息、回答提问、让模型写文件，再次发消息后先允许一次审批、再拒绝第二次审批。1200×780 与 1200×884 的窗口记录见本机 `/tmp/matou-mac-review/evidence/verify-*.png`。用户确认输入框聚焦只有蓝色光标，点击工具行展开、点击箭头收起，运行中「…」在成功后变为「✓」，新消息到达时列表跟到末尾。提问卡和审批卡均显示警示条、正文和右对齐操作区。深色实测背景 #151517、正文 #F9FAFB、工具行 #D0D3D6、气泡与输入卡 #2C2C2E、占位符 #82858B。

| 前台发现 | 本轮修正与验证 |
|---|---|
| 标准窗口内，提问卡的提交和取消只露出上沿 | 移除整卡 36% 高度限制。卡片与正文同宽（两侧 32pt、最大 748pt），上下留 8/12pt。警示条和操作区固定，只滚动中间正文。正文上限取自参考 `ConversationRoot.module.css` 的 `--dsh-composer-text-max-height`（336pt），消息区保留至少 48pt。无窗口测试在三种尺寸下滚动长提问卡，验证正文发生位移、两个按钮完整可见且操作区原地不动；审批操作换行也检查底部边界。 |
| 鼠标移到消息列表右缘仍看不到滑块 | 会话主题遗漏了滑块普通色与悬停色，组件拿到的是全透明色。给滑块显式设色，在原生 16pt 命中区中央绘制 5pt 滑块，原组件处理轨道点击与拖动。内容溢出时静止可见，进入右缘后加深。无窗口测试用 `conversation-list-scrollbar` 检查命中区与视口边缘重合，模拟鼠标移入、移出，断言悬停状态和非透明颜色，并点击轨道验证列表确实滚动。 |
| 真实模型回合后未显示 token 数 | SDK 通过 `session.event` 转发每次模型调用结算的 `assistant/message` 或 `assistant/attempt`。成功消息优先读取 `event.data.usage`，否则按 SDK 投影读取 `data.stream` 最后一条 usage chunk。输入合并普通输入、缓存读和缓存写，输出沿用 SDK 的输出计数。真实留存事件 seq 118 的 138 个普通输入、23,936 个缓存读取和 690 个输出合计 24,764。合同覆盖同条通知只发一次、只有流记录、有通知无用量以及用量不完整的情况。 |

用量依据见参考 SDK 的 `dsh-sdk-jsonrpc-server/src/server.ts`（通知封装）、`dsh-llm/src/types.ts`（TokenUsage 字段定义）、`dsh-token-meter/src/usage-projection.ts`（流记录回退）。桌面沿用现有统计条显示最近一次调用的合计。无窗口桌面全量 617 项通过、4 项按既有标记忽略，相关 runtime 合同 31 项通过，命名门禁通过。

**修正后用户前台复拍。** 1200×780 标准窗口内，「提交答案 / 取消回答」均完整可见，提问卡与正文列对齐，两侧各 32pt。内容溢出时 5pt 滑块静止颜色为 #E5E5E5，进入右缘 16pt 区域后变为 #D4D4D4。真实回合完成后，输入卡右下方先后显示 `25.0K tok` 与 `25.2K tok`，随模型调用更新。截图位于 `/tmp/matou-mac-review/evidence/verify-22…26-*.png`。

## 监工复拍（第 13/14 轮后，2026-12-11）

方法：造一个与参考桌面端当前会话同内容的对照会话（用户气泡 + 工具调用 + 含粗体、无序列表、有序列表的助手回答），两边都做窗口级截图，按 1pt = 1px 同比例并排。截图只在本机 `/tmp/matou-mac-review/evidence/`：`parity-matou-04.png`、`parity-dsh-user.png`、`parity-side-by-side-04.png`、`parity-matou-03-short.png`。

| 项目 | 复拍结果 |
|---|---|
| 会话历史行 | 已移除；卡片右上角图标不变 |
| 消息起点 | 短会话首条从顶部排起，底部留白 |
| 卡片底角 | 左右下角为圆角，阴影未被削平 |
| 段落与列表 | 段落基线 39pt、段内 24pt、列表项 30pt，与参考截图逐行相同 |
| 工具行 | `✓ read_file · 目标: docs/acceptance/ui-session-dsh-style-parity.md ›`，标题与摘要为次级灰，行内无状态文字 |
| 边距 | 正文距卡片边 32pt，输入卡距边 16pt，提示行与输入卡左沿对齐 |
| 用户气泡 | 右对齐、浅蓝、20pt 圆角，与参考一致 |

复跑：桌面全量 615 项通过、0 失败、4 项按原标记忽略；runtime 历史与目录合同通过；`pnpm check:identifiers` 通过。

本轮没有在有前台焦点的窗口里复拍，以下只有无窗口测试或代码约束：输入框聚焦无内框（测试断言会话输入聚焦时无边框、仅光标着色）、工具行整行与箭头点击（测试各切换一次）、深色模式对比度、统计 pill 运行态、审批/提问运行态、滚动条悬停显隐与自动跟随。参考桌面端独有的回合标题行（「已完成，用时 N 秒」）、上下文注入行、思考行和输入卡底部的附件/模式/模型控件依赖 Matou 没有的数据，本轮不造。

## 第 14 轮 · 工具摘要行（2026-12-11）

用户复拍确认第 13 轮的其余八项到位，本轮只调整实时和历史共用的折叠工具行。参照 `ToolRow.module.css`，行高 24pt，依次排布 16pt 状态图标、6pt 间距、标题、8pt 间距、2×2pt 圆点、8pt 间距、单行省略摘要。右侧继续使用可聚焦的小箭头，整行可展开详情。

标题与摘要均为 13/24、400 字重、次级文字色（浅色 #61666B，深色 #CFD3D6）。分隔圆点统一使用 caption 色。行内状态由左侧字形表示：成功 ✓ 使用次级文字色，失败 ✕ 使用危险色，已取消 – 使用 caption 色，运行中 … 使用三级灰。后台任务保留原有状态文案。

无窗口测试逐一渲染四种状态，测量 24pt 行高、16pt 图标、6/8/8pt 间距以及长摘要的单行高度。桌面全量复跑 615 项通过、4 项原标记忽略；首次运行有一项卡片边缘导航测试失败，相同代码复跑通过。另有 16 项 runtime 历史与合同测试通过。本轮未复拍新版工具行。

## 第 13 轮 · 会话构图与阅读节奏（2026-12-11）

本节记录当前实现。下文的旧截图和当时的对照表保留作改前基线。单位为逻辑点，用户提供的窗口截图为 2×。

| 项目 | 改前看到了什么 | 本轮目标与实现 |
|---|---|---|
| 1. 会话历史入口 | 消息上方多出 38pt 工具栏和一条分隔线 | **用户决定**删除会话内容里的整行按钮。右上角沿用终端的历史 / 重连入口。状态提示仍可打开完整历史面板。测试构建的命令菜单移到输入卡操作行。 |
| 2. 消息起点 | 短会话底部对齐，顶部有大片空白 | 列表顶部对齐，首行留 16pt。长会话跟随时滚到末条；手动上滚后按消息身份和条内偏移恢复阅读位置。 |
| 3. 两条边线 | 窄卡正文距边 16pt，输入卡贴边 | 正文两侧各 32pt，输入卡两侧各 16pt。宽卡居中，列宽上限分别为 748pt 与 780pt。 |
| 4. 消息之间的间距 | 任意相邻行间距均为 16pt | 实时与回放共用相邻行规则。助手正文的两侧以及用户接工具为 12pt，连续工具及其余行间为 4pt。首尾各 16pt。 |
| 5. Markdown | 两段单行正文基线相距 24pt，列表项目紧贴 | 会话内按 Markdown 语法划分块，行内富文本交给可选中的 TextView。两段基线 40pt；段落与列表之间 16pt，列表项之间 6pt，列表文字至少缩进 18pt，折行与首行文字对齐。H1/H2/H3 为 21/19/18pt、700 字重。独立代码块继续使用代码底、16pt 圆角和内边距。引用和表格作为完整块传给组件。 |
| 6. 工具摘要与展开 | 已存结果常显示“工具结果”和输出首行；右侧是文字按钮 | 冻结索引在同一记录文件内按调用 ID 配对，翻页读结果时再读对应参数。关联成功使用工具名、实时行同款参数摘要与状态点；结果正文可在详情卡选择。缺少关联沿用原有回退。**用户决定**整行可点，箭头按钮保留键盘焦点；点击箭头会阻止同一次点击传给行体。 |
| 7. 输入卡 | 内置皮肤下，聚焦文档编辑器会画一圈蓝框 | 会话输入单独使用光标表示焦点，浅色为 #4176E6，深色为 #7AAAFF。占位提示和编辑文字共用 14pt 左起点。 |
| 8. 卡片底角 | 内容的方形底色覆盖外壳底角 | 实时与历史共用卡片底部圆角和底色，输入区外层透明。半径从卡片当前皮肤读取。 |
| 9. 底部提示与统计 | 键盘提示贴卡边 | 提示、已有用量统计与输入卡共享左右留白和最大宽度，保留原有文案与显示条件。 |

### 段落间距为何失效

改前先运行两段单行正文的布局测试，实测第二段基线只比第一段低 24pt，预期 40pt。gpui-component 0.5.1 的非滚动 TextView 以 `is_last=true` 渲染根节点，再将同一标志传给每个顶层子块。段落因而全部取零下边距，设置 `paragraph_gap` 无法改变结果。会话现在自行摆放块并按文本版本复用解析结果，不需要修改组件依赖。

### 无窗口验收结果

- 桌面全量 614 项通过，4 项按仓库已有标记忽略，0 项失败。
- Runtime 历史回放 5 项、历史合同 4 项、原生记录目录合同 7 项通过。覆盖交错调用、未匹配结果、超大参数回退、冻结边界与翻页。
- 440pt 宽度下实测输入卡 x=16–424，首段 x=32、y=16。段落基线 40pt、列表前后 16pt、列表项 6pt。行体和箭头分别点击后各切换一次，展开后阅读锚点保留。
- 只读检查指定对照会话，可按调用 ID 找到工具 `read_file` 及其路径参数 `docs/acceptance/ui-session-dsh-style-parity.md`。此项核对了数据来源，未在新版 App 中读回该行。

### 刻意保留 / 未对齐

- **已确认的行内代码例外。** 保留同一段内的选择、复制和折行，仅用组件提供的高亮背景。组件没有行内 4pt 圆角和 0.5px 描边接口，拆成独立控件会割断选区并改变折行。独立代码块继续按参考绘制。
- 输入卡只呈现 Matou 已有动作与真实数据。所给两张完整窗口里，会话长度与工具数量并不完全相同；这些差异会改变画面中能看到的内容。
- 本轮读取了三张改前截图，未启动 GUI、安装开发包或拍新版截图。自动化覆盖无窗口布局和事件。真机底角与阴影、字体观感、深色对比度、鼠标拖选和 Windows 显示效果仍待实拍验收。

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
| 最大宽度 | `MessageItem.module.css` `.userStack { max-width: min(748 * 0.702, 82%) }` | `max_w(relative(0.9))` | 外层 82% 列宽 + 内层 525px 上限，等价于 `min(525, 82% 列宽)` |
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
| 卡片宽度 | `InputBar.module.css` `max-width: chat + 32px` | 贴卡片左右 10px | 最大 780px；左右边缘始终比消息列文字边缘外扩 16px（宽窗靠 780/748，窄窗去掉外层 16px padding） |
| 圆角 | `--dsw-radius-panel` = 28px | `colors.radius_sm`（6px） | 28px |
| 背景 | `--dsw-specific-input-major` 浅 `#FFFFFF` / 深 `#2C2C2E` | `colors.input_bg`（皮肤 sunken） | 内置皮肤用 DSH 精确值；其他皮肤用 `surface_elevated` |
| 描边 | `--dsw-elevation-stroke-color: border-l2` 0.5px | 1px `input_border` | 0.5px 发丝，颜色 l2 |
| 阴影 | `--dsw-elevation-soft`：0.5px 描边 + 4/16 3% + 0/24 3% | 无 | 两层柔和阴影，黑色 alpha 3% |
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
- 用户气泡：最大宽度 `min(525px, 82% 列宽)`、20px 圆角、10/16 内边距、14/22 正文、内置浅色 `#EDF3FE`。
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

## 视觉复核返工（2026-12-11）

复核报告：`docs/acceptance/ui-session-dsh-style-visual-review.md`（截图只在本机 `/tmp/matou-mac-review/evidence/`）。本轮仍只改样式，不改数据契约、展开状态存储、按钮点击行为与测试 id。

### 1. 历史工具行与实时工具行统一

- 新增 `ConversationView::tool_disclosure`，实时工具与历史回放共用同一套 24px disclosure 摘要行、状态点、摘要截断、右侧「详情/收起」和独立详情卡。
- 历史 ToolUse/ToolResult 不再使用白框 + 整行「查看详情」：折叠时行高 24px；展开体是独立卡片（16px 圆角、code 底、0.5px l1 边框、12/16 内边距、11/16 等宽、最大高 260px）。
- 保留 `conversation-history-details-{id}` debug selector，仍包在按钮外层；点击仍只触发原展开状态（`replay.expanded` / `history_detail`），没有改成整行点击。
- BackgroundTask（payload 带 `taskId`）不进入工具 disclosure，保持原有轻量展示路径。

### 2. 输入卡与消息列左右关系

- 去掉输入区外层左右 16px padding：窄窗下输入卡从卡片内容区边缘开始，消息文字仍有 16px 行内留白，因此输入卡左右各比文字外扩 16px。
- 宽窗由 780（composer）与 748（message column）的差值实现同一关系。
- 新增 GPUI 测试：900px 窗口下输入卡左右边缘分别等于正文列左右边缘 ±16px；440px 窄窗下输入卡占满 0–440。

### 3. 用户气泡宽度上限

- 改为外层 82% 列宽 + 内层 525px 上限，等价于 `min(525, 82% 列宽)`。
- 宽列仍以 525 为上限；窄列可使用到列宽 82%。
- 新增 440px 窄列测试，列宽 408、上限 334.56，断言实际气泡宽度误差 ≤4px；原 900px 宽列测试继续验证 500–526。

### 4. 会话区底色

- 内置浅色会话区 `#FFFFFF`，深色 `#151517`；自定义皮肤仍使用自身 `SurfaceRolePalette.background`。
- 只作用于会话视图根节点和输入区外围，不改工作区外层与卡片标题栏。

### 5. 输入卡描边与阴影

- 输入卡描边改为 0.5px（`border(px(0.5))`）。
- soft 阴影保持 4/16 与 0/24 两层，黑色 alpha 从约 5% 降到 3%。

### 6. 输入卡高度

- textarea 区从 40px 改为 36px；输入卡总高回落至约 98px，测试断言 96–104px。
- 输入、发送、停止、恢复、焦点与键盘路径未改。

### 7. 自检

- `cargo test --manifest-path apps/native/Cargo.toml -p matou-native-desktop --offline --locked`：**610 passed / 0 failed / 4 ignored**。
- `pnpm check:identifiers`：通过。
- 本轮新增/更新测试：历史工具折叠 24px、输入卡与正文列 ±16px、窄列气泡 82%、输入卡 98px、内置底色 token。

### 刻意保留的 Matou 入口与提示

- 卡片内「会话历史」按钮：Matou 既有入口，不属于参考的会话卡片内部结构，本轮只保留不删。
- 输入框下方「Enter 发送 · Shift+Enter 换行」：Matou 已有键盘提示；参考窄窗对应位置是统计行，本轮保留以不改变既有可用性。
- 工具状态文字、右侧「详情/收起」：保留 Matou 的显式按钮与状态语义，没有改成参考的整行点击。
- 停止/恢复按钮、草稿冲突提示：保留 Matou 既有功能入口。

### 复拍结果（2026-12-11，返工后）

用 computer use 在同一 Shell 会话复拍，两组正文列宽约 409 点与 449 点：

- 历史工具折叠行实测 24 点（返工前约 80 点白框）；展开出现独立代码底详情卡，圆角约 16 点、直边 0.5 点。
- 正文列 x286–735 时输入卡 x270–751，左右各外扩 16 点；拉宽后关系不变。
- 长用户气泡在两组宽度下约 335–336 点、368 点，均约列宽 82%（返工前约 70%）。
- 会话空白实测 #FFFFFF；输入卡白底高 98 点（含描边 99 点）；描边由 2 个物理像素降为 1 个。
- 剩余小差异：原宽下详情末字距右边约 10 点（声明内边距 16 点，字体侧边距影响读数）；历史结果缺工具名时显示泛称「工具结果」；实时工具行本轮无屏幕样本。
- 输入卡聚焦、输入、清空在开发版实测正常，草稿清空后占位提示与禁用发送按钮恢复；卡片白底高 98 点，未因输入状态改变。

### 仍未验证

- 审批/提问卡的**运行态**视觉（本轮无待操作请求）。
- 统计 pill 在**真实用量事件**下的密度与对齐。
- 深色模式实拍对比度。
- 滚动条 hover 显隐、上滚/回到底部、自动跟随。
- 历史工具详情卡的长输出滚动与 260px 上限只由代码与测试约束，未做真机截图。
- 纯中文无空格长段落的 GPUI 换行限制仍未修改 vendored 文本引擎。
