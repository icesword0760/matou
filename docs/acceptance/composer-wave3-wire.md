# 第三轮会话菜单与材料回执联调

2026-12-12 · feat/composer-integration · 5220f291 加原有 150 项工作树。macOS 无头 GPUI、私有子进程、实际适配器和本地模拟 CLI。只使用临时目录和合成数据。以下均为自检，交付待验。调试构建仍需桌面和 runtime 双端显式启用 MATOU_COMPOSER_V1=1。正式默认关闭。

## 哪些路径通了

| 编号 | 实际操作与结果 | 证据 |
|---|---|---|
| AC01 | 520×920 无头窗口中，两家从加号选择模型、Esc、从底栏打开再 Esc，取消前后模拟端帧相同。再从底栏点击提交。Claude 先改推理强度，再切到 second-id，旧 high 不再可选，当前 low，可选 low/medium。Codex 先切 other 再选 high，当前可选 medium/high。原卡保留 draft 与焦点。Claude 专用写各一次、三次 get_settings，Codex 两次 thread/settings/update。无正文。 | desktop/src/composer_ipc_test.rs 的 composer_menu_to_private_runtime，日志 final-claude、final-codex。模拟端断言请求字段。仅证明本会话后续配置，未调用推理或验证真实全局配置。 |
| AC02 | Codex 显式 null 可选 low。错误线程显示未确认，回读不同显示不一致。双语未指定不勾选、不成为候选，撤回的旧档位回调、迟到旧目录无效。两家适配器另测缺值、未知值、撤权、错序、假受理。ACP 保留三秒读回与迟到状态更新。跨卡来源替换由 ACP 双私有进程覆盖。重连三组均无旧输入重投。 | final-null、final-foreign、final-mismatch、acp-*、desktop、reconnect、runtime。verified_unset_effort_is_display_only_and_old_effort_expires、only_explicit_null_is_an_unset_effort、empty_settings_reply_is_not_a_result、effort_is_bound_to_the_declared_model_and_requires_both_fields。 |
| AC03 | 真实 worker 对接 ACP 模拟端。无图能力零写，支持时只发一次原图。待答期间回执未完成，回答后送达。错序回复不结算，停止后原图送达且该轮为 Interrupted。断线、错误与超时均未确认。原卡等待时改稿，旧回执不清新文字。切模型后原材料脱敏并阻止旧授权再次绑定，模拟端一次设置、零 prompt。排队撤权及同号换代另在实际适配器与 SDK 写线程测。 | worker_material_receipt、material_owner_wire_receipts、revoke_while_queued_rejects_without_sending_and_unlocks_next_prompt、reconnect_same_session_cannot_inherit_image_capability_or_old_operation。日志 changed、final-targets。 |
| AC04 | Claude 原卡先无授权拒绝，再以固定 PNG 授权、预览、确认、发送，经真实 worker 写入模拟子进程一次。Claude 管道写入只表示本地受理。Codex 原图、混排、追加和重新授权回归通过。DSH 未获附件库与目标能力证据，受检请求继续拒绝。设置在途时旧跨卡入口拒绝，切换沿用既有冻结和草稿保护。 | material_owner_wire_receipts、native_originals_reach_receiver、consecutive_native_originals、checked_materials_revalidate_whole_batch_and_never_replay、checked_compact_cannot_follow_a_reconnected_session、owner::control_tests。未接生产签发方。 |
| AC05 | 运行时库 597 通过，5 项忽略中 3 个编辑回放另跑通过，2 项真实 CLI 按本轮边界不跑。12 组合同 124 通过（含 ACP 自有测试入口 17/17、4/4），桌面专项 114、重连 3、原 12 种 IPC 与新增 5 种 IPC 均通过。 | runtime、desktop、replay、reconnect、base、acp-*、quotes*、body、final-*。最终补充切换保护、旧连接清理和换模型反例后，定点复跑 54 项通过，recheck/logs 下 17 组私有 IPC 再次通过，不重复计数。两包全目标检查、无默认功能 runtime 独立库构建、标识与 git diff --check 通过，见 check、no-default、identifiers、diff。 |

## 接线与证据边界

- 复用原有 ConversationWiring 与 RuntimeBridge 的通用请求及连接代次检查。Catalog 新增可缺省的 reasoning，与模型一并发布。model-value 和 effort-value 使用不同来源与值域。只有已订阅且空闲的 Claude/Codex 才向 worker 请求刷新，加载时合并请求，失败不按帧重试。owner 不等 CLI。两家设置在工作线程上顺序写并读回，先判同一操作结果。ACP 的设置与材料各自关联回执。
- 能否传输与是否授权分开核对。握手、代次、实际提供方、原生会话、授权快照、模型或账号权限失效依次检查。图片在 ACP 写线程发布前再核对撤权。材料等待到 60 秒反馈未确认，单元测试将该时限缩短至 2 秒。超时不停止、不重投。按第二次补验，原连接仍可凭同一请求的有效回执确认收件。无证时继续保留防重，原轮仍可停止。只消费原批次的材料，清正文还要求草稿版本一致。
- 真实目的地、账号路由、逐模型媒体限制、分享许可仍缺证。正式文件选择、拖入、剪贴板、对话分享、DSH 图文仍不开放。ACP 不开放推理档，DSH 不开放运行中设置。未接新权限、付费或在线服务。未验证真实 CLI、系统配置、前台视觉、Windows、实机性能或安装包。矮窗滚动和性能由 D 线验收。材料到模拟端从 owner 或 worker 起测，不代表桌面文件选择器到线上模型已通过。
- 任务 mt-w3-wire-1212 的 logs/red 记录旧 worker 将已排队图片报为 Rejected。ipcred 记录有档位目录却没有第三行。worker2 的四个原材料用例遇到旧模拟端不认识 thread/read 后退出，模拟端现核对线程和 includeTurns=false 再显式回复不支持，legacy 四项复跑通过。未降低既有断言。构建有警告。未增依赖或存储，Cargo.toml 和锁文件的 image 差异属于开工基线。

## 第二次补验

在合入矮窗修复的 163 项未提交工作树上续做。下列日志均在任务 mt-w3-wire-1212 的 logs 中。红测 r2-red6 复现审批超过反馈时限后始终收不到原操作结果，r2-red-ui2 复现桌面丢弃迟到结果。r2-red7 复现第二次设置等待入站事件超时，r2-red-ui 复现改稿和重绘后重复绑定。

- AC06 使用原生 ACP 模拟端。worker_material_receipt 增加同请求号、错误 sessionId 的迟到响应。material_owner_wire_receipts 在两秒首次反馈后才答审批或点停止。分别核对原操作一次送达、停止回执与回复中断、原图只有一次写入、新稿保留、原授权失效。late_material_receipt_settles_once_and_leaves_replaced_tray_alone 覆盖错操作、重复结果、断开连接和替换材料。桌面测试直接注入反馈，未启用真实附件入口。
- 仅保留一条延迟核对记录。派发后丢弃可发送内容，保留原生请求关联的操作身份和回执通道。新连接或下一笔材料取代旧关联。轮次结束不能证明收件。owner 核对原连接范围、草稿代次和原操作，只消费原有的已撤权批次，清文字另需版本相同。桌面只解除匹配的未确认记录，材料视图已变则不清空。
- AC07 在 Codex 私有 IPC 的 recover 场景里，模拟端不答第 2、5 次 thread/read。两次未确认后独立重读，原卡不改稿依次选 other、fake-model、high、low。模拟端逐次核对线程和设置值，四次专用请求，无 turn/start。editing_body_and_repainting_cannot_unlock_the_same_setting_source 覆盖改稿及目录重绘。设置防重要求同一连接内有新的提供方读回来源和更高目录修订。旧回执不据此改为成功。普通草稿、指导和压缩仍按原规则。该新增超时序列用 Codex 验证，Claude 复用同一判断并跑原正反例。

### 第二次离线复测结果

| 范围 | 结果 | 日志 |
|---|---|---|
| AC01、02、07 | 原 17 组与新增 recover 共 18 组无头私有进程联调通过。独立 recover 也通过。 | r2-all-ipc、r2-recover |
| AC03、04、06 | 运行时库 597 项及 12 组合同 124 项通过。补强停止、撤权和解除未决状态的断言后，原卡用例单独再过。 | r2-all-runtime、r2-stop |
| AC02、05、06、07 | 桌面专项 131 项、编辑回放 3 组、重连 3 组、四卡矩阵含负载 17 项通过。矩阵和专项有重叠。 | r2-all-desktop、r2-all-replay、r2-all-reconnect、r2-all-matrix |
| AC05 | 两包全目标检查、无默认功能 runtime 库构建通过，保留构建警告。标识与差异检查通过。 | r2-all-targets、r2-all-nodefault、r2-identifiers、r2-diff |

仍按上文列出的产品边界待验，未运行两个真实 CLI 用例。以下命令可复跑全部场景。只查新增问题时，定义函数后执行 `rt -- worker_material_receipt material_owner_wire_receipts --test-threads=1`、`run -p matou-native-desktop --features conversation-fake --lib -- late_material_receipt editing_body_and_repainting --test-threads=1` 和 `buildrt && MATOU_TEST_PRIMARY_MODEL=recover ipc`。

## 从仓库根复跑

单独重现新场景可在下方定义函数后执行 buildrt、两家菜单循环和 rt -- worker_material_receipt material_owner_wire_receipts --test-threads=1。全批运行时保留回放输入，不能跳过生成步骤。

```sh
set -eu
export CARGO_HOME="$HOME/.cargo" RUSTUP_HOME="$HOME/.rustup"
work=$(mktemp -d /tmp/wXXXXXX)
export HOME="$work/h" TMPDIR="$work/t" MATOU_TEST_EDIT_FRAMES="$work/frames.json" MATOU_DISABLE_LIVE_EGRESS=1 CARGO_NET_OFFLINE=true
mkdir "$HOME" "$TMPDIR"
cd apps/native
run() { cargo --config 'profile.test.package.matou-native-desktop.opt-level=0' --config 'profile.test.package.matou-native-desktop.incremental=true' --config 'profile.test.package.matou-native-runtime.opt-level=0' --config 'profile.test.package.matou-native-runtime.incremental=true' test --offline --locked -j2 "$@"; }
rt() { run -p matou-native-runtime --features conversation-fake --lib "$@"; }
buildrt() { cargo --config 'profile.dev.package.matou-native-runtime.opt-level=0' --config 'profile.dev.package.matou-native-runtime.incremental=true' build --offline --locked -j2 -p matou-native-runtime --features conversation-fake; }
ipc() { MATOU_CONVERSATION_FIXTURES=1 MATOU_TEST_COMPOSER_CLI=1 MATOU_COMPOSER_V1=1 run -p matou-native-desktop --features conversation-fake --lib composer_menu_to_private_runtime -- --ignored --test-threads=1; }
buildrt
run -p matou-native-runtime --features conversation-fake --no-fail-fast --lib --test conversation_host_control_contract --test conversation_worker_contract --test conversation_switch_contract --test protocol_contract --test claude_adapter_contract --test codex_adapter_contract --test antigravity_adapter_contract --test dsh_adapter_contract --test claude_protocol_contract --test codex_protocol_contract --test antigravity_protocol_contract --test dsh_protocol_contract -- --test-threads=1
run -p matou-native-desktop --features conversation-fake --lib -- conversation_input:: rename_input:: conversation_wiring:: conversation_view:: conversation_materials:: --test-threads=1
test -s "$MATOU_TEST_EDIT_FRAMES"
rt -- replay_native_draft_frames replay_repair_frames replay_cross_batch_and_restore_frames --ignored --test-threads=1
run -p matou-native-desktop --features conversation-fake --lib -- normal_child_exit_restarts_but_compatible_hello queued_old_input_paused_before_pipe hello_version_mismatch_blocks --test-threads=1
run -p matou-native-desktop --features conversation-fake --lib -- conversation_view::composer::tests::ux_tests:: --include-ignored --test-threads=1
for mode in claude codex null mismatch foreign recover; do MATOU_TEST_PRIMARY_MODEL=$mode ipc; done
ipc
for mode in ok wrong reject hold late; do MATOU_TEST_ACP_MODEL=$mode ipc; done
MATOU_TEST_QUOTES=1 ipc
for mode in edit first last revoke; do MATOU_TEST_LONG_QUOTES=$mode MATOU_TEST_QUOTES=1 ipc; done
MATOU_TEST_MENU_BODY=1 ipc
cargo check --offline --locked -j2 -p matou-native-runtime -p matou-native-desktop --all-targets --features conversation-fake
cargo --config 'profile.dev.package.matou-native-runtime.opt-level=0' --config 'profile.dev.package.matou-native-runtime.incremental=true' build --offline --locked -j2 -p matou-native-runtime --no-default-features --lib
cd ../..
npm_config_offline=true pnpm check:identifiers
git diff --check
```
