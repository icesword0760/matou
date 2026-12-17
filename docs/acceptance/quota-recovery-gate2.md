# Claude Code 卡片内换账号与定时恢复

按已确认的 B 版，在原生工作区卡片内展示失败凭据和预计恢复时间。用户选中其他账号后会修改该档位的共享路由，并立即重试当前会话。其他会话使用更新后的路由；没有向其他失败卡批量发送重试。

## 改动

| 文件 | 用途 |
|---|---|
| apps/native/desktop/src/workspace.rs | 卡片原位置接入横幅、终端显隐、运行时回包、时区设置和卡片生命周期。手动及定时重试使用同一个启动入口。 |
| apps/native/desktop/src/quota_recovery.rs | 中英文文案、按时区显示日期、自动重试防重、账号选择、键盘操作和请求状态。 |
| apps/native/desktop/examples/session_levels_probe.rs、examples/support/quota_recovery_probe.rs | 使用隔离的真实 Workspace，注入第一关格式的数据与回包，操作实际按钮并捕获窗口。 |
| apps/native/runtime/src/host.rs | 档位保存后，重试未被接受或找不到工作区时结束原请求，释放账号切换状态并回复错误。 |
| apps/native/runtime/src/subscription_service.rs | 仅在测试构建中编译仍有两个测试调用的 prepare_model_target。 |

## 数据与边界

- 结构化失败只读取 providerRestoreIssue 和运行时回复。有档位但没有可选账号时展示只读列表；固定模型卡不能换档位账号。
- 用量只画回复中存在的窗口。接口只有账号种类，缺少订阅套餐名时显示「订阅」。
- 每个工作区按需使用一个秒钟定时器，每张卡按 sessionId 和 retryAt 去重。自动重试不会主动切换窗口或清空当前输入焦点。重开应用后，过期时间可以再试一次。
- 账号读取 12 秒后允许重试。写档位期间禁止重复提交。成功或离开卡片所在层级后，迟到的读取回复会被忽略。

## 如何复验

以下命令从仓库根目录运行。桌面探针使用临时数据和内存命令接收器。运行时回归另起真实子进程，在临时目录保存夹具档位、启动夹具 CLI 并确认原会话身份。

```sh
cargo test --manifest-path apps/native/Cargo.toml -p matou-native-desktop
cargo test --manifest-path apps/native/Cargo.toml -p matou-native-runtime --lib quota_saved_but_retry_unavailable
cargo test --manifest-path apps/native/Cargo.toml -p matou-native-runtime --test process_contract quota_recovery_changes -- --nocapture
cargo run --manifest-path apps/native/Cargo.toml -p matou-native-desktop --example session_levels_probe -- --quota-recovery
pnpm check:identifiers
```

## 提前重试后的倒计时

按本关确认的补充规则，若用户提前发出「立即重试」，返回相同的恢复时间时显示「距恢复还有 …」，英文为「Recovery in …」。新的恢复时间重新显示「… 后自动重试」或「Auto-retry in …」。已过期统一显示「已到恢复时间」。命令未发出时保留这次自动重试机会。同一应用进程内的窗口共享已试记录。

## macOS 原生窗口实物

普通卡宽 421.5pt。默认推荐 DeepSeek，预览同时指向 DeepSeek。当前账号的两个用量窗口来自夹具回包；可用账号缺少用量时，行内只显示模型和状态。

![原生账号选择面板](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/quota-panel.png)

- [浅色横幅](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/quota-light-wide.png)
- [深色横幅](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/quota-dark-wide.png)
- [浅色 260pt 窄卡](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/quota-light-narrow.png)
- [深色 260pt 窄卡](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/quota-dark-narrow.png)
- [英文固定模型卡](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/quota-english-exact.png)
- [模拟减弱动态效果的固定模型卡](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/quota-reduced-motion-exact.png)
- [原卡恢复终端后的内容](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/quota-success.png)

截图来自隔离窗口。900pt 与 610pt 窗口的横幅分别占卡片宽 421.5pt 和 260pt。窄卡文字换行，状态和操作留在卡片内。成功截图显示夹具终端输出 “Restored conversation ready”。

[260pt 窄卡内展开账号列表](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/quota-panel-narrow.png)。状态与推荐标签可见，用量条收起。

## 分场景回读

| 操作 | 实际结果 |
|---|---|
| 打开有额度问题的档位卡 | 卡内显示 Haiku、ChatGPT、本地恢复时间和秒级倒计时。可立即重试或换账号。普通进程失败走原有横幅。 |
| 展开账号列表 | 在原卡内读取。夹具当前订阅不可选，标为「当前」，可用 API 行可选。推荐标记由运行时决定。打开后，默认焦点和底部预览均指向可选的推荐账号；没有可选推荐行时使用第一条可选行。当前账号不参与默认选择。5 小时已用 100%、每周已用 97% 来自本次夹具回包。 |
| 读取账号失败再重试 | 面板保留，重新读取成功后出现候选。 |
| 使用键盘操作 | Esc 收起后焦点返回换账号；Enter 可以重新展开。默认直接按 Enter 提交 DeepSeek。从 DeepSeek 按 ↓ 移到 MiniMax 后，底部预览更新，Enter 提交 MiniMax。Tab / Shift-Tab 移动焦点，实际发送原生空格按下与释放后，所选行发出 Apply。 |
| 应用中再次操作、档位保存失败 | 提交期间只发出一次 Apply；保存失败保留面板，可改选并重试。 |
| 没有候选 | 展开只读面板，可收起后重新读取。 |
| 选中账号后重试仍失败 | 收到 restored=false 和新的结构化 issue，面板重新发出 Get；可再次选择并提交。 |
| 成功恢复 | 横幅及面板消失，原终端重新显示可辨识的输出。另用运行时子进程验证保存与原会话身份。 |
| 到点重试 | 实际命令接收器收到一次 RetryProviderRestore。同一时间再次失败不重发；新的时间再发一次。提前手动重试可消耗同一时间的机会。 |
| 固定具体模型、英文、减弱动态效果 | 无档位卡在标题下显示「这张卡不能直接换档位账号，可以立即重试或新开会话。」英文显示 “This card can't switch tier accounts directly. Retry now or start a new session.” 两种语言都保留重试和新开按钮。探针在自己的平台读取入口模拟减弱动态效果，完成真实卡片渲染。 |
| 保存档位后卡片不能再启动 | 运行时测试分别覆盖工作区不存在、读取工作区出错、卡片拒绝启动。均释放切换占用，并给原请求 ID 返回错误。缺少工作区时不把卡片推进正在恢复状态。 |

## 验收环境与未做项

macOS 原生开发窗口，使用隔离数据。桌面输入探针与真实运行时子进程回归分别执行。没有使用真实订阅服务余额或修改真实档位表。Windows 实机视觉与输入未验证。没有打包、安装、提交或发布。

## 自检结果

- 桌面全量测试 578 项通过，0 项失败，4 项已有忽略。新增的 4 项单元测试覆盖标题、时区、倒计时和每卡防重。[桌面测试日志](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/desktop-verified.log)
- 运行时未启动清理测试 1 项通过。第一关真实子进程回归 1 项通过，保存后仍恢复同一段对话。临时目录的 host-control socket 路径过长提示仍存在；此回归通过子进程协议完成。[清理测试](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/runtime-cleanup.log) · [第一关回归](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/gate1.log)
- 标识符检查通过。新增功能文件没有新增 dead_code 或 unused 警告，测试构建设定消除了 prepare_model_target 的原警告。仓库其他模块仍有原有警告。[标识符检查](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/identifiers.log)
- 已核对任务前 Git 差异。18 个其他已修改受控文件的 diff 和任务开始时逐字相同。三个叠加本次修改的文件保存了任务前快照。

[完整原生交互探针日志](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/quota-visual-final.log) · [首次交付时的差异](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/gate2-only.patch)

在到点重试期间，另一张终端卡在 1.5 秒内连续收到 10 帧夹具输出。命令接收器只收到故障卡的一次重试，随后键入的 a 发往原输入卡，焦点未跳走。本次没有进行长时间高吞吐压测。

## 第二关返工 #1

| 验收动作 | 预览文字及实际提交 |
|---|---|
| 宽卡或窄卡展开候选 | DeepSeek 标为「推荐」，底部显示「Haiku 档 → DeepSeek」。当前账号与不可用行不参与默认选择。 |
| 展开后直接按 Enter | 发往运行时的 Apply 选择 DeepSeek。 |
| 从默认行按 ↓ 后再按 Enter | 焦点切到 MiniMax，底部变为「Haiku 档 → MiniMax」，Apply 也选择 MiniMax。 |
| 打开没有档位的凭据卡 | 中英文均显示本轮指定的说明，原有重试和新开按钮可见。 |

[默认推荐的宽卡](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/quota-panel.png) · [默认推荐的窄卡](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/quota-panel-narrow.png) · [按 ↓ 后的 MiniMax 预览](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/quota-panel-minimax.png) · [英文无档位说明](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/quota-english-exact.png)

本轮重新运行了桌面全量测试（578 通过，4 个已有忽略）、第一关子进程回归（1 通过）和标识符检查。截图在隐藏的原生窗口中渲染，通过测试用的 GPUI 副本将同一场景绘制到 Metal 纹理后读回。宽卡图为 1800 × 1560，窄卡图为 1220 × 1560。[桌面测试](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/rework1/desktop.log) · [第一关回归](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/rework1/gate1.log) · [标识符检查](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/rework1/identifiers.log) · [离屏探针日志](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/desktop-offscreen.log) · [临时读回补丁](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/offscreen-gpui.patch)

原版渲染库下的隐藏窗口交互探针也通过。MiniMax 图对应模拟保存失败后重新选择的场景，截图保留了该错误提示。[常规隐藏窗口探针日志](../../../../../.claude/agent-foreman/runs/码头-额度恢复换账号-02/logs/desktop-normal-hidden.log)
