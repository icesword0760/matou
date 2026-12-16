# 原生输入框第三轮扩展 · Antigravity 与 DSH

2026-12-12，feat/wave3-extended，基线 73b0253e 加开工前 136 项现场。仅提供方适配器与离线验证。**两家都不能凭此次实验开放真实账号的图片入口。** 当前树的共享接口仍是旧版，需先合入 B 和下述集成改动。未启动桌面、未访问 Windows、未使用真实会话或模型，未提交。

## AC-01 · Antigravity 图片

- 反例见 red.log。模拟端明确允许图片时旧实现仍返回 false。实际安装的 agy 1.5.30 在 macOS 沙箱禁网、禁派生、空 HOME 下回复 V1、promptCapabilities.image=true。promptCapabilities 仅含 audio、embeddedContext、image，auth 仅有 logout。session/new 返回 -32603，未得到账号、当前模型或媒体限额，未猜测错误原因。见 init2.log 与 tests/fixtures/antigravity-initialize.py。
- 本地锁定的 ACP schema 1.22.0 v1/agent.rs 中 AgentCapabilities.prompt_capabilities 和 PromptCapabilities.image 是连接初始化事实。未发现 V1 标准运行中图片撤回消息。以断开、同号重连改为 false、代次失效验证撤回，不把模型目录刷新误当图片公告。supports_materials() 在当前会话建立后反映协议能力，未连接、已结束、换代或缺声明均关闭。
- 模拟进程经真实适配器、受检操作、Write::blocks、ACP 客户端收到唯一 session/prompt。检查纯图无补字，中文左右锚点之间为原生 image，原始 PNG 内容及 MIME 一致。仅接图片和伴随文字，拒绝首段有效文字起始的斜杠、其他块和未授权形状。缺能力、撤权、过期卡/会话/代次、待答审批、写前换代均无 prompt。SDK 已见审批但适配器尚未轮询时也在写线程拒绝。
- 回执测试覆盖先到的无关请求号、断线、错误会话、远端错误、取消、拒绝生成、未决后换代和重复提交。仅对应请求的有效 PromptResponse 标记送达。取消仍显示轮中断，拒绝生成仍显示轮失败。未使用轮结束事件或本地排队作为送达证明。见 antigravity/adapter/checked_tests/images.rs 及 provider-final.log。

## AC-02 · DSH 附件库

本机 Node v24.13.0，DSH 0.2.2-rc.1。以下位置相对官方安装包 node_modules/@deepseek-ai。dsh-official-bundles/lib/index.js:8 的 sdk 组合为 dsh-base 和 dsh-sdk-app，前者 cordis.patch.yml:146–147 装配 dsh-attachment-local。dsh-sdk-jsonrpc-server/lib/index.js:317–332、467–518 在路由解析后仅回复固定 serverInfo，session/prompt 先取得会话，再把编码图转换为附件引用，最后 followup 并返回 messageId。缺库时用用户图片探测已经太晚。

用隔离 Context、真实 HarnessSdkJsonRpcServer.handleRequest 和 LocalAttachmentStore 对照。模拟路由、已有会话、agent.followup 收件端，无真实模型、账号、历史和网络。两组都返回 deepseek-harness-sdk-runtime 0.0.1。移除库后拒收，零 followup。有库时坏数据拒收，合法图文按顺序一次入队，messageId 和收件一致。直接比较 PNG 原字节失败，库将样本归一为 WebP。再经 readImage 校验引用、完整性、1×1 尺寸及 WebP 格式通过。见 probe3.log、probe-ok.log。初次沙箱限制导致父目录同步失败，复验仅允许读取祖先目录本身，写入限新建测试目录。

默认库单图 50 MiB、批量 20 张和 200 MiB、6400 万像素，支持 PNG/JPEG/WebP/GIF。仅为本次库实例限制。dsh-llm-deepseek/lib/index.js:18–31、1440、2779–2795 显示可替换模型目录与视觉能力检查，默认示例 deepseek-flash 标有 image，无法由本地启动参数 deepseek-chat 推得当前有效模型支持。该组件还含 Files API 上传路径。实连握手无法证明当前账号、存储、视觉路由和接收范围，生产在 execute_checked 取块前拒绝，未新增发送或探测 RPC。

## AC-03 · 控制

| 项目 | 已验证与保留的边界 |
|---|---|
| ACP 模型 | 保留当前来源、唯一 model 选项、值域和真实配置读回。模拟切换、取消未写、错值、撤销、过期、拒绝与迟回均有合同。无真实账号读回。 |
| ACP 推理档、权限、命令 | schema 的 thought_level 或 mode 分类不能授权具体操作。模拟即使公告同值也不能借切模型写入。保留原生单次审批、提问和命令目录全量替换。缺少命令独占执行及业务回执，未新增命令执行。 |
| DSH | 保持初始化模型和可选推理档语义。模拟运行中改模型、改权限、受检压缩均拒绝，完整日志无额外请求。现有低层 query 合同仍在，未接到受检命令。无运行中模型或推理档读回、原子权限更新和命令专用入口。参见 docs/research/dsh/2026-12-12/sdk/report.md。 |

## AC-04 · 集成与复跑

1. B 的 CheckedAction::NativeMaterials、CheckedOperation::material_blocks(&live) 及仅测试 fixture_write 是编译前提。应按 owner 来源、实际身份和绑定 Write 复核，包括 Write 自身代次。当前独立构建副本只模拟接口、check_target 与 Write::blocks，B 增加的 Write.meta 代次比对由集成复验。A 需核实用户、工作区、账号、模型、接收策略及限额。缺证不签发授权。
2. worker.rs 目前在启动前缓存 supports_materials。改在启动/恢复成功后、变更时按当前连接采样，失联清除。不要把协议能力直接当授权。保留现有 controller 对空闲、身份和待答的检查。
3. 在 Adapter 增加 material_result(&self, op: &CheckedOperation) -> Option<crate::protocol::OperationOutcome>，默认 None。Antigravity 的 trait 实现转发到 AntigravityAdapter::material_result(self, op)。controller 先比当前身份，不同即 Unknown。worker.rs dispatch_request 内仅当前 Antigravity、NativeMaterials、同 op_id 和连接的 Ok(ack) 且 !ack.accepted() 进入异步等待。**现有 Ok(_) => Rejected 会误报，必须在开放前补分支。** 持续 poll 并允许审批和停止，None 等待，写前明确拒绝 Rejected，送达 Accepted，断线、超时、换代、无有效回执 Unknown，不自动重投。适配器只保留本连接最近一次材料请求，下一次分派前结算上一笔。由共享操作账本跨请求防重，按原 op、草稿及附件版本消费，迟回不得清新稿。此等待和消费路径未在本线改动或验收。
4. DSH 维持单 SDK，无新增 resume、排队唤醒或写入者。沿用 docs/research/dsh/2026-12-12/extension-storage/report.md 的换源、模型覆盖和停后队列反例，本轮未重跑破坏性恢复实验。

相对现场改动在 apps/native/runtime 下。src/conversation/antigravity 的 adapter.rs、interactions.rs、adapter/materials.rs、adapter/checked_tests.rs、adapter/checked_tests/images.rs，src/conversation/dsh 的 adapter.rs、checked_tests.rs，tests/fixtures 的 composer-acp.cjs、antigravity-initialize.py、dsh/image-probe.{mjs,sh}。另有本文和手册要求的根目录问题.md。未改共享源码。构建副本在忽略目录 apps/native/target/w3c/native，映射本树，只有 adapter/checked.rs、codex/adapter.rs、owner/materials.rs 在副本模拟 B。独立差异 b-interface.patch 与运行日志均在 ~/.claude/agent-foreman/runs/mt-w3-extended-1212/logs。

本机从仓库根复跑，前两项需要原安装组件和 macOS 沙箱。后两项使用保留的本机测试包装，指向独立 target 和测试 HOME/TMPDIR。合入 B 后在 apps/native 下用新建短路径空 HOME、TMPDIR，保留原 CARGO_HOME、RUSTUP_HOME，指定独立 CARGO_TARGET_DIR，以 cargo test --offline --locked -j2 -p matou-native-runtime --features conversation-fake 替换包装。

```sh
python3 apps/native/runtime/tests/fixtures/antigravity-initialize.py
sh apps/native/runtime/tests/fixtures/dsh/image-probe.sh
sh apps/native/target/w3c/test --lib -- conversation::antigravity:: conversation::dsh:: --test-threads=2
sh apps/native/target/w3c/test --test antigravity_adapter_contract --test antigravity_protocol_contract --test dsh_adapter_contract --test dsh_protocol_contract -- --test-threads=1
```

### 本轮结果

- regression.log 在补充错序、拒绝生成、写前换代和调整首段文字判断前运行。运行时库 578 通过，3 项桌面编辑帧回放因缺少输入而按原标记忽略。Antigravity 适配器 17、协议 4，DSH 适配器 17、协议 3 全通过。涵盖文字、模型、停止、恢复身份、权限和提问。有编译警告。
- provider-final.log 对最终源码复跑两家定点 27 项全通过，包括上述新增场景。与前一轮有重叠，不累计。git diff --check 对相关受控路径通过。保留最初的编译失败 provider1.log，原因是测试撤权闭包借用已移动身份，已改为借用调用方身份。

## 第二轮返工 · AC-05 排队后撤权

同一分支、同一连接和会话代次。测试截住真实 BridgeCommand::Materials，让受检图文排队后再撤销授权，最后交还原写线程。改前模拟对端收到 1 条图文，预期为 0（ac05-red.log）。改后收到 0 条，原操作为 Rejected。轮询 MaterialNotSent 后 prompt_pending 清除，同一连接随后仅收到 1 条 continue 文字，无图片。成功、取消、断线、错会话和远端错误的对照组均等到对端已记录请求才撤权，原有效回复仍为 Accepted，已发布但无法确认的仍为 Unknown，不重新投递。

### 接线增量

- 相对第一轮，仅变更 antigravity/adapter/materials.rs、antigravity/adapter/checked_tests/images.rs、owner/materials.rs 末尾独立 impl Write 和本文。第一轮“未改共享源码”仅指当时。owner 增量单列在同一任务 logs/ac05-owner.patch。B 的 CheckedOperation.material 已为 pub(crate)，无需再改 checked.rs。之前的 B 接口及异步回执接线要求不变。
- Write::grant_is_current() 在 op.material_blocks 前取得授权槽与当前 Facts 的弱引用，不持有来源内容。生成块后核对原快照，再把检查闭包放进 MaterialPrompt。publish 在 prepare_request 后、on_receiving_result 前检查同一快照。只用 try_lock 和实例比较，不读文件、不解码、不等待锁。锁忙、失效或替换均按明确未发处理。原生提交后不再因授权变化改写结果。A 更新授权需继续使用 Arc::make_mut 或新实例，不能把旧 Arc 重新装回。当前方案只覆盖交给 SDK 之前的本地排队。
- ac05-green.log 为原 27 项加 1 项全部通过。ac05-contracts.log 为 Antigravity 17+4、DSH 17+3 全通过。复跑沿用上方两条 Rust 命令，单独复现用 `sh apps/native/target/w3c/test --lib revoke_while_queued`。本轮未重复运行没有改动的 DSH 官方组件实验，未做真实账号、桌面或 Windows 验收。
- 补充对照见 ac05-cow-fixture.patch、ac05-cow.log。仅在独立副本把 fixture_write 的撤权闭包换为写时复制清空 MIME 列表再恢复同值，复跑同一队列用例通过。排队中 Facts 强引用数为 1，旧弱引用已不能升级，恢复同值没有复活旧请求。实验后已恢复原夹具。
