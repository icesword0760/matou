# 会话输入第一阶段：准入与交接 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让四家模拟会话在不开真实模型的情况下验证目录隔离、手打与菜单一致、来源保护、结果归属和交接放行；不开放未证实的真实动作。

**Architecture:** 保留单卡所有者、现有适配器和工作线程。共享纯解析器只决定意图，所有者校验身份与版本，线程再次校验并只执行一条路径。先用失败反例约束，再接逐家有证据的能力。

**Tech Stack:** Rust 2024、现有 serde 与 mpsc、GPUI、Cargo 离线合同和合成的 provider 子进程。

**Spec:** [产品 v1.1](../specs/2026-12-12-conversation-composer-design.md) · [技术设计](../../design/conversation-composer-technical.md)

## Global Constraints

- 这是待实施计划，不是本轮临时探针的验收记录。当前只授权设计和关键验证；产品实施、安装、真实账号及服务调用不在本轮授权内。
- 目录按卡、原生 ID、提供方、工作目录、路由、连接与版本隔离。禁止第二写入者、自动换 ID、模拟按键、静默扩权和未知命令退成普通消息。
- 保持文字上限 64 KiB。旧协议不能提交富草稿。仅本地与夹具验证，不触碰真实配置和会话。无新增依赖、长期存储或常驻进程。
- 下文路径相对于 `apps/native`；执行时先确认工作树、基线和所有未提交文件。命令在 `apps/native` 执行，命名门禁在仓库根执行。每个任务独立评审；提交须有授权，且只暂存该任务的文件，不全选。
- 仅覆盖 P §8 第一阶段。日常菜单、文件/图片传输、跨会话分享、完整控制和反馈等须在本阶段的接口门槛通过后另列实施计划，不以占位控件验收。此阶段不改正式输入交互。

## Review Focus

1. 同名技能重装或切目录，旧请求更晚返回，不能换来源（任务 1）。
2. 关菜单手输、输入法合成、跨卡拼接和尾随参数不能绕过准入（任务 2）。
3. 先有完成事件再有受理，或旧回执晚于新草稿，不得降级或误清（任务 3）。
4. 已选命令在发送前被撤销，不允许调用任何普通消息通道；合法对照必须真的分派（任务 4）。
5. 同 ID 但权限变宽、队列或目标未静止，不能开放目标写权（任务 5）。

---

### Task 1: 可撤销的目录快照

**Files:** 新建 `runtime/src/conversation/composer/{mod,catalog}.rs`，修改 `runtime/src/conversation/mod.rs`；在 `catalog.rs` 内联单测。

**Interfaces:** `Catalog::apply(&mut self, update: CatalogUpdate) -> bool`，`Catalog::resolve(&self, selected: &Selection) -> Result<&Entry, Reject>`。`CatalogUpdate` 含作用域、来源、请求序号、状态、条目；`Selection` 绑定作用域、目录版本、动作 ID 和来源标记。内部用 `ProviderId`，不以翻译后标签为键。

- [ ] 写 `late_catalog_cannot_replace_project`：A 请求后切 B，A 晚回 `assert!(!catalog.apply(late_a))`；B 同名技能 `assert!(matches!(catalog.resolve(&old_a), Err(Reject::Stale)))`。另测已报空不等于加载失败、同路径重装但版本变化拒绝、无身份且歧义拒绝。
- [ ] 运行 `cargo test --locked --offline -p matou-native-runtime --lib composer::catalog`，先确认缺接口或行为失败。
- [ ] 实现每来源最新请求号、作用域替换、按来源 ID 做选择匹配。来源未声明稳定身份时只允许解析可证明唯一的动作，不自动按名补救。
- [ ] 复跑上述命令，预期所有新增测试均执行并通过；核查无账号或路径明文日志。独立审阅后按提交规则收口。

### Task 2: 统一提交判断与兼容入口

**Files:** 新建 `runtime/src/conversation/composer/resolve.rs`；修改同目录 `mod.rs`、`runtime/src/protocol.rs`、`runtime/src/bin/matou-native-runtime.rs`、`desktop/src/runtime_bridge.rs`、`runtime/src/owner.rs` 的 `SubmitDraft` 和 `conversation_cross_send`；测试 `runtime/src/protocol.rs` 内联用例、`runtime/tests/conversation_host_control_contract.rs`。

**Interfaces:** `resolve(input: &SubmitContext<'_>, catalog: &Catalog) -> Decision`，`Decision::{Present, Confirm, Execute, Reject}`。输入包含正文、可选 Selection、材料摘要、草稿身份、来源（桌面或跨卡）、组合态和预期轮次。仅界面发起的受检选择可提供确认令牌；旧接口不接受任意动作名调用。先限定夹具协商，不把新增消息发送给旧端。

- [ ] 写 `hello_features_are_mutual`：用旧 Hello 和带 `features` 的新 Hello 双向 JSON 解码，`assert!(!negotiated(old, new).composer_v1)`，反向同样为假，两端都声明才为真。版本不符拒绝，重连清零。
- [ ] 写 `typed_and_picked_share_route`：`assert_eq!(resolve(&typed, &catalog), resolve(&picked, &catalog))`，覆盖选择器和真实控制；对四家分别断言带尾文压缩是摘要、拒绝或需确认，禁止误排新任务。
- [ ] 写 `cross_append_cannot_execute_control` 和 `composing_never_dispatches`：拼接出控制指令、空正文但带附件、IME 回车、旧选择复用均检查 `assert_eq!(wire.writes(), 0)`；普通邮件、代码路径和普通文字有正向对照。
- [ ] 跑 `cargo test --offline --locked -p matou-native-runtime --features conversation-fake --lib --test conversation_host_control_contract`，记录首次预期失败。
- [ ] 在 `runtime/src/protocol.rs` 实现 `negotiated(local: Features, remote: Features) -> Features`，Features 为含 `composer_v1: bool` 的可缺省结构，互取交集。接入两端 Hello，其他消息严格由握手结果控制。运行 `cargo check --locked --offline -p matou-native-desktop -p matou-native-runtime --all-targets` 检查所有构造方和匹配分支。
- [ ] 实现纯解析与权限边界，所有者统一校验、保留原文和消费范围，禁止用已有 `Worker` 枚举绕过受检入口。对旧端仅处理原文本，富操作显式拒绝。
- [ ] 复跑并核实新用例名称、拒绝原因和出站计数；检查原有跨卡普通文字与幂等投递不变。独立审阅后按提交规则收口。

### Task 3: 业务结果与草稿版本

**Files:** 新建 `runtime/src/conversation/composer/operation.rs`；修改 `composer/mod.rs`、`runtime/src/conversation/{worker,controller}.rs`、`runtime/src/owner.rs`、`runtime/src/protocol.rs`；测试 `runtime/tests/conversation_worker_contract.rs` 及内联测试。

**Interfaces:** `Operation::observe(&mut self, fact: &OperationFact) -> Progress`，`Operation::can_consume(&self, current: &ConversationDraft) -> bool`。操作绑定 op_id、作用域、源草稿 generation/version、消费范围、预期事实与原生关联 ID。`Progress` 按技术设计 §4.3，独立于 `SendReceipt`。

- [ ] 写 `completed_before_ack_is_terminal`：`assert_eq!(op.observe(&done), Progress::Applied)`，晚到受理仍 `Applied`。只有 accepted 不能 Applied；无历史、失败、未知三者不得相互替换。
- [ ] 写 `new_generation_same_version_preserves_text`：`assert!(!op.can_consume(&other_generation))`；再验新版本、无关请求、超时后重复提交均不重发，旧确认不清新稿。
- [ ] 跑 `cargo test --offline --locked -p matou-native-runtime --features conversation-fake --lib --test conversation_worker_contract`，先确认新增断言能捕获错误行为。
- [ ] 写前登记操作，沿用工作线程受检通道，在提交前处理待答与连接变动，按业务事实结算。旧协议普通消息保持既有投递反馈；控制操作不能用通用轮结束代替业务结果。
- [ ] 同命令复测；对照实际写入帧及草稿，不能只看状态文字。独立审阅后按提交规则收口。

### Task 4: 四家可执行能力的最小闭环

**Files:** `runtime/src/conversation/adapter.rs`、`runtime/src/conversation/{claude,codex,antigravity,dsh}/adapter.rs`、`runtime/src/conversation/antigravity/session.rs`；对应 `runtime/tests/{claude,codex,antigravity,dsh}_adapter_contract.rs` 与 `runtime/tests/fixtures/` 中使用的合成进程。

**Interfaces:** 在 `Adapter` 增加默认拒绝的 `fn execute_checked(&mut self, op: &CheckedOperation) -> Result<DispatchAck, AdapterError>`；`CheckedOperation` 由任务 2 的 Execute 结果经任务 3 的最后检查生成，不开放反序列化构造；`DispatchAck` 只含操作关联和接受情况，实际结果经 OperationFact 返回。目录输出用任务 1 的 CatalogUpdate。

- [ ] 增加四组录帧测试：Claude 限定名、覆盖及撤销；Codex 选择 B 项目同名技能 `assert_eq!(skill["path"], expected_b)`；反重力新公告替换旧项；DSH 裸权限、非法尾文或处理器撤销时 `assert_eq!(wire.prompt_count(), 0)` 且不调用不安全 query。加允许的合成对照 `assert_eq!(wire.control_count(), 1)`，不能靠全拒绝通过。
- [ ] 运行 `cargo test --offline --locked -p matou-native-runtime --features conversation-fake --test claude_adapter_contract --test codex_adapter_contract --test antigravity_adapter_contract --test dsh_adapter_contract`，先复现丢失身份、缺请求或错误回落。
- [ ] 分家构造可证明的请求，未获稳定承诺的动作返回 Unsupported 并保稿。能力选择从当前连接取；目录刷新失败不能让旧按钮继续可执行。不要启动新的 SDK、ACP 或终端进程来凑齐能力。
- [ ] 复跑并逐帧核对目标、动作与实际结果。合成正例和真实可开放项分列。独立审阅后按提交规则收口。

### Task 5: 交接预检和目标写入放行

**Files:** 新建 `runtime/src/conversation/composer/handoff.rs`；修改同目录 `mod.rs`、`runtime/src/{host,owner}.rs`、`runtime/src/conversation/{launch,switching,controller,worker,owner_switch,terminal_relaunch}.rs`；测试 `runtime/tests/{conversation_switch,session_controller,conversation_e2e,terminal_relaunch}_contract.rs`。

**Interfaces:** `preflight(source: &HandoffSnapshot, target: &LaunchGuarantees) -> Gate`、`admit_target(expected: &HandoffSnapshot, observed: &HandoffSnapshot) -> Gate`；`Gate::{Allow, Confirm, Block}`。快照按技术设计 §7；比较权限必须按维度，不把不同审批者折成整数高低。

- [ ] 写 `same_id_is_not_permission_proof`：`assert_eq!(admit_target(&readonly, &wider), Gate::Block)`，未知、不可比、不同路由同样阻断；已知更严或模型改变要求 Confirm，空闲同配置 Allow。
- [ ] 写 `queue_goal_change_invalidates_confirmation`：旧 nonce、暂停失败、两条队列中一条撤回未知、停止超时均 `assert_eq!(target.writes(), 0)`；目标会自动开工时 `assert_eq!(source.stop_count(), 0)`。另验已撤回草稿顺序和已有无记录空卡。
- [ ] 写 `saved_id_missing_history_never_grants_fresh_writes` 和 `actual_launch_must_match_preflight`：保留缺历史可显示的基线，新增有旧身份但无恢复证明 `assert_eq!(target.writes(), 0)`，已证实原会话但仅回放缺口允许继续。预检后替换为旧模型或更宽权限时 `assert_eq!(target.starts(), 0)`，覆盖实际 host 准备而非只测参数函数。
- [ ] 运行 `cargo test --offline --locked -p matou-native-runtime --features conversation-fake --test conversation_switch_contract --test session_controller_contract --test conversation_e2e_contract --test terminal_relaunch_contract`，确认错误实现会在预检或提交断言失败。
- [ ] 在 `handoff.rs` 实现 `verify_launch(ticket: &VerifiedLaunch, actual: &LaunchGuarantees) -> Gate`。按技术设计 §7.1 将一次性票据交给实际启动端，改变后作废；Inspect、Retry、重启和手动切换按同一身份分类。
- [ ] 扩充 SwitchActivity 快照与 nonce，分别在释放旧端前及 `commit_switch` 前校验。写入许可覆盖键盘与跨卡通道；不能保证目标静默时禁止先启动再探测。失败按原有清理/回滚路径处理。
- [ ] 复跑并核对进程启动、写入及回滚次数；依次回归任务 1–4 和 `pnpm check:identifiers`。记录实际用例数、跳过项、退出码和未验范围。独立审阅后按提交规则收口。

**退出条件：** 五组合同通过只代表架构基础可进入下一步。按 P §8 分家保留真实目录、身份、媒体、权限、业务回执和两平台交互的待验项；没有证据的操作不开放。任何真实状态变更、长期存储扩展及成本性验证另行确认。
