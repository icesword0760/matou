# mt-dsh-sdk-38｜同一张卡切聊天，现用 DSH SDK 能保住什么

## 一、完成情况

**建议本轮保留 SDK 作为普通聊天基线，暂不开放靠 query 试发的受检动作，也不为压缩直接换 ACP。** 当前 SDK 能把根会话问题送给人、能排下一轮，缺单轮停止、受检命令和完整读回。本机 ACP 有取消和选档优势，却限制同一会话的并发 prompt，且该包明列不提供命令、计划和交互提问。换掉 SDK 仍缺压缩入口，还会损失已有体验。两者均未证明整卡交接达标。

已完成本机静态装配、公开请求表、处理器及隔离反例研究。真实账号、持久化、整套宿主和 CLI 往返不在本轮实测范围。结论只针对本机发行代码，不代表上游最新或码头已上线。

## 二、实际成果

目录 .。report.md 为本报告，run.sh、probe.mjs、results.txt 为复跑材料。没有产品改动。

- 本机 which dsh 为 ~/.local/bin/dsh，脚本 4–9 默认选 ~/.nvm/versions/node/v24.13.0，已确认该 node 可执行。允许 DSH_NODE_DIR 覆盖和回退。未读正式进程环境，不能断言每张卡的覆盖值。
- D = ~/.nvm/versions/node/v24.13.0/lib/node_modules/@deepseek-ai/dsh（realpath 同址），D/package.json:2–4,14–15,57–58。以下相对 D/node_modules/@deepseek-ai，简写 X 指 dsh-X/lib/index.js，B、A 分别指 dsh-base、dsh-sdk-app 的 cordis.patch.yml，S 为 sdk-jsonrpc-server，P 为 dsh-sdk-protocol/lib/types/types.d.ts，R 为 results.txt。CLI、sdk-app、sdk-jsonrpc-server、sdk-protocol 各 package.json:4 均为 0.2.2-rc.1。S:494–497 的 0.0.1 是握手字段。
- official-bundles:8–9 将 sdk 定为 B + A，另有独立 sdk-minimal。B:79–83,138–147,259–276,312–337,355–379,517–518 装入问答、存储、审批、技能、命令、计划目标、压缩和子任务等。A:11–27,46–77 加启动器、RPC、文件、调度和提问工具，禁 HMR。sdk-app:36–42 发布启动就绪，S:817–854 独占标准输入输出，初始化等待 loader。D/lib/profile-boot-e2mS45fC.js:225–232 还允许 profile、用户及 --patch 覆盖。这里只核默认组合，未读取用户覆盖。
- 旧评估 review-ui-session-feasibility.md:25,32 的问答与命令结论须加根会话、显式协商、未命中回落和完成证据条件。指定设计 §6–8、验收 §2、技术 §5 的单写及失败保稿原则沿用。

## 三、验证结果

原生表示当前公开协议有路径，括号内是启用条件。需扩展表示已有内部能力但公开 RPC 不足。缺失针对当前 SDK 通道。未知表示未能证明用户结果。S:713–744 与 P:180–229 为请求和通知总表，以下未标 R 的为静态证据。

|用户操作|判断及可见边界|证据|
|---|---|---|
|权限审批|原生，initialize.approvalRequests=true。根和归属链内存活子任务可单次允许、拒绝、取消。仅传会话、工具名、可选 callId/reason，无改参或永久允许。审批撤销没有对应独立通知，迟答不能视为生效。|S:381–393,623–633，P:230–244，sdk-protocol:92–130,219–227，R2,7,14|
|结构化问答、取消、子任务|根原生，需 capabilities.userQuestions=true。按题 ID 交 selected/custom，用户关闭与运行侧撤销不同。受管子任务直接问人缺失，领域服务先拒绝，不能靠转发通知补。默认 legacy，timed 需配置，超时后补答 RPC 缺失。|A:67–68，tool-ask-user:180–200,212–223,305–316，user-questions:539–543,622–655,676–717，S:165–225,395,490–491，R6–14,27–28|
|菜单、技能、压缩|部分命令原生，动态目录、技能指定副本和只执行命令需扩展。query 按首个文本块、当前目录、定义 ID 及语法识别，未认领转 prompt。命中后执行返回空会报错，和识别前撤销不同。裸压缩无参数，空历史也成功。|B:312–337,355–361，dsh-commands/lib/types/builtin.js:19–38，S:239–250,297–304,525–574，R15–26|
|计划与目标|原生但依赖上述分派。裸 plan 进入，off 退出，on 等文字会作为任务 steer，计划批准另走问答。裸 goal 查看，支持 edit、pause、resume、clear，status 落创建解析。目标激活与最终完成须分开看。|plan-mode:188–232,264–280，command-goal:19–35,110–180，S:40–65,115–145|
|模型、推理档、账号|初始化原生，进程级 provider/model、可选推理档和 token 上限，先解析路由。无当前会话选档、枚举、账号证明或有效值 getter。恢复能改选择。账号一致性未知。|P:15–33，S:467–497,765–790，agent:190–199，R1–5|
|权限修改与读回|带预设原生，裸 permission 被 query 排除，即使内部 handler 能显示当前值。改预设、沙箱和审批按顺序写，可能只改变部分字段。完整读回需扩展。缺字段可用宿主默认补齐，默认可能是工作区可写、询问。|S:239–250，B:239–276，permission-presets:213–236,296–310,355–395|
|运行中插话|原生排下一轮。普通 prompt 调 followup，无法指定当前轮下一步 steer、撤回或列队。待答时发正文并未回答。wait 等根闲置及子任务检查，不能证明指定消息已消费。|S:504–517,605–622，agent-loop:570–578，R10–12|
|中断|单会话取消、关闭缺失。shutdown 作用于整个服务，撤销问答、等命令、清理后代和句柄，插件再退出。内部 cancel 有保留队列选项，无法从此 RPC 指定。|S:667–705,742–744,831–853，agent-loop:579–588,1587，R25,28|
|同 ID 恢复、历史回放|resume 原生，返回空对象，调度已恢复者还有复用分支。历史回放缺失，旧事件不重发。未知 ID 的 prompt/query 或工作目录查询可触发创建，不宜拿来探测旧卡。|S:396–414,583–597,655–659,746–790，session:1349–1353，R1–5|
|图片、文件、@ 引用与 +|原生内联 PNG/JPEG/WebP/GIF 入附件库，可传持久块。命令仅允许单文本及编码图片，还受定义限制。文件服务已装配，SDK 无通用上传、凭证获取、@ 搜索或解析 RPC。普通块透传不能证明模型读到文件，端到端未知。|P:72–89，B:143–147，A:48–55,73–77，S:260–288,297–332，commands:352–378,440–475|
|流式、工具进度|原生日志事件、状态、子任务始末、命令完成。工具调用与结果可随日志出现。逐字实时增量、通用工具中间进度缺专用通知，已提交消息内含流记录。事件覆盖运行时内多会话，须按会话及父子关系分流。|P:142–194，S:415–460，agent-loop:940–958，dsh-session/lib/types/types.d.ts:332–355,360–390，R15,18|

### 隔离复跑

在上述目录运行，正常无差异。仅本机指定版本。输出中的入队数字是合成 followup 的累计次数。

```sh
set -o pipefail
/bin/sh run.sh | cmp - results.txt
```

run.sh 清空环境，HOME、TMP、DSH_HOME、cwd 均在新建的隔离运行目录，Node --permission 仅开放指定读取。probe.mjs:1–29 用模块装载钩子读取完整发行模块，未截取方法。双端 JsonRpcLineTransport 经内存流调用 HarnessSdkJsonRpcServer.handleRequest，使用原 UserQuestionService、CommandRuntime、scope、内置别名、压缩注册和处理器。其余依赖含 Cordis 生命周期、装饰器、schema、Agent、路由、存储、消息构造和 compactNow 均模拟，未调用 apply 启动 SDK 宿主。直接触发领域问答和审批事件，不经过真实模型、工具决策或权限策略。

- R1–5 每次新内存实例恢复 R，原 P/A/high。初始化 A 未给档、A/low、B 未给档，setup 对 select 的入参依次为 A/high、A/low、B 无档，响应均为 {}。真实 select 遇相同记录不追加，变化则写 model/selection。模拟通知为零不能推出真实恢复没有新事件。
- R2,6–14,28 关闭协商时无其他答者返回 NO_PROVIDER、审批走 next。开启后根选 a 加自填 x 成功，子 DELEGATED_CALLER，失效对象 CALLER_NOT_LIVE。根和子审批都收到 allowed-once。关闭问题 ASK_CANCELLED，漏题 BAD_ANSWER。待答时正文 next 得 messageId，随后撤销仍为 ASK_ABORTED，取消通知 ID 匹配，迟答后 pending 为零。15ms 领域计时返回 pending，子审批撤回拒绝且新增通知 0。shutdown 撤销问题。未验证真实 UI。
- R15–18 空历史替身返回 null，/compact 和 /压缩 均产生两条命令事件及 completed，结果 success 且提示 No compactable history yet。query /compact extra 与 prompt /compact 各增一次正文。R19–24 已知原定义对象时，同步 find 再 execute 可运行，撤销及同 ID 替换均被本地检查拦住。撤销后直接 query 裸命令正文累计从 3 到 4，内部 execute 未命中仍为 4，重新注册同名同 ID 后 query 执行 replacement。替换为人工构造，未证明默认环境有恶意注册。
- R25–27 对 session/cancel、commands/execute、user-question/answer 返回 -32603。S:713–744 默认抛未知方法，sdk-protocol:201–216 统一封装处理器异常。不能单凭错误码推断缺能力。

## 四、验证缺口

按授权未运行完整宿主、用户插件、真实 CLI、账号、模型、跨平台桌面或真实历史。无法确认真实加载覆盖、权限有效范围、图片可读性、首轮路由、工具进度延迟、停止后队列/后台任务存活、崩溃修复或磁盘落盘。审批事件测试没有证明策略一定发起审批。没有执行真实摘要请求或故障注入，不能承诺压缩成功。ACP 仅核本机对照点，未做对等动态实验。

## 五、方案差异

无范围偏离。按对齐答复止于发行模块，较旧片段探针增加双向传输、领域问答、真实命令注册与释放以及压缩处理器。没有改协议或启用第二写入者。

## 六、自主决策

选内存双端验证迟答、撤销及反向请求。用同一合成子任务对照审批和问答，排除仅凭父子通知推断权限。用同 ID 替换检验身份边界。未派子代理。

## 七、保留意见

**继续使用原样 SDK 也有明确否决条件。** 如果硬要求是无损单轮停止、当前步插话、实时逐字展示、切换前可靠证明账号权限或安全执行压缩，现成 wire 无法单独交付。子任务直接问人还受领域层限制。若 ACP 实测补齐根问答及取消、受检命令、排队、历史与权限连续性，并证明单轮取消和模型读回明显优于 SDK，应重新比较整段切换成本。本版 dsh-acp/README.md:64–82,114–118 和 acp:740 显示单 prompt 限制、取消和配置优势，以及命令和 elicitation 缺口。不能仅凭标准或其他产品选型推断本机可用。

## 八、风险与建议

1. **保持现有协议与默认宿主**。仅对已核身份的卡开放普通 prompt，显式协商问答和审批。命令意图未获安全支持时保稿，禁止回落或自动重发。撤销审批后可能没有独立提示，迟答不得显示已授权。停止若走整卡关服，先确认独占、检查活动和目标、确认退出再同 ID 恢复。未确认原路由、权限、队列和后台状态时阻止继续发送。
2. **同一宿主扩展**。官方 --patch 能装配插件，服务包导出 server 类和 handleRequest，但默认 apply 未发布实例，sessions、ownsAgent、getOrCreateSession 为 private（dsh-sdk-jsonrpc-server/lib/types/server.d.ts:29–31,81–82,111–115，S:828–845）。没有发现开关可直接增加受检 RPC。单靠注册命令仍经过 query。若需自管入口，优先验证替换单个 stdio 适配层、复用官方处理器与同一个 Agent，独立维护授权、来源和生命周期。需要新增接收端契约或同进程调用，不能算原 wire 已支持。commands:266–298,327–390 在等待附件前取对象，之后沿用它，撤销未必阻断已开始的调用。实验只覆盖无附件同步检查，可信原对象如何取得、异步撤销和写入权仍待证。
3. **整段改 ACP** 以第七栏为门槛。优先复核只读 CLI 改模型后交接、待答同时排队再停止、撤销后裸压缩。压缩可能额外调用模型。按 commandId 关联 compaction/summary、sourceEventSeq 和完成/保存结果，空历史单列。提交或持久化异常可能已改历史，显示结果未确认并先核对，禁止重试或改道。见 command-compact:20–71,78–99，compaction-basic:469–495,634–666,1002–1028，commands:410–425。
