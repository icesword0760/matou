# Plan 4a 四家收口验收

日期：2026-12-07
工作区：`matou-ui-session-01`
分支：`feat/ui-session-01`

## 交付结果

- DSH 已加入会话 provider 工厂。`dsh` 卡片按自身 provider 创建 DSH adapter，卡片身份与 adapter 不匹配时在停止原终端前拒绝。
- DSH 切回终端使用既有 `dsh_launch::prepare`，参数为 `dsh-tui --resume <原 session id>`。启动计划、工作目录和环境都来自同一条 provider relaunch 路径。
- DSH 终端回切等待 hook 的 `Ready` 身份确认，确认值必须与原绑定 ID 相同。准备失败、身份不一致或恢复超时会保留会话界面，不回退到 shell。
- 桌面 provider 矩阵新增 DSH，所有四家都通过同一套会话界面矩阵。
- 未接入真实账号、真实 CLI、真实 DSH 或模型回合。

## 四家 × 五类离线矩阵

| Provider | 消息/工具 | 权限 | 问题/表单 | 命令 | 输入/停止/恢复 |
| --- | --- | --- | --- | --- | --- |
| Claude | 开放，消息和工具进入时间线 | 开放，保留 provider 选项，支持修改输入 | 开放，支持取消 | 开放，按白名单显示 | 新回合、停止和同会话恢复开放。运行中补充关闭并显示原因 |
| Codex | 开放，消息和工具进入时间线 | 开放，权限选项按协议显示，修改输入关闭 | 问题取消关闭并显示原因。表单按协议处理 | 开放，按白名单显示 | 运行中补充开放。停止和同会话恢复开放 |
| Antigravity | 开放，消息和工具进入时间线 | 开放，按 ACP 能力显示 | 开放，支持取消 | 开放，按白名单显示 | 运行中补充关闭并显示原因。停止和同会话恢复开放 |
| DSH | 开放，消息、工具、后台任务进入时间线 | 开放，审批修改输入关闭并显示原因 | 开放，支持取消 | 开放，只显示 DSH 白名单命令 | steer 和 queue 都关闭并显示原因。停止和同会话恢复开放 |

矩阵中的关闭项没有绘制可点击的假按钮。运行中的输入区域读取 provider profile 的原因文案。命令菜单只来自 adapter 声明的命令目录。

## 测试证据

| 检查 | 结果 |
| --- | --- |
| `terminal_relaunch_contract` | 3 passed。覆盖四家计划、DSH `dsh-tui --resume dsh-session`、cwd 和环境校验 |
| `conversation_switch_contract` | 14 passed。覆盖 provider 选择、切换确认、停止、恢复、同 ID 和失败保留 |
| `conversation_provider_contract` | 2 passed。覆盖四家 fake/real factory、卡片 kind 和身份拒绝 |
| `provider_matrix_contract` | 1 passed。覆盖四家 × 五类能力和 queue/steer 开放门禁 |
| 桌面 `--lib conversation` | 22 passed。覆盖 Claude、Codex、Antigravity、DSH 的真实 GPUI 测试窗口和交互控件边界 |
| 桌面 `--lib` | 540 passed，2 ignored。既有桌面全量回归通过 |
| 四家 adapter 与 worker 契约 | Claude 18、Codex 18、Antigravity 17、DSH 11、worker 6，全部通过 |
| `pnpm check:identifiers` | 通过 |

完整命令输出保存在 Foreman 日志目录 `/Users/icesword/.claude/agent-foreman/runs/码头-ui计划4a-01/logs/`。

## 未验证项

- 真实 Claude、Codex、Antigravity、DSH 账号、模型回合和额度未接入，留给 Plan 4b。
- Windows 实机、macOS 前台输入法和真实安装包未在本批验证。
- 本批没有启动真实 DSH TUI 或打开真实生产桌面窗口，因此没有新增真实桌面截图。桌面交互使用 GPUI 测试窗口和离线 fake adapter 验收。
- 现有编译输出仍有基线 `private_interfaces`、`unexpected_cfgs` 等警告，没有新增阻断错误。

## 工作区边界

本批只修改了会话 runtime、终端 relaunch 分发、桌面会话矩阵和本报告。预先存在的 `apps/native/runtime/examples/`、`docs/acceptance/ui-session-plan-3.md`、`问题.md` 保持原样。没有执行 push、账号登录、模型调用或发布。
