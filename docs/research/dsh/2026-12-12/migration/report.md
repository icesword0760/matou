# mt-dsh-migration-38｜同一张卡换到底值不值

## 一、完成情况

**本机这版不建议为压缩整段换 ACP。** ACP 能在会话中换模型、调推理档、单独取消，但没有命令专用入口，运行中第二条 prompt 会被拒绝，还会丢掉根任务的结构化问答。保留 SDK 的普通消息和现有保护，优先验证同一写入进程内的受检命令。若将来 ACP 同时补齐问答、命令和插话，再按下列门槛复评。

已完成启动链、默认装配、存储和锁、两套公开接口、码头落点、两份竞品固定提交的静态核查。只证明代码路径。真正往返、真实账号一致性及压缩效果未验证。原需求依据为集成区 docs/superpowers/specs/2026-12-12-conversation-composer-design.md:107–200、docs/acceptance/conversation-composer-probes.md:31–58、docs/design/conversation-composer-technical.md:94–111。旧库 docs/review-ui-session-feasibility.md:25,32 对问答的判断仍成立，但「支持 /compact」需区分能识别和能保证不发正文。

## 二、实际成果

本目录 report.md、只读复查脚本 check.sh。无产品修改。以下用这些路径缩写，行号指本次工作树或安装文件。

- M = apps/native/runtime/src，仓库 HEAD 5220f2919311f887dedcb7e15fc2e818a6eceb3d，读的是工作树，不能用 HEAD 代替未提交文件。C = M/conversation，R = C/dsh/adapter.rs。
- D = ~/.nvm/versions/node/v24.13.0/lib/node_modules/@deepseek-ai/dsh，P = D/node_modules/@deepseek-ai。下文包名简写如 permission-presets 指 P/dsh-permission-presets/lib/index.js，S = sdk-jsonrpc-server，A = acp。Y(包名) 指 P/dsh-包名/cordis.patch.yml。U = 同一 Node 的 lib/node_modules/@deepseek-harness-tui/dsh-tui。
- O = "$ORCA_SRC" @ 962090a9800a428d5bfe957610817c1fed68be9d，T = "$T3_SRC" @ 4100463aa73b14843a54640315a455d9e9bdc585。下文 O 相对 src/main，T 相对 packages，例外写全。

## 三、验证结果

### 可重复检查

在任务目录运行。前两行只定位包装脚本，第三行只读发布文件和 Git 提交号。检查脚本不加载安装包代码。

```sh
type -a dsh dst
cat ~/.local/bin/dsh ~/.local/bin/dst
/bin/sh check.sh
git -C "$ORCA_SRC" show 962090a9800a428d5bfe957610817c1fed68be9d:src/main/dsh/dsh-acp-launch-spec.ts | nl -ba | sed -n '109,150p'
git -C "$T3_SRC" show 4100463aa73b14843a54640315a455d9e9bdc585:packages/provider-acp/src/server/adapter.ts | nl -ba | sed -n '11878,11901p'
```

简短结果：当前 shell 命中 ~/.local/bin/dsh、~/.local/bin/dst。D、S、A、JSONL 包均 0.2.2-rc.1，U 0.19.0（各 package.json:2–4）。问答工具注册行 SDK 1、ACP 0。A:1298 实际 session 入口只有 new/list/resume/close/setConfigOption/prompt 和通知 cancel。脚本输出在派活目录 logs/static-check.log。检查使用本机发行文件，不推断最新版本。重复核对竞品可把下文相对路径加回前缀，用同样的 git show 查看。

### 同一个 ID 为什么还可能接不上

1. 两个 shim 的第 4–9 行优先用 DSH_NODE_DIR 或 v24.13.0，回退 PATH。dsh 进 D/lib/bin.js:13–22，dst 进 TUI 包的 bin/dsh-tui.js。码头 M/dsh_launch.rs:16–38,183–191,219–241 识别 dsh，支持 MATOU_DSH_COMMAND、登录 PATH，终端传 dsh-tui、可选补丁和 --resume。C/terminal_relaunch.rs:248–257 传原 ID。聊天 C/launch.rs:190–228,411–437,529 先核绑定，复用可执行文件和环境，改传 --profile sdk，固定 deepseek-official / deepseek-chat。不要套用 C/dsh/launch.rs:53–72 独立 Default 的环境覆盖。GUI 实际 PATH、已安装用户 profile 未读。
2. official-bundles:4–9 显示 sdk/acp 默认同用 base，分别叠 Y(sdk-app):11–23,67–74 和 Y(acp-app):11–23。D/lib/profile-boot-e2mS45fC.js:225–234 还允许 profile、home 和 --patch 逐层覆盖。home-paths:101–110 和 Y(base):138–147 默认指向 DSH_HOME（默认 ~/.dsh）下 sessions，图片另存。U/cordis.patch.yml:188–194 与 M/dsh_catalog.rs:98–108 优先看 DSH_TUI_SESSION_ROOT。**反例**：指定 TUI 根 B，默认根仍为 A，C/launch.rs:416–431 即使传 B，基础 SDK/ACP 也没有消费这个变量。历史能看到 B，恢复却找 A，可能报不存在，若 A 有同号副本更危险。换 ACP 不会修好。此为配置推演，未断言用户正在用 B。
3. session-persistence-jsonl:919–932,2525,2975–2986,3534–3586 按根、项目桶、ID 定位，编码不匹配可拒绝。619–648,665–722 显示已有记录写打开时拿锁，新记录首次落盘时拿锁，POSIX 用 session.lock 的 flock，Windows 用本地命名信号量。不同根的同号记录不能互斥。U/lib/types/dsh-adapter/plugin.js:3011–3049,3054–3098 还先占 TUI 挂载名额，忙或读不到也拒绝，恢复原预设和已记录路由，显式恢复失败不顶替新会话。没证据 SDK/ACP 参与这份 TUI 登记。三方共享底层锁以加载同后端、同物理目录为条件。不能拿锁代替交接，也不能删锁文件。
4. R:180–214 将期望 ID 发给 S:577–593,766–789，返回空结果后本地沿用 ID。SDK 在恢复 setup 主动 select 初始化路由，仅同供应商同模型且没指定档位时继承原档。恢复本身可能已经写了变更。A:659–673,1184–1224 先验占用、记录、非子任务、同目录，再恢复并复核目录，返回配置。按其恢复设计优先保留记录，无选择或请求才回退 Y(acp-app):18–20 的 deepseek-v4-flash。A:380–389,421–455 路由解析失败仍可能展示旧名。两者都不能靠 ID 或模型名证明原账号可用。permission-presets:368–395 还会补缺失策略字段，旧标签不足以证明当前写权限。
5. M/dsh_resume.rs:144–174、M/dsh_events.rs:100–144,199 起检查终端身份与待处理事件。C/history/replay.rs:115–132,333–362 和 M/dsh_catalog.rs:824,1152 单独捕获本地 v4 普通或 zstd 记录，缺失显式标记。A:1124–1141,1221,1298 无 load，list 和 resume 均不能还原聊天气泡。SDK 也无历史拉取 RPC。换底层必须保留本地历史、缺口和实时去重。

### 能力矩阵

原生指该发行版外部接口已有路径，需扩展指还要宿主或发行方补能力，缺失限本次公开接口，未知指证据不能闭环。均为静态判断。

|用户动作|SDK|ACP|码头当前边界|
|---|---|---|---|
|审批、撤销|原生，开启后一次允许、拒绝、取消，绑定请求信号 S:381–395|原生，仅所管 agent 且有 callId，两个一次选项或取消 A:1093–1117，撤销竞态未知|R:319–345,897–937 检身份，不证明断线时旧批准仍有效|
|答题、取消、子任务|根任务原生，S:165–225,395,438–459 有问答、取消通知和子任务起止。user-questions:542 拒绝被委派者直接问人。S:623–633 审批可沿所有权找父级|问答缺失，Y(base):79–80 有共享服务但无 SDK 的工具和转发。A:913–918,965–973 有等待清理，非子任务问答或完整事件|R:327–339 会拒绝不同 sessionId，子审批若携子 ID 也会被挡。R:378–477,686–722,938–1049 已处理根任务问答、撤销与子起止|
|/ 菜单、技能、受检压缩|部分原生命令，动态全目录和受检执行需扩展。S:239–250,525–575,716–740 仅认部分定义，未认领走 prompt|缺失。A:738–785 将内容交 followup，无命令分派。共享 Y(base):355–361 的压缩插件不等于公开入口|R:751–765,1054–1062 静态列表和旧 query，R:883–896 明确拒绝受检压缩。C/dsh/checked_tests.rs:19–114 覆盖拒绝及重连，仅阅读|
|计划、目标|原生 query 识别 plan/goal，完整审批和状态读回未知。S:247–250，Y(base):333–350,442–445|公开控制缺失，A:1298，P/dsh-acp/README.md:82,177|不能把计划正文当开关或把停止当清目标|
|模型、推理、权限修改读回|初始化可设，热切缺失。带参数 permission 可认领，完整有效权限读回需扩展 S:248,716–740,766–780|原生 model 与条件 reasoning_effort，set 后返回配置，下一模型步骤可生效。无权限配置项 A:344–364,449–455,1261–1266，README.md:82|R:1064–1074 两种 setter 均拒绝。一次审批不能代替策略|
|插话、排队|原生 followup 返回 messageId，非即时 steer，S:500–518。内部 api-session-controller:857–858 才区分两者|并发第二条缺失，A:740 拒绝，782 首条也用 followup|R:841–876 只接 NewTurn，现有插话未达标。本地候发不能冒充已送达|
|中断与恢复|进程级，S:678–695,716–740。无单会话取消|原生 cancel、close，A:809–814,905–918,1284–1298。通知发出不等于已停|R:801–806,828–839,1050–1052，C/dsh/launch.rs:213–219 有关进程与等待路径。停止后尾部完整性未知|
|同 ID、回放|原生 resume，历史需扩展|原生 resume/list，回放缺失|见上文第 4–5 点。账号、预设和权限等价未知|
|图片、文件、@ 引用、+|图片原生 S:261–287,318–333，Y(sdk-app):73–74 有本地引用插件，通用上传未知|图片需模型支持，resource_link 转文字，embeddedContext 为 false，A:41–68,91–109,148,1127–1132|R:847–855 拒绝附件。需补选择、范围确认与材料映射，链接不保证读取|
|流式和工具进度|原生事件、状态和工具记录 S:415–438，逐 token 未证|原生思考、正文块和工具开始/结果 A:523–575,815–855，从已提交事件投影，逐 token 未证|R:489–589 映射消息和工具，未证实时百分比|

**压缩反例。** 输入裸 /compact 若命令消失，或输入 /compact extra、裸 /permission，query 可能入普通队列。认领后执行报错则另当别论。即使命中，command-compact:49–65 的空历史也返回 success，无摘要序号。必须区分拒绝、无需压缩、实际生成摘要和写后未知。先前探针 §2 是替身证据，本轮没有重跑。commands:327–360 内部 execute 按名称查当前对象，未命中可返回空且不走 prompt，但不是公开 RPC，同名遮盖仍可能选错。

### 竞品实际承担了哪些成本

**Orca 有专门接入和历史补偿。** O 的 src/shared/agent-launch/catalog/acp-chat-command-display.ts:10 明定 dsh --profile acp。acp/launch/acp-launch-registry.ts:51,212 接入 dsh/dsh-acp-launch-spec.ts:109–150，忽略终端命令设置，按 DSH_HOME 绑定账号，另加指令，偏好 resume。acp/protocol/acp-session-setup.ts:173–185 实发 session/resume。acp/acp-dialects/dsh-dialect.ts:16–75,104–122 处理模型二元组、推理默认值、文件链接、占用和目录错误。dsh/dsh-transcript-import.ts:39–68 另找账号目录下日志，native-chat/agent-session-journal/history-import/journal-dsh-import.ts:21–75 解码、验版本、拒子任务、核 ID/cwd。读回历史是宿主投入，不代表 ACP 支持回放。acp/discovery/acp-session-discovery.ts:108–124 等命令公告，acp/session/start/acp-structured-handshake.ts:291 接方言命令。DSH 方言未给专用压缩或问答桥。在所查路径无证据证明另补，也无依据断言界面一定禁用。错误匹配 unknown session 与本机 A:1192 的 session is not resumable 还不同，不能照搬。

**T3 是通用 ACP 驱动，可追到请求，但没有证明本机 DSH 全部可用。** T 的 apps/web/src/components/settings/AddProviderInstanceDialog.environment.browser.test.tsx:219–233 只断言创建本地实例。provider-acp-registry/src/server/probe.ts:492–520,541–549 专门识别 dsh acp，探测时把会话根改临时目录并关投影缓存，不能据此推断正式聊天隔离或同步历史。该目录 adapter.ts:165–170,268–288,350–357,416–432 接通用运行时、公告和表单，特制表单提取给其他驱动，未见 DSH 补问答。provider-acp/src/server/adapter.ts:10107–10145 在仅有 resume 时选择 resume，AcpSessionRuntime.ts:2793–2803 发 ID、cwd、MCP 并接收结果。非活跃快照见 adapter.ts:13477–13503 依赖 load 或报不支持，未找到 Orca 式 DSH 日志补读。注册驱动 adapter.ts:276 开启公告门槛，通用 adapter.ts:1160–1166,11878–11901 对无附件裸 /compact 等待公告，没公布就返回不支持。不能外推为带尾文也拦，更不能证明执行对象安全。结论仅覆盖固定提交下查到的路径，两家均未运行。

## 四、验证缺口

按开工确认只静态核查。未读用户配置、会话、密钥、真实账号或运行进程，未启动 GUI、CLI、竞品或模型。故无法确定 GUI 实际命令与覆盖层、TUI 挂载包实际版本、账号是否可用、模型是否可调用、子审批真实归属、撤销竞态、排队顺序、跨平台锁释放、断电后最后一轮、图片读取、流式延迟和压缩质量。无构建、自动化业务测试或实机通过结论。未实测范围直接阻止把任一路线标为可上线。

## 五、方案差异

无研究范围偏离。三条路线按同一张卡的实际能力比较，成本为涉及模块和验证面估计，未报无依据工期。

|路线|改动和收益|损失、放行与回滚|
|---|---|---|
|保留 SDK，先收紧交接，成本较低|C/launch.rs、terminal_relaunch.rs、M/dsh_launch.rs 统一检查目录和路由，R 与 history/replay.rs 核身份、缺口、审批。保留现有根问答和普通消息|仍无受检压缩、即时插话、单会话取消和热切。无法证明保留原值时切换前停在原端。回滚保留拒发保护|
|整段 ACP，成本高|替换 C/dsh 的 launch、protocol、adapter、mod、测试和 C/launch.rs 分派。可参考 C/antigravity/protocol.rs:58–69、interactions.rs:74–136,231 起、adapter.rs:288–323,733–745 的恢复、审批和取消状态。重做配置、错误、历史拼接及子任务映射|获模型/档位和取消。丢根问答、query 的计划目标入口及并发 followup 可能性，仍无安全压缩。通用客户端有表单不使 DSH 发题。补齐前不整体切。回退先关 ACP，确认已写模型和格式可由 SDK 原样恢复|
|同一内核官方组件扩展，验证成本中高，长期维护可能最高|先争取官方增加绑定命令的 RPC；否则只在隔离样本验证单进程组合，复用 base 的 commands、command-compact、权限、问答与存储。在 C/dsh/protocol.rs、adapter.rs、launch.rs 增加版本协商和结果映射，核对插件生命周期。api-session-controller:857–858,960–964 展示内部 steer、cancel 保留 inbox，可作参考|内部方法没有现成外部契约。需维护版本、信任来源和撤销，不能另开 SDK/ACP 写进程。无法证明对象绑定或数据兼容就撤下动作，保留原 SDK 路径。未批准新宿主|

## 六、自主决策

按发起方确认只做静态核查，用安装文件与固定提交验证，未执行竞品。将默认装配、实际用户覆盖、协议、内核、码头调用、竞品补偿分开记录。将受检压缩和同卡恢复分开判定，避免用任一单点成功抵消另一项失败。无子代理。

## 七、保留意见

最强换底层理由是 SDK 固定路由可能在恢复时改写用户选择，ACP 对持久选择、目录和分会话取消更合适。如果产品只需自动化会话，ACP 值得优先试。当前目标明确包含问答、插话和安全操作，不能默许删功能。反过来，保留 SDK 也不能宣称原体验合格，尤其是子审批、恢复改模型和 TUI 自定义根。若上游增加可验证的命令和交互接口，应以新包重新检查，避免为本版限制长期维护私有宿主。

## 八、风险与建议

**迁移硬门槛**：释放前从当前写入方核实原生 ID、规范项目路径、有效物理根、账号路由、预设、模型档位、实际沙箱与审批策略。确认活动轮、候发、题目、目标与后台任务均可交接，保存草稿。确认旧方退出再恢复，恢复后再核对，未通过不发、不换号、不放权。若恢复可能已改写记录，禁止直接用固定默认值回滚。保留原绑定、只读历史和草稿，明确显示未知，核清最后写入再决定。未经授权或请求撤销后迟到的批准作废，超时后不自动重发。

建议下一阶段按顺序只做三个隔离实验，均未执行，须先保证禁外联、无真实插件、假模型、合成目录和合成 ID。

1. **先验命令**。同一写入宿主分别给空历史、有可压缩历史、未授权、撤销、同名替换、附件等待中替换、写完断线。检查普通队列始终为零、只命中原对象一次或拒绝，摘要事件序号与命令关联，断线能查明或标未知。过不了即不开放，避免先大改客户端。
2. **再验交接和回滚**。用合成卡 X、非默认模型 high、只读且需审批，分别走 TUI→候选→TUI 和候选→旧 SDK。改根、错 cwd、同号异库、路由失效、字段缺失、锁被占用用假锁或预置拒绝模拟，不启第二写方。比较前后日志、模型选择事件、权限、历史行和图片引用。任何非预期写入、丢尾、重复或新号都拦截。
3. **最后验交互**。假工具发主/子审批、选择加自填、撤题后迟答，运行中送第二条、排队后取消、终止再恢复。记录请求身份、何时入队、何时被取走、是否本轮生效、取消后残留和工具事件顺序。无原生插话只可标候发，不能用中断重启冒充。任一硬要求退化就不全换。
