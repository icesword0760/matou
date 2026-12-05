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

## 点第二张卡后左侧留白

以 `d4219435` 的四卡布局复现。视口宽 1516 px，A 当前选中，B 未选中，宽度分别为 620 px 和 365 px。点击 B 后，Runtime 回执提交 A 的活动顺序，四张卡仍按 A、B、C、D 排列。测试从同一个点击落点验证各帧都命中 B，后续键入也只收到 B 的输入事件。

| 验证 | 修复前 | 修复后 |
| --- | --- | --- |
| B 在视口内的左缘 | 固定在 642 px | 随 A 收起从 642 px 移到 387 px |
| 逻辑滚动及左右留白 | 最后两帧滚动 −255 px，左侧 255 px，右侧 0 px | 五帧滚动与两侧留白均为 0 px |
| 原三卡真实换序 | B 的命中与左缘稳定 | B 左缘 ±1 px、鼠标命中与终端输入均通过，减弱动态用例也通过 |

每一帧先按点击时的逻辑滚动检查命中。若真实换序会丢失命中，且原画面位置仍能容纳点击，则保留三卡用例所需的原位置。其余会丢失命中的情形按新卡体的有效区间做最近调整，补偿落点留 1 px 给布局取整。快速点回的用例从实际露出的卡体找落点，继续核对回执、命中和输入归属。[命中计算](../../apps/native/desktop/src/workspace.rs)、[桌面回归](../../apps/native/desktop/src/workspace_card_focus_tests.rs)

本轮日志位于 Foreman 的 `logs` 目录。`nonfirst-card-red.log` 保存修前的失败和逐帧数值，`nonfirst-card-green.log` 保存修后的逐帧数值及卡片回归，`nonfirst-card-terminal.log`、`nonfirst-card-core.log`、`nonfirst-card-runtime.log` 保存其余回归。安装版视觉与交互仍待实机验收。

卡片 32 条、终端 64 条、Core 5 条、Runtime 3 条均通过。四卡与快速点回用例各复跑五次，见 `nonfirst-card-repeat.log`。差异空白、改动范围内的 Rust 格式与品牌标识检查均通过。

## 真正换序后飞入左侧与露角计数

第三种排序下，卡片因排名提前离开左视界后，使用重排前最后一次绘出的卡片矩形启动纯视觉副本。副本在现有卡片层上方绘制 300 ms，按 `cubic-bezier(.3,.6,.2,1)` 移动，中段上抬 12 px，尺寸从 1 到 0.72，不透明度从 1 到 0.12。真实卡片沿用原有排布、动画、挂载与输入路径。[飞行与收尾](../../apps/native/desktop/src/workspace.rs)、[缓动](../../apps/native/desktop/src/carousel_motion.rs)

左边缘露角宽 7 px，置于卡片下面。10 px 的「‹N」放在底部留出的边距里，避免盖住聚焦卡片。计数取当前完全位于视界左侧的卡片总数，提示淡入和位移为 180 ms。最多并行三张，超出的直接纳入计数。减弱动态效果直接显示提示。冷启动、重连和切换画布或布局会丢弃原动画状态。

| 场景 | 无头 GPUI 证据 |
| --- | --- |
| 单卡飞行与输入 | 原实现的定向测试找不到穿过 B 终端的整卡副本。修复后，重叠采样的副本位于 `(392.5, 46)`，尺寸 `506.5 × 550.5 px`。B 标题在逐帧采样中保持 `(270, 54)` 和 `620 × 42 px`。副本覆盖鼠标落点时，B 实际收到按下、松开、纵向滚轮和 `q`，其他终端没有收到这些输入。 |
| 结束提示 | 单卡飞行结束后测得露角宽 7 px，计数胶囊位于左边缘 `(260, 732)`，尺寸 `22 × 10 px`，在 B 的卡体下方。 |
| 连续重排、并行与浏览 | 第二次重排发生在第一张飞行中。四张卡隐藏时最多三张同时飞，显示「‹4」。横向浏览后变为「‹3」，全部回到视界后提示撤下。减弱动态效果时计数相同，飞行数为零。 |
| 生命周期与模式 | 窗口尺寸变化、分屏、层级切换、画布切换、重连及改用原两模式均结束正在飞行的副本。冷启动恢复画布时只显示当前计数。确认原两模式画面确实有卡片完全在左侧时，依然没有提示。 |

Foreman `logs` 中的 `left-card-cue-red.log` 收录缺少整卡提示的定向失败，`left-card-cue-desktop.log` 收录修后数值和卡片回归。终端、缓动、Core 和 Runtime 的回归分别记录在 `left-card-cue-terminal.log`、`left-card-cue-motion.log`、`left-card-cue-core.log` 和 `left-card-cue-runtime.log`。安装版视觉、真实触控板及输入法组合输入另待实机验收。

原有卡片 68 条与新增 3 条均通过，另有终端 64 条、缓动 8 条、Core 5 条、Runtime 3 条通过。新增用例各复跑五次，见 `left-card-cue-repeat.log`。差异空白、改动范围内的 Rust 格式和标识检查均通过。
