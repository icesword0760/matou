# 任务：额度用尽后，在恢复失败横幅里一键换账号（第一关：运行时数据与动作）

## 目标

Claude Code 卡片因「档位绑定的订阅账号额度用尽」恢复失败时，运行时能给桌面端提供三样东西：结构化失败原因（哪个档位、哪个账号、何时恢复）、该档位可切换的账号列表（含可用性/用量）、以及一个“改档位表并重试”的原子动作。第一关只做运行时与测试，不做桌面 UI。

## 实际场景

用户在码头里有一张 Claude Code 卡（本次是「灯效方案」，从「时间轴效果编排逻辑模型」分叉），档位表里 Haiku 档指向 ChatGPT（Codex Pro 500 订阅）。ChatGPT 额度用尽后，卡片恢复失败，横幅只显示 `provider process could not start: 账号「ChatGPT」额度已用尽，预计于 2026-12-10T20:23:41.002118+08:00 恢复。请在档位表更换账号。`，用户只能自己去设置里改档位表，再回来点重试。已确认的 Mockup 是 `docs/mockups/quota-recovery-one-click.html` 的 **B 版（换账号、改档位表）**：横幅点名「Haiku 档的 ChatGPT 额度用尽」，点「换账号」就地列出可用账号（带 5 小时/每周用量），选完修改档位表并自动重试；同时提供「到恢复时间自动重试」的倒计时。

## 开发者意图

用户原话：“当某个档位额度用尽后 我们的处理是怎样的，比如提示是否友好，正确，或者提供一键解决的按钮”“直接做第二档，先出mockup我看看”，看过 Mockup 后选择 **B**。用户接受「在终端里 `/model` 切档会改掉卡片的重启档位」（方案 A，本次不改这个语义）。用户明确不要：继续让用户自己去档位表摸索、把“新开 Claude Code”当解决方案（新开仍走同一档位表，必然同样失败）、在横幅里保留 `provider process could not start:` 这种内部前缀。

## 项目意图

Matou 是码头：把多个 AI 终端会话做成可管理、可恢复的卡片。项目规则在 `/Users/icesword/Documents/AIProjects/matou/AGENTS.md`：用户体验第一、最小闭合方案、验收覆盖交互与真实负载；文案面向产品和用户，不暴露内部协议；源码统一自有命名。12/07 已定的规则（`docs/superpowers/specs/2026-12-06-session-launch-role-routes-design.md`）：启动只准备当前档位；主档位账号不可用必须失败；**不静默换模型、不自动退回**；错误要说清账号、原因、恢复时间。本次是在这条规则上增加“用户显式点一下换账号”的路径，不改变“不静默换模型”。

## 已经定下的决定（照做，不要改）

1. **只做 B 版**：换账号 = 修改档位表里该档位（role）的 provider/model/effort，影响所有使用该档位的会话。不在本次做“只改这张卡”的入口（Mockup 里的“只改这张卡？”链接留到下一轮，不渲染）。
2. **结构化失败原因**：恢复失败时，把结构化 issue 写进 Claude binding 的 metadata（JSON，无数据库迁移），字段名 `restoreIssue`，形状：
   ```json
   {
     "kind": "quota" | "sign-in" | "disabled" | "unavailable" | "other",
     "account": "ChatGPT",
     "retryAt": 1796905421000,
     "role": "haiku",
     "providerId": "a112e0ab-...",
     "model": "gpt-6.2-sol",
     "message": "原始错误（仅诊断用，不直接展示）"
   }
   ```
   `retryAt` 为本地时区下的 epoch 毫秒；拿不到时为 null。成功恢复（restore_state 不再 failed）时清除该字段。旧会话没有该字段时，桌面端回退到现有 `providerRestoreError` 文案，不显示换账号/倒计时。
3. **投影到图**：session graph 节点增加 `providerRestoreIssue`（对象，可缺省）。桌面端只读这个对象，不解析本地化错误字符串。
4. **账号选项命令**：新增运行时命令（名字可自定，建议 `GetClaudeQuotaRecovery`），入参 session_id + request_id，返回：
   ```json
   {
     "requestId": 12,
     "result": {
       "issue": { ...同上... },
       "role": "haiku",
       "roleLabel": "Haiku",
       "currentProviderId": "a112e0ab-...",
       "options": [
         {
           "providerId": "4f828414-...",
           "providerName": "DeepSeek",
           "kind": "api" | "subscription",
           "model": "deepseek-flash",
           "effort": "high",
           "available": true,
           "status": "available" | "quota" | "sign-in" | "disabled" | "unavailable",
           "statusText": "无额度限制",
           "retryAt": null,
           "recommended": true,
           "usage": null
         },
         {
           "providerId": "a112e0ab-...",
           "providerName": "ChatGPT",
           "kind": "subscription",
           "model": "gpt-6.2-sol",
           "effort": "medium",
           "available": false,
           "status": "quota",
           "statusText": "额度用尽",
           "retryAt": 1796905421000,
           "recommended": false,
           "usage": {
             "fiveHour": { "used": 100, "resetsAt": 1796905421000 },
             "weekly": { "used": 97, "resetsAt": 1796991821000 }
           }
         }
       ]
     }
   }
   ```
   约束：
   - `options` 只能包含“档位表编辑器也会接受”的组合：用与设置页相同的 provider/model/effort 解析与校验逻辑；解析不出有效 model 的 provider 不列。
   - API 供应商（DeepSeek/MiniMax/Anthropic 官方等）`available` 只看配置是否完整（endpoint/key/model 能解析），不做网络探测；`statusText` 用“无额度限制”，`usage` 为 null。
   - 订阅供应商的可用性/恢复时间/用量来自现有订阅服务读取的凭据结构化字段；不要把上游 `status_message` 原文展示给用户。
   - 用量只在有数据时返回；字段缺失不要编造。Codex 主/次窗口对应 5 小时/每周；如果只有一组信号，只返回那一组。
   - `recommended` 只标一行，规则依次为：可用 → providerId 等于当前 binding 的 providerConfigId → 已被其他档位使用 → API 优先于订阅 → provider 配置顺序。保证确定性。
5. **改档位表并重试的原子动作**：新增运行时命令（建议 `ApplyClaudeQuotaRecovery`），入参 session_id + role + providerId + model + effort。运行时必须：只改该 role 的 assignment，其他 role 原样保留；等档位表保存与路由刷新完成后再触发这张卡的 RetryProviderRestore；返回成功/失败原因。不能出现“重试先跑、新账号后生效”的竞态。
6. **自动重试的运行时支持**：不需要运行时自己定时；只需把 `retryAt` 稳定地放进 `restoreIssue`。桌面端负责倒计时与一次性自动重试。
7. **文案（桌面第二关会用，这里定死）**：
   - 标题（额度）：“{roleLabel} 档的 {account} 额度用尽，{timeLabel} 恢复”；拿不到 role 时退回“{account} 额度用尽，{timeLabel} 恢复”。
   - 副标题：“{roleLabel} 档现在指向 {account}。换一个账号，所有用这个档位的卡都会恢复。”
   - 按钮：“立即重试”“换账号”。
   - 倒计时：“{countdown} 后自动重试”；已过点：“已到恢复时间”。
   - 选择面板标题：“把 {roleLabel} 档换成哪个账号？”；副标题：“这是一次档位表修改，会立即作用于所有 {roleLabel} 会话。”
   - 影响说明：“将修改档位表：{roleLabel} 档 → {providerName}。所有 {roleLabel} 会话同步生效。”
   - 切换中：“正在用 {providerName} 重试…”
   - 状态标签：“可用 / 额度用尽 · {timeLabel} / 需要重新登录 / 已禁用 / 不可用 / 无额度限制 / 当前 / 推荐”。
   - 时间：本地时区；同一天显示“今天/今晚 HH:MM”（18 点后“今晚”），次日“明天 HH:MM”，更远“M月D日 HH:MM”；英文用 today/tonight/tomorrow + 本地时间。不要显示 ISO、微秒或时区偏移。
   - 非额度/非凭据类失败保持现有文案与按钮（“恢复失败”+原因+“重试恢复”+“新开 Claude Code”）。
8. **不改变**：12/07 的“未使用档位不阻塞启动”；“不静默换模型”；终端内 `/model` 改卡片重启档位的语义；现有“新开”对非凭据类失败的可用性。

## 原因与方案

原因：恢复失败时只持久化了本地化字符串 `restore_error`，桌面端拿不到账号、恢复时间、档位和可选账号，只能展示一行被截断的文本；用户必须离开卡片去设置里改档位表，再回来重试。

方案：
- 在 `report_session_launch_failure` 的 Claude 分支里，从启动错误链 downcast 出 `LaunchIssue`（`subscription_service.rs`），构造 `restoreIssue` JSON，写入该 binding 的 metadata；`session_graph.rs` 投影 `providerRestoreIssue`；成功恢复/新绑定时清除。
- 新增一个 provider settings worker 请求（它已经持有 `ProviderConfigStore` 与 `SubscriptionService`）：解析失败 role，复用档位表的 assignment 解析逻辑生成候选账号；订阅账号状态/用量复用 `credential_issue`/`retry_after`/quota 信号解析，必要时抽取公共函数。
- 新增 Apply 命令：复用现有 role assignment 保存路径（`save_role_assignments_inner`）修改单个 role，等保存结果与路由 refresh 完成后再触发 `RetryProviderRestore`；用现有 `launch_retries` 机制。
- 不做更简单的“桌面解析错误字符串”：字符串是本地化的、时间格式会变，不可靠；也不做“自动换账号”：违反 12/06 的裁决。

## 范围

- 工作目录：`/Users/icesword/Documents/AIProjects/matou`
- 允许写：`apps/native/runtime/src/{host.rs,subscription_service.rs,protocol.rs}`、`apps/native/core/src/{session_graph.rs,sessions.rs}`、相关测试/探针、`docs/acceptance/quota-recovery-gate1.md`。
- 由本任务独占：上述文件的修改。运行期间不派其他任务改这些文件。
- 不能碰：工作区里已有的未提交改动必须原样保留，禁止 `git stash` / `git reset` / `git checkout --` / 删除无关改动；不改 `docs/mockups/quota-recovery-one-click.html`；不改用户档位表、provider-config、订阅凭据等真实数据；不做版本号、提交、推送、依赖变更。
- 不做的事：桌面 UI（第二关）；打包/安装；Codex 卡片的额度处理；请求期 502 横幅；每卡单独覆盖（“只改这张卡”）。

## 必须先问的地方

- 如果要新增数据库迁移或改 binding 表结构（应尽量避免；metadata JSON 足够）。
- 如果发现现有 `LaunchIssue` 无法从失败路径 downcast，需要改多处函数签名才能拿到结构化原因。
- 如果档位表现有的 assignment 解析逻辑无法在非 UI 线程安全复用，或需要新依赖。
- 如果“保存 + 重试”无法做到无竞态，需要改 host 的启动队列语义。
- 任何会影响已有未提交改动或需要触碰用户真实配置的操作。

## 失败与边界情况

- 旧会话没有 `restoreIssue`：桌面回退现有字符串横幅；不显示换账号/倒计时。
- 失败 role 解析不出来：仍返回 options（按当前 provider/默认 model），但标题退回不带 role 的版本；`role` 为 null，Apply 命令不可用。
- 没有任何可用候选：options 全部 `available=false`；桌面只显示“打开设置”路径（第二关），Apply 不执行。
- 修改档位表失败：Apply 返回明确错误；不触发重试；档位表保持原样。
- 保存成功但重试仍失败：返回新的 `restoreIssue`；桌面显示新原因并重新计时。
- 同一账号被多个 role 使用：只改失败 role；其他 role 不动。
- 订阅凭据用量字段缺失/格式变化：不崩溃，`usage` 为 null，`statusText` 用固定降级文案。
- 并发：卡片正在恢复/重试/环境切换时，Apply 拒绝并返回可读原因，不排队乱序执行。
- 时间：`retryAt` 缺失或不可解析时为 null；不要猜。

## 关卡与交付物

本次只做 **第一关（运行时数据与动作）**，不要写桌面 UI。

交付：
1. 代码实现与测试；
2. `docs/acceptance/quota-recovery-gate1.md`：改了哪些文件/函数、`restoreIssue` 与选项命令的真实 JSON 示例、测试命令与输出摘要、未做的部分；
3. 回复末尾列“我自己做的决定”，逐条说明。

完成后停下，等第二关（桌面 UI）的交代。

## 验收（校验标准）

必须全部通过：
- `cargo test -p matou-native-core` 与 `cargo test -p matou-native-runtime`（或项目现有等价命令）相关测试全绿；新增测试覆盖：
  - 额度失败时 binding metadata 写入 `restoreIssue`，graph 节点出现 `providerRestoreIssue`；成功恢复后清除；旧会话无字段不崩。
  - 选项命令返回失败 role、当前 provider、ChatGPT 的 quota 状态与 `retryAt`、DeepSeek 等可用 API 账号、`recommended` 恰好一行、用量字段有/无两种形状。
  - Apply 命令只改目标 role，其他 role 不变；保存后触发的重试使用新 provider；保存失败不重试；并发/忙碌时拒绝。
  - 非凭据类失败不写 `restoreIssue`，行为与现在一致。
- `pnpm check:identifiers` 通过。
- 不改动工作区已有未提交改动；`git diff --stat` 只能看到本任务相关文件。
- 人工检查：给出一次真实/夹具失败后的 graph JSON 与选项命令 JSON，字段与文案能支撑 Mockup B 的 UI（时间本地化在桌面端做，运行时只给 epoch 毫秒）。
