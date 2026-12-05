# 会话卡片操作位置保护验收

## 交付内容

- 设置 → 会话卡片 → 排列方式提供「手动排序」「按最近活动排序」「活动排序 · 保持操作位置」。新选项由用户主动开启，旧配置和缺省值沿用原有映射。SQLite 复用原偏好，不需要迁移表结构。
- 第三种方式沿用活动排名。卡片换序时保留实际点击位置，按当前需要增加左右临时留白。鼠标滚轮、拖动、边缘浏览和新卡揭示从当前画面接管。
- 保存的几何使用正常布局坐标。冷启动保留选定策略与会话身份，按权威顺序直接绘制。窗口仍打开时，Runtime 重连会保留同一层级下仍有效的本地点选。

## 代码和测试入口

| 范围 | 文件 |
| --- | --- |
| 偏好、事务冻结、图投影 | [session_graph.rs](../../apps/native/core/src/session_graph.rs)、[核心卡片契约](../../apps/native/core/tests/session_graph_contract/card_layout.rs) |
| 设置回执、焦点请求关联、Runtime 重启 | [owner.rs](../../apps/native/runtime/src/owner.rs)、[host.rs](../../apps/native/runtime/src/host.rs)、[Runtime 进程测试](../../apps/native/runtime/tests/process_contract/card_layout.rs) |
| 三单选和兼容旧图 | [settings_shell.rs](../../apps/native/desktop/src/settings_shell.rs)、[workspace.rs](../../apps/native/desktop/src/workspace.rs) |
| 点击位置、布局余量和几何恢复 | [carousel_motion.rs](../../apps/native/desktop/src/carousel_motion.rs)、[workspace.rs](../../apps/native/desktop/src/workspace.rs)、[无头卡片测试](../../apps/native/desktop/src/workspace_card_focus_tests.rs) |
| 同步更新的测试夹具 | 冻结图默认值、会话卡片探针、README 截图探针 |

## 失败与修复证据

| 场景 | 失败或改前证据 | 改后验收 |
| --- | --- | --- |
| 旧偏好迁移 | `task1-core-red.log` 中缺省投影的 `cardSortMode` 为 `Null` | 旧 true、旧 false、缺省、新字段优先与未知值回退均由核心契约覆盖 |
| 1320 px 卡片视口，B/C/A → A/B/C | 在同一 GPUI 夹具中，原活动排序将 B 移开，卡片左缘差超过 100 px | 第三策略逐帧检查 B 左缘在 1 px 内，鼠标命中 B，每帧的键盘输入只送 B |
| 左侧留白的浏览过渡 | `task3-geometry-red.log` 记录保存了 80 px，正常范围投影应为 0 | 两条保存入口由同一个投影写入 `scrollLeft` 和 `anchorViewportOffset`，保留 `splitLayout` |

## 无头回归

- 固定宽度三卡连续晋升的逻辑滚动为 632 → 632 → 1264 px，右侧追加量为 728 → 728 → 1360 px。重复绘制读回相同数值。动画中的 A→B→A 回点覆盖负向滚动和实际左侧留白，旧回复到达时键盘输入持续送往最后点击的 A。
- 混合卡宽与卡片抬升时，从 GPUI 实际卡体右下角按下并检查每帧命中。另有四个圆角、右缘和底缘的几何用例，以及减弱动态效果用例。
- 正负缓冲分别验证了首步滚动。正向缓冲另外覆盖空白拖动、隐藏终端退挂载和鼠标纵向编码仍由当前终端接收。边缘浏览和新卡揭示由当前画面接手。揭示中的直接点击可接管，匹配的焦点失败会回到 Runtime 的当前会话。
- 重建 GPUI 测试窗口验证了两侧留白的保存与重开结果，同一窗口另测 Runtime 重连。冷启动同一选择正常排满，首屏外的选中卡在第一帧滚到正常可见的位置。另有分屏、删除目标和切换画布的回归用例。

日志目录为 `/Users/icesword/.claude/agent-foreman/runs/matou-card-position-impl-01/logs`。

| 检查 | 结果 | 日志 |
| --- | --- | --- |
| 核心排序、卡片、交互与几何契约 | 20 通过，2 个仓库导出用例按原配置忽略 | `verified-core.log` |
| Runtime 卡片布局、重启和只读恢复 | 6 通过 | `verified-runtime.log` |
| 桌面卡片焦点和布局 | 23 通过 | `verified-card-focus-layout.log` |
| 中英文设置文案 | 1 通过 | `desktop-settings-final.log` |
| 卡片动画契约 | 3 通过，1 个仓库导出用例按原配置忽略 | `desktop-motion-final.log` |
| 桌面与会话卡片探针编译检查 | 均通过 | `desktop-check-final.log`、`desktop-probe-final.log` |
| 品牌标识门禁和补丁检查 | 均通过 | `verified-identifiers.log`、`final-diff-check.log` |

## 实现取舍

- 设置保存期间先显示单选结果，画布在确认保存后改变策略。Runtime 将保存回执排在已等待发布的旧导航图之后，避免旧图覆盖刚保存的选项。
- 快速 A→B→A 时较早的 A 回执可能先到，焦点失败也可能比已排队的导航图先到。保持位置模式下，被接受的卡片点击带请求编号。成功图照常应用权威顺序，当前点选状态由对应编号结算。沿用既有 Runtime 导航队列和终端输入入口。
- 使用上一帧实际画出的卡片捕获点击。卡宽或抬升会使落点滑出时，以最小横向调整和抬升限制保留命中。其他卡接着上一帧走原有 180 ms 曲线。减弱动态效果使用立即布局。
- 冷启动第一帧对正常区间内不可完整看到的选中卡应用已有可见性计算。同一窗口的有效点击锚按窗口和层级保留在内存。

## 待验收

macOS 与 Windows 的前台安装版视觉、浅色和深色及自定义皮肤、真实触控板惯性、系统减弱动态效果，以及输入法组合输入留待实机验收。无头测试使用 GPUI 测试窗口、模拟输入和临时数据库。Runtime 重连测试模拟终端首帧到达，原生恢复遮罩需要真实平台窗口。

## 独立审查后的回归

五项问题的修复前失败、修复后结果和代码位置见[独立审查修复验收](card-position-review-fixes.md)。原规格与三种排序方式保持一致。
