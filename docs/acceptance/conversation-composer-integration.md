# 会话输入区离线联调

2026-12-12 · feat/composer-integration · macOS 无头。部分接通，未达到全量验收。正式默认关闭。测试只操作合成卡片、隔离目录和本机模拟协议进程。

## 2026-12-13 · 后续复验索引

下方原始表格是 12 月 12 日的阶段记录。后续增加了设置读回、四卡共享运行时及正常退出保稿；不能据此把模拟端、真实 CLI 离线、实机界面和在线结果合并计为通过。正式开关保持关闭。

| 规格 §8 | 已有证据 | 尚不能承诺 |
|---|---|---|
| 01–03 手打、点选与来源 | [动态目录](composer-live-catalog.md)、[编辑来源](conversation-draft-edit-origin.md)：同名冲突与旧目录拦截，发送后立即编辑不误删 | 未锁定版本的技能不执行；原生审查不以文字替代。系统输入法待实测 |
| 04–05 附件与引用 | [原件授权](composer-wave3-grants.md)、[送达读回](composer-wave3-wire.md)：模拟授权、撤销、混排、错误与迟到回执 | 缺目的地可靠身份、能力上限和分享策略，不能用同工作区或文件路径代替授权。真实选择、粘贴、拖放未验 |
| 06–07 审批、恢复和失败 | [四卡重连](composer-fourcards.md)、[正常退出](composer-quit-draft.md)：已确认纯文字可回读；未确认送达不新增保存，未核实原身份不自动发送 | 重新获得写入权限需要原账号路由、权限及设置等独立证据；实际终端往返受阻。崩溃、最后未确认按键不在保证内 |
| 08 模型、档位和权限 | [桌面接线](composer-wave3-wire.md)、[离线 CLI](composer-offline-cli.md)：Claude 真实 CLI 离线读回；Codex 桌面到模拟端读回 | 严格隔离下 Codex 实际创建线程返回 -32600，不认领设置成功。模型选项不能证明权限等价 |
| 09 差异与外发 | [联调记录](#按契约核对)、[扩展适配](composer-wave3-extended.md)：只认领实际回执，不把受理当完成 | 未验证的审查、外发、队列撤回和目标续跑不启用 |
| 10–11 可达性与负载 | [无头交互及耗时](composer-wave3-uxcheck.md)、[隔离窗口](composer-isolated-window.md)、[Windows 交叉检查](composer-windows-cross-check.md) | 未看到 macOS 首帧，Windows 未运行。两平台真实负载下按键到可见帧的 P95 均待测 |

## 12 月 12 日原始联调范围

桌面和私有子进程均须为调试构建并显式设置 `MATOU_COMPOSER_V1=1`。只有 Hello 有交集且运行时已 Ready 的连接才可发起目录查询。每个私有子进程只拥有一个桌面管道。换进程不继承资格。关闭该开关后保留原文字路径。

| 提供方 | 新链路已验证 | 暂不开放或仍待接入 |
| --- | --- | --- |
| Codex | 菜单及手打压缩、指定轮指导、停止。合成授权下桌面选段、撤权移除、发送及原卡回执。66 条分批选段已验。纯图和混排另从 owner 授权文件入口完整解码到模拟 CLI。专用压缩回复只说明受理，保留手打原文。指导核对回复轮号，停止等该轮结束 | 技能列表未给出可锁定版本，不能按名字或路径替代。无可靠下一轮排队。通用文档无依据 |
| Claude | 既有文字和适配器合同 | 模型控制回执缺有效设置读回。图片、PDF 有块格式依据，未接通该家实际发送。忙时控制未开放 |
| Antigravity | 加号、手打 /model 和底栏共用当前会话的模型选单。经 session/set_config_option 读回模型。已验证取消、选择、配置不一致、拒绝、无回复和迟到 | 推理档及材料能力没有联动的确证，保持关闭。图片需要当前 ACP 会话明确能力。无指定轮指导和排队证明 |
| DSH | 既有 SDK 文字和适配器合同 | 无只执行压缩的请求，禁用 query 兜底。无附件库证明，不改用 ACP，不开放恢复、保队唤醒或忙时控制 |

## 按契约核对

- AC-01 部分通过。protocol_contract 的新旧结构互解与 private_child_negotiates_composer_per_connection 检查三组真实子进程握手。首次红测双方启用仍返回 false。目录由卡片下发，Ready 重置范围，操作携带来源、版本、草稿、消费区间和轮次。两个同时存活的无头桌面桥各连独立私有进程，向第二张卡分别套用第一张卡的范围、模型来源，均拒绝绑定。另一卡当前值不变，模拟进程零写。旧端使用能力关闭和旧结构互解模拟，未用历史安装包。
- AC-02 核心路径通过。composer_menu_to_private_runtime 从 GPUI 实际加号、行、发送按钮及输入编辑回调，经 RuntimeCommands、私有子进程、owner、worker 和 CodexAdapter 到 fake-codex.cjs。检查两次 thread/compact/start、一次 turn/start、一次 turn/steer 和一次 turn/interrupt。再次点击未决版本及输入 /compact trailing 后取消，没有额外写入，保留尾文并说明不接受参数。核对回原卡的关联结果，未用通用轮结束认定压缩生效。Antigravity 另测五种回应。按 Esc 取消和提交 /model 打开选择器都没有发正文，最后点选只写一次设置，原文保留。回读不同值保留实际值，超过三秒先报未确认，稍后以配置更新当前值。第一次使用长临时路径出现辅助控制 socket 路径过长，改短目录后复跑。
- AC-03/04 部分通过。授权仅能由 owner 侧测试代码注入。Grant 逐项区分路径引用和原件，Source 单独检查读和分享。缺当前用户、工作区、账号、路由、精确授权或目标能力任一证据，不从 cwd、同项目、可读历史或选择器字符串推断。接入点在 owner/materials.rs 的 Tray，预览确认和最终发送相互独立。正式环境无发证者，候选保持关闭。material_owner_checks_revoke_before_native_write 验证伪造路径、跨账号、跨项目及无分享权过滤，引用预览和确认、撤权零写、路由变化重验及纯图专用原生块。material_owner_orders_edited_text_around_image 捕获编辑后图文错位，修复后模拟 CLI 依次收到 before、图片、after。已确认材料支持正文撤销重做，使用同一撤销组保存材料句柄与位置。缺少对应历史或位置证据的整稿替换、恢复仍拒绝。文件与纯图从 owner 入口验证，系统文件选择器到 CLI 未贯通。引用的桌面全链证据见 AC-09。不能据此开放真实图片。原件字节校验见 AC-13。临时剪贴板图无可信目的地及能力，未建立匿名通道。没有监听或落盘替代。
- AC-05 部分通过。stale_turn_or_approval_cannot_steer_or_interrupt 检查错轮及有待答时模拟 CLI 零控制写入。停止只针对当前轮，等待匹配的结束事件。保留原 QueueNext 拒绝。切换在有材料、在途或涉及本稿正文的未决操作时阻断。既有切换合同不证明新目标启动参数全链验真。
- AC-06 部分通过。SubmitDraft 可选操作必须匹配 owner 的完整绑定。空操作不能领取绑定。按原代次版本消费，未确认记录不自动重投。现有编辑来源三组回放独立运行。未实现跨进程崩溃后的业务结果查询。
- AC-07 只计实际运行的测试。无头点击、布局边界和协议收件记录不能代替前台视觉、真实输入法、平台性能、Windows 或线上验收。

## 返工复验

### AC-08　独立能力与切换

- 适配器分开声明压缩、材料、指导和停止。共用卡、提供方、引擎代次、会话和忙闲条件。目录和执行端分别检查。已有排队入口仍拒绝，不能以能指导推断可排队。
- 正例在关闭压缩的合成问答卡完成引用发送、指定轮指导和停止。反例在仅保留压缩的卡完成菜单动作，进入忙时后指导、停止均不可用。绕过按钮使用真实轮号构造两条 IPC 请求，绑定指导和停止分别被拒，模拟 CLI 收件记录没有 turn/steer 或 turn/interrupt。另在 owner 注入有授权但没有材料能力的状态，目录不列且直接请求被拒绝。
- 预检沿用实际切换协调器。仅双端协商的开发连接额外核对卡片类型、执行环境、工作目录和只读状态。确认前后重查，停止源之前、启动目标之前和放行前再查。旧目标的工作目录或提供方改变时拒绝。已有会话缺独立账号路由、等价权限、模型和档位、安静启动参数等保证，真实恢复在释放旧端前拒绝。Inspect 和 Retry 不能凭旧绑定另开引擎。仅有新建记录、无运行历史、无旧绑定的真实新卡可尝试首次切换，仍须经过原有的退出、Ready、身份与历史检查。开发开关关闭的旧链不改变。
- composer_switch_refuses_unverified_resume_and_changed_target 使用隔离数据库，验证拒绝未证恢复、直接重建失败和切换前后更换提供方时校验失败。未实测真实新卡或既有会话恢复成功。完整同权限恢复和保队交接仍缺上游事实，未宣称已接通。

### AC-09　桌面选段、取消、撤权和继续编辑

- 仅在调试构建、conversation-fake、隔离 shell、模拟 CLI 和禁止在线访问同时成立时允许合成问答夹具。只含 Keep 和 Revoke 两组固定问答，空文件授权，客户端不能指定发证路径或读取历史。正式环境没有发证者。该开关还强制关闭压缩。
- 在无头 GPUI 输入 @，点击第一条后取消，原 @ 仍在。重选，取消勾选问题，只保留答复。显式切到其他提供方，追加第二条。输入 body，调用真实编辑器撤销和重做，分别核对空正文及 body。第一个发送动作在绑定时撤回第二条分享权，两条材料只显示稳定移除句柄，模拟端 turn/start 为零。逐项移除第二条，第一条重新核验通过，明确再次发送。模拟端只收到一次 turn/start，含 Keep-answer 和 body，无 Keep-question、Revoke。原卡收到 Accepted，随后 turn/steer、turn/interrupt 各一次，压缩零次。
- 材料失效时隐藏整个批次的受限信息，保留逐项移除和重新核验。撤销证据沿用原有有界历史，材料按句柄匹配，确认替换编辑器后重新开始撤销分组。不跨编辑器猜测位置。选段每页最多 16 条，候选摘要每项最多 64 字，最终预览显示实际所选文字。系统选择器、剪贴板临时图、前台视觉及 Windows 尚未验证或未接入。
- 定位记录 r2-red.log 中无压缩时拿不到材料预览，r2-undored.log 中有材料撤销报忙。r2-ipcquote2.log 暴露第二项确认按钮被挤出，r2-ipcquote3.log 暴露编辑器替换后撤销组冲突。调整待确认行顺序、同步撤销分组后 r2-ipcquote4.log 通过。进一步的独立能力组合见 r2-both.log。

### AC-10　压缩受理后原正文仍能发送

- r2-red.log 复现菜单压缩锁住无关正文。现在按操作名、草稿代次和版本防重。只有实际消耗正文或材料的未决操作才阻止该稿再次提交。含 ordinary body 的草稿从加号执行压缩，受理后正文未改，手动发送一次，模拟 CLI 收到一次压缩和一次正文。手打 /compact 同版本再次点击不会增加请求，无参命令带尾文仍不发。
- 同一运行时可核对最近关联结果，桌面存活期间保留未确认的操作标识。进程完全退出后不能证明对方收到或执行，旧管道不重放，不从当前闲置状态推断成功，也不补发。缺独立完成事件与持久化回执，重启后无法保证跨进程去重或恢复业务结论，没有新增存储。

## 第二轮补验

### AC-11　长会话逐条选择

红测在 66 条合成消息中看到 0 条勾选，实际预览带了第 65、66 条。现在运行时只发当页候选和所选正文，长列表从最近一页开始，每批最多 16 条。翻页保留选择，点选和翻页都换票。取消最后一条后显示空选择，只能取消或继续选，不能把空数组当成默认问答提交。选段按对话顺序发送。候选角色、翻页、状态、操作沿用卡片语言，预览中的引文保持与实际发送文本一致。

`composer_menu_to_private_runtime` 走无头 GPUI 点击、私有进程和模拟 CLI。英文卡片断言最近两条选中，可见取消按钮与空选提示。first 清空后往前翻四次，只选第 1 条，翻回并勾选再取消第 66 条。last 仅取消第 65 条。两种收件记录都只有一次 turn/start、一个所选标记。revoke 在绑定时撤权，预览脱敏，零写。运行时另验证旧分页、旧取消、旧确认及空选确认都被拒，当前选择可继续操作。

### AC-12　材料异常恢复

红测复现本地派发失败后正文仍被阻止发送。桌面只在派发成功后记录在途编号。运行时对失效请求按范围和编号回复，页面只接受对应答复。确认与取消同时点击只派发先到者，旧响应不能解锁后续请求。预览未改变正文时不再用整份草稿回写编辑器。断线清理在途编号，已有材料或状态不明时仍禁发，重连获得目录后可请求核对，不会重投。

`material_refused_dispatch_does_not_latch_input` 和 `material_requests_match_replies_and_recover_without_plain_fallback` 检查本地拒发、运行时拒绝、旧版本、迟到答复、并发取消和断线。edit 联调在勾选后修改正文，确认被拒，重新核验只返回取消句柄，取消后继续编辑得到 `@body!`，模拟 CLI 零写。此处没有跨进程恢复授权或找回丢失材料的能力。

### AC-13　仅图、损坏像素和换文件

`material_owner_checks_revoke_before_native_write` 使用测试端签发的隔离原件授权。红测为 CRC、压缩流和尺寸均有效但像素过滤器无效的交错 PNG。修复后预览阻断，模拟 CLI 零写。另一条在解码确认并绑定后把文件换为另一张 PNG，提交被拒，仍零写。恢复原件并重新核验确认后，CodexAdapter 模拟收件恰好一次，data URI 与原件字节一致。混排另由 `material_owner_orders_edited_text_around_image` 核对。

运行时和桌面共用锁定的 image 0.25.10。显式限制 PNG、JPEG、WebP 和既有字节、8192 单边、16777216 像素与 128 MiB 解码预算。每次从授权文件读取后用同一份字节解码和编码，摘要包含文件身份及原生块。解码不持授权锁，交付前重核快照。未给客户端授予路径权限，未新增存储或字节传输。端到端样本为 PNG，JPEG 和 WebP 未各做 CLI 收件，真实文件选择器、拖放与剪贴板图仍待验收。

## 能力依据和缺口

- Codex 的 thread/compact/start 只有相关 RPC 的空对象回复。thread/compacted 带 threadId、turnId，可生成会话时间线标记。item/completed 的 contextCompaction 没有额外标记，turn/completed 只证明轮次结束。三者均缺与发起请求对应的操作 ID 或由回执给出的目标轮，无法区分自动压缩和这次点击。受理后防同版本盲重发，保留草稿。没有可靠的独立结果查询和解除未决入口。
- Antigravity 的配置选项来自本次会话公告，模型项不唯一、缺当前值、来源变化或已撤回均不执行。配置请求进入本地队列只显示等待，不宣称对方已受理。拒绝或无可靠配置时撤下旧值。迟到读回只更新目录，不把新稿当成旧操作清除。
- 本地读取需要可信工作区、用户、规范根和具体对象的读许可。路径外发另需对路径本身的引用许可。原件还需单项发送许可、接收方账号与路由、媒体类型和限额。跨卡还需来源会话的读和分享许可、可见消息范围与版本。单凭卡所在目录、用户选中一个路径、能查看对话均不够。最小接入位置是 owner/materials.rs 中的 Tray，取得可信事实后复用 Preview、Confirm、Recheck 和提交时的 prepare，不让桌面提供授权。
- 当前 @ 默认只列符合许可的路径和同提供方、同账号会话。主动进入「其他 Agent 的会话」才检索同工作区可分享的其他提供方。预览默认最近问答，可以逐条选择。文件选择和拖放已接预览请求，未以真实授权打开。临时图片缺可信目的地和已确认范围，Unix 未开通传输，Windows 同样关闭。Claude、Antigravity、DSH 未验证实际材料写入。
- 控制沿用原切换流程，增加在途、材料和交接前后核验。缺完整交接事实时的行为见 AC-08。四家均未取得可按原生队列项确认、撤回、排序的一组证据，排队和保队唤醒均不开。四家既有合同覆盖不代表新增动作均接通。

## 第二轮运行记录

隔离环境与下方复跑命令一致。798 项通过，覆盖原 796 项，新增两项桌面材料异常恢复。另验重连 3 项和 12 组私有子进程联调。前台实机与在线服务不计入。按任务目录 `mt-cmp-connect-1212/logs` 核对以下记录。

| 记录 | 覆盖范围 |
| --- | --- |
| r3-red.log、r3-imagered2.log | 旧行为的隐藏选段、派发失败卡住和损坏像素漏检 |
| r3-runtime.log | 运行时单包 572、八组合同 110，含单独输出的 17/17 |
| r3-desktop.log | 桌面 113、三组草稿回放、重连 3、原有 8 种 IPC |
| r3-longs.log | edit、first、last、revoke 四种新增 IPC 各通过一次 |
| r3-final-materials.log | 增加旧页面回调隔离后，重跑子进程协商、3 项桌面材料测试、短选段和四种长会话配置通过，不重复计数 |
| r3-gates.log | 标识检查、差异检查与依赖差异 |
| r3-build.log、r3-check.log | 运行时独立构建、两包全部目标检查通过，保留编译警告。锁文件仅为运行时增加已有 image 一项 |

## 返工运行记录

本地 macOS，无头 GPUI、独立私有运行时、本机模拟 CLI，隔离 HOME、TMPDIR，未访问真实会话。返工共 796 项通过（运行时库 572、合同 110、桌面 111、单独回放 3），覆盖原 795 范围及新增切换验证。另跑 3 项重连和 8 种桌面 IPC 配置全部通过。标识门禁和差异检查均通过。任务目录 mt-cmp-connect-1212/logs 的 r2-runtime.log 对应运行时与合同，r2-desktop.log 对应 111 项桌面、3 组回放、3 项重连和 8 种联调配置。r2-negative.log 是追加直接 IPC 拒绝断言后两种新配置的复跑，不重复计数。r2-check.log 为全目标检查，存在编译警告。

## 第一轮结果（保留基线）

- 运行时库 571，合同 110（Antigravity 17、Claude 18、Codex 18、DSH 17、宿主 1、切换 20、worker 8、协议 11），桌面原筛选 111，另跑三组回放 3。合计 795 项通过，包括原 790 范围。三组回放在普通库运行时标记 ignored，指定输入后已单独通过。
- 另测桥接重连 3 项通过，覆盖版本拒绝、替换进程后 Ready 前不可发送、管道前排队旧输入不重放。独立无头联调同一用例跑 6 种配置均通过，Codex 增加无参尾文和未决重复点击后单独复跑通过，不重复计数。未启用前台 GUI 或真实服务。
- 全目标 cargo check 通过，有编译警告。标识门禁与 git diff --check 通过。当前为未提交工作树。任务运行记录位于 mt-cmp-connect-1212 的 logs 目录，联合日志为 joint-runtime.log、joint-desktop.log、joint-check.log、reconnect.log、ipc-tail.log。先失败后通过的定位记录包括 red.log、matred.log、ctlred.log、modelred.log、mixedred.log 和 mixedgreen.log。

## 复跑

在仓库根目录运行。需本机已有 Cargo 缓存、Node 和 pnpm。TMPDIR 使用短路径，防止 Unix socket 超长。运行时测试先生成私有子进程，再执行桌面联调。不要把模拟开关设置到全局环境。

```sh
set -eu
work=$(mktemp -d /tmp/mXXXXXX)
export CARGO_HOME="$HOME/.cargo" RUSTUP_HOME="$HOME/.rustup"
export HOME="$work/home" TMPDIR="$work/tmp" MATOU_TEST_EDIT_FRAMES="$work/frames.json"
mkdir -p "$HOME" "$TMPDIR"
export MATOU_DISABLE_LIVE_EGRESS=1 CARGO_NET_OFFLINE=true
cd apps/native
run() {
  cargo --config 'profile.test.package.matou-native-desktop.opt-level=0' --config 'profile.test.package.matou-native-desktop.incremental=true' --config 'profile.test.package.matou-native-runtime.opt-level=0' --config 'profile.test.package.matou-native-runtime.incremental=true' test --offline --locked -j2 "$@"
}
cargo build --offline --locked -j2 -p matou-native-runtime --features conversation-fake
run -p matou-native-runtime --features conversation-fake --lib --test conversation_host_control_contract --test conversation_worker_contract --test conversation_switch_contract --test protocol_contract --test claude_adapter_contract --test codex_adapter_contract --test antigravity_adapter_contract --test dsh_adapter_contract -- --test-threads=1
MATOU_CONVERSATION_FIXTURES=1 MATOU_TEST_COMPOSER_CLI=1 MATOU_COMPOSER_V1=1 run -p matou-native-desktop --features conversation-fake --lib composer_menu_to_private_runtime -- --ignored --test-threads=1
for mode in ok wrong reject hold late; do
  MATOU_TEST_ACP_MODEL="$mode" MATOU_CONVERSATION_FIXTURES=1 MATOU_TEST_COMPOSER_CLI=1 MATOU_COMPOSER_V1=1 run -p matou-native-desktop --features conversation-fake --lib composer_menu_to_private_runtime -- --ignored --test-threads=1
done
MATOU_TEST_QUOTES=1 MATOU_CONVERSATION_FIXTURES=1 MATOU_TEST_COMPOSER_CLI=1 MATOU_COMPOSER_V1=1 run -p matou-native-desktop --features conversation-fake --lib composer_menu_to_private_runtime -- --ignored --test-threads=1
for mode in edit first last revoke; do
  MATOU_TEST_LONG_QUOTES="$mode" MATOU_TEST_QUOTES=1 MATOU_CONVERSATION_FIXTURES=1 MATOU_TEST_COMPOSER_CLI=1 MATOU_COMPOSER_V1=1 run -p matou-native-desktop --features conversation-fake --lib composer_menu_to_private_runtime -- --ignored --test-threads=1
done
MATOU_TEST_MENU_BODY=1 MATOU_CONVERSATION_FIXTURES=1 MATOU_TEST_COMPOSER_CLI=1 MATOU_COMPOSER_V1=1 run -p matou-native-desktop --features conversation-fake --lib composer_menu_to_private_runtime -- --ignored --test-threads=1
run -p matou-native-desktop --features conversation-fake --lib -- conversation_input:: rename_input:: conversation_wiring:: conversation_view:: conversation_materials:: --test-threads=1
test -s "$MATOU_TEST_EDIT_FRAMES" && run -p matou-native-runtime --features conversation-fake --lib -- replay_native_draft_frames replay_repair_frames replay_cross_batch_and_restore_frames --ignored --test-threads=1
run -p matou-native-desktop --features conversation-fake --lib -- normal_child_exit_restarts_but_compatible_hello queued_old_input_paused_before_pipe hello_version_mismatch_blocks --test-threads=1
cargo check --offline --locked -j2 -p matou-native-runtime -p matou-native-desktop --all-targets --features conversation-fake
cd ../..
pnpm check:identifiers
git diff --check
```
