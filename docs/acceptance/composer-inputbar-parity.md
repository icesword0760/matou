# 输入区底栏与离线夹具

2026-12-13，5220f291 加集成树在途改动，macOS arm64。证据目录为本树 `.superpowers/sdd/composer-fourcards-1213/inputbar-parity/`。本轮没有操作 Windows、安装应用、使用真实账号或请求模型。

## AC01　启动与目录

发起方报告 Windows x64 切换后显示「会话恢复失败」。改前 owner.rs 在 PATH 每一项后拼接无扩展名的 node，再检查文件是否存在。这个检查不会自动补 PATHEXT。按开工答复 #1，Windows 直接匹配 node.exe，其余平台匹配 node，仍要求绝对路径和普通文件，不尝试 .cmd 或 .bat。仅离线调试夹具使用。改前截图、改后原生启动和 x64 链接由发起方补验。

另一个阻断点在桌面。工作区按卡片类型查提供方，shell 没有对应档案。输入区只接收与当前提供方匹配的目录。旧单卡测试预先传入了 Codex，掩盖了这个差异。现在只在 debug + conversation-fake、夹具、禁外发、输入区、离线 CLI 四项都开启且主模型场景为 codex 时，为缺档案的测试卡匹配 Codex。没有改变正式目录的归属检查。

## AC02　显示与收缩

左侧 28 点加号和权限，右侧模型与 34 点圆形动作键。模型和权限使用实际值并提供悬停提示，先缩短模型，低于 400 点将权限收成图标。保留运行中同时停止和补充输入的能力。占位按目录可用性区分普通消息、指令、引用和完整提示。用量只显示非零输入与输出合计，不推算参考图中的速度、缓存率、占比。设计依据为 12 月 12 日输入区设计稿第 43–51 行及参考 InputBar。

GPUI 测试窗口使用四张合成卡，每张高 480 点。下表按卡内 x 起点和宽度列出，单位为逻辑点。每档检查深浅主题、中英文、菜单点选、滚动和原消息位置。

|卡宽|加号|权限|模型|发送|
|---:|---:|---:|---:|---:|
|300|24.5 / 28|64.5 / 23|149.5 / 84|241.5 / 34|
|360|24.5 / 28|64.5 / 23|149.5 / 144|301.5 / 34|
|520|24.5 / 28|64.5 / 136|253.5 / 200|461.5 / 34|
|952|94.5 / 28|134.5 / 136|595.5 / 220|823.5 / 34|

真实 settings 目录只返回模型和推理档位，events.rs 安装目录时没有填入权限值和权限操作。表中权限由 ux_tests.rs 合成，真实目录按无可用权限隐藏。GPUI 测试窗口的 draw 不输出像素。未验收实拍、图标观感、键盘聚焦时完整值和 Windows 字体。

## AC03　调试入口

已配置提供方且尚无目录时保留原「命令」按钮。可浏览目录就绪后只保留正式入口。无提供方、无夹具档案的普通 shell 原先没有调试命令，本轮不为它编造命令。GPUI 会保留前一帧选择器坐标，跨帧去重检查直接验证渲染函数不再生成调试按钮，另用初始就绪窗口检查选择器。

## AC04　复跑

从仓库根目录执行。每次新建私有空 HOME 和 TMPDIR，清空继承环境，禁网，单卡只额外允许本机 Unix socket。编译使用 cargo --offline --locked -j2。

```sh
logs="$HOME/.claude/agent-foreman/runs/mt-cmp-inputbar-parity-1213/logs"
bash "$logs/build.sh"
bash "$logs/ipc.sh" composer_menu_to_private_runtime --ignored
bash "$logs/test.sh"
bash "$logs/test.sh" 'conversation_view::composer::tests::ux_tests::' --include-ignored
```

### macOS 单卡恢复

- `logs/ipc.log` 记录空闲切换超时。禁网沙箱下空闲 PTY 检查依赖 /bin/ps，已有相同环境失败记录。改测活动终端得到 WaitingForIdentity，见 `logs/shell.log`。这两条实时切换路径未通过。
- `ipc.sh` 额外设置 MATOU_TEST_INPUTBAR_RESTORE=1。单卡测试先创建隔离 shell，关闭测试运行时，仅预置本卡 conversation_mode 和 fixture_kind，再重启并核对原卡 ID。没有预置模型、权限、消息、用量或身份。旧的直接切换测试路径仍可不带此开关运行。
- 复现对照使用同一 macOS 构建。私有 PATH 不含 Node 目录时返回 CONVERSATION_RESTORE_FAILED，见 `logs/restore.log`。将本机 Node 所在目录放回私有 PATH 后测试 1/1 通过，见 `logs/settings.log` 和证据目录的 mac-settings.txt。这个对照只说明解释器缺失会导致同样报错。
- 测试以空提供方挂载，520 × 920 上加号 x=24.5、模型 x=286.5、发送 x=461.5。点击加号、模型、切换模型和推理强度均通过。占位实际为「发消息，/ 调用指令」，权限为 None，夹具没有开放 @ 引用。当前视图拿到的是可选提供方，无法直接读取 currentMode，真实 shell 类型由运行时检查，测试未覆盖未知卡片类型。
- 调试按钮与加号互斥，目录加载或失败时也保持加号位置，以便用户重试。旧的 480 高测试依赖底栏意外占高才进入整页菜单，现保留 480、952 高并增加 220 高，分别验证浮层和整页。

### 回归结果

- `ux.log` 17/17 通过。四卡持续输出、每卡 1000 技能下，220、480、952 高度中最慢一组的 P95 为打开技能列表 57.88 毫秒，低于已有 100 毫秒门槛。四档宽度共 16 组坐标见 mac-ux.txt。
- `final.log` 桌面库 703 通过、6 失败、8 忽略。普通 shell 无档案、带档案的命令入口去重、零值隐藏及非零用量、输入区和四家提供方的审批、问答、工具、停止与恢复场景通过。忽略项中的 UX 负载和单卡 settings 已另跑，未将忽略项计入全库通过数。
- 失败名单与 [提问卡第二轮记录](composer-question-parity.md) 相同。放行本地 Unix socket 后，instance_open 单独复测通过。另四项 runtime_bridge 仍报 Operation not permitted，涉及关机、启动退避、旧输入和只读导出。复跑命令为 `bash "$logs/local.sh" forwards_open_and_update_quit active_shutdown_returns actual_pre_ready_failures queued_old_input_paused queued_read_only_export`。详见 local.log。
- 工作区首条审批上方仍找不到 conversation-timeline-row-3。审批顶部 y=443、上方可用高度 347，与前次记录相同。此项仍失败，未改审批、工具行、滚轮或断言。详见 mac-regression.txt。
- 完整输出保存在上述 logs 目录。Windows x64 测试链接、原生启动、实拍及视觉判断按发起方 #1 待补。本轮无提交、安装或发布。

## 第二轮 AC01　Windows 夹具启动环境

发起方实测原生 x64 已找到 node.exe，随后出现 provider=Codex kind=process_exited。手动运行完整环境退出 0，清除系统路径、临时目录与 PATH 后退出 134。上轮 macOS 测试没有覆盖这个差异。

本轮只修改 owner.rs 离线夹具启动处。仅 debug、conversation-fake、MATOU_CONVERSATION_FIXTURES=1、MATOU_TEST_COMPOSER_CLI=1 且为 shell 夹具时可进入。Codex、Claude、DSH 仍先清空环境，在原有夹具专用值之外仅 Windows 复制父进程已有的 SystemRoot、TEMP、TMP、USERPROFILE。启动器用绝对路径直接执行 Node，不转交 PATH、ComSpec、NODE_OPTIONS、账号或密钥。Claude 原有合成凭据保持不变。父进程缺少的变量不会自行补造。ACP 5.6.1 的 AcpAgent::spawn_process 没有调用 env_clear，未更改其原有继承行为，本轮白名单结论不适用于 ACP。

从仓库根执行 `bash "$logs/r2-probe.sh"`，提取原函数，在 macOS 原生条件和额外设置 cfg(windows) 的模拟条件下各跑一次。见 r2-probe.log。原生只保留测试场景，模拟分支额外保留以上四项，PATH、NODE_OPTIONS、OPENAI_API_KEY、ANTHROPIC_API_KEY、CODEX_HOME 五个合成哨兵均未传入。这项检查只验证环境构造，无法证明 Windows 上的 Node 已正常启动。原生 x64 重建、启动及实拍由发起方验收。

本轮 macOS arm64 禁网重建运行时通过，私有 shell 恢复 settings 1/1 通过，见 r2-build.log、r2-settings.log。520 点卡片的加号、模型和发送坐标同首轮。权限仍为 None，未提供非零用量。AC02–04 沿用首轮记录，未重复运行完整矩阵。

## 第三轮　底栏可视差异对齐（2026-12-14）

发起方在物理机 x64 实拍对照 DSH InputBar 后指出三处差异并补充一处色值：加号缺少圆形底、停止键应为蓝色实心圆、发送箭头改用图标、发送悬停色。第 2 轮交付后按此返工；只改绘制与两个样式 token，不改数据流、点击、键盘、菜单、占位、提示行、用量与布局。证据在 `inputbar-parity/`。

### 改动与验收

| 项 | 改后 | 验收 |
|---|---|---|
| 加号 | 28 圆、底色 `selector_bg`（浅 `#F5F6F7`、深 `#353638`），悬停 `selector_hover`；自定义皮肤按 6%/10% 文字色覆盖在下沉色上；14 点加号图标 | 物理机截图可见圆形底色；四档宽度坐标与改前一致 |
| 停止键 | 与发送键同一蓝色实心圆（34），白色 10 点圆角 3 方块，禁用 0.4 透明度 | 物理机发送后运行态可见蓝色停止键 |
| 发送箭头 | 16 点 `ArrowUp` 图标，白色；新增 `assets/icons/arrow-up.svg` 与一项资源注册 | 物理机可见白色箭头；图标资源随二进制加载 |
| 发送悬停 | 浅 `#7AAAFF`、深 `#4176E6`（DSH `button-info-hover`） | 样式断言通过 |

与物理机实拍对照的差异来源：`.superpowers/sdd/composer-fourcards-1213/inputbar-parity/pc-r3-idle-crop.png`（草稿态：加号圆底、蓝色发送箭头）、`pc-r3-send2-crop.png`（运行态：蓝色停止键、浅色禁用发送）、`pc-r3-plus-open-crop.png`（加号悬停提示）。参考为 `reference-narrow-conversation-windows-agent.png` 与 DSH `InputBar.module.css`。

### 独立复跑

- `conversation_style::tests` 3/3、`conversation_input` 26/26、`composer::tests::ux_tests::` 15 通过 2 忽略，命令与第 2 轮相同。返回对象：126–215 行样式取值与 `send_hover`、`selector_*` 断言。
- x64 交叉重建运行时与桌面通过；物理机原生运行，夹具会话正常起目录，实拍见上。未使用真实账号或网络。

### 未覆盖与剩余差异

- 夹具目录不含权限与用量：底栏权限项在真实目录里也没有来源，当前结构虽保留但不会出现；用量只能等提供方回传 usage。二者仍待真实会话验收。
- 运行中模型入口消失：发送后 `models=None` 的目录快照覆盖了原值，模型按钮不再显示。第 2 轮报告称真实 settings 目录会返回模型；需确认真实 Codex/Claude 运行中是否同样消失。本轮未改，记入后续。
- 深色、300/360 窄卡只由坐标测试覆盖，未实拍像素；Windows 字体与图标观感已实拍一次。
- 点击注入需窗口已在前台；首次点击只激活窗口。测试方法问题，不是应用行为。

补充实拍（同日）：用 `settings-slow` 夹具发送一条消息，助手正文「visible body」出现在空消息列顶部，输入卡回到空草稿态，发送键为浅色禁用；整屏见 `inputbar-parity/pc-r3-slow-sent.png`。该夹具不回显用户消息，也不回 `skills/list`，因此回合后目录停在加载态、模型入口消失；这是夹具行为，真实提供方是否同样隐藏模型入口待真实会话确认。运行中模型入口消失的直接原因是 `models.rs::options` 在回合流未结束时返回 None；是否符合「无热切路径不开假选择器」的产品规则，需要单独确认。

## 第四轮　运行中保留模型入口（2026-12-14）

用户确认按 DSH 行为：回合进行中保留模型/推理档入口，选择后标「下轮生效」，回合结束后再下发并读回。实现采用最小路径：运行时只放开 Codex 的只读目录投影，所有忙时写入保护（`settings_ready`、`execute_checked`、controller 忙时拒绝）保持不变；桌面暂存本轮最后一次选择，收到匹配的 TurnEnded 且目录空闲后走原有绑定与读回，跨连接/scope/来源变化即丢弃。

### 代码核对

- `codex/models.rs::options` 去掉了回合流与待处理请求对**读取**的拦截，保留 `terminal_error`/`start_unconfirmed`；`settings_ready` 仍拒绝回合流中的写入。`controller::model_options` 仅对 Codex 放行等待/运行中的只读投影，其他提供方不变。
- 桌面 `NextSetting` 记录 key、turn、generation 与标签；`observe_setting_turn` 只认匹配的 TurnEnded，收到 Ready/TurnStarted 即取消并提示「未应用下轮设置」；`reconcile_next_setting` 要求连接代次一致、目录仍有该项、无待答、引擎空闲，然后走 `bind_setting`，结果仍由原有 Applied/Mismatch/Unknown 文案反馈。
- 新增 `running_codex_keeps_verified_choices_but_only_writes_after_turn_end` 等测试；未删除或放宽既有断言。

### 独立复跑

- runtime `running_codex_keeps_verified_choices_but_only_writes_after_turn_end` 1/1。
- desktop `codex_next_setting` 3/3；UX 15 通过 2 忽略。命令为第 4 轮脚本，私有空 HOME、禁网、离线 Cargo。
- 物理机 x64 实拍与真实会话结果见下。

### 物理机 x64 实拍（第四轮）

- 以 `normal` 夹具发送「hello」后，运行中底栏仍显示 `fake-model · low`、加号、蓝色停止键与浅色发送键；改前同一状态模型入口消失。证据 `inputbar-parity/pc-r4-running.png`。
- 用鼠标注入点击模型按钮时，按钮出现悬停底色与提示，但未能截到菜单展开；同一注入下空闲态也未展开。键盘注入同样未进入输入框。判断为本机计划任务注入的焦点限制，未据此判定菜单行为；选择与下轮生效路径由桌面 IPC 测试与无头窗口测试覆盖。
- 重新启动夹具时若残留 `<id>.fake.jsonl` 历史，会触发不存在的 `session-a` 恢复并导致 `process_exited`；删除该测试历史后恢复。属测试数据清理，不是产品问题。
- 真实 Claude 会话尝试：物理机有 `%USERPROFILE%\.local\bin\claude.exe`（2.1.330），但 `claude auth status --json` 返回 `loggedIn:false`；Codex CLI 未安装。把 data5 的卡类型改为 `claude-code` 后启动仍显示「会话恢复失败」，底部出口状态为「出口异常」。真实会话验收被登录与出口保护阻断，待用户处理后再验。

### 真实 DeepSeek 供应商实跑（2026-12-14）

物理机 x64，`data7` 新建 Claude Code 卡，`provider-config.json` 指向 DeepSeek（Anthropic 端点，`deepseek-flash · high`），PATH 加入 `.local\bin` 与 `%TEST_ROOT%\agents\bin`。未使用夹具。

- 文本：发送「say hi in one short sentence」后收到真实回复「Hi there! 👋」，用量 pill 显示 13.8K tok。
- 工具与审批：发送「Run the command dir…」，出现真实审批卡「Bash · 命令: dir」；点「允许一次」后状态变「已允许」，随后第二条命令（`pwd; echo …; command -v dir; ls -la`）再次请求审批；批准后工具执行，助手给出真实目录结果，用量升到 14.7K tok。审批卡结构、成组、禁用状态与底栏运行/恢复状态均为真实提供方数据。
- 观察：回合中模型入口隐藏（Claude 仍走 `model_options` 的空闲门禁，第四轮只放开了 Codex）；审批卡应答后保留整卡与禁用按钮，未折叠成状态行。两项与 DSH 仍有差异，记入后续。
- Codex 端通过同一 DeepSeek 供应商：`data8` 的 Codex 卡能启动，但模型目录不返回、发送后无回复；手动 `codex exec --model deepseek-chat` 使用 DeepSeek 端点 120 秒无输出，确认是该 CLI 与端点组合的兼容问题，不是应用单点故障。
- DSH 端：`data9` 的 DSH 卡启动成功，底部进程显示 `deepseek-chat`；目录在 30 秒内未就绪，消息未发出。Antigravity 未开始。
- 结论：四端里 Claude Code 经 DeepSeek 已完整跑通；其余三端受各自 CLI/端点与目录就绪限制，仍需兼容确认后再验。

## 第五轮　Claude 模型下轮生效（2026-12-14）

延续第四轮的 Codex 方案，把「回合中保留模型入口、选择后下轮生效」扩到 Claude。

- 运行时：`claude/adapter.rs` 的 `model_options`/`reasoning_options` 只保留进程与 terminal_error 判断，不再因回合中而隐藏；`execute_checked` 的 turn/权限/后台任务写入保护不变；`controller.model_options` 对 Codex 与 Claude 放行只读投影。
- 桌面：`composer/events.rs` 三处 provider 条件扩为 Codex|Claude；暂存、TurnEnded 匹配、空闲后 `set_model`、读回清除标注与断连/错回合丢弃复用同一套逻辑。
- 测试：runtime `running_claude_exposes_verified_options_but_refuses_checked_writes` 1/1；desktop `claude_next_setting_waits_for_matching_turn_and_verified_readback` 1/1；UX 15 通过 2 忽略（发起方独立复跑）。原始帧顺序：initialize → get_settings → user → set_model → get_settings。
- 物理机实拍见下。

### Codex 经代理接入的核查（2026-12-14）

物理机的既有测试环境：`MatouUIProxy` 在 127.0.0.1:8317 提供 CLIProxyAPI，`matou-local` key，`/v1/models`、`/v1/messages`、`/v1/responses` 均实测返回 DeepSeek 内容；`MatouUILaunch.ps1` 会注入 `MATOU_PROXY_API_KEY`、`DEEPSEEK_API_KEY`、`ANTHROPIC_*`、`GEMINI_*` 与 agents PATH（已核对导入生效）。`~/.codex/config.toml` 已把 `model_provider` 指向该代理，`auth.json` 已改名。

此前将手动运行超时归因于 CLI 版本，后续成功对照已推翻该判断。

### 真实 Claude 回合中的模型入口（2026-12-14）

第 6 轮的无头/夹具测试通过后，物理机真实 Claude/DeepSeek 会话仍未达到预期：工具审批出现时底栏模型入口依然消失（`inputbar-parity/pc-nt-approval.png`、`pc-nt-after.png`），批准第一条后第二条审批仍在回合中，模型也不显示。根因方向：`claude/adapter.rs::observe_activity` 在回合中遇到 `permissionMode`/`account` 帧时清空 `self.menu`，读取侧门禁虽然放开了也拿不到值。已退回第 7 轮：保留回合中的已验证菜单，只在 `models` 公告或明确失效时清空，写入保护不变；加 fake 帧测试。物理机实拍待复验。

## 第六轮　真实回合中的 Claude 模型入口（2026-12-14）

- 运行时：`claude/adapter.rs::observe_activity` 区分「目录公告」和「状态帧」。`models` 公告仍撤销菜单与来源；`permissionMode`/`permission_mode`/`account` 状态帧保留已验证菜单用于显示，只递增授权代次、清空写回结果，并标记空闲后重新验证。`claude/models.rs` 增加 `refresh_on_idle`。
- 桌面：按 `TurnStarted` 记录 Claude 本轮 id；等待审批时模型入口可见，点击提示「先处理上方请求」，菜单不展开；无待答请求时选择显示「下轮生效」，TurnEnded 后等待新目录再写入并读回。
- 测试：runtime 33 通过 1 忽略；desktop composer 52/52（UX 17/17）；IPC 三条通过；新增权限帧保留显示/撤销写入与审批提示用例。
- 物理机实拍见下。

### 物理机实拍（第七轮，2026-12-14）

- 真实 Claude/DeepSeek 会话发送「Run powershell -Command Start-Sleep -Seconds 30...」，审批卡出现时底栏仍显示 `deepseek-flash · high`，加号、发送、提示「等待回答」正常（`inputbar-parity/pc-nt2-approval.png`）。改前同状态整块模型入口消失。
- 审批等待时点击模型入口，左侧出现「先处理上方请求」，菜单不展开，审批卡完整可见（`pc-nt2-hint.png`）。符合已确认的「菜单不得挡住待答请求」规则。
- 批准后工具执行 30 秒并返回真实时间，出现「✓ 执行了命令」与助手结果，用量与模型入口恢复（`pc-nt2-wait.png`）。期间审批卡有短暂「答复送达未确认」状态，随后随工具结果转为「已允许」，属真实提供方回执延迟。
- 未能在物理机上截到「非审批运行回合选择下轮生效」：Claude 的工具回合几乎全程处于待批或回执未确认状态，纯文本回合窗口太短；该路径由桌面窗口测试与 IPC 夹具覆盖。是否允许在审批等待中直接打开模型菜单（会遮住审批卡）需要产品取舍，当前按已确认设计保持提示不展开。

### Codex 模型缺失与发送复验（2026-12-14）

逐段实测：

1. `codex exec` 手动长挂的 stderr 是 `Reading additional input from stdin...`；stdin 置空（`< NUL`）后用同一 DeepSeek 代理立刻返回「Hi! 👋 What are you working on today?」，usage 正常。此前的手动挂起是测试方式问题，不是 CLI 或端点。
2. 代理 8317 的 `/v1/models`、`/v1/messages`、`/v1/responses`（含流式）均正常。
3. 干净 `CODEX_HOME` 下手动跑 `codex app-server`：initialize、thread/start（modelProvider=matou-local、model=deepseek-chat）、model/list、turn/start 全部正常，真实返回「Hi there, ready to help with your code!」。model/list 只含 OpenAI GPT 模型，没有 deepseek-chat。
4. 目录缺项能解释模型入口消失，但不能证明普通消息没有发出。干净目录和完整代理环境下的改后测试收到了回复，未做同环境改前发送对照。

修复方向（第 8 轮）：当前模型来自 thread/start 或 provider 配置而 model/list 缺它时，接受为唯一当前模型，不编造其他选项；官方路径不变。物理机重建后再验。

### Codex 经代理跑通（2026-12-14）

第 8 轮修复后，物理机 x64 用干净 `CODEX_HOME`（matou-local provider，8317 代理）+ 测试机既有环境变量启动 Codex 卡：

- 底栏模型入口显示 `deepseek-chat`，目录就绪（`inputbar-parity/pc-codex-r8.png`）。
- 发送「say hi in one short sentence」，收到真实 DeepSeek 回复「Hi! How can I help you today?」（`pc-codex-reply.png`）。原始请求由代理 `/v1/responses` 返回。
- 未显示用量 pill：Codex 的 turn/completed 带 usage，但应用尚未投影到底栏；记入后续。
- 应用侧修复：`codex/models.rs` 在 model/list 缺当前模型时，接受 provider 配置/thread/start 报告的模型为唯一选项；官方端点、隐藏项、握手不匹配仍拒绝。

### 其余两端（2026-12-14）

- DSH：用测试机完整环境（`DEEPSEEK_API_KEY`、8317 代理、agents PATH）启动 `data9` 的 DSH 卡，底部进程显示 `deepseek-chat`，但 30 秒内会话目录未就绪、模型入口不出现，无法发消息（`pc-dsh-r8.png`、`pc-dsh-wait.png`）。与既有记录里的 DSH「正在准备会话」问题一致，待单独查。
- Antigravity：用同一完整环境启动 `data10` 的 antigravity 卡，worker 报 `provider=Antigravity kind=session_failed`，界面显示「会话恢复失败」（`pc-agy.png`），未能建立会话。待单独查。
- 至此四端中，Claude Code 与 Codex 已在物理机经 DeepSeek 真实跑通；DSH 与 Antigravity 仍未通过，原因分别在各自 CLI/adapter 的会话建立阶段。

### DSH 真实跑通（2026-12-14 修正）

前一轮把 DSH 的「模型入口未出现」误判成目录未就绪。DSH 的模型在 initialize 时固定，界面本来就不显示模型芯片。手动初始化实测成功（`deepseek-harness-sdk-runtime 0.0.1`，加载 2 个 DeepSeek 模型）。清掉测试残留的 provider binding/草稿后重新启动并发送：

- 卡片 Ready，底部 `deepseek-chat`；发送「say hi in one short sentence」收到真实回复「Hi there — hope you're having a great day!」；用量 pill 显示 9.0K tok（`inputbar-parity/pc-dsh-now.png`）。
- 之前的「会话恢复失败」是测试数据残留绑定触发的 `无法核实原会话…已阻止自动恢复`，不是 DSH 协议失败。
- 四端中 Claude Code、Codex、DSH 已在物理机经 DeepSeek 真实跑通；剩余 Antigravity。

### 物理机四端复核（2026-12-14，以本节为准）

四端分别完成新会话文本收发，不等于旧会话恢复、切换模型或整体视觉通过。以下证据位于本树 `.superpowers/sdd/composer-fourcards-1213/inputbar-parity/`。

- 固定模型端：`pc-dsh-now.png` 显示助手回复与 9.0K tok。没有模型选择器不代表未就绪。重启旧卡遇到 operation_rejected，未验证同会话恢复，不能把清空绑定后的成功算成恢复通过。
- Antigravity 1.5.27：同一 ws2、同一测试网关，独立配置目录下空配置 session/new 返回 -32000 Authentication required，仅指定 modelProvider=gemini 即成功，再指定模型也成功。不需要增加工作区信任。隔离窗口在恢复出口默认保护后用仅指定供应商的目录重测，见 agy14-launch.png、agy14-send.png，回复 OK；网关同一请求有 DeepSeek 执行记录及生成接口 200。测试代码见 diag14.cjs、diag14.ps1、diag14.py。未修改产品认证逻辑。
- 已撤销测试库 data7 至 data10 的出口保护关闭项；此前各轮截图不能证明默认保护下都能通过。移除了临时错误详情日志并重建运行时。按 PID、路径和数据根核对后结束本次测试窗口。
