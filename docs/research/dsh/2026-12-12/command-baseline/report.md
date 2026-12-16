# DSH 同卡输入离线验证 · 2026-12-12

**本关建议保留 SDK 普通输入，阻断把命令交给 query 试跑，也阻断无法预先保住设置的跨端接管。** 现有三条路线中，只有同进程 commands.execute 在抽取验证中具备只尝试命令、未命中即返回的性质。它仍按名字调用，必须先保证来源。ACP 可独立选档，SDK 恢复可主动改写同一 ID 的模型。没有验证出一条已可上线、同时满足所有要求的现成通道。

## 如何复验

在本机同一目录运行，日志另存以保留原证据。

```sh
# 在本目录执行
/bin/sh run.sh > replay.jsonl 2> replay.stderr && cmp probe.jsonl replay.jsonl
```

原运行命令为 `/bin/sh run.sh > probe.jsonl 2> stderr.log`。日志 56 行，末行 PASS，标准错误空。run.sh 清空继承环境，HOME、DSH_HOME、TMPDIR 使用隔离目录，使用指定 Node v24.13.0 和文件读取白名单。隔离依靠逐段审读、固定 SHA256 和仅注入内存依赖，未依靠 Node 权限开关保证断网。无网络调用代码，无发行包入口导入，无运行时、插件宿主、账户、真实存储、GUI 或外发。仅本机安装样本，未运行下载物。全程无真实业务、模型请求和真实消息入队。

证据根 E 为 ~/.nvm/versions/node/v24.13.0/lib/node_modules/@deepseek-ai/dsh/node_modules/@deepseek-ai/。下文 X:行 指 E/dsh-X/lib/index.js。主包和取样包 package.json 为 0.2.2-rc.1，reviewed.sha256 固定读取的 10 个 JS 文件，probe.cjs 顶部 cut 逐段列范围，版本或内容变化即停。SDK 握手自报 0.0.1（sdk-jsonrpc-server:494–497），不能据此认定包版本。前报告 [输入菜单调研](../menu-parity.md) 的下载版 rc.3 仅作线索，未验证其他版本。已对照 AGENTS.md 和 docs/superpowers/specs/2026-12-12-conversation-composer-design.md v1.1 §§3–4、6–8。该仓库 5220f291 的 apps/native/runtime/src/conversation/ 下：

- launch.rs:411–435 正式准备 sdk，固定 deepseek-official/deepseek-chat。dsh/launch.rs:53–69 另有环境覆盖构造器，不能推断正式路径采用。
- dsh/adapter.rs:183–210 先初始化后恢复，742–764 query 只查首词，839–870 send 拒附件、直走 session/prompt，1038–1056 列表固定、在线改模型与权限未接。以下 SDK 探针直接调抽取方法，未穿过 Rust。中文别名、未知名及 /model 的 query 样本不代表能过 Rust 白名单。

## 证据等级与计数

**运行了本机原方法片段**。commands:78–95、102–204、266–269、287–298、327–425、440–476，scope:15–83、177–181，commands/lib/types/builtin.js:1–38 去 export，sdk-jsonrpc-server（下称 S）:239–250、260–289、297–305、504–518、525–575、583–597、713–745、755–791，command-goal:19–35，agent:102–126、181–204，acp:305–483，permission-presets:51–53、300–311。方法放到本地空类，不执行模块、装饰器、插件初始化。只复用逻辑，不代表服务可启动。

**自建部分**。单一假 Agent、注册上下文和层次链、活动追踪、品牌类型、事件投影、会话恢复服务、模型目录及解析、附件接纳、消息构造、队列和所有业务 handler 均在内存。没有调用真实压缩、计划、目标、权限写入或反馈。matched 取 command/run 已出现，candidate 仅为独立计算的 SDK 候选，即使服务缺失也能有值。expected 与 observed 依次为返回状态、handler 次数、替身业务完成次数（含查看）、普通 followup 入队次数、替身模拟的计划正文 steer 次数。writes 是假图片接纳数。原代码负责路由与生命周期，替身决定业务结果。PASS 表示预期与观测相符，包含故意诱发的误发。业务真实完成均未验。

|probe.jsonl 行|入口与样本|命中|调用/完成/普通/计划正文|观测与产品要求|
|---|---|---|---|---|
|1、2|query /compact 有历史、空历史|是|1/1/0/0、1/0/0/0|均 success，空历史不能写已压缩|
|3、4、7、8|query /compact extra、裸 /permission、/model、/missing|否|各 0/0/1/0|误发阳性，对应应拒绝、开权限面板、开已接入选择器或保稿、未知保稿|
|5、6|query /permission read-only、bad|是|1/1/0/0、1/0/0/0|合法与拒绝，不以命中报成功|
|9–10、31|query /压缩、/权限 read-only，execute /压缩|前两是，后否|各 1/1/0/0，后 0/0/0/0|别名要先按有效定义解析为规范名|
|11–12|query /plan、/plan on|是|1/1/0/0、1/1/0/1|后者产生额外任务风险|
|13、16–18|带图 /plan off、/goal abc、有图无存储、/compact|是|1/0/0/0、1/1/0/0、后两各 0/0/0/0|假写入分别 1、1、0、0，业务拒绝可能晚于接纳|
|14–15|query /goal、/goal edit|是|1/1/0/0、1/0/0/0|查看与缺参|
|19–21、22|命令服务缺失、同名遮盖、撤销内置、撤销遮盖|前三否，末是|前三各 0/0/1/0，末 1/1/0/0|目录改变可能误发或换源|
|23、34|query 同 ID 同名替身、execute 同名异 ID|是|各 1/1/0/0|均运行 local，零普通仍可执行错对象|
|24–26|候选后撤销、handler 抛错、额外 commandOnly 字段|否、是、否|0/0/0/0、1/0/0/0、0/0/0/0|均抛错，无回退|
|27|prompt /compact|否|0/0/1/0|正式发送的错误路线对照|
|28–30|execute /compact、/compact extra、裸 /permission|是|1/1/0/0、1/0/0/0、1/0/0/0|成功、拒绝、仅查询无修改|
|32–33|execute /model、撤销后的 /compact|否|各 0/0/0/0|undefined，保稿拒发|
|35|execute 调用方先超时|是|截止 1/0/0/0，迟到 1/1/0/0|自建确定性截止点，先仅 run，后 done。未知时不重投|
|36–38|自建 guard 遇遮盖、撤销、同 ID 替换|否|各 0/0/0/0|仅证明同步对象比较可阻挡这三例|

## 命令为什么会误发

S:713–745 的 query 只接 sessionId、contentBlocks，无只命令开关。S:525–575 在缺服务、未匹配时走 prompt，S:504–518 先 followup 再回 messageId。已选定 line 后执行返回 undefined 则抛错，handler 错误也不退回正文。第 24 行通过替身强制在调用前撤销，未证明现场有该时间窗口。第 27 行表明直发 prompt 连匹配都不做。不能靠响应拦截。

commands:327–395 可只调 execute，名字或语法缺失在 run 前返回，查到定义后才调用 handler。scope:27–37 同层重复拒绝、撤销可重复调用，177–181 局部覆盖全局。builtin.js:19–38 精确名优先，内置身份靠 definitionId。commands:165–181 保留传入 ID，本实验不证明真实宿主容许不受信插件冒名。建议受控宿主绑定会话、Agent、目录代次及受信注册对象，提交时用 find 同步核对同一对象再立即 execute，期间不跨异步边界，生命周期内防止热卸载。对象对照仅限同进程，未覆盖重入、上传等待或调用中卸载。无可信来源、无法保证稳定、undefined、拒绝或未知一律保稿，不切路重试。执行器可自行发任务，任意插件不能仅凭 execute 获放行。

业务语义另由静读核对。command-compact:49–64 拒绝尾文，空历史可 success，需核 summarySeq 与实际覆盖。permission-presets:213–235 裸命令仅查，显式值才尝试应用，产品裸写只开面板。plan-mode:188–235 仅 off 特判，其他非空正文或图走 steer，开启应显式选择裸 /plan，手输 on 先澄清意图，不能静默吃掉正文。command-goal:19–35、175–184 及日志 39–44 表明 status、pause now 均解析成创建目标，先确认创建或替换。图片仅测结构占位，未解码或落盘。做参数和附件检查要早于接纳。业务结果应核实际压缩记录、计划生效时点、目标状态及权限双项。关联请求、commandId、run/done 和业务事实，丢回执先查状态。S:140 的完成通知未实跑。

## 同 ID 为什么还会变设置

- **SDK**。日志 45–47 用同一合成 ID s 各自独立恢复。原 p/terminal/high，同路由无指定档保留 high，显式 low 写一条 selection，换 fixed 则写 fixed 且不带旧档。三次均回 {}，同实例重复恢复被拒。S:467–497 初始化保存参数，583–597 普通恢复分支及 765–781 setup 主动 select，agent:151–172、190–203 说明 pending 优先于 lastUsed。scheduledSessions 另有分支未测。原方法触发的是内存事件，未证真实持久化。相同 ID、空回执、wait 均不能证明设置连续。先恢复再拦输入可能已经改写记录。
- **ACP 独立样本**。acp:334–479 的 options/set 及日志 48–52，旧记录优先于假默认，取公布值换 other 后重新列档，样本无默认时返回空串。旧 high、坏模型和 permission 拒绝且写入数不增，low 生效于内存选择。首次成功后模拟路由解析失败，仍返回当前模型但推理选项消失，不能由此断言可用或无推理能力。静读 acp:658–673、695–727、1190–1225、1261–1298，resume 检查 cwd 并回 configOptions，set_config_option 回新选项，拓扑变化可通知。未见独立通用 get 或 commands.execute 请求。选择应从下一模型步骤核实，未验实际请求、重启或 ACP 传输。单次审批不证明长期权限。
- **权限**。日志 53–55 只跑 derive，固定标签 read-only，双项 read-only/ask 得 read-only，缺 sandbox 且假宿主默认 workspace-write 得 workspace-write，read-only/never 得 custom。permission-presets:296–310、376–395 缺项可能补宿主默认，全空未播种用默认预设，auto 缺集成可拒绝。未执行补写。须核有效沙箱、审批策略、授权范围和路由，不能只读标签。当前 SDK/ACP 所查方法未证可完整读回。
- **终端静读**。同一 Node 根 lib/node_modules/@deepseek-harness-tui/dsh-tui 0.19.0 的 lib/types/dsh-adapter/channel/session-resume.js:74–105 优先持久路由，有 SessionAlreadyOwnedError 分支。未验跨进程锁、落盘、真实 TUI 使用的组合或双向接管。角色预设不证明权限。

## 最小决策与上线阻断

1. 低成本保留 SDK 做普通输入。菜单、手打和发送共用提交前判断，已认领意图永久隔离到取消，未知、失效和不安全的按文字发送均保稿。当前不开放靠 query 的命令或固定模型强行恢复。
2. ACP 可作为整段会话唯一写者的候选，适合优先验证选档。尚缺同等命令、权限连续和历史证明。不得为切档临时并开 ACP。
3. 若要同时覆盖五项，优先另行授权验证单一同进程宿主。原注册表、AgentModel、权限派生各有局部证据，组合装载、来源绑定、审批桥、生命周期和存储兼容尚未证实。没有拼接协议、引入依赖或迁移。

交接前按 v1.1 §7 核最后有效 ID、目录、账号路由、模型与档、权限双项、待答、当前轮、队列、持续目标及后台活动。目标端可能先写设置、自行续跑或提前接收键盘时，在停原端前阻断。能安全交接才冻结输入、确认原端释放、唯一目标恢复同 ID、复核再放行。权限扩大、身份错或权限未知绝不放行。权限已证等价或更严但设置有差异时列差异供选择，模型未知须明确选到可核实值或返回。回退同样先释放。上线还缺经授权的真实单写者往返、失联与拒绝、业务完成、下一步有效配置及双平台实机证据。以上均为阻断条件和建议，未实施产品改动。
