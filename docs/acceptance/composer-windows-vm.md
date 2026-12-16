# 会话输入区 · Windows 11 ARM64 虚拟机实测

2026-12-13，本机 Parallels「Windows 11」虚拟机（Windows 11 ARM64，10.0.26300，200% 缩放，用户已登录桌面）。运行 macOS 上交叉编译的 x64 MSVC 测试程序，由 Windows x64 模拟层执行。**不是原生 x64 硬件，不测性能；未运行正式安装版，未联网，未安装依赖。**

## 环境与通道

- 测试程序来自 `windows-test-link.sh` 产物，经 Parallels 共享目录 `\\Mac\Home\m4vm` 送入 guest 的 `C:\m4vm`，只含两个测试 EXE 与 `ghostty-vt.dll`。
- 本次 `prlctl exec` 不可用（GuestTools `possibly_installed`，会话无法打开）。用一次运行对话框启动 `\\Mac\Home\m4vm\run.bat`：该脚本轮询共享目录里的 `cmd.txt`，执行后把输出写到 `out.txt` 并留下 `done.txt`。命令通道只读写这个目录，未触碰 guest 其他数据。
- 虚拟机原本处于挂起；按用户授权启动，未改动系统设置、未安装、未关机。

## 结果

| 测试组 | 结果 | 证据 |
|---|---|---|
| `conversation_view::composer::tests::`（含菜单矩阵） | 46 通过，0 失败，2 忽略（负载计时） | `windows-vm/composer.txt` |
| 其中 `ux_tests` | 15 通过，0 失败，2 忽略 | 同上 |
| `conversation_input::` | 24 通过，0 失败 | `windows-vm/input.txt` |
| `conversation_view::replay::tests::` | 9 通过 | `windows-vm/replay.txt` |
| `conversation_view::tests::` | 19 通过 | `windows-vm/view.txt` |
| 重连顺序 `reconnect_order_tests` | 7 通过 | `windows-vm/out.txt` |
| 运行时 `owner::quit_draft_tests` | 5 通过 | `windows-vm/out.txt` |
| 运行时 `owner::control_tests` 的 ac07 | 11 通过 | `windows-vm/out.txt` |
| 运行时 `worker::tests` | 3 通过 | `windows-vm/worker.txt` |

### 发现并修复的测试缺陷

`ux_tests::focus_undo_preedit_and_switch` 用 `cmd-z` 模拟撤销。gpui 里 `cmd` 是平台键，在 Windows 是 Win 键；产品编辑器按 `rename_input.rs:744–747` 在非 macOS 使用 Ctrl。测试因此在新平台不撤销，断言失败。改为 `secondary-z`（macOS 为 Cmd，其他平台为 Ctrl），与被测实现一致。改后 macOS 复跑同组 15 通过、2 忽略，无回归；Windows 15 通过、2 忽略。未改产品代码。

## 不通过或不能作为通过的部分

- 运行时完整集（并行）：437 通过、108 失败、3 忽略。失败集中在 `claude_request_gateway`（40）、`conversation::claude`（22）、`conversation::codex`（21）及材料/网关用例。抽样原因：测试在 `CARGO_MANIFEST_DIR`（macOS 源码路径）下建临时目录，在 guest 不存在（os error 3）；部分用例需 Node 夹具脚本或 Unix 能力。这些是交叉编译产物离开源码树的限制，不是产品行为结论。完整集应在有源码和 Node 的 Windows 环境运行。
- 桌面完整集：682 通过、3 失败、3 忽略。三个失败中，`workspace::conversation_workspace_tests::conversation_workspace_paints_messages_and_tool_above_first_approval` 在 macOS 同样失败（`desktop-full-macos.y0v1NY`，HEAD 既有用例），其余两个焦点/命中用例在 macOS 通过、Windows 失败，尚未定因，待单独定位。
- 四卡共享运行时测试在源码中仅编译于 macOS，本次 Windows 二进制不含这些用例。
- 未测：真实中文输入法、屏幕可见效果、窗口焦点与关闭、长会话和按键延迟、真实附件（原件授权限 Unix）、真实账号与 CLI。

## 复跑

macOS 侧：`bash .superpowers/sdd/composer-fourcards-1213/windows-test-link.sh -p matou-native-runtime --features conversation-fake --lib` 与 `-p matou-native-desktop ... --lib`。guest 侧：把 EXE 放到 `C:\m4vm`，`ui.exe conversation_view::composer::tests:: --test-threads=1` 等。通道脚本和证据在 `.superpowers/sdd/composer-fourcards-1213/`。
