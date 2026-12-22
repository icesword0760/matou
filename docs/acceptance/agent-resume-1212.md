# 四端 Agent 原生实施与验收 · 2026-12-12

最新窗口、同一会话与手动压缩结论见「第二十四轮」。并发启动复现、修复及边界见「第二十五轮」。第二十三轮的分目录方案已撤销，旧数据不迁移、不删除。用户选 A，第四轮“无法证明草稿安全即禁止重启”的门槛已废止。保留前三轮及第四轮的历史证据。

基线 `42291eea`，分支 `feat/agent-settings-resume-1212` 工作树未提交。macOS arm64。定稿为 `SceneCraft-notes/agent-preview.Q8CrpN/index.html`。指定的第二份临时核查报告已清理，本轮依据重新实测。日志位于本轮任务目录的 `logs/`。前六轮未运行真实桌面、真实账号或付费模型。

## AC01 · 原卡模型切换待验

原版 agy 1.5.30，空环境、临时 HOME 和同一独立配置目录、假密钥、仅回环通信。每次重新启动 CLI，按 init 事件断言同一 conversation ID。下表为 `agy5.log` 的脱敏结果。

|请求|本机实际接收方|结果|
|---|---|---|
|ONE|模拟 API，gemini-3.1-pro-preview|成功|
|TWO|模拟网关，astra|成功，含 ONE 问答|
|THREE|模拟 API，gemini-3.1-pro-preview|成功，含 ONE 和 TWO 问答|
|BUSY|模拟 API|端点收到请求后中断测试进程，退出码 1|
|FAIL|模拟网关，astra|端点拒绝，退出码 3，收到 BUSY 用户文本|
|BACK|模拟 API|显式同 ID 重启并发新测试消息成功，含前三轮问答和 BUSY、FAIL 用户文本|

保留用户文字意味着下一接收方也可能读到未完成的输入。没有验证真实订阅、真实推理、工具副作用、挂起审批和桌面草稿。BACK 是测试脚本显式重启，不能据此宣称产品自动回退。普通启动不改路由。原生 `antigravity_launch::prepare` 在显式传入单次路由时清掉上一端 Gemini 与 AGY 网关的密钥、地址、头和模型映射，拒绝混合路由与缺目的地的覆盖。见 `routes.log`。宿主尚未接入切换命令，未提供任何未证组合的切换入口。

## AC02 · 原生隔离接管通过，模型切换联动待验

`runtime/tests/antigravity_wiring_contract.rs` 的 `busy_card_restart_keeps_detached_worker_and_rejects_retired_hook` 使用真实 RuntimeHost、PTY、原生控制通道及 Foreman，主 CLI 和执行 CLI 为本地替身。工作中从原卡派出阻塞提问的独立进程，经已有权限重启路径换主进程。旧回调传输返回 200，宿主明确发出拒绝事件 retired-run。第二进程回报错误 ID 后恢复失败，未回答问题。显式重试第三进程，同卡同绑定、进程代次变化，未回放输入。原卡查到问题 #1，回答、收结果、验收，执行者只启动一次。见 `gate-2.log`。早期测试根路径超过 Unix socket 长度，已改短。早期误以为 HTTP 状态代表采纳，已改为断言实际拒绝事件。

`foreman_mail_contract.rs` 另测失效身份、其他卡、重复回答和验收、并发续跑，见 `gate-3.log`。新增 `mt-foreman owned` 用当前主进程向宿主确认身份，按已有 ownerSession.ref 列出任务、状态、执行者和轮次。已绑定任务只允许原卡回答、验收、停止。外卡显式 send/resume 保留既有行为，不覆盖原卡状态目录。恢复提示引导主会话主动查询，不会自动发言，也没有验证四端能自主唤醒。旧的无归属任务不猜测归属。

## AC03 · 派活边界定向通过，四端实机待验

`foreman_process.rs` 的 start、send/resume、models 共用检查。保留旧开关字段，忽略允许转派的旧值。旧文件全停用时不再复活第一项，设置保存仍沿用既有至少启用一项的校验。设置页去掉转派开关，目录过期检查和刷新按当前草稿过滤。Claude 与其他三端的指引增加原卡接管。Codex 在派活设置首次保存前也传入文件路径，不依赖底栏状态目录。未新增执行者类型。测试覆盖旧开关、异常深度、全停用、无配置的旧转派路径，拒绝前未启动模拟 CLI，未改轮次。见 `core.log`、`gate-1.log` 至 `gate-3.log`。

两项未通过。静默任务网络活动测试首跑和单跑均触发超时（`foreman.log`、`watchdog.log`）。Codex 启动失败回退测试在核对旧进程时遇到 EPERM（`gate-4.log`）。两者都调用 ps，当前沙箱单独执行 /bin/ps 也返回 EPERM，静默超时与该限制吻合。保留原断言，在允许查看进程且保持外网隔离的环境复测。

## AC04、AC05 · 未交付

尚未实现共享供应商、多端默认与草稿、主会话路由持久化、设置四标签、底栏切换、容量预检、确认弹窗及失败反馈。派活页局部调整仅编译检查，双主题、焦点、操作时延、Windows 均待原生实测。没有将演示外壳放入产品。

## AC06 · 复测与接续

从本工作树根运行。仅复用已缓存的 Rust 依赖和本地已有 GPUI、终端库副本。下列 shell 以本次树内隔离目录为前提。原版 CLI 测试自身限制网络，脚本仅适用于 macOS。

```zsh
lab="$PWD/apps/native/target/gate"
bin="$(dirname "$(rustup which cargo)")"
mkdir -p .t
function gate_cargo() {
  env -i HOME="$lab/home" TMPDIR="$PWD/.t" PATH="$bin:/usr/bin:/bin:/usr/sbin:/sbin" \
    CARGO_HOME="$lab/cargo" CARGO_PROFILE_DEV_OPT_LEVEL=0 \
    sandbox-exec -p '(version 1)(allow default)(deny network*)(allow network* (local unix-socket)(remote unix-socket)(local ip "localhost:*")(remote ip "localhost:*"))' \
    cargo "$1" --offline --locked --manifest-path apps/native/Cargo.toml "${@:2}"
}
env -i HOME="$lab/home" TMPDIR="$lab/tmp" PATH=/usr/bin:/bin /usr/bin/python3 apps/native/scripts/check-agy-resume.py "$(which agy)"
gate_cargo test -p matou-native-core --lib dispatch_
gate_cargo test -p matou-native-runtime --lib -- composed_instructions_keep managed_system_messages codex_foreman_argv retired_token_loses
gate_cargo test -p matou-native-runtime --test antigravity_wiring_contract --test antigravity_contract --test native_hooks_contract -- busy_card_restart antigravity_recovery_fences claude_session_start_runs antigravity_launch_contract explicit_resume_routes
gate_cargo test -p matou-native-runtime --test foreman_process_contract --test foreman_mail_contract --test foreman_read_contract --no-fail-fast
gate_cargo test -p matou-native-runtime --test process_contract -- codex_launch_rolls_back_missing
gate_cargo check -p matou-native-desktop -j 5
git diff --check
```

第一关移交时的计划是在 host/owner 接入独立的模型切换意图，复用重启的输入隔离和代次校验。先校验目标能力、历史归属和容量，确认后立即中断主回合。须同时确认原会话身份和目标实际模型，目标失败后同样确认原端，不能沿用权限重启对无绑定会话的全新启动分支。真实订阅往返须另行授权。再接共享配置和定稿界面。

## 第二轮 · 2026-12-12

同一分支及基线，未提交。发起方答复 #2 同意原行增量保存，来源组和行 ID 共同定位，不按品牌、地址或别名推断兼容。没有新模型推理步骤，没有订阅授权转发。以下日志相对 `~/.claude/agent-foreman/runs/码头-四端原生实施-1212-01/logs/`。所有模型服务均为本地测试端点或替身。

### AC01 · 原生宿主已接受管网关间切换，订阅未放开

- `runtime/src/host.rs` 和 `host/agent_switch.rs` 新增 `ConfirmAgentModelSwitch`。仅接收请求号、卡片、当前 run、绑定、配置版本和目标来源组/供应商 ID/模型 ID。已有 AGY 卡须有受管绑定、同工作区可恢复历史、可核验的原地址及用量，双端容量够用。未知来源、订阅、未绑定、过期代次或配置、容量不足均在退出前拒绝。容量取当前 HUD 用量与显式模型上限，未验证真实长历史下的计量误差。
- 共用权限重启互斥和主进程退出流程，不把模型选择写成权限或全局默认。退出时清空待发输入，切换时拒发。只允许 Resume 回到原会话。受管启动不会自动按回车批准工作区信任。挂起的真实工具审批仍待单测和实机验收。
- `runtime/src/antigravity_launch.rs`、`owner.rs`、`core/src/sessions.rs` 在进程启动时设置单次地址及本行密钥。保留原绑定，记录来源、地址摘要和模型。等新代次 statusLine 的 ID 与模型匹配才确认。错误时按原绑定再恢复一次，仍失败进入未确认。Graph 的 `agentModelResults` 返回 switching、switched、restoring-original、restored、blocked、unconfirmed 或 closed。切换不主动发探测消息，`deliveryConfirmed=false`，不能推断模型服务已收到历史。
- `r2-stock4.log` 单独运行原版 agy 测试通过。用隔离 CLI 和本机假网关建立历史，替身将初始卡绑定到这个 ID。原生宿主两次发起切换，两个替换进程均为原版 CLI。测试启动器指定隔离目录，并把 Cargo 测试程序的 statusLine 命令指向本次编译的原生 hook。核对两次 --conversation、回报模型、同卡及两端监听器没有连接。未测从真实桌面打开第一张卡。
- `r2-agy3.log` 是独立的原版 agy 1.5.30 收件测试。两个本机模拟服务分别收到 orbit、astra、orbit，核对各自假密钥、原 ID、前三轮历史。中断和拒绝后回到原网关，仍能看到 BUSY、FAIL 已提交文字。之后两次无提示词交互式重启，session_id、conversation_id、model.id 都匹配，没有新增模型请求。与宿主测试分开，不能据此宣称真实厂商收件。
- `r2-runtime4.log` 的替身测试验证宿主重开仍按原卡绑定，改默认不影响当前卡。还覆盖容量、过期版本、旧进程、来源未知、无绑定、工作区信任提示、切换时输入、错误 ID 和两端模型均错误。常规套件 18+13 通过，另 1 项原版测试按上述专用命令运行。

### AC02 · 独立任务两条切换路径通过隔离验证

`runtime/tests/antigravity_wiring_contract.rs` 的 `model_switch_busy_card_new_destination_reclaims_once` 与 `model_switch_busy_card_reverts_and_reclaims_once` 都使用真实 RuntimeHost、PTY、原生 Foreman 和本地替身执行者。主卡工作中且任务正在等回答时切换，旧回调被拒绝，成功换端及错 ID 回退两种情况下均由同一卡片查到任务、回答、看结果并验收。启动计数为一，未自动回答。原有 busy_card_restart 也通过。监督进程和执行者不继承此次主卡注入的网关环境。未把真实订阅或真实派活用作证据。

### AC03 · 保留失败项

`r2-role.log` 新派和续跑停用/递归拦截、续跑偏好两项通过。第一关静默网络活动超时与 Codex 早退回收两项仍未通过。第二轮额外运行两项 Codex 权限重启回归，初跑路径过长缺少身份覆盖，缩短树内临时目录并严格核对新增的派活文件参数后，两项都在 `assert_shell_gone` 调用 ps 时返回 EPERM，见 `r2-perm3.log` 两处堆栈。未跳过进程检查。仍需允许进程查询且外网隔离的环境复测四项。四端真实主会话实机联动待验。

### AC04 · 共享存储核心，部分接入

`core/src/provider_config/agents.rs`、`provider_config.rs` 在原有 V1 行上保存按端声明协议及模型上限的 agentCatalogs。agentSettings 各自保存 default 与 draft，SaveAgentChoice 只改指定槽。已有未知字段保留，不复制密钥，公开视图只投影已知选择字段。设置引用、切换中引用、已保存 AGY 卡片引用均有保护。修改地址不能沿用旧凭据。仍使用原有 Claude Code/Codex 行作为存储来源，不改变旧的 activeProviderIds。未实现一个供应商分协议多地址。

`r2-core2.log` 配置契约 14 项通过。新增用例覆盖一条记录、四端重开读回、各端不同草稿、保留未知字段、拒绝不兼容协议和引用破坏、快照无测试密钥。仅 AGY 受管网关接主会话新开和恢复。其他三端的独立设置尚未接启动，保存偏好不表示生效。AGY 默认不接受未支持的档位、窗口、压缩覆盖。

### AC05 · 未实施

下一关先补 Claude Code、Codex、DSH 各自主会话启动和恢复协议，区分官方与第三方凭据。真实订阅须另批，验证前保持禁用。随后接定稿设置与底栏。确认文案须逐次点明实际历史接收方，已发送但被中断或失败的文字也可能随历史送达，未发送草稿不发送，独立任务继续，待审批请求中止。草稿保留、焦点、取消、即时反馈、失败提示、双主题及 Windows 均待原生实测。

### AC06 · 本轮复测

从工作树根复用上面的 gate_cargo 和 lab。专用原版测试必须在同一沙箱内运行，脚本内部的 --seed 仅供该测试使用。不要单独执行 --seed。

```zsh
gate_cargo test -p matou-native-core --test provider_config_contract
gate_cargo test -p matou-native-runtime --test antigravity_wiring_contract --test antigravity_contract --no-fail-fast
gate_cargo test -p matou-native-runtime --test foreman_process_contract -- disabled_and_nested_dispatch codex_send_and_resume_reload
env -i HOME="$lab/home" TMPDIR="$lab/tmp" PATH=/usr/bin:/bin /usr/bin/python3 apps/native/scripts/check-agy-resume.py "$(which agy)" --gateways
env -i HOME="$lab/home" TMPDIR="$PWD/.t" PATH="$bin:/usr/bin:/bin:/usr/sbin:/sbin" \
  CARGO_HOME="$lab/cargo" CARGO_PROFILE_DEV_OPT_LEVEL=0 MATOU_TEST_AGY="$(which agy)" \
  sandbox-exec -p '(version 1)(allow default)(deny network*)(allow network* (local unix-socket)(remote unix-socket)(local ip "localhost:*")(remote ip "localhost:*"))' \
  cargo test --offline --locked --manifest-path apps/native/Cargo.toml -p matou-native-runtime --test antigravity_wiring_contract -- stock_gateway --ignored --nocapture
env -i HOME="$lab/home" TMPDIR="$PWD" PATH="$bin:/usr/bin:/bin:/usr/sbin:/sbin" \
  CARGO_HOME="$lab/cargo" CARGO_PROFILE_DEV_OPT_LEVEL=0 RUST_LIB_BACKTRACE=1 \
  sandbox-exec -p '(version 1)(allow default)(deny network*)(allow network* (local unix-socket)(remote unix-socket)(local ip "localhost:*")(remote ip "localhost:*"))' \
  cargo test --offline --locked --manifest-path apps/native/Cargo.toml -p matou-native-runtime --test process_contract -- codex_permission_switches_keep_card_uuid_and_retire_each_replaced_run codex_fresh_permission_restart_confirms_without_a_session_start
gate_cargo check -p matou-native-desktop -j 5
git diff --check
node tooling/project-identifier-policy.mjs
```

桌面 check 通过，有警告，见 `r2-check3.log`。中途格式整理导致的两次编译错误已修正，后续套件编译并运行通过。未安装、提交、发布或操作真实应用。

## 第三轮 · 主会话分配、原卡恢复和设置接线

仍在 feat/agent-settings-resume-1212，基线 42291eea，未提交。下列 r3 日志在任务目录 logs 下。macOS arm64，树内隔离 HOME，Cargo 离线锁定依赖，网络只允许本地回环与本地套接字。没有使用真实账号、真实派活、付费服务或正式客户端。所有录入的模型名和容量均为测试值。

### AC01 / AC02 · 延续受管网关结论

r3-runtime10.log 的五项 model_switch_ 通过，含工作中中断、独立任务提问与接管、回退、双重失败、错误身份和未知来源拒绝。使用真实 host 和测试进程。原版 agy 专项本轮默认忽略，沿用第二轮的受管网关证据。未证明官方订阅双向恢复。当前已接的 agy 切换仍走换进程路径。同来源直接切换、底栏操作、真实审批、草稿和容量反馈均未验收，禁止据此向用户承诺直切。

### AC03 · 仍有四项失败

保留前两轮四项失败及原断言，详见第二轮 AC03。没有放开沙箱。foreman_process 在创建独立执行进程前额外移除本轮主会话专用的 Codex、DSH 和 DSH 摘要密钥变量。四端真实监工仍待验。

### AC04 · 共享选择接入主会话

- provider_config/agents.rs 在原文件中按存储组、行 ID 和模型 ID 绑定。兼容目录按端明确声明协议及容量，不从品牌推断。编辑目录检查 revision，旧字段、其他端和未变的地址凭据保留。原始行只有一份。公开视图、切换请求和会话绑定无密钥。默认、草稿、Claude 角色/搜索/压缩、进行中的 agy 切换及可恢复卡片引用均参与保护，包含独立压缩接收方。可恢复卡引用保护按供应商粒度，可能阻止删除该供应商的其他未用型号。一个供应商仍只有一个地址，多协议不同地址未实现。
- 原卡优先使用原绑定。新卡的明确选择优先。Claude 沿用已有四档、搜索、窗口及压缩编辑，不增加额外主模型行。只有明确标为 anthropic-messages 的 Codex 组第三方行才映射为内存中的 Claude 分配项。兼容行消失时阻止共享卡恢复。独立 Claude 启动测试检查 Opus、high、目标地址及 --resume 原 ID。既有官方及旧行规则继续沿用，未实测账号。
- 其他端仅新建时读本端已保存分配，草稿不参与。无分配沿用既有配置，不意味着一定用官方账号。Codex 指定独立 Responses provider、模型、推理档位和 model_context_window，关闭该 provider 的官方登录。DSH 使用每次启动的临时 patch 和进程环境，OpenAI completions、low/medium/high 映射及模型窗口。主动拒绝无法保留的自定义适配器配置，不覆盖用户磁盘文件。Antigravity 保留受管 Gemini 路由，未开放额外窗口或档位。模型端能否实际兑现声明的档位和窗口仍需供应商验证。压缩阈值不能选模型。
- r3-core4.log 配置 16、启动 50 全过，含陈旧版本、地址变化、绑定残缺、跨端错用、档位和阈值拒绝。r3-claude-final.log 单项通过。r3-runtime13.log 原生 Codex、DSH 测试进程启动和冷恢复通过，清除默认后仍使用原卡原模型，未重发用户消息。测试验证 argv、临时 patch、进程环境及绑定，不证明远端实际推理。r3-runtime10.log 另有 agy 契约 18 项通过。
- 初始 Codex 夹具先写数据影响 Hello，改为启动后写，之后套接字路径过长已改短，最终两次进程退出 stderr 为空。DSH 第一版二次组装环境误清当次密钥导致 r3-runtime7 失败，改为入口清除、当次保留。r3-runtime8 的读回未传 --patch 被断言拦下，修正后复测成功。r3-desktop2 的编译错误已修正。没有放宽原断言。

### AC04 专项 · 独立压缩

按发起方回答 #3、#4 和 /tmp/matou-compact.WxfzgJ9d/report.md 的补充要求实施。新增的摘要路径仅在用户明确指定 DSH 压缩接收方且保存生效后使用。自动或手动压缩可能向指定服务发送历史、工具记录和附件，引入该服务的摘要费用和等待。跟随原生时不写压缩配置。预检仅运行本地配置解析，不进行模型推理。

1. DSH 0.2.2-rc.1、compaction-basic 0.2.2-rc.1、dsh-tui 0.19.0。静态模板位于 /Users/icesword/.nvm/versions/node/v24.13.0/lib/node_modules/@deepseek-harness-tui/dsh-tui/cordis.patch.yml。第 74–82 行关闭顶层 command-compact 与 compaction-basic。第 471–475 行说明 preset 的选择。空 HOME 没有 TUI profile，所以仅在树内临时目录合成 dsh-base 加该静态模板。原版 --dump-config 读回两个 disabled: true，另外两个无关工具项未找到，见 r3-dsh3.log。不能由此推断用户实际 profile。基础包单独合成读回受管模型、策略和成对摘要设置，见 target/gate/r3base-dump 和 r3dump3。
2. 只对受管 DSH 主模型及明确授权的第三方目录实现独立选择。先只读检查，确认唯一启用顶层插件、无隔离 preset、无匹配策略冲突，保留其他策略并成对写入 summarizationProvider 和 summarizationModel。保存和恢复均再用 --patch ... --dump-config 对照实际合成值。容量预检仅检查主窗口与预留量、摘要窗口与输出上限，实际请求开销和工具内容不能由此精确保证。特殊顶层配置的 host 测试验证禁用拒绝、只读探测、跨商独立环境变量、主卡和摘要绑定恢复及两端删除保护。
3. scripts/check-dsh-compaction.mjs 取冷恢复测试的实际配置，加载已装摘要引擎和 Session，模拟流、计量、维护锁和存储。手动、自动均只向 B 请求一次，重放后主模型 A 和近段保留，旧段替换为 B；空白返回拒绝且旧段保留。早期模拟遗漏服务注册、尾段不足保留比例，修正测试环境和输入后验证。未证明完整 CLI 落盘、真实下一轮 A、官方目录与实际账号。standard 等隔离 preset 未启用。安装包 dsh-agent-preset-registry/README.md 说明注册表读取声明，覆盖依赖 bundle patch，用户选择可能优先于部署默认。下一关先查能否只对当前主会话配置有效 preset，验证自动和手动，不强开顶层、不换用户 preset 或修改第三方安装。
4. Codex 0.169.1 原版 app-server，依专项 probe.py 在 target/gate/r3compact 使用独立 HOME、假密钥和动态回环端口，显式配置 Responses provider 及 remote_compaction=unsupported。r3-codex-manual2.log、r3-codex-auto2.log 记录两条路径同时匹配 request_kind=compaction、implementation=responses，模拟服务回 B，下一轮及同 ID 恢复有 B。初跑 HOME 父目录元数据不可读，已限定仅允许逐级目录元数据。r3-codex-blank.log 的空白流报告完成但没有 B，r3-codex-invalid.log 的 HTTP 400 明确失败。未测截断、工具转换、实际转发、版本变化和 V2。未建网关。只有后续获批并具备受控的自定义 Responses 服务，才能按版本和明确用途分流，收齐校验摘要后再报成功。严禁按提示词识别。Codex 官方与 agy 不开放独立压缩。

### AC05 · 原生设置已部分接线，视觉和底栏待验

desktop/src/settings_shell.rs、agent_settings.rs、provider_settings.rs。左右入口改 Agent，派活、上下文优化独立。四标签共用真实供应商编辑，角色列表的派生行不重复展示。每端可声明兼容型号和窗口上限，编辑本端分配、保存和放弃草稿。Claude 使用原有编辑器。DSH 检查通过后展开可用接收方，告知历史去向及费用。原型未改。当前采用原生分组按钮及显式协议确认，尚未复刻定稿全部选择器和固定操作栏。窗口输入需应用到草稿，未应用的输入不持久化。恢复原启动配置为明确单独操作。官方账号未新增统一管理入口。r3-desktop-test3.log 设置状态与命令 11 项通过。未操作桌面，不据此验收布局、键鼠、焦点、主题、反馈、性能或 Windows。底栏、同来源直切、容量预检和双向重启确认仍待做。文案须明确实际历史接收方，已中断和失败的已发送文字也可能送达，未发送草稿不会发出，独立任务继续，审批中止。

### AC06 · 第三轮复测

从工作树根沿用第一关 gate_cargo，运行时的短目录版仅把 TMPDIR 从 "$PWD/.t" 改为 "$PWD"。保持原网络沙箱。以下专用引擎测试仅载入已安装 SDK 模块，需本机已有相同版本。

```zsh
gate_cargo test -p matou-native-core --test provider_config_contract --test provider_launch_contract --no-fail-fast
gate_cargo test -p matou-native-desktop --lib -j 5 -- provider_settings::tests
gate_cargo check -p matou-native-desktop -j 5
function short_gate() {
  env -i HOME="$lab/home" TMPDIR="$PWD" PATH="$bin:/usr/bin:/bin:/usr/sbin:/sbin" \
    CARGO_HOME="$lab/cargo" CARGO_PROFILE_DEV_OPT_LEVEL=0 \
    sandbox-exec -p '(version 1)(allow default)(deny network*)(allow network* (local unix-socket)(remote unix-socket)(local ip "localhost:*")(remote ip "localhost:*"))' \
    cargo test --offline --locked --manifest-path apps/native/Cargo.toml -p matou-native-runtime "$@"
}
short_gate --test process_contract -- shared_main_codex
short_gate --test antigravity_wiring_contract --test dsh_core_contract --test antigravity_contract --no-fail-fast -- --nocapture --test-threads=3 > "$lab/r3-suite.log" 2>&1
sed -n 's/^DSH_ENGINE_FIXTURE //p' "$lab/r3-suite.log" > "$lab/r3engine.json"
nodeRoot="$HOME/.nvm/versions/node/v24.13.0"
dsh="$nodeRoot/lib/node_modules/@deepseek-ai/dsh"
env -i HOME="$lab/r3home" TMPDIR="$PWD/.t" PATH=/usr/bin:/bin sandbox-exec -p '(version 1)(allow default)(deny network*)' \
  "$nodeRoot/bin/node" apps/native/scripts/check-dsh-compaction.mjs "$dsh/node_modules" "$lab/r3engine.json"
git diff --check
node tooling/project-identifier-policy.mjs
```

静态模板复查使用上面相同空环境和禁网参数，将 node 的脚本及参数换为 "$dsh/lib/bin.js" dsh-tui --dump-config，并额外传 DSH_HOME="$lab/r3home/dsh"，工作目录 "$lab/r3home"。测试目录 profiles/dsh-tui/package.json 只声明 dsh.profile.bundles 为 ["@deepseek-ai/dsh-base"]，旁放安装包的 cordis.patch.yml 副本。对照组 profiles/isolated-base 仅有相同 package.json，使用 isolated-base --patch "$lab/r3summary.yml" --dump-config。临时夹具、原版探测日志和合成输出未加入发行物。Codex 脚本只能在本次 target/gate/r3compact 空环境目录下复跑，使用 CASE 指定新的子目录，safe 内部限定动态本地端口，禁止读真实 HOME。不得将该实验当产品网关。

r3-runtime14 并发运行时跨商测试曾在禁用原因断言失败一次，该轮没有可供引擎读取的输入，r3-engine7 因此无效。未放宽断言，补回错误正文，r3-runtime15 双项通过，r3-engine8 三项通过。另见部分 agy 测试的套接字目录过长诊断，改用短的隔离 TMPDIR。不能据此推断并发断言失败的根因。

r3-runtime16 短目录三线程 15 + 11 通过、1 忽略。r3-runtime17 默认并发再次出现同一失败，实际为配置探测时返回合并的超时或输出限制错误。原逻辑把等待子进程的系统错误也合并到这个提示。现已分开等待、超时、输出长度和文件检查错误，仅在系统中断时重试等待。未调整 5 秒和 1 MiB 限制。r3-runtime18、r3-runtime19 两次默认并发各 15 通过、1 忽略，包含五项 model_switch_。与 r3-engine8 输入一致。此前并发问题未证实已根治，后续高负载留意具体错误。r3-desktop7.log 编译检查通过，有警告。git diff --check 和标识检查通过。未安装、提交、推送或发布。

下一轮先验收四端真实设置页面、检查未保存状态与回退交互，补齐正式选择器、底栏直切与需重启的区分。专项优先确认 standard 的实际压缩处理方和上下文承载能力。真实账号、服务请求和桌面实测按原授权边界另行安排。

## 第四轮 · 底栏、确认边界与四端设置

> 历史记录。以下草稿阻断和待裁决说明已由第五轮选择 A 取代，其他能力边界仍有效。

基线 42291eea，feat/agent-settings-resume-1212 独立工作树，未提交。**真实终端只能查看重启影响和取消，不能在底栏确认执行。** 发起方答复 5 要求草稿无法确认时隔离执行入口，待用户裁决。没有回放终端输入、代按回车、批准审批、转派、使用真实登录、访问外网或启动正式版。原型未改。

### AC01 / AC02

- runtime/src/host.rs、host/agent_switch.rs、owner.rs 和 core/src/provider_config/agents.rs 接入 InspectAgentModels。按卡、会话绑定、运行代次、配置版本读取当前、默认、来源目录、容量及工作状态。只投影候选，不把供应商行、登录或密钥传给底栏。无效地址不回传。确认沿用 ConfirmAgentModelSwitch 校验原绑定、代次、地址、版本、容量和可恢复历史。版本指配置修订号，尚无 CLI 版本能力白名单。
- runtime/tests/antigravity_wiring_contract.rs 的 r4-runtime3.log 五项通过。加入空闲和 tool_use → needs-input 的菜单检查，查询后进程数、运行代次、来源不变，未输入。覆盖过期设置、窗口不足、未知来源、中断后拒绝输入、同 ID 双向、错误回退与双失败、忙碌中独立任务提问回答和接管。真宿主配夹具进程，非真实审批服务。原版受管网关证据见第二轮。未确认真实订阅双向恢复、模型请求实际送达、真实草稿或审批。
- 终端编辑缓冲在 CLI 进程内部。terminal_surface.rs 的输入事件和输入法组合不能证明完整未发送内容。宿主菜单明确给出 draftSafe=false。确认命令本身仍是原有受信宿主入口，测试直接调用，不能据此宣称真实底栏已能切换。若必须无损，应等可验证的草稿接口或能可靠证明为空的途径。若允许提示用户先自行保留输入，须先经用户裁决，不能默认降级。
- r4-agy-help.log 和 r4-agy-models.log 为禁网空环境的本地帮助。--model 是启动参数，models 仅列出型号。没有证据表明 ACP 新进程可以控制现有交互终端。未把 /model 或回车写入终端。受管 agy 同源也只标需重启，官方跨来源明确不可用。其他三端缺同卡切换与回读契约，只展示当前和已知分配，未承诺直切。

### AC03

保留第二轮第 83 行四项失败与原断言，本轮未重跑。仍需在外网隔离且能核查进程退出的环境复测。未运行真实监工。

### AC04

- core/tests/provider_config_contract.rs，r4-core1.log 17 项通过。新例区分原卡和默认、Claude 共享引用、不同端候选、隐去无效地址和密钥。原有启动、冷恢复和压缩能力边界见第三轮。沿用原启动配置不能保证实际为官方账号。
- desktop/src/agent_settings.rs、claude_role_assignments.rs、settings_shell.rs 支持来源、型号、档位和经能力检查的 DSH 压缩选择器，窗口沿用数值编辑。换来源先在本标签暂存，选具体型号才写入本端草稿，恢复原启动配置也需点保存。未选完的来源只在当前设置实例保留。Claude 继续按原角色、搜索、窗口及独立压缩编辑和保存。切换设置页时保留未保存分配和压缩草稿。引用显示区分实际引用和加载期间的删除保护。没有新增官方账号选择器、单商多地址、agy 自定义档位或窗口、Codex/agy 独立压缩。

### AC05

- desktop/src/workspace.rs、footer_controls.rs、footer_models.rs 在原生底栏上开分组菜单，显示当前、新会话默认、需重启、容量不足或不可用。重启影响说明列明历史接收方、失败或中断的已发送文字、独立任务、审批和草稿限制。取消不发命令。允许执行时按忙碌及等待输入状态区分按钮，禁发、恢复中、已回退、未确认与迟到结果按卡和请求处理。真实场景执行仍被草稿保护阻断，未验证同源直切或官方账号列表。
- r4-ui9.log 69 项通过。GPUI TestAppContext 直接渲染 terminal_hud 和 SettingsShell，内存命令通道，无桌面操作。点击底栏检查菜单在上方、无草稿证明时没有确认按钮、取消不发命令、重开重新查询。仅测试第二次注入可保留草稿的条件，验证单次确认和回退状态。设置页从浅色切到深色、跨四标签、来源暂存、选择第二个型号、草稿与明确保存分开，保存栏编辑前后位置一致。未实测完整键鼠焦点、负载响应、屏幕观感、真实账号和跨平台交互。GPUI 0.2.2 测试平台 window.rs 的 draw 是空实现，未产生像素截图，macOS 与 Windows 均待视觉验收。
- 初次编译参数类型和测试宏冲突已修。r4-ui3 取消后读取旧调试坐标，GPUI Frame::clear 不清 debug_bounds，改核实弹层移除、命令为空和重开。r4-ui5 处于入场动画，等待原 180 ms 动画结束再测。r4-ui6 发现禁用按钮缺边框引起保存栏跳动 2px，统一边框，r4-ui7 原尺寸断言通过。r4-ui8 发现 Claude 载入时把禁止删除误报为引用，拆分显示和保护，r4-ui9 通过。

### AC06 · 复测

下列命令在树根运行，使用已准备好的隔离目录，日志在本任务 runs 目录 logs/。桌面编译见 r4-check5.log，有警告。测试均为内部检查。后续先处理草稿裁决、CLI 版本与活会话能力查询，再补真实端到端和视觉验收。不要用测试的 draftSafe 值开启产品入口。

```sh
lab="$PWD/apps/native/target/gate"
bin="$(dirname "$(rustup which cargo)")"
tmp="$PWD/.t"
gate_cargo() {
  env -i HOME="$lab/home" TMPDIR="$tmp" PATH="$bin:/usr/bin:/bin:/usr/sbin:/sbin" CARGO_HOME="$lab/cargo" CARGO_PROFILE_DEV_OPT_LEVEL=0 \
    sandbox-exec -p '(version 1)(allow default)(deny network*)(allow network* (local unix-socket)(remote unix-socket)(local ip "localhost:*")(remote ip "localhost:*"))' \
    cargo "$1" --offline --locked --manifest-path Cargo.toml "${@:2}"
}
cd apps/native
gate_cargo test -p matou-native-core --test provider_config_contract -j 4
gate_cargo test -p matou-native-desktop --lib -j 5 -- footer_ claude_role_assignments:: agent_settings::tests provider_settings::tests --test-threads=2
gate_cargo check -p matou-native-desktop -j 5
tmp="$(cd ../.. && pwd)"
gate_cargo test -p matou-native-runtime --test antigravity_wiring_contract -j 4 -- model_switch_ --test-threads=2
cd ../..
git diff --check
env -i HOME="$lab/home" TMPDIR="$PWD/.t" PATH="$(dirname "$(which node)"):/usr/bin:/bin" sandbox-exec -p '(version 1)(allow default)(deny network*)' node tooling/project-identifier-policy.mjs
```

## 第五轮 · 2026-12-13 · 逐次警告并确认重启

基线 42291eea，分支 feat/agent-settings-resume-1212。用户明确选择 A，取代第四轮答复 5 的临时限制。仅放行已能校验的受管 Antigravity 网关路径。宿主保持 draftSafe=false，每次都显示“未发送的输入可能丢失，请提前复制保留。”不读、不代发、不重放输入，不设置永久免提醒。取消不重启。未触碰真实桌面、任务、账号、付费模型或正式客户端，未安装或提交。

### AC01 / AC02 · 受管网关路径通过隔离验证

- desktop/src/footer_models.rs 和 workspace.rs 让确认页默认聚焦取消，确认即向当前卡发送一条命令，关闭弹层并把焦点还给底栏。保留目标来源、名称、地址和型号的匹配。宿主继续核对原运行代次、稳定身份、配置修订号、来源地址、双方容量和历史。未增加 CLI 版本白名单。未知来源、官方订阅跨来源、其他三端同卡切换和无证直切仍未开放。
- runtime/tests/antigravity_wiring_contract.rs 的 Routes::review 在测试配对模式下把真实宿主查询的脱敏菜单传给本次构建的 GPUI 单元测试。控件执行取消、Esc、再打开并确认。测试只转发最终确认命令，核对所有字段再送回原 RuntimeHost。中间的重开复用同一份菜单并匹配 UI 查询号，未运行正式桌面桥接进程。
- r5-runtime1.log、最终 r5-runtime3.log 各 5 项通过。四次配对记录为 running → two 两次（正常接管和失败回退各一次）、needs-input → two、idle → one。主任务没有收到空闲事件或独立任务回答就启动替换进程。原卡 ID、会话 ID、工作区与归属检查沿用原契约。继续核对旧事件拒绝、只派出一次、阻塞提问不自动回答、原卡回答和验收、错误身份与双重失败、容量与版本拦截、信任提示不代按、切换中禁发。r5-runtime2.log 不配对时原宿主测试也 5 项通过。
- 真宿主、隔离 PTY、假 CLI 和独立任务夹具。审批由 tool_use 状态和信任提示模拟。未验证真实官方订阅、真实在途审批、输入是否实际丢失或远端请求送达。原版受管路径证据仍见第二轮。

### AC03 / AC04

- r5-roles.log 停用和递归禁止探测、续跑偏好两项通过。第二轮 AC03 的四项失败保留，未绕开沙箱或放宽断言。本轮未复跑那四项。
- desktop/src/agent_settings.rs 给 Codex、DSH 提供按声明容量过滤的窗口选择器，保留当前自定义值。可直接输入并保存自定义 token 数，超限或无效时拦住保存。未保存数值在设置实例内按端保留。测试覆盖 16,384 上限、16,385 无效、12,000 跨标签后保存且目标不变。未把窗口大小当作压缩模型。第三轮独立压缩和原生启动边界不变。r5-core.log 配置契约 17 项通过。

### AC05 / AC06

- r5-ui5.log 71 项通过，包含浅深主题下的内部控件测试。GPUI 直接渲染底栏，检查向上展开、草稿提醒位置、空闲与忙碌按钮、取消焦点、取消与 Esc 无命令、确认仅一次、重复调用无效、模拟回退后再次提醒和默认 Enter 取消。失败回传的桌面状态测试使用合成事件，宿主实际回退另见 r5-runtime3.log。原生像素截图、实际终端负载与双平台实机交互待验，GPUI 测试平台无像素输出。未接管真实桌面。
- r5-check.log 桌面编译通过，仍有警告。r5-identifiers.log 记录命名和差异检查。下一步在允许的离线实机环境验收弹层、焦点、审批与切换反馈，核查其他端安全切换接口。真实订阅另行授权。
- 复测用第四轮命令块中的 lab、bin、tmp 和 gate_cargo，初始 tmp 为树根 .t。在 apps/native 下操作，logs 指向本任务的 logs 目录。配对时在 gate_cargo 的 env -i 参数中额外传入 MATOU_TEST_DESKTOP_BIN="$desktop_test"（只对配对运行设置），二进制名须来自同次构建。无配对变量时仅运行宿主测试。

```sh
gate_cargo test -p matou-native-desktop --lib -j 5 -- footer_ claude_role_assignments:: agent_settings::tests provider_settings::tests --test-threads=2 >"$logs/r5-ui5.log" 2>&1
desktop_test=$(sed -nE 's/.*Running unittests .*deps\/(matou_native_desktop-[0-9a-f]+)\).*/\1/p' "$logs/r5-ui5.log")
test -n "$desktop_test" && test -x "target/debug/deps/$desktop_test"
gate_cargo test -p matou-native-runtime --test foreman_process_contract -j 4 -- disabled_and_nested_dispatch codex_send_and_resume_reload
gate_cargo test -p matou-native-core --test provider_config_contract -j 4
gate_cargo check -p matou-native-desktop -j 5
tmp="$(cd ../.. && pwd)"
env -i HOME="$lab/home" TMPDIR="$tmp" PATH="$bin:/usr/bin:/bin:/usr/sbin:/sbin" MATOU_TEST_DESKTOP_BIN="$desktop_test" CARGO_HOME="$lab/cargo" CARGO_PROFILE_DEV_OPT_LEVEL=0 \
  sandbox-exec -p '(version 1)(allow default)(deny network*)(allow network* (local unix-socket)(remote unix-socket)(local ip "localhost:*")(remote ip "localhost:*"))' \
  cargo test --offline --locked --manifest-path Cargo.toml -p matou-native-runtime --test antigravity_wiring_contract -j 4 -- model_switch_ --nocapture --test-threads=2
```

## 第六轮 · 2026-12-13

### AC01 / AC02 · 继续限定受管切换

第五轮配对 5/5 已由发起方复核，本轮未重跑。沿用 A。原卡、接管和回退只沿用原证据范围。未增加官方跨来源或直切入口。

空 HOME、空环境、禁止网络与真实登录访问，原版 agy login --status 见 r6-status-clean.log、r6-status-api.log、r6-identity.log。空配置及假 Gemini key 返回 1。仅设 AGY_LLM_GATEWAY_URL 指向本机端口 1 即返回 0 并显示 Enterprise LLM Gateway，加假 key 和模型也返回 0，同 HOME 撤变量后又返回 1。状态码无法证明 Google 身份、端点可用或实际模型。antigravity_launch::prepare_routed 只有显式受管路由才做对应环境隔离，原生配置可继承其他来源。host/agent_switch.rs 保持无绑定拦截。

后续需单独授权一次性测试账号、用户自行登录、独立数据根、仅官方认证与模型所需网络和订阅额度。先验证可区分官方身份及请求去向，再用合成短句官方一回合 → 同 ID 本机假网关 → 清除网关环境同 ID 官方一回合，核对实际模型、历史、唯一回传和失败退回。网关只用假凭据。预计两个官方短回合，恢复失败补试可能额外消耗额度，未授权不重试或付费。无法确认接收方就停止。

### AC03 · 原四项仍未过

r6-ps.log 活、已退出两种本轮进程均在执行 /bin/ps 时 EPERM 126。收到第 6 号答复前做过一次树内无特权同字节副本诊断，系统终止 137，未用于回归，此后不再复制或调用。原 gate-4.log、r2-perm3.log 三项 Codex 卡在 process_contract.rs 的 assert_shell_gone。watchdog.log 静默活动超时，foreman_process.rs 的进程树查询依赖 /bin/ps，无法取得后续网络计数所需进程列表，未证为唯一原因。需保持断网且支持原 ps 查询的隔离机跑原四项。

仅新增 runtime/tests/process_contract.rs 和 process_contract/{codex_launch,codex_resume}.rs 独立补证，不替换原检查。r6-pid1.log 有长路径告警，缩短树内 TMPDIR 后 r6-pid2.log 2/2。启动缺失、立即退出、首次及有绑定权限重启共四个测试旧 PID 先确认存活，再以 kill(pid,0) 确认 ESRCH，EPERM 或超时不通过。不能证明整树退出或监控网络活动。

### AC04 / AC05 · 对照第四稿 163、229–252、352、389 行

desktop/src/agent_settings.rs 区分已保存的新卡默认与正在编辑的选择，来源失效明确标记。当前卡看底栏，未知不推断为官方。共享型号可点编辑，回填 ID 与最大窗口，允许取消，阻止重名或过期行，回写列表匹配后才清输入。保留各端选择器、分端保存及角色配置，独立压缩能力边界同前。四端账号及原卡切换缺口如下。

- Claude Code 按角色分配。原有 footer_claude_accounts.rs 切换影响本机默认。auth login/logout/status 和 allow-account-switch 不提供按卡选账号。沿用原入口，待官方提供按会话绑定及回读。见 r6-claude*.log。
- Antigravity 沿用启动配置，订阅由原端管理。--conversation 和 --model 属于启动参数，ACP 标准输入输出新进程不能证明可附着现有终端。需可验证的现有会话控制通道及上述订阅实验。见 r6-agy*.log。
- Codex 登录和配置 profile 不等于按卡选账号。本机 app-server 生成的协议有 thread/resume、turn/start 的 model，无独立现有线程模型切换请求。需要卡绑定通道和有效模型回读，不新发回合。见 r6-codex*.log、r6-schema-summary.log。
- DSH 的 --profile 选择整套配置，隔离模板缺插件，未装依赖。原包 dsh-api-session-controller/lib/index.js 704–721 的 session/selectModel 还调用 agentDefaultModel.saveSelection。需要仅改当前会话的接口和卡绑定控制通道。见 r6-dsh*.log、r6-dsh-refs。
- 未接四端自动直切，原端支持 /model 时由用户手动操作。没有向终端发文本。未做四端真实账号选择、完整逐端重开、双主题实机视觉及负载验收。GPUI 测试窗口不输出原生像素，未操作桌面。

### AC06 · 复测

沿用上文 apps/native 的 gate_cargo 离线环境。r6-ui2.log 16/16，含 GPUI 编辑 8000 → 9000、模拟拒绝保留输入、真实隔离配置写入重读及 DSH 相邻配置不变。r6-check.log 编译完成有警告。r6-identifiers.log 标识策略和 git diff --check 通过。

```sh
gate_cargo test -p matou-native-desktop --lib -j 5 -- agent_settings::tests provider_settings::tests --test-threads=2
gate_cargo check -p matou-native-desktop -j 5
tmp="$(cd ../.. && pwd)"
gate_cargo test -p matou-native-runtime --test process_contract -j 4 -- isolated_pid_ --nocapture --test-threads=1
```

## 第七轮 · AC01 / AC06 · 原版 CLI 往返预检停止

独立测试环境，原版 CLI，空工作目录，清空继承环境，显式指定独立 HOME 和配置根。仅执行一次 login --status 和一次 models。前者退出 0，输出含 Google OAuth，不含 Gateway。后者退出 0，列出 Gemini 4 Neon 的 gemini-4-neon-low、gemini-4-neon-medium、gemini-4-neon-high、gemini-4-neon-xhigh。另有 29 字节标准错误输出，未保留内容，不能确认其含义。型号列出不证明推理可用。

|阶段|身份与型号|ID 和历史结果|
|---|---|---|
|官方首回合|预检 Google OAuth，未调用 Neon|未创建会话或发送标记|
|本机假网关|未启动，Astra 未验证|无收件，历史未验|
|官方恢复|未执行，未复核恢复身份或实际模型|无 ID 比对，无标记复述|

官方模型回合 0/2，无重试。前次假凭据实验只验证路由与历史。使用同一已登录配置时，指定假 key、限制回环或不记请求头都不能事前证明官方认证信息不会抵达网关。未找到已验证的原版会话与认证隔离条件，故在发首条消息前停止。继续的前提是先确认官方支持的网关认证独立性，或在无真实登录的环境验证只允许访问会话历史且不接触认证存储的隔离方案。未改生产门槛。仅记录脱敏结论。

## 第八轮 · AC01 / AC06 · 公开资料核查（断点续收尾）

结论：官方支持按 ID 恢复可见的会话。所查资料未证实能在同 ID 跨来源续聊时，同时保证第三方只收到获准内容、绝不收到官方认证信息。维持拦截，停止在公开资料核查关。未发现相关保证不代表已发现凭据泄漏。

### 可行性与限制

| 原始出处 | 已证实 | 不能据此认定 |
|---|---|---|
| [管理对话](https://antigravity.google/docs/cli/conversations/) 和 [恢复命令](https://antigravity.google/docs/cli/commands/resume/) | 工作区内可用 `agy --conversation <id>` 指定已有会话。此前本机原版 `agy conversations --help` 仅列 list、clean、compact | 未见独立指定会话存储与认证存储的公开选项，不能据 ID 推定跨认证环境仍可恢复 |
| [从桌面应用导入](https://antigravity.google/docs/cli/commands/resume/) | CLI 可克隆桌面对话，包含上下文和工具轨迹 | 归入导入副本，不计原 ID 恢复。未见可移植、按授权字段筛选的 CLI 对话导出再导入契约 |
| [CLI 认证说明](https://antigravity.google/docs/install/?tab=cli) | Gemini API key 模式支持自定义兼容端点，认证说明也涉及操作系统钥匙串 | 该模式的密钥来源说明不能推及企业网关和已有 OAuth 登录并存时的行为 |
| [官方更新记录](https://antigravity.google/docs/changelog/?tab=cli) | CLI 记录了企业网关传输限制与工具声明。另有 ACP 客户端网关认证和自定义请求头说明 | 未见适用于原版 CLI 同 ID 续聊的排他认证承诺、禁止回退到官方身份的保证或仅发送指定消息的清单 |

### 安全反例与验收边界

- 官方更新记录提到从系统钥匙串恢复登录。仅换空 HOME 不能证明进程无法取得原身份。
- 导入包含工具轨迹，网关请求可带工具声明。不能假定只有用户挑选的问答会进入上下文或请求。导入范围本身也不能证明实际外发了哪些字段。
- HTTPS 或仅回环限制解决传输问题，无法限定接收方看到哪些请求头与内容。前次假数据往返不能证明真实登录与网关并存时的隔离。

AC01 仍未证。AC06 已记录断点前查得的官方原始出处及既有公开帮助。续收尾未重新联网，未启动 CLI 或 mock，未进入已登录环境，未接触凭据或私有历史，模型调用 0。仅更新本交接，未改生产代码。

## 第十轮 · 四端实用能力对齐（原生开发，无打包）

### AC04 / AC05 · 本轮已消除的差异

此前 agy 档位一律跟随原生的结论仅适用于未验证型号。当前受管 Gemini 协议下，用户已声明且 ID 精确匹配 gemini-4-neon、gemini-4-carbon、gemini-4-argon、gemini-4-hydrogen、gemini-4-flash、gemini-3.1-pro-preview 时，设置可选跟随原生、low、medium、high。未向目录添加虚构型号。跟随原生不传 --effort，不改全局。切换到不支持的型号时清除不适用档位；重启换目标不把上一型号档位带过去。新卡读已保存分配，旧卡和切换失败回退读原绑定。

- 原版 agy 1.5.30（r10-version），空 HOME、独立工作目录、仅假回环网关、合成问答。scripts/check-agy-resume.py --effort 的 r10-six 共 19 条请求。各型号独立起会话，后续指定同一 ID，核对请求路径、假 key、历次问答和 generationConfig.thinkingConfig.thinkingLevel。六种型号各三档均匹配，另测 Neon 不指定时 HIGH。仅证明本版 CLI 组装请求，不证明真实供应商提供这些型号或实际推理强度。Astra low、Neon xhigh 与 none 被 CLI 拒绝（r10-astra、r10-gemini-4-neon、r10-medium）。
- 设置 GPUI 和真实隔离配置读写 r10-ui-final 17/17。managed_neon_offers_only_verified_levels 点击中档，草稿未改默认，显式保存后从磁盘读回 medium，Codex 新卡默认未变。配置契约 r10-core 17/17，含一行四端引用、旧字段保留、过期编辑与删除保护。Claude 仍用角色分配，不把通用存储测试当四端真实请求。未取实机截图或双平台验收。
- 实现位于 core/src/provider_config{.rs,/agents.rs}、desktop/src/agent_settings.rs、runtime/src/{antigravity_launch,owner,host,host/agent_switch}.rs。宿主、设置和原版假端点分段验证，未把三段称为同一次桌面端到端操作。

### AC01 / AC02 · 恢复和接管

runtime/tests/antigravity_wiring_contract.rs，r10-final 五项 model_switch_ 通过，覆盖忙碌切换及回退后独立任务接管、陌生来源、错误模型和同卡往返。r10-revert 额外加强同一个 managed_neon_effort 用例，真实宿主加替身 CLI 验证 Astra 不支持档位、禁止个人窗口及 xhigh，低档新卡启动后改默认 medium，重开旧卡仍 low、原 ID 和绑定不变。转 Astra 无 --effort，报告错误模型后回退到原 Neon low，未代发输入。草稿 A 不变。第七、八轮官方订阅停止结论不变，本轮没有任何真实模型请求。

### AC03 · 四端监工逐项证据

r10-final 真实 RuntimeHost、PTY、原生 mt-foreman 与隔离假主端和假 Codex 执行者。文件信号只控制测试时序，各主进程自行发起。每项均核对当前端、稳定卡 ID、执行者嵌套派活被拒、主端读到进度、等待问题、回答、结果、原卡所有权、单次执行和一份持久化 accept 结论。

|主会话|隔离测试|结果|
|---|---|---|
|Claude Code|supervisor_claude_main|通过|
|Antigravity|supervisor_agy_main|通过，另有重启接管|
|Codex|supervisor_codex_main|通过|
|DSH|supervisor_dsh_main|通过|

首次 r10-super 和 r10-super2 中 DSH 替身缺少合法配置映射，Codex 未消费模拟输入；改用合规映射、独立假执行者路径与文件同步。r10-super3 四项通过，r10-final 加强进度、验收读回后仍通过。r10-final 宿主共 10/10，另有 disabled_and_nested_dispatch 1/1（start/send/resume/models 拦截）。未验证四种真实模型主动决定派活，也未证明另外三端重启接管。第二轮原四项失败和第六轮进程补证仍分别保留。

### 未消除的差异和最小下一步

- agy 单卡窗口仍拒绝。r10-list-astra、r10-list-gemini-4-neon 用进程 --settings 的 models.list 声明 maxTokens、maxOutputTokens、supportsThinking，均报 unknown setting "models"。未改管理员配置。请求 maxOutputTokens 属输出上限，目录窗口为供应商声明容量，可供切换预检，不能证明单卡输入预算生效。需正式的进程级目录或预算接口及真实超限行为证据。未验证独立摘要。
- DSH 0.2.2-rc.1、dsh-tui 0.19.0。随包 dsh-agent-preset/README.md 声明 config.plugins，dsh-web-app/presets/standard.patch.yml 第 69–81 行把 compaction-basic 和 command-compact 放在独立组。TUI 模板停用顶层。用全新 synthetic profile（dsh-base、禁用顶层、加随包 standard 声明）对照 --dump-config，见 r10-dsh-summary。对 preset-standard 的局部 plugins 补丁写入假摘要目标后，persona、command-compact 和 tool-result-pruner 同时丢失。此方案会损失策略，未接入。需可定位当前实际 preset 且逐项合并的正式接口，或单独评估可验证无损的临时整组覆盖。没有修改用户 preset。第三轮顶层独立摘要仍保留，标准 preset 自动、手动、空白拒绝、冷恢复均未验。
- Claude 保留角色、搜索、窗口、压缩和原登录。Codex 第三方独立摘要仍只具第三轮协议模拟证据，需另行批准受控 Responses 服务及空白结果校验。单供应商现为单地址，各协议只能复用兼容地址；多地址涉及逐端绑定、地址变更复核与密钥授权边界，未扩展。
- Claude --resume、Codex 已绑定恢复、DSH --resume 可复用原身份入口，但未证明换目标后的实际请求与失败退回。各端仍需目标回读、容量检查、审批中止和独立任务接管证据，未把同源直切改成中断。官方账号选择限制同第六轮，未增加全局登录变更。

### AC06 · 复测

在 apps/native，沿用前述 gate_cargo 离线、空 HOME 与禁外联沙箱，tmp 取独立工作树根以缩短本机套接字路径。原版脚本只使用本机合成数据，内部另建临时目录。r10-check 桌面编译通过，有既有警告。无安装、发布或提交。

```sh
tmp="$(cd ../.. && pwd)"
gate_cargo test -p matou-native-core --test provider_config_contract -j 4
gate_cargo test -p matou-native-desktop --lib -j 5 -- agent_settings::tests provider_settings::tests --test-threads=2
gate_cargo test -p matou-native-runtime --test antigravity_wiring_contract --test foreman_process_contract -j 4 -- supervisor_ managed_neon_effort model_switch_ disabled_and_nested_dispatch --test-threads=2
gate_cargo check -p matou-native-desktop -j 5
d=$(mktemp -d "$PWD/target/gate/r10.XXXXXX")
env -i HOME="$d" TMPDIR="$d" PATH=/usr/bin:/bin /usr/bin/python3 -IB scripts/check-agy-resume.py "$HOME/.local/bin/agy" --effort
```

## 第十一轮 · standard 完整对照和另外三端原版跨商验证

本轮只增加隔离验收脚本，未开放新产品入口。所有请求仅发往本机模拟收件方，原版 CLI 每次新进程，仅当次假 key，空 HOME、独立数据根，未使用真实账号。命令行试验中的返回 A 是测试程序显式重启并发送一个新的合成问题，不是宿主自动回退，也没有代发上一条问题。

### AC04 / AC05 · DSH standard

- r11-dsh。DSH 0.2.2-rc.1 原版 --dump-config，合成 dsh-base、已禁用顶层、随包 dsh-web-app/presets/standard.patch.yml 和非默认策略。只对本次合成的唯一 preset-standard 中的 compaction-basic 插入 summarizationProvider 和 summarizationModel。首次纯字节比较发现 CLI 添加来源注释，最终精确还原该单条注释、去掉唯一两字段后，完整导出逐字节相同。顺序、persona、command-compact、工具裁剪、!!js 开关、保留比例和其他型号策略均未变。新进程重载相同，撤销临时 --patch 后与基线完全相同。
- 从二次导出解析唯一启用的子插件和主模型，交给原版 compaction-basic 与 Session。模拟计量、模型流和存储。自动压力和手动调用均只向 B 请求一次，空白拒绝并保留旧段。每项通过管道将合成事件交给独立 Node 进程冷重放，核对原 ID、主模型 A、尾段、成功摘要或失败原文。未验证 TUI 手动命令分发、真实落盘后续推理或已挂载的 standard 服务。
- 产品仍拦截。合成试验需要把整段插件声明写入临时文件，不能复制用户的真实插件配置。随包 dsh-agent-preset-registry/README.md 的 presetForSession 和 serviceFor 依赖运行中的 Session 与已绑定作用域；dsh-tui/cordis.patch.yml 471–475 还存在偏好优先级。导出列出的 standard 不能证明当前卡实际采用它。最小接线条件为从受支持的运行时服务只回读当前 preset 与有效压缩策略，并能仅覆盖该实例两字段、核对无损；现有顶层路径不变。

### AC01 / AC02 · 原版独立进程、两端口、同 ID

- Codex 0.169.1，r11-codex。按 runtime/src/codex_launch.rs 的地址哈希生成不同 provider，exec resume 只配置 B 报 modelProviderNotConfigured，同时声明 A、B 并选 B 报 Cannot change this thread's model provider。两次均无模型收件。每次切回 A 都验证原 thread ID、/v1/responses、gpt-5.4、A 假鉴权和完整既有问答，未见被拒的 B 问题。负例通过，跨商能力不通过。保留中断前拦截，等待官方同线程换 provider 支持，不复用旧 ID 指代另一地址。
- Claude Code 2.1.346，r11-claude。--bare、禁工具、API key 模式。A Sonnet 4.5 → B Haiku 4.5 → A 同 session ID，每次各一条 /v1/messages，接收方、型号、假 key 和历史匹配。B 故意返回 400，单次 CLI 调用收到三次同标记请求；A 再恢复成功并收到已发送的失败文字。脚本最后的唯一请求断言明确失败，不能认定无重复。裸模式未走产品角色、插件和交互启动链。需先核对无输入恢复后的有效路由及失败重复请求，再接宿主确认。
- DSH 0.2.2-rc.1，r11-dsh-switch。headless --session-id 和按端临时 --patch，A→B→A→B 拒绝→A 共五进程，逐次核对同 ID、/v1/chat/completions、对应假鉴权、型号及收到的历史。B 返回 400 时一条请求，恢复 A 时含失败问题。首轮收到两条，分别是三条和两条消息结构，均含首问；符合随包 dsh-session-title-first-prompt-llm/README.md 描述的辅助生成行为，未单独证明用途。首次探测缺包解析与工作区边界，改为仅在新夹具链接已装依赖并设空仓库边界，未安装依赖。此 headless 配置不是 standard 验收。runtime/src/dsh_events.rs 的 DshIdentity 仅有 ID、持久化、cwd，owner.rs 在 ready 时没有观察到目标型号。最小接线先补 TUI 无发言恢复时的实际接收方和型号回读，再接确认、容量预检、失败回退及在途接管。
- 以上均未证实三端真实终端在途审批、草稿和独立任务跨换商重启。未新增网关，未改同源直切语义。AC03 沿用第十轮四端隔离通过与历史四项失败，未重复运行。

### AC06 · 复测命令

在 apps/native，macOS，使用本机现有 Node 安装。三个换商脚本由 switch_fixture.py 限制子进程只读安装包和合成根、只连当次回环端口。Claude 最终断言预计非零，单列执行。只在隔离条件下运行。

```sh
d=$(mktemp -d "$PWD/target/gate/r11.XXXXXX")
nodeRoot="$HOME/.nvm/versions/node/v24.13.0"
pkg="$nodeRoot/lib/node_modules/@deepseek-ai/dsh"
env -i HOME="$d" TMPDIR="$d" PATH=/usr/bin:/bin sandbox-exec -p '(version 1)(allow default)(deny network*)(deny mach-lookup (global-name "com.apple.securityd"))' /usr/bin/python3 -IB scripts/check-dsh-standard.py "$nodeRoot/bin/node" "$pkg"
base="$HOME/.nvm/versions/node/v22.16.0"
bin="$base/lib/node_modules/@openai/codex/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex"
/usr/bin/python3 -B scripts/check-codex-switch.py "$bin"
/usr/bin/python3 -B scripts/check-dsh-switch.py "$nodeRoot/bin/node" "$pkg"
/usr/bin/python3 -B scripts/check-claude-switch.py "$base/bin/claude"
```

## 第十二轮 · DSH 交互恢复门槛与原卡接管

### AC01 / AC05 · 原版交互终端未通过，维持中断前拦截

- scripts/check-dsh-switch.py --idle-tui 和 scripts/dsh_idle_fixture.py。空 HOME、新 DSH_HOME、假密钥、双回环端点，先用原版 headless 建立有真实本地 ID 的合成 A 会话。随后用原版 DSH 0.2.2-rc.1 加 dsh-tui 0.19.0，临时 standard 组合、观察插件与 B 配置，PTY 指定 --resume 原 ID，写入终端 0 字节。只链接已装包，未改第三方程序。观察副本从 Matou HUD 已用的 agent.model.current() 额外提取 provider，未改产品。公开 dsh-agent/lib/types/model-selection.d.ts 说明它是选中值，可能回退到启动选项，不能单独证明请求落点。
- 早期合成环境缺依赖解析、插件清单和回环监听。补齐隔离夹具后，r12-tui 与 r12-idle 仍显示 dsh-tui 的 sessionize.js 导入 dsh-llm 时缺 ToolCallId 导出。就绪快照 0，B 无模型收件，限时结束本次测试进程。仅适用于这套隔离组合，不能推断用户环境同样故障。未验证交互端原 ID、实际生效目标、下一轮收件、历史及切换失败回退。第十一轮 headless 证据不外推。下一步需要兼容且可在空环境独立运行的原版 TUI 与依赖组合，再查恢复读回与下一条合成请求。未安装、未手动替换依赖或改变默认。
- 主端和底栏未开放换商。新增负例在恢复后查 InspectAgentModels 仍返回 unsupported；直接 ConfirmAgentModelSwitch 也在中断前返回 blocked，原卡可继续监督。未做正式客户端或双主题视觉测试。

### AC02 / AC03 / AC04 · 新增原生宿主冷重启接管验证

runtime/tests/antigravity_wiring_contract.rs 的 dsh_supervisor_reclaims_waiting_worker_after_bound_cold_restart。真实 RuntimeHost、PTY、原生 foreman，替身 DSH 与假执行者。沿用原受管主模型和独立摘要夹具。首次主进程派出任务，执行者写进度并提问，未回答时撤掉测试新卡默认并关闭宿主。重开恢复同卡、同绑定、同 DSH ID 和不同进程代次，仍用原主模型及独立摘要接收方。向新观察端点注入旧代次高序号的错误身份，不妨碍新进程首条正确身份绑定。拒绝不支持的换商后再读进度、回答、收回结果并验收。断言仅一次启动、一次任务轮次、原卡归属、无多余输入与递归派活、执行者不继承主模型和摘要密钥。该项证明普通冷恢复接管，不证明跨商重启接管。未改生产默认、压缩或既有重启逻辑。

r12-host 四端 supervisor 与两项 DSH 冷恢复加新场景共 7/7；r12-block 追加中断前拦截断言单跑通过；r12-stale 再追加迟到身份单跑通过。历史四项失败仍保留。

### Claude 失败收件归因

r12-claude，Claude Code 2.1.346，裸模式，直接调用原版 CLI，未经过 Matou 派活。一次失败调用出现三个流式 POST，同模型、对话、角色和输出上限，SDK retry-count 均为 0。第 1 次带 thinking-token-count-2026-05-13 与 thinking.display=omitted；第 2 次移除该 beta 标记，请求体不变；第 3 次再去掉 thinking.display。符合原版参数兼容回退，非三个独立任务，不能断言内部决策原因。实际收件仍为三次，保留唯一性断言失败。切回 A 的新问题含此前失败文字。未修改客户端重试行为。Codex 未改动。

### AC06 · 复测

apps/native 下沿用 gate_cargo 离线沙箱，HOME 指向新临时目录，TMPDIR 用独立树根缩短套接字路径。后两条隔离脚本本轮均非零，分别为 TUI 入口失败、Claude 单次收件断言失败。git diff --check 与标识策略通过。

```sh
gate_cargo test -p matou-native-runtime --test antigravity_wiring_contract -j 4 -- supervisor_ shared_main_dsh --test-threads=2
nr="$HOME/.nvm/versions/node/v24.13.0"
/usr/bin/python3 -B scripts/check-dsh-switch.py "$nr/bin/node" "$nr/lib/node_modules/@deepseek-ai/dsh" --idle-tui
/usr/bin/python3 -B scripts/check-claude-switch.py "$HOME/.nvm/versions/node/v22.16.0/bin/claude"
```

## 第十三轮 · Claude 受管切换前置核实与 Claude、Codex 独立任务接管

### AC01 / AC05 · 无界面分段实测，Claude 产品切换仍关闭

- macOS 隔离原版 Claude Code 2.1.346，空 HOME、合成对话、假 key，每个进程只准连自己的一个回环端点。r13-stream-final 由 scripts/check-claude-switch.py --idle-stream 生成。首次 A 请求后，用原 ID 分别启动 B、A 的 stream-json 进程，先仅 initialize，返回 idle 后再观察 0.5 秒，收件均 0。随后在同一进程各送一条合成 user 事件，B 的 claude-haiku-4-5、A 的 claude-sonnet-4-5 各收 1 条 Messages，假 key 匹配，含前序全部问答，结果 ID 一致。再启动 B、A 只初始化并关闭，收件仍为 0。共 3 次合成推理收件。没有运行码头底栏或模拟用户按键。
- initialize 回包内 session_state 为 idle，未提供可核对原 ID、实际型号的一对字段，account.apiProvider 不能区分两端。原版空环境隔离 PTY 试验 r13-idle 停在首次主题选择，B 和 A 各观察 6 秒无请求，也没拿到 SessionStart 或状态栏回报。无界面关闭再开不能证明交互取消、失败回退或运行中断。owner 的 observe_claude_model 还需结合网关解析角色，首次状态栏样本仅建立比较基线，不能拿角色名、启动计划或旧绑定认定新接收方。
- r13-failure 原单次断言仍失败。B 400 后单个原版进程发了 3 次，依次去掉 thinking-token-count 测试特性和 thinking.display。切回 A 后收到过 ASK_FAIL。r13-gateway 现有原生 Messages 路由与不重放单测 2/2，不能据此保证原版客户端只请求一次。
- 维持原判，Claude 与 Codex 宿主 Inspect 返回 unsupported，Confirm 在中断前拒绝。未改 UI、默认、角色优先级或官方登录。若继续，需可合法完成首次引导的独立空白交互环境，取得无输入的同 ID、实际型号和当前网关映射，再验证失败回退。若要把成功改为等用户下一次发送后确认接收方，需另行产品裁决，本轮未采用。无实机界面签收。

### AC02 / AC03 / AC04 · 接管和隔离

- 产品修复 runtime/src/foreman_process.rs 的 remove_card_gateway。r13-managed 在受管 Claude 主卡复现执行者继承主卡连接环境的组合断言失败。现有探测、独立监督进程及执行者启动边界移除主回调地址、令牌和类型，在 Claude 卡来源下剥离 Anthropic 地址、认证和角色模型环境。只修改子进程环境。未改全局配置，也不推断其他旧式供应商环境已全部隔离。
- runtime/tests/antigravity_wiring_contract.rs 新增两端 supervisor_*_reclaims_after_cold_restart。真实 RuntimeHost、PTY、原生 Foreman、合成身份回调和 CLI/执行者替身。Claude 主卡在新启动及恢复均得到假 Messages 配置，Codex 使用共享 Responses 路由。等待问题时关宿主，再开原卡，校验恢复参数、原会话 ID、卡和绑定相同、进程代次不同，旧回调被拒、原问题未被代答，拒绝切换后仍可查进度、答复、取结果及验收。一次启动、一轮、原卡归属、默认快照未变、子进程无所测主卡连接字段。属于普通冷恢复，未实现跨商接管。
- r13-host 初版替身错读 Claude 启动回调并误判参数里的 resume，r13-cold 的 Codex 等待超时。改用当前运行的回调地址、精确参数和替身就绪输出。r13-fixed 12/12 含既有 agy 切换 5 项，进一步加强主卡假配置和共享来源后 r13-shared 7/7。r13-ownership 归属及停用、递归拦截 2/2。历史四项失败保留。
- 另有 r13-roles 和 r13-roles-short 三项 Claude 回归失败。runtime/tests/process_contract/claude_gateway_restart.rs 改用隔离 TMPDIR 短路径后 SUN_LEN 告警消失，给原断言加错误上下文。角色、独立搜索和摘要的冷恢复与分叉有假端点记录，三项均在权限重启后 assert_shell_gone 调用 ps 时 EPERM。未跳过断言，后续权限恢复请求及最终身份未验。需要允许原进程查询的断网隔离环境复跑。

### AC06 · 复测

apps/native 下沿用离线 gate_cargo，空 HOME，TMPDIR 指向独立树根，禁外网仅允许回环和本地套接字。最后两条预期仍非零。无真实模型、正式应用、转派、安装或提交。

```sh
cli="$HOME/.nvm/versions/node/v22.16.0/bin/claude"
/usr/bin/python3 -B scripts/check-claude-switch.py "$cli" --idle-stream
gate_cargo test -p matou-native-runtime --test antigravity_wiring_contract -j4 -- supervisor_ model_switch_ --test-threads=2
gate_cargo test -p matou-native-runtime --test foreman_mail_contract --test foreman_process_contract -j4 -- restored_card_reclaims disabled_and_nested --test-threads=1
gate_cargo test -p matou-native-runtime --lib -j4 -- gateway_routes_messages_and_count_to_distinct_api_keys gateway_merges_target_beta_and_never_follows_or_replays --test-threads=1
/usr/bin/python3 -B scripts/check-claude-switch.py "$cli"
gate_cargo test -p matou-native-runtime --test process_contract -j4 -- gateway_rebuilds_on_cold_resume_fork_and_permission_restart --test-threads=1
```

## 第十四轮 · Claude Code 与 DSH 受管跨商恢复

已接入 macOS 原生底栏 InspectAgentModels → 逐次确认 A → ConfirmAgentModelSwitch → 停止主进程并按原 ID 恢复 → 核对新进程回读。目标不符时按原绑定回退并再次核对，未确认不报成功。启动阶段 deliveryConfirmed 为 false，不能据此声称供应商已收件。没有向终端写命令、重发用户输入或更改新卡默认。仅覆盖满足下列条件的受管第三方跨商。官方、同源直切和独立压缩组合未开放。第十三轮两端全拦截的结论在以下范围内更新。

### AC01 / AC05 原版终端到回环假服务

- Claude Code 2.1.346。按 #7 在核对空目录 /Users/icesword/Documents/AIProjects/matou-agent-settings-1212/apps/native/target/gate/r14.VLt81h/clean/work 后仅一次手工信任该目录，按 #8 仅一次手选本地角色网关占位值 matou-local-role-gateway。未批准工具。该次合成 ID 968d8d81-3050-40b1-bb85-1df52cba5c03 的首次 B 含人工选择，不计静默证据。结束已核对并清理整个 clean 临时 HOME 和 work。
- r14-claude-product 的 084d6577-87d8-4e03-be77-bc6ee696b805 和最终 r14-stock 的 3a1588c3-45cf-4c86-8bfb-36b8007ae729 均用 --resume 原ID，B 用 --model matou-role/sonnet，A 用 --model matou-role/opus。最终样本先无界面合成 A 建历史，再交互恢复 B、A、B、A，四次输入前均 0 请求。后两次另发合成问句，各一次到 /b/v1/messages、/a/v1/messages，均为 shared，分别核对各自假 key 和前文。早期单 key 样本不计跨商证明。
- SessionStart 无实际型号。联合恢复来源、会话 ID、目录、原记录路径、同代 statusLine 版本及用量和现有网关的活动角色映射核实，不能仅看角色名。只允许明确唯一分配、可核价、目录型号和实际型号一致、地址不同的受管 Messages 角色。歧义、旁路权限、缺少网关或回读均拦截。保留原角色、搜索、窗口与压缩规则。原 HTTP 400 后客户端兼容回退三次的唯一请求断言仍失败，未删除，发生在主动发送后。
- DSH 0.2.2-rc.1、dsh-tui 0.19.0。原嵌套 dsh-llm 0.1.0-rc.8 缺 ToolCallId。仅在临时目录装配已有同版 0.2.2-rc.1 依赖和原 TUI，未下载或更改已装包。原有不匹配的安装仍无法据此工作。r14-read 表明仅 patch 会留在 A。现观察插件只在原 ID、工作目录、空闲前台匹配时调用公开 agent.model.select，并读 current() 的供应商、型号、档位及 tokenMeter.measure 的用量。
- r14-effort3 中 64000 窗口虽能回读，发送前压缩失败。按标准策略预留 65536，要求窗口至少 128000 且用量严格小于窗口减预留与窗口 80% 两者中的较小值。r14-recap 中仅 patch 关闭自动回顾仍在静默退回时多发一次推理。依 TUI 随包说明，停止前和启动时只读检查 TUI 设置，限版本 1 且 values 恰为 {"recapOnOpen":false}。未证明的其他设置组合继续拦截，不替用户改动或要求清空其他字段。
- r14-off 在隔离 TUI 明确关闭回顾、128000、high 下通过。无界面 A 初建含标题共两次，另计。交互 --resume 原 ID 的 SILENT B、COLD B、ROLLBACK A 均 0 请求。输入前核实有效目标，随后 B、A、B 故障、A 各一条合成消息，各一次到对应 /v1/chat/completions，保留历史及 ASK_FAIL。这里是发送后 400 再显式回 A，宿主自动退回另由错读替身测试验证。

### AC02 / AC03 / AC04 / AC05 原生分段验收

- r14-release-check 18/18。真实 RuntimeHost 和 GPUI 单测窗口配对，PTY 和独立执行者为替身。含 Claude 与 DSH 各一条成功、一条错读回退，原 agy 五项、四端 supervisor 七项、DSH 冷恢复两项。覆盖菜单、取消与 Esc、逐次警告、单次确认、原卡恢复、独立任务跨重启提问答复与唯一验收、默认不变。Claude 旧回调即使 HTTP 200，宿主仍以 retired-run 拒收。r14-cpair 和 r14-cpair2 曾误查 HTTP 状态和 agy 事件，r14-cpair3 改核 Claude 实际拒收事件后 2/2。
- r14-ui-last 底栏 5/5，r14-lib 路由、拒重放、退役、歧义与容量 5/5，r14-guards 策略与停用防递归各 1/1，r14-provider 配置 17/17。AC03 原四项及新增三项进程失败未消除。未做正式客户端、双平台视觉、真实审批或真实服务验收，未将原版 TUI 与 GPUI 串为一次完整实机测试。
- r14-codex 包装入口退出 127，r14-fixed 使用原版可执行文件，无界面固定供应商 A 同 ID 的 gpt-5.4 → gpt-5.3-codex → gpt-5.4 各一次 /v1/responses，历史连续。未开放 Codex 产品切换，未绕过线程供应商限制。

### AC06 交付和复测

生产改动集中于 apps/native 下 core/src/provider_launch.rs、runtime/src/{host/agent_switch,host,owner,claude_request_gateway,native_hooks,dsh_launch}.rs、runtime/control-assets/providers/dsh/{bridge,hud}.mjs 和 desktop/src/footer_models.rs。配对测试在 runtime/tests/antigravity_wiring_contract.rs。证据在本次运行 logs/r14-*。git diff --check 及 tooling/project-identifier-policy.mjs 通过。

在 apps/native 使用前述 gate_cargo 隔离方式，空 HOME、离线锁定依赖、仅允许 Unix socket 和回环。第二行在 env -i 内加 MATOU_TEST_DESKTOP_BIN，取第一行产生的测试文件名，不带路径，本次为 matou_native_desktop-a0c7827e51b39914。

```sh
gate_cargo test -p matou-native-desktop --lib -j4 -- footer_models --test-threads=1
gate_cargo test -p matou-native-runtime --test antigravity_wiring_contract -j4 -- model_switch_ supervisor_ shared_main_dsh --nocapture --test-threads=2
gate_cargo test -p matou-native-runtime --lib -j4 -- agent_switch::tests gateway_routes_messages_and_count_to_distinct_api_keys gateway_merges_target_beta_and_never_follows_or_replays retired_token_loses_authority --test-threads=1
gate_cargo test -p matou-native-runtime --test dsh_core_contract --test foreman_process_contract -j4 -- dsh_patch_preserves disabled_and_nested --test-threads=1
gate_cargo test -p matou-native-core --test provider_config_contract -j4 -- --test-threads=1
nr="$HOME/.nvm/versions/node/v24.13.0"
base="$HOME/.nvm/versions/node/v22.16.0"
/usr/bin/python3 -B scripts/check-dsh-switch.py "$nr/bin/node" "$nr/lib/node_modules/@deepseek-ai/dsh" --select-tui
/usr/bin/python3 -B scripts/check-codex-switch.py "$base/lib/node_modules/@openai/codex/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex" --fixed-provider
```

Claude 本轮在手工引导后运行 role_turn。未来重建新环境须另获引导授权，入口为 /usr/bin/python3 -B scripts/check-claude-switch.py "$base/bin/claude" --role-tui target/debug/deps/matou_native_runtime-36a7bed2331128f4，按构建替换二进制文件名。未重复引导验证一体化入口。

## 第十五轮 · 固定供应商内的 Codex 同卡换模

### AC01 / AC05 可用范围和原版证据

在 macOS 原生底栏新增明确标为需重启的路径。限受管 Responses 同一来源、同一供应商 ID、同一地址的 gpt-5.4 与 gpt-5.3-codex 互换。只放行已核对的 Codex 0.169.1、空闲、已有会话名、终端标题未自定义、近期历史可确认已完成且可计量的卡。保留每次提醒 A 和取消。原生 /model 仍可手动使用，码头不向终端写入消息。不支持跨商、官方、忙碌或审批中强制切换。只允许已验证的两型号，窗口按卡预算和供应商上限预检，保守要求低于可用窗口的 80%，最多按 258400 计。没有证明触发压缩后的恢复。

- r15-hook 仅依 #9 在独立空 HOME 复现一次生产既有 --dangerously-bypass-hook-trust 参数，唯一合成 SessionStart 接收器没有收到回调，零推理，未批准工具。此项不作成功依据，未改变产品钩子信任策略。其余原版 TUI 试验不带该参数及钩子。
- #10 批准的标题仅作线索。当前进程使用 tui.terminal_title 的 thread-id 和 model，不改全局或用户状态栏。29 字符前缀必须在当前记录根唯一命中。再核对本代 PTY、完整绑定 ID、目录、版本、记录头的供应商、最新 thread_settings_applied 的 thread_id、model_provider_id 与 model。拒绝同前缀两条记录、版本不符、旧代确认、标题不符、供应商变化、未完成或用量不可核实的上下文。历史只检末尾 512 KiB，证据超出范围会保守拦截。读取历史和标题索引在大目录下的耗时未做实机验收。
- r15-tui、r15-purpose2 保留无名线程反例。主动发送后有两次请求，第二次是原版生成标题，输入仅含新问题。原一次断言仍失败，产品拦截无名卡。r15-stock-final 为已有标题的正例。空 HOME、系统禁外联、唯一假 Responses 收件端，先无界面建合成历史，再由原版 TUI 在切换前的准备回合完成自动命名（该回合两次请求单列）。随后静默 B、静默 A、B、A 四次恢复均为同一完整线程，输入前回读实际型号、历史和提供商，推理请求均为零。后两次仅在上述检查通过后由测试夹具分别发一条合成问题，各收到一次，假 key、前文和收件型号匹配。没有生产代发。静默返回与下述宿主错误自动回退分开验证。
- r15-pair 至 pair3 首轮替身错误输出字面转义串，未被采信。修正替身输出真实 OSC 后 r15-pair4 两项通过。r15-all 扩展后 20/20。r15-locked 一次 19/20，冷启动测试读取到刚创建的空标记。改用临时文件写完再原子改名，原型号断言保留。最终结果见下文。

### AC02 / AC03 / AC04 实际消除与保留

- 新增两条原生宿主和 GPUI 配对测试。真实 Inspect 菜单、Esc、取消、单次确认、同卡绑定、错读改回原模型并再次核实、旧请求拒绝、假执行者跨重启继续提问和唯一验收、冷重开仍按本卡选择、新卡默认未变。PTY 用替身。原版与宿主分别验证，未完整串联，未验真实账号、正式桌面、双平台视觉及真实任务。
- AC03 在原回环及 Unix socket 限制上仅增加 (allow process-info*)，七项原断言均未通过。r15-six 六项退出核对 EPERM，r15-seven 的静默网络活动仍超时，退出 3 而期望 0。r15-ps 最小复现仍拒绝执行系统 /bin/ps，系统文件有 setuid 位。无法仅由此认定静默超时唯一原因。未复制 ps、未撤销隔离。需要保留禁外联且能直接执行系统进程查询的环境。
- DSH 0.2.2-rc.1 / TUI 0.19.0 有新回读证据。r15-dsh-final 通过公开 agentPresets.presetForSession、composedPreset 和 serviceFor(agent, 'compaction').config 验证预设。合成会话未显式记录选择，实际挂载 standard，原策略 4096 和 0.16 与两个独立摘要字段均可读，主模型仍为 A。首次静默及冷恢复各 13 个快照、零推理。仅在合成声明里改两字段，前后 dump 去掉这两行逐字节相同，重载完全一致。未改用户预设。
- 早期合成整组对照 r15-diff、r15-preset2 发现来源注释差异。#10 只准排除紧邻 - id: preset-standard 的一行，从 "# == <profile>/cordis.patch.yml" 到 "# == <profile>/cordis.patch.yml, patched by <overlay>"，位置、路径、格式及换行都须核实。本次最终夹具未用该豁免。随包 dsh-agent-preset-registry/README.md 第 48 行说明声明只读，dsh-compaction-basic/lib/types/index.d.ts 的 config 为只读。第十轮已证局部 plugins 补丁会丢兄弟插件。没有满足不替换整组的实例级写入接口，保持标准版产品拦截。未证明本轮 TUI 的自动、手动和空白拒绝，沿用第十一轮引擎证据，未扩大旧顶层能力。
- agy 本机仍为 1.5.30。r15-agy 和 r15-agy-models 只在空目录禁网读取版本和帮助，未见单卡窗口入口。未测试其他版本，维持第十轮边界。

### AC06 文件与复测

代码在 apps/native 的 runtime/src/{codex_launch,codex_events,host,host/agent_switch,owner,owner/codex_model}.rs、desktop/src/footer_models.rs、runtime/tests/antigravity_wiring_contract.rs 与 scripts/{check-codex-switch,codex_idle_fixture,check-dsh-switch,dsh_idle_fixture}.py。首次替身测试中标题查找曾遍历工作目录的全部上级，可能尝试读取隔离根外的配置，日志无法确认是否读到，未输出配置内容。已限定到声明的 HOME 和项目层，并在最终宿主回归额外禁止读写真实 .codex、.claude、.dsh、.gemini 目录。无真实模型或账号操作，未修改全局设置。

下列命令在 apps/native 使用第十四轮隔离函数，manifest 为 Cargo.toml。HOME 设本轮新建空目录，TMPDIR 设独立树根保证 socket 足够短。配对时在 env -i 内传 MATOU_TEST_DESKTOP_BIN=matou_native_desktop-a0c7827e51b39914（按构建更新，仅文件名）。七项单独执行，避免首个目标失败后 Cargo 停止。

```sh
gate_cargo test -p matou-native-desktop --lib -j4 -- footer_models --test-threads=1
gate_cargo test -p matou-native-runtime --test antigravity_wiring_contract -j4 -- model_switch_ supervisor_ shared_main_dsh --nocapture --test-threads=2
gate_cargo test -p matou-native-runtime --lib -j4 -- codex_title_ codex_status_line_preserves agent_switch::tests --test-threads=1
gate_cargo test -p matou-native-core --test provider_config_contract -j4 -- --test-threads=1
gate_cargo test -p matou-native-runtime --test process_contract -j4 -- codex_launch_rolls_back_missing codex_permission_switches_keep_card codex_fresh_permission_restart_confirm gateway_rebuilds_on_cold_resume_fork_and_permission_restart --test-threads=1
gate_cargo test -p matou-native-runtime --test foreman_process_contract -j4 -- macos_network_activity_prevents --test-threads=1
sandbox-exec -p '(version 1)(allow default)(deny network*)(allow network* (local unix-socket)(remote unix-socket)(local ip "localhost:*")(remote ip "localhost:*"))(allow process-info*)' /bin/ps -p $$ -o pid=
base="$HOME/.nvm/versions/node/v22.16.0"
nr="$HOME/.nvm/versions/node/v24.13.0"
codex="$base/lib/node_modules/@openai/codex/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex"
/usr/bin/python3 -B scripts/check-codex-switch.py "$codex" --named-tui
# --fixed-tui 保留无名线程失败反例
/usr/bin/python3 -B scripts/check-dsh-switch.py "$nr/bin/node" "$nr/lib/node_modules/@deepseek-ai/dsh" --preset-tui
```

最终 r15-release 20/20，r15-ui2 5/5，r15-lib 5/5，r15-provider 17/17。r15-identifiers 与 git diff --check 通过。上述为定向检查，七项失败和无名线程反例未计入通过。

## 第十六轮 · DSH standard 独立压缩与 Codex 无标题卡

本轮两项用户决定替代第十五轮的展示名门槛和 standard 声明不得临时写入的限制。仅限当前独立树 macOS arm64，空 HOME、合成数据、无外联、无真实模型或账号。未改全局默认、已安装包或用户 profile。未打包、安装、提交。

### AC01 / AC02 / AC05

- Codex 0.169.1 固定受管 Responses 供应商内，空闲且有可计量的已完成回合时，未命名卡可与已命名卡一样逐次确认重启。保留草稿 A、容量、接收方和版本检查。展示名不再参与判断。终端标题中的 ID 前缀与型号仍须结合本代 PTY、隔离记录根内唯一匹配、完整 thread ID、目录、供应商与实际 thread_settings_applied 交叉核对。未放宽跨商、官方、忙碌或审批限制。
- r16-fixed-2 / r16-named-2 为原版隔离 PTY、假回环 Responses。两组无输入切换和回退各 0 对话、0 标题。无标题切到 gpt-5.3-codex 后，合成首问 1 对话、1 标题，回 gpt-5.4 后 1 对话、0 标题。具名组建样时另计 1 对话、1 标题，切后首问及切回首问各 1 对话、0 标题。首次无界面建线程各另 1 对话。回读同 ID、型号和历史。替代旧的总请求数等于一次的断言，严格要求对话一次、目标和上下文正确，标题必须同时匹配生成标题的提示和输出 schema 并独立核对数量、目标及输入。初次测试标题计数变量与终端标题列表重名，已分开后复跑。
- r16-pair 20/20。原生 GPUI 单测窗口与 RuntimeHost 配对，CLI 和执行者为替身。缺少标题索引时菜单可选，覆盖确认、错型号回退、原卡冷恢复、迟到事件、唯一接管验收和新卡默认保护。重复前缀、错供应商仍拒绝。r16-lib 5/5，r16-ui 5/5 含取消不发送及接收方变化拦截。分段验证，未在正式桌面、Windows、真实账号或真实执行者上签收。

### AC04 / AC05

- macOS 原生设置沿用 DSH「检查并选择压缩模型」。新卡与冷恢复均重新预检。限定已验证的唯一 standard 声明，顶层禁用保持不变。仅在应用私有目录内为本次 --patch 使用 0600 临时文件，模型补丁作对照，完整 dump 限内存。插件声明不经整体重序列化，只覆盖 summarizationProvider 和 summarizationModel。除 #10 指定的紧邻 preset-standard 的单条来源注释外逐字节比较，拒绝禁用、冲突、无法唯一识别或其他变化。检查文件随探针结束删除，启动文件由观察插件加载后立即删除，注册临时目录随运行释放。就绪前阻断输入，核实当前卡实际挂载 standard、摘要服务目标和主型号。未确认则停用该次启动。未验证宿主与子进程同时遭强杀时的清理。独立摘要卡仍不支持同时跨商换主模型。
- DSH 0.2.2-rc.1、TUI 0.19.0，临时装配已有同版依赖，未修复全局依赖不匹配。r16-live / live2 首次探针未给合成 TUI 包只读权限，观察到的插件开关不同而拒绝。live3 夹具引号错误。修正夹具后 r16-final 原始 standard 两次恢复通过。r16-fresh 带自定义 headroomTokens、retainRatio、其他模型策略，原生补丁接原版隔离 TUI。同 ID 静默恢复、再次冷恢复、新 ID 空卡各 13 个快照，均回读主模型 fixture-A 与指定摘要目标，各 0 新推理，空卡未发送故 persisted=false。建样阶段另有两次本机假收件。验证了 0600、就绪时文件已删除、profile 原字节及 persona、command-compact、tool-result-pruner 保留。
- r16-fresh 还把原生生成的合成策略交给原版 compaction-basic 和 Session，计量与 LLM 使用替身。自动、手动、空白各调用 summary-b 一次，空白拒绝且保留旧段，正常保留尾段，主模型不变，另起进程回放通过。没有在真实 TUI 中手动键入压缩命令。r16-engine 为独立引擎对照。r16-negative 2/2，r16-registry 覆盖错误 preset、服务缺失、目标不符和覆盖冲突。r16-provider 17/17。agy 窗口维持第十五轮帮助证据的限制。

### AC03 / AC06

- r16-guard 两项通过，原生 DSH 观察补丁与停用、递归派活保护。r16-ps 单次最小复现仍在执行 /bin/ps 时返回 Operation not permitted，状态 71。未放开其他权限，未重跑原七项，六项退出核对和一项静默活动仍未过，不能据此判定静默超时的唯一原因。
- 代码位于 apps/native 下的 core/src/provider_config.rs、provider_config/{agents,dsh_standard}.rs，runtime/src/{host,owner,dsh_launch,codex_events}.rs、owner/codex_model.rs、runtime/control-assets/providers/dsh/bridge.mjs、desktop/src/footer_models.rs。测试见 runtime/tests/antigravity_wiring_contract.rs 及 scripts 下的 Codex、DSH 隔离夹具。r16-identifiers 与 git diff --check 通过。
- 在 apps/native 使用前轮同一禁外联 gate_cargo 环境和第十五轮二进制变量，bin 名按本机编译输出取值。系统 ps 单次命令仅作失败记录。

```sh
env -i HOME="$d" /usr/bin/sandbox-exec -p '(version 1)(deny default)(deny network*)(allow process-info*)(allow process-exec (literal "/bin/ps"))' /bin/ps -p $$ -o pid=
gate_cargo test -p matou-native-desktop --lib -j4 -- footer_models --test-threads=1
desktop_test=matou_native_desktop-a0c7827e51b39914
gate_cargo test -p matou-native-runtime --test antigravity_wiring_contract -j4 -- model_switch_ supervisor_ shared_main_dsh --nocapture --test-threads=2
gate_cargo test -p matou-native-runtime --lib -j4 -- codex_title_ codex_status_line_preserves agent_switch::tests --test-threads=1
gate_cargo test -p matou-native-core --lib -j4 -- dsh_standard
gate_cargo test -p matou-native-core --test provider_config_contract -j4 -- --test-threads=1
gate_cargo test -p matou-native-runtime --test dsh_core_contract --test foreman_process_contract -j4 -- dsh_patch_preserves disabled_and_nested --test-threads=1
for mode in --fixed-tui --named-tui; do /usr/bin/python3 -B scripts/check-codex-switch.py "$codex" "$mode"; done
pkg="$nr/lib/node_modules/@deepseek-ai/dsh"
for mode in --standard-runtime --standard-policy; do /usr/bin/python3 -B scripts/check-dsh-switch.py "$nr/bin/node" "$pkg" "$mode" target/debug/deps/matou_native_runtime-36a7bed2331128f4; done
```

## 第十七轮 · agy 网关认证边界（未签收）

AC01 未验证。只检查了指定隔离根目录存在，未进入 profile，未读取登录状态、凭据或历史。未启动 agy、监听端点或执行官方对照。openai、genai 两组均无样本，Authorization、x-goog-api-key、Cookie 等请求头的有无与值类型均未知。零真实模型调用、零外联，无 mock 和请求日志留存。此前同配置回环结果不能回答登录后是否会携带官方认证信息。既不认定安全，也不认定泄漏。

AC02 仅据本树资料。禁外联，未下载、运行或在线核对项目。第八轮所引 [CLI 认证说明](https://antigravity.google/docs/install/?tab=cli) 与 [更新记录](https://antigravity.google/docs/changelog/?tab=cli) 缺少本次版本两种协议的独占认证约定。

- [CLIProxyAPI 固定提交](https://github.com/router-for-me/CLIProxyAPI/tree/f7ae8feeb3710319f524730849fbe32fde1751e4) 在本树 [既有路由验收](../model-router-subscription-quiet-verification.md) 记录为 8.0.69，涉及独立订阅路由及补丁。代理自身的认证边界不能代表原版 agy 网关行为。
- agy-lab、free-antigravity-cli、kelvinzero fork、antigravity-add-model、12errh/antigravity-proxy、opencode-antigravity-auth 在本树未找到固定版本资料。实现、凭据接触范围和版本依赖均未核对，不据项目名称推断。需离线提供相应版本的公开说明或维护方审计材料。

AC06 仅追加脱敏交接。维持第十六轮产品状态。判定仍需对应版本的官方认证契约或维护方以合成身份完成的双协议测试证据。

## 第十八轮 · 官方 Neon 与本机模拟网关往返（协作运行 19）

- AC01 未签收。本轮只使用指定测试账号的独立 HOME、配置根、空工作目录和清空继承变量的环境。原版 agy 版本核对为 1.5.30。login --status 返回 0 且显示 Google OAuth，未输出账号资料。此结果无法单独确认服务端授权和推理可用性。
- 单次 models 查询达到本轮设置的 25 秒进程超时，未取得可核验的 Neon 型号。原因未确定，不能推断账号失效或型号下架。按失败即停执行，未重试，未沿用旧型号清单。官方推理回合 0/2，未发送合成短句，未创建实验会话，未启动模拟网关。同 ID、两向历史与官方复述均无样本。
- AC06 仅记录脱敏预检结果。监工另行报告的请求头检查未在本轮重做，不作为历史恢复证据。未改产品或登录设置。

## 第十八轮续验 · 官方 Neon → 本机 Astra → 官方 Neon（协作运行 20）

AC01 本次隔离样本通过。上次预检停止时官方 0/2。本次监工已重新查到四个 Neon 档位，采用 gemini-4-neon-low。原版 agy 1.5.30，独立测试账号 HOME 与配置根、空工作区、清空继承环境。预检超时 60 秒。每段单独启动，stream-json 的 init.conversation_id 全值在内存中逐段比较，完全相同。只保留 SHA-256 前 16 位 fe4b8cd910de3490。

|段|操作|实测|
|---|---|---|
|官方 1|登录状态 Google OAuth，指定 Neon low，要求记住 ORBIT-435660 并只回 OK|退出 0，结果 OK，新 ID|
|本机模拟|指定原 ID，GenAI 网关 astra，随机占位 key，限制网络仅回环，提问不含原暗号|一次本机收件，按顺序见 user 含 ORBIT-435660、model 含 OK、user 问暗号、另一个 user 段未命中标记。mock 回 ASTRA-ad6e22，CLI 退出 0，结果一致|
|官方 2|停止 mock，全新进程不带网关配置，复核 Google OAuth，指定 Neon low 和原 ID，只问上一条助手回复中的暗号，问题不含答案|退出 0，结果 ASTRA-ad6e22，精确匹配|

AC06 官方推理回合 2/2，按官方 CLI 发问计数，无补试，不推断底层网络请求数。仅合成短句，无真实第三方调用。型号为 CLI 显式选择，未独立审计官方服务端路由。证明本版无界面原 ID 双向历史连续，未验证真实第三方、交互终端、产品切换或凭据隔离。未记录请求头、身份或完整会话 ID。未改产品代码、登录设置或放开生产入口。

## 第十九轮 · agy 官方订阅与受管 Astra 原卡往返（协作运行 21）

### 本轮范围与限制

- 新增 macOS 原生底栏的逐次确认重启。仅 agy 1.5.30 的 gemini-4-neon-low 与已声明 Gemini 协议、模型 astra、有效地址与容量的受管供应商。官方标识 agy-google-oauth 不创建供应商记录，官方内部换模提示手动 /model。网关间原有切换另行保留。未修改用户登录、其他卡或全局默认。
- 仅在能确认当前来源、原会话历史和 Google OAuth 时给出官方选项。官方容量来自这张卡本代状态栏实际报告的窗口，随原绑定保留。跨来源还取网关声明、当前窗口和隔离实测 Astra 32768 的较小值。直接用网关新建且无 Neon 窗口证据的卡，仅能显示容量未知的官方选项，确认也会被拦住。未据此推断真实第三方容量。其他系统、版本、协议、型号、无法核实的配置根或登录状态均不开放本组合。
- 实际账号证据仅沿用第十八轮续验（运行 20）的原版无界面官方 2/2、同 ID 和双向暗号。请求头来自监工另测，包含未解释的扩展头，本轮未读取、验证或保证凭据隔离。本轮没有使用真实账号、已登录测试根、官方模型或真实第三方。未验证官方交互式终端、真实网关收件、正式桌面双主题、Windows 或线上耗时。门槛依赖本地版本与登录输出格式，任一状态查询超过 900 毫秒将阻断；宿主预检同步运行，真实负载下的响应仍待确认。

### AC01 / AC02 / AC05

- Inspect 与 Confirm 复核版本、原卡代次、绑定、历史、容量和配置版本。启动沿用当前 HOME 下的 .gemini 和 --conversation 原 ID。切回官方清除网关与 Gemini 覆盖。启动核实 CLI 来源，原生状态栏钩子只附传输来源摘要，按当前代、工作目录、双 ID、版本、实际型号和来源摘要确认。来源由同配置的 CLI 登录状态及子进程环境交叉判断，状态栏本身不直接提供 OAuth 身份，成功不表示已向远端发出消息。
- r21-suite 25/25。真实 GPUI 单测窗口与 RuntimeHost 配对，替身官方端及假执行者。两向菜单、取消、Esc、逐次草稿 A、同 ID 冷恢复、新卡默认不变、旧代拒绝、拒绝 1.5.31、无登录与官方内部重启。忙碌换商、网关地址错读回退，独立任务均只派一次，原卡答疑并唯一验收。r21-negative 另 2/2，回切官方读成 medium 后退回 Astra 并核实，缺 Neon 容量不停止原网关卡。
- r21-suite 中两项 stock_gateway 使用隔离原版 1.5.30 TUI、合成历史和回环监听。官方源由替身报告，目标端为原版 Astra，核实原 ID、型号、来源、成功状态和无推理连接；另有原网关间无输入往返。r21-ver 为空账号原版合成网关历史及窗口观测。r21-ui2 底栏 5/5。以上分段证据不能代替完整真实账号 GUI 往返。
- 早期 r21-pair 的测试临时路径过长，控制 socket 未启动，改用短 TMPDIR。r21-extended 先等身份再等最终状态，可能丢掉同一批事件，原版项超时。改为同时收集并逐项断言身份和结果，r21-stock2 两项及 r21-suite 复跑通过。

### AC03 / AC04 / AC06

- r21-contract 18/18，r21-provider 17/17，r21-foreman 停用与递归拦截 1/1。受管任务子进程增加协议变量清理。前轮七项进程类失败仍保留，本次未重跑。未打包、安装或提交。
- 文件在 apps/native 下。runtime/src/host/agent_switch.rs、host.rs、owner.rs、antigravity_launch.rs、antigravity_events.rs、native_hooks.rs、foreman_process.rs，desktop/src/footer_models.rs，runtime/tests/antigravity_wiring_contract.rs。
- 本树根目录复测示例，原版用例依赖 macOS 沙箱，不能在真实 HOME 直接运行。配对参数用本树当前 desktop 单测二进制文件名。新增两项负例可与原 25 项一并选择。

```zsh
lab="$PWD/apps/native/target/gate"
test_home="$(mktemp -d "$lab/agy-test.XXXXXX")"
bin="$(dirname "$(rustup which cargo)")"
cli="$(which agy)"
sb='(version 1)(allow default)(deny network*)(allow network* (local unix-socket)(remote unix-socket)(local ip "localhost:*")(remote ip "localhost:*"))(deny mach-lookup (global-name "com.apple.securityd"))'
sb="$sb(deny file-read* file-write* (subpath \"$HOME/.codex\")(subpath \"$HOME/.claude\")(subpath \"$HOME/.dsh\")(subpath \"$HOME/.gemini\"))"
function gate_21() {
  env -i HOME="$test_home" TMPDIR="$PWD" PATH="$bin:/usr/bin:/bin:/usr/sbin:/sbin" \
    CARGO_HOME="$lab/cargo" CARGO_PROFILE_DEV_OPT_LEVEL=0 MATOU_TEST_AGY="$cli" \
    MATOU_TEST_DESKTOP_BIN="$desktop_test" sandbox-exec -p "$sb" \
    cargo test --offline --locked --manifest-path apps/native/Cargo.toml -j4 "$@"
}
gate_21 -p matou-native-desktop --lib -- footer_models --test-threads=1
desktop_test=matou_native_desktop-a0c7827e51b39914
gate_21 -p matou-native-runtime --test antigravity_wiring_contract -- model_switch_ supervisor_ shared_main_dsh stock_gateway --include-ignored --nocapture --test-threads=2
gate_21 -p matou-native-runtime --test antigravity_contract -- --test-threads=2
gate_21 -p matou-native-core --test provider_config_contract -- --test-threads=1
gate_21 -p matou-native-runtime --test foreman_process_contract -- disabled_and_nested --test-threads=1
```

## 第二十轮 · agy 按本卡官方型号与已声明网关型号往返（协作运行 22）

本节取代第十九轮的单一型号对和固定 32768 容量限制。保留 macOS、agy 1.5.30、Google OAuth、历史可恢复、原 ID、代次、绑定、配置版本和逐次重启确认条件。官方内部选型仍用原生 /model。

### AC01 / AC02 / AC05

- 本卡第一次可信的官方状态栏回读把型号和窗口共同写入绑定 agentOfficial。网关状态和后续窗口变化不能覆盖这对值。切回只允许该卡记录的官方型号，窗口变动时拒绝确认恢复。仅无新记录且旧 agentNeonWindow 有正值才沿用旧版 gemini-4-neon-low 语义。两者都没有时不猜型号，网关卡显示官方窗口未知，不提供可切回的型号。残缺新记录不拼接旧字段。
- 网关按供应商目录的 gemini 协议、确切型号和正容量解析。启动及状态栏核对单个目标型号与显式 genai 协议，继续检查登录状态的网关 URL 摘要。跨来源容量取本卡官方窗口、网关目录容量的较小值，若当前回读窗口更小仍受其限制。未调整新卡默认。查验启动、宿主、回读和底栏源码，未再用固定型号判断资格。旧型号字面量只用于还原旧记录和测试。
- r22-suite2 30/30，含 GPUI 与 RuntimeHost 配对。替身官方 gemini-4-neon-low（50000）、official-b（72000）各自对 astra（40000）、gateway-b（80000）往返，四组均走双向确认、同卡同 ID、持久绑定回读和官方冷恢复，默认仍为空。第二个官方型号已用 36000，超过旧固定值后仍按实际容量放行。12000 网关小于已用 12500 时不停止忙碌原卡。未声明型号、错版本、登出、过期代次及伪造官方目标均被拦截。初测 r22-suite 27/28，新增断言误向公开身份事件索取私有字段。改为按 bindingId 读隔离库并核对型号和窗口，r22-matrix 及最终套件通过。
- official-b 与 gateway-b 替身验证错网关地址退回官方、错官方型号或回读窗口变小退回网关。忙碌切换和错地址回退均有假执行者接管、旧事件拒绝、答疑及唯一验收。r22-ui2 底栏 5/5，配对交互覆盖上开、取消、Esc、草稿 A 逐次提醒及一次确认。未操作正式应用，未签收真实桌面双主题、Windows 与负载表现。
- 原版证据分列。r22-suite2 中两项 stock_gateway 为无账号原版 agy 1.5.30、合成历史和回环端点，包含替身官方起点到原版 Astra、网关间往返，无代发。仅第十八轮续验（运行 20）有真实隔离账号无界面 gemini-4-neon-low → 本机模拟 astra → 官方双向暗号证据。新增型号仅为机制验证，未证明其真实服务可用、实际容量或远端历史连续。未新增官方回合，未接触真实账号、第三方或登录目录，未重新验证请求头。

### AC03 / AC04 / AC06

- r22-unit 启动 9/9，含旧记录及错误协议、型号负例。r22-contract 18/18，r22-provider 17/17，r22-foreman 停用和递归 1/1。原七项进程查询相关失败保留，未复跑。未打包、安装、提交或转派。
- apps/native 下改动 runtime/src/antigravity_launch.rs、antigravity_events.rs、native_hooks.rs、owner.rs、host.rs、host/agent_switch.rs，desktop/src/footer_models.rs 及 runtime/tests/antigravity_wiring_contract.rs。
- 复测沿用上节 gate_21 空 HOME、禁外网仅回环及本树 desktop_test 文件名设置。底栏、契约、供应商、停用与递归命令同上。配对和启动命令如下。

```zsh
gate_21 -p matou-native-runtime --test antigravity_wiring_contract -- model_switch_ supervisor_ shared_main_dsh stock_gateway managed_neon_effort --include-ignored --nocapture --test-threads=2
gate_21 -p matou-native-runtime --lib -- antigravity_launch::tests --test-threads=1
```

## 第二十一轮 · agy 单进程预算与指定模型压缩实验（协作运行 23）

仅实验。原版 macOS agy 1.5.30，独立空 HOME、隔离 --gemini_dir、空工作目录、env -i、标准输入关闭。sandbox-exec 禁网络仅放行 localhost，拒绝访问真实账号根及钥匙串服务，GenAI 假网关只监听 127.0.0.1 随机端口。每次新进程用 --model、--output-format stream-json、--log-file 和 -p，续聊用 --conversation 原 ID。无真实账号、真实模型、外部网关、终端输入或产品改动。下列请求数均为本机模拟端点的模型 POST 数。

### AC01 A · 支持单进程调低自动压缩预算（交互稿已取消此选项，单卡窗口见第二十三轮）

- r23-compare、r23-check。六组各三进程。第一次仅发送合成标记，mock 报 promptTokenCount=23000（模拟用量，非真实长文计量）。第二次续同 ID 问另一标记，mock 改报 500 并为每次收件返回不同文本。第三次同 ID 无覆盖续聊。日志没找到 overridden 明示，以下结论依据原版事件与实际请求。
- 仅第二进程设 AGY_CLI_AUTO_COMPACT_OVERRIDE=21000 或 65% 时，各收到两条 atlas-a 请求。整数样本 ID 哈希前缀 6ae4c8bdf792，事件 user_input → system_message → checkpoint → agent_response。请求一含旧问答，回 ACK-cmp0b1，第二条已含 ACK-cmp0b1，终态回答 ACK-cmp0b2。第三进程仍收到检查点标记。百分比样本 d952e1068b56 相同。初筛日志的 summary 布尔值仅为关键词匹配，不能替代 checkpoint 和回包标记核对。
- 仅第一进程设 21000 后撤除、仅第二进程设 invalid、全程不设，三组第二步均只有一条请求且无 checkpoint。证明样本中的覆盖随进程撤销，已生成的检查点仍随历史保留。r23-history 中未达到阈值的多轮样本无检查点。
- r23-a、r23-auto、r23-cross。1024、4096、8192、12000、1%、10% 的短句样本退出 3，零收件，报 maxMessageTokens must be positive, got 0。16384 与 50% 短句成功，长句出现 no messages fit within the context token budget，零收件。另一次 16384 样本在该错误后到达打印超时，退出 1。invalid 短句与默认一致。没有证明安全下限、百分比分母或硬性限额。（百分比分母已于第二十二轮据官方说明补齐：以模型上下文窗口为分母；安全下限仍未证。）
- --settings 对 models.list 报 unknown setting "models"，对 customModelsConfig 的布尔值报类型错误，空对象和带 models 数组的对象能解析，错误子字段也能通过。r23-compare 试 {"customModelsConfig":{"models":[{"id":"atlas-a","maxTokens":8192,"maxOutputTokens":1024}]}}，第二次无 checkpoint，实际 maxOutputTokens 仍为 4096，与默认一致。只能确认顶层接受对象，不能推定内部格式正确或模型窗口改变。

### AC01 B · 支持在非交互模式用 B 原生压缩，再由 A 原 ID 续聊

- r23-b、r23-check。五次启动逐次比较完整 conversation_id，均一致，SHA-256 前 12 位 fea91f99e5cc。前三次 atlas-a 分别发送 ORBIT-1、2、3，收到 ACK-first、ACK-a2、ACK-a3。第四次 --model atlas-b --conversation 原ID -p "/compact"，日志 Print mode: expanded slash command "compact" (system)，事件 user_input → system_message → checkpoint，结果 SUCCESS。只收到一条 atlas-b 请求，含三轮问答、/compact 及扩展的摘要指令，模拟返回 SUMMARY-B。命令本身也会出现在上下文中。
- 第五次切回 atlas-a 问 AFTER-B，仅一条请求，角色 user/user/user，含三个原用户标记、/compact、SUMMARY-B、AFTER-B，未见三条旧 ACK。说明 A 实际收到 B 的检查点内容，部分旧用户文字仍保留。未证明语义保真、全历史逐字保留或压缩率。此路径无需 PTY，未操作交互终端。
- r23-check 对 B 五次和 A 六组三次共 23 条结果校验通过。预检时沙箱拒绝 IP 数字规则，改用受支持的 localhost 后才执行 CLI。离线校验器直接读取协作目录被沙箱拒绝，改从标准输入接收脱敏结果，未放开权限。

### AC06 · 接入建议与未验项

- 单卡可考虑只给该卡主进程注入自动压缩阈值，重启按卡恢复，清除对子任务的继承。单独标为自动压缩预算，不承诺改变供应商容量。过小可能直接阻断输入，自动压缩还会增加一次模型请求和延迟。先测各模型下限、实际长文本与交互式会话，不用此变量替代换模容量预检。
- 手动指定模型压缩可考虑独占原 ID，明确提示历史接收方及可能费用，暂停主进程后让 B 执行一次原生命令。核实同 ID、实际 B、系统命令展开与 checkpoint，再恢复 A。不得只凭退出码判断，禁用斜杠展开、版本变化或自定义命令可能改变语义。失败时先确认原历史状态，避免重试写入第二个检查点。空白摘要、异常退出、并发写入、跨协议/版本、官方账号、真实 TUI 和自动改由 B 压缩均未验证。此次不开放产品入口。

## 第二十二轮 · agy 第三方模型窗口来源实测与官方说明核对（历史对照）

以下推断只适用于未单独声明 models.list 或被环境变量覆盖的旧路径。第二十三轮已证实可独立设置第三方卡片的本地窗口，不再沿用下文的待裁决建议。

仅实验与资料核对，未改产品代码、未派活。原版 macOS agy 1.5.30，独立空 HOME、隔离 --gemini_dir、空工作目录、sandbox-exec 禁网络仅放行 localhost，本地假网关只监听 127.0.0.1 随机端口，合成提示词（重复词），占位密钥。无真实账号、真实模型、外部网关或终端输入。脚本与样本在仓库外临时目录 `/private/tmp/agy-window-check.R9dEnD`，不在仓库内。

- 官方说明（本机 `agy changelog`，离线读取）：1.5.15 起 `AGY_CLI_AUTO_COMPACT_OVERRIDE` 支持所有符合条件的模型，可填 token 数、K/M 简写或百分比，上限为模型自己的上下文窗口，用于设定何时压缩，可在 `/context` 和 `/model` 中看到。1.5.30 说明：该变量改的是压缩阈值而不是模型容量；底栏分隔条、`/context` 和状态栏百分比以该阈值为分母，`context_window_size` 仍报原始容量。第二十一轮「百分比分母未证」据此补齐；官方说明未给下限。
- 窗口按型号名推断：假网关全程零 GET，agy 不向网关查询型号信息；列表或详情里带 inputTokenLimit、context_length、max_input_tokens、context_window 等字段也不改变结果。6.4 万词单条提示（单条被截到 38399 词后发出）：`gemini-3.8-flash-ergo`、`gemini-2.5-pro-x`、`claude-sonnet-4-5-x`、`gpt-5.4-x` 成功；`deepseek-chat`、`kimi-k2`、`glm-4.6`、`qwen3-max`、`llama-3.3-70b`、`astra-x` 全部退出 3、零收件，报 no messages fit within the context token budget。
- 未知名字的默认预算很小：`astra-x` 无覆盖时 8000 词成功、12000 词失败。设 `AGY_CLI_AUTO_COMPACT_OVERRIDE=200000` 后 12000、20000、24000 词仍失败，覆盖不能突破该名字推断出的窗口；设 12000 时报 maxMessageTokens must be positive, got 0，与第二十一轮一致。
- 覆盖对已知名字只往下压：`gemini-3.8-flash-ergo` 无覆盖时 6.4 万词成功，设 30000 或 50000 后同样提示词失败。覆盖能否把官方 1M 模型的本地 256K 上限抬高，本轮未在真实官方模型上验证，只有官方说明与开源补丁旁证。
- 公开资料核对（只读网页，未下载运行）：`TheAutomatic/antigravity-context-autofix` 修补 agy 或语言服务器二进制，注入 checkpoint.max_token_limit 覆盖，把本地 256K 上限抬到 512K 或 734K；自述保留原生自动摘要与模型安全裁剪，不提高服务端容量，macOS 需重签名。`google-antigravity/antigravity-cli` issue #2217 记录网关型号在 admin_settings.json models.list 声明的窗口字段被忽略、未知名字使用小预算、型号改名为 gemini 前缀后通过，维护方仅打标签未答复。`vahapogut/antigravity-add-model` 的 contextWindow、maxOutputTokens 由其本地代理使用，不提高上游容量。Antigravity 顾问（gemini-pro-orchestrator）给出同一清单，其中标为未核实的条目未采用。
- 影响与待裁决：此前各轮第三方切换只用短句，未覆盖长会话。非 gemini、claude、gpt 风格名字的第三方型号在 agy 内可用预算只有一万出头（实测 8000 词成功、12000 词失败），长会话会在发出前被拒。产品当前按供应商目录声明的 contextWindow 做容量预检，与 agy 实际推断的窗口不一致。是否在 agy 与供应商之间加本地转发（agy 侧用已知家族别名，转发时换回真实型号）、或由供应商网关起别名、或只在界面如实说明，均待用户裁决，本轮未实施。各家族名字的具体窗口、已知名字的默认压缩阈值、底栏读回窗口是原始容量还是活动阈值，均未测。

## 第二十三轮 · agy 单卡窗口与手动压缩（协作运行 24，历史对照）

范围为 macOS 原版 agy 1.5.30、受管 Gemini 协议网关。无真实账号、无真实外网请求、无模型费用，未进入已登录测试目录。仅空 HOME、测试数据根、占位密钥、沙箱禁外联、本机回环和合成词。未启动正式应用，未打包、安装或提交。证据名均指本次协作 logs。前面关于窗口不可调的结论已由私有目录实验修正，取消自动预算的定稿优先。

### AC-01 设置与保存

- GPUI 同排供应商、主模型、推理强度、窗口。选项为模型默认或 128000、256000、512000、1000000 tokens，按声明上限过滤。1M 在 1000000 与 1048576 两种上限下都写 1000000。改来源后需选型号，换型号重置窗口，压缩供应商、型号及强度独立。跟随当前时不出现指定压缩按钮。未设置自动压缩阈值。
- 测试实际点选 128K、摘要 low、主模型 medium，保存后切到沿用原生、检查 Google 管理提示并放弃，换型号验证新草稿窗口为空、摘要不变，重开配置核对原默认。配置测试另拒绝 0、非预设值、超限、缺摘要目标的强度，验证摘要行被草稿和默认引用时不可删。宿主也检查现存绑定引用。
- 当轮受分目录限制，未开放官方主模型配第三方压缩、新建网关卡切回官方。第二十四轮已在同一目录接入，验证范围以下文为准。

### AC-02 窗口与恢复

- 当轮按卡写入单项型号并在换商时沿用主模型窗口。该做法已撤销。旧目录仅保留原数据，不用于新开、切换和压缩。
- r24-left、r24-right 为同一个空 HOME、并行的两个原版 agy 进程组，各用独立 --gemini_dir，deepseek-chat 合成词分别到达 24000 与 28000，按各自原 ID 恢复，状态栏分别回读 128000、512000。r24-long 在 512000 下按同 ID 连续三次，假网关依次收到 20000、40000、60000 个重复词及累计标记。r24-stock 单条 45000 词只收到 31996。不能将本地窗口等同于单条输入上限或服务商承诺容量。
- r24-effort 在两种窗口下都观察到请求 thinkingLevel=MEDIUM；该样本的 gemini-4-neon 状态栏却显示 Gemini 4 Neon (High)，不满足型号精确回读，不能据此签收该别名组合。未做宽松别名匹配。256K 和 1M 未测满窗口，未测实际服务商限制。
- 既有官方往返仅替身回归，真实账号证据仍限第十八轮续验。独立目录卡的历史库跨卡导入、分叉和真实账号往返未验。

### AC-03 指定模型手动压缩

- 模型按钮旁显示「用 X 压缩」，空间不足另从模型菜单进入。逐次确认显示接收方、可能费用、草稿和已发送内容风险。GPUI 记录取消、Esc、再开、确认只发一条命令。空闲且绑定、代次、配置版本、可恢复历史、接收方与容量符合时独占原卡，暂停主进程后只启动一次 B 的 -p /compact；不写终端、不重放输入，不自动补试。一次操作增加一次原生压缩调用和主进程恢复等待，实网可能计费。
- r24-host7 与配对测试。原版 A 的合成历史 20000 词，宿主启动原版 B 收到 20000 词，stream-json 核对原 ID、B、checkpoint 和 SUCCESS；再用 A 原 ID 续问收到 SUMMARY-B 和 1704 个原词。随后冷启动原版 TUI 通过原生状态钩子确认同 ID、deepseek-chat、128000，未新增推理请求。共三个回环请求。初始交互壳、即时恢复壳与执行者由替身驱动，原版 print、冷启动 TUI 与本机 HTTP 收件实测。没有验证真实摘要质量或付费行为。
- 替身验证假执行者仍能答疑、回传、唯一验收。缺检查点只告知未确认并恢复 A；忙碌时拒绝；恢复回读 32000 而要求 128000 时报告恢复失败，不补发。先前替身缺少主回合结束事件导致仍在运行，改为明确 PreInvocation 与 Stop 后才确认。r24-host4、r24-host6 有首次来源未确认，私有目录的单次只读查询改为最多 3 秒并拆分诊断，不降低版本或身份要求。r24-footer4 的旧控件边界断言失败，改为核对实际来源草稿、管理说明及放弃后的状态。

### AC-04 交付物与复测

- 最终 r24-footer7 为 40/40，r24-end-provider2 为 18/18。r24-final 为 35/35，含新增五项 agy_window_manual、原版回环、配对 GPUI、官方替身、四端切换和接管；新增模型默认反例确认 B 声明在恢复 A 时清除。r24-end-launch 为 9/9，r24-end-contract 为 18/18，r24-foreman 为 1/1。前轮 7 项依赖进程查询的失败未在此重判。git diff --check 与标识检查通过。
- apps/native 下 core/src/provider_config/agents.rs 与 core/tests/provider_config_contract.rs 负责保存、校验和引用；desktop/src/agent_settings.rs、workspace.rs、footer_models.rs 负责设置、底栏入口及确认反馈；runtime/src/antigravity_launch.rs、foreman_process.rs、owner.rs、host.rs、host/agent_switch.rs 负责私有目录、子任务环境清理、身份回读、互斥和恢复；新增 runtime/src/host/agy_compact.rs 执行一次性命令并验证事件。runtime/tests/antigravity_wiring_contract.rs 增加宿主回环与接管对照，runtime/tests/process_contract/codex_resume.rs 仅补新增可选字段。
- 没有正式桌面截图与视觉签收，GPUI 测试不代表实机主题、窄窗、长名称、输入法及负载验收。未连接真实供应商，未证实故障时第三方客户端内部请求次数；码头不重试。
- 复测在本树根目录使用第十九轮 gate_21 函数与全新隔离 HOME，指定 agy 1.5.30 绝对路径；desktop_test 取首条命令构建的本树单测文件名。禁止直接在已登录环境下执行原版用例。

```zsh
gate_21 -p matou-native-desktop --lib -- footer_ agent_settings --test-threads=1
desktop_test=matou_native_desktop-a0c7827e51b39914
gate_21 -p matou-native-runtime --test antigravity_wiring_contract -- agy_window_manual model_switch_ supervisor_ shared_main_dsh stock_gateway managed_neon_effort --include-ignored --nocapture --test-threads=2
gate_21 -p matou-native-core --test provider_config_contract -- --test-threads=1
gate_21 -p matou-native-runtime --lib -- antigravity_launch::tests --test-threads=2
gate_21 -p matou-native-runtime --test antigravity_contract -- --test-threads=2
gate_21 -p matou-native-runtime --test foreman_process_contract -- disabled_and_nested --test-threads=1
```

补充原版实验保存在本树 apps/native/target/gate/r24.uKZbjK 的 pair.py、verify.py、effort.py（临时，不入产品）。使用上述 sb 及全新实验目录，复制这三个合成脚本到该空目录并切入，创建空 shared-home 后按下列参数运行。pair.py 两次并发，verify.py 每轮均断言 ID；这些独立实验不替代宿主测试。

```zsh
function sample_24() { env -i HOME="$PWD" TMPDIR="$PWD" PATH=/usr/bin:/bin sandbox-exec -p "$sb" /usr/bin/python3 -B "$1" "$cli" "$2"; }
sample_24 pair.py '[["deepseek-chat",128000,"",1,24000,"minimal"]]' &
left=$!
sample_24 pair.py '[["deepseek-chat",512000,"",1,28000,"minimal"]]'
wait "$left"
sample_24 verify.py '[["deepseek-chat",512000,"",3,20000,"minimal"]]'
sample_24 effort.py '[["gemini-4-neon",128000,"",1,50,"minimal"],["gemini-4-neon",512000,"",1,50,"minimal"]]'
```

## 第二十四轮 · agy 共用原生会话和按型号窗口（协作运行 25）

macOS，原版 agy 1.5.30，受管 Gemini 协议。空 HOME、独立数据根、合成历史和占位密钥，沙箱禁外联，仅回环。未使用正式客户端、真实登录或真实模型。本轮没有迁移、复制、删除旧目录或凭据。仅在隔离目录测试配置写入。未打包、安装、提交。

### AC-01 共享目录、冲突与保护

- 官方、第三方和一次性压缩进程共用 HOME 下的 .gemini 与原工作目录。仅向 config/config.json 的 models.list 合并受管型号。每项只含 modelId、同名 displayName、maxTokens、maxOutputTokens（8192）。网关地址、密钥、genai 协议只交给对应进程，移除 AGY_LLM_GATEWAY_MODELS。官方恢复清掉网关与 Gemini 覆盖。没有自动压缩预算选项。
- 设置保存先检查拟生效声明，实际目录在启动、恢复和确认操作时同步。目录按所有受管型号生成，显式窗口仅作用于对应主型号。不同供应商同 ID 要求声明上限与生效窗口都相同才能共用一条。已有可恢复绑定占用的窗口由 agentWindows 保留，型号被占用时不得删除或用冲突容量重写。切换或压缩不会拿 A 的窗口覆盖 B。
- 数据根 agy-model-ownership.json 在稳定状态只记录受管 ID 与窗口。更新期间先写新旧映射及配置文件前后 SHA-256 摘要，均不保存配置全文。锁定配置目录，写前复查原文件，临时文件原子替换。拒绝符号链接、文件硬链接、损坏或重复键、外部同名、已被外部修改或移除的受管项及可识别的认证和网关覆盖。保留其他字段和用户型号。配置和归属记录各自原子替换。若发布中断，下次只在文件与变更前或变更后的摘要完全一致时按相应归属恢复。若原版或其他程序在中断期间另改过配置，即使只增加插件也会被拦住，应人工核对。外部程序不遵守锁时，仍存在最后一次复查与替换间的竞态，未测断电。
- r25-core 20/20。新增 agy_shared_catalog 两项覆盖六并发、幂等、重复 ID、容量冲突、外部配置和链接、已绑定窗口、删除与解除引用。r25-full 中换模与压缩确认前篡改目录，均先拒绝，原进程仍能继续。原生 /model 不会换网关，跨商须用底栏。受管卡在原生状态栏报告偏离绑定型号时停止该主进程并保留原绑定。此保护依赖状态事件，不能承诺拦住 CLI 在上报之前自行发出的请求。

### AC-02 同卡换模、指定压缩与接管

- r25-d3 40/40。GPUI 检查官方来源仍可选压缩、保存重开、引用保护、放弃、取消与 Esc、逐次草稿警告及单次确认。设置用 agy-native 表示原生主模型与独立摘要，不创建官方供应商行。新网关卡只从同一目录的已确认绑定取得唯一官方型号和窗口，要求当前 Google OAuth 可确认，原卡恢复还检查原 ID、工作目录、版本、来源和实时窗口。缺记录、记录歧义、未登录或其他条件不足时不猜目标。
- r25-full 38/38（串行，配对 GPUI）。新增 agy_model_switch_new_gateway_uses_verified_sibling_in_same_profile、agy_model_switch_native_picker_cannot_rebind_a_foreign_gateway、agy_window_manual_compact_official_and_via_gateway。官方直接使用 B 压缩后回官方，或官方→网关 A→B 压缩→A→冷恢复→官方，均保留原绑定。新卡默认不随切换改变。独立替身执行者在压缩期间保有提问、回答、结果和唯一验收。错窗口、缺检查点、忙碌、错来源、迟到事件与回退保持保护。回归包含其他三端切换与接管。
- 官方侧均为替身。既有真实账号证据仅限第十八轮 1.5.30 neon-low 与本机假网关 astra 的无界面往返，不覆盖本轮共享目录、官方交互终端、第三方压缩或其他型号。未验证真实第三方、实际计费、正式桌面视觉和 Windows。一次确认最多启动一次原生压缩进程，可能由接收方计费，CLI 内部请求次数不作保证。

### AC-03 原版假网关

- r25-multi2。取配置契约生成的三项 models.list，在一个全新目录并发两张卡。状态栏分别为 deepseek-chat 512000 与 qwen-plus 128000，首轮分别收到 20000、18000 个合成词。卡一 ID 摘要 cb39edb9 切 qwen-plus，仍有 MARK1。切 astra-x 执行 /compact，收到前两轮，出现 checkpoint，状态栏 256000。回 deepseek-chat 读到 SUMMARY_B_934 和 1702 个原词，窗口 512000。卡二 9460f52f 续问只见自身 MARK9、MARK8 和 18000 个原词。三端点共六次收件。r25-multi 首次全文件相等断言失败，原版自行增加 plugins。复核两次 models 均未变化，不宣称整份文件字节不变。
- r25-full 的 agy_window_manual_compact_stock_print 实走宿主启动原版压缩进程并冷恢复原版 TUI。A 与 B 各收到 20000 词，返回 A 见摘要与 1704 个原词，原 ID、128000 和零额外冷启动请求。起始与即时恢复 PTY 为替身。双卡实验使用产品生成的目录和原版进程，未经过完整桌面启动路径。

### AC-04 复测及遗留

- r25-contract 18/18、r25-launch 9/9、r25-role 1/1。保留前轮七项进程查询失败。首轮 r25-suite 30/35，替身窗口与实际目录不符、容量提示、两项启动版本未确认。r25-s3 修正窗口样本后 7/9，剩余为事件被测试提前消费及原版增写 plugins。r25-s4 4/4。r25-footer 有一次草稿回执未送达测试视图，补齐回执后 r25-d3 通过。未降低版本或回读门槛，单次通过不证明并发稳定。
- 修改位置在 apps/native。core/src/provider_config.rs、provider_config/{agents,agy_catalog}.rs 负责保存、目录与引用。runtime/src/{antigravity_launch,host,owner}.rs、host/{agent_switch,agy_compact}.rs 负责启动、回读和恢复。desktop/src/{agent_settings,footer_models}.rs 负责设置与确认。核心与宿主证据见 core/tests/provider_config_contract.rs、runtime/tests/antigravity_wiring_contract.rs。
- 在本树根使用第十九轮 gate_21 函数和全新 test_home、离线缓存、回环沙箱。desktop_test 取当前桌面测试二进制文件名。原版只在空白测试环境运行。

```zsh
gate_21 -p matou-native-desktop --lib -- footer_ agent_settings --test-threads=1
desktop_test=matou_native_desktop-a0c7827e51b39914
gate_21 -p matou-native-runtime --test antigravity_wiring_contract -- agy_window_manual model_switch_ supervisor_ shared_main_dsh stock_gateway managed_neon_effort --include-ignored --nocapture --test-threads=1
gate_21 -p matou-native-core --test provider_config_contract -- --nocapture --test-threads=1
gate_21 -p matou-native-runtime --lib -- antigravity_launch::tests --test-threads=2
gate_21 -p matou-native-runtime --test antigravity_contract -- --test-threads=2
gate_21 -p matou-native-runtime --test foreman_process_contract -- disabled_and_nested --test-threads=1
```

双卡复现脚本在本树 apps/native/target/gate/r25.TnOS8g/multi.py（临时实验，基于主会话 check.py）。只复制该脚本到全新 test_home，把配置测试输出 SYNTHETIC_CATALOG= 后的合成 JSON 一行存为同目录 catalog。切入 test_home，运行 `env -i HOME="$PWD" TMPDIR="$PWD" PATH=/usr/bin:/bin sandbox-exec -p "$sb" /usr/bin/python3 -B multi.py "$cli"`，脚本再新建空白子目录。

补充并发复测。r25-recheck 双线程 6/9，三项在首次启动无法确认版本，涉及纯替身和原版，均未越过版本门槛。随后将 local_status 的进程启动、退出、超时、输出异常分开报告，仍限制输出长度，不打印原文，没有加重试或降低校验。相同双线程命令在 r25-probe、r25-probe2、r25-probe3 连续 9/9。该组三次未再现，后续增加并发后再次复现，见下文。38 项串行结果取自增加诊断之前。git diff --check 与项目标识检查通过。

```zsh
gate_21 -p matou-native-runtime --test antigravity_wiring_contract -- agy_window_manual new_gateway_uses native_picker_cannot model_switch_round_trip --include-ignored --nocapture --test-threads=2
```

补充监工复核。r25-stress 四线程 15/18。两次出现状态查询超时，另一次官方订阅状态未确认，均停在首次 PTY 前。代码确认首次受管启动已设置 profile，原上限为 3 秒，900 毫秒属于未指定 profile 的菜单探测。已统一 --version 上限 6 秒，login --status 保留启动 3 秒和菜单 900 毫秒。退出码、精确版本、来源和回读要求不变，不重试。只增加超时情况下的最大等待，底层进程调度原因未确认。

r25-recover 20/20。复现配置替换成功、所有权尚未完成和配置替换前两种中断，分别核对原文件与最终归属。中断后再被外部修改时拒绝接管，并保留外部文件。未做物理断电或磁盘满实机测试。

最终修改后 r25-verify 四线程 17/18，r25-pair 双线程 18/18。两次 agy_model_switch_subscription_missing_official_capacity_keeps_gateway_alive 均通过。四线程下 agy_window_manual_compact_missing_checkpoint_restores 的替身 --version 仍超出 6 秒，在首次启动即拒绝，未进入压缩。延长上限没有证明稳定性，不能归因于 900 毫秒分支。配置中断恢复已验证，当轮并发启动未通过。下轮保留此失败样本并按同一过滤器复测。

```zsh
gate_21 -p matou-native-runtime --test antigravity_wiring_contract -- agy_window_manual agy_model_switch_ model_switch_busy managed_neon_effort --include-ignored --nocapture --test-threads=2
# 同范围改 --test-threads=4 复核并发失败
```

## 第二十五轮 · agy 首次并发版本探测（协作运行 26）

### AC-01 复现与判因

- 旧代码 r26-baseline 四线程 18/18。只在隔离测试子进程上临时采样，r26-diag1、2 均 18/18，r26-diag3 为 17/18。失败项 managed_neon_effort_survives_cold_resume_after_default_changes 在第一次 PTY 启动前，版本探测超过 6 秒，外层等不到 PTY。未复现独立的登录超时。
- r26-diag3 里测试进程 39796 → sh 40955，进程组 36590。记录于 1797180821396 ms 创建返回，104 至 5104 ms 的各次采样均为 state=2（SRUN，未见停止态），单线程、running=0、CPU 计数 800 不变、Unix 系统调用 0、无子进程、stdout 可读字节及 poll 事件均为 0。到期由宿主结束，未观察到自然退出。同期其他 PTY 和 GPUI 仍在运行。r26-diag1 同型慢样本 37178 在 2634 ms 才退出，管道 7 字节，同一脚本随后登录探测仅 6 ms。没有证据表明此次超时由管道写满或进程组集体暂停引起。临时采样已撤除。
- r26-control 去除 PTY 和 GPUI，四路同时跑新写的 sh、bash 版本脚本、固定 /bin/sh 读取同内容脚本、原版 agy --version，各四轮，隔离目录内首行写标记、下一行输出版本。sh 首次 330–1625 ms，第二次均 6 ms，bash 首次 165–1178 ms，固定解释器 5–7 ms，原版 67–74 ms。r26-burst 分组各四路同启，直接执行全新 sh 为 118–401 ms，固定入口 12–16 ms，原版 464–474 ms。时间为创建返回到观察退出，约 5 ms 轮询。对照复现首启延迟，超过 6 秒的样本来自原负载。定位到新写可执行脚本在脚本逻辑执行前的等待，未确认具体系统服务或内核原因，不能外推真实账号登录耗时。

### AC-02 修复与负例

- runtime/tests/antigravity_wiring_contract.rs 仅将 agy 测试命令指向固定可执行文件 runtime/tests/fixtures/agy-runner.sh。入口用 exec /bin/sh 每次读取独立临时脚本，保留参数、环境、工作目录、原版转交和全部旧断言。未串行化，未预热。新入口回归让临时脚本仅可读写，连续改版本验证无缓存。r26-entry-red 旧入口权限错误，r26-entry-green 1/1。该回归确定性验证入口机制，耗时证据另见上述对照。
- 独立发现的产品风险见 runtime/src/antigravity_launch.rs 的 local_status。原实现等进程退出才读，超容量会堵写，父进程退出后继承写端还可能导致过期后接受部分输出。Unix 复用 runtime/src/agent_readiness.rs 的非阻塞设置，运行中最多读 4097 字节，超过 4096 拒绝，等管道结束和进程成功退出才接受，读错或超时终止独立探测组并回收直接子进程。版本 6 秒、启动登录 3 秒、菜单登录 900 毫秒、轮询 5 毫秒均未调整。产品仍直接调用原命令，未重试或缓存。
- r26-unit-red 为 2/4，1 MiB 输出报超时，父退出后写端保留 2 秒却接受部分结果。r26-unit-green 为 4/4，两项均按预期拒绝，另验挂起超时及 waitpid 确认回收、同一计划重复核对版本和 OAuth，错误版本、网关冒充官方及未登录均拒绝。

### AC-03 原负载复测

- r26-final1 至 final5 四线程连续五轮分别为 18/18（12.55 秒）、18/18（14.34 秒）、18/18（15.69 秒）、18/18（16.35 秒）、18/18（15.12 秒）。随后 r26-pair 双线程 18/18（22.10 秒）。逐轮对照基线通过项名称相同，每轮 22 条 GPUI 配对确认记录。新增回归在原过滤器外单跑。配对用本树 desktop 单测二进制 matou_native_desktop-a0c7827e51b39914，原版 1.5.30 只走隔离回环。
- 复测沿用上文 gate_21 和本树根目录，新建空 HOME，禁外联，仅放行本地套接字和回环，禁读写真实账号目录及访问钥匙串，离线编译。各命令顺序执行，运行日志位于本任务 logs/r26-*。

```zsh
gate_21 -p matou-native-runtime --lib -- agy_status_ --test-threads=1
gate_21 -p matou-native-runtime --test antigravity_wiring_contract -- fresh_agy_payload --test-threads=1
for threads in 4 4 4 4 4 2; do
  gate_21 -p matou-native-runtime --test antigravity_wiring_contract -- agy_window_manual agy_model_switch_ model_switch_busy managed_neon_effort --include-ignored --nocapture --test-threads="$threads" || break
done
gate_21 -p matou-native-runtime --test antigravity_wiring_contract -- agy_window_manual model_switch_ supervisor_ shared_main_dsh stock_gateway managed_neon_effort --include-ignored --nocapture --test-threads=1
gate_21 -p matou-native-runtime --lib -- antigravity_launch::tests agent_readiness --test-threads=2
gate_21 -p matou-native-runtime --test antigravity_contract -- --test-threads=2
```

### AC-04 交接与边界

r26-same 串行 38/38（97.67 秒），含官方替身与网关同会话、压缩与失败回退、四端独立任务接管。原版 agy 仅用合成数据和本机假网关，A→B 压缩→A 同 ID，冷启动交互钩子读回相同 ID、128000 窗口，未产生新请求。r26-readiness 13/13、r26-contract 18/18。git diff --check 和项目标识检查通过。未操作正式客户端或真实任务，未验真实账号、正式桌面和 Windows。非 Unix 仍沿用原先退出后读取方式，未验证继承写端的超时边界。并发验收仅覆盖上述本机隔离负载。协作轮未用真实账号，后续主会话实测见下节。

### 主会话独立复核与真实 Google 订阅往返（2026-12-14）

修复后按相同过滤器、四线程、配对桌面测试程序独立连跑五轮，分别为 18/18（13.50、10.79、11.91、10.51、11.04 秒）。最初将单测过滤器误传给启动程序，提示 Unknown native launcher option，改用 runtime 库单测程序后启动与就绪 13/13、状态探测专项 4/4。未放宽超时和身份校验。

用户授权后按顺序执行：并发复测通过后，使用原版 macOS agy 1.5.30、已登录隔离测试目录、新空工作目录和合成短句。官方 Google OAuth 登录状态及 gemini-4-neon-low 型号确认。临时合并 models.list（deepseek-chat 512000、astra-x 256000），原官方型号仍可列出。官方 Neon 首轮给定随机标记并收到 OK → 回环网关 deepseek-chat 收到首轮标记，返回另一标记 → 另一回环端 astra-x 执行 /compact，收到前两标记并生成 checkpoint，返回包含全新随机码的摘要 → 清除网关环境，以原 ID 续问官方 Neon，结果包含只出现在摘要里的随机码。四次进程退出均为 0，完整 ID 一致，未重试。两次官方推理，两个仅放行本机回环的模拟端各收一次。临时模型列表已撤销，隔离配置文件字节与原件一致。没有使用真实第三方模型，没有操作正式桌面；这证实原版 CLI 真实订阅同 ID 历史和摘要往返，不替代正式桌面点击验收或真实账号并发压测。
