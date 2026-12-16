# DSH 输入菜单能带到码头多少

## 一页结论

**截图八项里，没有一项有证据表明必须打开终端才能完成。** 真正难的是切回来还能接着做，而且点错、插件失效时不会把操作说明发给模型。现有码头适配器能列出四个固定命令名，但正式发送仍走普通文本。照搬菜单会让人以为已经压缩、切权或开始计划，实际可能只发出了一句话。

- **可用官方路径实现**。完整 SDK 有目标、计划、压缩、显式权限切换和图片输入。另一套官方 ACP 在本机 rc.1 就能切当前会话模型和推理档。两套协议各有覆盖范围，不能让两个进程同时写同一会话。单升 rc.3 没有扩充 SDK 的四条命令。
- **码头能自己做**。弹菜单、挑文件、工作区路径补全、草稿、按可见记录导出 Markdown。要做出桌面的通用文件上传、跨会话快照、完整 ZIP、动态技能与命令，就得有对应的宿主服务和实际 Agent。随包提供可组合的插件与类型，值得验证自有宿主。尚无证据保证外部程序直接控制已安装桌面。
- **两个容易误报成功的地方**。权限底栏只检查命令被接住，模型选择成功后默认值仍可能保存失败。下载日志先检查可下载再交浏览器，界面成功不代表 ZIP 已完整落盘。反馈默认可能把截至该次反馈的会话历史发给遥测服务，不能暗中代发。
- **建议优先验证同一引擎进程内的命令专用入口**。SDK 的 query 有普通消息回退。只校验首词、只看上次目录、等返回后再判断都挡不住误发。若不能在执行端保证只执行命令，先保留草稿，明确标出未接。技能还要解决名称消失后原文照发的问题。
- **确属原终端的部分**主要是操作那个 TUI 进程、切它的内核、原地重启更新和终端按键环境。常见业务动作单独判断。[TUI 索引](tui.md)覆盖上轮 60 行和 4 个补项。

范围为指定截图、上轮两份线索、本地发行包和 5220f291 静态核对。未读用户配置、账号、真实会话或私人技能，未启动应用或服务，未执行发行包、安装或发送。以下验收均为建议，尚无实机、跨版本恢复或服务到达证明。截图只证明入口，不能据此认定截图运行的版本或实际权限。

## 来源记法和码头现状

- D = /tmp/dsh-app/dsh/node_modules/@deepseek-ai/，0.2.2-rc.3。下文未特别注明的包名 X 指 D/dsh-X/src/，U/X 指 D/dsh-client-ui-X/src/client/，S 指 D/dsh-api-session-controller/src/。README 与 cordis.patch.yml 从对应包根起算。版本见各包 package.json:1–5。行号均是原文件行号。
- N = ~/.nvm/versions/node/v24.13.0/lib/node_modules/。E = N/@deepseek-ai/dsh/node_modules/@deepseek-ai/，0.2.2-rc.1，以发布的 lib/index.js 为准。T = N/@deepseek-harness-tui/dsh-tui/，0.19.0。版本取各 package.json。T 的版本不决定运行时加载哪套 profile。
- M = apps/native/runtime/src/conversation/，基线 5220f291。M/dsh/adapter.rs:26–31,1038–1051 静态列表和拒绝在线换模型，742–764 的 query 只检查首词并返回原始值，839–870 的 send 只造一个文本块。660–684 主要映射非空 finalResponse，不能当命令结果。183–210,307–343,826–836 有初始化、请求归属及恢复入口。M/launch.rs:411–435 正式路由固定 deepseek-official/deepseek-chat，另一个构造器 M/dsh/launch.rs:53–69 的环境覆盖不能代表正式入口。
- 表中 **官** 为公开协议有对应动作，**宿** 为宿主能等价完成，**部** 为仅部分等价，**终** 为特指原终端，**待** 为缺执行证据。UI 列均为可实现的入口，不代表码头已经实现。下文的“宿主”可指码头自己管理的 DSH 运行环境，不意味着可调用另一客户端内部服务。

## 先读这三条公共调用链

**A 菜单和键入。** D 的 web-app/cordis.patch.yml:365,401–418,437–450,488 列出这些界面插件。 U/conversation/skeleton/InputBar.tsx:68,346–353 传光标位置打开 +。D/dsh-client-ui-input-trigger/src/core/detect.ts:34–71 检查光标前的 @、引号和 /。U/commands/service.ts:97–130 在受持有的会话打开后取 remote.commands.list(sessionId)，命令变化清缓存，切 Agent 预设重取该会话。commands/index.ts:285–317 按 Agent 有效层列出，builtin.ts:4–50 以定义身份映射中英文，精确名字优先。U/commands/presentation.ts:16–21,75–85 决定两组顺序。service.ts:252–279,322–368 先客户端动作，再有效宿主装饰，再带参数草稿或直接执行。裸指令和带参不同，/model xxx 或目录缺项可能没人接。菜单点选、空格补全和回车均须在提交前重核。

**B 桌面执行。** U/conversation/input/facade.ts:689–748,815–850 分开命令提交和普通发送。U/commands/service.ts:392–434,459–478 用规范名、参数和允许的附件调 remote.commands.execute。commands/index.ts:331–430 实时解析，未命中返回 undefined，已命中按 commandId 写 command/run 和 command/done，校验附件、调用处理器、返回 result.kind/text/sourceEventSeq。客户端本地广播 command/executed，带附件业务失败保留草稿，客户端事务结束不保证业务成功。普通发送则是 U/conversation/service.ts:259–309 → S/client/sessions/session.ts:270–317 → S/index.ts:491 → S/commands.ts:330–412 按 requestId 查重、绑定附件、进入队列或中途引导。消息受理和下一步模型实际使用分开看。

**C 码头可选的 SDK 路径。** E/dsh-sdk-jsonrpc-server/lib/index.js:239–251,261–305,535–571,717–719 与 D 的 sdk-jsonrpc-server/query-input.ts:14–26、query-content.ts:14–73、server.ts:292–330,503–511 一致。session/query 取第一文本块，按当前 Agent 列表和官方定义识别。compact 严格无参，permission 必须有非空参数，plan、goal 可带参。命中只允许一段完整文本和可选编码图，处理器拒绝不会改发。未命中走 prompt，包括缺插件、同名遮盖、裸 permission、compact extra。session/prompt 跳过原生命令，仍可触发技能。E/dsh-sdk-protocol/README.md:43–55,63–67,80 和 D 的 sdk-jsonrpc-server/query-activity.ts:39–43,102–105,154–155 说明消息只有 messageId，命令看 kind=command、execution.result，缓存可能先到的事件，按 sessionId 和 commandId 合并 session.query.completed。无最终文字也要回读业务事件。以下“走 C”均以文末防误发条件为前提。

## 八项与底栏逐项矩阵

|可画的入口|业务去向和证据（承接 A/B/C）|码头最小落点及验收|
|---|---|---|
|+ 文件、/file|宿·打开选择器。U/conversation/apply.ts:306–315 注册本地 action，按 canPickFiles 调 inputHub.pickFiles。选择后进入下表附件链，可能立即把字节交给 Host。|输入框接文件选择并显示上传中、失败、移除。取消不发消息，选完未发送也要检查有没有暂存。|
|+ 目标、/goal|官·A 先挂待填项，B 或 C。command-goal/index.ts:35–44,126–196 空参查看，普通文本创建，edit 替换，pause/resume/clear 控制。重复活动目标、缺编辑文本报错。goal/index.ts:597–612 写 goal/change，goal-round-driver/index.ts:384–451 还要获准进入轮次。U/goal/index.ts:102–150 的目标栏用 get、带 ref 的 edit/pause/resume/clear，另订阅激活变化。|命令提交与目标栏状态分开。只给创建/编辑附材料。验同 ID 的目标、阶段、激活和后续轮次。旧 ref 不能覆盖新目标，未知控制词可能创建目标。SDK 文本不提供同样的旧版本保护。|
|+ 计划、/plan|官·plan-mode/index.ts:233–278,417–465 注册带输入项，空参进入，精确 off 退出，其他文字或附件会 steer；忙时可延到下一获准步骤写 plan/mode。退出带附件拒绝。U/plan/index.ts:116–130 直接发 /plan off。plan-mode/index.ts:280–361 的 exit_plan_mode 发审阅问题，批准后再退出。|切换与“带任务进入”分按钮。开只发裸命令，禁止把 on 拼进去。验忙时待生效、拒绝后仍在计划、批准后下一步和取消。base/cordis.patch.yml:336–344 计划约束靠指令，工具目录不变，不保证只读沙箱。|
|+ 反馈、/feedback|部·U/message-feedback/index.ts:115–142 装饰裸命令开表单，surface.ts:27–39 调 sessionFeedback.record。command-feedback/index.ts:55–80,99–126 表单按会话记录，带参命令另走 B，禁记 command 参数但写 feedback/record，空文本命令失败。后续外发见下文。|只接本地表单可保存未发意见。接真实提交须说明历史范围、目的地并获授权。验打开取消零记录，分别显示已记录、外发未知和错误。禁止用 prompt 模拟。|
|指令压缩、/compact|官·A 无参直接 B 或 C。command-compact/index.ts:59–76,101–110 → compaction-basic/index.ts:270–279,407–465 维护锁、选区、摘要，可能请求模型并花费。忙、取消、无可压历史、实际压缩不同。|操作栏显示结果。用空历史和长历史对照，核对 summarySeq 对应 sourceEventSeq、覆盖项目数及后续上下文。无历史也可 success，不能报已压缩。|
|指令权限、/permission、底栏工作区内修改|官·显式选择走 C，完整目录和状态属宿主。U/permission-presets/index.ts:133–160,177–200 两入口共享选择，catalog.ts:130–145 调 permission-presets/index.ts:291–298 得有效列表，live.command → S/client/sessions/session.ts:413–417 只回 matched。permission-presets/index.ts:255–273,394–416 查名字、设沙箱和审批、写 permission/preset。base/cordis.patch.yml:264–276 默认 read-only/ask、workspace-write/ask、danger-full-access/never。|同一会话两入口用同一有效目录。裸命令只开选择器，status 是 TUI 解释动作。未知预设保留原值。验 preset、实际 sandbox 和 approval 三者与下一次受限操作；重复选中可无新增事件。设置页默认值另看 U/permission-presets/index.ts:154–175、settings-store.ts:103–124 写 defaultPreset，sdk-jsonrpc-server/README.md:48 明确命令仅影响接收会话，不能代替本轮切换。|
|指令模型、/model、底栏模型|官·ACP 可切当次会话。桌面为 U/model-selection/index.ts:129–177 的客户端弹窗与底栏，catalog.ts:56、directory.ts:99 → S/index.ts:312–345 的 modelCatalog/selectModel → S/commands.ts:166–192 校验路由、串行切换，agent/model-selection.ts:78,114 写 model/selection。后台 saveSelection 失败仅警告。|按实际供应商目录展示，子代理禁用条件照验。验同 ID 下一次真实调用、重开后当前值及新建默认值三项。失效分组不能选。ACP 不承诺同步桌面默认值。|
|底栏推理档 High|官·U/model-selection/ModelSelect.tsx:370–392,646 随模型提交 reasoningEffort，复用上一行服务。service.ts:54–58 模型、适配器、设置和凭据变化刷新。|只列当前模型公布档位。切模型后重算，旧档无效则拒绝。验选项返回值和下一步实际档位。TUI /thinking 只改显示。|
|下载日志、/export|部·session-log-export/index.ts:70–104 返回请求已受理，client/index.ts:68–84 监听 command/executed 成功才触发下载，client/controller.ts:80–128 单会话去重、带后代 HEAD 检查、交浏览器。服务和归档见下文。|码头用独立导出动作，不能只执行命令。验取消、失败、解压目录、缺件及完整写盘。仅有可见文本时标明 Markdown 范围。|

## /、@ 和附件，选了以后实际送什么

|可画的入口|实际处理、存储及失败|最小落点和建议验证|
|---|---|---|
|/ 命令、项目扩展|宿·A/B。commands/index.ts:285–317,361–373,476–481 支持全局和 Agent 范围注册、列表和变化通知。api-remotes/remote-events.ts:35 转发 commands/change。桌面可另注册只在客户端存在的动作。随包未发现通用 .dsh/commands 文件夹自动变命令的依据。|给会话绑定目录版本、来源、定义 ID、参数和附件规则。插件自定义命令须有同进程执行能力。验同名覆盖、移除、变更期间旧菜单、断线和无目录，禁止拿文件名猜命令。|
|/ 技能、项目技能|部·U/skill/index.ts:94–140,173–183,224–233,249–258 → S/skill-catalog.ts:37–82 依会话、cwd 和 scope 过滤可手动项。选中插普通 /名 文本，同名命令优先。普通发送 B 后 tool-skill/index.ts:181–208 取实际定义并注入 skill-invocation，缺失或禁用就留下普通文字。E/dsh-tool-skill/lib/index.js:896–925 同样处理。工具主动加载另看 tool-skill/index.ts:138–151。|SDK 能触发，缺稳定手动调用契约。需要同一运行侧在提交时锁定或核验来源、版本和 userInvocable，并在加载失败时阻断模型步骤；做不到就不提供保证执行的快捷动作。验同名项目切换、禁止模型主动但允许手动、移除技能后模型请求为零。|
|@ 文件、目录、带空格路径|宿·U/reference/index.ts:89–157 并行查文件与对话，引号模式只查文件，目录可下钻或插入。S/file-references.ts:25–40 → file-reference-local/index.ts:67–75,121–126 按实际 cwd 搜，search.ts:217–281 限下钻路径、防越根和目录软链。file-reference/index.ts:17 只教模型如何理解路径，需要时 tool-fs/read-target.ts:19–34 按会话解析、判存在及普通文件，read.ts:141–163 才读文本。|码头按会话 cwd 补全并保留原生引号、目录尾斜杠。SDK 组合有 file-reference-local。选中不上传、不授予读取；手写绝对路径也可被理解，候选限制不证明工具层拒绝越界。验空目录、中文空格、链接置换、跨盘、无读工具、拒读和真实工具结果。|
|@ 对话、直属子会话|部·U/reference/index.ts:91–158,265–289 → session-reference/index.ts:193–215 从 sessionQuery 列表排自身，同目录优先，非同目录仍可能出现。uri.ts:16–40,49–50,71–83 用 dsh-session: 编码 ID，标签可变。普通消息受理后 index.ts:128–171,310–345,390–437 在 agent/pre-step 解析、去重、拒自身及过量、readSurface、按模型预算截取或处理遗漏并插入背景。projection.ts:37–62,83–85 取用户、压缩检查点与助手文字，排除工具结果、系统、开发者和推理。|D 的 web-app/cordis.patch.yml:90–94 有解析器，sdk-app/cordis.patch.yml:55–87 只见文件相关项。须有授权的 sessionQuery、对应解析器及上下文预算，不能单发 URI。只复制授权片段要明示范围。验跨项目授权、重名改名、已删、自引、超限及受理后读取失败，检查实际注入来源，不重排消息。|
|粘贴、拖入、选择图片|官·U/attachment/drop-events.ts:71–91、U/conversation/input/file-intake.ts:2–23、apply.ts:505–550、service.ts:259–278,321–355,398–427 可暂存，部分场景走内联。client-file-upload/index.ts:154–185 校验类型、单图和消息限额。C 普通图经 sdk-jsonrpc-server/server.ts:54–70,262–281 转成持久引用；query-content.ts:29–44,65–73 支持 PNG/JPEG/WebP/GIF 编码图。|M 的文本块升级为有序图文。验仅图、多图、超限、坏数据、模型不收图、切换时未传完。命令只给允许的目标/计划带图，拒绝后可能已有持久对象，勿承诺撤回即擦除。|
|通用文件、重试、移除|部·U/conversation/service.ts:330–375,398–427,494–515 → client-file-upload/client/runtime.ts:204–224 → client-file-upload/index.ts:71–81,113–139,194–218,268–303。选中即可能暂存，随机 receiptId 绑定实际 Session 对象，prompt 还绑定 requestId。S/commands.ts:342–374,582 起或 commands/index.ts:392–406,495–505 解凭证。attachment-local/index.ts:180,217–249 在引擎 DSH_HOME/attachments/v1 保存，llm/types.ts:100–109,139–157 说明通用文件以名字、大小、只读路径供模型使用。|SDK 类型有持久 FileBlock，但 sdk-jsonrpc-server/README.md:44–54 明确无通用上传或客户端自造引用保证。sdk-app 即使挂了 file-upload 也没给 stdio 添加上传方法。需真实存储、上传和 Session 绑定，降级为路径只适用于双方可见文件。验同名不同内容、跨会话凭证拒绝、断线重绑、移除与重试无重复入队。|

**权限边界。** 工作区内修改是写策略，不能推出只能看该目录。对话 URI 是可逆标识，不能当通行证。上述解析器实际使用宿主查询能力，未在该路径证明逐个来源的用户确认或跨账号授权。码头须按来源、目标、账号、项目和可见范围重新查权，手写或粘贴 URI 也一样。不能只在候选列表过滤。上传到运行宿主、向供应商发送模型输入、写本机存储分别告知，远程宿主不等于本机。

**动态刷新。** skill-filesystem/index.ts:81–83,169,254–260,339–346,498 和 README.md:50–54 有项目 .dsh/skills、.agents/skills、扩展及用户根和可配置监视；skill/index.ts:463–475,649–656 发 skills/change。T/lib/types/dsh-adapter/channel/skill-catalog.js:26,73,127,148,199 订阅并重查。桌面 U/skill/index.ts:249–258 明确的失效是预设、插件管理和连接重置，不能据此保证文件保存后菜单立即更新。权限目录变化关闭旧弹窗（U/permission-presets/index.ts:142–151）。建议按会话、Agent、cwd、组合代次隔离缓存，迟到响应丢弃。缺组件、取数失败、无结果和没有使用权限分开显示。

**插件和 MCP。** base/cordis.patch.yml:16–29,312–361,507–508 提供管理、技能、命令、MCP 资源等。web-app/cordis.patch.yml:153–154 另有管理器；mcp-manager/index.ts:2–15,70–73 管配置和动态注册，mcp-client/index.ts:251–261 启动发现工具可失败。资源目录、模型可用工具、用户斜杠动作是三件事。只有明示注册的命令进命令表。TUI 的 /plugin、/mcp 和快捷键不自动进入 SDK。sdk-app/README.md:38 明确模型经 plugin_manager 连列目录都要完全访问或本次批准。验一次连接失败、停用、变更、重连后的真实工具目录和授权，不用发模型消息探测。sdk-app/cordis.patch.yml:21–27 默认关 HMR，插件变更可能需空闲重启，不能把管理操作成功当已加载。

## 导出与反馈的敏感范围

1. **日志 ZIP**。web-app/cordis.patch.yml:68 挂服务。session-log-export/index.ts:181–222、archive.ts:101,187–219,346–428,659–686 和 session-format/filename.ts:5–16 表明根是按版本命名的 JSONL，递归可含 subagents 下的后代日志、media 图片和引用文件，缺失附件可列 attachments-missing.txt，缺子日志或流中断可能整体失败。按完整会话日志对待，可能含路径、工具输入输出、上下文和反馈，不承诺脱敏。验证要实际解压比对合成标记，不能仅检查 HEAD。client/index.ts:68–84 与服务 index.ts:89–104 还区分复制 Markdown。session-log-export/markdown.ts:1–8 说明桌面复制按已提交日志转换，保留压缩前消息，排除推理、系统、开发者和运行记录。T/guide/dsh-tui-guide/user-guide.md:331 和 T/lib/types/screens/Chat.js:3642–3648 的 /export 是项目目录 Markdown。
2. **反馈可能外发且范围超过表单**。D 与 E 的 dsh-base/cordis.patch.yml:205–230 默认 FEEDBACK_ONLY，含匿名用户标识和官方 OTLP 目的地，可被部署修改或禁用。D 的 session-telemetry-otel/index.ts:39–48,165–205,223–244 监听有效反馈并抓取截至事件的历史，README.md:14,36,66 包括上下文、可能继承的历史，后续记录等待新授权。脱敏取决于组合。recorded 只证明记录，超时、禁用或传输失败均不能说已送达。未核实实际部署、具体脱敏规则、二进制附件外发或到达情况。
3. **另有常规请求日志通道**。base/cordis.patch.yml:43–44、session-log-deepseek/index.ts:187–244 和 README.md:31–48 描述官方模型请求可附增量 dsh_session_log，默认开启，可关或按条件排除。关闭反馈遥测不能推断其他日志也关闭。后续只用隔离假收集器与合成会话分别验证打开、取消、提交、禁用、超时、范围和重复，不能用真实用户会话试发。

## 三种接法与代价

|路线|可以保住什么|代价与不能承诺的部分|
|---|---|---|
|1 保留现有 SDK，先扩码头输入|成本较低。文字、图、路径、草稿，已知 ID 恢复，标准审批与问题。四命令有 C，若无可靠身份保证先不开放自动执行。|模型及推理在 initialize 定，切换需空闲重启并恢复。缺通用目录、命令专用请求和上传。升级 rc.3 单独无解。|
|2 以官方 ACP 管理整段会话|成本中等。E/dsh-acp/README.md:64–74、lib/index.js:353–358,1261–1298，D 的 acp/index.ts:189,273–287,333–364,386–389、model-control.ts:31–33,63–87 证明 session/set_config_option 按公布值切 model 或 reasoning_effort，应用于下一步，返回配置。另有 list/resume/close、图片、资源链接、MCP 和单次授权。|面向自动化。恢复需匹配 workspace，未承诺回放历史，资源链接不等于上传。未发现同等 commands.execute、目标/计划审批全链、桌面 ZIP 和会话引用契约。不可只为切档并行启动第二写者。|
|3 自管一个完整 DSH 组合，接公开插件 API|初期与维护成本最高，覆盖潜力最大。保留同一 Agent 上的 commands.list/find/execute、skills、权限、目标、模型与持久化，按需组合文件上传、会话查询、引用、导出。码头自己拥有界面和命令专用请求。|需配套 Node 运行时、同版 Cordis/加载器、受信插件、会话所有权、审批和事件桥、存储及升级测试。公开插件 API 能在进程内使用，码头与插件之间的新通信由码头维护，未证官方 SDK 可任意扩方法。整套组合可启动性待验。|

**为何第三条有依据。** D/dsh/README.md:5–24,37–48 公开自定义 profile、bundle、补丁与版本检查，desktop 名称由 Electron 保留。D/dsh-commands/package.json:16–36 有类型和 remote 导出；commands/index.ts:285–361 是可复用的域入口。api-gateway/README.md:12,27–31、api-remotes/README.md:32–49 说明配套 Client/Host 的服务解析和转发白名单。可参考匹配版本的官方组合，不复用已安装桌面连接或猜私有接口。sdk-jsonrpc-server/index.ts:2–6、server.ts:503–511 显示标准输出由 SDK 占用，不能直接混写另一协议。sdk-minimal/README.md:12,43,53 需单列能力，不用其缺项推断完整组合。E 与 D 的 dsh-sdk-app/cordis.patch.yml、dsh-base/cordis.patch.yml 还存在 Office 及团队等组合差异。版本升级须对比依赖、插件兼容区间、日志格式和回退可读性，拒绝混装试错。

**建议顺序**。先按路线 1 保住普通输入和草稿，用独立合成环境优先验证路线 3 的同进程命令与身份保护，同时以路线 2 验模型切换。如果核心要求是任意切换仍可操作全部桌面业务，第三条最值得验证。是否承担当期依赖成本由产品决定。菜单、校验和切换本身无需额外 LLM，压缩、目标自动轮次、带消息计划和正常技能调用可能产生请求与费用。

## 零误发与来回切换的验收条件

1. **提交前保留意图**。选过的命令、技能、引用和上传项即使目录消失也不能退化成正文。手输在行首按完整语法区分，邮箱、绝对路径和代码可编辑。歧义保留草稿，允许明确选择按正文发送。/permission 裸写开面板，/compact extra 拒绝，/plan on 用明确的开启动作，未知 goal 操作不猜。注意 D 的 tool-skill/index.ts:423–451 和 E/dsh-tool-skill/lib/index.js:1108–1126 会扫描用户每个文本块内任意位置的空白分隔 /名 并去重，/usr/bin 和 5/8 不匹配，单段 /tmp 却可能撞技能名。选择正文仍须提示命中的技能或引用，无法保证按字面发送时保留草稿。历史草稿恢复只还原待填状态，U/conversation/draft.ts:39–56,77–84 与 input/facade.ts:236–285 有校验和重新解析。
2. **执行端兜底**。同一会话和 Agent 校验版本、定义身份、允许参数和附件，在同一受控组合内防止检查后替换，再只调 commands.execute。undefined、错误或无服务均终止。C 没有“只命令”标志；独立预查仍有竞态，无法证明执行时稳定就不能承诺零误发。返回 kind=prompt 已经太晚。技能要在实际加载与模型请求前加拒绝条件，不能靠缓存加一次查询。验过期、恶意同名、失联、非法参数时普通 prompt、入队和模型请求均为零。合法 plan 带消息等有意生成的输入另计。
3. **避免重复执行**。按操作锁住并保留会话、请求和命令关联，先到通知也要收。D 的 sdk-jsonrpc-server/query-activity.ts:39–43,102–105,154–155 和 M/dsh/adapter.rs:758–763 的超时意味着结果可能未知。核对 run/done、业务投影、队列及历史，再决定是否允许人工重试。桌面 prompt 的 requestId 查重不自动适用于 SDK query。不得超时重发、切路由补发或清空未确认草稿。
4. **换所有者**。先停止新输入，检查活跃目标、排队、子任务、审批和问题。E/dsh-sdk-protocol/README.md:45–48,61 的 wait 只帮助判断空闲。T/lib/types/dsh-adapter/channel/session-resume.js:74–118 恢复持久预设，原记录的供应商与模型优先于静态默认值，遇 SessionAlreadyOwnedError 明确拒绝。T 指南:319–325 的停放仍可能后台运行，/restart 也可能中断；不能当已交接。保存未发送文字、光标、引用来源、目标动作及待传文件状态，确认原写者释放、落盘后再恢复。M/dsh/adapter.rs:183–210,826–836，E/dsh-sdk-jsonrpc-server/lib/index.js:583,755–780 和 D 的 server.ts:336–355,568–591 表明恢复保留 ID 与目录但初始化路由会覆盖原模型。恢复前核对存储根、兼容格式、profile、Agent 和账号路由，恢复后读回 cwd、历史边界、实际模型与推理、权限双项、目标、计划和工具。DSH 角色预设与权限预设不同。错配时停在原会话并解释，不能静默新建。
5. **草稿和权限继续有效才可发**。未证明 TUI 与桌面共享草稿，未发附件不能只存临时凭证或跨 Session 复用。重开时验证文件是否变化、重新授权并按需重传。计划审阅要验 D 的 sdk-jsonrpc-server/user-questions.ts:20–37 与 M/dsh/adapter.rs:307–399 后续选项映射，不能把普通工具许可当批准执行计划。双向恢复、模型实际下一步、跨版本迁移、插件重载、权限撤销、ZIP 完整性和外发边界均留待隔离实机验收。

**证据边界**。源码能说明调用和可能后果，不能证明某个用户已经装好这些插件或实际走了某条路径。没有读取现场配置，也没有对外查询或操作。上轮 /tmp/matou-composer-research-29/report.md:70–75,123–125 仅作定位线索，native-catalogs.md:132 起用于附表对齐。到此停止，不实施。
