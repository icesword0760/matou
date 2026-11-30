# 会话卡片自定义宽度与固定排序设计

日期：2026-11-30

## 1. 背景与目标

当前 Matou 原生桌面端（`apps/native`）的会话卡片轮播（Carousel）存在两个强自动行为，用户在希望保持稳定工作台布局时会感到干扰：

1. **宽度完全自动伸缩**：卡片没有单卡持久宽度。宽屏下未聚焦卡片按窗口均分列宽，悬停或选中时自动撑开至最多 `620px`，移开或失焦后又缩回去。用户想把某张终端/AI 卡拉宽（例如看宽输出或长日志）并保持这个宽度时，没有手段。
2. **排序强制按最近活动重排**：卡片始终按 `last_user_interaction_seq DESC, sibling_created_seq ASC` 排序，每次在卡片里交互并切换焦点后，活跃卡片都会自动跳到最左侧。用户希望可以关闭这种动态排序，并在固定顺序下自己调整卡片位置。

### 目标

- **单卡手动拖拽改宽**：任意会话卡片可在不低于最小宽度的前提下，按住右边缘手动拖拽调整宽度；拖完后仅该张卡锁定为所拖宽度（停止悬停/聚焦自动伸缩），并在重启 App 后保持；未手动拖过的卡片保持原有自动宽度与伸缩行为。
- **动态排序设置开关**：在设置「通用」分组下新增 **「会话卡片」**（英文 `Session cards`）设置页，提供动态排序开关（默认开启，保持老用户习惯）。
- **零跳动冻结顺序**：关闭动态排序的瞬间，所有工作区/画布/层级的卡片按**此刻实际展示的顺序**冻结，不回退到创建时间顺序；冻结之后新创建的卡片按创建顺序排在末尾。
- **固定顺序下支持拖拽换位**：动态排序关闭时，按住卡片标题栏空白处可左右拖拽调整卡片顺序，拖完后持久化并在重启 App 后保持；`mt` 宿主管控查询到的卡片顺序与界面保持一致。

### 非目标与反目标

- **非目标**：不改动分屏模式（Split View）的分割条拖拽逻辑；不对未落库的临时 `team_cards`（Agent Team 成员卡片）提供拖拽排序或持久化宽度；不改变 DAG 视图节点的自由布局。
- **反目标**：
  - 关闭动态排序瞬间屏幕上的卡片发生任何位置跳动。
  - 拖拽卡片宽度时把卡片缩到低于最小宽度，或松手/失焦/重启后弹回自动宽度。
  - 拖拽排序过程中频繁触发现有终端 PTY 重绘或尺寸变更导致内容闪动。
  - 拖拽卡片宽度或排序时与滚动画布、边缘自动浏览、按钮点击、标题双击重命名冲突。

---

## 2. 方案选型（Approaches）

| 方案 | 做法 | 优点 | 代价 / 风险 | 结论 |
| --- | --- | --- | --- | --- |
| **方案一：SQLite 成员表加两列 + 复用 `preferences` 表** | Migration v37 给 `session_canvas_memberships` 新增 `fixed_order_seq INTEGER` 与 `custom_width REAL` 两列；动态排序开关存进现有 `preferences` 表（key `canvas.dynamicCardSort`）。关闭动态排序时后端单事务冻结所有现存画布/层级的顺序。 | 全工作区一次性零跳动冻结；单卡宽度跟 session 走，父卡关闭引起子卡重挂层级也不丢；与 `scene_geometry` 高频写入的 `scrollLeft` 完全隔离，无 JSON 并发覆盖；`project_scene_graph` 与 `host_control`（`mt`）天然共享同一套排序。 | SQLite schema 版本从 36 升到 37（项目既有升级与升级前自动备份机制成熟；仅升级后库不可用旧版安装包直接打开）。 | **已选定** |
| 方案二：塞进现有 `scene_geometry` JSON | 不升 schema 版本，在 `session-group:<scene>:<parent>` 的 `geometry_json` 中增加 `fixedOrder` 和 `cardWidths`。 | 不增加 migration。 | `save_geometry` 在滚轮/滑动时每 50~180ms 高频写入同一条 JSON，容易与排序/宽度写入互相覆盖；父卡删除导致 `owner_key` 变更时宽度会丢失；SQL 层按 JSON 数组排序复杂度高。 | 淘汰 |
| 方案三：纯前端本地 JSON 文件 | 桌面端自存开关、顺序与宽度。 | 不动 runtime / core。 | 关闭动态排序时前端没有其他未打开画布的顺序，切过去会跳动；`mt` CLI 与界面顺序脱节。 | 淘汰 |

---

## 3. 数据模型与持久化（`matou-native-core`）

### 3.1 SQLite Migration v37

在 `apps/native/core/schema/migrations.json` 新增 `version: 37`，名称 `session-card-width-and-fixed-order`（按 `migrations.rs` 规则计算 `checksum` 与 `legacyChecksum`）：

```sql
ALTER TABLE session_canvas_memberships
  ADD COLUMN fixed_order_seq INTEGER;

ALTER TABLE session_canvas_memberships
  ADD COLUMN custom_width REAL
  CHECK (custom_width IS NULL OR custom_width >= 260.0);
```

说明：
- 仅做两列可空 `ALTER TABLE ... ADD COLUMN`，不重建表、不触发外键迁移风险。
- `custom_width` 单位为逻辑像素（`pt`/`px`），`NULL` 表示自动宽度；非 `NULL` 时强制 `>= 260.0`。
- `fixed_order_seq` 为 `NULL` 表示尚未分配固定序号（例如新创建的卡片，或动态排序尚未关闭过）；排序时 `NULL` 永远排在有固定序号的卡片之后，并按 `sibling_created_seq ASC, sessions.id ASC` 递增排列。

### 3.2 动态排序偏好（`preferences` 表）

复用现有 `preferences(key TEXT PRIMARY KEY, value_json TEXT, updated_at INTEGER)` 表：

- Key：`canvas.dynamicCardSort`
- Value JSON：`{"enabled": true}`（未记录或解析异常时默认 `true`，保证升级后老用户行为不变）
- 读写接口封装在 `matou-native-core`（例如 `session_graph::read_dynamic_card_sort` / `set_dynamic_card_sort`）。

### 3.3 排序规则与冻结语义

#### 展示排序 SQL

在 `project_scene_graph`（`apps/native/core/src/session_graph.rs`）和 `host_control`（`apps/native/runtime/src/host_control.rs`）中，根据 `dynamic_card_sort` 读取结果决定同一层级（相同 `scene_id` 与 `COALESCE(parent_session_id, '')`）内的排序：

- **动态排序开启（`enabled == true`）**：保持现有逻辑不变
  ```sql
  ORDER BY
    COALESCE(structural.to_session_id, ''),
    membership.last_user_interaction_seq DESC,
    membership.sibling_created_seq ASC,
    sessions.id ASC
  ```
- **动态排序关闭（`enabled == false`）**：
  ```sql
  ORDER BY
    COALESCE(structural.to_session_id, ''),
    CASE WHEN membership.fixed_order_seq IS NULL THEN 1 ELSE 0 END ASC,
    membership.fixed_order_seq ASC,
    membership.sibling_created_seq ASC,
    sessions.id ASC
  ```

#### 兼容只跑了部分旧 migration 的测试库（工程决策）

类似 `session_graph.rs` 中已有的 `has_fork_progress` 检查，查询前通过 `pragma_table_info('session_canvas_memberships')` 检查是否存在 `fixed_order_seq` / `custom_width` 列，避免旧 fixture 测试库报错。

#### 切换动态排序开关时的原子行为

调用 `set_dynamic_card_sort(db, command, enabled, now)` 时在同一事务内完成：

1. **从开 → 关（`enabled == false`）**：
   - 将 `session_canvas_memberships` 表中的**全部现存成员行**（包含活跃卡片、已停止 `archived_at IS NOT NULL` 卡片以及独立窗口占位卡片——即所有会在画布层级中渲染的持久化卡片）按 `(scene_id, COALESCE(structural.to_session_id, ''))` 分组，在每组内严格按**当前展示顺序**（`last_user_interaction_seq DESC, sibling_created_seq ASC, session_id ASC`，注意不提前冲刷 `pending_user_interaction_seq`，以确保与当前屏幕上所见 100% 一致）用 `ROW_NUMBER()` 计算 `1, 2, 3, ...`，写入 `fixed_order_seq`。
   - 写入 `preferences['canvas.dynamicCardSort'] = {"enabled": false}`。
   - **不清空 `last_user_interaction_seq`**：后台交互记录仍可继续累积，供 DAG 节点详情的“活动记录 #N”显示，且用户以后重新打开动态排序时可平滑衔接。
2. **从关 → 开（`enabled == true`）**：
   - 写入 `preferences['canvas.dynamicCardSort'] = {"enabled": true}`。
   - 立即按动态排序规则投影当前图。
   - 若用户之后再次从开 → 关，会再次按届时屏幕上的实时顺序重新快照 `fixed_order_seq`，保证“每次关掉都不跳动”。
3. **固定顺序下新建卡片（含 Shell、Fork、Sibling、Child 等）**：
   - 新插入的 `session_canvas_memberships` 行默认 `fixed_order_seq = NULL`。
   - 由于排序规则中 `NULL` 排在所有已冻结卡片之后，并按 `sibling_created_seq ASC` 排列，新建卡片天然按创建顺序追加在当前层级末尾，且不打乱已有顺序。
4. **父卡被删（`RemoveScope::NodeOnly`）导致子卡提升到上级层级**：
   - 子卡的 `custom_width` 保留在 `session_canvas_memberships` 上，不丢失。
   - 若处于固定顺序模式，提升过来的子卡 `fixed_order_seq` 设为 `NULL`（使其按创建顺序追加到新层级末尾，不与目标层级原有的 `fixed_order_seq` 发生编号冲突）。

### 3.4 固定顺序重排与单卡宽度更新命令（Core）

1. **重排卡片：`reorder_session_cards`**
   - 输入：`scene_id: String`, `parent_session_id: Option<String>`, `ordered_session_ids: Vec<String>`, `now: i64`
   - 校验：
     - 当前 `dynamic_card_sort` 必须为 `false`（开启状态下拒绝重排，防止误改）。
     - `ordered_session_ids` 不能包含重复 ID，且其中每个 ID 必须确实属于 `(scene_id, parent_session_id)`。
     - 若并发期间该层级刚新增了不在 `ordered_session_ids` 中的卡片，将传入列表按 `1..=N` 写入 `fixed_order_seq`，未包含但同层存在的卡片紧随其后按原顺序编为 `N+1..`，保证不会丢卡或乱序。
   - 提交后返回更新后的 `project_scene_graph`。

2. **设置 / 清除单卡宽度：`set_session_card_width`**
   - 输入：`scene_id: String`, `session_id: String`, `custom_width: Option<f64>`, `now: i64`
   - 校验：
     - `session_id` 必须属于 `scene_id` 的 `session_canvas_memberships`。
     - 若为 `Some(w)`，必须是有限数值（`w.is_finite()`）并四舍五入/截断到合理精度（如 `.round()` 或保留 1 位小数），且 `>= 260.0`（低于 260 时拒绝或由上层先夹紧再校验 `>= 260.0`）。
     - 若为 `None`，将 `custom_width` 置为 `NULL`（恢复自动宽度）。
   - 提交后更新 `session_canvas_memberships.custom_width`，并返回更新后的 `project_scene_graph`（或由 runtime 广播更新后的图）。

### 3.5 Graph 投影扩展

`project_scene_graph` 返回的 JSON 中新增：
- 顶层字段：`"dynamicCardSort": bool`（方便桌面端随时与后端权威状态同步）
- 每个节点新增可选字段：
  - `"customWidth": f64`（仅非 `NULL` 时输出，或显式输出 `null`；建议用 `insert_optional` 风格仅存在时输出）
  - `"fixedOrderSeq": i64`（仅非 `NULL` 时输出，供测试与调试观测）

---

## 4. Runtime 协议与宿主管控（`matou-native-runtime`）

### 4.1 新增 Command 与 Event

在 `apps/native/runtime/src/host.rs` 中新增：

- `Command::SetCardDynamicSort { request_id: u64, enabled: bool }`
  - 非只读模式下执行 `set_dynamic_card_sort`，重新投影当前激活 scene 的 graph 并下发 `Event::Graph`（含最新 `dynamicCardSort`）以及结果回执 `Event::CardSettingsResult`（或复用简洁回执让 Settings 感知保存成功/失败）。
- `Command::ReorderSessionCards { scene_id: String, parent_session_id: Option<String>, ordered_session_ids: Vec<String> }`
  - 非只读模式下执行 `reorder_session_cards`，下发最新 `Event::Graph`。
- `Command::SetSessionCardWidth { scene_id: String, session_id: String, custom_width: Option<f64> }`
  - 非只读模式下执行 `set_session_card_width`，下发最新 `Event::Graph`。

只读恢复模式（`ReadOnly`）下：上述 3 个写命令均被拒绝/忽略，桌面端同步禁用开关、拖拽宽度和拖拽排序。

### 4.2 `mt` 宿主管控对齐（`host_control.rs`）

在 `apps/native/runtime/src/host_control.rs` 中两处按 `last_user_interaction_seq DESC, sibling_created_seq, session_id` 排序的 SQL（会话列表排序 `session_rank` 与默认回退焦点查询）：
- 读取 `canvas.dynamicCardSort` 偏好。
- 关闭时改按 `fixed_order_seq NULLS LAST, sibling_created_seq, session_id` 排序，确保 `mt list`、左/右相邻卡片定位与桌面画布完全一致。

---

## 5. 桌面端交互与渲染（`matou-native-desktop`）

### 5.1 宽度计算与最小/最大边界（`carousel_motion.rs` + `workspace.rs`）

定义宽度边界规则（用户明确拍板：手动拖拽的最低宽度为**当前展开后的宽度**，而不是未展开收起时的列宽）：
- `DB_CUSTOM_WIDTH_FLOOR: f64 = 260.0`：数据库 `CHECK` 约束的绝对安全下限（对应极窄视口下 `NarrowExpanded` 的最小值 `260px`）。
- **当前视口下的最小可拖宽度 `min_width(viewport)`** = 当前视口对应的**展开宽度**：
  - 宽屏（`viewport >= 720.0`）：`WidthRule::WideExpanded.width(viewport)` = `((viewport - 20.0) * 0.48).min(620.0)`（例如 `1240px` 视口下约 `586px`，`>= 1312px` 视口下为 `620px`）。
  - 窄屏（`viewport < 720.0`）：`WidthRule::NarrowExpanded.width(viewport)` = `((viewport - 20.0) * 0.68).clamp(260.0, 560.0)`。
- **当前视口下的最大可拖宽度 `max_width(viewport)`**：`(viewport - 20.0).max(min_width(viewport))`（可突破原 `620px` 自动展开上限，最大接近整个画布可视宽度）。
- 渲染时的有效宽度规则（工程决策）：
  - **分屏模式（`in_split`）**：沿用 `split_tree` 宽度，不应用 `custom_width`。
  - **窄屏折叠态（`compact == true`，即 `viewport < 720.0 && !selected`）**：仍按 `NarrowBase` 渲染折叠摘要条，不破坏窄屏手风琴交互。
  - **其余所有非折叠态卡片（宽屏全部卡片 + 窄屏当前聚焦卡片）**：
    - 若卡片有 `custom_width`（或正在实时拖拽该卡宽度）：**统一在渲染层按 `custom_width.clamp(min_width(viewport), max_width(viewport))` 渲染**，**跳过悬停与选中时的自动宽度伸缩动画**（不再调用 `CardWidth` 向 `WideExpanded` / `Columns` 过渡），切焦点、移入移出鼠标宽度纹丝不动。
    - 窗口临时缩放时**绝不覆写数据库中的原始 `custom_width`**；窗口恢复原尺寸后自动还原所保存宽度。仅当用户主动再次拖动该卡右边缘时，拖拽起始宽度 `start_width` 取当前实际渲染宽度（若该卡尚未展开完毕，则至少从 `min_width(viewport)` 起算，保证不出现比展开宽度更窄的卡），松手后提交新拖出的宽度。
    - 若卡片无 `custom_width`：完全保持现有 `CardWidth` + `CarouselLayout` 逻辑不变。

### 5.2 单卡右边缘拖拽改宽交互

- **覆盖范围（工程决策）**：
  - 拉伸热区挂在卡片外层放置容器（`place_card`）上，统一覆盖所有持久化会话卡片（活跃卡片、已停止卡片、独立窗口占位卡片），仅排除未落库的临时 `team_cards`、分屏态、只读态及窄屏折叠态。
- **热区与光标**：
  - 在卡片右边缘放置宽 `8px` 的隐形拉伸热区（右边缘居中跨卡片外缘约 4px、内缘约 4px，不遮挡右上角按钮；命中判定优先于终端与画布拖拽）。
  - 鼠标悬停热区时：光标变为水平拉伸光标（`CursorStyle::ResizeLeftRight`），卡片右边缘浮现细微的 `2px` 垂直高亮指示线（使用主题 accent 色淡化版），让用户明确知道这里可拖。
- **拖拽过程**：
  - 左键按下热区：记录 `CardResizeDrag { session_id, start_x, start_width, current_width }`；立即屏蔽 `carousel_drag`、悬停预览、边缘自动浏览和卡片内文本选择；`start_width` 取 `rendered_width.max(min_width(viewport))`。
  - 鼠标移动：`current_width = (start_width + dx).clamp(min_width(viewport), max_width(viewport))`，每帧直接用 `current_width` 渲染该卡（无 380ms 缓动，紧跟手势），保持该卡左边缘位置不动（右侧卡片自然右移）。
  - 拖拽过程中对终端 PTY 的 resize 采用现有 `resize_revisions` 节流/防抖机制（或仅在松手时提交最终 PTY 尺寸，拖拽中流畅重排容器），避免每像素触发终端重排卡顿（由实现者根据实测流畅度择优）。
  - 鼠标松开：若宽度发生有效变化（`>= 1px`）或首次锁定，立刻在本地缓存该卡 `custom_width` 并发送 `Command::SetSessionCardWidth { scene_id, session_id, custom_width: Some(final_width) }` 持久化。
  - 按 `Escape` 取消拖拽并恢复 `start_width`。
- **恢复自动宽度**：
  1. **双击卡片右边缘热区**：对活跃、已停止、独立窗口占位卡片均生效；若该卡已有 `custom_width`，直接清除并发送 `Command::SetSessionCardWidth { ..., custom_width: None }`，平滑过渡回自动宽度。
  2. **卡片右键菜单（`card_context_menu.rs`）**：新增 `CardMenuAction::RestoreAutomaticWidth`（「恢复自动宽度」/ `Restore automatic width`），在支持标题栏右键菜单的卡片（活跃卡片与独立窗口占位卡片）且该卡存在 `custom_width` 且非分屏时显示，点击后发送 `custom_width: None`；已停止卡片因既有设计关闭标题栏右键菜单，使用双击右边缘恢复自动宽度。

### 5.3 固定顺序下的拖拽换位交互

- **生效条件**：`!self.dynamic_card_sort && !in_split && !self.wiring.board_open && self.read_only.is_none() && self.order.len() > 1`。
- **覆盖范围与窄屏行为（工程决策）**：
  - `self.order` 中的所有持久化卡片（活跃、已停止、独立窗口占位卡片）均作为正常槽位参与换位，可被其他卡片跨过。
  - **宽屏模式（`!narrow`）**：活跃卡片标题栏（`session-header-{id}`）、已停止卡片标题栏（`stopped-session-header-{id}`）以及独立窗口占位卡片非按钮区域均可按住拖拽换位。
  - **窄屏模式（`narrow`）**：仅当前聚焦展开的那张卡片（带有标题栏）支持按住标题栏左右拖拽、跨过周围折叠摘要条换位；折叠摘要条（`compact`）保持原有点击即聚焦展开行为，不额外挂载拖拽，避免点击与拖拽冲突。
- **触发方式**：
  - 在可拖拽标题栏区域左键按下且不在按钮（`action_bounds`）、重命名输入框或右边缘拉伸热区内时，记录潜在排序拖拽 `CardReorderDrag::Pending { session_id, start_position }`（此时不再触发 `carousel_drag`）。
  - 指针移动超过 `6px` 阈值后，进入 `CardReorderDrag::Active { session_id, pointer, target_index }`：
    - 若未超过 `6px` 就松手，按普通点击聚焦卡片处理（不破坏点击选卡和双击重命名）。
    - 进入 `Active` 后屏蔽悬停展开与 `carousel_drag`。
- **视觉反馈（零终端闪动设计）**：
  - 源卡片显示半透明态（`opacity: 0.55`），表示正在被移动。
  - 指针附近渲染一个轻量浮动提示胶囊（显示被拖卡片的图标与标题，带轻微阴影），跟随鼠标水平移动。
  - 根据指针当前 X 坐标与各卡片在画布中的中心线位置计算 `target_index`（`0..=self.order.len()`），在对应卡片间隙（或首尾外侧）绘制一条清晰的 `2px` 主题强调色垂直插入线（带上下圆点端点）。
  - 拖拽期间**不实时改动各终端卡片的布局槽位**，避免引发终端重挂或 PTY 重算。
- **边缘自动滚动**：
  - 拖拽处于 `Active` 且鼠标进入画布左右 `56px` 区域时，持续平滑横向滚动 `carousel_scroll`（与指针距边缘越近速度略快，封顶 ~14px/帧），方便把卡片拖到视口外的位置。
- **落点与提交**：
  - 左键松开：计算从 `source_index` 移到 `target_index` 后的新顺序；若实际位置有变化，乐观更新 `self.order` 立即生效，同时发送 `Command::ReorderSessionCards { scene_id, parent_session_id, ordered_session_ids }` 持久化。
  - 按 `Escape` 取消拖拽，恢复原状。
- **动态排序开启时**：保持原有标题栏拖动触发 `carousel_drag` 的行为完全不变。

### 5.4 设置页：「会话卡片」（`settings_shell.rs`）

- 在 `SettingsPage` 枚举新增 `SettingsPage::SessionCards`：
  - 中文标题：`会话卡片`；英文标题：`Session cards`
  - 副标题（中文）：`控制会话卡片在画布中的排列方式。`
  - 副标题（英文）：`Control how session cards are ordered on the canvas.`
  - 导航位置：放在「通用」分组下，紧跟 `语言与时区` 之后、`通知` 之前（使用现有图标体系中合适的布局/卡片图标，如 `layout-grid` 或 `layers`，与 `上下文优化` 区分开）。
- 页面内容：
  - 一个与「通知」「上下文优化」同风格（`44 × 26` 胶囊开关）的设置项卡片：
    - 标题：`按最近活动自动排序` / `Auto-sort by recent activity`
    - 说明文字（开启时）：`开启后，最近交互过的卡片会自动移到最左侧。关闭后将按当前顺序固定，新卡片排在末尾，并可拖动标题栏调整顺序。`
    - 说明文字（关闭时）：`已固定当前顺序。新创建的卡片会按创建顺序排在末尾，按住卡片标题栏可左右拖动调整位置。`
    - 英文对应说明同样简明直白。
  - 只读模式下开关置灰不可点并沿用现有只读提示。
  - 切换开关发送 `SettingsShellEvent::SetCardDynamicSort(bool)` -> `Workspace` 派发 `Command::SetCardDynamicSort`，同步更新 `self.dynamic_card_sort` 与 `SettingsShell` 状态。

---

## 6. 边界情况与留给实现者的决定

### 已明确处理的边界情况

1. **窗口缩窄后又拉宽**：数据库中的 `custom_width` 始终保存用户拖出来的原始值，不会因窗口临时变窄而被覆写；窗口变窄时仅在渲染层做安全夹紧，拉宽后自动恢复。
2. **重启 App 后恢复**：
   - `dynamicCardSort` 从 `preferences` 表读出并随初始 graph 下发。
   - 每张卡的 `customWidth` 与排序结果从 `session_canvas_memberships` 随 graph 下发，首次渲染即直接采用锁定宽度，不出现“先按自动宽度闪一下再跳成固定宽度”的跳动。
3. **子层级卡片（进入分支层级后）**：
   - `fixed_order_seq` 按 `(scene_id, COALESCE(parent_session_id, ''))` 独立分组冻结与重排，根层级与子层级互不干扰；子层级卡片同样支持单独拖宽与固定顺序拖拽换位。
4. **单卡场景**：只有 1 张卡时允许拖宽度，不启动换位拖拽。
5. **只读模式**：禁止修改开关、禁止拖宽度与拖换位，仍忠实按库中已保存的 `custom_width` 和固定顺序渲染。

### 留给实现者自行决定的细节

- 拖拽宽度过程中终端 PTY resize 的具体节流策略（如拖拽中每 80ms 节流或仅松手后同步 PTY 列宽，以实机拖拽顺滑无卡顿为准）。
- 设置页「会话卡片」的左侧导航图标具体选用现有 SVG 图标集中的哪一个（只要与同侧导航其他图标不重复即可）。
- 浮动拖拽胶囊与插入指示线的具体圆角、阴影、色值微调（遵循 `theme_tokens.rs` 现有明暗主题体系）。

---

## 7. 验收标准

### 自动化测试（Core / Runtime / Desktop）

1. **Migration v37 合约测试**：从 v36 升级到 v37 成功，checksum 校验通过，`custom_width < 260.0` 被数据库 CHECK 约束拒绝。
2. **冻结与排序合约测试**：
   - 动态排序开启时，交互过的卡片排前面；
   - 切换为关闭时，**多个工作区/多个画布/根与子层级**同时按关闭那一刻的真实可见顺序冻结（不回退到创建顺序，且不受未提交的 `pending_user_interaction_seq` 污染）；
   - 关闭后新建卡片按 `sibling_created_seq` 追加在末尾；
   - 关闭后点击/输入已有卡片，顺序完全不变；
   - 调用 `reorder_session_cards` 后顺序更新且重启重读一致；
   - 重新开启动态排序后恢复按活动排序；再次关闭则按新的实时顺序重新冻结；
   - `host_control`（`mt list`）在关闭动态排序时返回与画布一致的顺序。
3. **单卡宽度合约测试**：
   - `set_session_card_width` 保存与清空（`None`）正常持久化；
   - 父卡删除（`NodeOnly`）导致子卡提升层级后，子卡 `custom_width` 仍保留；
   - `carousel_motion` / 桌面渲染逻辑单元测试：锁定卡片不受悬停/聚焦宽度规则影响，未锁定卡片仍自动伸缩，手动拖拽及渲染下限不低于当前视口的展开宽度（宽屏 `WideExpanded`，窄屏 `NarrowExpanded`）。

### 真机交互验收（打包运行或 dev 构建实操）

1. 拖某张卡右边缘拉宽到超过 620px（例如 780px）→ 移开鼠标、切换去点别的卡 → 该卡宽度纹丝不动，其他未拖过的卡仍正常悬停/聚焦展开；重启 App 后该卡依然保持 780px。
2. 往左拖卡片右边缘 → 到达当前视口的展开宽度（如宽屏约 586~620px）后顶住不再变窄（不会缩到未展开的收起宽度），松手后该卡固定在这个宽度。
3. 双击右边缘 / 右键菜单点「恢复自动宽度」→ 卡片恢复自动伸缩，重启后亦为自动宽度。
4. 打开设置 → 通用 → 会话卡片 → 关闭「按最近活动自动排序」→ 关闭设置返回画布，**卡片位置与关闭前完全一致，没有跳动**；新建一张卡出现在最右侧；在旧卡片里打字、切换焦点，顺序完全不变。
5. 在固定顺序下，按住卡片标题栏左右拖拽 → 看到插入线与拖拽提示，松手后顺序改变；拖拽过程中终端内容不乱闪；重启 App 后拖拽的新顺序保持不变。
6. 重新打开「按最近活动自动排序」→ 恢复按活跃度重排，标题栏拖拽回到滚动画布行为。
7. 切明/暗主题检查设置页、拉伸高亮线、拖拽插入线与浮动胶囊视觉清晰。
