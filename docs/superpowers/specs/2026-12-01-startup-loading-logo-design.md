# 启动加载页原版 Logo 磁流体动效设计

- **日期**：2026-12-01
- **定稿 Mockup 基准**：`docs/mockups/startup-loading-logo.html`（模式 `01 · 动量直穿`，速度 `1.35×`，带 `>` 常亮 + `_` 命令行光标闪烁）
- **状态**：用户已确认

## 1. 目标与意图

当码头冷启动或重连本地运行时、尚未拿到工作区层级数据（`self.hierarchy.is_none()`）时，主窗口会停留在整窗等待页（`startup-neutral`）。对于会话历史较长的用户，载入时间可能长达数秒至数十秒。本改动将原本单调的 6px 静态小蓝点替换为**忠于码头原版 2D 矢量 Logo 的磁流体动量直穿 + 命令行光标闪烁动效**，让等待过程既有强品牌辨识度又耐看。

## 2. 范围与非目标

### 范围内
- 仅改造 `apps/native/desktop/src/workspace.rs` 中 `self.hierarchy.is_none()` 时的整窗等待页 `startup-neutral`（正常加载中「正在打开会话…」与整窗重连中「正在重新连接…」两种状态）。
- 新建跨平台（macOS + Windows 通用）独立渲染模块与 GPUI 视图组件，负责 2D SDF 磁流体动画计算与纹理生命周期管理。
- 浅色 / 深色双主题实时联动（`>` 与 `_` 浅色 `#162C4C`，深色 `#DCE6F4`；三色磁流体保持原版 `#D77553` / `#07C160` / `#0768F4` 及原版渐变）。
- 遵循系统 `reduced_motion`（减少动态效果）：开启时只渲染 1 帧 100% 静态原版 Logo，不持续刷新。

### 非目标
- **不改**工作区打开后的顶部悬浮重连状态条（`runtime-connection-status`，继续保留原有 `loading_badge_element` 小蓝点）。
- **不改**运行时阻断/断连错误页面（`connection_message.is_some()`，仍显示「无法连接运行时」及原因说明）。
- **不捏造**虚假的多阶段加载进度副文案；保留既有真实状态文案（「正在打开会话…」/「Opening session…」、「正在重新连接…」/「Reconnecting…」）与元素 ID `"startup-neutral"`，确保现有探针测试零回归。
- **不新增**任何第三方 crate 依赖。

## 3. 视觉与运动规格（1:1 对标冻结 Mockup）

- **布局**：
  - 居中垂直排布：上方 `248 × 248` 逻辑像素动画舞台，下方间距 `8px` 显示 `13px` 状态文案（`palette.workspace.text`），整体轻微上移 `-8px` 保持视觉居中。
  - 背景沿用 `palette.workspace.canvas`（浅色 `#F7F8FA` / 深色 `#181A1E`）。
- **几何基准（`1024×1024` 原始 Logo 坐标，`viewSpan = 860.0`，视口中心 `(506.0, 522.0)`）**：
  - 暖橙球 `O0 = (542.65, 402.86), r = 59.13` (`#D77553`)
  - 翠绿球 `G0 = (738.59, 553.58), r = 25.51` (`#07C160`)
  - 钴蓝球 `B0 = (496.28, 699.67), r = 41.74` (`#0768F4`)
  - 汇聚中心 `CENTER = (600.0, 548.0)`
  - 左侧静止 `>` 折线：`(241.21, 357.44) → (429.00, 473.00) → (241.19, 589.61)`，线宽 `48.0`，平切端头（butt）+ 圆拐角（round）。
  - 横杠 `_` 矩形：`x = 435, y = 582, w = 264, h = 28`。
- **图层穿插顺序（严格还原 `assets/logo.svg`）**：
  1. 底层液桥：`orange-green` 液桥、`green-blue` 液桥（被 `_` 压住）
  2. 工业骨架：常亮 `>` + 带闪烁透明度的 `_`
  3. 顶层液态：三球 2D `smin` 融球体 + `orange-blue` 液桥（从 `_` 前面盖过去）
- **运动参数（定稿：`01 · 动量直穿 @ 1.35×`）**：
  - 速度倍率：`SPEED = 1.35`（等效 `t = elapsed_secs * 1.35`）。
  - 主周期：`period = 2.8`（乘以 `1.35×` 后真实一轮来回约 `2.074s`）。
  - 位置曲线：`theta = (t / 2.8) * 2π`，`raw = cos(theta)`，`s = sign(raw) * |raw|^0.78`。
  - 对侧穿透缩放：正向 `s >= 0` 用 `1.0`；对侧 `s < 0` 橙/蓝用 `0.84`、绿用 `0.70`（距左侧 `>` 留出干净呼吸间距，零碰触）。
  - 融核膨胀：`near = 1 - |s|`，`core_boost = near^1.4`，半径分别增幅 `+24% / +45% / +28%`。
  - 2D 融球黏连半径：`k_merge = 22.0 + core_boost * 46.0 + sin(near * π) * 30.0`。
  - 三色高斯渐变旋角：`swirl = (1.0 - s) * 1.15`。
  - 命令行光标 `_` 闪烁：`blink_period = 1.06`（按同速时间 `t` 运行），`[0..0.46)` 常亮 `1.0`，`[0.46..0.54)` smoothstep 收暗，`[0.54..0.92)` 灭态，`[0.92..1.0)` smoothstep 点亮；实际透明度 `bar_alpha = 0.06 + 0.94 * cursor_on`。

## 4. 技术方案与选型

- **选定方案：纯 Rust 跨平台 2D SDF 光栅化 + GPUI `RenderImage`**
  - 新建 `apps/native/desktop/src/startup_logo_loader.rs`（含纯函数位姿计算、2D SDF 像素光栅化、以及 `StartupLogoLoader` GPUI `Entity` 视图）。
  - **像素格式**：按 GPUI 0.2.2 常规图片管线要求输出 **straight BGRA**（`[B, G, R, A]`，参考 `recovery_water_macos.rs:164-173`）。
  - **性能控制**：
    - 画布物理分辨率按 `min(scale_factor, 2.0)` 封顶（最大 `496×496`，且每帧先计算实际非空 AABB 包围盒，仅对包围盒内像素求值，空白区域跳过）。
    - 使用后台任务（`cx.background_executor()`）异步光栅化单帧，不阻塞主线程事件循环；同一时刻至多 1 个在途任务（inflight guard），按约 60fps 推进下一帧。
  - **显存与生命周期管理**：
    - `Workspace` 持有 `startup_logo: Option<Entity<StartupLogoLoader>>`；
    - 仅当处于 `startup-neutral` 正常加载/重连分支时按需创建（或复用）并同步 `AppTheme`；
    - 一旦进入主工作区（`self.hierarchy.is_some()`）或切换为报错状态时，立刻移除并清理 `startup_logo`，释放 GPUI 纹理（通过 `window.drop_image` / `cx.drop_image`），后台零残留、零继续调度。
- **未选方案**：GPUI `PathBuilder::fill()` 仅支持纯色填充，无法还原融球拉丝与三色高斯平滑渐变，视觉与定稿 Mockup 差距较大，故不采用。

## 5. 验证标准

1. **单元测试**：
   - 位姿与时间函数：验证 `1.35×` 速度、静态原点 `t=0` 精确对齐 `O0/G0/B0`、中心融核 `near=1` 半径膨胀、对侧穿透时绿球与 `>` 尖端无重叠、光标闪烁亮/灭区间边界、`reduced_motion` 固定返回静态原版位姿。
   - 像素光栅化：验证 straight BGRA 通道顺序（暖橙像素 `R > B`、钴蓝像素 `B > R`、翠绿像素 `G > R && G > B`，绝不出现红蓝反色）、浅/深主题下 `>` 颜色正确、透明背景 `alpha == 0`、无 NaN / panic。
2. **既有探针回归**：`database_recovery_probe`、`session_levels_probe` 及 `cargo test -p matou-native-desktop` 全部通过。
3. **品牌门禁**：`pnpm check:identifiers` 通过。
4. **实机视觉验收**：通过桌面端实际启动/探针截图或导出帧图，肉眼核对浅色/深色下的静态态、中心融核态、对侧穿透态与光标闪烁，确认与 `docs/mockups/startup-loading-logo.html` 一致。
