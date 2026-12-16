# 会话卡集成树的运行时探测回归

2026-12-13，macOS 本机，HEAD `5220f291` 加开工时已有的 192 项工作区改动（`git status --porcelain -uall`）。只用合成夹具。下文日志除注明外均在项目的 `.superpowers/sdd/mt-cmp-regression-1213/`。未使用真实账号、真实 CLI 或桌面。

## AC01　失败发生在哪里

- 原始两份 `.superpowers/sdd/composer-catalog-1212/joint.{1mi1R5wr,T5J5lPp8}/rt.log` 均为 604 过、2 败、5 忽略。单独两项见 `.superpowers/sdd/composer-fourcards-1213/router-pair.log`，4.89 秒通过。原日志本身不能区分版本解析失败、进程启动失败或超时。
- 同样构建和 rt 命令，临时诊断见 `rt-diag.log`，145.18 秒，604 过、2 败、5 忽略。原 config.rs:676 的首次 PATH 探测已解析到可执行文件，子进程已启动，等标准输出读完时超时（1407 ms），没有拿到版本文本，返回 0.162.1。原 model_router.rs:744 的测试走登录脚本，启动后同样在等输出时超时（1410 ms）。六份租约都已取得，第一次读 `codex-probe.log`（原第 780 行）才返回 NotFound。没有证据表明创建路由失败。
- 两次均已通过 current_dir、进程创建和读取线程创建。运行时源码未发现改变测试进程 cwd 或全局 PATH 的调用，两项分别构造私有环境。诊断单跑 `pair.log` 各次启动前可见 3 个描述符（只数 0–2047）、34 个环境项、cwd 可读。首次诊断库跑 `diag.log` 为 606 过、5 忽略、0 过滤，138.66 秒。未在红测采到相同资源计数，不能据此排除全部资源波动。
- 保持库内顺序，在两项前分别保留 `host::tests::` 和 `host_control::`（`prev.log`，共 41 项，首次版本/登录记录脚本为 768/155 ms），或 `conversation::`（`conv.log`，共 167 项含 2 忽略，1153/1349 ms）。两组都过。没有锁定某条必现的前序测试，顺序缩小仅用于诊断。
- 独立反例不加载应用。用空临时目录运行 `compare.py`，每组新写同一份 /bin/sh 版本脚本，依次执行新文件、指向固定文件的新链接、原新文件第二次，均校验输出。原始毫秒数见 `timing70.log`（组号从 0 开始）。新文件首次 7/70 超出 1400 ms，最高 3019 ms；同文件再次执行最高 7 ms。固定文件首次也用了 1357 ms，此后 69 个新链接最高 8 ms。第 8 组为 3019/6/5 ms。短样本 `timing.log` 16 组没有越界。此实验测完整启动至退出，不改生产探测时间，也不让超时的测试重试。可独立证实新脚本首次执行的成本足以耗尽预算，未查明操作系统内部耗时来源。
- `git log -Sdetect_codex_version` 和 blame 指向 `f5aa7fa9`，两处动态脚本和探测逻辑均早于本轮。开工两文件无差异。现有证据支持历史夹具对首次执行耗时敏感，无法认定四卡引入故障，也不能量化新增用例对触发概率的影响。

## AC02　修复与复跑

仅在 Unix 测试中使用固定的可执行脚本 `apps/native/runtime/tests/fixtures/router-probe.sh`，按调用名返回对应版本或登录路径。每个测试仍有独立目录、命令链接和日志。保留真实 --version、命令覆盖、登录路径恢复、并发租约、重启只探测一次的断言和挂起子进程测试。不改 1400 ms 总预算。新检出必须保留脚本可执行位和 LF。固定脚本第一次运行仍可能受机器负载影响。

在集成树根目录执行。项目本机的 go/run 从 recheck2.sh 提取 build、rt 和无默认构建，保留四个 Cargo profile 参数、offline、locked、-j2 和单线程。每次从 env -i 只传 PATH、HOME、CARGO_HOME、RUSTUP_HOME，再改用新建的 /private/tmp/mXXXXXX 下空 home 和 tmp，禁用在线出口。使用新日志名保留旧证据。不要执行原脚本后面的桌面和 ignored 步骤。

```sh
A=.superpowers/sdd/mt-cmp-regression-1213
bash "$A/go" rt-review-1 && bash "$A/go" rt-review-2
bash "$A/go" nodef
w=$(mktemp -d /private/tmp/mXXXXXX)
mkdir "$w/home" "$w/tmp"
env -i PATH="$PATH" HOME="$w/home" TMPDIR="$w/tmp" MATOU_DISABLE_LIVE_EGRESS=1 python3 -I "$A/compare.py"
```

本地证据目录不随 Git 分发。没有辅助脚本时，在根目录用以下命令独立复跑一次，首次保留末尾的注释，第二次从头执行时取消最后一条 cargo 命令的注释。

```bash
env -i PATH="$PATH" HOME="$HOME" CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" /bin/bash <<'RUN'
set -eu
w=$(mktemp -d /private/tmp/mXXXXXX)
export HOME="$w/home" TMPDIR="$w/tmp" MATOU_TEST_EDIT_FRAMES="$w/frames.json"
export MATOU_DISABLE_LIVE_EGRESS=1 CARGO_NET_OFFLINE=true
mkdir "$HOME" "$TMPDIR"
common=(--manifest-path apps/native/Cargo.toml --offline --locked -j2 -p matou-native-runtime)
dev=(--config profile.dev.package.matou-native-runtime.opt-level=0 --config profile.dev.package.matou-native-runtime.incremental=true)
cargo "${dev[@]}" build "${common[@]}" --features conversation-fake
cargo --config profile.test.package.matou-native-desktop.opt-level=0 \
  --config profile.test.package.matou-native-desktop.incremental=true \
  --config profile.test.package.matou-native-runtime.opt-level=0 \
  --config profile.test.package.matou-native-runtime.incremental=true \
  test "${common[@]}" --features conversation-fake --lib \
  --test conversation_host_control_contract --test conversation_worker_contract \
  --test conversation_switch_contract --test protocol_contract \
  --test claude_adapter_contract --test codex_adapter_contract \
  --test antigravity_adapter_contract --test dsh_adapter_contract \
  --test claude_protocol_contract --test codex_protocol_contract \
  --test antigravity_protocol_contract --test dsh_protocol_contract -- --test-threads=1
# 第二轮合约通过后单独检查
# cargo "${dev[@]}" build "${common[@]}" --no-default-features --lib
RUN
```

两轮依次完成，未插入重试。第一轮编译后仅 rustfmt 调整了测试辅助函数中 concat! 的换行。第二轮按最终格式重新编译。

| 日志 | 库通过 / 失败 / 默认忽略 / 过滤 | 库耗时 | 合约 |
| --- | --- | --- | --- |
| rt1.log | 606 / 0 / 5 / 0 | 124.48 s | 12 套，124 过 |
| rt2.log | 606 / 0 / 5 / 0 | 131.75 s | 12 套，124 过 |

每轮包含会话控制 1、切换 20、工作进程 8、公共协议 11，以及四组适配器和协议 22、21、21、20。两套自定义 harness 按逐项 ok 和程序退出状态计数。无默认特性库构建通过，见 no-default.log。

## AC03　范围与限制

生产代码、依赖、路由策略、会话链和个人配置均未改动。测试辅助函数只在 test + unix 编译。临时诊断已移除。开工与结束的 status、after 对照只多两处测试源码修改、新脚本和本文。没有跟踪到仓内运行夹具残留。项目本地日志和外部隔离临时目录不参与程序启动。未验收 Windows、真实 CLI、桌面或长时间生产会话，也没有依据把本次结果外推到这些场景。

## AC04　安装状态补验（第二轮任务）

续做基线为上轮 196 项，见 `start2`，与上轮 `after` 一致。保留上轮全部证据与路由修改。独立复跑的 `.superpowers/sdd/composer-catalog-1212/joint.0gTBQDAo/rt.log` 通过。随后 `joint.5wLRX7nw/rt.log` 库 605 过、1 败、5 忽略，原第 508 行 Codex 预期 Ready，收到 StartFailed，两项路由通过。更早的 `joint.S7frWgQ6/rt.log` 库 604 过、1 败、5 忽略，原第 554 行 dsh 和 agy 均收到 StartFailed。两份失败日志都只有映射后的状态，不能倒推出唯一错误。

源自 `158d8503` 的检测逻辑在创建子进程后才开始计算 4 秒。执行错误、等待出错、超时和部分退出状态都可能表现为 StartFailed。临时诊断仅在测试模块，保留原四项，增加一项定量观察。通过真实 resolve_executable 和 run_check，在中文空格目录里对照同内容的新建文件与固定文件私有链接。脚本开头和参数检查后各写一个空标记，仅记录布尔值。耗时从调用 run_check 到其返回，包括启动与回收。原断言未改，诊断用例完成只表示采样结束。以下编号从 0 起。

- `readiness-diagnostic.log` 每行 sample 后为组号、是否固定、端编号、毫秒、函数结果、进入脚本、参数匹配。24 组，每组四端并发。新建与固定各 96 次，均按预期分类。新建最慢 3645 ms，固定首次最慢 620 ms，后续最慢 30 ms。这里的 Codex 使用成功回复。
- `readiness-sequence.log` 在端编号前多一列阶段。24 组轮换两种文件的先后，每种均依序运行阶段 0（50 ms 挂起）、1（单个 Codex 成功）、2（四端并行，Codex 故意返回配置错误）。端 0 到 3 分别是 Codex、Claude、dsh、agy。第 18 组阶段 2，新建的 dsh 与 agy 均为 4005 ms、Err(TimedOut)、两个标记均无，未见脚本执行到入口；固定对照为 30 和 23 ms，参数匹配且为 Installed。其他 118 个新建常规样本和 120 个固定常规样本分类正确。阶段 1 新建 Codex 最慢 2768 ms，未重现单端失败，不能断言该历史失败一定由超时造成。
- 参数依次为 login status、auth status --json、--version、--help。阶段 2 的配置错误是 Ok(StartFailed)，已登出是 Ok(NotLoggedIn)，与 Err(TimedOut) 区分。50 ms 检查两侧各 24 次均按时返回超时，但新建文件 0/24 进入脚本，固定文件也只有 23/24 进入。原用例可能只测到了冷启动。
- 修复仅在 Unix 测试。每个命令链接到 `tests/fixtures/agent-readiness.sh`，由它在原参数下读取链接旁同名的私有 .case 文件。原字符串、标准输出与错误流、退出码、PATH 外安装、显式命令和并行探测保留。挂起检查直接调用 /bin/sleep 10，沿用原 run_check、50 ms 和 TimedOut 断言，不提前执行共享脚本。Windows 的 cmd 场景未改。两个固定脚本都需要可执行位和 LF，首次执行仍有冷启动风险。

### AC01–03 与 AC04 联合复验

原构建和 rt 参数，连续两轮，未额外预热、重试或改变测试顺序。辅助脚本 go2/run2 仅将无默认日志改名以保留首轮证据。每轮四项安装检测和两项路由均通过。

| 日志 | 库通过 / 失败 / 默认忽略 / 过滤 | 库耗时 | 合约 |
| --- | --- | --- | --- |
| rt3.log | 606 / 0 / 5 / 0 | 144.73 s | 12 套，124 过 |
| rt4.log | 606 / 0 / 5 / 0 | 115.81 s | 12 套，124 过 |

无默认库构建见 no-default-2.log。两轮之后才用 cold2.py 在全新目录为两种入口分别写入独立副本，验证文件权限、换行、中文空格路径下正确调用与错参拒绝。cold2.log 各列为脚本名、场景编号、退出码、输出字节数和毫秒。路由首次 228 ms，错参退出 1；安装首次 352 ms，错参退出 9。只是两个新文件样本，没有清除系统缓存，不能保证任意机器首次运行必在预算内。

start2 对 end2 保留全部 196 项现场，新增 agent_readiness.rs 测试模块修改和独立入口脚本，本文原位追加。标识检查见 identifiers2.log，差异与格式检查见 checks2.log。未运行真实 CLI、GUI 或 Windows，未更改生产启动策略。
