# 会话卡片操作位置保护 · 独立审查修复

本轮按原规格复现并修复五项问题。下表的失败来自修复前实际执行的 GPUI 无头用例。圆角复现使用加载后确认为 15 px 的皮肤。

| 项目 | 修复前 | 修复后用例 | 代码 |
| --- | --- | --- | --- |
| 重叠终端输入 | 上层 B 发出选择事件，底层 A 同时收到鼠标按下、释放和键入的 `k`。A 的「回到输入区」按钮被盖住时，B 也收不到下一次键入 | B 收到选择、拖动和键入。A 无鼠标或键盘事件。交换两侧鼠标协议后，只有 B 收到协议按下、释放。点击 A 被盖住的按钮所在区域，选择和键入都到 B | [终端鼠标入口](../../apps/native/desktop/src/terminal_surface.rs)、[画布命中绑定](../../apps/native/desktop/src/workspace.rs) |
| 滚轮后悬停 | 右侧剩余 608 px，左侧剩余 −844 px。悬停首帧都跳到 0 | 滚动 24 px 后进入另一卡并移出。六帧读数分别保持 608 px 和 −844 px，边缘导航用例继续通过 | [画布滚动与悬停](../../apps/native/desktop/src/workspace.rs) |
| 静止鼠标下的第一击 | A 滑到停放的鼠标下，实际命中 A，第一次按下未发送焦点请求 | 测试中途不发 MouseMove。第一次按下请求 A，随后 `k` 只送至 A | [卡体输入](../../apps/native/desktop/src/workspace.rs) |
| Runtime 提交前断线 | 点击 B 已入队，新一代 Ready 仍报告 A，B 重发 0 次 | 旧焦点时用新编号重发一次 B，已提交时重发 0 次。切画布、停用、移除或发起新导航后重发 0 次。旧代回执和断线输入均未覆盖新状态 | [重连接受策略](../../apps/native/desktop/src/workspace.rs)、[无头连接夹具](../../apps/native/desktop/src/runtime_bridge.rs) |
| 实际皮肤圆角 | 15 px 卡片距左上各 4 px 的裁切点触发了 C 的请求 | 同一点在 12 px 时命中，在 15 px 时没有激活。15 px 下实际接受的右下角点击在收窄和抬升时继续命中 | [圆角命中和位置求解](../../apps/native/desktop/src/workspace.rs) |

## 实现取舍

- 终端的按下、滚轮、无按键鼠标报告和会聚焦的按钮都核对当前画布的顶层命中。已开始的拖动和松手继续交给原终端。点击检查使用圆角体，允许透明角露出的卡片接收输入。
- 普通悬停继续改变预览宽度。仍有临时留白时保留滚轮或拖动留下的偏移，明确的边缘导航继续处理滚动。
- 同画布重连复用已有待 Ready 焦点状态。Ready 已经确认的选择直接结算，需要确认的选择只重发焦点。脱离该画布或目标失效时丢弃旧意图。
- 命中保存上一帧画出的圆角，下一帧的位置求解读取要绘制的圆角。旧排序方式继续使用原命中规则。

## 无头测试记录

日志位于 Foreman 本轮 `logs` 目录。

| 检查 | 结果 | 日志 |
| --- | --- | --- |
| 修复前定向复现 | 6 条失败，退出码 101 | `review-red.log` |
| 被盖住的「回到输入区」按钮复现 | 1 条定向失败，退出码 101 | `review-overlap-footer-actual.log` |
| 修复后桌面卡片回归 | 30 条通过，退出码 0 | `review-card-suite-final.log` |
| 终端组件回归 | 63 条通过，退出码 0 | `review-terminal-surface.log` |
| Core 卡片布局与排序 | 5 条通过，退出码 0 | `review-core-final.log` |
| Runtime 卡片进程契约 | 3 条通过，退出码 0 | `review-runtime-final.log` |
| 桌面编译检查 | 退出码 0 | `review-check-final.log` |
| 修改范围内 Rust 格式、差异空白与标识检查 | 均为退出码 0 | `review-format.log`、`review-diff.log`、`review-identifiers.log` |

## 验证边界

鼠标输入和动画场景使用真实 GPUI 渲染及事件分发的测试窗口。断线用例替换了测试连接代次并从 Workspace 的 Ready、旧回执和发出指令入口取证，Runtime 进程测试另行验证请求编号及持久化。真实 Runtime 管道的事务前故障注入、真实触控板、输入法组合输入、macOS 与 Windows 的前台窗口仍待实机验收。

## 独立复核补测 · 被遮住的历史失败横幅

在双终端重叠测试中，将 A 的失败横幅绘制到 B 普通终端网格下方。按下与释放保持同一动画时刻，两个按钮落点的 `carousel_hit` 均为 B。

- 修复前，隐藏的「重试」发出 A 的 `Latest` 读取并进入待回执状态，隐藏的「关闭」清除了 A 的失败状态。两次点击中 B 都发出选择事件并收到 `h`。定向用例退出 101，见 `history-banner-render-red.log`。
- 横幅的左键按下和历史按钮的共用点击回调都复用终端现有命中检查。共用回调覆盖历史重试、关闭、文本与工具展开，键盘点击沿用原路径。[横幅按下](../../apps/native/desktop/src/terminal_surface.rs)、[共用点击](../../apps/native/desktop/src/session_history_seam.rs)
- 修复后，两个被遮按钮均保留 A 原有失败状态且没有历史读取请求，B 仍收到选择和 `h`。两种原排序模式下，可见的重试及关闭按钮照常工作。共用回调的测试也覆盖了文本和工具展开、键盘触发与脱出窗口。定向用例退出 0，桌面卡片 30 条、终端组件 64 条均通过，见 `history-banner-green.log`、`history-banner-card-suite.log` 和 `history-banner-terminal-suite.log`。
