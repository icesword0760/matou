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

---

## 5. 修复轮复核（2026-12-09 17:40–17:55，Windows 真机）

修复分支：`build/win-fix-verify`，检查点提交 `76ff75f9`（已快进合入 `feat/ui-session-01`）。  
构建：在测试机 `D:\MatouBuild\repo` 拉取该分支，`cargo build --release -p matou-native-desktop -p matou-native-runtime --locked` 成功（`Finished release profile in 5m50s`）。  
部署：原 `码头.exe` / `matou-native-runtime.exe` 备份到 `D:\MatouTest\backup\bin-20261209-174815`，替换为本次构建产物后启动。

### 5.1 P0-1 agy 切换与恢复：已修复

- 运行 `agy` 后按原路径「设置 → 会话卡片 → 会话界面 → 停止并切换」：
  - 不再出现「终端操作未完成」；agy 进程树被终止，切换直接成功。
  - 进入 Antigravity 会话空态（「还没有消息 / 发送第一条消息开始会话」）。
  - 发送 `reply ok only`，助手返回 `ok`，输入框恢复。
- 证据：`click-175028.png`（切换成功后的会话空态）、`send-175057.png`（用户气泡 + 助手 `ok`）。
- 启动恢复：对一张 shell 卡片写入 `switching=true` 的持久化记录并重启 App：
  - 重启后该卡片直接回到可输入的 PowerShell 终端，顶部显示「停止尚未确认，可重试清理，或先看历史」。
  - 记录文件被改写为 `{"conversation_mode":"terminal","switch_failure":"StopUnconfirmed"}`。
  - 不再出现永久「正在恢复会话…」。
  - 证据：`click-175324.png`。

### 5.2 P1-1 审批按钮：已修复

- 在真实 Claude 会话触发 shell 工具审批，4 个按钮全部落在卡片内：
  - 第一行：允许一次 / 为此资源保存允许规则 / 允许并添加目录
  - 第二行：拒绝 / 取消
- 无裁切，键盘焦点样式仍正常。
- 证据：`send-175129.png`。

### 5.3 P1-2 自定义端点出口豁免（临时方案）：已生效

- 在数据库中把 `egress.protection` 设回 `true`，重启 App，再启动新的 agy 卡片（`GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:8317`）。
- 结果：agy 正常启动，没有出现「启动准备失败：出口异常，已暂停」横幅；官方 Google host 的保护逻辑未改动（由单测覆盖）。
- 证据：`paste-175226.png`。
- 说明：这是临时方案，正式端点策略后续再做；测试结束后已把测试机保护值恢复为关闭，避免影响后续验收。

### 5.4 测试

| 检查 | 结果 |
| --- | --- |
| `cargo test -p matou-native-core --lib pty` | 8 passed |
| `cargo test -p matou-native-runtime --test conversation_switch_contract` | 15 passed |
| `cargo test -p matou-native-runtime --lib egress_probe::tests` | 12 passed |
| `cargo test -p matou-native-runtime --lib interrupted_switch_recovery_tests` | 3 passed |
| `cargo test -p matou-native-desktop --lib conversation_cards::tests` | 7 passed（含 320px 窄卡片换行几何断言） |
| `pnpm check:identifiers` | exit 0 |
| Windows release 构建 | exit 0，5m50s |

### 5.5 仍未闭环

- agy 状态栏每次刷新仍刷红色 `Stateline error ... matou-native-runtime.exe`，本轮未修。
- agy 启动仍提示 `gemini-3.1-pro-low` 模型名不可用并回退到同名模型，属于测试机 agy 设置问题，不影响本轮结论。
- Codex 在受管终端内仍未被识别为 Codex 卡片（本轮未复测/未修）。
- Conversation 模式残留切换记录的恢复路径只验证了 owner 层事件（Mode + StopUnconfirmed + Draft），未在 Windows 真机构造该场景复测 UI 骨架是否完全消失。

---

## 6. 第二轮收敛前的问题定位（2026-12-09 18:30–18:55，Windows 真机）

本节只记录定位结果与证据，修复结果在 Codex 交回并真机复测后再补。

### 6.1 启动恢复后的终端卡片不可用（P0，上一轮修复带出）

- 复现：给一张终端卡片写 `switching=true` 后重启 App（与 5.1 相同），卡片回到终端并显示「停止尚未确认，可重试清理，或先看历史」。
- 实际：往终端粘贴（`paste-183307.png`）或键入都没有任何反应；点「重试清理」横幅不变（`matou-183404.png`）。同一时间新建的卡片输入正常，说明不是自动化问题。
- 原因：恢复把记录改成 `switch_failure=StopUnconfirmed`；`Inspect` 因此把卡片加入 `switch_blocked`，`suppress_terminal_write` 拦截全部输入；`retry_switch_cleanup` 在内存里没有进行中的切换时只处理 `RecoveryFailed` 与 `switching=true`，对恢复后的记录什么都不做。
- 影响：被中断的切换恢复后，卡片看起来可用但永远打不了字。

### 6.2 agy statusLine 在 Windows 上不能带引号或空格（P1，原因已确认）

- agy 1.5.27 的 statusLine 执行器（`statusline_runner.go:272`）实测结果：

| 命令 | 结果 |
| --- | --- |
| `"D:\...\matou-native-runtime.exe" --hook agy statusline` | 失败，token 带引号 |
| `cmd /c ""D:\...\matou-native-runtime.exe" --hook agy statusline"` | 失败 |
| `cmd /c call "D:\...\matou-native-runtime.exe" --hook agy statusline` | 失败 |
| `D:\MatouTest\space dir\matou-native-runtime.exe --hook agy statusline` | 失败，按空格截断 |
| `D:\...\matou-native-runtime.exe --hook agy statusline` | 成功 |
| `cmd /c D:\...\matou-native-runtime.exe --hook agy statusline` | 成功 |

- 结论：命令里不能出现双引号，程序路径不能含空格。默认安装目录 `{localappdata}\Programs\Matou` 通常无空格；带空格的用户名属于兜底场景。
- 证据：`paste-174901.png`；agy 日志 `C:\Users\67521\.gemini\antigravity-cli\log\cli-20261209_175249.log`。

### 6.3 Codex 托管启动失败且无提示（P1，根因待定位）

- 识别正常：输入 `codex` 后 `sessions.kind` 变为 `codex`、标题为 Codex。
- 失败现象：`session_runs` 出现 `profile=codex` 的运行，约 200ms 后 `exit_code=1`；该运行的 journal（`data/journal/<card>/segment-000001.mtj`）只有窗口标题序列和退出，没有任何错误文本；随后卡片回滚为 Shell（`matou-184307.png`）。
- 已排除：识别逻辑；`codex_launch::prepare` 的参数（`--ask-for-approval on-request --sandbox workspace-write` 在卡片里手工运行可正常进入 TUI）；`--agent-batch` 包装本身（手工执行同一个包装命令可正常进入 TUI，Claude 走同一包装也正常）。
- 未定位：失败发生在批处理被执行之前（把 `codex.cmd` 换成写日志的版本，托管启动时它没有被调用）；错误信息没有进入卡片输出。
- 待办：Windows 上无界面复现并落盘 argv / 环境 / stderr / 退出码；同时托管启动失败必须把原因显示给用户，不能静默回滚。

---

## 7. 第二轮收敛结果（2026-12-09 21:00–23:00，Windows 真机）

本节覆盖第 6 节三个问题的修复与复测。测试机安装的是包含全部修复的开发构建（旧二进制备份 `D:\MatouTest\backup\bin-20261209-225037`）。

### 7.1 恢复后的终端卡片：已修复

- 修复前：`matou-210150.png`（粘贴无反应，横幅常驻）。
- 修复后：`matou-213151.png`（横幅消失，`echo recovered-ok` 正常输出 `recovered-ok`）。
- 根因有两层：运行时把恢复后的卡片放进 `switch_blocked`（已改为恢复时清掉标记、旧标记在 Inspect 时清掉）；桌面 `conversation_wiring::blocks_input` 对 `Failed(StopUnconfirmed)` 关闭终端输入（运行时不再发布该状态后自然解除）。

### 7.2 agy 状态栏：已修复

- 修复后：`matou-213234.png`，TUI 不再出现红色 `Stateline error`；卡片底栏显示 agy 状态数据（`3.1 Pro ○ 1% ▲ 25%`），说明无引号的 statusLine 命令真正执行成功。
- Windows 规则：statusLine 命令不能含双引号、程序路径不能含空格；路径不安全时不注册 statusLine，只记运行时日志。

### 7.3 Codex 托管启动：已修复（根因 = 命令行超限）

- 根因（临时诊断日志实测）：托管启动追加 `-c developer_instructions=<JSON>` 7,960 字符、`-c hooks={…}` 17,730 字符，合计约 2.6 万字符；Windows 上 Codex 是 `.cmd` 批处理，经 `cmd.exe /c` 启动，上限 8,191 字符，直接报「命令行太长」。
- 修复：Windows 上 hooks 的 PowerShell 脚本写入 `<token>.callback.ps1` 并只引用路径；批处理路径下 `developer_instructions` 写入 `<token>.codex-instructions.md` 并只传一句读取提示；启动前按 UTF-16 单元做预算检查（批处理 7,500、原生 30,000），超限直接报「Codex 启动参数过长」。
- 修复后：`matou-225119.png`（卡片识别为 Codex、TUI 正常、模型按提示读取了说明文件、底栏显示 `deepseek-chat 7%`）。
- 会话界面：`matou-225234.png`（切换成功，会话空态）、`matou-225315.png`（用户气泡 + `reasoning` 工具卡 + 助手 `ok`）。

### 7.4 测试（macOS）

| 检查 | 结果 |
| --- | --- |
| `cargo test -p matou-native-runtime --lib interrupted_switch_recovery_tests` | 4 passed |
| `cargo test -p matou-native-runtime --lib native_hooks` | 1 passed |
| `cargo test -p matou-native-runtime --lib provider_hook` | 24 passed |
| `cargo test -p matou-native-runtime --lib codex_launch` | 3 passed |
| `cargo test -p matou-native-runtime --lib viewport_tests` | 4 passed |
| `cargo test -p matou-native-runtime --test native_hooks_contract` | 3 passed |
| `cargo test -p matou-native-runtime --test conversation_switch_contract` | 15 passed |
| Windows release 构建（含全部修复） | exit 0 |

### 7.5 仍未闭环

- **DSH 在 Windows 的完整会话验证未完成**：`dsh --version` 正常（0.2.2-rc.5）；在卡片里提交 `dsh dsh-tui` 时，终端只执行了 `dsh-tui` 并报 PowerShell「无法将"dsh-tui"项识别为 cmdlet」，数据库里没有出现 `profile=dsh` 的运行；随后该卡片的粘贴/键入自动化不再生效，需要下一轮用更可靠的方式复现并判断是提升失败还是自动化问题。
- Conversation 模式残留切换记录的 UI 复验仍未在 Windows 真机做。
- agy 启动仍提示 `gemini-3.1-pro-low` 模型名不可用并回退（测试机 agy 设置问题）。
- Windows 上 Codex 会话读取说明文件依赖模型遵循提示；若模型不读，说明里的 `mt` / `mt-foreman` 约定会失效（当前实测读取成功）。

---

## 8. DSH 在 Windows 的验证（2026-12-09 23:20–23:50）

### 8.1 提升失败：测试机 DSH 版本与配置不匹配（环境问题）

- 现象：卡片里提交 `dsh dsh-tui`，顶部失败提示「启动准备失败：DSH profile has no top-level dsh-tui entry」（`cmd-232833.png`）；数据库没有 `profile=dsh` 的运行。
- 根因：测试机装的是 DSH `0.2.2-rc.5`，而拷过去的 `dsh-tui` 配置依赖 `@deepseek-harness-tui/dsh-tui@0.19.0`，该插件只兼容 `0.2.2-rc.1`；DSH 拒绝加载并要求「精确版本豁免」，于是配置里没有 `dsh-tui` 条目。
- 处理：在 Mac 上装 Windows 目标的 DSH `0.2.2-rc.1`，放到 `D:\MatouTest\agents\dsh-rc1`，`dsh.cmd` 指向它（原 rc.5 shim 备份为 `dsh.cmd.rc5`）。换版本后 `dsh dsh-tui --dump-config` 出现顶层 `- id: dsh-tui` 条目。
- 复测：卡片识别为 DSH、TUI 正常启动（`cmd-234625.png`），设置里出现 DSH 会话界面入口并切换成功（`matou-234800.png`），发 `reply ok only` 后助手返回 `ok`（`comp2-234834.png`）。

### 8.2 会话无回复：DSH 缺 `DEEPSEEK_API_KEY`（环境问题）

- 第一次会话只显示用户气泡、没有回复也没有错误（`comp2-233756.png`）。
- 直接对 `dsh --profile sdk` 做 JSON-RPC 冒烟：`initialize` 正常，`turn/end` 返回
  `{"reason":{"kind":"error","error":{"message":"llm-deepseek: no API key for provider route \"deepseek-official\"…","code":"MISSING_CREDENTIAL"}}}`。
- 处理：把 DeepSeek API Key 加入 `D:\MatouTest\MatouUILaunch.ps1` 的启动环境并重启 App；同样的消息正常返回 `ok`。
- 结论：DSH SDK 需要启动环境里的 `DEEPSEEK_API_KEY`（或 credentials 服务里保存的 key）。这是测试环境要求，不是产品缺陷。

### 8.3 产品缺口：DSH 回合错误没有显示（修复中）

- 现象：`turn/end` 带 `MISSING_CREDENTIAL` 时，会话界面没有任何错误反馈。
- 原因：`apps/native/runtime/src/conversation/dsh/adapter.rs` 的 `turn/end` 分支只映射 `TurnEndReason`，丢弃 `reason.error`，也没有发 `ConversationEvent::Error`；Claude / Codex / Antigravity 适配器都会发。
- 处理：已派任务在 `turn/end` 失败时补发 `Error { code, message, retryable }` 并加契约测试；完成后需要重新编译并在 Windows 上复现「缺 Key → 界面显示错误」。
- 2026-12-10 发现 01:02 安装包漏了时间线错误行（桌面二进制不含「错误：」字符串），已在 12:11 重新构建并复测，见第 9 节。

### 8.4 测试机 DSH 环境现状

- `D:\MatouTest\agents\bin\dsh.cmd` → `D:\MatouTest\agents\dsh-rc1\node_modules\@deepseek-ai\dsh\lib\bin.js`（0.2.2-rc.1，与 Mac 一致）。
- 原 rc.5 shim 备份：`D:\MatouTest\agents\bin\dsh.cmd.rc5`。
- `D:\MatouTest\MatouUILaunch.ps1` 平时包含 `DEEPSEEK_API_KEY`（密钥不写入任何报告或截图）。2026-12-10 无 Key 错误显示复测期间该行被注释，备份在 `D:\MatouTest\MatouUILaunch.ps1.bak-key`；复测结束后已恢复该行并重启 App 复核正常回复。

---

## 9. DSH 错误显示复测与恢复问题（2026-12-10）

### 9.1 复测缺 Key 时能看到错误（通过）

- 12:11 用工作树全量补丁（`git diff 76ff75f9 -- apps/native`）在 `D:\MatouBuild\repo` 重新构建 `matou-native-desktop` + `matou-native-runtime` 并替换安装目录；01:02 的旧包只包含 DSH 适配器的错误事件，不含时间线错误行（`码头.exe` 内没有「错误：」字符串，直接导致界面上看不到任何反馈）。
- 真机路径：新建卡片执行 `dsh dsh-tui`（提升为 DSH，`sendat-121507.png`）→ 在设置「会话卡片」把该卡片切到会话界面（`matou-121715.png`，空会话就绪）→ 发送「只回复 ok」。
- 结果：时间线出现用户气泡，随后出现「助手 / 错误：llm-deepseek: no API key for provider route "deepseek-official"; store DEEPSEEK_API_KEY through the credentials service (the web Models page writes it), or export DEEPSEEK_API_KEY in the launching environment」（`sendat-121752.png`）。缺 Key 的回合失败现在对用户可见。
- 直接对 `dsh --profile sdk` 冒烟：`initialize` 约 2.7 秒返回，`session/prompt` 后约 2.8 秒收到 `turn/end`（`MISSING_CREDENTIAL`），SDK 侧不会长时间挂起；`session/resume` 对存在的会话约 30 毫秒返回，对不存在的会话立即报错。
- 恢复 Key 后再冒烟：`session/prompt` 约 0.4 秒收到 `assistant/message`（文本 `ok`）并 `turn/end`（`completed`），说明测试机 Key 已恢复且可用。
- 恢复 Key 后在 App 里实测：同一张 DSH 会话卡片（恢复后的新会话）发送「只回复 ok」，时间线返回助手「ok」（`sendat-122202.png`）。

### 9.2 重启后 DSH 会话卡片可能停在「正在准备会话」（未解决）

- 现象：App 重启（包括 Windows Update 强制重启后）时，处于会话界面的 DSH 卡片显示「正在准备会话 / 会话已停止，草稿仍可编辑」，发送按钮不可用；同一张卡片在不同重启里表现不一致，SDK 进程有时已经启动、有时没有（`matou-115557.png`、`matou-121349.png`）。
- 当前可恢复操作：结束对应的 `dsh --profile sdk` 进程后，卡片变为「会话恢复失败 / 恢复会话」，点「恢复会话」会用新会话重新启动（`matou-120007.png`、`raw-115700.png`），之后发送恢复正常。
- 初步排查：直接 SDK 的 `initialize`/`session/resume` 都很快返回，问题不在 SDK 侧；更可能是启动阶段的 Ready 状态没有到达已经挂载的会话视图（或某些重启里 worker 根本没启动）。12:18 恢复 Key 后重启时，卡片同样卡住，但对应的 `dsh --profile sdk` 进程确实在运行（`matou-121850.png`），支持「状态没有到达界面」的判断。需要单独定位，暂记为待验收项。
- 恢复后的界面表现：结束 SDK 进程后出现「会话恢复失败」，点「恢复会话」用新会话恢复，输入框立即可用，但顶部仍保留「会话连接已断开」提示（`matou-122117.png`），属于同一处状态清理问题。

### 9.3 环境

- 12:11 构建前的旧二进制备份在 `D:\MatouTest\backup\bin-20261210-120732`。
- 测试机 App 已用恢复 Key 的启动脚本重启，供后续复测。

---

## 10. 2026-12-10 真机回归：DSH 会话界面 → 终端切换失败（新问题）

- 场景：DSH 卡片在会话界面已正常回复「ok」，在设置「会话卡片」把它切回「终端」。
- 现象：卡片先显示「正在停止当前会话并切换…」，随后落入「会话恢复失败 / 终端未就绪或会话身份未确认。原会话和草稿仍可查看，可以重试切回终端。」，提供「恢复会话」「重试切回终端」两个入口（`matou-131837.png`）；点「重试切回终端」后仍是同一失败态（`matou-131925.png`）。
- 影响：DSH 用户从会话界面切回终端会失败；原对话仍可查看，界面提供了恢复入口。终端 ↔ 会话界面的另一个方向（终端 → 会话界面）此前在真机通过。
- 恢复入口：点「重试切回终端」和「恢复会话」都会回到同一失败态（`matou-131925.png`、`matou-132046.png`），卡片停留在「会话恢复失败 / 正在恢复会话…」，无法回到可用会话。
- 持久化：重启 App 后卡片仍是同一失败态（`matou-132131.png`）。测试机 `data/conversation-modes/<card>.json` 记录为 `conversation_mode="conversation"` + `switch_failure=RecoveryFailed{"old_engine":"The terminal still owns the card","new_engine":"The provider did not confirm the saved session identity"}`，说明切换在「终端仍持有卡片」和「provider 未确认会话身份」之间失败，模式尚未翻转。
- 疑似原因：终端 relaunch 使用会话界面的 SDK 会话 id 恢复终端 DSH，TUI 未能在超时内确认会话身份；需要单独定位（与 9.2 的恢复问题可能同源，均涉及终端/会话两侧的身份衔接）。
- 状态：待修复，已列入待验收项。

---

## 11. 2026-12-10 修复与真机验证：会话状态回放（`50013fa9`）

### 11.1 改动

- 桌面 `mount_conversation` 完成后强制发一次幂等 Inspect（`conversation_wiring.rs`），并允许已挂载视图接收 graph 节点短暂缺失期间的更新（`workspace.rs`）。
- 运行时 Inspect 先非阻塞 drain 该卡片 worker 事件，再返回 Mode + Draft + 当前 State（`owner.rs`）；连续 Inspect 返回同一状态且不重复启动 worker。
- worker 启动失败（CardAlreadyOwned / 启动准备失败 / worker gone）落成可重试的 RecoveryFailed，Retry 时重建卡片；普通 Inspect 不再永远返回 Starting。
- Retry 清理旧断线提示，旧 Error 不覆盖新 Ready（`conversation_states.rs` / `conversation_view.rs`）；切换期间 worker 状态继续传播，保持原有 rollback 语义（`63d549f9`）。
- 测试：桌面 546 通过 0 失败；runtime 切换契约 15/15、端到端 3/3；两个 `mt_discovery_contract` 失败为基线环境问题（缺测试运行时路径）。

### 11.2 Windows 真机验证（17:24–17:31）

- 安装新构建（备份 `D:\MatouTest\backup\bin-20261210-172144`）。新建 DSH 卡片 → 切到会话界面 → 空会话就绪（`matou-172803.png`）。
- 退出并重启 App：卡片不再无限停在「正在准备会话」，而是显示「会话恢复失败 / 会话暂时无法恢复。草稿和已收到的对话仍可查看」+「重试恢复」（`matou-172845.png`），用户有明确出路。
- 点「重试恢复」：卡片进入「正在准备会话」，随后再次回到「会话恢复失败」（`raw-172943.png`、`matou-173100.png`）；对应的 `dsh --profile sdk` 进程始终没有出现。
- 结论：无限卡死已修复并可重试；但该卡片的自动恢复和重试启动仍然失败（启动层，SDK 未拉起）。该卡片没有发过消息，SDK 会话未落盘，resume 必然失败；重试走全新 Start 也没拉起进程，需要单独定位。已列入待验收项。

## 12. 2026-12-10 根因与修复（`121cdb89`、`efc7a544`、`4e39c117`）

### 12.1 根因

- **未落盘会话被反复 resume**：DSH SDK 会话只有发过消息才在 `<session_root>/<projectKey(cwd)>/<id>/session.v4.jsonl(.zstd)` 落盘。第 11 节的卡片从未发过消息，保存身份被反复 `session/resume`；SDK 0.01s 返回 `session not found`，重试只会再 resume 同一个死身份。现在对 DSH 先做 transcript 存在性检查，明确缺失时直接开新会话（用户无感），已落盘会话保持 resume。
- **DSH resume 代际 +1**：`DshAdapter::resume` 在全新适配器上把 generation 多加 1，`SessionController` 按代际丢弃 Ready，已落盘会话恢复时一直停在 Starting。首次 resume 改为使用控制器下发的 generation（与 Claude 适配器一致）。
- **会话记录身份过期**：卡片 c76c 的 mode 记录仍是旧身份 `matou-cbd7…`，最新 provider binding 是 `matou-fccc…`（此前一次终端交接失败把它标成 failed）。卡片构建时 `validate_input` 报「卡片身份与 provider 会话身份不一致」（`session_id_mismatch`），worker 根本没有启动——所以 SDK 能直接 resume、界面却一直失败。现在 DSH 卡片用最新 binding 身份（不论 restore_state）做 transcript 检查和 resume；成功后 binding 自动回到 available/none。
- **切换身份来源不一致**：终端 relaunch 用 provider binding 的身份，而 `AwaitTerminalIdentity` 用 mode 记录的旧 identity 确认；App 重启后会话视图未挂载时记录不会更新，导致 30s 超时。现在切换启动前用 binding 身份覆盖确认期望值，launch/确认/回滚三者一致。
- **回滚前没停终端**：身份确认失败后直接回滚，刚拉起的 TUI 仍持有卡片，`conversation_card` 拒建，最终落成跨重启保留的 `RecoveryFailed{"old_engine":"The terminal still owns the card"}`。现在先 `stop_for_catalog_load` 确认终端停止，再回滚到会话；回滚成功只弹一条 toast。
- **界面残留**：启动时所有卡片被标记 Restoring，会话卡片没有终端恢复事件来清除，导致可用会话仍显示「正在恢复会话…」；回滚时的 `CONVERSATION_SWITCH_ROLLED_BACK` 错误被投给会话视图，把可用会话打成「会话连接已断开」。现在会话达到 Ready / RecoveryFailed / StopUnconfirmed / Stopped 时清除恢复标记，回滚错误只作为 toast。

### 12.2 Windows 真机复测（2026-12-10 21:25–21:31，构建 `4e39c117`）

- 安装新构建（旧二进制备份在 `D:\MatouTest\backup\`；测试机另设 `MATOU_DEBUG_RUNTIME_LOG=1` 以捕获运行时 stderr）。
- 恢复：选中卡片 c76c（记录旧身份 cbd7、binding fccc 曾 failed）→ 卡片恢复为可用会话，无「会话恢复失败」、无「正在恢复会话…」徽标；binding 自动回到 available/none（`matou-212716.png`）。发送「只回复 ok」返回「ok」（`sendat-213041.png`）。
- 重启：再次退出并重启，选中同一卡片仍恢复为可用会话（`matou-213005.png`）。
- 切换：设置 → 会话卡片 → 终端：切换成功，DSH TUI 以同一会话 fccc 启动并显示此前内容（`matou-212834.png`）；再切回会话界面成功（`matou-212906.png`）。
- 未持久化会话：卡片 f06a 重启后直接开新会话（新身份 `matou-8c15…`），旧身份标记 expired，发送消息正常（第 11 节场景闭环）。

### 12.3 历史回放（`1f70d80c`、`90a7e242`、`8406a87b`）

- DSH 卡片恢复或从终端切回会话后，主时间线先显示最近一页只读历史（由旧到新），底部接实时消息；可直接继续发送，顶部可「加载更早消息」。独立「会话历史」复用同一分页来源。
- 历史读取按恢复开始时的冻结快照分页（最多 100 行 / 128 KiB），游标带 provider 与快照标识；审批在历史中只读或省略，工具结果只显示有证据的摘要。
- 回放与实时视图共用同一正文提取口径，`reasoning`、图片说明等非正文块不显示（`8406a87b`）。
- Windows 真机（构建 `8406a87b`）：选中 c76c 卡片后主时间线显示此前「只回复 ok / dsh dsh-tui --dump-config / ok」等记录，无推理长文（`matou-222110.png`）；「会话历史」面板同样干净（`raw-222126.png`）；再发一条「只回复 ok」正确追加到底部、无重复（`sendat-221208.png`）；切到终端再切回会话，历史重新回放（`matou-221321.png`）。
- 尚未在真机验证超过一页的长历史分页与上翻位置稳定性（测试机会话较短，离线测试覆盖）；切回终端时顶部仍会出现「部分历史没能写回终端」的既有回填提示。

### 12.4 仍未闭环

- 第 10 节记录的「TUI 启动约 6 秒后退出」在 `4e39c117` 复测中未再出现（切换成功）；若再现，可用新增的 `[switch]` stderr 打点（身份期望值、终端进程状态、失败阶段）定位。
- Claude 主时间线仍只显示本次连接收到的事件（独立历史面板保持原行为）；Codex 与 Antigravity 尚未接入统一历史来源，已在回放方案文档标注。
- macOS 前台视觉复核、合并 main 与发版评估仍未开始。
