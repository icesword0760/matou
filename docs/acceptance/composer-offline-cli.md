# 原生会话卡到断网 CLI 的设置联调

2026-12-13，feat/composer-integration，5220f291 加开工时 168 项现场。macOS 15.7.4、Apple Silicon。本轮交付待验收。Claude 无头交互和空闲关闭以第四轮结果为准。Codex 在创建线程时拒绝加载配置，未验证设置。未打开前台应用，未做真实屏幕、登录、Windows 或推理验收。

## 对照验收

| 编号 | 预期与实际 | 证据 |
|---|---|---|
| AC01 | 缺开关拒绝。脚本和 ignored 测试分别拒绝，白名单拒绝 7 类正文、历史或未知请求。子进程可在自己的目录建文件，不能读取或写入自建的外部哨兵。系统策略查询拒绝网络和 Mach 查找，没有用外连试探。 | probe.c、offline.sb、negative.py、两份 final 日志。runtime 无本轮改动，测试模块只在 macOS 桌面测试和 conversation-fake 下编译。 |
| AC02 | Claude 2.1.346。520×920 GPUI 在加号菜单和底栏分别进入并 Esc，取消前后计数不变。再在底栏点另一档、另一模型。单进程 initialize 1、apply_flag_settings 1、set_model 1、get_settings 3，三个 applied。每次确认后显示匹配、保稿、焦点在输入框。迟到旧档回调无额外写入。选中的模型前后档位列表相同，来源更新。 | claude-final，桌面 1 通过。desktop.rs 检查真实目录、渲染按钮、状态和两次 Applied。Claude 适配器按请求匹配 get_settings 的 applied，别名由真实适配器解析。 |
| AC03 | Codex 0.169.1。initialize 成功、initialized 一次、thread/start 一次被拒，错误归类为配置加载失败。没有线程，没有设置写入。未测到未指定档、实际点击、档位变化、旧项或同线程读回。此前仅适配器成功不能抵消本次失败。 | codex10、codex11、codex-final。复跑返回非零。没有证据定位到某条沙箱规则或产品协议缺陷。 |
| AC04 | Claude 同一无头窗口通过测试宿主切到 B 再回 A，两卡独立私有 runtime。B 显示初始值，只有初始化和一次读取。第三张新卡读到初始值。三进程均退出 0，三个私有配置目录均未生成 settings.json。 | claude-final。B 的检查是显示和请求计数对照，没有强制第二次 CLI 查询。新卡使用新空 HOME，未证明同一目录重启、同一 runtime 内多卡或正式切卡入口。Codex 未到此步。 |
| AC05 | runtime 库 603 通过、5 忽略，12 组合约 124 通过，桌面专项 137 通过、2 忽略，另跑编辑回放 3、重连 3、无头 UX 17。原 23 组模拟与 immediate 3 次均通过，两包全目标、runtime 无默认功能库、标识和 diff 检查通过。 | regress 前半、ipc2。专项和 UX 有重叠，不累加。未运行两项旧的较宽沙箱实装测试。 |

日志名相对任务运行目录的 logs。过程中 claude1 只有初始化，claude3 出现临时目录权限错误。分开私有临时目录并指定 CLAUDE_CODE_TMPDIR 后成功。Codex 早期启动权限错误与最终创建线程被拒是两个阶段。没有放开真实配置读取，也未改变正式路径。模拟初跑出现本地套接字路径过长，缩短后仍有超时。regress-ipc 的模式记录显示 POSIX shell 把 recover 留给后续用例。改为 Bash 并核对 ipc2 的 26 次结果。旧失败记录保留。

## 从仓库根复跑

只在已安装对应 arm64 原生二进制、系统 Python、clang、sandbox-exec 和本地离线构建缓存的 macOS 机器运行。脚本不读取本页执行命令。每次产生新的私有短目录，包含测试副本和合成工作区。目录和本轮日志不提交。负例及 Codex 当前预期退出非零。

```sh
cd apps/native/desktop/tests/mt-cmp-realsettings-1213
sh run.sh claude
MATOU_OFFLINE_SETTINGS=1 sh run.sh claude
MATOU_OFFLINE_SETTINGS=1 sh run.sh codex
sh regress.sh
```

仅需复跑原模拟矩阵和后续构建检查时使用 `sh regress.sh ipc`。构建使用 Cargo --offline --locked -j2。测试以空环境启动，构建阶段使用本机缓存。第三轮起脚本只定位本次选中的 Mach-O 文件，逐字节比较副本，先执行隔离探针，再在沙箱内核对版本。缺任一条件即拒绝。

## 证据边界

桌面沿用已有私有桥启动相邻调试 runtime。仅在测试进程的 PATH 首项提供夹具解释器，复用已有模拟入口的真实适配器，不执行模拟脚本。gate.py 丢弃父环境，从空集构造 CLI 环境。每个 CLI 经系统沙箱启动，只允许执行对应副本，默认拒绝，按需放行系统只读依赖、当前私有工作区和临时目录。白名单只放初始化、目录和设置，Codex 元数据读取必须 includeTurns=false 且线程匹配。只传递已核验请求，响应直接交真实适配器，不记录协议、正文、身份、模型名或配置内容。

旧回调由测试直接重放，用户选择由 GPUI 指针点击。无头测试观察到按钮存在和显示值，无法判断真实屏幕上的视觉质量、实际终端负载或下轮模型行为。Codex 后续只能在同等隔离下继续排查配置初始化，禁止改读实际用户目录或回退模拟端。

## 第二轮补验 · 同沙箱直接对照与进程回收

本节更新上轮 AC03、AC04 和退出记录。仍使用同一台 macOS、同一版本、同一份 offline.sb、同一请求白名单。不重跑旧的宽松隔离用例。未改产品或 CLI 协议字段。日志名相对本任务 logs 目录。

**AC03 未通过。** 在严格隔离下，直接用 CodexAdapter 启动也在 thread/start 收到 -32600。GPUI、私有桥和 worker 都不是复现所必需。实际请求只有 cwd，夹具先核对它指向本卡合成工作区，再原样转发字段。初始化收到一次成功，创建线程收到一次配置错误，设置写入为零。有限分类仅命中配置，不能证明具体缺少文件、权限、项目根、字段或系统依赖。与历史结果还存在隔离策略、执行副本及中间管道等差异，不能把原因唯一归给其中某一项。未放开外部读取来验证猜测。

| 场景 | 单变量对照 | 脱敏证据 |
|---|---|---|
| baseline | 桌面使用临时目录别名，HOME 与 CODEX_HOME 等于工作区，TMPDIR 独立 | r2-final-codex-baseline |
| canonical | 相对 baseline 仅改桌面临时目录为规范路径，实际 cwd 计数从 alias 变为 canonical | r2-canonical |
| split | 相对 baseline 将 HOME 和 CODEX_HOME 一起移到独立空目录 | r2-split |
| shared-tmp | 相对 baseline 仅将 TMPDIR 设为工作区 | r2-shared-tmp |
| adapter | 相对 canonical 仅将 TMPDIR 设为工作区，对齐旧适配器目录关系，仍走桌面 | r2-adapter |
| direct | 相对 adapter 跳过桌面和私有运行时，直接调用真实适配器。只查启动和设置可读性 | r2-final-codex-direct |

**AC02、AC04。** r2-final-claude-baseline 保留三次空目录初始化。另跑 r2-final-claude-restart，首卡改档和换模型各一次，读取三次，取消零写。另一卡独立。首进程退出 0 且未生成 settings.json 后，第三个进程复用首卡的同一私有 HOME 和配置根，使用新会话和临时目录，读取一次，恢复初始显示值。未恢复历史。三进程均退出 0，三个配置检查均为缺席。仍缺同一 runtime 多卡、Codex 设置和真实屏幕验收。

**AC01、AC06。** 原 Codex 适配器退出时直接终止解释器，之前缺少关闭证据。本轮由 supervise.py 持有真实 CLI，解释器只用私有命名管道转发。即使桌面失败，仍等待 CLI 退出并核对其进程组。Codex 各组均为 closed-0、group-empty、config-absent 各一次，测试仍返回失败，脚本退出 1。Claude 成功路径脚本退出 0。没有用配置文件缺席代替正常退出。negative.py 覆盖 7 项禁止请求和 9 项不完整或异常退出记录。未记录原始回复、错误文本、个人配置或线程号。

**AC05。** 第二轮只改实装测试夹具和本文，复核两包全目标、标识和 diff。模拟矩阵、草稿和无默认构建沿用首轮结果。新增日志 r2-all、r2-identifiers。

从仓库根进入上文夹具目录后逐条执行。Codex 每条命令预期独立退出 1，不能以循环最终退出码作为整组结果。

```sh
MATOU_OFFLINE_SETTINGS=1 sh run.sh claude
MATOU_OFFLINE_SETTINGS=1 sh run.sh claude restart
MATOU_OFFLINE_SETTINGS=1 sh run.sh codex
MATOU_OFFLINE_SETTINGS=1 sh run.sh codex canonical
MATOU_OFFLINE_SETTINGS=1 sh run.sh codex split
MATOU_OFFLINE_SETTINGS=1 sh run.sh codex shared-tmp
MATOU_OFFLINE_SETTINGS=1 sh run.sh codex adapter
MATOU_OFFLINE_SETTINGS=1 sh run.sh codex direct
```

## 第三轮 · Claude 关闭时的请求拒绝

以本节更新 AC01、AC02、AC04、AC06。独立复验旧日志 check-claude-restart-r2.log 仅记录 blocked，无法反推那一次的具体异常。第三轮在相同阶段和卡片角色两次复现相同计数，新增分类均命中 deny-interrupt-shutdown。没有命中解析、写入、回传或关闭管道错误。两次均拒绝转发，未修改白名单。

**为什么两次设置都成功，脚本仍会失败？** 桌面测试在关闭 A、B、重开卡的私有桥之前分别创建空的关停标记。两次失败都发生在 B 的标记之后。B 只初始化、读一次设置，随后夹具接到中断请求。运行时 worker.rs 的 close 调用 begin_stop，清理线程调用 adapter.interrupt（655、769 行）。claude/adapter.rs 771–779 行只检查是否存在进程，即使没有活动回合也会写 Interrupt。关闭时该请求与输入管道结束的先后顺序可能影响夹具是否收到它。这个时序解释属于推断，未观测到请求的组只能证明读到了 EOF。禁止项不能放行，正式代码不在本轮授权内。

### 单次原始结果

macOS、Claude 2.1.346、原 offline.sb。按表顺序连续执行，无重试。每次 A 均有 initialize 1、get_settings 3、applied 3、apply_flag_settings 1、set_model 1、success 6，取消零写，草稿和焦点断言通过。B 和第三卡各 initialize 1、get_settings 1、applied 1、success 2，设置写入 0。三个 restart 的第三卡复用首次配置根，baseline 使用新目录。四次均未超时。

| 任务 logs 下的记录 | 桌面退出 / two-applied | B 的关停计数 | 输入 EOF 数 / 正常退出数 / 配置缺席数 | 脚本退出 |
|---|---|---|---|---|
| r3-1-restart | 0 / True | deny-interrupt-shutdown 1，blocked 1 | 2 / 3 / 3 | 1 |
| r3-2-restart | 0 / True | blocked 0 | 3 / 3 / 3 | 0 |
| r3-3-restart | 0 / True | deny-interrupt-shutdown 1，blocked 1 | 2 / 3 / 3 | 1 |
| r3-4-baseline | 0 / True | blocked 0 | 3 / 3 / 3 | 0 |

AC01 保持拒绝。原 7 个禁止请求、9 个退出负例通过，新增中断拒绝和 5 个失败计数负例通过。AC02、AC04 的点击、显示及卡间对照成立，但两次关停失败，不能认领完整通过。同 runtime 多卡仍未验证。AC06 失败传播有效，完整关停仍未通过。12 个 CLI 均退出 0，结束时按私有副本路径检查残留为 0。AC03 保留第二轮失败，本轮未启动 Codex。AC05 既有回归沿用前两轮，未重跑全量。

监督器边读边检查固定状态标记，桌面测试上限 90 秒，读取线程有界等待，Claude 退出及尾部计数等待均有限时。脚本同时检查桌面退出、设置次数、回执、EOF、异常分类、配置和 CLI 退出。未人为挂死真实 CLI 验证超时强杀。未放宽隔离、未修改产品代码。

在上文夹具目录执行以下四条独立命令。逐条保留脚本退出码，不能只看最后一条。失败出现在哪一轮不固定。

```sh
MATOU_OFFLINE_SETTINGS=1 sh run.sh claude restart
MATOU_OFFLINE_SETTINGS=1 sh run.sh claude restart
MATOU_OFFLINE_SETTINGS=1 sh run.sh claude restart
MATOU_OFFLINE_SETTINGS=1 sh run.sh claude
```

## 第四轮 · 仅跳过新建空闲 Claude 会话自然关闭前的中断

本节更新第三轮 AC01、02、04、06，新增 AC07。全部为 macOS 无头和离线验证。Codex 实装 AC03 仍停在第二轮的配置拒绝，本轮没有启动实装 Codex。正式安装版未变。

### 为什么原先关闭空卡也会发中断

c136987b 建立单 worker 控制会话，清理线程统一先中断、再 shutdown。3a7754bc 加入 Claude 对中断确认、恢复和后台工作的处理，只要进程存在就能写 Interrupt。claude_adapter_contract.rs 的活动轮契约要求匹配确认或收到根任务结果。没有找到要求对从未启动任务的新卡也发中断的契约。

在改产品逻辑前，r4-red 由真实 worker 操作合成进程，直接统计对端收到的请求。新卡、已读档并切过模型的卡各收到 1 次多余中断。忙碌、待审批、主动停止、切换交接各收到 1 次。修复后 r4-green 为 0、0、1、1、1、1。同步检查 initialize、设置请求和真实读回。扩展到九组后，后台任务、未知状态、设置已受理但读回缺失也各保留 1 次中断。另有单独的写入超时反例。

### 改动范围

worker 区分自然关闭、异常清理、主动停止和交接。只有自然关闭且引擎已就绪、空闲、无根任务、无待答、无后台任务时调用新增的 interrupt_before_close。发起方批准在 Adapter 接口增加这个默认方法，其他适配器沿用原 interrupt。Claude 限定新建且完成初始化的会话，排除恢复会话、已启动或尝试发送的任务、未确认写入、未知忙碌状态和故障。先处理已到帧，再核查审批、后台活动和事件队列。跳过中断仍执行原 shutdown、退出确认和超时处理。未改变主动停止和交接的尾事件处理。未修改白名单、沙箱或正式关停时序。

### 严格隔离逐次结果

下表按执行顺序，证据在本任务 logs 目录。最终四次使用独立监督器，每卡均须 gate-ok、group-empty 各一次。

| 记录 | 场景 | 桌面 / 脚本退出 | A 写 / 读 | 取消写 / B 写 / 中断拒绝 | EOF / CLI 退出 0 / 配置缺席 |
|---|---|---|---|---|---|
| r4-drain-1-restart | restart 1 | 0 / 0 | 2 / 3 | 0 / 0 / 0 | 3 / 3 / 3 |
| r4-drain-2-restart | restart 2 | 0 / 0 | 2 / 3 | 0 / 0 / 0 | 3 / 3 / 3 |
| r4-drain-3-restart | restart 3 | 0 / 0 | 2 / 3 | 0 / 0 / 0 | 3 / 3 / 3 |
| r4-drain-4-baseline | baseline | 0 / 0 | 2 / 3 | 0 / 0 / 0 | 3 / 3 / 3 |

每次都验证草稿和焦点、同进程 applied 读回、B 卡和第三卡各只读一次。前三次第三卡重用首卡的临时配置根，第四次使用新空目录。12 个进程均正常退出，私有副本路径残留为 0。两卡仍用独立私有运行时，不覆盖同运行时多卡、真实账号、真实屏幕或推理。

从仓库根执行第三轮列出的四条 Claude 命令时先进入测试目录。合成关停专项和合同可另从仓库根执行以下命令。

```sh
(
  set -eu
  export CARGO_HOME="$HOME/.cargo" RUSTUP_HOME="$HOME/.rustup"
  work=$(mktemp -d /tmp/qXXXXXX)
  export HOME="$work" TMPDIR="$work" CARGO_NET_OFFLINE=true MATOU_DISABLE_LIVE_EGRESS=1
  cd apps/native/runtime
  cargo test --offline --locked -j2 -p matou-native-runtime --features conversation-fake --lib -- worker_claude_natural_close claude_close_after_unconfirmed_write --test-threads=1
  cargo test --offline --locked -j2 -p matou-native-runtime --features conversation-fake --test claude_adapter_contract --test claude_protocol_contract --test conversation_worker_contract --test conversation_switch_contract -- --test-threads=1
  cargo build --offline --locked -j2 -p matou-native-runtime --no-default-features --lib
)
```

### 第四轮保留的失败及回归范围

- 首次修复的四组均过，日志 r4-before-supervision、r4-2-restart、r4-3-restart、r4-4-baseline。补上读回缺失保护后，r4-final-1-restart 至 r4-final-3-restart 通过，r4-final-4-baseline 桌面退出 0，脚本退出 1。一张只读卡缺 EOF、配置检查及 CLI 退出计数，不能算成功。
- 正式适配器可直接终止其子进程。测试改由 supervise.py 独立持有 Claude 检查进程，适配器的直接子进程 relay.py 仅通过私有管道传递启动参数和字节流。请求仍由 gate.py 按原白名单核验。r4-owned-1-restart 首次尝试出现两项超时，脚本退出 1。修复转发端先等读线程、后关输入的相互等待，先关闭写端再回收读线程。最终记录见 r4-drain 四组。没有重试请求或增加等待来掩盖异常。
- AC07 的 r4-contracts 中 Claude 适配器 18、协议 4、切换 20、worker 8 全过，覆盖活动轮确认、待审批、后台、主动停止、交接和未确认退出超时。全库同批 602 通过、3 失败、5 忽略，失败项为 TLS 代理夹具、合成版本探测与并发路由租约。r4-recheck 用空环境单独复测三项全过，原失败原因未证实，未宣称全库一次通过。补充读回缺失保护后 r4-guard 的 Claude 专项 22 通过、1 项旧沙箱实装用例忽略。r4-final-nodefault、r4-final-all 分别验证无默认功能 runtime 库和两包全目标。AC05 原模拟 23 组和 immediate 沿用既有证据，本轮未重跑该矩阵。
