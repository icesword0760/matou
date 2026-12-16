# 会话卡命令发现与复制 · 本地自检

2026-12-12，feat/composer-integration，5220f291 加开工现场 163 项及本轮未提交改动。自检交付，待验收。仅 macOS 无头 GPUI、私有 runtime、真实 Rust 适配器及本机模拟 CLI，隔离 HOME/TMPDIR，禁在线出口。未访问账号、在线服务、正式应用、Windows 或系统剪贴板。沿用双端调试协商，正式默认关闭。

## 用户能做什么

- 可用模型、档位、压缩仍走原生专用入口。已公告项只在精确搜索时解释，未知词另行提示。无权限的条目不进入搜索。点击、Tab、Enter 不能把说明项选进草稿。仅有名字或路径不能锁定同一版本，本轮没有新增任何外发命令。
- Codex 输入 /review 可看到技能组的 $review，关菜单后提交 /review 只按斜杠身份解析。$model 不打开 /model。技能刷新与设置、材料分开编号，迟到回复不能解除未决设置。Claude 初始化与会话 slash_commands 各按公告投影，ACP 按会话替换，DSH 静态命令不占菜单。
- 在「＋」或按本地化名称精确搜索后选择「复制上一条回复」。不认领 /copy。保留草稿、焦点和材料，写入 API 没有系统成功回执，只显示已请求。实时回复须有同轮起点、完整消息、成功结束和可见正文行。排除中途工具之前的文字、过程组、错误和空消息。
- b23 增加 Codex 重开后的复制。最后一轮须明确完成，最终助手消息的标识及全文与回填的正文行一致，且来源仍是当前卡。缺失、截断、停止、仍在输出或已开始新一轮时不向前找旧答案。该操作不增加模型请求。

## 按契约核对

证据日志位于任务 mt-cmp-catalog-live-1212 的 logs 目录。每次重跑的模拟输入与项目均为临时数据。

| 编号 | 操作与结果 | 证据 |
|---|---|---|
| AC01 | Claude plugin:review、Codex 当前项目和个人同名项、ACP 会话替换、DSH 无公告分别经适配器、worker、owner、私有 IPC 到桌面。Codex 拒绝其他工作目录、禁用、隐藏与不可手调项；两次变更撞首读只追读一次。反复碰撞会停到失败，重连复用相同请求号仍只读新项目。Claude 空公告撤回。 | final-runtime 中 live_catalog_*、all-desktop 中 MODE 各组、green-slash2 同号迟到与换作用域 |
| AC02 | 原 18 组覆盖设置、档位、压缩、忙时指导、材料及恢复。新增 GPUI 到模拟端分别核对已知、未知、来源歧义、尾文和无版本锁，原文保留，禁用项没有通用消息、查询或设置写入。/model 与 $model、/review 与 $review、只有技能、撤回后，分别验证高亮、点击、Enter 和 Tab。原生 /review 同名正例仅为 GPUI 身份测试，没有开放真实审查执行。 | all-desktop、green-slash2、red-slash |
| AC03 | $PATH、路径、邮箱、行内及围栏代码分开验证。慢 skills/list 未答时原卡普通发送一次，审批事件可到达。变更合并和显式重试一共 3 次 skills/list、1 次 model/list；重复读失败状态不再发请求。中文技能与 1002 条合成名称精确过滤、IME、取消、切卡、审批和滚动另测。1002 项只证明本地筛选与布局，不是实装技能数量。 | red-runtime、red-desktop、green1、final-runtime、live-copy-wire、all-desktop、green-slash2 |
| AC04 | 模拟 Codex 生成完整助手回复，在原卡另写草稿，点加号及复制行。替身只收到 visible body，实际模拟进程帧没有新增。另用 GPUI 注入工具、过程、流式增量，核对取消、空态、失败、旧回调、草稿、材料和焦点。测试构建复制路径只写替身。 | red-copy、live-copy-wire、green-slash2、all-desktop 的 slow |
| AC05 | runtime 库 602 过。5 个忽略项中 3 个生成输入后分别回放，另 2 个需实装 CLI，按约定未启用。12 组合同 124 过。重连 3 过，四卡 17 组含 2 组负载，与桌面专项重叠。原 18 组和新增 5 组 IPC 分开计数。全目标检查和无默认功能库构建通过，有既有警告。 | final-runtime、all-runtime 合同段、all-desktop、targets、no-default。补验见下文 |
| AC06 | 两个项目同一会话号，原卡收到空目录后立即输入「下一条」，此时桌面还未处理清稿或回执。倒序注入另一项目的四份目录，模拟端仍仅收 ordinary message。首轮结束、目标撤销后再次主动点击，累计两次且第二条只收到一次。 | r2-red、r2-race2、r2-runtime 中 immediate_edit_is_bound、r2-matrix 中 immediate_edit_survives |

## 跨项目和失败记录

- ACP 新增 replace 用例在两个不同临时工作区分别启动私有进程，模拟 CLI 都给出会话号 s 和命令 new。先验证 old、外会话 private 和仅已知 new 都不发。原卡发一条 ordinary message 后收到空目录并等发送回执，再把另一工作区实际返回的四份目录逆序送入此卡。/new 仍为未知，模拟端只有那条普通消息。迟到跨管道由测试显式注入。two-projects 首次在撤回后未等发送回执，提前改稿收到 DRAFT_VERSION_MISMATCH；two-projects2 按回执顺序通过。此为首轮记录，回执前的变体见第二轮 AC06。
- Codex 首次联调中，macOS 的 /tmp 和 /private/tmp 使夹具按字符串断言工作目录失败。新场景核对真实位置再回显请求目录，运行时继续精确匹配。第二次未获焦看不到重试行，改用真实聚焦编辑事件，ipc-catalog3 通过。后续斜杠补验 red-slash 证明原实现没有显示只读技能，slash-debug 证明恢复稿光标停在开头；模拟 End 后选择，green-slash2 通过。没有放宽执行断言。
- 运行时第一次全库 all-runtime 为 599 过、2 失败、5 忽略。model_router::config::tests::codex_version_probe_uses_launch_path_and_command_override 期望 0.198.0，读到 0.162.1；model_router::tests::concurrent_leases_idle_shutdown_and_busy_previous_port 返回 No such file or directory (os error 2)。未修改路由模块或测试，model-recheck 两项都通过。最终全库 final-runtime 为 602 过、0 失败、5 忽略，增加 1 项目录只读测试。首轮失败根因未确定。
- all-runtime 中两项库失败不影响分列的 12 组合同。Claude 适配器 18、协议 4；Codex 18、3；ACP 17、4；DSH 17、3；host control 1、切换 20、worker 8、通用协议 11。all-desktop 的 135 项桌面专项早于补充斜杠同名用例；后续结果单列，不累加。
- 证据分层。Codex 重连同号、慢查询时的审批、Claude 运行时撤回含适配器级用例；四家初始化和手打拒绝经私有进程，ACP 另有双工作区，未把每家所有排列都当成端到端。没有来自 DSH 的会话命令公告，未做动态命令正例。未做前台视觉、操作系统 IME、实际系统剪贴板、实机性能、真实账号与线上动作验收。GPUI 测到布局、焦点与点击，不代表显示器可见帧或跨平台签收。

## 复跑

从仓库根目录在独立 shell 中执行，使用已缓存的 Cargo、Node、pnpm。以下命令只跑模拟端。项目路径和编辑回放需要在同一个隔离环境中传递。保留默认忽略的两个实装 CLI 用例，回放只按列出的三个名称启用。

```sh
(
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
(
export MATOU_TEST_DISCOVERY=1
for mode in catalog slow claude dsh; do echo "MODE $mode"; MATOU_TEST_PRIMARY_MODEL=$mode ipc; done
echo "MODE replace"
MATOU_TEST_ACP_MODEL=replace ipc
)
for pass in 1 2 3; do MATOU_TEST_DISCOVERY=1 MATOU_TEST_ACP_MODEL=replace MATOU_TEST_IMMEDIATE=1 ipc; done
cargo check --offline --locked -j2 -p matou-native-runtime -p matou-native-desktop --all-targets --features conversation-fake
cargo --config 'profile.dev.package.matou-native-runtime.opt-level=0' --config 'profile.dev.package.matou-native-runtime.incremental=true' build --offline --locked -j2 -p matou-native-runtime --no-default-features --lib
cd ../..
npm_config_offline=true pnpm check:identifiers
git diff --check
)
```

新增模式分别核对 Codex 变更与失败重试、慢目录下普通发送与本地复制、Claude 限定名与重名、DSH 静态列表隔离、ACP 命令替换及异工作区迟到。保持双端 MATOU_COMPOSER_V1=1 和模拟开关只作用于 ipc，不写用户配置。

## 收尾复验

final-matrix 记录最后一轮定点 runtime 6 项、桌面专项 136 项、含负载的四卡矩阵 17 组和 23 次单独 IPC 通过。前 18 次按 wire 原顺序运行，后 5 次日志带 MODE 标识，replace 包含双私有进程。矩阵和专项有重叠。final-gates 记录两包全目标检查、离线标识检查和 git diff --check 成功。no-default 是独立的无默认功能 runtime 库构建。文档收尾后再查标识与差异见 final-doc-gates。未提交、未安装、未发布。


## 第二轮补验记录

### AC03 和 AC06

- two-projects 首次失败保留。r2-red 在原实现新增独立变体后复现 DRAFT_VERSION_MISMATCH。发送回执到达 owner 后清掉第 4 版，变成空的第 5 版。界面还在第 4 版上编辑。目录撤回只是两个事件间用户能继续编辑的时机。
- r2-ipc1 等事件超时，r2-ipc2 记录另一次清稿和回执先于目录撤回。r2-ipc3 和 r2-immediate 在测试入口暂存先到的清稿和回执，键入后按原顺序交给桌面，曾用 Inspect 回读第二稿。移除额外读取后 r2-race 在引擎空闲时发现按钮仍不可用。ACP 不允许插话，当前目标由单独的目录帧撤销。最终 r2-race2 无额外 Inspect，连续三轮通过。等上一轮结束和目标撤销只用于第二次点击，首次编辑时断言还没有处理发送回执。正常 replace 仍单独运行。
- 仅已协商的本卡普通发送，在清稿时暂留一份原编辑基底和撤销、跨卡追加来源。下一次编辑取走，重新连接或改写清除。只接受同代、清稿前原版本、当前恰好高一版、更新的编辑请求号及可验证的真实操作或输入法组字状态。状态上报不提交候选。操作仍走原来的范围和来源检查，无新增存储或协议。桌面看到发送期间的相邻版本，保留编辑器等对应编辑结果，拒绝结果仍触发原冲突保护。没有自动重试发送。
- 运行时八种顺序包含清稿先、编辑先、外部改稿、撤权、无效范围、重复请求号和组字先后。用同文重写跨越原追加边界，另验组字时边界仍在。桌面用 GPUI 编辑器覆盖观察回调尚未执行、重复清稿和回执、迟到错误编号、同文重写、中文组字确认及外部写入。冲突时两稿分开，发送无效，主动选择外部稿可以恢复。合同与私有进程结果分列，系统输入法、前台窗口、真实服务和系统剪贴板仍待实机验收。

### AC01–05 复测

| 日志 | 第二轮结果 |
|---|---|
| r2-runtime | 库 603 过，5 忽略。Claude 适配器 18、协议 4，Codex 18、3，ACP 17、4，DSH 17、3。host control 1、切换 20、worker 8、通用协议 11，合同合计 124 过。 |
| r2-matrix | 桌面专项 137 过。三组来源回放、三组重连分别 3 过。四卡 17 过，含桌面专项中忽略的两组负载。IPC 按上列顺序原 18 组、catalog、slow、claude、dsh、replace 共 23 过。另列的 r2-race2 是同一新增配置重复三次，不计入前 23 组。 |
| r2-gates、r2-doc-gates | 两包全目标检查、无默认功能 runtime 库构建、标识和差异检查。构建仍有警告。 |

合成的 1002 项仍只用于菜单搜索与交互负载。模拟进程、无头编辑器及内部顺序测试各自提供证据，不代表真实服务目录规模或操作系统输入法实测。
