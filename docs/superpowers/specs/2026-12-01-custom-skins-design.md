# 码头（Matou）自定义皮肤系统设计文档

- **日期**：2026-12-01
- **状态**：定稿待审批（已吸收 Codex 独立技术与 1:1 复刻可行性审阅意见并完成全部产品取舍）
- **参考原型**：
  - `docs/mockups/custom-skin-v2-collab.html`（分区撞色 + 装饰槽位视觉基准）
  - `docs/mockups/custom-skin-ux-flows.html`（设置主页面、顶栏快捷换肤、提示词复制、导入体检、删除、导出分享交互基准）
  - `docs/mockups/custom-skin-poster-preview.html`（横版 16:9 / 竖版 3:4 精修晒图海报成品基准）

---

## 1. 产品意图、目标与边界

### 1.1 为什么做
码头（Matou）是面向 AI 编程重度用户的跨平台原生桌面终端工作台（Rust + GPUI 0.2.2 + Ghostty）。当前仅在「语言与时区」设置底部提供「跟随系统 / 浅色 / 深色」三项切换。

自定义皮肤的底层目标是**联名级个性化与社区传播分享**：
- **视觉天花板**：支持跨明暗分区撞色、多段线性渐变、透明人物立绘与底边平滑淡出、多色矢量铭牌、参数化 45° 切角细线与折线边框、卡片多态边框、设置页撞色表头、以及与外壳绑定的终端 16 色/光标/选区/历史配色，达成工业联名级视觉还原；
- **零门槛 AI 共创**：码头用户本机即有 Coding Agent（Claude Code / Codex / Antigravity），码头提供一份自动维护的设计规范文档（`SKIN_SPEC.md`）与一键复制的开场提示词，玩家自己开会话并把创意与参考图交给 Agent，由 Agent 直接打包标准 `.matouskin` 落盘并热重载；
- **零摩擦分享**：全链路只认单一格式 `.matouskin` 压缩包，并提供一键导出皮肤包与一键生成精修脱敏双拼 PNG 晒图海报（横版 16:9 与竖版 3:4）。

### 1.2 核心目标（Goals）
1. **1:1 复刻级渲染能力**：完整覆盖多段渐变填充、彩色 SVG 栅格化渲染、透明立绘逐像素透明淡出、动态宽高下永不变形的 45° 切角内框与折线、卡片四态边框（普通/聚焦/未读/未读聚焦）、独立撞色表头、独立通知抽屉与通用浮层、以及终端/历史/次级窗口全链路换肤。
2. **外壳与终端一体，选中即锁死**：自定义皮肤同时接管外壳与终端；选中后直接锁死，忽略系统深浅切换。保留「官方默认外观（跟随系统 / 浅色 / 深色）」随时切回且像素级保持原有官方色值。
3. **单一真相源与唯一格式 `.matouskin`**：
   - 全链路只认标准 ZIP 归档的 `.matouskin` 单文件包（含 `skin.json` 与可选 `assets/`、`preview.png`）；
   - 不做文件夹拖入、不做网页 AI 粘贴 JSON 兼容、不做码头代开会话的造肤向导、不做设置页滑块微调抽屉（所有视觉参数以包内 `skin.json` 为唯一真相源）。
4. **本地 Agent 共创 + 原子热重载**：
   - 设置 › `外观与皮肤` 与顶栏快捷换肤浮层均支持一键复制本地 Agent 开场提示词（动态填入当前实际解析的皮肤目录绝对路径）；
   - 监听皮肤目录 `*.matouskin` 增删改，原子落盘后秒级热重载；坏包严格保留上一帧完好界面不崩溃，给出轻量报错条并支持「复制报错发给 Agent 修复」。
5. **完整管理与传播闭环**：
   - 顶栏右上角「键盘（快捷键）」图标左侧新增快捷换肤按钮与轻量浮层；
   - 设置 › `外观与皮肤` 支持应用、导入体检（防不安全包与低对比度翻车）、**删除（二次确认，删当前皮肤自动回退官方默认）**、导出 `.matouskin`（取内存中最近一次校验通过的包字节）与生成精修脱敏 PNG 晒图海报。

### 1.3 非目标（Non-Goals）与反目标（Anti-Goals）
- **Non-Goals**：不执行皮肤内的任意脚本/CSS/自定义着色器；不改写界面布局拓扑；不做白天/黑夜双自定义皮肤配对；不做图形微调滑块抽屉；不兼容网页 AI 粘贴 JSON 或散文件夹导入。
- **Anti-Goals**：换肤后任一常用组件/表格/下拉/弹窗/标题栏露出未换肤原生补丁；装饰图层拦截鼠标或在小窗下与标签文字重叠；Agent 覆盖皮肤时闪屏或崩溃；晒图海报出现「demo/示例/脱敏」占位字眼或泄露用户真实数据。

---

## 2. 方案演进与最终拍板决策

前期对比了三条路线：
- **方案 1（纯黄金槽位皮肤包）**：结构稳但图层自由度受限；
- **方案 2（自由图层 + 控件造型皮肤包）**：视觉自由度拉满且完全在 GPUI 原生能力边界内；
- **方案 3（自由引擎 + 本地 Agent 创作闭环 + 社区传播工具）**：最终选定并按用户反馈精简收口（砍掉造肤向导、微调抽屉、网页 AI 粘贴 JSON 与散文件夹导入），全量一次性交付。

结合 Codex 独立技术审查后的两项关键产品拍板：
1. **通知抽屉外角形态**：按参考图 1:1 复刻——保持**圆角抽屉外壳 + 内部精准 45° 切角细线边框与头尾分段折线**（不裁切外层圆角阴影轮廓）。
2. **精修双拼 PNG 晒图海报路线**：采用 **路线 A（纯 Rust 独立精修排版栈：`tiny-skia` + `resvg` + `cosmic-text` + `image`）**，复用同一套 `ResolvedSkin` 配色、通用渐变规则、透明立绘与 SVG 铭牌，精确绘制 16:9 (`1920×1080`) 与 3:4 (`1200×1600`) 高清 PNG，跨 macOS / Windows 稳定且不魔改 GPUI Metal/DirectX 显卡后端。

---

## 3. 核心视觉渲染架构（基于 `vendor/gpui` 0.2.2 实证设计）

### 3.1 通用填充原语 `SkinFill`（解决 GPUI 仅支持 2-stop 渐变限制）
`vendor/gpui` 0.2.2 的 `Background` 与 Metal/DirectX 着色器仅固定支持 2 个 `LinearColorStop`。为完整支持侧栏三段渐变、主按钮立体上下渐变、活动工作区竖光条渐变，统一定义：

```rust
pub enum SkinFill {
    Solid(u32), // 0xRRGGBBAA
    LinearGradient {
        angle_deg: f32,                 // 0..360，默认 180（自上而下）
        stops: Vec<(u32, f32)>,         // 2..=8 个 (0xRRGGBBAA, 0.0..=1.0)，严格递增
    },
}
```

渲染规则（实窗与海报共用同一份色标插值规则）：
- `Solid` → 直接走 GPUI `rgba(...)`；
- `LinearGradient` 且 `stops.len() == 2` → 走 GPUI 原生 `linear_gradient`；
- `LinearGradient` 且 `stops.len() > 2`（或需精确圆角按钮多段渐变）→ 轴向 `0°/90°/180°/270°` 矩形容器可按相邻色标区间拆分为设备像素对齐的分段原生渐变，任意角度或圆角按钮统一用 `tiny-skia` 按逻辑尺寸×DPI 栅格化并缓存为直通 alpha BGRA `Arc<RenderImage>`。

### 3.2 彩色 SVG 与位图立绘渲染管线（解决 `gpui::svg()` 丢色与透明淡出问题）
`vendor/gpui` 的 `svg()` 元素只保留 alpha 通道并以单一 `text.color` 染色，无法渲染红斜杠+深色字等多色矢量铭牌；且 `Image::to_image_data` 的 SVG 分支像素预乘格式与图片加载器不同。因此皮肤资源**一律不走单色 `gpui::svg()`**，统一走**彩色位图管线**：

1. **后台解码与校验**：
   - 位图（PNG / WebP / JPEG）：后台线程通过 `image` 解码为 RGBA8；
   - 矢量 SVG：经安全清洗（禁止 `<script>`、`on*`、`foreignObject`、任何外部 `http(s)/file` 引用及实体炸弹）后，由 `resvg` / `usvg` 按目标槽位物理像素尺寸（`logical_size * scale_factor`）直接栅格化，保留完整多色与透明边缘；
2. **直通 alpha BGRA 封装**：
   - 统一去预乘（如来自 premultiplied pixmap）并转换为 GPUI `RenderImage` 所需的 BGRA8 像素布局，封装为 `Arc<RenderImage>`，按 `(skin_revision, asset_key, dpi_bucket, target_px)` 缓存；
3. **立绘位置、裁切与真透明底边淡出**：
   - 槽位根据 `anchor`、`offset`、`width`/`height`/`scale` 与 `fit`（`contain` / `cover` / `fill`）显式计算绘制矩形，容器用 `overflow_hidden()` / `with_content_mask` 做矩形裁切，所有装饰层零鼠标/滚动事件（完全穿透）；
   - `fade_bottom`（如侧栏人物立绘底部自然融进深红渐变底）**严禁盖固定纯色块**，改为在解码/排版后的像素缓冲区中，对 `y ∈ [start, end]` 区间逐像素平滑乘以渐降 alpha 曲线，确保在任意多段渐变背景上无缝融合；
   - 可选 `tint`（同色系融合着色，含 `color` 与 `strength` 0..1）同样在像素预处理阶段按直通 alpha 混合，支持将彩色立绘柔和融入深红/深蓝底板。

### 3.3 通知抽屉参数化 45° 切角内框与折线（解决拉伸变形问题）
通知抽屉高度随窗口变化，整张 SVG 非等比拉伸会导致 45° 切角斜率畸变。改为**参数化矢量绘制（GPUI `canvas` + `PathBuilder::stroke` + `Window::paint_path`）**：
- 以抽屉实时布局尺寸 `W × H` 为基准，切角长度 `cut` 为固定逻辑像素（窄窗时自动钳位至 `min(cut, W * 0.15, H * 0.15)`）；
- 窗口高度变化时**仅拉长垂直/水平直边**，四角斜边恒定 45°；水平/垂直细线按设备像素对齐（消除 1px 模糊）；
- 原生支持通知抽屉的组合机甲装饰元素：
  - 外圈切角主框（四边 `inset`、各角独立 `cut`、`stroke_color`、`stroke_width`）；
  - 可选左上加强折线（`top_left_accent`）、标题栏下方短折线（`header_divider_notch`）、底边分段横线缺口（`footer_divider_gap`）；
  - 同时也支持自定义 SVG 边框的**保角九宫格（9-slice）**扩展（固定四角切片像素尺寸，仅拉伸中间边）。
- 抽屉外层保持圆角矩形外壳与投影（1:1 对齐参考图 2），内框绘制在圆角外壳之内、卡片之下的独立装饰层，不拦截滚动和点击。

### 3.4 平台窗口背板与标题栏（macOS & Windows）
- **macOS（`macos.rs` / `main.rs`）**：
  - `zones.sidebar.backdrop` 明确区分 `"solid"` 与 `"vibrant"` 两种模式（不再使用 `0.92` 模糊阈值）：
    - `"solid"`（如参考图 1 实色深红渐变侧栏）：隐藏/停用底层 `NSVisualEffectView`（或确保 GPUI 根层以完全不透明填充铺满至交通灯下方与全部窗口圆角边缘），杜绝桌面壁纸透色洗灰；
    - `"vibrant"`：保留 `NSVisualEffectView` 材质并将半透明侧栏叠于其上；
  - 保留原生 AppKit 红绿灯交通灯，按侧栏顶部感知亮度独立设置交通灯区域的 `NSAppearance`；
  - 系统明暗监听（`observe_window_appearance`）仍持续记录真实 OS 外观，确保切回「官方默认 › 跟随系统」时立即恢复正确状态，绝不被自定义皮肤覆盖污染。
- **Windows（`windows_theme.rs` / `windows_titlebar.rs`）**：
  - 将 DWM 沉浸明暗属性（Attribute `20/19`）与 GPUI 自绘 138px 宽右上三键（最小化/最大化/关闭）的前景色、悬停底色、关闭红悬停解耦，均从 `zones.topbar` 读取；
  - 主窗、分离窗（`detach_window.rs`）与 DAG 窗（`dag_window.rs`）共享同一窗口外观同步路径，完整保留 `WindowControlArea` 的拖动、最大化与 Snap 行为。

### 3.5 运行时 `Arc<ResolvedSkin>` 架构与全量组件收口
彻底淘汰返回 `&'static ThemePalette` 的静态引用模式，由应用态持有不可变 `Arc<ResolvedSkin>`（带单调递增 `revision: u64`）：
- **官方默认皮肤零回归**：默认浅色与默认深色编译为两份零装饰的内置 `ResolvedSkin`，色值 100% 与现有 `theme_tokens.rs` 冻结常量一致；
- **局部明暗而非单一全局 `is_dark`**：各区通过独立明暗函数（`sidebar_is_dark()`、`topbar_is_dark()`、`card_header_is_dark()`、`terminal_is_dark()`、`settings_is_dark()`、`notification_drawer_is_dark()`、`popover_is_dark()`）服务于缺省派生与平台外观；已显式声明的字段直接消费；
- **必须全部迁至 `Arc<ResolvedSkin>` 的渲染消费点**（杜绝漏染）：
  - 主工作区与侧栏/顶栏/卡片/底栏/通知抽屉：`workspace.rs`、`workspace_wiring.rs`、`workspace_drag.rs`（替换 `active_marker` 硬编码蓝渐变）、`tab_dialog_style.rs`、`sidebar_scrollbar.rs`；
  - 终端与历史：`terminal/src/model.rs`、`terminal/native/ghostty_shim.c`、`terminal_surface.rs`（移除 `background == 0xfcfcfd` 及 `Theme::LIGHT` 相等判断）、`history_view.rs`、`session_history_seam.rs`（移除蓝通道阈值判断）、`session_history_markdown_render.rs`；
  - 底栏与状态组件：`footer_controls.rs`、`footer_claude_accounts.rs`、`context_rescue_ui.rs`（缓存胶囊不再仅从单热度色推导）、`codex_hud.rs`；
  - 设置页与全部子面板：`settings_shell.rs`（移除顶部浅色 `const` 字面量与主按钮硬编码蓝阴影）、**`claude_role_assignments.rs`**（模型分配深色表头、圆角、内距、下拉按钮/展开菜单、窄屏回退）、`provider_context_editor.rs`、`dispatch_settings.rs`、`dispatch_roles_panel.rs`、`context_optimizer_settings.rs`；
  - 通用浮层、输入框与次级窗口：`rename_input.rs`、`card_context_menu.rs`、`quit_confirmation_dialog.rs`、`update_popover.rs`、`workspace_board.rs`、`dag_canvas.rs`、`dag_window.rs`、`detach_window.rs`、`project_instructions.rs`、`team_member_card.rs`、`egress_panel.rs`、`session_loader_text.rs`；
  - **快捷键面板与系统控件边界**：`shortcut_panel.rs` 改为基于其已有的 `ShortcutGroup` / `ShortcutEntry` 数据直接用原生 GPUI 组件绘制分组与键帽（不再用 4 张固定 PNG 覆盖内容），使快捷键面板 100% 跟随当前皮肤；系统原生文件选择器与操作系统通知中心遵循平台原生外观。

### 3.6 终端 16 色、光标、选区与历史热更新契约
1. **扩展 `matou_native_terminal::Theme`**：
   - 保留 `foreground`、`background`、`cursor`、`cursor_accent`、`ansi[16]`；
   - 新增：`selection_background_rgba: u32`（支持半透明选区，修复原 `rgb(...)` 丢 alpha 问题）、`selection_foreground: Option<u32>`、`default_cursor_style: CursorStyle`（`bar | block | underline | block-hollow`）、`search_match_bg: u32`、`search_active_bg: u32`；
   - **光标形状优先级**：运行中终端程序通过 DEC/OSC 显式设置的形状 > 皮肤 `default_cursor_style` > 系统默认 `bar`；窗口或卡片失焦时统一渲染为空心块（`BlockHollow`）。
2. **同步换肤与状态保留**：
   - 换肤/热重载时递增 `skin_revision`，桌面下发 `Command::Theme` 到全部活终端实例（含主窗与分离窗），运行时更新协议与显示两份终端并刷新 `SelectedView`；同步输出（synchronized output）期间待帧结束立即应用最新皮肤快照；
   - 离线历史视图（`history_view.rs`）与卡内历史/Markdown 消费独立 `zones.history` 语义色，换肤时严格保留当前滚动位置、文本选区与已加载数据。

---

## 4. `.matouskin` 唯一文件规范与安全校验

### 4.1 真实存放路径（严禁写死 `~/.matou`）
- 皮肤目录始终基于 `LaunchOptions.data_root`（已按正式版/Beta、macOS/Windows、`--data-root`、`MATOU_DATA_DIR` 与 Windows 旧目录回退规则解析）拼接 `skins/`：
  - macOS 正式版默认：`$HOME/.matou/skins/`（Beta：`$HOME/.matou-beta/skins/`）
  - Windows 正式版默认：`%APPDATA%\Matou\skins\`（Beta：`%APPDATA%\MatouBeta\skins\`，或既有 `%USERPROFILE%\.matou\skins\`）
- 设置页文案、提示词模板里的路径、打开目录动作、`SKIN_SPEC.md` 写出与目录 watcher **全部使用这份运行时解析后的绝对路径**。
- 目录结构：
  ```text
  <data_root>/
    theme.json                # {"preference":"system","active_skin":"crimson-02"}
    skins/
      SKIN_SPEC.md            # 启动时由码头自动写入/更新（含版本号与完整字段说明）
      crimson-02.matouskin    # 唯一皮肤实体（标准 ZIP，Stored/Deflate）
  ```
- **权威 ID 规则**：以文件名 stem（小写 ASCII、数字、`-`、`_`，长度 1..64）为唯一安装 ID；包内 `skin.json` 的 `id` 仅作建议名；导入同名冲突选择「另存副本」时自动追加 `-2` 等后缀并同步写入副本内 `skin.json.id`。拒绝跨平台保留名（如 Windows `CON`/`NUL`）与大小写碰撞重名。

### 4.2 统一 Schema（`matou-skin/v2`，9 大清晰表面区）
§3 矩阵、Schema 与代码消费者严格共用同一套唯一键名（以下示例采用仓库合规的中性示例命名）：

```jsonc
{
  "schema": "matou-skin/v2",
  "id": "crimson-02",
  "name": "赤红二号机 · UNIT-02",
  "author": "matou-community",
  "version": "1.0.0",
  "description": "深绯红与暖象牙撞色联名皮肤",
  "palette_summary": ["#7C1C19", "#F3E9DB", "#241B1A", "#FAF4E8", "#E8B85C"],

  "zones": {
    "sidebar": {
      "backdrop": "solid",            // "solid" | "vibrant"
      "background": { "type": "linear", "angle": 180, "stops": [["#741714", 0.0], ["#7F1C19", 0.55], ["#550F0D", 1.0]] },
      "text": "#fdeee9",
      "muted": "#fdeee9b8",
      "workspace_text": "#ffffff",
      "task_text": "#fdeee9d9",
      "task_hover_bg": "#ffffff14",
      "task_active_bg": "#1e08088f",
      "task_active_text": "#ffffff",
      "active_rail": { "type": "linear", "angle": 180, "stops": [["#f5c969", 0.0], ["#e29c3b", 1.0]] },
      "active_rail_width": 2.5,
      "icon": "#fdeee9d9",
      "icon_muted": "#fdeee999",
      "accent_icon": "#f0b94b",
      "unread_dot": "#ff4d3d",
      "badge_bg": "#ef4b3f",
      "badge_text": "#ffffff",
      "bell_badge_border": "#6b1512",
      "divider": "#f0b94b40",
      "footer_text": "#fdeee9cc",
      "footer_active_bg": "#1e080870",
      "footer_active_text": "#ffffff",
      "scrollbar_thumb": "#ffffff40",
      "scrollbar_track": "#00000000"
    },
    "topbar": {
      "background": "#f4eadc",
      "text": "#2b211e",
      "muted": "#726158",
      "path_text": "#4a3b34",
      "active_tab_bg": "#e7d9c7",
      "active_tab_text": "#2b211e",
      "tab_hover_bg": "#2b211e10",
      "tab_unread_dot": "#ef4b3f",
      "close_hover_bg": "#2b211e18",
      "add_bg": "#e9dccb",
      "add_hover_bg": "#dfd0bc",
      "border": "#2b211e24",
      "icon": "#4e3f38",
      "icon_hover_bg": "#2b211e14",
      "icon_active_bg": "#c9372a1c",
      "icon_active_fg": "#b92d26",
      "window_controls_fg": "#2b211e",
      "window_controls_hover_bg": "#2b211e14",
      "window_controls_close_hover_bg": "#c9372a",
      "window_controls_close_hover_fg": "#ffffff"
    },
    "canvas": {
      "background": "#261d1c",
      "split_divider": "#f0b94b26"
    },
    "card": {
      "header_bg": "#322523",
      "header_border_bottom": "#f0b94b26",
      "title_text": "#f4ede4",         // 普通卡片标题（浅米白）
      "title_unread_text": "#f3a159",  // 未读/新通知卡片标题高亮
      "provider_mark": "#ef5b3c",      // 卡片左侧星标/品牌标识色
      "header_icon": "#e5d8cd",
      "header_icon_hover_bg": "#ffffff1c",
      "env_pill_bg": "#e7c667",        // 如「共享工作目录」
      "env_pill_text": "#2c2015",
      "unread_pill_bg": "#e7c667",     // 如「新通知」
      "unread_pill_text": "#2c2015",
      "body_bg": "#faf4e8",
      "radius": 10,
      "border_width": 1.2,
      "border_normal": "#827573",
      "border_focused": "#d9a34c",
      "border_unread": "#f6450e",
      "border_unread_focused": "#ff5b24",
      "shadow_normal": "#00000040",
      "shadow_unread": "#f6450e4d"
    },
    "terminal": {
      "background": "#faf4e8",
      "foreground": "#2a221f",
      "cursor": "#d9412e",
      "cursor_accent": "#faf4e8",
      "cursor_style": "bar",
      "selection_background": "#e7c66766",
      "selection_foreground": null,
      "search_match_bg": "#e7c66788",
      "search_active_bg": "#f3a159cc",
      "scrollbar_thumb": "#2a221f38",
      "scrollbar_track": "#00000000",
      "ansi": [
        "#2a221f", "#d9412e", "#2c7a48", "#c68a14", "#23599c", "#983c78", "#1f7b7a", "#b8aba0",
        "#6e5f56", "#ef5a43", "#3a9a5e", "#df9e20", "#3472bd", "#b55293", "#2b9998", "#fdf8f0"
      ]
    },
    "history": {
      "background": "#faf4e8",
      "text": "#2a221f",
      "muted": "#76675e",
      "quote_bg": "#9f968e42",
      "quote_border": "#c9372a88",
      "code_bg": "#efe5d5",
      "code_text": "#8b241c",
      "link_text": "#23599c",
      "divider": "#2a221f24",
      "selection_bg": "#e7c66766"
    },
    "settings": {
      "background": "#f8efe2",
      "nav_bg": "#efe3d2",
      "nav_text": "#5e4e46",
      "nav_active_bg": "#fdf8f0",
      "nav_active_text": "#c9372a",
      "card_bg": "#fdf8f0",
      "card_muted_bg": "#f3e8d8",
      "text": "#261e1b",
      "muted": "#6c5e56",
      "line": "#30231c24",
      "line_strong": "#30231c3d",
      "primary_fill": { "type": "linear", "angle": 180, "stops": [["#cd321e", 0.0], ["#b72313", 1.0]] },
      "primary_hover_fill": { "type": "linear", "angle": 180, "stops": [["#db3a25", 0.0], ["#c12716", 1.0]] },
      "primary_text": "#fff9f5",
      "primary_shadow": "#7a161040",
      "secondary_btn_bg": "#f4eadc",
      "secondary_btn_hover_bg": "#eadbc7",
      "secondary_btn_border": "#30231c2e",
      "secondary_btn_text": "#2c221e",
      "table_header_bg": "#441f31",
      "table_header_text": "#f8e8d8",
      "table_header_radius": 8,
      "badge_warm_bg": "#efe0a2",
      "badge_warm_text": "#4a3a0d",
      "badge_cool_bg": "#dce8b8",
      "badge_cool_text": "#2b4518",
      "input_bg": "#fdf8f0",
      "input_border": "#30231c33",
      "input_focus_border": "#c9372a",
      "input_focus_ring": "#c9372a26",
      "input_text": "#261e1b"
    },
    "notification_drawer": {
      "background": { "type": "linear", "angle": 180, "stops": [["#6a1412", 0.0], ["#4b0d0c", 1.0]] },
      "outer_radius": 12,
      "shadow": "#00000073",
      "title_text": "#fdf0ea",
      "icon": "#fdf0ead9",
      "icon_hover_bg": "#ffffff1c",
      "card_bg": "#faf3e8",
      "card_border": "#2a1b181f",
      "card_radius": 9,
      "card_source_text": "#7a6b62",
      "card_title_text": "#241c19",
      "card_body_text": "#332824",
      "card_time_text": "#7a6b62",
      "scrollbar_thumb": "#ffffff47",
      "scrollbar_track": "#00000000",
      "switch_on_bg": "#ee4c2b",
      "switch_off_bg": "#ffffff33",
      "switch_knob": "#ffffff",
      "footer_text": "#fdf0ea",
      "frame": {
        "enabled": true,
        "stroke": "#f26c42b8",
        "stroke_width": 1.25,
        "inset": 5,
        "cut_size": 12,
        "top_left_accent": true,
        "header_divider_notch": true,
        "footer_divider_gap": true
      }
    },
    "popover": {
      "background": "#fdf8f0",
      "border": "#30231c2e",
      "shadow": "#1a110e38",
      "text": "#261e1b",
      "muted": "#6c5e56",
      "hover_bg": "#f3e8d8",
      "selected_bg": "#c9372a1c",
      "selected_text": "#b92d26",
      "danger_text": "#b82d23",
      "danger_hover_bg": "#c9372a18"
    },
    "footer": {
      "background": "#292021",
      "top_line": "#f0b94b2e",
      "text": "#d7cbc2",
      "muted": "#9b8c85",
      "divider": "#ffffff1f",
      "accent": "#f3c865",
      "branch_text": "#e69a5c",
      "cache_pill_bg": "#58431b",
      "cache_pill_border": "#f3c86573",
      "cache_pill_text": "#f3c865",
      "cache_pill_dot": "#f3c865"
    }
  },

  "decorations": {
    "sidebar": [
      {
        "src": "assets/sidebar-art.png",
        "anchor": "top-right",
        "width": 205,
        "height": 295,
        "offset": [12, 32],
        "opacity": 0.34,
        "fit": "cover",
        "fade_bottom": { "start": 0.50, "end": 1.0 },
        "tint": { "color": "#7f1c19", "strength": 0.25 }
      }
    ],
    "topbar": [
      {
        "src": "assets/topbar-decal.svg",
        "slot": "trailing-space",
        "height": 22,
        "min_free_width": 160,
        "margin_right": 10,
        "opacity": 0.95
      }
    ],
    "settings_header": [
      {
        "src": "assets/settings-decal.svg",
        "anchor": "center-right",
        "height": 22,
        "min_free_width": 180,
        "margin_right": 44
      }
    ],
    "notification_drawer": [
      {
        "kind": "header-art",
        "src": "assets/drawer-peek.png",
        "anchor": "top-right",
        "width": 92,
        "height": 64,
        "offset": [-48, -6],
        "opacity": 0.58
      },
      {
        "kind": "footer-decal",
        "src": "assets/drawer-slash.svg",
        "height": 14,
        "opacity": 0.88
      }
    ],
    "canvas": []
  },

  "overrides": {}
}
```

### 4.3 自动派生兜底与 `overrides` 白名单
- 所有非必填字段均按所在区域的感知亮度自动派生（例如未填 `history` 时沿用 `terminal`；未填 `popover` 时沿用 `settings.card_bg`；未填 `notification_drawer` 时沿用 `sidebar` 壳色 + `card.body_bg` 卡片色；未填 `footer` 时沿用 `card.header_bg`；未填 `terminal.ansi` 按 `terminal.background` 亮度回落 `Theme::LIGHT.ansi` 或 `Theme::DARK.ansi`）。
- `overrides` 采用公开白名单键名校验；遇到未知键名时在体检报告中返回带 JSON 路径的警告（不阻塞加载），方便 Agent 快速定位拼写错误。

### 4.4 安全护栏、像素上限与对比度体检
1. **ZIP 与内存资源护栏**：
   - 仅允许 `Stored` / `Deflate` 条目，拒绝 `..`、绝对路径、符号链接、归一化后重名条目；
   - 压缩包输入 ≤ 15 MB、总解压字节 ≤ 24 MB、文件数 ≤ 64、仅允许 `.json`/`.png`/`.webp`/`.jpg`/`.jpeg`/`.svg`；
   - **解码像素与显存预算**：单张位图 ≤ `2560 × 2560`，整包解码总像素 ≤ `12,000,000` 像素（约 48 MB RGBA 上限），并按窗口 DPI 缓存 LRU 上限回收，防止大 PNG 撑爆显存；
   - **SVG 安全校验**：使用 `usvg` 纯离线解析器（禁用外部资源 resolver），严格拒绝 `<script>`、`on*`、`foreignObject`、`<image href="http...">` 及超复杂路径节点。
2. **真实合成背景上的 WCAG 对比度体检**：
   - 在文字实际覆盖的最终合成色（含渐变端点最差值、表头底色、胶囊底色、通知卡底色、终端前景/背景）上计算对比度；
   - 低于 `4.5:1` 报告警告字段与实测比值；若用户在导入弹窗点击「码头一键提亮修复」，引擎按感知亮度调整对应文字色至 `≥ 7.0:1`，并**重新打包生成经校验的新 `.matouskin` 写入皮肤目录**，严格维护单一真相源。

---

## 5. 完整交互与页面规格

### 5.1 导航迁移与 `theme.json` 扩展
- 左侧设置导航新增一级页面 `SettingsPage::Appearance`（「外观与皮肤」/「Appearance & Skins」），置于「通用」分组首位；原「语言与时区」底部的主题选择器移除。
- `theme.json` 原子写入同时保存 `preference`（`"system" | "light" | "dark"`）与 `active_skin`（`null | "<skin_id>"`），完全兼容旧文件。

### 5.2 顶栏快捷换肤按钮与浮层（键盘图标左侧）
- 位于主窗口顶栏右上角工具栏：**`[DAG/通知工具] · [视图布局] · [快捷换肤(调色盘)] · [快捷键键盘] · [更新]`**（精准插在键盘图标正左侧；备注：当前顶栏最左该位置为现有 DAG 入口，保持原功能不改动）。
- 顶栏右侧装饰铭牌（`decorations.topbar`）放于标签条与工具栏之间的真实剩余矩形内，测量实际可用宽度 `< min_free_width` 时自动隐藏，绝不反向挤压标签或触发溢出。
- 点击调色盘图标弹出受 `zones.popover` 驱动的轻量浮层（互斥关闭其他 `Overlay`，`Esc`/点外关闭）：
  1. 官方默认三段速切（`跟随系统` / `浅色` / `深色`）；
  2. 已安装自定义皮肤列表（三色主色圆点 + 皮肤名 + 勾选，点击立即锁死整窗生效）；
  3. 底部快捷动作：「复制 AI 皮肤制作提示词」「管理外观与皮肤…」。

### 5.3 设置 › 外观与皮肤（主页面与 3 个轻弹窗）
1. **主页面**：
   - 页头右上角：`导入皮肤`（文件选择器仅过滤 `.matouskin`，整页亦支持直接拖入 `.matouskin`）+ `复制 AI 制作提示词 | 查看 ▾` 组合按钮；
   - 热重载报错条（仅当前皮肤包更新损坏时出现）：显示路径与具体错误行号，保留上一帧完好画面，提供「复制报错发给 Agent 修复」；
   - 当前使用中状态卡：双区迷你缩略图 + 名称/来源/状态 + 动作（自定义皮肤显示 `导出 / 晒图海报`、`打开皮肤目录`、`删除`）；
   - 官方默认外观条：`跟随系统` / `默认浅色` / `默认深色`；
   - 我的皮肤库网格：每张卡片含双区缩略图、名称、使用中徽章及 **`应用皮肤` / `分享` / `删除`** 三个动作；末尾为虚线 `.matouskin` 导入卡；
   - **删除二次确认与回退**：弹出页内确认框，确认后删除 `<data_root>/skins/<id>.matouskin`；若删除的是当前激活皮肤，自动清零 `active_skin` 并回退到 `theme.json.preference` 对应的官方默认外观。
2. **提示词与规则预览弹窗**：仅唯一本地 Agent 版开场提示词（动态填入 `<data_root>/skins/SKIN_SPEC.md` 与 `<data_root>/skins/<slug>.matouskin` 真实绝对路径及跨平台一行打包命令），提供「打开皮肤目录」与「一键复制提示词」。
3. **导入与自动体检弹窗**：安装前不影响当前皮肤；左侧基于待导入包实时绘制迷你双区预览，右侧展示 4 项校验结果（安全与像素预算、区域覆盖与派生、真实背景对比度、资源就绪），支持同名「覆盖 / 另存副本」与对比度翻车时「一键提亮修复 / 复制修复话术给 Agent」，底部「仅加入皮肤库」「导入并立即应用」。
4. **导出 `.matouskin` 与精修晒图海报弹窗**：
   - **导出 `.matouskin`**：直接从内存中最近一次校验通过的包字节写出，确保即使磁盘包刚被写坏也不会导出坏包；
   - **精修脱敏双拼 PNG 晒图海报（路线 A）**：
     - 切换 **横版 16:9（`1920 × 1080`）** 与 **竖版 3:4（`1200 × 1600`）**；
     - 采用 `tiny-skia` + `resvg` + `cosmic-text` + `image` 离屏绘制：杂志级标题 + 两张真实工程语义的脱敏窗口（`orbit-engine` 渲染重构对话与单元测试 + 干净的通道与模型分配设置页及展开的通知抽屉，绝无「示例/演示/脱敏」字眼与任何用户隐私）+ 底部带真实 `#HEX` 的 5 色主色标尺与终端 ANSI 色带 + 极克制 `码头 MATOU` 标识；
     - 字体：内置具备合法开源分发授权的精简中文字体与等宽字体子集（或按平台安全加载系统 CJK + 等宽字体并验证缺字回退），终端代码按等宽网格单元格对齐绘制；
     - 导出隐私提示：在弹窗底部提示「会话与账号内容已内置替换，如皮肤自带立绘/铭牌含个人署名请自行确认」；
     - 动作：「复制海报图片」（复用 GPUI `ClipboardItem::new_image`）与「保存 PNG 海报」。

### 5.4 后台目录监听与原子热重载
- 引入轻量依赖 `zip`（仅 `deflate` 特性）与 `notify`；
- 监听 `<data_root>/skins/`，对事件做 `150ms` 去抖并统一触发目录重扫（正确处理创建、原子 rename、删除、覆盖、休眠唤醒与 watcher 异常恢复）；
- 读取 `.matouskin` 后立刻关闭文件句柄（适配 Windows 文件占用锁），后台校验解码成功且版本号为最新时才原子切换 `Arc<ResolvedSkin>`，避免旧后台任务晚到覆盖新皮肤；
- 写入 `.matouskin` 与 `SKIN_SPEC.md` / `theme.json` 统一采用同目录临时文件 + `sync_all` + 原子替换（Windows 复用 `project_instructions.rs` 的 `ReplaceFileW` 模式并带短重试）。

---

## 6. 验收基线

1. **1:1 复刻视觉验收**：
   - 使用 `SKIN_SPEC.md` 制作两份验证包：仓库内使用自有原创合规素材与中性命名（`crimson-02`）覆盖全部构图、3 段渐变、多色铭牌、透明立绘淡出、45° 切角内框与折线、卡片四态边框、模型分配深色表头、通知抽屉与暖白终端；本机额外用参考授权素材做主工作台（图 1）与设置+通知抽屉（图 2）实机双屏视觉核对；
   - 核对窄窗、标签拥挤（铭牌优雅隐藏）、多 DPI 缩放、窗口失焦、全屏往返均无错位与漏染。
2. **跨平台实机验收**：
   - macOS：验证实色侧栏在浅/深桌面壁纸下零透色发灰、红绿灯外观自然、切回官方浅/深与跟随系统 100% 恢复；
   - Windows：验证 DWM 深浅属性、138px 三键配色与悬停红、窗口拖动/Snap、主窗/分离窗/DAG 窗一致同步、`ReplaceFileW` 原子热重载无锁冲突。
3. **终端与历史热切验收**：验证空闲活终端、已滚历史、已退出终端、恢复中、同步输出中与分离窗在换肤时背景/前景/16 色/选区 RGBA/滚动条/默认光标形状与离线历史全部同步更新，且不丢滚动位置与选区。
4. **安全、热重载与删除验收**：
   - 非法 ZIP / 路径穿越 / 超大像素 / 含 `<script>` SVG 被拒绝；低对比度警告与一键提亮写回新包生效；
   - 典型皮肤包（≤ 2MB、2 张立绘、4 个 SVG）在主流开发机上落盘后 500ms 内完成热重载；故意写坏 JSON 保持上一帧完好不崩屏并显示可复制报错；
   - 删除当前激活皮肤后自动回退官方默认；导出包取最近校验通过字节。
5. **海报与测试门禁验收**：
   - 16:9 与 3:4 PNG 海报清晰无缺字、终端等宽对齐、剪贴板复制与文件保存正常；
   - 既有 `theme_tokens.rs` 冻结色值测试通过（将原检查 `workspace.rs` 源码字符串的断言更新为组件实际取色断言）；
   - 提交前运行 `pnpm check:identifiers` 零禁用标识。
