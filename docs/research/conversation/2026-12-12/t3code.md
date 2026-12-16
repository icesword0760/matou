# T3 Code 从命令行到桌面会话，还能完成哪些工作？

2026-12-12 · 本地只读 · 桌面使用的 Web 会话界面及其服务端 · T3 4100463a，码头 5220f291。下文的“发出”指代码走到外部接口，测试只读用例与断言。没有启动软件、运行测试、读取真实会话或向模型发消息。

## 一页结论

**T3 没有只过滤不可用项，也没有把输入转交原 CLI 键盘处理。** 它自己做了一部分操作，按提供方发现一部分，把少数输入改成专用请求，再把大量剩余输入当消息送给代理。用户感受到的差别取决于按 Enter 时光标在哪、菜单是否还在、目标会话、附件和正在做的事。

- 同样输入 `/model`，菜单选中该项按 Enter 会删掉该词并打开模型选择器。关掉菜单再发送，没找到按同名字符串打开选择器的第二道判断。Codex 普通发送可收到文本 `/model`。选 `/goal` 则只补字，第二次发送才可能改目标。
- Codex 的 `/review` 和 `/review 看一下当前修改` 都能通过发送链。查到协议定义了 review/start，没查到这条产品链调用它。无参数也没见弹审查范围选择器。若刚好安装 review 技能，点中技能会写 `$review`，已经换了一种工作。模型回复了审查意见也不能证明启动了原生审查。
- 菜单能显示、按下有动作、服务端受理、提供方完成、用户要的效果生效，是五件事。Codex `/feedback` 甚至能在没有活跃服务进程时显示，提交后先清草稿再报错。加一张图却会绕过上传反馈的专用分支，可能成普通图文消息。不能把此类副作用做成模糊匹配后一键执行。
- Claude 用户级同名技能优先于项目级。菜单选择只留下名字，发送又查一次磁盘。删掉用户副本后可能换成项目副本，全部撤掉后可能原文发送。Codex 虽然列出技能路径，实际消息通常只有 `$名字`。Antigravity 的命令公告与磁盘技能是两套来源。DSH 在本版有本地 ACP 接入示例，未找到专用驱动。
- **T3 允许同一聊天页换原生 ID。** 它能导入部分 CLI 历史并尝试恢复原会话，也可以在明确丢失时换新会话传入上下文。集成终端另起 shell。没有找到终端和 Chat 互斥交出同一写入权的完整路径。码头已有这条路径，最值得保留。
- 建议先复用码头原卡的输入、权限、会话和切换机制。手打与点击共用一次提交判断，明确标出“执行操作、插入文字、打开设置、切回原终端”。不确定的指令保留草稿，让用户显式选按文字发。先做路径引用、已有目录和几条能读回结果的操作，真正上传文件、跨线程读取和另一套 Agent 接入分开估价。下文为备选范围，未替产品定稿。

## 证据索引与公共通路

行号按上述固定版本。为便于定位，以下前缀可直接展开。T3 根目录为 `$T3_SRC`。

|前缀|目录或文件|
|---|---|
|W、C|apps/web/src/components、其下 chat 目录|
|B、P、O、A|apps/server/src、其下 provider、orchestration-v2、orchestration-v2/Adapters|
|U、S、K|packages/client-runtime/src、packages/shared/src、packages/contracts/src|
|ACP、REG|packages/provider-acp/src/server、packages/provider-acp-registry/src/server|
|输入、发送、视图|C/ChatComposer.tsx、C/useComposerSend.ts、W/ChatView.tsx|
|X、L|A/CodexAdapterV2.ts、A/ClaudeAdapterV2.ts|

### 从启动到一次普通发送

1. 桌面启动后台子进程（apps/desktop/src/backend/DesktopBackendManager.ts:530–542）。服务器按实例关联驱动快照并核对身份（P/ProviderRegistry.ts:482–498，B/ws.ts:2457,2660,3347–3396）。未配置默认实例中 Codex、Claude 开启，Antigravity 默认关（K/settings.ts:927–934,1992–2005）。开启不保证安装、登录或模型可用。未把可选驱动统称实验功能。
2. 选 Agent 实际连着实例、模型和选项。已启动线程检查能否交接，不可换则提示，可换则更新草稿、记住选择并对已有线程发起应用（C/useComposerSelection.ts:136–245）。输入:1247–1265 按 gitCwd 选目录，发送:1659–1678 携 environment、threadId、messageId、模型实例、权限和交互模式。选择器显示、保存选择、提供方实际采用要分开看。
3. S/composerTrigger.ts:170–188 按光标所在词识别。C/useComposerMenuItems.ts:267–355 合并宿主、提供方、技能。C/composerSlashCommandSearch.ts:15–43,95–112 限位置并搜索，正文中仍可选模型和技能。C/composerCommandKey.ts:246–315 在菜单有效且键位条件满足时 Enter/Tab 取高亮或第一项，Esc 收起，无候选或绕开菜单才按提交快捷键发送。下表“手打提交”统一指确实触发发送、非回答问题、普通单模型线程；不假设每次按键都等于发送。
4. 视图:3443,4405 → 发送:413,891–980,1170–1183,1492–1536,1659–1680 → U/state/threadCommands.ts:445–450 → U/operations/commands.ts:865–1003。先处理本地特例、校验和附件，画出临时消息，已有线程发 message.dispatch，新线程可连工作树一起创建。分配 commandId，断线默认有重发逻辑，不能据此承诺外部恰好执行一次。
5. O/Orchestrator.ts:8354–8364,9748–9752,10832–10835 产生 provider-turn.start 工作。O/RunExecutionService.ts:2337–2376 区分恢复、压缩、普通 startTurn。O/ProviderTurnStartService.ts:2710–2768 和 O/ContextHandoffDelivery.ts:16–26 对开头斜杠保留用户原文，延后部分交接上下文。这是保护输入格式，未核验命令是否存在。X:9512–9517,9547–9558 → 4496–4531 → 8768–8799 组 text/image 并请求 turn/start。返回后仍可能等用户消息入账，X:5995–6008,6324,8380–8406 才是启动、项目和结束通知，终态还分失败和中断（X:543,7457–7490,8200）。
6. 忙时 S/composerTrigger.ts:204–209 只把无附件、开头匹配命令词的输入视作斜杠命令，带空格参数也算，路径 /src/a.ts 不算。O/CommandPolicy.ts:105–121 将试图插入当前轮的命令改排队，即使是未知词。强行插入另有拒绝，显式重启例外（O/Orchestrator.ts:7158–7171,13418–13459）。普通追加可走 X:9575–9662 的 turn/steer，先登记、失败再处理。带附件失去这层保护。服务端保护斜杠位置的规则更宽，不等于忙时规则。

## Codex 逐项矩阵

基础目录 P/CodexProvider.ts:1084–1098 只有 compact、goal、feedback，以下还核对了宿主、提交解析、调度和最终请求。“文本”均沿上面第 4–6 步，指没有其他操作拦截、没有同名技能替换时。未发现自动打开终端兜底。

|输入|选菜单与手打提交的差别|实际请求、结果和边界|
|---|---|---|
|/theme|未见该原生命令项。可另开 T3 外观设置（W/settings/AppearanceSettingsPanel.tsx:23–29,100–125）|手打可发 text=/theme。T3 外观不能证明原 CLI 高亮主题改变。要操作原 TUI 仍回原工具。|
|/review|无内置范围选择。命中技能就插入 $review；退出候选直接发保留 /review|X:4504–4527,8768 为 text=/review。packages/effect-codex-app-server/src/_generated/meta.gen.ts:69,290 有定义，桌面与服务端未见 review/start 调用。差异面板、PR 审查及工具调用均不能替代这张收据。|
|/review README.md|菜单先选同名技能再补参数会变成 $review README.md。直接手打不改成技能|text=/review README.md。参数没变成范围对象，仍按命令形状排队；外部如何解释未知。|
|/compact|候选只在已有可压缩对话、可操作、提供方适配、无审批问题等条件下出现，还检查前后空白与上下文。选中插入带空格文字。另有立即压缩按钮，忙时禁用；手打可排队|输入:1423–1432,2525–2537，视图:2927–2942,3393–3395。无附件整句忽略大小写 → O/RunExecutionService.ts:2337–2370 → X:9440–9467 thread/compact/start(threadId)，不支持时报错，失败撤 pending。看 contextCompaction 项及轮终态，视图:1740–1768。加参数或带真实附件走普通发送；菜单隐藏不构成服务端拒绝。|
|/model|本地完整链为 C/useComposerMenuItems.ts:268–275 → C/composerCommandKey.ts:285–287 → 输入:2478–2488，检查原词后删除并开选择器，替换失败不打开，取消不等于切换。选模型见公共步骤 2|绕过菜单手打可发 text=/model，未见同名提交特判。真正使用看 X:1029–1107,8768 的模型和选项；窗口打开本身无模型调用。|
|/permissions|手打可发文本。另有权限控件及快捷入口，受管理上限约束（输入:1202–1244,3157–3175,3265–3286,4176）|发送:1675–1678 → X:885–980,1093–1106 映射审批、沙箱并考虑恢复时权限。看后续请求与审批行为，不能从文字回复认定切权。|
|/plan|未见此 Codex 菜单或提交特判，可发文本。S/composerTrigger.ts:5 仍有 plan 类型，键盘文件注释仍提到计划|apps/web/src/types.ts:33 与发送:1560,1599,1621,1677 明传 default。X:1099–1106 有 collaborationMode 通道，未证明本入口能选 plan。展示计划、执行计划或别家 /plan 均不足证明。|
|/goal [目标或控制词]|选中只补字，手打和补字后提交共用解析。小写 /goal，无参或 edit 查看，pause/resume/clear 控制，其他为目标。带附件或 /GOAL 不匹配（K/orchestrationV2.ts:779–801）|O/Orchestrator.ts:1892–1918,8469–8498 可能先停旧任务再排队。X:9512–9517 排除续跑，8989–9058 先 get，查看或控制可本地收轮；设置会先清旧目标、设 paused，再用说明“已设目标，开始执行”及目标内容起轮，启动后激活（6069,6102–6110,8436–8519）。没有目标可返回提示。清旧后设置失败未见原子回滚，目标已设也不代表达成。|
|/feedback [原因]|选中只补字。单 Codex、无图/文件及所列上下文才截获，可保留待回复。尚无服务端提供方线程先警告返回。多模型或附图绕过专用分支，按一般发送条件处理|发送:905–965 → U/state/threadFeedback.ts:25–48,91–129 → U/state/threadCommands.ts:555–560 → B/ws.ts:3480–3519 → X:10248–10263。取活跃或最后的提供方线程，要求运行中的 session，feedback/upload 带 bug、includeLogs=true、原因及原生 ID。返回 feedbackId 或失败/中断，非普通聊天轮。上传前清草稿，失败未见自动恢复；不是等待上一轮空闲才开始的普通队列操作。|
|/noSuch 已失效|无对应候选时仍可提交；有模糊候选先按 Enter 可能选了别的项。目录晚到与按键时点会影响结果|公共链 3→6，X:4504–4527,9512–9558,8768,8380–8406 收到 text=/noSuch 已失效，可正常结束一轮或报错。未见未知命令统一拒绝、转终端或保证退稿。|

补充反例：宿主 /clear 可遮住提供方同名项，手打纯文本也有专门处理，预备新会话、旧消息可见；/side 与 /btw 另开侧聊，条件不满足可提示；用量命令有回调时直接打开面板。见 C/useComposerMenuItems.ts:276–305,333–342，输入:2490–2525，发送:476–501,581,652–705,978–986。不能用这些特例推导所有命令都有双入口。

## 四家目录、输入与执行矩阵

### 项目切换、缓存与晚到结果

- 输入:1245–1259,1946 → C/useProviderWorkspaceSnapshotRefresh.ts:14–37 → U/providerSkills.ts:103–169,199–268,302–399。刷新按环境、实例、cwd 分开，挂载与输入会检查新鲜度，不是每个键都重扫。K/server.ts:163–169 定义五分钟有效期，缺失或未完成有 10 秒冷却、三次尝试上限（U/providerSkills.ts:171–174）。B/ws.ts:3386–3396 → P/ProviderRegistry.ts:1314–1420 比对扫描前后的目录快照，避免晚回覆盖较新结果。
- 精确 cwd 快照没有时退机器目录；已拿到的空数组会保留为空。机器目录可能缺项目项，也可能有当前项目不能用的旧项。发送:1708–1721 在启动命令返回成功后对精确 /reload-skills 或 /reload-plugins 发 fresh 刷新。这个时点早于外部完成的可能性存在，不能保证已重载。
- K/settings.ts:566 默认显示斜杠技能。U/providerSkills.ts:27–70 和 apps/web/src/providerSkillSearch.ts:75–103 先过滤禁用、禁止用户调用，再按名字忽略大小写取首项。即使关闭斜杠技能，仍隐藏与可调用技能同名的提供方命令，$ 搜索独立。C/useComposerMenuItems.ts:306–351 与输入:2513–2552 表明 /skill:name 是显示名，选择插入 $name 加空格。直接粘贴 /skill:name 没有同等改写保证。输入替换检查原文字面，技能分支没像路径那样再核环境和 cwd。

|Agent 与会话模式|入口、探测和刷新|按发送后真正交给谁|回执、缺口及码头代价|
|---|---|---|---|
|Claude Code，内置 Claude Agent|P/ClaudeProvider.ts:407–429,549–622,685,727–756,883–899 用无用户消息的 SDK query.initializationResult() 读 commands、描述、参数提示和模型；机器目录结合模型库，工作区重探命令、单独扫技能，探测失败退机器命令，目录已删除不持续 pending。|L:15275–15355 用恢复标志、权限与 canUseTool 打开 query。普通 /自定义 参数可按原文送 SDK，$ 技能见下。L:4126,14757–14802,15316–15322 对应计划权限、工具审批和问题。|L:13758–13770,13828–13853,13990,11269–11290 区分本地命令文字、SDK result 和轮终态。CLI 可能自行拒绝命令。码头已有初始化命令和控制请求，补目录展示较小，精确复刻磁盘来源、覆盖规则较大。|
|Codex，内置 app-server|P/CodexProvider.ts:492–527,670,765–831,954–970 读 account/read、model/list、skills/list(cwds)，保留 path、enabled、scope。P/Drivers/CodexDriver.ts:305,331,396–402 叠加模型目录并按项目重查技能，热进程可 forceReload。静态命令不证明当前账号可用，连 pending、超时分支也可见清单（P/CodexProvider.ts:1127,1262–1286）。|X:9293–9326,8611–8701 建立或恢复原生线程。$review 经过 X:585–590 把支持的货币符号统一为 $，X:4496–4529 组 text，不构造带路径的 skill 对象；手写路径只是文本，附件路径另算。X:1923–1930 另有禁用技能配置。|轮通知不能证明用的是所选路径。目录中存在两个同名项、旧路径已删、名称大小写不同均需提供方侧证据。码头应保留原 path 与来源用于核对，不能对用户承诺路径锁定。|
|Antigravity，内置但默认关|P/Drivers/AntigravityDriver.ts:923–970,1180–1195,1224–1226,1285–1294 区分被动健康检查、主动临时会话查模型、实会话配置更新和磁盘扫描。packages/effect-acp/src/client.ts:477–486 → 驱动 AvailableCommandsUpdated → P/AntigravityProvider.ts:190–205,253–256,594–626,692–714,767–793。按 cwd 合并公告和技能，未收到公告可见记忆值或空。|A/AntigravityAdapterV2.ts:226–257,296,344–355 映射模型、权限。ACP/adapter.ts:11358–11407,12273,12459 → ACP/AcpSessionRuntime.ts:2951 送 session/prompt 文本及允许的块。未见该驱动把每个 $skill 改写成 Claude 式 /skill。/goal 支持判断还看公告；文档称可用 /plan（docs/user/providers-antigravity.md:35），不能套给 Codex。|ACP/adapter.ts:9346–9369,9523,10914 与 A/AntigravityAdapterV2.ts:394–429 处理权限、回合及额外结果检查。P/acp/AntigravityTurnOutcome.ts:444 还考虑回复结束但 prompt 不返回。码头可先公开已有公告，模型权限须另接控制与回读。|
|DSH，未见专用驱动|docs/user/providers-acp.md:3–10,26–30 明举本地 dsh 加参数启动 ACP。可选注册表或本地命令。REG/probe.ts:311–340,592–595,631–694,718–724 等模型和命令公告，$ 前缀转技能，另有特定厂商分类，acp://skill/… 是合成标识。REG/driver.ts:329–340,1091–1097 更新实例目录，不能保证项目隔离等同内置驱动。|ACP/AcpSessionRuntime.ts:2168–2272,2522–2541,2951,3025–3064 依对方能力 new、load 或 resume，prompt、切模式/模型；ACP v2 preview 协商及 v1 回退见上述文档。没查到 DSH 专门的 SDK 命令转换。|REG/probe.ts:885–922 仅在支持时列原生会话。探测会创建会话并尝试清理，不能保证无残留。未实连 DSH，公告、技能、权限及恢复均待验。码头现有 DSH 协议不能直接套该清单，另起 ACP 写同一会话风险高。|

### 以 Claude 的 $review 为例，哪一份会生效？

1. P/Drivers/ClaudeSkills.ts:759–777,892,931–956 按受管、用户配置目录 skills、当前项目 .claude/skills、额外目录、同步与插件等顺序扫描。957–1036 读 SKILL.md，损坏可跳过，本地以文件夹名为准，同名先到者占位再附加开关。两份都有效时用户版优先，禁用的高优先项也可能占住名字，后续 UI 过滤后未必露出低优先项。此处仅能证明 T3 选目录的行为。
2. C/useComposerMenuItems.ts:322–351 → 输入:2539–2552 → 发送:1659–1678 → L:6875–6891,15674–15694 在目标运行目录重新搜集能给用户调用的技能。P/Drivers/ClaudeSkillDispatch.ts:23–64 按名字匹配。输入 `$review README.md` 发给 SDK 的末尾文本块为 `/review README.md`，不附所选绝对路径。多技能只给最后一个原生展开，前文保留改写后的整句，较早且仅限用户调用的技能还可能附原始文件路径提示。未知名不命中则保留文本；/goal 还有整块例外。
3. L:3629–3655,3892–3916,4026–4039,15946 组用户消息送 query.offer，图片在最后命令块之前。忙时 L:16321–16330 可拒绝把已安装技能插进旧轮。看 L:13828–13853,13990 的 result 和 L:13355–13371,13523 的分支技能进展；即使正常结束也不能确认实际加载了哪份同名文件。项目 A 选中后切 B、重命名、撤销或替换同名文件，都值得在提交时复核。
4. 插件与自定义命令分开核。P/Drivers/ClaudeSkills.ts:597–675,703–729,990–1019 读取插件安装范围、命名空间、同步清单及覆盖，插件技能并不一律服从本地覆盖。自定义 / 命令能否出现取决于初始化命令，未见把所有 commands 目录文件或 MCP prompt 自动变成可执行项。Antigravity 另按用户配置、项目 .gemini、用户 CLI、项目 .agents 和 .agent 等顺序取首名，另有 skills.json、插件与预算限制（P/Drivers/AntigravitySkills.ts:273–297,331–343,423–444,454–529）。
5. MCP 工具是另一条通路。X:1844–1904 注入服务器与工具配置，L:15275–15322 组会话设置，docs/user/providers-antigravity.md:45 描述全局 MCP。docs/user/outside-agents.md:3–10,27–48 还允许外部代理获授权后读取或操作 T3 线程。工具已接入不等于有同名 / 命令，也不能把外部代理连接视作交还终端所有权。

## @、附件与上下文矩阵

|入口|最终送出的东西|失败、收据与代价|
|---|---|---|
|@ 文件或目录|C/useComposerMenuItems.ts:146–150,254–263 → apps/web/src/state/queries.ts:446–455 → 输入:2461–2477 → S/composerTrigger.ts:49–53。选中序列化为 Markdown 路径链接，如 `[a.ts](src/a.ts)` 的字面形式，必要时转义或补 ./。未见在选择时打包文件或递归目录。|apps/web/src/composer-logic.ts:40–53 复核环境、cwd、查询词，旧结果不插入。插入后移动文件或换项目仍可能失效。回执只是消息有链接，读文件需看后续工具结果。码头可先做路径引用。|
|@ 对话|C/useComposerMenuItems.ts:217–242，输入:2581–2601 重新取线程标题并放入引用和记录。S/composerContextReferences.ts:95–100,425–432,503–512 带标题、线程和环境 ID，指示用 t3_thread_read 分页读取。|发送:627–646,1150–1168 与 S/composerContextReferences.ts:548–566 检查不在可达环境的引用。未获取全文，读取仍需授权和工具回执。码头按需读别卡需另有受控读取接口。|
|终端选区|视图:2260,3857,4657 的加入上下文入口，发送:898,1020,1154，S/composerContextReferences.ts:380–388 将终端标签和选区文字按行号展开。|是选中文字快照，不接管 shell，不保证后续输出同步。码头可先预览后插文本，避免把凭据或整段终端历史带出。|
|加号、粘贴、拖图和普通文件|C/ComposerAttachmentStrip.tsx:752–837 提供选文件和条件式选目录；输入:3722–3797,4047–4078 和 C/workspaceFileDrop.ts:38–61,88–90 分离文件、目录、尚未就绪的剪贴板图。视图:3783–3807 侧栏拖放校验目标。输入:999–1071,1106–1130 可在发前预上传。|发送:1219,1276–1311,1462,1609,1663–1672 → U/operations/commands.ts:443–465,865–879 复用已上传 ID 或保存 dataUrl，再重绑上下文 ID。重连、超限、需重附或上传失败可能挡发送，上传 ID 只证明存储。未见每种图片和普通文件都可交每个模型。|
|选择或拖入本机文件夹|输入:3639–3683,3696–3719 按目标转换后插路径链接，等待转换。|远程目标可直接拒绝，不能把选择文件夹解释为上传全部内容。|

最终提供方边界在 packages/provider-core/src/server/attachmentPrompt.ts:160–185。可写入保存路径和可选提取文本路径，解析不了可写不可用提示。Codex X:4480–4529 还把符合条件的图读成 data URL，读失败可报 attachment_unreadable。Claude L:3892–4039 为图和合规 PDF 另做原生块及大小页数判断，其余看路径。ACP/adapter.ts:10113,11286–11335,11358–11407 按图像能力或专用构造器决定附块，缺图像能力时可只留路径。上传成功、路径可读、模型真的读取是三份不同证据。


## 同一个窗口、同一份历史和同一个进程怎么区分？

|场景|确证到哪一步|不能据此承诺什么|
|---|---|---|
|旧 CLI → T3|W/onboarding/WelcomePage.tsx:968,1621，K/agentSessions.ts:5 列 Claude、Codex、Pi。B/project/AgentSessionImporter.ts:230–275,284–290,376–406 写入 T3 threadId、原生 ID、cwd 和 stopped 恢复信息，尚未产生运行记录时可更新导入历史。X:8611–8701 用 thread/resume，L:15270–15287 按持久历史决定重开时 resume。|可沿原生 ID 继续，不证明旧进程已停止或双向实时同步，也不证明原 TUI 未发送文字、审批或权限一并迁入。|
|ACP 原生历史|W/settings/AcpSessionManagementSection.tsx:143–168,247，REG/probe.ts:885–922，B/project/AgentSessionImporter.ts:508–605 另有列表、加载与补录历史。|通用入口取决于对方能力，不能直接把所有内置 Antigravity 会话或 DSH 都算进引导页。|
|恢复失败或主动重开|O/ProviderTurnStartService.ts:2857–2905 在确认原生加载失败、结果并非未知、仍为当前运行尝试且无待办等条件下可 forceNewNativeThread，检查新 ID 后交接上下文。docs/user/providers-acp.md:45 说明回退文件后的新会话；/clear 见上文。|同一聊天页可能已换 ID。未知结果不满足这条自动恢复路径。未证明每种失败都重开。|
|集成终端、外部 CLI|B/terminal/Manager.ts:253–271,342–357 按 threadId、terminalId 管理输入和滚屏，B/terminal/NodePtyAdapter.ts:359 启动 shell。docs/user/terminal.md:3–7 明确终端 shell 与代理命令分开。docs/user/outside-agents.md:39–48 还有 t3 thread 命令操作 T3 线程。|终端与会话能挂在同一页，不共享代理进程或必然共享原生 ID。没找到未知 / 自动写 PTY、原 TUI 恢复并交回同一卡的对称机制。操作原 TUI 外观、交互式命令或特定登录要回对应工具；ACP 终端登录有专门入口（docs/user/providers-acp.md:16–24），不代表聊天命令都要终端。|

### 谁记录历史、审批和草稿？

- B/ws.ts:1399–1454,1542–1548,3144 推送线程快照与增量。视图:656–715 读取线程状态、工具项和历史。X:6324,6868,6951,7024,7336 分别接项目、执行/改文件/权限审批和用户问题，L:14757–14802,15322 走 canUseTool，ACP/adapter.ts:8528,9346–9369 处理问题与授权。视图:4359,4410–4421、U/state/threadCommands.ts:457–474 走专门回答通路。终端滚屏和客户端临时消息都不能充当这些事件。
- 权限可由模型选择器中的 Permissions 或快捷键打开。docs/user/permission-modes.md:3–14,26–36 写明新线程默认 Full access，可由项目及管理策略限制，Claude 还可能另行询问。P/AntigravityProvider.ts:260–272 只在公告支持时给 Auto。码头应延续原卡限制，不照抄新线程默认。
- apps/web/src/composerDraftStore.ts:97–120,190–198 按线程键持久化并合并草稿。输入:831–862 把问题答案放在独立目标。发送:1312–1444 的普通新消息可能拒绝已展示的审批来改变任务；先等附件并核对已显示请求，若中途来了新审批、换页或改稿则保留草稿并停止。此前已经拒绝的请求不会因后续发送失败自动复原。这是码头尤其不宜默认复制的行为。
- 发送:1492–1540,1707–1739,1768–1915 先做临时行并清输入，启动请求失败时撤临时行。没新稿则复原快照，只给仍在原页的编辑器复位；有新稿保留新稿，旧内容可从失败提示复制。等待后重试还核对路由和稿件（1953–1989）。**受理后执行失败不在这条退稿分支内**。/feedback 另走本地状态，回执只按 threadId 查活跃或最后提供方，切实例竞态须验，不能断言已经错投。
- 做完一次操作至少分三层看。消息或附件 ID 表示提交记录，turn/started、技能工具项或专用 RPC 表示提供方开始处理，turn/completed 仍需读 status。最后按目的核查压缩项、实际目标状态、模型权限、文件读取或反馈 ID。断线时先查原请求是否落账，不以没有回包直接重发带副作用的操作。

## 码头 5220f291 能直接借什么？

以下相对 `apps/native`。D 为 desktop/src，R 为 runtime/src，M 为 runtime/src/conversation。

**现有边界。** D/conversation_input.rs:121–161,193–196,268–280,733 已处理草稿、输入法和版本。R/owner.rs:1255–1328,1428–1431,1480–1499 校验代次和草稿版本，经 send_checked 传空附件，只在 accepted 且原版本不变时清稿，区分排队、送达、未知。M/worker.rs:23,120,300–301 和 M/controller.rs:174 接入单个适配器。M/adapter.rs:11–42,61–75,101–105 已有 list_commands、set_model、set_permission_mode，但描述只有名称、说明，发送收据只有 accepted 和去向。此链未见把全部控制接口接到编辑器。四家 send 都明确拒绝非空附件，不能因为 SendInput 有字段就显示上传成功。

|现有提供方|接口已经做到哪|最小补法与不可承诺项|
|---|---|---|
|Claude|M/claude/adapter.rs:563–570,650–670 从初始化 commands 取名称、说明，可发两个控制请求。|沿当前 worker 读目录和控制结果。初始化命令不保证盘上每个技能都出现，先保留来源与参数提示，别预设项目优先。|
|Codex|M/codex/adapter.rs:179,290–315,351,653–658,728–759 把 skills/list 里 enabled 技能装进 commands，丢失来源和路径。set_model 只改本地后续值，已启动时恢复默认权限会拒绝。|拆开技能与操作显示，先留住路径和 scope。若加压缩或审查，分别接有证据的具体请求及结果，不能把文本冒充专用动作。恢复默认权限若需重启先核同 ID。|
|Antigravity|M/antigravity/adapter.rs:329–337,651–666,771–786 接公告且按 worker 代次读，切模型及权限明确 unsupported。|让当前目录随公告替换，重连清旧值，未公告和公告为空分开。要切权需真实会话能力和回执。|
|DSH|M/dsh/adapter.rs:826–877,1038–1058 按 ID 恢复，只收新轮，session/prompt 的 contentBlocks 为 text，要求 messageId，固定 SUPPORTED_COMMANDS，运行中切模型和权限不支持。|已有四项不能当执行证明。先把固定项逐条核实；若选另一套 ACP 接入，先解决谁持有同一 ID，不能双写。|

### 三档备选范围

1. **先让用户找得到、不会误发，成本最低。** D/conversation_input.rs 在选中和手打提交共用判断，D/conversation_wiring.rs 接回原卡，R/owner.rs 与 M/worker.rs 只向当前代次的适配器取已有目录。按卡、会话、提供方实例、cwd 与代次核验。候选说明是“打开”“插入”还是“执行”。未知、失效、忙时不允许或带不兼容附件，原稿留在原卡，提供按文字发送、重新查目录或已有切换入口。先做文件路径和选区引用，无需新会话写入方。代价是要处理合法斜杠文本、绝对路径、中文输入法和延迟结果，不能粗暴封掉所有 /。
2. **把高频操作做实，中等成本。** 在 M/adapter.rs、controller.rs、worker.rs 和各家 adapter 内逐项接既有控制方法或新专用请求，M/events.rs、requests.rs 及原卡显示操作结果。优先验证 Claude 切模型、Codex 压缩、Antigravity 公告更新；不支持时说明限制。技能只在能验证来源时承诺选定版本。授权与问题走独立请求，不让新输入顺手拒绝。仍是当前 owner 单写入。代价是每家版本、忙时行为、超时后查询与恢复都要单独验证。
3. **跨卡和文件能力另算，成本最高。** 需要真实文件上传、图片持久化和重试时增加附件存储、生命周期与各适配器编码；需要让代理按需读另一卡时增加有权限边界的只读服务，或先让用户预览摘录。两者本身不要求换会话所有者。切回原终端沿 M/owner_switch.rs:114–159,222–228,257–273 与 M/terminal_relaunch.rs:184–252,262–303 现有释放、身份及 cwd 检查。另开可写 ACP、常驻代理或第二个 CLI 才涉及所有权改变；T3 新 ID 接续与码头原 ID 要求冲突，不作为静默回退。

### 反例验收清单

|场景|码头应能拿出的证据|
|---|---|
|菜单高亮、Esc 后手打、无候选、输入法回车，分别试 /model、/review、有参审查、/theme 和绝对路径|逐次记录是否只插词、开 UI、发消息或专用请求。取消和失效时零误发，原稿还在。|
|A 项目查目录，切 B 后 A 结果才到；同名技能跨项目、删除用户版、禁用、空公告、代理重连|旧结果不覆盖 B，不凭名字偷偷换来源。显示当前来源或要求重新选，无法证实时不报已调用。|
|忙时 /compact 与 /compact 附图、/goal 新目标、未知 /词；审批中途到达|核原轮是否被停、排队或拒绝，审批不被普通插入隐式回答。查看压缩项、目标读回和权限状态。|
|上传中换卡、断线重试、旧回包晚于新稿，/feedback 无进程或附图|原卡与实例不变、无重复外发、不覆盖新稿。涉及日志外发只做隔离替身验收。|
|CLI → Chat → CLI，恢复失败、ID 不符、权限变窄、旧进程未释放|对照原生 ID、卡 ID、cwd、写入者、历史尾部、未结请求、权限与草稿。恢复失败明确停下，不能用空白新线程冒充成功。|

## 静态证据和待验

- T3 是浅仓，git rev-list --count HEAD 为 1，唯一可读 4100463a 是 #53272 提交消息缩进修复，不能据此推断会话设计历史。O/CommandPolicy.test.ts:213–239 明记 #32606 曾把命令插入运行轮替换任务，并对照 /compact 与绝对路径。未读远端 PR。
- 只读用例还包括 U/providerSkills.test.ts:70–90（关技能仍隐藏重名命令、机器回退），P/Drivers/ClaudeSkills.test.ts:483 起（同名顺序），P/Drivers/ClaudeSkillDispatch.test.ts:14–50、A/ClaudeAdapterV2.test.ts:5106,5165,5526（多技能、插队和历史隔离），A/CodexAdapterV2.test.ts:4287–4336,12034,12133（压缩请求、目标延续），U/state/threadFeedback.test.ts:18（先清稿），P/AntigravityProvider.test.ts:384–420 与 A/AntigravityAdapterV2.test.ts:1150,2799（动态公告、静默完成、追加输入）。用例体现预期，未执行。
- 码头本地历史 ee24f187 保护较新草稿，8638d976 修切回终端身份和历史误报，121cdb89 按保存身份恢复 DSH，b4f2859d 涉及 DSH 新会话回退清历史，32ce5a8e 统一状态条。这些记录支持保留现有保护，不证明所有历史回退都满足本轮要求。
- 实机待验包括桌面具体焦点和菜单排序、插件版本与账户差异、外部进程怎样解释原文、何时真正加载技能和附件、断线重复投递、原 CLI 进程是否仍持有会话，以及 DSH 本机接入结果。负面结论限定本版桌面、相应服务器及可见通用接入。没有运行任何第三方程序来验证上述功能，也没有对产品做改动。
