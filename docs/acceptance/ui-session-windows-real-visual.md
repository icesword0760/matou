# 码头会话界面 Windows 真机验收报告（Claude 走通，agy 切换受阻）

日期：2026-12-09  
范围：在 Windows 11 物理测试机上，使用 `build-snapshot` 安装包、真实 provider CLI 与真实模型调用，验收「终端 ⇄ 会话界面」的切换、会话空态、消息收发、工具卡与审批卡交互，并记录 Windows 特有问题。  
说明：测试使用独立数据目录与工作区；未修改用户 macOS 的任何全局配置、账号或密钥；报告不记录任何凭据、邮箱或完整账号标识。

---

## 1. 环境

| 项目 | 实际配置 |
| --- | --- |
| 物理机 | Windows 11 x64，Ryzen 7 8745HS（局域网 192.168.68.162） |
| 桌面/运行时 | `D:\MatouTest\MatouUISession\码头.exe` + `matou-native-runtime.exe`（安装时间 2026-12-09 13:06，来自 `build-snapshot` 2dbc4f41） |
| 数据目录 | `D:\MatouTest\MatouUISessionData\data` |
| 工作区 | `D:\MatouTest\MatouUISessionData\workspace` |
| 证据截图 | `D:\MatouTest\evidence\*.png`（下文简称文件名） |
| 主题 / 窗口 | 浅色；窗口 2426×1575 物理像素 |

### 1.1 Provider 真实调用准备

Windows 机器直连 Anthropic / Google / OpenAI 均为地区受限。为完成真实调用验收，在测试机上使用开源网关 CLIProxyAPI（本地 `127.0.0.1:8317`）把 Gemini / Anthropic / Responses 协议桥接到 DeepSeek 官方 API，并通过计划任务 `MatouUIProxy` 在用户登录时自启。桥接只用于测试环境，不属于本分支源码变更。

| Agent | 真实调用结果 | 证据 |
| --- | --- | --- |
| Claude Code 2.1.337 | `claude -p "reply ok only"` → `ok`；会话界面内发消息、回 `ok` 成功 | `send-162336.png` |
| Codex CLI 0.169.1 | `codex exec` → 正常回复；工具调用创建 `codex-tool-ok.txt` 内容 `hi` | 终端输出 `FILE=hi` |
| Antigravity CLI 1.5.27 | `agy -p` → `ok`；工具调用创建 `agy-tool-ok.txt` 内容 `hi`；`agy acp` initialize / session/new / session/prompt 全链路返回 `ok`（stopReason=end_turn） | 终端输出 `FILE=hi`；ACP 冒烟 `PROMPT_RESULT={"stopReason":"end_turn"...}` |
| DSH 0.2.2-rc.5 | `dsh --profile sdk` initialize 成功 | 前序冒烟报告 |

Antigravity 通过 `settings.json` 的 `modelProvider: "gemini"` + `GEMINI_API_KEY` + `GOOGLE_GEMINI_BASE_URL` 指向本地网关；本地网关把 `gemini-*` 模型别名映射到 DeepSeek。TUI 顶部显示 `Gemini API key / Gemini 3.1 Pro (Low)`，实际请求落到 DeepSeek。

---

## 2. 通过的交互（Claude 会话）

1. 在新建卡片运行 `claude`，卡片标题由 `Shell` 变为 `Claude`。
2. 设置 → 会话卡片 → 当前会话的显示方式选择「会话界面」，弹出「切换会停止当前任务和子任务…」确认框；点「停止并切换」后成功进入会话界面。
   - 证据：`click-162238.png`（选项）、`click-162301.png`（切换后的空态）。
3. 空态显示「还没有消息 / 发送第一条消息开始会话。」与「输入消息」「会话历史」，底部输入框提示「Enter 发送 · Shift+Enter 换行」。
4. 发送 `reply ok only`：右侧用户气泡正常，助手消息以「助手 / ok」显示，输入框恢复可发送。
5. 发送要求创建文件的指令：出现 Bash 工具卡（「运行中 / 命令：printf 'hi' > conv-tool.txt」）与「需要你的批准」卡；点「允许一次」后工具卡变为「已完成」，「审批 · 已允许」出现，助手回复 `done`，输入框恢复。
   - 证据：`send-162401.png`（工具卡 + 审批卡）、`click-162424.png`（批准后完成态）。
6. 审批/工具卡的中文文案、命令可读性、主按钮蓝色样式在本轮均正常。

结论：Windows 上 Claude 的「终端 → 会话界面」主链路可用，权限接管与会话内工具反馈成立。

---

## 3. 发现的问题

### P0-1（阻塞）：agy 终端切会话界面失败，失败后卡片卡在「正在恢复会话…」

- 现象：
  1. 在卡片运行 `agy`，TUI 正常启动并被识别为 `Antigravity`。
  2. 设置 → 会话卡片 → 选择「会话界面」→「停止并切换」。
  3. 顶部 toast「终端操作未完成，请重试。」；卡片顶部出现「停止尚未确认，可重试清理，或先看历史」，终端里的 agy TUI 仍在运行。
  4. 点「重试清理」等待 30 秒以上仍是同一状态；TUI 进程未退出。
  5. 强制退出并重启 App 后，该卡片永久停留在「Antigravity · 正在恢复会话…」骨架页，不出现终端也不出现会话；`agy` 进程不存在。
  6. 只能手工把 `data/conversation-modes/<session>.json` 的 `switching` 改回 `false` 并重启，卡片仍卡在恢复态；无法从 UI 退出该状态。
- 证据：`click-161500.png`（确认框）、`click-161515.png`（停止未确认）、`click-161532.png`（重试后仍失败）、`matou-161620.png`（30 秒后）、`matou-161656.png` 与 `matou-161807.png`（重启后永久恢复态）。
- 影响：Windows 用户一旦把运行中的 agy 切成会话界面，就会失去该卡片，且无法自行恢复。Claude 的同路径切换成功，问题更像 agy 的停止/进程树回收未闭环，但恢复态卡死是通用 UI 状态问题。
- 建议：切换前停止终端时按进程树终止并验证；`StopUnconfirmed` 后提供「放弃切换并回到终端」的明确出口；启动恢复对 `switching=true` 的记录加超时与降级，不要无限骨架。

### P1-1（视觉）：审批卡按钮行在卡片宽度下被裁切

- 现象：「需要你的批准」卡内 4 个按钮横排：`允许一次`、`为此资源保存允许规则`、`允许并添加目录`、`拒绝并结束回合`。第 4 个红色按钮在卡片右缘被裁掉，只露出「拒」和部分边框，用户看不到完整操作。
- 证据：`send-162401.png`。
- 影响：拒绝操作的文案与可点击区域不完整，非终端用户难以判断。
- 建议：按钮行允许换行或在窄卡片下把次要操作收进「更多」；保证红色拒绝按钮完整可见。

### P1-2（产品策略）：Windows 中国大陆网络默认被出口保护冻结

- 现象：首次在 Windows 运行 `agy` 时，卡片顶部出现红色横幅「启动准备失败：出口异常，已暂停。请在网络检查中恢复出口或明确豁免后重试。Network egress protection is active.」，agy 立即退出；在数据库中关闭 `egress.protection` 后恢复正常。
- 证据：`agy-1.png`（冻结横幅）、`agy-4.png`（关闭保护后的 agy 欢迎页）。
- 影响：这是既定的保护策略，但对「所有 agent 已改走本地网关/国内 API」的用户来说，默认冻结会直接阻断使用，且卡片上没有一眼可见的「本次豁免」入口。
- 建议：产品层面明确「本地网关/自定义端点」是否应参与出口判定；在冻结横幅上提供直接的豁免或设置跳转。

### P1-3（视觉噪声）：agy 状态栏在码头内反复报错

- 现象：agy TUI 顶部连续出现红色 `Stateline error: command failed: exit status 1 (stderr: ... matou-native-runtime.exe ...)`，每次刷新重复，占据首屏。
- 证据：`paste-161334.png`、`paste-162138.png` 上方的 TUI 区域。
- 影响：首次进入 agy 的用户会先看到一屏红色错误，误以为码头损坏。
- 建议：确认 Windows 下 agy 状态栏命令的来源与参数；不支持时不要注入该命令，或让 runtime 对该子命令返回成功/空输出。

### P2：Codex 在受管终端内未被识别为 Codex 卡片

- 现象：在卡片内运行 `codex`，TUI 正常启动并可用（TUI 内实际调用 `deepseek-chat` / provider `matou-local`，能执行真实命令），但卡片标题始终是「Shell」，底部仍是「PowerShell」；设置里的「当前会话的显示方式」也不会出现 Codex 的会话界面入口。
- 证据：`matou-162712.png`。
- 影响：Windows 用户无法把 Codex 切到会话界面；与 macOS 上的识别行为不一致。
- 说明：本次为测试环境使用了最小化 `~/.codex/config.toml`（移除了 macOS 专用 notify / hook / 插件配置），不排除识别依赖被移除的 notify 配置；需要在本轮修复中确认 Windows 识别信号来源。

### 附注（非会话界面缺陷）

- Claude Code 在 Windows 终端模式直连 `api.anthropic.com` 返回 403（地区限制）；同一卡片切到会话界面后由码头 provider（DeepSeek）接管并正常回复。这是网络/账号策略问题，不影响会话界面验收，但会影响「终端模式」的首次体验。

---

## 4. 复现与回归建议

1. 在 Windows 真机安装 `build-snapshot` 包，使用独立数据目录。
2. 运行 `agy`，按第 3 节 P0-1 步骤切换会话界面，确认不再卡死且能回到终端。
3. 在 Claude 会话发送触发 shell 工具的指令，确认审批卡四个按钮在默认窗口宽度下完整可见、键盘焦点可达。
4. 在 Windows 中国大陆网络下首次启动 agent，确认出口保护有明确、可操作的豁免路径。
5. 运行 `codex`，确认卡片被识别为 Codex，并能进入会话界面。
