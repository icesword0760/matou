# 会话启动不再被未使用档位的订阅账号阻塞

## 已确认规格（2026-12-06）

- 采用「启动只预热当前档位，其他档位按需准备」；主档位可用时必须能开会话。
- 非主档位账号不可用时：**该次请求直接报错，不自动退回主档位、不静默换模型。**
- 错误提示必须说清：哪个账号、什么原因（额度用尽）、预计恢复时间，并提示可在档位表更换。
- 一期不做：模型菜单里隐藏/降级不可用档位；档位表状态标记可以放到第二期。

## 现状与根因

用户的档位表：opus → DeepSeek，fable → MiniMax，sonnet / haiku → ChatGPT 订阅
（provider `a112e0ab…`，凭据 `codex-…-promax.json`）。

启动准备在 `subscription_service::prepare_session_routes` 里遍历
`ClaudeGatewayProjection::connections()`（`core/src/provider_launch.rs:1040`），把
source、四个档位、web search、compaction 里出现的所有订阅目标全部
`prepare_account`，每个目标最多等 `READY_TIMEOUT`（8 秒）直到凭据 `status == "active"`。

ChatGPT 凭据当前是 `usage_limit_reached`（100%，重置时间 2026-12-10T20:23:41+08:00），
`credential_active` 永远为 false，于是 opus 卡（DeepSeek 可用）也会在
`core`→`Subscription credential is not active` 处失败，提示被翻译成「账号暂时未就绪，请在设置中刷新后重试」。

请求期已经有一套懒加载：`claude_request_gateway::send_subscription` 在目标不在
`SessionSubscriptions.targets` 时，只有 `lazy`（目前仅 compaction 的 OnFirstRequest）才会即时准备，
普通档位直接报 "Subscription target was not prepared"。

## 方案比较

- **方案一（采用）**：启动只准备当前真正会用到的路由，其他档位在首次请求时懒加载；失败只影响该次请求。
  代价是请求期需要按目标缓存与并发去重；风险是切档那一步会中断，但会话不丢。
- 方案二：启动照旧全量探测，但不可用档位不阻塞启动，改为隐藏或降级到主档位。
  需要把「可用性」投射进模型列表，且会静默改变用户选的模型与费用；与用户对模型的明确偏好冲突，排除。
- 方案三：只改错误文案，不动启动逻辑。治标不治本，卡仍打不开；仅作为文案部分的合并项。

## 实现边界

1. **启动准备收窄**：`prepare_session_routes` 只收集
   - 当前 source 连接；
   - 当前档位连接（`launch.assigned_role` / `launch.subscription_role`，按现有优先级）。
   web search、compaction（含 Snapshot）、其余档位一律保留在 gateway 投影中，请求期按需准备。
   依据：用户目标「主档位可用必须能开会话」覆盖辅助路线；Snapshot 压缩在上下文填满后才会用到，不应阻塞开卡。
2. **请求期懒加载**：`send_subscription` 在 `targets` 缺失时统一按需
   `prepare_model_target`（不再区分 `lazy`），准备失败只让该请求返回带原因的 502；
   - 缓存从单个 `lazy_subscription: Mutex<Option<Arc<TargetBinding>>>` 改为按
     `PreparedSubscriptionTarget` 键的 map；
   - 同一目标的并发首请求需要去重，避免重复 enable / pin / disable-other-credentials；
   - 进行中与失败结果都共享（失败结果在投影刷新或凭据事件后失效），避免每个请求重复等满超时；
   - 命中的 binding 若已 `revoked`，不复用，沿用现有「Subscription account changed. Restart this Claude session.」语义；
   - 缓存随 `SessionSubscriptions` 共享：refresh 沿用未变化 target 的 binding，fork 新建自己的缓存。
3. **错误原因升级**：`prepare_account` 读取凭据条目里的结构化字段
   （`status`、`quota`、`next_retry_after`，重置时间也可从 `quota.signals` 的 epoch 字段解析），
   生成具体的 LaunchIssue（账号显示名 + 额度用尽 + 重置时间）；`launch_issue_message` 增加中英文案。
   启动失败（主档位）与请求期失败（非主档位）共用同一文案，不再出现「刷新后重试」的误导说法。
   - 凭据已处于终态（额度用尽 / 需登录 / 已禁用）时立即失败，不等满 `READY_TIMEOUT`；
   - 绝不把上游 `status_message` 原文拼进用户文案，只展示固定原因枚举、清洗后的账号显示名和校验后的时间；
     字段缺失时用固定降级文案。
4. **不改**：`READY_TIMEOUT`、档位表结构、模型菜单内容、订阅设置轮询、压缩懒加载语义、
   凭据启用/禁用策略。

## 边界情况

- 主档位账号不可用：仍按失败处理（这是必须的），但提示具体原因与恢复时间。
- 多个档位同时首次请求：按 target 去重，只准备一次。
- 修改档位表后（现有 refresh 路径重建投影）：懒加载目标以新投影为准；已失效 binding 沿用 revoked 机制。
- 额度恢复后：下一次请求重新准备成功，无需重启会话或重开卡片。
- 路由未启动、断网、版本不匹配：维持现有错误路径与文案。
- 恢复旧会话：按其绑定档位准备，行为与新会话一致。

## 2026-12-06 审查后修正（已裁决）

Codex 审查确认以下问题，均按「主档位可用必须能开会话 / 不静默换模型 / 文案说清额度」裁决：

1. **`GatewayRoutes::refresh` 会重新预热全部档位**（`claude_request_gateway.rs:415-425`）：
   保存档位表后的下一请求仍会把 sonnet/haiku 全量准备。改为 refresh 只重建投影，
   已存在的 target 沿用 binding，缺失的留给请求期准备。
2. **刷新准备失败会保留旧路由**（`claude_request_gateway.rs:506-519`）：账号不可用时，
   请求可能继续发往修改前的模型，形成静默换模型。移除刷新期准备后此路径不再发生；
   投影构建失败保留旧投影属于错误路径，可以保留。
3. **web search 与 Snapshot compaction 仍可能阻塞启动**：已裁决纳入请求期准备（见实现边界 1）。
4. **缓存与撤销**：按 target 缓存必须共享进行中/失败结果；revoked binding 不复用，
   沿用现有「重启会话」语义；refresh/fork 的缓存共享范围见实现边界 2。
5. **终态快速失败**：额度用尽/需登录等终态不再等满 8 秒。
6. **文案数据来源**：额度与重置时间取自凭据条目的结构化字段；不展示上游原文；缺失时固定降级文案。
7. **router 重启后的恢复路径**（`Subscription credential did not recover`）尽量复用同一结构化原因；
   本次至少保证不回归现有行为。

## 验收

- 档位表构造为 opus → 可用账号、sonnet/haiku → 额度耗尽账号：开卡成功、会话可正常对话；
  切到 sonnet 时该次请求失败并显示账号、额度与恢复时间，切回 opus 正常。
- 主档位指向不可用账号：启动失败，提示具体原因，不再出现「请在设置中刷新后重试」。
- 并发首次请求同一档位只准备一次，不重复改凭据开关。
- 压缩懒加载、web search、订阅设置轮询现有测试保持通过。
- macOS 实机验证；Windows 至少跑通相关单元/契约测试（实机不可用时标注待验收）。
