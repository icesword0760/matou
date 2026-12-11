# 任务：额度恢复横幅 · 第二关（桌面 UI：换账号 + 倒计时自动重试）

## 目标

让 Claude Code 卡在「档位绑定的账号额度用尽」导致恢复失败时，用户不用离开卡片：横幅一句话说清哪个档位、哪个账号、什么时候恢复；点「换账号」就地展开可用账号列表（带 5 小时/每周用量），选完修改档位表并自动重试；到恢复时间自动重试一次。

## 实际场景

用户打开一张恢复失败的 Claude Code 卡（本次是「灯效方案」，Haiku 档指向 ChatGPT/Codex Pro 500 订阅）。现在横幅只显示 `provider process could not start: 账号「ChatGPT」额度已用尽，预计于 2026-12-10T20:23:41.002118+08:00 恢复。请在档位表更换账号。`，原因被截断，用户得去设置里改档位表，再回卡片点重试。第一关已把结构化数据做好：`docs/acceptance/quota-recovery-gate1.md`，graph 节点有 `providerRestoreIssue`，运行时命令 `GetClaudeQuotaRecovery` / `ApplyClaudeQuotaRecovery` 已可用。已确认的视觉基准是 `docs/mockups/quota-recovery-one-click.html` 的 **B 版（换账号、改档位表）**。

## 开发者意图

用户原话：“当某个档位额度用尽后 我们的处理是怎样的，比如提示是否友好，正确，或者提供一键解决的按钮”“直接做第二档，先出mockup我看看”，看完 Mockup 选 **B**。用户接受“终端里 `/model` 切档会改掉卡片重启档位”（保持现状）。用户不要：让用户自己去档位表摸索；把“新开 Claude Code”当额度问题的解法；保留 `provider process could not start:` 内部前缀；编造用量数字。

## 项目意图

Matou 是码头：多个 AI 终端会话做成可管理、可恢复的卡片。项目规则在 `/Users/icesword/Documents/AIProjects/matou/AGENTS.md`：用户体验第一、最小闭合方案、验收覆盖交互与真实负载；文案面向产品和用户；源码自有命名。12/06 的裁决（`docs/superpowers/specs/2026-12-06-session-launch-role-routes-design.md`）：主档位不可用必须失败、不静默换模型、错误说清账号/原因/恢复时间。本次是“用户显式点一下换账号”，不改变不静默换模型。

## 已经定下的决定（照做，不要改）

### 数据来源与边界

- 只用第一关的 `providerRestoreIssue`（graph 节点）和两个命令的返回；**不要解析 `providerRestoreError` 本地化字符串**。
- `providerRestoreIssue.retryAt` 是 epoch 毫秒；时间为空就不显示倒计时，只显示“立即重试/换账号”。
- `applyAllowed=false`（固定具体模型的卡，`role=null`、选项为空）时：**不显示「换账号」和选择面板**，保留「立即重试」「新开 Claude Code」。
- 非凭据类失败（没有 `providerRestoreIssue`）保持现有横幅：`Claude Code 恢复失败` + 原因 +「重试恢复」「新开 Claude Code」。
- 第一关已支持 quota / sign-in / disabled / unavailable 四种 kind；标题按 kind 换词，行为一致。

### 横幅（B 版）

- 标题（quota）：`{roleLabel} 档的 {account} 额度用尽，{timeLabel} 恢复`；拿不到 roleLabel 时用 `{account} 额度用尽，{timeLabel} 恢复`。
- 副标题：`{roleLabel} 档现在指向 {account}。换一个账号，所有用这个档位的卡都会恢复。`
- 按钮：`立即重试`、`换账号`；额度/凭据类失败**不显示「新开 Claude Code」**（exact 卡例外，见上）。
- 倒计时：时钟图标 + `08:16:32 后自动重试`；到点为 `已到恢复时间`。倒计时每秒更新。
- sign-in 标题：`{roleLabel} 档的 {account} 需要重新登录`；disabled：`已禁用`；unavailable：`暂时不可用`。副标题与按钮同上。
- 保留现有横幅的浅色/深色皮肤配色与高度节奏；不要引入新的卡片外框或浮动弹窗。

### 选择面板（内嵌在横幅下方，占卡片内容区）

- 标题：`把 {roleLabel} 档换成哪个账号？`
- 副标题：`这是一次档位表修改，会立即作用于所有 {roleLabel} 会话。`
- 行：`账号名 · 类型`（subscription 显示套餐/订阅，api 显示 API）、模型名、状态标签、用量条（有数据才显示）。
  - 状态标签：`可用` / `额度用尽 · {timeLabel}` / `需要重新登录` / `已禁用` / `不可用` / `无额度限制`。
  - 当前账号：行首单选点 + 末尾 `当前`，不可点击。
  - 不可用行：整体降低不透明度，不可点击。
  - 推荐行：状态旁 `推荐` 徽标；所有可用行都可点。
  - 用量：`5 小时` / `每周`，百分比；>=90% 用警示色。只显示运行时返回的窗口，不补零。
- 底部说明：`将修改档位表：{roleLabel} 档 → {providerName}。所有 {roleLabel} 会话同步生效。`
- 选择后：面板保持，行进入 loading，横幅下方显示 `正在用 {providerName} 重试…`；成功后面板和横幅一起消失，终端内容回来；失败时用新的 `providerRestoreIssue` 重新渲染横幅与面板（保留重新选择）。
- 面板打开时发 `GetClaudeQuotaRecovery`；加载中显示 `正在读取账号…`；失败显示可读错误 + `重试`。
- 选择时发 `ApplyClaudeQuotaRecovery`（session_id、request_id、role、provider_id、model、effort）；按 requestId 忽略重复点击；失败显示错误，不关闭面板。
- 不做“只改这张卡”的链接（Mockup 里那行留到下一轮，不渲染）。

### 时间与文案

- 本地时区（跟随 `claude.timeZone`，`auto` 用系统时区）；同一天 `今天 HH:MM`，18 点后 `今晚 HH:MM`；次日 `明天 HH:MM`；更远 `M月D日 HH:MM`。
- 英文：`today/tonight/tomorrow HH:MM`、`MMM D, HH:MM`；标题 `{roleLabel} tier's {account} is out of quota until {time}`；副标题 `The {roleLabel} tier points to {account}. Switch accounts to recover every card on this tier.`
- 不显示 ISO、微秒、时区偏移；不要显示 `provider process could not start:`。
- 文案走现有 locale 机制，中英文都要有。

### 倒计时与自动重试

- 用 `retryAt` 定时；到点如果卡片仍是 failed、没有 pending/正在切换，发一次 `RetryProviderRestore`。
- 防重：`HashSet<(sessionId, retryAt)>`，同一个恢复时间只自动试一次；重试失败后即使还是同一个 `retryAt` 也不再自动循环，横幅显示 `已到恢复时间`，保留手动重试。
- 新的 `providerRestoreIssue` 带新的 `retryAt` 时重新武装。
- 应用重启后：如果 `retryAt` 已过，按上面的防重规则自动试一次（每次应用启动最多一次）。
- 用户手动点「立即重试」后，自动重试的防重键也记为已试，避免到点再重复。
- 卡片关闭、成功恢复、切换为 exact 时取消定时。

### 交互与焦点

- 「换账号」点击展开/收起面板；Esc 收起并把焦点还给「换账号」。
- 面板打开后焦点落到第一个可用行；↑/↓ 移动，Enter/Space 选择；Tab 可离开。
- 加载/应用期间按钮和行禁用；不要把焦点抢到前台窗口（遵循现有静默测试规则）。
- 卡片窄宽时：用量条可隐藏，行内状态标签保留；横幅允许换行。按现有卡片最小宽度实测。

## 原因与方案

原因：桌面横幅只读 `providerRestoreError` 字符串，没有账号、恢复时间、档位和候选账号，所以只能展示截断文本；用户只能离开卡片去设置。

方案：在 `render_provider_restore_banner` / `ProviderRestoreBanner::Failed` 上增加凭据问题分支，读取 graph 的 `providerRestoreIssue`；在 workspace 增加每个 session 的面板状态（open/loading/options/error/applying）；用现有 `Command::GetClaudeQuotaRecovery` / `ApplyClaudeQuotaRecovery`；用现有 `Command::RetryProviderRestore` 做立即重试与到点自动重试；新增本地时间格式化与每秒 ticker（共享或按卡，避免泄漏）。选择面板渲染在横幅下方、终端内容之前，复用卡片的皮肤颜色。具体组件写法交给执行者。

## 范围

- 工作目录：`/Users/icesword/Documents/AIProjects/matou`
- 允许写：`apps/native/desktop/src/**`（重点 `workspace.rs`、`footer_controls.rs` 若需要）、`apps/native/desktop/examples/**` 探针、`apps/native/runtime/src/host.rs`（只做下面“顺带修正”）、`apps/native/runtime/src/subscription_service.rs`（只删/标注死代码）、`docs/acceptance/quota-recovery-gate2.md`。
- 由本任务独占：上述文件的修改。运行期间不派其他任务改这些文件。
- 不能碰：工作区已有未提交改动必须原样保留，禁止 stash/reset/checkout --；不改 `docs/mockups/quota-recovery-one-click.html`；不改真实档位表/账号配置；不打包、不安装、不提交、不发布、不加依赖。
- 不做：每卡单独覆盖（“只改这张卡”）；请求期 502 横幅；Codex 卡片；终端内 `/model` 语义。

### 顺带修正（第一关遗留的小问题）

1. `subscription_service.rs` 的 `prepare_model_target` 现在是死代码（cargo 警告）。确认没有调用后删除，或加 `#[allow(dead_code)]` 并说明保留原因；不要留裸警告。
2. `host.rs` 的 `CommitClaudeQuotaRecovery` 在角色保存后，如果 `accepted=false` 或 `session_workspace` 取不到，会 `continue`：既不给客户端回包，也不清理 `quota_applies`，卡片会一直卡在“正在切换”。补上：清理 `quota_applies`、回 `applyClaudeQuotaRecoveryResult` 错误（如“卡片状态已变化，请重新选择”），并加测试覆盖。
3. 检查 `quota_applies` 在所有失败分支都能清理（读失败、保存失败、重试未启动、卡片关闭）。

## 必须先问的地方

- 如果现有横幅/卡片结构无法在不改交互的前提下内嵌选择面板，或会破坏终端恢复的隐藏逻辑。
- 如果需要新增持久化状态、数据库迁移或改第一关接口字段。
- 如果自动重试与现有 `RetryProviderRestore` 的 pending 看门狗冲突，需要改运行时。
- 如果需要改动卡片以外的全局布局或焦点系统。

## 失败与边界情况

- `providerRestoreIssue` 缺失/旧会话：现有横幅，不显示新面板。
- `applyAllowed=false`：不显示换账号，保留立即重试和新开。
- 没有可用账号：面板只读展示，底部给 `没有可用账号，请打开设置`（可打开现有设置入口）；不执行 Apply。
- 读取选项失败/超时：面板显示错误 + 重试。
- Apply 失败：显示错误，卡片仍 failed；不关闭面板。
- Apply 成功但重试失败：graph 更新为新的 issue；重新渲染，倒计时重新武装。
- 到点自动重试仍失败：不循环，显示 `已到恢复时间`，保留手动重试。
- 卡片在面板打开时被关闭/切走：取消 ticker 和 pending，不崩。
- 多张卡同时有倒计时：每个卡独立；ticker 不抢焦点、不阻塞输入。
- 时间字段无效：不显示倒计时，只保留手动操作。
- 英文/中文、浅色/深色皮肤、窄卡宽度、reduce-motion 都要正常。

## 关卡与交付物

本关交付：
1. 桌面实现与测试/探针；
2. `docs/acceptance/quota-recovery-gate2.md`：改了哪些文件、实际交互截图（浅色/深色/窄宽/选择面板/成功后）、测试命令与输出摘要、未做项；
3. 回复末尾列“我自己做的决定”，逐条说明。

完成后停下，等我验收；不要打包或安装。

## 验收（校验标准）

必须全部通过：
- `cargo test --manifest-path apps/native/Cargo.toml -p matou-native-desktop` 相关测试/探针全绿；新增探针覆盖：额度横幅文案、无「新开」、倒计时、换账号面板、当前/不可用/推荐/用量、影响说明、Apply 成功/失败、exact 卡无面板且有「新开」、Esc/焦点、窄宽、中英文、reduce-motion。
- 自动重试探针：到点只发一次 `RetryProviderRestore`；同一 retryAt 不循环；新 retryAt 重新武装；手动重试后不重复。
- 第一关的 targeted 测试仍绿：`cargo test ... --test process_contract quota_recovery_changes -- --nocapture`。
- `pnpm check:identifiers` 通过。
- 无新的 cargo 死代码/未使用警告（顺带修正）。
- 工作区原有未提交改动保留；`git diff` 只含本任务相关变化。
- 看实物：探针截图或本地开发版实际打开卡片，确认横幅不截断、面板不遮挡、点击/焦点/倒计时可用。
