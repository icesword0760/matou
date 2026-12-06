# Plan 2d 终端 relaunch 验收

日期：2026-12-06
分支：`feat/ui-session-01`
基线：`5377dcb6`

## 已完成

- 会话界面切回终端时，按卡片 provider 走已有 Claude、Codex、Antigravity 启动准备和 Owner 入口。
- Claude 计划包含 `--resume <session_id>`。
- Codex 计划通过现有 `CodexResume` 注入 `resume <session_id>`。
- Antigravity 计划包含 `--conversation <session_id>`。
- 切换在新 PTY 身份确认前保持隐藏状态。身份不符、binding 缺失、准备失败或启动失败时保留会话界面和历史，不回退 shell。
- 失败启动会清理新 PTY。切换尾记录仍需通过读回校验后才提交终端视图。
- 桌面设置按 provider 能力开放终端入口。Claude、Codex、Antigravity 可切回终端，未支持类型显示恢复原因。
- 假 CLI 仅接受对应 resume 参数并输出会话 ID 标记。三家各完成三次往返，每次续写一次。

## 验证结果

| 检查 | 结果 |
| --- | --- |
| `terminal_relaunch_contract` | 3/3 通过，覆盖三家 argv、cwd、环境、ID 和失败门禁 |
| `conversation_switch_contract` | 14/14 通过，含三次往返、身份失败、尾记录失败、禁止 shell 回退 |
| desktop conversation | 21/21 通过 |
| desktop 全量 | 539 通过，0 失败，2 个仓库既有 ignored 测试 |
| `pnpm check:identifiers` | 通过 |
| `git diff --check` | 通过 |

命令输出保存在 Foreman 日志目录

- `logs/task5-runtime.log`
- `logs/task5-desktop-full.log`
- `logs/task5-identifiers.log`

## 分步提交

- `0c456164` `feat(runtime): resolve provider terminal relaunch plans`
- `f5d8ebbc` `feat(runtime): relaunch the original CLI when switching to terminal`
- `d297158d` `test(runtime): verify provider CLI relaunch round trips`
- `9c3b86fe` `feat(desktop): enable provider-aware return to terminal`

## 未验证项

- 未接真实 Claude、Codex、Antigravity 账号，未联网，未发模型回合，未消耗额度。
- 未做 macOS 前台真实 provider 冒烟。
- 未做 Windows 实机、输入法候选窗和焦点链验证。
- 未安装或发布桌面包。

## 工作树边界

`apps/native/runtime/examples/` 和 `问题.md` 按任务要求保留为未跟踪文件。源代码和测试改动均已分 Task 提交。

## 实施决定

切换事务复用现有 host provider 准备链，`TerminalRelaunch` 负责 provider、binding、cwd、ID 和参数契约校验。这样保留了原有路由、权限和设置环境，避免切换分支另写一套 CLI 参数。真实 provider 的身份确认继续由现有 provider hook/adapter 事件完成，测试使用本地假 CLI。
