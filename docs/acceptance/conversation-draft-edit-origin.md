# 会话输入：编辑来源与草稿保护

2026-12-12 · `feat/composer-integration` 工作树 · macOS arm64 · [输入规格](../superpowers/specs/2026-12-12-conversation-composer-design.md)

## 问题和判据

原先仅查看修改前后的两份正文，无法辨别删除的是两行相同文字中的哪一行。原卡先有 `/project`，从另一张卡追加 `/src`，第二行另有用户自己输入的 `/project/src`。删掉任一行，最后的字节完全相同，发送结果却应不同：只剩跨卡拼接行时拒发、保稿；只剩独立输入行时应原样投递一次。两条路径均不能靠从 Markdown 猜来源。

## 设计与验证位置

- `apps/native/desktop/src/rename_input.rs`：会话专用编辑记录，按真实替换区间、输入分组、撤销与重做维护。预编辑不算已提交正文。普通文本框不启用。
- `apps/native/desktop/src/conversation_input.rs`：单批在途，同步草稿、处理编号回执及冲突。`conversation_wiring.rs` 处理断线。仅在仍能核实基版时继续，避免把旧编辑套给新稿。
- `apps/native/runtime/src/protocol.rs`：`EditDraft` 可选操作与请求编号。`DraftEdited` 回显编号；同文的历史组重放与单次同文粘贴分开。没有开启完整富输入功能。
- `apps/native/runtime/src/owner/draft_edits.rs`：运行时按代次、版号、UTF-8 范围和结果验证整批，再更新来源。只有运行时的跨卡追加能建立拼接边界。撤销证据限 32 组，证据丢失时不把恢复当作主动重输。
- `apps/native/runtime/src/owner/submit_tests.rs`：通过实际 owner 和离线适配器核对投递次数、正文、版本及待处理状态。各独立测试卡使用独立 ID，避免上一轮工作线程尚未退出就被重复占用。

## 本轮离线结果

2026-12-12 在 macOS 独立复跑候选代码，整合后比对 468 份 Rust 源文件，内容一致。此前旧测试卡重复占用导致的 6 项失败在隔离卡号后未再次出现。最初自然失败未捕获底层错误；受控同号复用实验捕获到 `CardAlreadyOwned`，不能据此断言历史每次失败的唯一原因。

| 范围 | 通过 |
|---|---:|
| 桌面定向测试 | 24 |
| 运行时库常规测试 | 533 |
| 上述库默认跳过、生成样本后显式运行的回放 | 3 |
| 四家适配器合同 | 70 |
| 宿主控制、会话切换、工作线程、协议合同 | 39 |
| 合计 | 669 |

三个回放用例内部覆盖 120 个合成样本，不重复计入测试总数。集成区桌面和运行时两包的 `cargo check --all-targets --features conversation-fake` 退出码为 0，仍有编译警告。`pnpm check:identifiers` 和 `git diff --check` 均通过。此结果不代表整个桌面测试套件或实机验收。

## 复跑

从仓库根目录执行。下列文件是无头测试生成的合成帧，可随时重新生成；报告和测试源码不依赖固定临时目录。需要已准备的本地原生依赖及 Cargo 缓存。

```sh
set -eu
work=$(mktemp -d "${TMPDIR:-/tmp}/draft-test.XXXXXXXX")
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export HOME="$work" TMPDIR="$work" CARGO_PROFILE_TEST_DEBUG=0 CARGO_NET_OFFLINE=true
export MATOU_TEST_EDIT_FRAMES="$work/frames.json"
cd apps/native
cargo test --offline --locked -j 2 -p matou-native-desktop --features conversation-fake --lib -- conversation_input:: rename_input:: conversation_wiring:: --test-threads=1
test -s "$MATOU_TEST_EDIT_FRAMES"
cargo test --offline --locked -j 2 -p matou-native-runtime --features conversation-fake --lib -- replay_native_draft_frames replay_repair_frames replay_cross_batch_and_restore_frames --ignored --test-threads=1
cargo test --offline --locked -j 2 -p matou-native-runtime --features conversation-fake --lib --test conversation_host_control_contract --test conversation_worker_contract --test conversation_switch_contract --test protocol_contract --test claude_adapter_contract --test codex_adapter_contract --test antigravity_adapter_contract --test dsh_adapter_contract -- --test-threads=1
cargo check --offline --locked -j 2 -p matou-native-runtime -p matou-native-desktop --all-targets --features conversation-fake
```

## 场景与证据边界

| 场景 | 应观察到的行为 |
|---|---|
| 相同正文、不同删行区间 | 来源不同，拒发时保稿且无投递；普通路径仅投一次 |
| 暂时包住代码块、去掉外层、明确替换 | 围栏不擦除来源；明确替换后按新输入检查 |
| 32、33、34 组撤销和重做 | 跨历史上限后不能借无斜杠的中间稿丢失保护 |
| 保留本地、接受远端、同版断线、旧回执 | 原文可恢复，旧回执不能消费新操作 |
| 连续键入、退格、两撤两重、中文与 emoji | 不越界，区间按实际字节变化，历史组一致 |
| 首帧在途时粘贴再删、一撤一重 | 短稿与 65535 字节正文均不额外发送已抵消的中间内容；再次撤销的超限内容仅检验本地恢复 |
| 同文重输跨恢复点再撤销 | 历史组可正确恢复；同文粘贴不凭空新增撤销项 |

此处的回放是桌面原生控件生成合成帧，再交给运行时测试，不是实际账号的双向在网会话。旧端没有请求编号时，相同代次、版号、正文的重复回执无法唯一识别。来源历史未新增持久化，旧存档缺证据时保守处理。真实输入法、系统剪贴板、前台界面、Windows、真实网络故障和按键延迟仍待实测。
