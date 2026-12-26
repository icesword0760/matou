# 侧边栏精修设计规格（方案 A · Codex 极简 + 可折叠搜索筛选）

> 状态：已确认产品方案（2026-12-26）  
> 基线分支：`feat/composer-right-drawer`（HEAD `e77634eb`）  
> 视觉基准：已验证 Mockup（`sidebar_mockup_a.png` / `sidebar_mockup_a_unit02.png` + 搜索展开带「全部 / 进行中 / 待处理」筛选条）

---

## 1. 目标与已确认的产品拍板

把码头侧边栏的视觉层级、信息密度与实时状态反馈拉齐至主流原生 Agent 客户端水准，同时严格保留全部现有功能与快捷键/拖拽/无障碍焦点能力：

1. **视觉主线**：采用 **方案 A（Codex 极简）**。
2. **未读提醒**：采用 **极简小红点**（不再在事项行右侧堆数字红胶囊；通知总数仍保留在顶栏铃铛角标与通知面板内）。
3. **搜索与状态筛选**：默认收起占 `0px` 高度；点击顶栏放大镜（或 `⌘K` / `Ctrl+K`）展开搜索输入框，紧贴其下展示一排 **`全部 / 进行中 / 待处理`** 状态筛选标签。
4. **底栏基线对齐**：侧边栏底栏与右侧主工作区底栏（`PERMISSION_FOOTER_HEIGHT = 38px`）保持同高且共用连续 `1px` 顶部分隔线，消除断层；修正浅色模式下设置按钮文字硬编码深色灰的问题。

---

## 2. 真实数据源与实时状态链路（禁止假状态）

### 2.1 核心聚合模型（`core/src/hierarchy`）

在 `apps/native/core/src/hierarchy/model.rs` 新增可序列化结构体：

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TaskActivity {
    pub task_id: String,
    pub running_count: u32,
    pub needs_input_count: u32,
    pub last_activity_at: i64,
}
```

在 `apps/native/core/src/hierarchy/tasks.rs` 新增轻量聚合查询 `list_task_activity(connection: &Connection) -> Result<Vec<TaskActivity>>`：

```sql
SELECT
    sessions.task_id,
    SUM(CASE WHEN sessions.work_status IN ('starting', 'running') THEN 1 ELSE 0 END) AS running_count,
    SUM(CASE WHEN sessions.work_status = 'needs-input' THEN 1 ELSE 0 END) AS needs_input_count,
    COALESCE(MAX(sessions.last_activity_at), 0) AS last_activity_at
FROM sessions
JOIN tasks ON tasks.id = sessions.task_id
WHERE sessions.archived_at IS NULL
  AND tasks.archived_at IS NULL
GROUP BY sessions.task_id
ORDER BY sessions.task_id
```

说明：
- 覆盖全部 4 个 Agent（Claude Code / Codex / DSH / 反重力），因为它们都通过 `ShellOwner::set_work_status` 将状态持久化至 `sessions.work_status`。
- `ORDER BY sessions.task_id` 保证输出稳定有序，便于 runtime 侧做精确等值去重。

### 2.2 Runtime 实时推送与去重（`runtime/src/owner.rs`, `runtime/src/host.rs`）

1. `ShellOwner::task_activity(&self) -> Result<Vec<TaskActivity>>` 调用 `tasks::list_task_activity(&self.connection)`。
2. `host::Event` 新增 `TaskActivity(Vec<TaskActivity>)`；`ReadOnlyProjection` 增加 `#[serde(default)] pub task_activity: Vec<TaskActivity>`（并在 `ReadOnlyWorkspace::new` 填充）。
3. 推送时机：
   - 每次 `send_sidebar` 发送 `Workspaces` / `Tasks` 后立即发送 `Event::TaskActivity`。
   - 每次 `graph_dirty` 刷新周期内（包含任何 `OwnerEvent::Domain` 变更 `work_status` 或 `last_activity_at`），查询 `owner.task_activity()`，**仅当与 `last_sent_task_activity` 不同时**才发送 `Event::TaskActivity`，避免无关事件触发冗余 IPC 与重绘。

### 2.3 桌面端状态合成与优先级（`desktop/src/workspace.rs`）

在 `Workspace` 中维护 `task_activity: HashMap<String, TaskActivity>`，收到 `Event::TaskActivity` / `ReadOnlyProjection` 时更新（同时在 `apply_tasks` 时清理已不存在的 `task_id`）。

单个事项的状态点按严格优先级只显示 1 个：

| 优先级 | 条件 | 视觉表现 | 语义 |
| --- | --- | --- | --- |
| 1 | `needs_input_count > 0` | 8px 琥珀色空心圈（浅色 `#f59e0b`，深色/自定义深底 `#fbbf24`，内填 25% 透明琥珀） | 待审批 / 待输入（最高优先） |
| 2 | `notifications.unread_for_task(&task.id) > 0` | 7px 实心小红点（浅色 `#ef4444`，深色 `#f87171`；高饱和红底皮肤由 `sidebar_palette.background` 的 RGB 通道动态判定 `r > g + 45 && r > b + 45`，使用亮珊瑚 `#ff8a75` + 1px 柔和白边 `#ffffffaa` 保对比度） | 未读通知 |
| 3 | `running_count > 0` | 7px 蓝色呼吸点（浅色 `#3b82f6`，深色/深底皮肤按背景亮度 `< 0.45` 自动切 `#60a5fa`，1.2s 柔和呼吸动画） | 运行中 |
| 4 | 以上皆无 | 空白占位（保持与状态点列等宽 `8px`，让所有事项标题左边缘严格垂直对齐） | 空闲 |

**探针与测试兼容要求**：
- 当 `unread > 0` 时，即使该事项同时存在 `needs_input_count > 0`（优先级 1 覆盖了主点显示），仍必须在行内稳定挂载 `wiring_probe_bounds(format!("unread-task-{}", task.id))`（挂在状态点容器上），确保既有通知中心测试与定位逻辑不退化；同步更新 `desktop/examples/notification_center_probe.rs` 中对旧 `16px` 数字胶囊高度的断言为新的红点尺寸断言。

**右侧相对时间**：
- 取 `activity.last_activity_at.max(task.updated_at).max(task.last_opened_at)`，复用/对齐相对时间格式（`< 1m` -> `刚刚`/`Now`，`< 1h` -> `12m`，`< 24h` -> `3h`，`< 48h` -> `昨天`/`1d`，其余 `3天前`/`3d`；值为 `0` 时不显示）。
- 当行处于 `hovered`、`active` 菜单打开、或 `task_menu` 打开时，右侧时间无缝让位给 `...` 更多按钮（绝不重叠、绝不挤压标题）。

---

## 3. 侧边栏布局与交互细则

保持 `NOTIFICATION_UI_SIDEBAR_WIDTH = 260.`、`NOTIFICATION_UI_SIDEBAR_HEADER_HEIGHT = 48.` 以及 `NOTIFICATION_UI_BELL_LEFT/TOP/SIZE` 几何常量不变，保证通知面板对齐与窗口布局测试 100% 稳定。

### 3.1 顶部栏（48px）
- 左侧保留交通灯安全区（macOS `pl(74.)` / Windows `pl(12.)` + 保留 `windows-sidebar-drag` 拖动区）。
- 移除顶栏的 `📝 新增工作空间` 按钮。
- 右侧放置两个紧凑图标按钮（间距 `4px`）：
  1. **搜索按钮**（`id("sidebar-search-toggle")`，`30x30px`，圆角 `7px`，`icons/search.svg` 15px）：点击切换 `sidebar_search_open`；打开时自动聚焦搜索输入框；若当前有激活的非空关键词或非 `全部` 筛选条件，图标保持激活态高亮。
  2. **通知铃铛**（`notification_bell` 保持原位置、原尺寸 `30x30px` 和原未读总数角标）。

### 3.2 可折叠搜索与筛选区（默认收起 = 0px）
- `sidebar_search_open == false` 时不渲染，不占任何高度。
- `sidebar_search_open == true` 时紧接顶栏下方渲染（左右 `px(10.)`，上下 `pb(6.)`，底部 `1px` 细分隔线）：
  1. **搜索框**：复用 `RenameInput`（设置 `search_style = true`，`set_max_units(None)`，placeholder `搜索事项或工作空间…` / `Search tasks…`），左侧 `search` 图标，右侧有输入时显示清除 `×` 按钮。
  2. **状态筛选行**：紧贴搜索框下方 `mt(6.)`，三个轻量胶囊按钮：
     - `全部`（显示全部未归档事项总数）
     - `进行中`（显示 `running_count > 0` 事项数）
     - `待处理`（显示 `needs_input_count > 0 || unread > 0` 事项数）
- **交互与快捷键**：
  - `⌘K`（macOS）/ `Ctrl+K`（Windows）：当无模态弹窗打开时，打开侧边栏搜索并聚焦输入框；若搜索已打开且焦点在搜索框内，则关闭并清空。
  - `Esc`（在搜索框内）：清空搜索词、重置筛选为 `全部`、收起搜索区。
  - 筛选激活期间（关键词非空或筛选非 `全部`）：
    - 仅展示含匹配事项的工作空间，并临时视作展开（不修改持久化/用户的 `workspace_collapsed` 集合），让命中结果立即可见；
    - 若没有任何事项命中，列表区显示轻量空态文案（`没有匹配的事项` / `No matching tasks`）+ 一键「重置筛选」按钮。
    - 关键词匹配同时支持事项标题与所属工作空间名称（大小写不敏感）。

### 3.3 工作空间分区头与工作空间行
- **分区头**（位于列表最顶部，`h(26px)`，`px(10px)`）：
  - 左：`工作空间` / `Workspaces`（11px，MEDIUM，弱化文字色）。
  - 右：`+ 添加` / `+ Add` 轻量操作按钮（保留 `.id("new-workspace-btn")`、FocusHandle `&self.control_focus["new-workspace"]` 与 `creating_workspace` 禁用态及 `choose_workspace_directory` 点击逻辑）。
- **工作空间行**（`h(30px)`，圆角 `7px`，`px(8px)`）：
  - 注意同步更新 `workspace_group` 内的拖拽高度估算 `group_height`（表头 `30.` + 事项行 `30.`）与 `header_hovered` 阈值 `< bounds.top() + px(30.)`，防止拖拽命中区偏移。
  - 默认展开态左侧显示干净的 `folder` 图标（14px，不再同时并排 `chevron-down + folder` 造成双图标拥挤）；折叠态切换为 `chevron-right`（13px）以便一眼识别已折叠；保留点击整行折叠/展开交互。
  - 保留未读红点 `unread-workspace-{id}`（当有未读时挂载，样式轻量不抢眼）、失效路径标记与置顶拖拽（`workspace_drag.rs` 同步更新拖拽重影样式，不丢任何拖拽逻辑）。
  - `+`（新建事项）与 `...`（工作空间菜单）按钮仅在 `hovered` 或 `menu_open` 时浮现，常态完全隐藏以消除视觉噪音；保留 `workspace_controls` 焦点句柄。
  - 切换皮肤时同步对 `sidebar_search_input` 调用 `set_dialog_skin(skin)`，保证搜索输入文字和占位符在浅色/深色/二号机下对比度正确。

### 3.4 事项行（Task Row）
- 行高 `30px`（`scale` 等比缩放），圆角 `7px`，**明确缩进**（`pl(22. * scale)`，`pr(8. * scale)`），与工作空间行形成一眼可辨的父子层级。
- 彻底去掉每行前面的静态 `≡`（`icons/task.svg`），替换为 **固定 `8px` 宽的实时状态点槽位**（按 2.3 节 4 态优先级渲染）。
- 选中态使用柔和胶囊背景 + `SEMIBOLD` 字重；悬停态使用克制悬停底色。
- 置顶事项（`task.is_pinned`）：保留 `11px` 极轻置顶图钉图标与全部置顶拖拽排序逻辑。
- 右侧：常态显示弱化相对时间（11px，opacity 0.6）；悬停或打开菜单时原地切换为 `...` 更多按钮（`id("task-more:{id}")`）。

### 3.5 侧边栏底栏（严格对齐 38px）
- 高度统一引用 `PERMISSION_FOOTER_HEIGHT`（`38px`），添加 `.border_t_1().border_color(rgba(sidebar_palette.divider))`，与右侧主工作区底栏（`terminal_hud` 的 `38px` + `border_t_1()`）在底部连成一条笔直的分割线。
- 左侧 `看板`（`sidebar-board`），右侧 `设置`（`settings-shell-toggle`）：
  - 两个按钮统一高度 `26px`、圆角 `6px`、12px MEDIUM 字重、14px 图标，且**在浅色 / 深色 / 自定义皮肤下均遵循 `skin().sidebar_ext.footer_text` / `footer_active_text` / `footer_active_bg`**（修正非自定义浅色模式下 `settings_button` 硬编码暗色灰字的问题）。

### 3.6 通知面板（轻量视觉一致性打磨）
- 保持 `NOTIFICATION_UI_PANEL_*` 位置与尺寸常量不变，保持所有未读/已读/声音/清空/跳转交互与 `Esc`/窄窗互斥逻辑完全不变；仅微调条目内边距与圆角细节，使其与新版极简侧边栏的视觉质感一致。

---

## 4. 改动白名单与禁碰区

### 允许改动白名单
- `apps/native/core/src/hierarchy/model.rs`（新增 `TaskActivity`）
- `apps/native/core/src/hierarchy/tasks.rs`（新增 `list_task_activity` 与单测）
- `apps/native/runtime/src/owner.rs`（暴露 `ShellOwner::task_activity`）
- `apps/native/runtime/src/host.rs`（`Event::TaskActivity`、`ReadOnlyProjection` 兼容字段、去重推送与单测）
- `apps/native/desktop/src/workspace.rs`（侧边栏 UI/交互/搜索筛选/状态点/底栏对齐与单测）
- `apps/native/desktop/src/workspace_drag.rs`（同步拖拽快照外观，去掉旧 `≡`）
- `apps/native/desktop/src/settings_shell.rs`（仅调整 `settings_button` 或由 `sidebar_settings_button` 统一皮肤着色，不动设置页内部任何面板）
- `apps/native/desktop/src/shortcut_panel.rs`（若需补充 `⌘K` 侧边栏搜索快捷键条目）
- `apps/native/desktop/examples/notification_center_probe.rs`（同步红点高度断言）

### 严格禁碰区（0 行改动）
- `apps/native/desktop/src/conversation_view/**`
- `apps/native/desktop/src/conversation_input.rs`
- `apps/native/desktop/src/right_drawer.rs`
- `apps/native/runtime/src/conversation/**`
- `apps/native/desktop/src/terminal_surface.rs`、`apps/native/terminal/**`
- `main` 分支与 `/Applications/码头.app`

---

## 5. 验收清单

1. **后端/数据单测**：
   - `core`: `list_task_activity` 正确汇总 `running`、`starting`、`needs-input`、`idle`、`archived` 与 `last_activity_at`；
   - `runtime`: 状态变更推送 `Event::TaskActivity` 且无变化时不重复发送。
2. **桌面端行为单测**：
   - 4 态点优先级测试（`needs-input > unread > running > idle`）；
   - 搜索关键词匹配（事项名 + 工作空间名）、3 态筛选（`全部 / 进行中 / 待处理`）计数与空态、`Esc` 清空收起、`⌘K` 切换；
   - `notification_center_probe` 通知探针全绿；
   - 底栏 `PERMISSION_FOOTER_HEIGHT` 高度对齐与 `new-workspace-btn` / `sidebar-board` / `settings-shell-toggle` 焦点与交互不退化。
3. **门禁与视觉实测**：
   - `pnpm check:identifiers` 0 违规；
   - 真实启动桌面端，截取并人工肉眼验收：浅色默认态、浅色搜索+筛选展开态、深色态、二号机自定义皮肤态、通知抽屉打开态，对照已确认 Mockup 逐项核对，无文字截断、无底栏错位、无状态点吞色。
