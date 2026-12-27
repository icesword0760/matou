# 右侧抽屉全功能视觉精修、交互逻辑与状态机设计方案（v2.3 · 最终实施版）

> 状态：v2.3（已在 Pass-4 签字基线上，按产品第一性原理扳回 3 处理想交互：宽窗活动定位保持抽屉打开、录音中临时选择器先退层再收抽屉、审批卡输入框组字态统一先取消组字；已获用户确认进入正式实施）  
> 基线分支：`feat/composer-right-drawer`（HEAD `05e0eb52`）  
> 已确认产品选型：**会话详情采用方案 B（Linear 紧凑键值表 + 双列快捷操作网格）；其余 5 个抽屉面板与抽屉通用骨架采用方案 A（原生克制分节）；旁聊多标签直接合入 `48px` 抽屉顶栏一行。**  
> 视觉基准：已在隔离环境验证的原生 GPUI Mockup（`drawer_mockup_a_aside.png`、`drawer_mockup_a_diff.png`、`drawer_mockup_a_diff_unit02.png`、`drawer_mockup_b_details.png`）。

---

## 1. 设计目标与产品原则

1. **视觉同源**：将右侧抽屉 6 个功能面板从“旧全屏 Sheet 迁移过来的毛坯排版”升级为与主会话卡、刚精修完的方案 A 侧边栏完全同源的原生桌面体验。
2. **深度闭环（覆盖 L1 / L2 / L3 全路径与反例恢复）**：不仅统一一级页面，还对所有二级、三级子页面、在途异步请求撤销、返回恢复、窄窗溢出与异常重试做出精确的状态机与租约定义，彻底消除永久加载、晚包串页与交互死胡同。
3. **零业务回退**：严格遵守 Runtime 真实回执语义（不臆造业务跳转），100% 保持 Phase 1–4 已验收的并发隔离、单槽租约（`DrawerAsyncToken`）、窄窗通知互斥、语音听写保护与既有 153 个 Composer 单测契约。

---

## 2. 抽屉通用骨架、尺寸与多皮肤对比度规范

### 2.1 窗口挂载与几何约束
- **挂载位置**：仍位于 `carousel` 内（主窗口 `48px` 顶栏之下、`38px` 主状态底栏之上），与右侧窗口边缘齐平，不挤压中间主会话卡宽度，继续保留动态尾部滚动留白（A15）。
- **宽度规则**：沿用 `DrawerHost::width(window) = (window * 0.46).clamp(320., 410.)`。
- **顶栏高度**：从旧 `50px` 改为 **`48px`**，与主窗口顶栏及侧边栏顶栏像素对齐（既有几何测试仅校验宽度、外框边界与主卡几何，不锁死 50px）。
- **右侧收起控件**：将纯文字「收起 →|」替换为紧凑图标按钮 `28x28px`（圆角 `7px`，`icons/x.svg` 15px，tooltip「收起抽屉 (Esc)」），保留 `.id("drawer-close")` 并补充 `.debug_selector(|| "drawer-close".into())`。
- **非旁聊模式顶栏**：`[15px 图标] + [13.5px SEMIBOLD 标题] + [圆角归属卡名微胶囊]` + 右侧紧凑关闭图标按钮。

### 2.2 `DrawerPalette` 统一派生与 WCAG AA（≥ 4.5:1）对比度保证
在 `right_drawer.rs` 新增 `pub(crate) struct DrawerPalette`，所有颜色（包括 `accent_soft`、Diff 绿/红、警告色、状态点等 `ConversationStyle` 未直接提供的字段）均由 `DrawerPalette::for_skin(skin: &ResolvedSkin)` 统一派生，严禁各面板硬编码颜色：

- **实际合成底面校验与动态对比度保底（修复 P1-10）**：
  - 抽屉正文底面来自 `st.background`，三套实机验收真实正文底面为：**浅色 `#FFFFFF`、深色 `#151517`（见 `conversation_style.rs:145–149`）、二号机 `#F8EFE0`**。
  - `DrawerPalette::for_skin` 不只靠单一亮度阈值（`< 0.45` 仅作候选色系初选），而是在最终合成底面上按 WCAG 相对亮度公式计算对比度，若候选前景色对比度 `< 4.5`，自动向高对比极性（更深或更浅）步进微调直至满足 ≥ 4.5:1（覆盖中等亮度自定义皮肤），并内置单测验证浅色 `#FFFFFF`、深色 `#151517`、二号机 `#F8EFE0` 与中等灰底下全部关键文字 ≥ 4.5:1：
    - 浅底 / 暖米底（含二号机 `#F8EFE0`）：
      - Diff 新增：底色 `#16a34a18`、2px 左条 `#16a34a`、文字 **`#116329`**（与 `#F8EFE0` 合成底面实算对比度 `5.88:1`）；
      - Diff 删除：底色 `#dc262616`、2px 左条 `#dc2626`、文字 **`#a40e26`**（实算对比度 `6.08:1`）；
      - 警告文字：底色 `#d9770618`、文字 **`#92400e`**（实算对比度 `5.68:1`）；
    - 深底（含内置深色 `#151517`）：
      - Diff 新增：底色 `#16a34a24`、2px 左条 `#4ade80`、文字 `#86efac`；
      - Diff 删除：底色 `#dc262626`、2px 左条 `#f87171`、文字 `#fca5a5`；
      - 警告文字：底色 `#f59e0b1c`、文字 `#fbbf24`；
  - **关键信息不使用低对比 `tertiary`**：行号槽、文件路径、错误提示、权限状态、操作标签统一使用 `st.secondary` 或 `st.text`，仅纯装饰性分隔符或次要辅助说明允许使用 `tertiary`。
- **动态换肤实时同步（封装调用，保持字段私有与 `&self` 兼容）**：
  - 在 `continuation.rs` 内部封装 **`pub(super) fn refresh_aside_skins(&self, cx: &mut Context<Self>)`**（使用不可变引用 `&self`，与 `events.rs:353` 的 `fn refresh_composer_editors(&self, ...)` 签名完全一致），遍历所有存活旁聊 `self.composer.continuation.asides`，通过各自 `Entity::update` 对 `editor` 调用 `set_composer_skin(&self.skin)` 并对其嵌套审批子视图 `requests` 调用 `set_skin(self.skin.clone(), cx)`；
  - `events.rs` 的 `refresh_composer_editors(&self, cx)` 内**仅新增 1 行 `self.refresh_aside_skins(cx);`**，不暴露 `AsideThread` 私有字段，也不修改 `conversation_view.rs`。

---

## 3. 全局抽屉主机状态机与完整六级 `Esc` 优先级

### 3.1 单槽租约与在途请求撤销铁律
- 同一窗口任意时刻至多存在一个活跃 `RightDrawer`，由 `DrawerHost(Rc<RefCell<Slot>>)` 与 `DrawerAsyncToken { card_id, scope, connection, drawer_generation, kind, request_id, source_version }` 守卫。
- **任意跨功能/跨卡片切换或子页主动退出（`‹ 返回` / `Esc`）**：必须同步推进 `drawer_next(events::sequence(), ...)` 撤销在途 `request_id`，并清理对应的 `waiting / expected / note` 状态，确保晚到异步回包绝不会自动导航、覆盖当前页面、写入主草稿或关闭抽屉。**唯一例外**：协议无独立请求 ID、依赖 FIFO 顺序消费回包的 `archive_pending` 队列**严禁直接清空或截断**，必须保留全部已派发未回包的占位令牌，交由回包到达时逐个 `pop_front()` 并由 `drawer_accepts(&token)` 拦截丢弃（见 §4.6）。
- **窄窗互斥（`< 960pt`）**：保持 A16/A17 不变（右抽屉与左侧通知抽屉互斥）。

### 3.2 完整六级 `Esc` 优先级（严格继承既有体系，修复 P0-01 与 P1-01）

| 优先级 | 消费对象 | 行为与约束 |
| --- | --- | --- |
| 1 | 当前聚焦编辑器的 IME 组合态（主卡草稿、菜单搜索、反馈表单、旁聊 `a.editor` 由 `cancel_focused_ime` 取消预编辑；旁聊嵌套审批卡 `a.requests` 内部编辑器在 `conversation_cards.rs:1238` 主动调用 `replace_and_mark_text_in_range(None, "", None, ...)` 取消预编辑） | 仅取消 IME 预编辑，**绝不退出审批编辑、绝不关任何子页或抽屉**（A16） |
| 2 | 系统确认框、反馈模态表单 | 按原有模态弹窗规则关闭 |
| 3 | 局部弹出菜单、嵌套选择器 | 按原有菜单关闭规则 |
| 4 | 主卡录音与 `recording_focus` 保护（理想交互闭环） | 当 `slot.recording_focus == true` 且非旁聊抽屉时：`events.rs` 先调用抽屉的瞬态子页退层辅助 `step_back_drawer_transient(cx)`——若当前正处于 Diff `review.choices` 或 Files `Page::Directories` 临时选择器，**先退回 L1 抽屉（保持录音与主输入框焦点不中断）**；否则再收起抽屉（同样保持录音与主输入框焦点，保护 `right_drawer_a16_escape_preserves_main_recording`） |
| 5 | 已获焦的右抽屉内部（含旁聊 `a.editor` 捕获阶段） | ① 若处于瞬态二次确认或临时选择器子页 -> 先退回上一层并撤销在途请求：<br>• Aside 选中标签存在有效 `abandon_confirm_generation == Some(current_gen)` -> 清空为 `None`<br>• GitDiff `review.choices.is_some()` -> 调用 `cancel_diff_review` 退回 L1/L2-B<br>• Files 处于 `Page::Directories` 且存在返回快照 -> 调用 `exit_files_directories` 恢复上一页<br>② 否则 -> 收起抽屉（`dismiss_drawer`），焦点归还主卡输入框 `w.focus(&v.input.focus)` |
| 6 | 画布全局快捷键 | 交给上层工作区 |

#### P0-01 与审批卡 IME 边界约束
- **旁聊主编辑器 `a.editor`**：由于 `RenameInput` 收到普通 `Esc` 会触发 `Cancel` 并 `stop_propagation()`，**必须**在 `a.editor` 的 `capture_key_down` 中显式处理 `escape`：
  1. 先执行 `if v.cancel_focused_ime(w, cx) { return; }`（组合态仅取消组字）；
  2. 非组合态且 `v.drawer_accepts(&lease)` 时，直接执行抽屉统一退出（若有效 `abandon_confirm_generation` 则清空确认，否则 `dismiss_drawer(cx)` + `w.focus(&v.input.focus)` + `cx.stop_propagation()`）。
- **旁聊审批子视图 `a.requests`（统一理想 IME/Esc 体验）**：在 `conversation_cards.rs:1238–1255` 的 `capture_key_down` 中，当审批卡内部编辑器处于中文组字态（`editor.read(cx).composing()`）且收到 `escape` 时，显式调用 `editor.update(cx, |e, cx| e.replace_and_mark_text_in_range(None, "", None, window, cx))` + `window.prevent_default()` + `cx.stop_propagation()` 主动取消预编辑；非组字态时按原有逻辑退出审批编辑并恢复 `edit_focus`；焦点不在内部编辑器时冒泡至抽屉外层收起抽屉。实现 macOS / Windows / 无头测试 100% 一致的三段递进手感。

#### 连续按键验收真值表

| 初始状态 | 第一次 `Esc` | 第二次 `Esc` |
| --- | --- | --- |
| 旁聊编辑器中文组字中 | `cancel_focused_ime` 主动取消组字，草稿与抽屉保留 | 收起抽屉，焦点回主卡输入框 |
| 旁聊编辑器普通输入态 | 收起抽屉，焦点回主卡输入框 | 交给主卡处理 |
| 旁聊「放弃远端跟踪」二次确认态 | 撤销确认，停留在清理恢复面板 | 收起抽屉，焦点回主卡输入框 |
| 旁聊审批卡内部编辑器（中文组字中） | 主动取消审批框组字，保留审批编辑框与抽屉 | 退出审批编辑框回审批按钮，仍不收起抽屉（第 3 次收起抽屉） |
| 主卡录音中打开只读抽屉（普通 L1 态） | 收起抽屉，录音继续、主输入框保焦 | 主卡按录音规则处理 |
| 主卡录音中打开 Diff 范围选择 / Files 目录选择（临时选择器 L2） | 退回 Diff / Files L1 视图，录音继续、主输入框保焦 | 收起抽屉，录音继续、主输入框保焦 |

---

## 4. 六大功能全深度（L1 / L2 / L3）交互逻辑与功能状态机

---

### 4.1 功能一：临时旁聊（Aside · 方案 A）

#### 页面深度树
- **L1 主视图**：单行融合 `48px` 多标签顶栏 + 消息时间线 + 底部统一圆角输入盒（明确为抽屉紧凑变体：`14px` 外框圆角、用户气泡 `14px`，与主卡 `28px`/`20px` 在视觉比例上协调呼应，见 P2-01）
- **L2 子态**：
  - `L2-Empty`：新建空白标签（`DraftOnly`）的柔和空态引导卡（含临时不持久化说明；发送首条消息进入非空态后自动消失，腾出阅读空间）
  - `L2-PermissionStrip`：权限状态简短摘要（置于输入盒底部左侧状态条或顶部极轻单行，高对比色）
  - `L2-ApprovalCard`：子 Agent 审批请求卡（`a.requests` 的 `pinned_request`，限高 `max_h(relative(0.6))`，样式同步换肤）
  - `L2-CapNotice`：达到 5 标签/卡或 8 存活 Worker/应用上限时的紧凑琥珀色提示条
- **L3 异常与恢复态**：
  - `L3-Closing`：当前标签正在关闭（隐藏输入区，居中展示「正在关闭旁聊…」；**此时编辑器未挂载，打开/切换至此态时必须将焦点落到抽屉容器 `&focus`**；若全部标签都处于 `Closing`，抽屉保持可见直至关闭完成或转入 `ShutdownUnconfirmed`，避免关闭失败时用户无处重试）
  - `L3-ShutdownUnconfirmed`：关闭未确认恢复面板（**此时编辑器未挂载，必须将焦点落到抽屉容器 `&focus` 或恢复控件**，确保键盘与 `Esc` 可用）：展示原因 + `重试强制清理`（`aside-reclaim`）；当 `can_abandon_remote == true` 时展示两步确认按钮 `aside-abandon`（未确认时显示「强制放弃远端跟踪并释放本地名额…」；首次点击记录 `abandon_confirm_generation = Some(lease.drawer_generation)` 进入二次确认态并附「取消」按钮）
  - `L3-ErrorBanner`：`a.error` 渲染在消息流末尾，保留草稿可重试

#### 窄抽屉 `320px` 单行五标签布局契约（修复 P1-05）

```text
┌──────────────────────────────────────────────┐
│ [← 横向可滚标签槽 (flex_1 min_w_0) →] [+] [×] │  <- 48px
└──────────────────────────────────────────────┘
```

- 左侧标签区：`flex_1 min_w_0 h_full overflow_x_scroll`（追踪独立 `ScrollHandle`），支持触控板横滑，并在新建/选中/关闭标签时自动滚动确保当前激活标签进入可视区；同时支持在标签栏焦点或抽屉顶栏快捷切换，确保非触控板用户可达全部 5 个标签。
- 右侧动作区：`flex_none` 固定 `[+ 26px]` + `[× 28px]`，**永不被压缩或挤出视口**。
- 单个标签：`flex_none h(28px) rounded(7px) px(8)`，标题区 `max_w(px(108))` 省略号截断，未读态在标题前亮 `6px` 高对比未读点（替代纯文本 `" ●"`）；标签右侧 `16x16px` 关闭按钮 `flex_none` 并在 `on_click` 调用 `cx.stop_propagation()`，**点击关闭绝不触发切换标签**。
- 关闭选中标签后的选区规则：若关闭第 `i` 个标签且仍有剩余标签，选中 `i.min(remaining - 1)`（优先相邻标签）；若关闭最后一个标签且直接移除完成（`asides.is_empty()`），立即收起抽屉并归还主卡焦点；若进入 `ShutdownUnconfirmed`，保持抽屉打开供重试。

#### 危险确认代际绑定与未读清除规则（修复 P1-06 跨卡绕过风险）
- **危险确认按 `drawer_generation` 自动失效**：将原来的裸布尔值 `abandon_confirm: bool` 升级为 `abandon_confirm_generation: Option<u64>`，仅当 `abandon_confirm_generation == Some(current_lease.drawer_generation)` 时视为已进入二次确认态；同时在「切换旁聊标签」「点击 `aside-reclaim`」「按 `Esc`」时显式置 `None`。这样即便发生跨卡关闭（`right_drawer.rs` 直接清空或被其他卡片覆盖共享槽、绕过 `dismiss_drawer()`），下次重开本卡抽屉时 `drawer_generation` 已递增，旧危险确认天然失效！
- **无编辑器态焦点回退**：在 `render_right_drawer` 执行 `pending` 聚焦及切换标签聚焦时，若当前选中的旁聊处于 `AsidePhase::Closing | AsidePhase::ShutdownUnconfirmed`（隐藏 `a.editor`），必须聚焦抽屉容器 `&focus` 而非未挂载的 `&a.editor`。
- **未读清除规则**：当旁聊抽屉打开、该标签被选中、滚动位于底部（`max_offset + offset.y <= 1px`）、且焦点在**旁聊编辑器 `a.editor` 或审批子视图 `a.requests` 内**时，清除 `tab.unread`。

#### 旁聊真实多行编辑器与底部输入盒约束（修复 P1-04）
- **严禁替换为单行搜索编辑器，严禁设置 `centered_search = true`**：必须继续使用 `RenameInput::instructions(...)` 创建的真实多行文档编辑器 `a.editor`，完整保留 `Shift+Enter` 换行、IME 组合态、光标选区、多行滚动与编辑版本防覆盖契约（`tests.rs:5313–5355`）。
- **外框与高度**：采用圆角 `14px` 外框（`st.input_bg` + `1px` 边框），编辑器区域 **`min_h(px(46.))`、`max_h(px(120.))`**（确保 14px/22px 字号 + 8px 内边距单行不裁切、多行自动增高且超限内部滚动、光标始终可见）。
- **底部内嵌工具栏**：
  - 左侧：极轻状态点 + 权限/临时提示；当 `!busy && a.rows.last().is_some_and(|r| !r.user)` 时，展示轻量描边胶囊 **`保留为分支`**（保留 `.id("side-keep")` 并补 `.debug_selector(|| "side-keep".into())`）；
  - 右侧：`28x28px` 圆形按钮（保留 `.id("side-send")` 与 `.debug_selector(|| "side-send".into())`）：空闲态为圆形主色 + `icons/arrow-up.svg`，忙碌态（`Starting | Running | WaitingRequest`）为圆形停止色 + `icons/pause.svg` 或白色圆角方块（点击发送 `Action::StopAside`）。

#### 旁聊真实业务状态机（严格对齐 Runtime 枚举与回执，修复 P0-06）

关键事实（核对 `continuation.rs:1951–1963` 与 `runtime/src/owner/continuations.rs:696–700、1208–1221、1410–1417、1501–1514`）：
- 真实动作枚举为 **`Action::CreateAside`**（首次创建并发送）与 **`Action::Ask`**（向已成立 Worker 继续追问）；
- **区分两种启动阶段失败/停止**：
  1. **Worker 未成立即创建失败**（收到匹配的 `AsideError` 且无已成立 Worker 快照）：退回 **`DraftOnly`** 并恢复草稿，下一次发送重新走 `Action::CreateAside`；
  2. **Worker 已创建成立，但首发前点击停止**（`runtime/src/owner/continuations.rs:1501–1514` 连续发出 `AsideError` + `AsideSnapshot`）：保留草稿，**严禁强行退回 `DraftOnly`**（否则下次发送会重复发 `CreateAside` 被 Runtime 拒绝！），而是严格以随后的真实 `AsideSnapshot` 更新阶段（如 `Idle` 或 `Starting`），下次发送按已成立 Worker 走 `Action::Ask`；
- **`ForceReclaim` 与 `AbandonRemote` 均以 Runtime 真实关闭/快照回执为准**，派发成功本身不直接移除标签。

```mermaid
stateDiagram-v2
    [*] --> DraftOnly : new_aside (懒创建，不占 Worker)
    DraftOnly --> Starting : Enter / ↑ (派发 Action::CreateAside)
    DraftOnly --> Closed : 点击标签 × (直接本地移除)

    Starting --> Running : Worker 回执就绪并开始回复
    Starting --> DraftOnly : 创建明确失败且 Worker 未成立 (恢复草稿，下次仍走 Action::CreateAside)
    Starting --> Idle : Worker 已成立、首发前被停止 -> 遵循随后真实 AsideSnapshot (保留草稿，下次走 Action::Ask)
    Starting --> Closing : 点击标签 ×

    Running --> WaitingRequest : 收到子 Agent 审批请求 (L2-ApprovalCard)
    WaitingRequest --> Running : 用户在审批卡批准/拒绝
    Running --> Idle : Worker 回执回合结束 (非激活底部则亮未读点)
    Running --> Running : 点击 ■ (发 StopAside，等待真实回执)
    WaitingRequest --> WaitingRequest : 点击 ■ (发 StopAside，等待真实回执)
    Running --> Closing : 点击标签 ×
    WaitingRequest --> Closing : 点击标签 ×

    Idle --> Running : 继续追问 (派发 Action::Ask；若失败清理待发状态并保留草稿)
    Idle --> Idle : 点击 保留为分支 (发 KeepAside -> Runtime 返回 Update::Preview 在主卡弹分支预览，不关闭旁聊！)
    Idle --> Closing : 点击标签 ×

    Closing --> Closed : 收到 Runtime 确认关闭回执，释放名额
    Closing --> ShutdownUnconfirmed : 关闭超时或失败 (展示 L3 清理恢复面板并聚焦抽屉)

    ShutdownUnconfirmed --> Closing : 点击 重试强制清理 (派发 ForceReclaim，等回执)
    ShutdownUnconfirmed --> ShutdownUnconfirmed : 强制清理失败回执 (维持恢复面板)
    ShutdownUnconfirmed --> ShutdownUnconfirmed : 首次点击 放弃远端跟踪 (记录 abandon_confirm_generation；换代/切签/Esc/重试自动失效)
    ShutdownUnconfirmed --> Closed : 二次确认派发 AbandonRemote 且收到真实关闭回执
```

---

### 4.2 功能二：Git 差异（GitDiff · 方案 A）

#### 页面深度树
- **L1 工作区差异**：`40px` 工具栏（Segmented Control `未暂存 | 已暂存` + `范围 ▾`）+ 虚拟化可折叠文件卡片列表 + `28px` 底栏
- **L2-A 差异范围选择子页（`review.choices.is_some()`）**：`40px` 工具栏（`‹ 返回` `diff-range-back` + 标题「选择差异范围」）+ 分区范围列表（工作区 / 暂存区 / 当前分支 `base → HEAD` / 会话轮次 / 提交历史）
- **L2-B 历史/指定范围差异视图（`review.range.is_some()`）**：`40px` 工具栏（`‹ 返回工作区` `diff-scope-reset` + 范围胶囊 + `范围 ▾`）+ 可选琥珀色过期条（`stale == true`：`文件已变化 · 只引用此版本`）+ 虚拟化可折叠文件卡片列表
- **L3 边界与引用态**：
  - `L3-VerifyingQuote`：点击增删行发 `review_read(range, Some(note))`，底栏显示「正在核对版本…」；核对通过且主卡非 IME 组合态 -> 写入主草稿（**必须保留原始行前缀 `+` / `-`，确保 `> +new` 契约满足 `tests.rs:5225`**）-> 关闭抽屉并聚焦主输入框；核对失败或主卡 IME 组合态 -> 停留当前页并在底栏提示刷新重试；
  - `L3-Loading / Notice / Truncated`：加载中、空改动、非 Git 仓库、缺失 Git、超时、不可用、截断只读。

#### 在途请求撤销与工作区恢复状态机（彻底修复 P0-02 与 P0-03，完全落于白名单内）
1. **缓存存放位置与生命周期（零改动 `events.rs` 的 Diff 回包分支）**：
   - 将 `diff_key: Option<Key>` 与 `workspace_diff_cache: Option<diff::Preview>` 直接存放于 `Composer`（**不放进 `Review` 结构体**，确保切 `未暂存/已暂存` 时执行 `Review::default()` 绝不误清 `diff_key` 与缓存！）；
   - `open_diff(key)` 打开时记录 `self.composer.diff_key = Some(key)` 并清空旧 `workspace_diff_cache = None`；
   - **写入缓存时机（在 `diff.rs:review_result` 内，无需触碰 `events.rs:2012`）**：当 `review_result` 即将用 L2-B 历史/指定范围差异覆盖 `self.composer.diff` **之前**，如果当前 `self.composer.review.range.is_none()` 且 `self.composer.diff` 处于 `Some(Preview::Patches { .. })`（即正位于工作区双标签视图），先将当前 `self.composer.diff.take()` 存入 `self.composer.workspace_diff_cache`（天然完整保留用户离开前所选的 `active` 标签——例如「已暂存」、折叠态与滚动位置！）。
2. **加载中门禁与派发失败兜底（杜绝永久加载）**：
   - 首次读取尚未返回（`self.composer.diff.is_none()`）时隐藏/禁用 `diff-range`；
   - 执行 `restore_workspace_diff(cx)` 时：
     - 若 `self.composer.workspace_diff_cache.take()` 存在：直接恢复至 `self.composer.diff`，立即回到用户离开前的精确标签（如「已暂存」）；
     - 若无缓存：先置 `self.composer.diff = None`（满足 `events.rs:2012` 的接收条件），再检查 `diff_key` 在当前 catalog 中仍有效后分配新 `request_id` + `drawer_next` 派发 `ComposerRequest::ViewDiff`；
     - 若 `diff_key` 已失效，**或 `dispatch(ComposerRequest::ViewDiff)` 返回 `false`（IPC 派发失败）**：**立即置 `self.composer.diff = Some(Preview::Notice("无法发起工作区差异读取，请重试"))`** 并在底部/空态提供「重试」按钮，绝不留在 `None` 永久加载！
3. **统一撤销函数 `cancel_diff_review(&mut self, cx)`**（供 `diff-range-back`、`diff-scope-reset` 与 `Esc` 共用）：
   - 立即调用 `self.drawer_next(events::sequence(), String::new())` 撤销一切在途 `ReadChange`（含范围读取、提交读取、引用行核对）；
   - 立即清空 `review.waiting = None`、`review.expected = None`、`review.note = None`、`review.error = None`、`review.choices = None`；
   - 若正在 L2-A 退回：若 `review.range.is_some()` 则回 L2-B，否则调 `restore_workspace_diff` 回 L1；
   - 若正在 L2-B 点「返回工作区」：清空 `review.range = None` 并调 `restore_workspace_diff` 回 L1；
   - 保证晚到的提交回包或引用核对回包被 `drawer_request` + `review.waiting` 双重拦截，绝不自动跳回历史页、不写草稿、不关抽屉！

#### 虚拟化折叠、锚点保位与键盘导航规范（修复 P1-02、P1-03、P2-02）
- **`Tab::new` 一次性预计算**（消除每帧重算 `anchors`）：
  - `rows: Rc<Vec<(Line, SharedString)>>`（原始行文本，**保持原有 `+` / `-` 开头用于 `Note.text` 构造**）
  - `anchors: Rc<Vec<Option<(String, usize, bool)>>>`（与 `rows` 1:1 对齐）
  - `line_numbers: Rc<Vec<Option<usize>>>`（删除行存旧行号、新增/上下文存新行号）
  - `file_index_of_row: Rc<Vec<usize>>` 与 `files: Vec<FileMeta { name, dir, header_row, adds, dels }>`
  - `max_line_no_digits: usize` -> 自适应行号槽宽度 `gutter_w = (max_digits.max(3) as f32 * 7.2 + 12.).max(34.)`（5~6 位行号绝不遮挡代码，P2-02）
  - `collapsed_files: HashSet<usize>` + `visible_indices: Vec<usize>`（每次更新 Patch 全量重置 `collapsed_files`）
- **折叠保留视觉锚点（含末尾哨兵与折行偏移安全保护，修复 P1-03）**：
  - 折叠/展开前先判空 `visible_indices.is_empty()`；读取 `top = tab.list.logical_scroll_top()`：
    - 若 `top.item_ix >= visible_indices.len()`（即 GPUI 末尾哨兵，例如用户刚按过 `End`）：折叠后直接恢复末尾定位 `ListOffset { item_ix: new_visible.len(), offset_in_item: px(0.) }`，**严禁裸下标 `visible_indices[top.item_ix]` 越界**！
    - 若 `let Some(&orig_idx) = visible_indices.get(top.item_ix)`：重算 `visible_indices` 后：
      - 若 `orig_idx` 仍在新 `visible_indices` 中：定位到其新 `vis_ix` 并保留原 `top.offset_in_item`；
      - 若 `orig_idx` 已被折叠隐藏（例如顶部是一条长折行代码，原偏移 60px）：回退定位到它所属文件的 `header_row` 对应的新 `vis_ix`，并将 **`offset_in_item` 重置为 `px(0.)`**，确保文件头稳稳落在视口顶部而不被大偏移滚出视口！
- **全文件折叠不误判空态**：判断空态看 `!tab.rows.is_empty()`（而非只看折叠后的代码行），全部折叠后仍保留所有文件头卡片。
- **渲染防重叠与原始引用保真**：
  - 视觉上拆分 `[行号槽 gutter_w] [14px 符号列 + / -] [flex_1 min_w_0 whitespace_normal 代码正文列（展示 strip_prefix('+'|'-')）]`，每行带 `.flex_none()` 保证多行折行扩展行高绝不重叠；
  - `Note.text` 继续保存 `rows[orig_idx].1.to_string()`（保留原始 `+` / `-` 前缀），100% 满足 `tests.rs:5225` 的 `> +new` 契约！
  - `debug_selector` 绑定 `comment-line-{orig_idx}`。
- **`diff_key` 严格边界**：
  - 当 `self.composer.review.choices.is_some()` 时，`diff_key` 不操作底层隐藏 Diff（`Tab / ← / → / Up / Down / PageUp / PageDown / Home / End` 全部忽略，防止切换隐藏 Tab 重置整个 Review）；
  - `Tab / ← / →` 仅在 `review.range.is_none() && review.choices.is_none()` 时切换 `未暂存 / 已暂存`；
  - `Home / End` 统一按 `visible_indices.len()` 计算。

---

### 4.3 功能三：会话详情（Details · 方案 B：Linear 紧凑键值表 + 双列操作网格）

#### 页面深度树
- **L1 会话详情（`detail.accounts == false`）**：
  1. **顶部 KPI 概览带**（`muted_bg` 全宽贴边、`border_b_1`）：左 `[Agent 品牌图标 16px] + [模型名 SEMIBOLD（超长可截断/换行）]`；右等宽胶囊显示上下文百分比/用量（如 `9% · 24.8K`，无回执显示 `暂无回执`）。
  2. **紧凑 `Key — Value` 属性表**（每行 **`min_h(px(30.))`** `py(5) px(12) border_b_1(border_subtle)`，单行左键右值，长文本/多行额度自动增高不裁切，修复 P2-03）：
     - `当前卡片`（`detail.title`）
     - `推理强度`（拆分展示或完整展示）
     - `会话权限`（带语义色胶囊，如无沙箱限制用高对比琥珀色）
     - `当前会话 · Agent 回执`（输入/输出或上下文用量）
     - `账号剩余额度与重置`（多行自动换行）
  3. **快捷操作双列网格**（`p(12)`，2 列等宽 `h(30px)` 圆角 `6px` 细描边按钮 + 13px 图标）：
     - `账号与服务商`（`details-agents`） | `账号范围`（`details-scope`，仅 L1 显示）
     - `连接诊断`（`details-diagnose`） | `重新连接`（`details-reconnect`）
     - `反馈给码头`（`details-matou-feedback`）
  4. **本卡外接工具（`Session tools`）**：
     - 紧凑分节标题行 + 右侧细描边按钮 `检查连接`（`inspect-mcp`，忙碌时禁用为「空闲后可检查」，读取中为「正在检查…」）+ 动态 `agent-panel` 描边小按钮（`管理插件` / `MCP 设置` / `钩子`）；
     - **L2-B MCP 清单展开**：每行 `[7px 语义状态点] + [服务名] + [状态文字] + [N 项工具 胶囊]`（7 态全覆盖：`Connected` 绿、`Connecting` 蓝、`SignIn` 琥珀、`Failed` 红、`Configured/Disabled/Unknown` 灰；空列表与读取失败各有明确单行提示）。
  5. **目录分区（`Directories`）**：
     - `当前卡片` 与 `工作空间` 各自单行紧凑排布：左侧上下「标签 + 等宽路径（ellipsis）」，右侧紧邻两个 `26x26px` 细描边图标按钮 `复制`（`copy-dir-{i}`）与 `打开目录`（`reveal-dir-{i}`）。
  6. **显示与输入分区（`View and input`）**：
     - 紧凑提示 `self.preferences.hint` + 3 等分细描边按钮：`会话偏好`（`details-options`）/ `外观`（`details-style`）/ `语言`（`details-language`）。
  7. **本卡活动 · 点击定位分区（`activity.rs`）**：
     - 5 态紧凑圆角筛选胶囊（`全部 / 进行中 / 需关注 / 已完成 / 子任务`）+ 紧凑活动行；超过 150 条上限时末尾展示弱色提示「仅显示最近 150 条活动」；无可定位锚点的行显示为不可点击态（无指针手势与 hover 背景）。

- **L2-A 账号与使用范围子页（`detail.accounts == true`）— 彻底修复 P0-05 延迟入口污染**：
  - **保持 `workspace.rs` 0 行改动，且绝不靠裸布尔值产生入口污染！**
  - 真实状态流转（结构体为 `inspector::Details`，`continuation.rs:664` 真实签名为 `session_details(title, workspace, limits, accounts, related, cx)`）：
    1. **`details-scope` 按钮单独处理（不复用通用关闭闭包）**：点击时**不先调用 `v.dismiss_drawer(cx)`**（避免抽屉闪退、焦点跳回主卡与提前撤销当前 `drawer_generation`）；
    2. 若当前有在途 MCP 检查（`detail.reading.is_some()`），先置 `detail.reading = None` 并调用 `drawer_next` 撤销该 MCP 请求，防切回后永久卡在「正在检查…」；
    3. 读取当前详情抽屉的实时租约身份 `origin = (lease.card_id.clone(), lease.drawer_generation, lease.scope)`，在 `inspector::Details` 上保存 `pending_return = Some(DetailsReturnSnapshot { origin, activity_filter, inventory })`，随后派发 `AgentCardAction::AccountScope`；
    4. **主动清除所有外部账号入口（彻底堵死 Workspace 拒绝后的入口污染）**：
       - 在 `continuation.rs:692–693`（处理外部 `/account`、`/login`、`/auth`、`/logout` 命令派发 `AgentCardAction::AccountScope` 之前），**必须显式执行 `self.composer.inspector.pending_return = None;`**；
       - 同时在 `open_drawer` / `dismiss_drawer` / `session_details(accounts=false)` 时均清空 `pending_return = None`；
       - 这样即便发生「详情内点 `details-scope` -> Workspace 提前拒绝且未关闭原详情抽屉（`drawer_generation` 未变） -> 用户随后执行 `/account`」，外部入口也会在派发前主动清空 `pending_return`，绝不可能污染外部直达的账号范围页！
    5. 当 `workspace.rs` 经 `window.defer` 扫描当前画布真实同 Agent 卡片并回调 `session_details(title, workspace, limits, accounts, related, cx)` 时：
       - **严格匹配身份**：仅当 `accounts == true` **且** `pending_return` 存在 **且** 当前共享抽屉仍处于 `DrawerKind::Details` 且其 `(card_id, drawer_generation, scope)` **精确等于** `pending_return.origin` 时，才将 `pending_return` 转为生效的 `return_snapshot` 挂到新建的 `inspector::Details` 上；否则立即丢弃 `pending_return`；
    6. 在 L2-A 页面顶部：仅当 `return_snapshot.is_some()` 时展示紧凑返回条 **`‹ 返回会话详情`**（`id("details-back")`、`debug_selector("details-back")`）；点击后切回 `detail.accounts = false`，恢复 `activity_filter` 与缓存的 `inventory`（`reading = None`），并调用 `drawer_next` 撤销任何残留租约，瞬时回到 L1 详情。
    7. 页面内容：顶部紧凑展示「本画布使用同一 Agent 的卡片（真实数量 + 卡片名）」键值行 + 柔和描边多账号与厂商登录边界说明卡，隐藏重复的「账号范围」按钮。

- **L3 动作跳转与抽屉生命周期（按右侧并排抽屉第一性原理优化）**：
  - **关闭抽屉并跳外页 / 交还舞台**：
    - `账号与服务商`、`连接诊断`、`反馈给码头`、`会话偏好`、`外观`、`语言`、`管理插件/MCP 设置/钩子`、`重新连接`；
    - **`点击待审批活动打开审批卡`**（需要用户立即在主卡审批，收起抽屉）；
    - **窄窗（`window.viewport_size().width < px(960.)`）下点击普通活动行**（窄窗抽屉会遮挡主卡，自动收起以露出定位目标）。
  - **留在抽屉内原地更新（宽窗可连续定位不反复重开详情！）**：
    - **`宽窗（>= 960pt）下点击普通本卡活动行`**：直接在左侧主时间线滚动定位到目标消息、停止自动跟随，**保持右侧详情抽屉打开**，方便连续扫查多条工具调用；
    - `账号范围 ↔ 返回会话详情`、`检查连接（MCP）`、`复制路径`、`打开目录`、`切换本卡活动 5 态筛选胶囊`。

---

### 4.4 功能四：项目文件（Files · 方案 A）

#### 页面深度树
- **L1 目录浏览（`Page::Folder(rows, partial)`）**：
  - `38px` 顶部工具栏：左为**可点击路径面包屑**（点击父级分段调用 `browse_relative`），右为 `26x26px` 紧凑图标工具栏（`上一级` `browse-up`、`选择目录` `browse-roots`、`复制路径` `file-copy-path`、`外部编辑器` `file-editor`）；
  - `30px` 紧凑文件/目录行（`project-file-{n}`，目录用强调文件夹图标，文件用文档图标），512 项截断提示条；
  - 底部粘性动作条（受通用安全规则守卫，见下）。
- **L2-A 目录切换子页（`Page::Directories(choices)`）— 彻底修复 P0-04**：
  - 进入 `Page::Directories` 时：
    - **隐藏/禁用 `browse-roots` 按钮**，杜绝重复进入覆盖原快照；
    - 保存 `return_snapshot = Some(FilesReturnSnapshot { root, path, local, page: p.page.take() })`；
    - 推进 `files.sequence = events::sequence()` + `drawer_next(sequence, String::new())`，自动使进入前仍在飞行的读取请求失效。
  - 顶部显示 **`‹ 返回`** 按钮（`id("files-dirs-back")`、`debug_selector("files-dirs-back")`，与 `Esc` 共用 `exit_files_directories`）；
  - **`exit_files_directories` 唯一恢复契约**：
    - 立刻推进 `files.sequence = events::sequence()` + `drawer_next`，**彻底撤销任何晚到的系统目录选择器回调（`select-other-reference`）**！
    - 按进入前快照精确恢复：

| 进入目录选择页前状态 | 点击 `‹ 返回` 或按 `Esc` 恢复行为 |
| --- | --- |
| 已加载目录（`Some(Folder)`） | 恢复原 `(root, path, local, Folder)` |
| 已加载文本/图片预览（`Some(Text \| Image)`） | 恢复原 `(root, path, local, page)` |
| 正在读取中（`None`） | 恢复 `(root, path, local)` 并用**新 `sequence`** 立即重发 `browse_relative` 读取原路径（杜绝永久加载！） |
| 读取失败/不支持（`Some(Failure \| Unsupported)`） | 恢复原失败/不支持页及可用操作 |
| 系统选择器点击取消 | 留在 `Page::Directories` |
| 在选择器选中新目录 | 清空 `return_snapshot`，调用 `open_project_root` 重新计算 `local` 并读取新目录 |

- **L2-B 文本预览（`Page::Text(text, partial)`） & L2-C 图片预览（`Page::Image(image)`）**：
  - 顶部保留面包屑与复制/外部编辑器图标按钮；
  - 文本装入圆角浅底预览卡（`rounded(10)`、`muted_bg` + `border`，顶部文件名 + 可选 `只读预览前 128 KiB` 徽标，正文 `project-preview` 可划选）；图片居中展示在圆角预览框内（`h(240)` `ObjectFit::Contain`）。
- **L3 边界态**：
  - `None`（读取中）：居中「正在读取…」；
  - `Page::Unsupported`：居中图标 +「暂不支持预览此类文件」+ 若有可用外部编辑器则给出一键外部打开按钮；
  - `Page::Failure`：居中提示 + 若非根目录显示「返回上一级」，**若已在根目录则提供「重试」与「选择其他目录」入口**（修复 P1-08 根目录失败无路可退）。
- **全页面通用安全权限守卫（修复 P1-08）**：
  - 所有页面（Folder / Text / Image）共享通用准入条件：`p.local && !p.path.as_os_str().is_empty() && self.composer.allows_files(references)`；
  - 其中 **`添加图片`（`file-use-image`）额外要求当前必须处于图片预览页 `matches!(p.page, Some(Page::Image(_)))`**（保留 `files.rs:463–466` 的 `!references && !image` 判断，绝不在目录或文本页出现「添加图片」）；
  - 外部目录（`!p.local`）**无论图片还是文本均严禁展示「引用路径 / 添加图片」**，只显示本机只读提示与手动复制路径；
  - 保持原有 `prepare_files()` 管线、敏感文件过滤、符号链接拒绝与根目录越界检查 100% 不变。

---

### 4.5 功能五：技能正文（SkillPreview · 方案 A，修复 P1-09）

- **L1 加载态（`body.is_empty()`）**：居中柔和提示「正在核对技能…」。
- **L1/L2 就绪态**：
  - 顶部提示条（`accent_soft` + `icons/book-open.svg`）：「只读预览 · 仅展开可编辑文字，不运行命令或附带权限」；
  - 主体圆角文档预览卡（`rounded(10)`、`muted_bg` + `border`）：
    - `36px` 卡头：左等宽 `skill_title / SKILL.md`；右 `复制` 图标按钮 + 主色小按钮 **`放入主输入框`**（`expand-skill-body`）；
    - 正文区：`skill-body-preview` 可滚动可划选。
- **L3 二次核对、防重提交与显式反馈（修复 P1-09）**：
  - 在 `Continuation` 上维护 `skill_verifying: bool`（与当前 `lease` 绑定）：点击 `放入主输入框` 调用 `request_skill_text` 时，**仅当 `dispatch()` 返回 `true` 才置 `skill_verifying = true`**（按钮显示「正在核对…」并禁用）；若 `dispatch()` 返回 `false` 或旧 `Key` 已无法通过 `lookup()`（技能被删除或版本变更），保持按钮可用并立刻在抽屉内显示明确失败/失效反馈（提示关闭并重新选择技能），绝不永久禁用按钮！
  - 二次核对返回时（`skill_read()` 回调内无 `Window` 参数，归焦复用既有延迟归焦字段 `self.composer.continuation.focus = true`，见 `continuation.rs:1370–1375`）：
    - 若租约已失效：静默丢弃；
    - 若主输入框正在 IME 组合态：置 `skill_verifying = false`，在抽屉内给出明确轻量反馈「主输入框正在输入法组字，请先完成组字再放入」，保留草稿不误写；
    - 若技能已被删除、版本变化或正文与当前预览不一致：更新预览正文（或展示错误反馈「技能内容已更新，请核对后重新放入」），置 `skill_verifying = false`，不静默无响应；
    - 若核对一致：写入主草稿、关闭抽屉、设置 `self.composer.continuation.focus = true` 延迟归还焦点给主输入框。

---

### 4.6 功能六：旧段记录（PreviousSegments · 方案 A，彻底修复 P0-07 FIFO 契约）

- **FIFO 队列绝对不可截断（P0-07 铁律）**：
  - Runtime 旧段回包 `Update::Read { title, rows, partial }` 与旧段错误均无请求 ID，前端严格依赖 `s.archive_pending: VecDeque<DrawerAsyncToken>` 按到达顺序 `pop_front()` 配对；
  - **任何时候（点击新旧段、点击 `‹ 返回列表`、按 `Esc`、切卡）均严禁删除或截断 `archive_pending` 中尚未收到回包的占位项！**
  - 唯一隔离机制：每次点击旧段或返回列表时调用 `drawer_next(events::sequence(), ...)` 推进最新租约令牌，并仅在 `dispatch(OpenArchive)` 返回 `true` 时 `archive_pending.push_back(token)`；当旧回包（无论成功还是失败）先到达时，`pop_front()` 弹出旧令牌、`!drawer_accepts(&token)` 校验失败 -> **静默丢弃（绝不展示旧内容、绝不污染当前页的 `archive_error`！）**，保留队列中后续最新请求的精确对齐！
- **L1 旧段列表（`reading: None`）与既有测试兼容（`tests.rs:5085–5107`）**：
  - 点击某段发出 `OpenArchive` 后，**保持 `reading: None` 留在列表页直到 `Update::Read` 成功返回再切入 `reading: Some(title)`**，并在列表页记录 `archive_loading_id: Option<String>` 于对应卡片行内展示柔和「正在读取…」状态（同时允许用户直接改点另一段，最新点击推进 `drawer_next` 生效！）；
  - 若读取失败（匹配最新令牌的错误回包到达）：清空 `archive_loading_id`，在列表顶部展示柔和警告卡 `archive_error`，用户可直接再次点击原 `segment-entry` 重试——**100% 兼容 `tests.rs:5085–5107`「点 `segment-entry` -> 注入错误 -> 再次点 `segment-entry` 重试 -> 收到正文 -> 点 `segment-back`」契约！**
  - 逆序双层圆角卡片（`segment-entry`）：第一行加粗标题 + 右侧 `N 条` 胶囊；第二行分段序号 + `查看对话 ›`（读取中显示「正在读取…」）；空列表展示居中柔和空态；
  - 列表滚动使用持久化 `ScrollHandle`（置于 `Continuation`），从 L2 点 `‹ 返回列表` 时**保留原列表滚动位置**。
- **L2 旧段阅读页（`reading: Some(title)`）**：
  - 顶栏标题同步显示当前段标题；顶部 `36px` 粘性返回条（`‹ 返回列表` `segment-back`，点击清空 `reading`、`archive_body` 并推进 `drawer_next` + 可选琥珀色 `节选文字` 徽标）+ 右对齐用户气泡与左对齐助手气泡（`segment-{n}`，与旁聊视觉统一）。

---

## 5. 改动白名单、禁碰区与测试锚点清单

### 允许改动白名单
- `apps/native/desktop/src/right_drawer.rs`（`DrawerPalette` 对比度派生、统一 `48px` 顶栏与通用视觉组件）
- `apps/native/desktop/src/conversation_view/composer/mod.rs`（抽屉专用 UI 状态字段与抽屉内部请求撤销/恢复辅助方法，不动主输入框与全局协议）
- `apps/native/desktop/src/conversation_view/composer/continuation.rs`（抽屉顶栏、`Aside`、`SkillPreview`、`PreviousSegments` 视觉、捕获阶段 `Esc`、单行滚动标签、`refresh_aside_skins` 封装、以及 `session_details()` 内账号范围返回快照的局部消费逻辑）
- `apps/native/desktop/src/conversation_view/composer/diff.rs`（`GitDiff` 分段控件、预计算可折叠虚拟化文件卡、视觉锚点保位、`cancel_diff_review` 与工作区缓存保存/恢复）
- `apps/native/desktop/src/conversation_view/composer/inspector.rs`（`Details` 方案 B 键值表、双列操作网格、MCP 7 态、L2 账号范围入口独立处理与返回恢复）
- `apps/native/desktop/src/conversation_view/composer/activity.rs`（配合详情方案 B 精修活动筛选胶囊、150 条上限提示、不可定位项样式，以及宽窗 `>= 960pt` 普通活动定位保持抽屉打开 / 窄窗与待审批请求收起抽屉）
- `apps/native/desktop/src/conversation_view/composer/files.rs`（`Files` 面包屑路径栏、图标工具栏、`exit_files_directories` 恢复与租约撤销、预览框、根目录失败恢复）
- `apps/native/desktop/src/conversation_view/composer/events.rs`（**仅限两处精准改动**：① `refresh_composer_editors` 内新增 1 行 `self.refresh_aside_skins(cx);`；② `recording_focus` 的 `escape` 分支先调 `step_back_drawer_transient(cx)` 退回临时选择器再收抽屉，共约 6 行；其余 0 行改动）
- `apps/native/desktop/src/conversation_cards.rs`（**仅限 L1238–1255 审批编辑器 `capture_key_down` 内补充组字态按 `Esc` 主动取消预编辑的约 5 行代码；其余 0 行改动**）
- `apps/native/desktop/src/conversation_view/composer/tests.rs`（补充全量正反例单测）

### 严格禁碰区（机械核对 0 行改动）
- `apps/native/runtime/**`
- `apps/native/core/**`
- `apps/native/desktop/src/workspace.rs`（**严格 0 行改动**）
- `apps/native/desktop/src/workspace_drag.rs`、`settings_shell.rs`、`rename_input.rs`、`terminal_surface.rs`、`apps/native/terminal/**`
- `main` 分支与 `/Applications/码头.app`

### 测试锚点分类清单（精确对齐真实源码）

| 类别 | 必须保留的既有锚点 | 本次新增锚点 |
| --- | --- | --- |
| `debug_selector` | `right-drawer`、`aside-tab-{n}`、`aside-add`、`aside-scroll`、`bring-back-{n}`、`aside-reclaim`、`aside-abandon`、`side-send`、`git-tab-{i}`、`comment-line-{i}`、`project-file-{n}`、`project-preview`、`expand-skill-body`、`segment-entry`、`segment-back` | `drawer-close`、`side-keep`、`diff-range-back`、`diff-scope-reset`、`details-back`、`files-dirs-back` |
| 元素 `.id()` | `drawer-close`、`("aside-close", n)`、`side-keep`、`diff-range`、`review-choices`、`conversation-details`、`details-agents`、`details-scope`、`details-diagnose`、`details-reconnect`、`details-matou-feedback`、`inspect-mcp`、`details-options`、`details-style`、`details-language`、`copy-dir-{i}`、`reveal-dir-{i}`、`project-list`、`browse-up`、`browse-roots`、`file-copy-path`、`file-editor`、`file-use-path`、`file-use-image`、`select-other-reference` | `diff-range-back`、`diff-scope-reset`、`details-back`、`files-dirs-back` |
| 可选文本标识 | `skill-body-preview`、`aside-line-{n}`、`segment-{n}`、`preview:{seq}` | — |

---

## 6. 强制验收矩阵（自动化单测 + 实机视觉）

### 6.1 必跑反例自动化单测（在保留既有 153 个 Composer 单测全绿基础上新增）

| 模块 | 必须覆盖的反例场景 | 通过标准 |
| --- | --- | --- |
| Aside | 中文组字连续两次 `Esc`；审批卡内部编辑器中文组字连续 `Esc` | 旁聊编辑器第 1 次取消组字、第 2 次收起抽屉回主卡；审批卡内部编辑器第 1 次主动取消组字、第 2 次退出审批编辑、仍不收起抽屉 |
| Aside | `Shift+Enter` 换行、多行超高、切标签再切回、发送回执到达 | 不误发、不裁切、保留各自草稿与光标、回执不冲新草稿 |
| Aside | 320px 窄抽屉放 5 个长中文标题（及英文界面） | `+` 与关闭按钮始终可见、标签横向可滚、点标签 `×` 不触发切签 |
| Aside | Worker 创建失败后重发；vs Worker 已成立、首发前点停止后重发 | 创建失败回 `DraftOnly` 重发 `CreateAside`；已成立停止保草稿并遵循 `AsideSnapshot` 走 `Ask` 不重复创建 |
| Aside | 点击 `保留为分支` 后取消主卡分支预览 | 原旁聊仍然存活完好 |
| Aside | `abandon_confirm_generation` 后切标签 / 跨卡切回 / 收抽屉 / 按 `Esc` | 危险确认状态天然失效，必须重新两步确认 |
| Diff | 已暂存 -> 进历史范围 -> 返回工作区；无缓存且 `dispatch(ViewDiff)` 失败 | 有缓存恢复「已暂存」及原内容；无缓存派发失败明确报错可重试、不永久加载 |
| Diff | 提交读取中 / 引用核对中点 `‹ 返回` 或 `Esc`，随后旧回包到达 | 撤销请求编号，晚包不跳回历史页、不写草稿、不关抽屉 |
| Diff | 折叠中间文件后引用后续文件增删行；按 `End` 后立即折叠；顶部长折行被折叠 | 路径/行号/`> +new` 准确；无数组越界；折行被折叠时文件头 `offset=0` 留在视口 |
| Diff | 全部文件折叠后按 `Home / End / Tab`，及范围选择页按 `Tab` | 无越界、不误显空态、范围选择页不切换隐藏 Tab |
| Files | 目录读取中点「选择目录」再点 `‹ 返回` / `Esc` | 撤销选择器请求并用新 `sequence` 重读原路径，不永久加载 |
| Files | 退出目录选择器后晚到系统回调到达 | 被 `sequence` + `drawer_request` 拦截，不自动切目录 |
| Files | 外部目录文本与图片预览、根目录读取失败 | 外部目录不出现引用/加图按钮（非图片页也不现加图）；根失败提供重试/选目录入口 |
| Details | 3 张同 Agent 卡片从详情进「账号范围」再点 `‹ 返回会话详情` | 真实显示 3 张卡名；返回后保留原有 MCP 清单与活动筛选 |
| Details | `AccountScope` 被 Workspace 拒绝后，用户再执行 `/account` `/logout`；MCP 检查中进账号范围再返回 | 外部直达不继承旧返回按钮；原 MCP 请求被撤销不卡在「正在检查…」 |
| Details | 宽窗（>=960pt）与窄窗（<960pt）点击普通活动、点击待审批活动、活动超 150 条 | 宽窗普通活动原地滚动定位且保持抽屉打开；窄窗普通活动与待审批活动收起抽屉；超 150 条展示上限提示 |
| Skill | 二次核对 `dispatch` 失败、正文变化、主卡 IME 组字中 | 失败立刻恢复按钮并提示；不静默失败，保留草稿，成功时延迟归焦主输入框 |
| Previous | 旧段 A -> 返回/改点 -> 旧段 B（A 先成功 / A 先失败 / 切卡后晚包）；原测试重试路径 | FIFO 占位不删不错位，只展示 B 且 B 不显 A 的错误；`segment-entry` 错误重试契约全绿；返回保留滚动位置 |
| 全局 | 录音中开只读抽屉（普通 L1 及 Diff/Files 临时选择器 L2）连续按 `Esc`；旁聊存活期间浅色→深色→二号机换肤；`DrawerPalette` 对比度单测（`#FFFFFF` / `#151517` / `#F8EFE0`） | 临时选择器第 1 次 `Esc` 退回 L1、第 2 次收抽屉，全程不停录音不抢焦；旁聊编辑器与审批卡同步换肤；全部皮肤关键文字对比度 ≥ 4.5:1 |

### 6.2 门禁与实机视觉验收
- `pnpm check:identifiers` 0 违规；`git diff --name-only` 机械核对禁碰区 0 行改动；
- 实机启动桌面端（覆盖 **浅色 / 深色 / 二号机** + **320px 窄抽屉中英文检查**），逐张人工核对 6 个面板的 L1/L2/L3 界面与 Mockup 一致、无文字重叠、无截断错位、`48px` 顶栏与主窗口齐平。
