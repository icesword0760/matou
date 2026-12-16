# Wave 3 A · 材料授权验收

分支 `feat/wave3-grants`，基线 `5220f291` 加开工时 136 项现场。**仅运行时内部授权和隔离收件已验。正式应用没有可信目的地签发方，文件选择、拖入、图片粘贴和对话引用仍不能用于真实发送。** 未打开前台、未访问 Windows、账号或私人历史，未调用在线服务。

## 哪些事实能证明权限

- `apps/native/core/src/startup.rs` 与 `ownership.rs` 管理本地数据库和独占运行进程。租约只记录进程和运行代次。Unix 本次限定真实 UID、有效 UID、SQLite 文件所有者和目标的 `unix:<uid>` 一致。这只证明本机主体。库中的会话、任务、执行环境必须同时归属未归档工作区，以工作区记录的绝对根规范化，不使用卡片 cwd。提供方必须匹配会话种类。
- `runtime/src/conversation/launch.rs` 的 `prepare_codex` 传启动参数和环境，`binding_metadata` 未给出 Codex 的已核实账号。配置 ID、可选 endpoint、模型和可查看会话均不能证明实际收件人。当前树只有 Codex adapter 覆盖 `supports_materials`。B 反馈账号查询可能返回空用户或路由，不能证明该线程的实际目的地。未读取任何真实账号。
- `core/schema/migrations.json` 可关联卡、任务、工作区和原生绑定，未找到允许当前主体把某段消息分享给指定账号和路由的策略。来源必须能同时证明可读范围、不可变账号归属、可分享目的地、消息版本和撤权信号。需产品确定谁授予这种分享权、范围及如何撤回，再接入可见问答。现在生产来源为空，不能用手填 ID、同工作区或选段确认绕过。路径引用另缺目标可见性和路径披露许可。DSH 的同号记录可替换，见既有 extension-storage 报告，未用历史文件推定许可。

## 接线与边界

以下路径相对 `apps/native/runtime/src`。在实际连接能独立证明账户、路由、模型及版本、原生会话、连接代次、字面量语义和媒体上限后，由受信原生选择回调交付只读且关闭继承的具体文件。调用 `owner/materials.rs` 的 `ShellOwner::refresh_originals(card_id, generation, target, limits, selected)`，其中 selected 只包含本次新选的规范路径和已打开文件。路径仅用作匹配和复核。相同主体、工作区、目标、连接代次和能力上限下，先重验已确认的原件，再检查合计数量和字节。新预览仅展示本次选择。换路由、改变能力或撤权后原确认失效，必须重新取得全批授权并整批预览确认。外部不能通过控制帧传入 Target、Limits、文件句柄或分享策略。每次路由、账户或能力失效时，连接方还须立即调用 `Tray::revoke`，不能等下一次用户操作。**目前没有生产调用方或连接失效通知来源**，不从环境开关或启动配置发证。

已有 `Preview → Confirm → Bind → SubmitDraft → CheckedOperation::materials → Write::blocks` 保持原提交和回执。只读句柄按偏移读取，限制在已授权的工作区文件内，不授权路径或文件选段。以设备、inode、长度、修改时间及预览摘要复验。工作线程另用只读 SQLite 连接复核库身份、主体、卡、根和代次，遇锁拒绝。取消、移除、接受、重连、卡销毁释放相关授权。服务商写入与外部撤权不能构成原子事务，实接仍须连接自身保证实际发送目标不被替换。未新增长期存储、依赖、弹窗、协议或剪贴板通道。

## 逐项结果

日志位于任务 `mt-w3-grants-1212/logs`。测试入口为 `owner/materials_tests.rs`。收件测试在隔离的正式 SQLite schema 创建两张卡，使用 `ConversationCard::real`、真实 worker 和 Codex adapter 启动本地模拟 CLI，检查子进程记录的请求及回执。账号、路由、能力和选取动作是合成输入。未跑桌面到 runtime 的文件传输。

| 编号 | 结果和证据 |
| --- | --- |
| AC-01 | 内部链通过，正式签发待验。`red.log` 记录旧实现接受同路径同字节换 inode。`final.log` 和 `final-no-fake.log` 验证无证、错用户/卡/代次/工作区、未知路由或账号、邻居文件、目录、可写句柄、伪造路径和文本范围被拒。任务归档后已排入的 Write 不能生成块。换路由后旧确认零次 turn/start，重新预览新目的地、确认后仅一次。 |
| AC-02 | 正式分享缺策略。隔离库中同工作区第二张卡不能靠手填 ID 引用。自引、跨账号、未知归属、变更版本由合成规则测试覆盖。`quote-red.log` 复现撤权移除最后选段仍占稿，`final.log` 验证显式选答复不含提问、撤权隐藏内容、移除后可保留原文字。此项正向授权用测试策略，未接真实历史。 |
| AC-03 | 模拟选择后的真实句柄及提交通过。PNG、WebP 纯图及 JPEG 文字混排各核对一次收件的 MIME、顺序和完整字节。损坏、取消、失效、旧入口未漏发。未实测选择器、拖放、粘贴或在线模型识图。普通文件、路径和 PDF 未获独立能力。 |
| AC-04 | 未启用。缺可信目标，未新增 socket、监听、落盘或控制帧字节。后续须另审私有匿名通道、描述符继承及截断释放、单次代次绑定、限额、超时和旧端协商。 |
| AC-05 | 补验见下。仅检查运行时收到真实句柄后的行为。 |

## 第一轮补验 · 同稿连续添加

- 反例见 `r2-red.log`。确认 A 后从 owner 的 EditDraft 输入“说明”，选择回调只交付 B。旧逻辑每次重签时都会改变目标并丢掉 A，追加预览失败。
- `owner/materials.rs` 现在分开处理追加和撤权。新增句柄先在原授权之外核对，通过后清空旧写操作可见的授权，再发布新集合。旧请求不能借用 B。预览在途时拒绝同目标的另一次选择；只在预览结束后裁掉未确认的句柄，避免改变预览持有的弱引用。`conversation/composer/materials.rs` 在撤权时清除原确认，保留选项供重验。
- `owner/materials_tests.rs` 的 `consecutive_native_originals` 通过正式卡、隔离库和本地收件进程逐块比对。确认 B 收到 A、说明、B，取消 B 收到 A、说明。总数量和总字节分别超限、文件损坏、预览后变更、重复旧票、迟到选择、同路径换物均有反例。换物期间 A 不能送出，恢复原对象后原稿可继续。新目标重验两张，预览中撤权后旧票不能确认新预览。每次成功场景只收到一次 turn/start。
- 没有增加正式入口或错误弹窗。追加失败且 A 仍有效时返回 A 的原稿视图，未增加专门的失败文案。正式选择回调和屏幕表现未验。合成测试不能证明线上账号或分享权限。

## 相对开工现场的改动与复跑

- `owner.rs` 增加失效清理和数据库复核，给已有夹具专属字段初始化补齐条件编译（原始报错见 `no-fake.log`）。`owner/composer.rs` 仅向同级授权代码开放可用性判断。`owner/materials.rs` 负责签发、撤权、写前复查和移除后解除阻止。
- `conversation/composer/materials.rs` 复用目标有效性判断，`materials/files.rs` 增加句柄校验和读取。配套调整 `materials/tests.rs`、`owner/submit_tests.rs`，新增 `owner/materials_tests.rs`。另有根目录协作文件 `问题.md` 和本记录。原 136 项现场保留，未提交。
- 首轮默认定点 19 项，另跑两项关闭默认功能的 owner 测试。补验后默认 20 项通过（`r2-default.log`），关闭默认功能 18 项通过（`r2-no-default.log`），两组重叠不累加。关闭默认功能的非测试库构建通过（`r2-lib.log`）。构建有警告，未按全仓验收。执行目录为项目根。

```sh
work=$(mktemp -d /tmp/mg.XXXXXX)
export CARGO_HOME="$HOME/.cargo" RUSTUP_HOME="$HOME/.rustup"
export HOME="$work/h" TMPDIR="$work/t" CARGO_TARGET_DIR="$PWD/apps/native/target/w3-grants"
mkdir -p "$HOME" "$TMPDIR"
export CARGO_NET_OFFLINE=true MATOU_DISABLE_LIVE_EGRESS=1
cd apps/native
cargo --config profile.test.opt-level=0 --config profile.test.incremental=true test --offline --locked -j2 -p matou-native-runtime --lib -- materials:: material_owner --test-threads=1
cargo --config profile.test.opt-level=0 --config profile.test.incremental=true test --offline --locked -j2 -p matou-native-runtime --lib --no-default-features -- materials:: --test-threads=1
cargo --config profile.dev.opt-level=0 --config profile.dev.incremental=true build --offline --locked -j2 -p matou-native-runtime --no-default-features --lib
```
