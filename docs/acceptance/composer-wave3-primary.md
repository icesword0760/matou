# 原生会话输入 · Claude 与 Codex 协议验收

2026-12-12，mt-w3-primary-1212，feat/wave3-primary。对照输入设计 v1.1、技术稿、三轮集成记录和扩展存储调查。验收范围是本地适配器。没有启动桌面、登录、调用线上推理、访问真实记录、改全局配置或测试 Windows。

## 还缺什么

- worker 当前只为 Antigravity 发布模型快照和查询结果，对其余已受理的操作直接回 Accepted。集成时须在这个分支之前单独处理两家的模型和档位。新方法只在工作线程按需调用，不能在 owner 上等待，也不能把受理当成功。桌面、共享协议、worker 和真实授权签发不在本线。
- Claude 支持编码图片和 PDF，仅代表传输路径存在。未验证线上解析、PDF 语义有效性或目标账号的限制。初始化目录没有可靠的每模型 MIME、数量、字节上限与字面文本保证。Codex 的 Model.inputModalities 也不含完整限制。owner 必须同时有目标账号、工作区、路由、材料读权及当前限制才能签发。模型、账号或线路变化须撤销旧授权。没有这些事实就关闭入口。未启用通用附件或降级成路径。
- 两家模型读回都代表同一会话后续使用的配置。没有发起模型回合，无法证明某次推理实际使用的模型、费用、速度或线上可用性。设置请求已写出但回执丢失时不可自动重试。若回执已受理但读回 Unknown，需重新取当前状态。
- 原有历史适配器的普通发送、旧 setter 和 list_commands 仍供原调用方使用。后两者不能作为新入口的授权或完成依据。未增加存储、依赖、运行时 LLM 请求或重启流程。

## AC-01 · 整条材料

反例为原 ClaudeAdapter.supports_materials() 返回 false，普通 send 拒绝附件。现在共用 CheckedOperation::materials 和 NativeMaterials。调用 material_blocks(live) 先核对操作与真实连接及 owner 来源，再核对 Write 内部的提供方、卡、会话与代次，最后 Tray::write 生成的 Write 在当前授权下重新准备整批材料。sequence 只标识帧。Claude 将数组写入一条 user.message.content，保持 parent_tool_use_id=null 与 session_id。入队后结果不明返回 delivery_unknown，并防同一连接重放。管道写入仅表示受理，不生成虚构的远端 ID。

本地类型依据为已装 claude-agent-sdk 0.2.117 的 sdk.d.ts 中 SDKUserMessage.message → MessageParam，以及同目录相邻 sdk/resources/messages/messages.d.ts 的 ContentBlockParam、ImageBlockParam、DocumentBlockParam、Base64ImageSource、Base64PDFSource。版本不同于本机 CLI，类型与模拟帧不能证明真实服务已解析。

模拟 CLI 用 checked_materials_revalidate_whole_batch_and_never_replay 通过真实 Tray、授权快照和管道。子进程检查前文、PNG、后文、PDF 的顺序和解码字节，父进程比对全部原件。撤权、缺少 PDF 类型、跨卡、跨会话、跨提供方和旧代次均零投递。正常一帧，轮次结束后重放仍共一帧。PDF 是短签名样本。另跑原有 Codex 材料撤权及混排用例。

## AC-02 · Codex 当前线程

反例为原适配器调用 refresh_catalogs 仅保留 ID，dyn Adapter.model_options() 为空。本机 0.169.1 执行 codex app-server generate-ts --experimental，证据位于生成目录 v2 的 Model、ReasoningEffortOption、ThreadSettingsUpdateParams、ThreadSettingsUpdateResponse、ThreadSettingsUpdatedNotification、ThreadReadParams、Thread 及 ThreadStatus。实际握手已协商 experimentalApi。

- 按需分页取 model/list，隐藏未公告、隐藏项及不安全选项。thread/read 禁用历史，核对活动线程 ID、idle 和握手 modelProvider。只有显式 reasoningEffort=null 转为 current 空串，集成显示「未指定 / Not set」，不勾任何档位。空串不可写，缺字段、错类型和未知档位不能伪装成未指定。
- 选择模型时按该行支持范围使用其声明的默认档，选择档位时绑定原模型。thread/settings/update 只写 threadId、model 和 effort，随后单独 thread/read 验证两项。空对象回复仅表示受理。实测 thread/settings/updated 可在回执之前或之后，若与查询相撞只补读一次，不重写。切换后撤除旧启动参数覆盖，避免下一条普通消息改回旧模型。
- 离线原始协议用临时线程读到初始空档，随后同线程两次读回分别匹配新模型和另一档位。模拟 settings_are_scoped_correlated_and_do_not_send_the_draft、empty_settings_reply_is_not_a_result、only_explicit_null_is_an_unset_effort 覆盖取消不派发、非法选项、旧来源、同值、空档、账号变更、错误线程、拒绝、读回不符、乱序及下一条普通消息的实际参数。没有桌面取消事件测试。

### 账号边界

本机 GetAccountParams、GetAccountResponse、WorkspaceRouting、AccountUpdatedNotification 和 Thread 表明 account/read 可返回可空 userId、工作区 ID、后端来源及路由策略。CodexAdapter::read_account_identity 仅按需用 refreshToken=false 取 ChatGPT 候选字段，不保留 email、显示名或原始回复。握手缓冲先排空，变更与读取相撞丢弃，后续 account/updated、再次读取及断线令旧候选失效。工作线程须先处理通知再调用 account_candidate_current。模拟 account_metadata_ignores_display_names_and_expires_on_change 验证缺字段、在途变更、事后失效及关停。

Thread 没有绑定的用户和工作区 ID。候选字段、同名、代理或路由覆盖都不能证明目标线程身份，不能据此发证。Claude 初始化的 AccountInfo 也没有足够的稳定线程绑定。未向真实 CLI 发账号查询，未请求令牌。

## AC-03 · Claude 控制与两家目录

本机 Claude 2.1.346 空 HOME、禁网、bare、无会话持久化。原始 stream-json 中 initialize.models 含 value、resolvedModel、supportsEffort、supportedEffortLevels。并发发送 set_model 和 get_settings 时查询可能先回。实现先等待同 request_id 的 set_model，再发 get_settings，仅取 applied.model 与 applied.effort。别名按 resolvedModel 去重，模型名或来源不符拒绝，旧端无读回能力不发布菜单。对同一模型的档位公告冲突时隐藏。apply_flag_settings 只传 settings.effortLevel，回读必须模型未变且档位相符。本机 SDK 的 applyFlagSettings 描述了按顶层键合并，未传权限及任意配置。模拟 resolved_model_requires_sequential_settings_readback 和 effort_is_bound_to_the_declared_model_and_requires_both_fields 校验错误回执、拒绝、字段缺失、旧选择、模型漂移及不生效。

- Claude 的 current_permission_mode 和 set_permission_mode 回传 mode 已在隔离进程验证。单独的模式名不足以确认有效写入目录、审批规则及放宽确认，未开放权限入口。历史 setter 不作为受检控制。
- Claude 初始化命令、技能和限定名不能锁定具体来源版本，也没有已证的未匹配零普通回合入口。拒绝将同名命令、未知斜杠或压缩文字发去试错。见 commands_never_authorize_model_or_user_frames。
- Codex SkillMetadata 和 UserInput.skill 只有名称、路径等，没有执行时版本锁。skills/list 和 skills/changed 继续支持目录及失效，生产 locked_version 为空，拒绝执行。见 same_name_requires_a_unique_locked_copy_and_matching_text 与 duplicate_or_revoked_target_does_not_write。原有压缩只受理，自动压缩不能当作点击结果。指导和中断继续绑定当前轮。review/start 虽有专用方法，但当前闭合动作和共享协议没有审查目标选择、结果归属及回执，未新增入口。

## AC-04 · 集成接点

以下是工作线程内的调用顺序示意。批准请求、草稿版本、防重及身份仍由原有流程复核。取消只关闭选择器，不能调用执行方法。

```rust
adapter.refresh_model_options()?;
let models = adapter.model_options();
let levels = adapter.reasoning_options();
// 只接收当前来源内的选择，在执行前重新核对卡、代次与轮次状态。
let op = CheckedOperation::model(live, operation_id, &selected_menu, value);
let ack = adapter.execute_checked(&op)?;
let outcome = adapter.model_result(&op);
// 核对 ack.op_id、accepted、outcome 后再显示结果并重新发布两张菜单。
```

refresh_model_options 默认拒绝且不写。两家分别使用 model 和 effort，来源绑定每次查询，切模型后旧档位失效。两家控制在 execute_checked 内同步读回，model_result 应在同工作线程立即消费。新的查询或失效通知可能撤销旧结果。材料由 CheckedOperation::materials(live, operation_id, write) 派发，提供方必须用独立取得的真实连接调用 op.material_blocks(&live)，不能直接传外部数组。

## 现场增量和复跑

本次涉及 apps/native/runtime/src/conversation 下的 adapter.rs、adapter/checked.rs、claude/{adapter,protocol,models,checked_tests}.rs、codex/{adapter,mod,models,checked_tests}.rs，及 runtime/tests/fixtures 下两家的 fake-claude.cjs 和 fake-codex.cjs。两份 models.rs 为新增。另有本报告与协作提问文件 问题.md。原现场以开工 git status --short -uall 的 136 项为准，不以整个分支相对 HEAD 的差异作为本次增量。

**单列给集成**。按发起方答复 2、3 和后续留言，仅在 runtime/src/owner/materials.rs 末尾增加测试专用 fixture_write（复用 Tray::write 并返回撤权闭包）和生产 Write::matches_connection。与 A 的 workspace 变更一起合并。未改此前行。

以下在本树根目录的子 shell 运行。两个 ignored 实机测试要求 macOS sandbox-exec 和本机相同的 CLI，分别用新临时目录，不继承进程环境。仅把下列具体用例带入 --include-ignored。生成类型如需复核，在同一隔离环境中执行 codex app-server generate-ts --experimental --out "$CARGO_TARGET_DIR/types"。

```sh
(
  node_modules_dir="$(dirname "$(command -v codex)")/../lib/node_modules"
  export MATOU_TEST_CODEX_BIN="$(find "$node_modules_dir/@openai/codex" -type f -name codex | head -1)"
  export MATOU_TEST_CLAUDE_BIN="$(command -v claude)"
  export CARGO_HOME="$HOME/.cargo" RUSTUP_HOME="$HOME/.rustup"
  export CARGO_TARGET_DIR="$PWD/apps/native/target/w3b"
  export HOME="$(mktemp -d /tmp/bh.XXXXXX)" TMPDIR="$(mktemp -d /tmp/bt.XXXXXX)"
  cargo test --manifest-path apps/native/Cargo.toml --offline --locked -j2 -p matou-native-runtime --lib -- \
    --include-ignored conversation::claude:: conversation::codex:: conversation::adapter:: material_owner
  cargo test --manifest-path apps/native/Cargo.toml --offline --locked -j2 -p matou-native-runtime --no-fail-fast \
    --test claude_adapter_contract --test claude_protocol_contract \
    --test codex_adapter_contract --test codex_protocol_contract --test conversation_worker_contract
)
```

## 最终记录

基于 5220f291 加开工现场和本线增量。macOS 实际安装的两家命令行程序经真实适配器和禁网沙箱运行。offline_installed_codex_settings 从当前目录选择另一模型和另一有效档位，二者均在同一线程读回匹配。offline_installed_claude_settings 在一张卡选另一推理档、再切另一模型，逐次核对 applied。相同隔离配置目录下第二个并存进程重查档位不变，settings.json 比较不变，重新启动的第三个进程仍为原档。没有验证真实登录和普通前台操作。

最终定点库测试 47 项通过，含上述两个显式启用的隔离实机测试。另五组合同全部通过，分别为 Claude 适配器 18、协议 4，Codex 适配器 18、协议 3，worker 8，共 51。原 worker 合同证明既有回归范围，不含新增目录接线。首次合同运行中新增模拟场景与原 settings 权限场景重名，导致原用例模拟进程退出。将新增的下一轮断言限定在真正执行过设置更新后，原权限合同不变，复跑通过。构建有既有类型可见性及未使用代码警告。未跑全仓、桌面或发布检查。

本轮运行目录 logs 下 baseline 为开工状态，red 为两项改前失败，effort 为最终 47 项，contracts 为首次合同失败，contracts-recheck 为最终五组合同。生成的完整本机类型保留在本树独立构建目录 apps/native/target/w3b/types，不作为提交内容。
