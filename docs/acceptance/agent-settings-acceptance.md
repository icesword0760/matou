# 四端 Agent 设置与会话恢复验收

## 2026-12-14 真实账号、第三方兼容与 Windows agy 1.5.30 验收

### 真实账号与第三方端点（获得授权后执行）

- 官方订阅：使用本机已登录账号的订阅引擎，`gpt-6.1-sol` 最小真实请求返回 `OK`；同一会话按「ChatGPT 官方订阅 → DeepSeek → ChatGPT 官方订阅」往返三次，后两次均保留首次标记 `ALPHA-173`。再以约 30,681 字符、6,841 输入 token 的长历史完成官方 → DeepSeek → 官方往返，末端能背出中段标记 `MIDDLE-MARK-2K9`。官方通道调用 `web_search_20250305` 工具返回 `server_tool_use`、`web_search_tool_result` 与带引用的文本，来源包含 `python.org`。以上消耗少量真实额度。
- 第三方：`DeepSeek`（`deepseek-flash`）和 `MiniMax`（发送前去掉 `[1M]` 后缀的 `MiniMax-M4`）真实 Anthropic 兼容端点均返回 `OK`。新增 `real_third_party_interop_across_client_protocols`（ignored，需 `MATOU_REAL_CHAT_ENDPOINT/KEY/MODEL`）通过本机协议转换器以 Responses、Gemini、Messages 三种客户端协议真实调用 DeepSeek，并完成一次真实 `lookup_code` 工具调用。
- `opencode` 真实端点要求每次请求携带 `x-opencode-session`，缺少时返回 400 `MissingSessionID`。已在 Claude 网关对 `opencode.ai` 非订阅连接补充过程级会话标识并添加范围单元测试；携带该请求头的真实请求返回 `OK`。
- 真实独立压缩：以 DeepSeek 和 MiniMax 分别对长历史生成摘要，两份摘要均保留三个标记；把摘要交回真实官方订阅后正确答出中段标记。自动压缩触发与检查点恢复逻辑仍由合成测试覆盖；本轮真实调用是 API 层的真实账号/端点验证，未在正式安装客户端内操作真实会话，也未制造真实付费限额耗尽。

### Windows Antigravity 1.5.30

- 官方 Windows 安装包按清单 SHA-512 校验通过（`734b2590ffa9b23b…`），放在 `D:\MatouTest\agentStyleALtZfV\AllVerify03\agy1530\agy.exe`，未改系统设置。实机确认 `--version` 为 `1.5.30`；经本机假 Gemini 网关发起会话得到 `init.conversation_id` 与模型 `astra`；同一 `conversation_id` 恢复成功；`-p /compact` 返回 `checkpoint` 且 `result.status=SUCCESS`。
- 据此把 `AGY_MANAGED` 扩展到 Windows，设置页、模型分配的新增窗口/默认窗口、独立压缩改用同一平台能力，不再写死 macOS。重新构建 Windows 开发版后，实机截图确认 Antigravity 分配行显示上下文窗口选择器，对话压缩提供跟随/独立配置；未抢占其他会话窗口。Windows 定向测试 4 条核心 + 19 条运行时通过（含 agy_catalog 写入路径、Windows Job 管道探测、opencode 请求头范围），原版 CLI 的 `chat_adapter` 本地测试受其测试夹具 `env_clear` 去掉 `SystemRoot` 影响未在 Windows 通过，本机手动 agy 实机验证见上。
- Windows 其他三端：放开 Claude Code 角色切换预检、Codex 型号标题、DSH 静默恢复（兼容 `USERPROFILE`）和 DSH 标准压缩的平台限制。Windows 物理机用原版 Claude Code 2.1.337、Codex 0.169.1、DSH 0.2.2-rc.1 配合本机合成端点验证同会话切换：Claude 同一 session id 在 A/B 两个端点和型号间 A→B→A 往返；Codex 同一 thread id、同一逻辑供应商名下切换基础地址与型号 A→B→A；DSH 同一 sessionId 在两套 provider 配置间 A→B→A 往返；三者请求身份与历史标记逐次核对通过。重新构建 WinAgy4 通过，4 条核心 + 35 条运行时定向测试通过（含 agent_switch、dsh_launch、codex_launch 及界面相关回归）。
- Windows 码头运行时受管切换端到端（2026-12-15，WinAgy6 开发构建）：直接驱动 Windows `matou-native-runtime.exe` 的 JSON 协议（Hello/Ready/Frame/Graph/InspectAgentModels/ConfirmAgentModelSwitch/Input/GetAgentHud），由运行时经真实 CLI 发起切换；两个本机回环模拟供应商分别记录 A/B 请求。**Claude Code 2.1.337**：运行时启动真实 `claude.exe` 完成首轮（A `/v1/messages`、`claude-a`、`fake-A`），`InspectAgentModels` 返回可切换菜单（`reason:null`），确认切换到 B 后 `state:"switched"`，后续提示命中 B（`claude-b`、`fake-B`），节点与底栏 `HUD` 均为 `claude-b`（`Mt-Sonnet/claude-b`、`currentRole:"sonnet"`、`resolvedRoleModel:"claude-b"`）。过程中修复两处 Windows 实机暴露的根因：状态栏版本白名单只认 `2.1.346`，改为支持 `>=2.1.337` 的三段版本解析并补单测；Claude 切换重启后的新网关在首次状态栏校验前投影仍标记待刷新，`managed_role` 返回 `None` 导致回退，现 `managed_role`/`switch_projection` 在同步上下文先完成投影刷新。**Codex 0.169.1**：运行时启动原生 `codex.exe` 完成首轮（A `/v1/responses`、`claude-a`、`Bearer fake-A`），确认切换后 `state:"switched"`，后续命中 B（`claude-b`、`Bearer fake-B`），最终菜单 `Mock B`、节点 `claude-b`。Windows 上 Codex hooks 改由运行时原生 `--hook codex-hook <本地回调>` 处理（原先每个事件内联编码 PowerShell 命令，命令过长；原生模式用短路径且经真实运行验证），新增回调传送单测。测试机 PATH 中的 npm `codex.cmd` 包装把含 6KB 开发说明和 8 个事件的参数交给 `cmd.exe` 时超过 8191 字符上限，因此该轮通过既有 `CODEX_BIN` 覆盖指向原生 `codex.exe`，并设置隔离 `CODEX_HOME` 使 Codex 与运行时的配置目录一致。**DSH 0.2.2-rc.1**：原安装包默认只带 `acp/headless/sdk/sdk-minimal/web`，本轮把本机已装的 `@deepseek-harness-tui/dsh-tui` 0.19.0 配置放进 Windows 隔离 `DSH_HOME`（不碰用户配置），并在隔离 HOME 写入 `recapOnOpen:false` 的 `.dsh-tui/settings.json`，绕开首次引导后由运行时启动真实 DSH TUI 完成首轮（A `/v1/chat/completions`、`claude-a`、`Bearer fake-A`）。`InspectAgentModels` 返回 `dshManagedSwitch:true` 菜单，确认切换 B 后 `state:"switched"`，切换前后绑定与 `providerSessionId` 一致（`ae423b59-49af-4d04-b51b-374cc33460a9`），后续命中 B（`claude-b`、`Bearer fake-B`），最终菜单 `Mock B`、节点 `claude-b`。Mac 精准测试：网关 59/59、提供方 hook 19/19、原生 hook 单测 1/1、原生 hook 合同 3/3、状态栏版本 1/1、Claude 原生切档合同 1/1。
- 已完成授权内的真实账号、Windows 测试机 CLI 更新与实机定向验证。用户 2026-12-14 明确决定：待办 09 按现有限制关闭（不新增多账号界面）；待办 11 DSH 原生配置同会话切换暂缓；待办 20 合入、推送与正式安装暂不交付。

## 2026-12-14 受管 Codex 订阅往返、失败恢复与目录验收

### 原生切档后的底栏一致性补修

- 用户在 Claude Code 中用原生 `/model` 切档后，运行时收到 `PostModelSwitch` 并保存了新绑定，但底栏模型仍停在上一个档位：HUD 只接受状态栏更新，而新 CLI 有了切换钩子后不再用状态栏报告模型变化；同时底栏切换校验把出现过该钩子的会话直接判为不可确认。
- 现在显式切换事件与状态栏共用同一份当前档位记录，底栏模型在该事件到达时立即刷新，不等待下一条状态栏；已有的已确认会话不再因为 `PostModelSwitch` 钩子存在而被拒绝校验。仍只在身份、来源、容量、历史和投递目标都能核实时才允许受管切换。
- 新增完整钩子夹具用例 `claude_native_model_switch_updates_hud_and_keeps_footer_verification`，并在 `subscription_router` 的同档位切换用例补充显式事件后的 HUD 断言。测试临时目录改用规范短路径，避免 `/tmp` 与 `/private/tmp` 导致卡片目录断言失败。本段修改仅在功能分支，用户当时打开的已安装版仍是此前的主线构建，尚未包含此修复。

### 新会话与既有会话

- 01–03：先在 Claude Code 的已接入通道管理 ChatGPT 订阅，再在 Codex 模型分配里选择该订阅下已确认的文本型号和备用第三方型号。要从第一轮就能换商，新建时选受管行而非「沿用 Codex 启动配置」。固定逻辑供应商只在新受管线程启用，`openai` 原生历史不改写。独立搜索和压缩仍只能选择相应的 API 目标。订阅不加入共享 API 连接池。
- 订阅主模型复用现有订阅服务和随包引擎；凭据不转给 CLI 或第三方。启动与请求都核验账号、撤销、额度与出口。限额后不自动更换供应商或重发。用户确认换商会让下一接收方读到历史中已提交但没得到回答的文字。恢复原服务需其已解除冷却，不保证额度何时恢复。
- 失败回合只在原版 0.169.1、线程与记录一致、可确认提供商失败、纯文本完整日志条件下保守核对容量。不会把上轮的计数当作本轮已付费用量。记录截断、无法排除工具副作用或审批、图片、压缩过的历史等仍不放行。容量预算不是实际计费数。
- 04–06：支持可还原的自定义工具、命名空间、三端受支持的内联图片、流式输出和用量；不支持的语法及截断调用拒绝。模型目录中声明联网与实际搜索严格区分。首次及后续实际请求检查各协议的搜索证据与来源，区分授权、限额、网络、服务拒绝与证据不足；不偷偷探测或请求付费接口，不声称已逐个访问验证来源网页。

### 官方账号、型号及平台

- 07–11：按账号目录和已知能力收窄可选型号、窗口和推理档位。订阅失效时保留已选型号，提示重登、更换或移除。Claude 账号变化使目录缓存和旧请求失效；Google 原生账号身份变化不能沿用别人的窗口；DSH 可从本机 TUI 配置里选择新会话默认，旧卡保留原配置及身份。当前不是四端任意多账号同时在线；静态型号列表也不能作为订阅资格。原生 CLI 未提供可靠身份/切换能力的部分仍需其自身管理。
- 12–14：Windows 物理机现有 agy 1.5.27 不满足 1.5.30 回读合同，保留受管窗口、独立压缩及同卡切换的版本和平台限制。Windows 其他端现场订阅与真实模型调用未验收。不得用本机目录测试代替真机调用验收。（历史记录：Windows 1.5.30 验证与受管能力开放见本页顶部新补记。）
- 15–17：仅在空白 HOME、回环服务和合成账号下验证；原版 Codex 先经模拟订阅发约 66 KB 文本，第三方回合验证首尾标记及前一答案，切回订阅后再独立压缩。真实账号、付费调用和持续真实负载需另行确认。
- 18：独立任务最终回复早于终态发布时，新接入的观察者可能跳过最终一条。完成状态记录最终回复的日志起点；只补读漏掉的记录。新增固定时序及恰好一次断言。
- 19：Windows 实机星月夜测试目录验证 DSH 空配置、刷新两个示例，隔离订阅未登录时曾丢失当前选择提示，已修复并补 GPUI 回归，重建后测试机有其他实例，未抢占复拍。Windows 38 条专项通过，5 条需要原生 CLI 和隔离网络的用例未在 Windows 执行。Mac 只做编译、隔离 CLI 和 GPUI，不操作用户桌面。
- 20：当前在功能分支，本地源码归档不代表合入、远端发布或正式安装。正式账号、额度消耗、更新实机 CLI、远端同步与替换安装版分别需要用户确认。

### 本轮核对

Mac 离线精准测试 391 项通过：核心配置与启动 86、核心专项 26、桌面 104、运行时 91、设置与配置和派活读取 27、最终答复竞态 1、订阅进程 5、配对会话 51。Windows 与 Mac 开发构建通过，有编译警告。中途合并夹具遗漏导致模拟订阅返回 404，补齐后又发现 app-server 恢复必须显式传型号，已在真实 CLI 协议测试中核实并修正。Windows 实机专项及界面截图保存在仓库外。未执行全量回归。下列段落均为历史验收记录，各轮的完成与限制只对应当时版本。

## 2026-12-14 受管换档与第三方协议转换（统一订阅接入前）

### 额度不足与续聊

- Claude Code（macOS）：已确认的四档、历史、用量和实际目标同时可核实时，独立压缩、独立搜索或存在订阅不再一律禁止切换。确认重启前检查原档和目标，重启时核对供应商、账号身份、实际型号、容量与辅助目标；未绑定精确档位、压缩容量未知、首次请求才确定压缩方、缺少可信用量等仍拒绝。模拟官方限额后以相同会话 ID 进入第三方，再回官方；压缩、搜索分别送达原目标，未把官方凭据传给第三方。测试不是实际订阅额度验收。
- Codex：底栏标题可能只显示前 29 字节及省略号。先对照 CLI 版本、唯一线程与目录，再读原生记录中完整型号和供应商；最长 256 字节的受支持型号可核实。同一旧受管来源不再限两个特定 GPT 型号。新建的受管分配卡保留稳定逻辑供应商。选择本机配置不再回落到旧的 API 供应商。原版 0.169.1 双向尝试本机官方与第三方的 thread/resume 都返回 -32600，不能在原线程更换供应商；不会重写记录或以新线程冒充。内置目录不构成订阅授权。
- Windows：共享目录增加重解析点、硬链接、并发与中断保护，状态查询和压缩使用带超时回收的子进程组。实机 agy 为 1.5.27，并非验证合同所需的 1.5.30；未开通 Windows 受管共享窗口、独立压缩与同卡重启切换。尚需独立环境用 1.5.30 核实原生读回和检查点后再评估。（当时范围的历史记录；后续 1.5.30 实机验证与开放见本页顶部补记。）

### 一份 Chat 连接跨端使用

在 DSH 添加并明确配置兼容 OpenAI Chat Completions 的第三方接口、型号和容量后，其他端缺少原生目录时可复用；原生目录优先，原 Claude Messages 连接不会被自动改写。不按名称猜测协议、不试发远程请求。DSH 直连，另外三端在本机转换文本、流式输出、受支持的函数调用及结果，显式推理级别传到 reasoning_effort。旧卡绑定保存原接口身份，不随目录变化悄悄转换。当时尚未扩展内联图片与自定义工具；即使在本次扩展后，Chat 也不等于支持内置联网、所有工具、精确计数或服务端会话；未支持项拒绝。Codex 使用转换时不启用原生托管搜索，可单配搜索。搜索目录单独校验，独立搜索不从 Chat 目录推断。未自动发起会计费的能力探测。

### 验证与后续

- Mac 最终离线定向验证 324 条通过（配置与启动 85、核心专项 16、桌面 97、运行时与原版 CLI 55、配置进程 8、订阅进程 5、配对切换等 51、官方与热刷新补测 7）。Windows 物理机另 4 条通过，含共用目录、目录联接、管道超时回收和分片工具往返；Mac 和 Windows 开发版构建成功，仍有编译警告。原版 Claude Code、Codex、agy 直连本地转换器试验为模拟上游、真实客户端，不是商用端点验收。
- 调试过程中处理测试 HTTP 分次写入、长 Unix 套接字路径、沙箱不允许启动 ps、Windows 目录联接夹具与测试依赖问题。一次配对回归三条失败（两条独立任务结果缺 continued、一条卡号读到空值）；卡号改成原子写，三条单独重跑及最终配对均通过，当时未定根因；后续定位并修复最终回复已写入、终态未发布的时序问题，见上文第 18 项。
- 没有修改正在试用的窗口或正式配置，未安装、提交、推送，未运行全量回归。本轮未做真实 GUI 操作。仍待真实授权账号、官方多账号选择、真实搜索付费能力、长时间终端负载及 Windows 的新版 CLI 正向验收。Codex 官方与第三方切换不以替换原生历史的方式实现。

## 2026-12-14 多模型分配、共享供应商与网页搜索（本次转换与换档扩展之前）

在「设置 → Agent」新增第三方供应商只保存一份连接。名称、基础地址、API Key 共享；可单独填写同源的本端地址和搜索地址。改 Key 后新启动或重新建立连接时读取新值，已运行 CLI 不强制中断。不同协议不自动互认型号。未配置兼容型号的端可在编辑里补录，不再要求复制连接。内置账号与订阅不共享。设置、草稿、已绑定的未过期会话引用会阻止删除。移除分配行不删除连接。

Claude Code 保留 Opus、Fable、Sonnet、Haiku，底栏按档读取，不另建第二套模型列表。原 Messages 连接有已知容量的型号也能参与校验。其余三端添加和删除模型、设置新会话默认、选择推理和容量，网页搜索与压缩独立。可在底栏菜单回到对应设置。已保存分配的受管卡按列表过滤，切换只改变本卡，需重启时必须确认；不会伪造原生热切换。尚未建立列表的旧卡仍使用原有路径。

该轮适用范围：Claude 当时尚未开放官方及独立压缩组合，本次已按实际角色与辅助目标核验放开。Codex 仅新建受管分配卡有稳定供应商身份，跨商须核实完整型号、终端标题和原线程，旧卡不升级身份。DSH 需静默恢复和读回核验，无法区分同地址同型号的账号。原生行只表示沿用本机配置，不是官方全型号选择器。Antigravity 在 Windows 的窗口和压缩限制未改变。

独立搜索按搜索目录显式选择。Claude 沿用原网关；受管 Gemini、Codex Responses、DSH Messages 分别用原生搜索请求、临时搜索工具和原生插件，DSH 不提供推理档。未指定沿用原生。选择不同默认主模型不会自动更换搜索供应商；本机原生默认不能单独指定搜索。用户授权的搜索词可能带上下文；不保证主模型一定使用工具，也不保证上游实际能搜索。

### 本轮验证

- 隔离定向测试 263 项：核心配置与启动 81，桌面 95，设置进程 8，搜索、压缩及切换运行时 30，四端会话配对 49。覆盖单次添加、更新 Key 后冷重开、草稿冲突、搜索引用保护、相同型号四档区分、同名跨商、回退、独立任务。原版三端另用临时测试夹具加载实际分配与路由，各测成功及上游拒绝；本地模拟供应商收到查询但无主提示哨兵，成功回到主模型时核实随机标记和网址。未用真实付费推理。
- Windows 物理机隔离开发版，星月夜下实拍四页。Codex 添加第五行、指定默认和搜索；修正窗口截断及各行字段错位后重新验证四行，切换默认和指定搜索，回读另外两端未变。DSH 新增预设曾误填 Claude 地址，修复后实拍确认 DeepSeek 使用 /v1。测试实例已退出。开发构建有编译警告；该机沿用上轮仅用于隔离开发目录的 ICU 副本。Mac 只编译和无界面验证，未操作用户桌面。交互稿与实机图均在仓库外。尚未提交、安装、推送；真实登录、真实联网、真实负载、正式包和用户验收未完成。

以下各轮为当时的历史记录，不作为本轮多行配置与验收结论。

## 2026-12-14 恢复原版 Claude Code 设置 · Windows x64 物理机复核

本轮以四端统一前原生 Claude Code 设置为基准，替代之前按 HTML 重排的样式。保留左侧 Agent 和顶部四端切换，使用原单列通道、品牌图标、容量/用途徽标、地址和文字操作。原版四档折叠、展开顺序 Opus / Fable / Sonnet / Haiku、网页搜索、原位保存、对话压缩双选卡和预设弹窗恢复。其他端复用列表、分配控件和双选卡，不复制 Claude 的四档语义。没有重复型号列表，不恢复上下文优化。此次只改桌面展示与相应交互，未回滚会话和自动压缩运行时。

Windows 11 x64 物理机以独立样例目录先打开既有原版，再离线编译、打开本轮开发版；2880×1704 客户区。原版实拍通道、折叠与展开、搜索、压缩及独立配置。新版查看浅色及星月夜下四页，点开 Claude 新增、编辑，切换压缩模式，检查 Codex 展开与放弃。实机发现未保存圆点挤动右侧标签，几何测试复现 22px 位移，改为不占空间的圆点，重新编译并拍摄前后状态。定向桌面测试 86/86。构建时调试程序额外要求 icu.dll.dll，隔离目录使用本机签名有效的系统 ICU 副本启动，未改安装版或系统。验收结束后关闭 Windows 测试实例并移除临时任务。证据仅存在仓库外 Windows 原版对照目录。

测试使用合成配置，不代表实际登录、订阅额度、真实推理或正式安装包验收。Windows 上 Antigravity 的自定义窗口和独立压缩仍受既有平台限制；DSH 独立压缩仍需原有能力检查。以下历史界面与验收记录仅描述各轮当时状态。

## 功能范围

Claude Code、Antigravity、Codex、DSH 共享第三方供应商记录，分别保存模型分配。派活设置独立。四端顶层会话能管理已派出的任务，不允许执行者继续转派。切换模型前确认中断和未发送输入风险，独立任务不随主会话停止。不同端的登录、协议和可恢复条件不同，不满足条件时不得把切换标为成功。

## Antigravity 同会话

macOS 的 agy 1.5.30 受管 Gemini 网关与官方订阅共用原生目录和会话 ID。模型列表按型号声明窗口，地址和密钥按进程提供。同名型号窗口冲突时阻止覆盖。切换供应商使用码头底栏，原生 `/model` 不切换网关地址。新网关卡切回官方需要同目录中唯一可确认的官方型号与容量，以及有效登录。手动压缩仅限空闲会话，确认前提示历史接收方和费用，检查压缩结果后恢复原模型。空闲回合间的自动压缩使用已授权的指定模型；CLI 在任务中途自行触发的压缩仍可能使用当前模型。

## 2026-12-14 四端共用手动和自动压缩模型

设置 → Agent → 对话压缩：未指定时保留原生路径，设置后对新会话使用所选模型。压缩可能把已发送的历史、工具记录与附件交给另一供应商并计费。未新增预算控件。

- Claude Code 复用原生 manual/auto 标记分流；DSH 复用受管的 compaction-basic 策略。DSH 需先检查预设、模型及容量，不覆盖冲突策略。设置说明明确手动和自动共用。
- Codex：第三方 Responses 的主模型和摘要模型可分别选择，配置后才建立随进程存活的本地回环路由。明确标记为 compaction 的请求交给摘要端，正常对话和标题留在主端。摘要请求不继承主模型推理档位。拒绝重定向、空白或未完整结束的摘要，不自动换供应商。恢复时核对两个地址绑定，同一供应商原有可切换型号保留摘要配置。未支持 ChatGPT 官方订阅和 OpenAI 官方远程压缩。当前依赖 Codex 0.169.1 的请求标记和标准 Responses SSE 事件，不宣称其它版本或非标准响应兼容。
- Antigravity：之前仅手动的默认值须重新保存，未提交草稿和已有手动卡不自动获得权限。仅当前聚焦卡在显式 Stop、非继续执行、空闲状态及准确用量齐全后可发出一次请求。1.5.30 上实际输入量与模型窗口、可核实的压缩上限及摘要容量三者最小值的 90% 比较；不能只看底栏百分比。桌面检查输入法组合、历史、弹窗及切换状态，临时只读后回执。宿主再检查本轮输入、授权、来源、历史、容量及会话代次，确认后调用一次原生 /compact，再恢复同 ID 主模型。忙碌、草稿、待审批或状态不明时不启动；未确认成功则不自动补试。不是替换 CLI 内部全部压缩，也不保证后台卡触发。

### 本轮独立验证

macOS、隔离 HOME 与数据目录、本机回环模拟供应商。四组 142 项通过：配置 21，桌面 62，运行时 15，宿主与 GPUI 配对 44。编译有警告。原版 Codex 0.169.1 的 app-server 使用产品生成的路由及参数，手动和模拟用量自动触发均验证 A→B→A、原 ID、B 收到原回答、A 重开见 B 摘要；空摘要与错误由回环负例覆盖。首轮拒绝样本写入分片引发连接重置，改为组装完整请求一次写入后保留原断言通过。DSH 0.2.2-rc.1 原版引擎另测手动、自动和空白摘要，均检查主模型、尾段及冷回放。Claude 的两类请求标记、推理档位和失败处理使用隔离测试。

agy 自动用例使用合成会话事件与高用量信号、GPUI 实际生成回执，包含抢入草稿、撤销授权、检查点丢失和独立任务。原版 agy 1.5.30 使用本机假网关执行压缩及冷恢复；未将合成触发当作完整真实交互终端长会话。空白目录首次启动停在条款页，未代为确认。真实原生调试窗口选中并保存 Codex 独立型号与 low、Antigravity 独立型号，回读后将 Codex 改回跟随并确认另一端未变。未用真实账号、真实推理、Windows，未安装、提交或推送。

沿用下文隔离 gate，原版专项显式指定 MATOU_TEST_CODEX 为本机 Codex 原生二进制、MATOU_TEST_AGY 为 agy 和 MATOU_TEST_DESKTOP_BIN 为当前桌面测试文件名；仅限禁止外联的临时目录：

```sh
gate test -p matou-native-core --test provider_config_contract -- --test-threads=1
gate test -p matou-native-desktop --lib -- agent_settings provider_settings compaction_settings footer_models claude_role_assignments --test-threads=1
gate test -p matou-native-runtime --lib -- agy_auto codex_launch::compaction claude_request_gateway::tests::compaction_ official_oauth_routes_roles_search_and_both_compaction_modes agent_switch::tests --include-ignored --test-threads=1
gate test -p matou-native-runtime --test antigravity_wiring_contract -- agy_window_ model_switch_ supervisor_ shared_main_dsh stock_gateway managed_neon_effort --include-ignored --test-threads=1
```

## 2026-12-14 先前同会话验证（不含本轮自动触发）

- 配置契约 20/20，桌面设置与底栏 40/40。覆盖保存重开、冲突保护、配置写入中断恢复、切换取消与确认。宿主配对 38/38，覆盖恢复、回退及独立任务接管。桌面控件测试不等于正式应用视觉验收。
- 原版 agy 与本机模拟端共用模型列表，双卡分别回读 512000 和 128000。第一张卡切换型号、以 256000 窗口模型压缩后返回原模型，第二张卡保留自己的历史。窗口容量不保证单条消息不会被截断。
- 原四线程 18 项中出现的首次版本查询超时定位到新生成测试脚本首次执行前的延迟。改用固定入口后，实施和独立复核各连续五轮 18/18。Unix 状态查询同时修复输出堵塞和继承管道导致的超时回收问题。启动与就绪 13/13，异常探测 4/4。
- 真实 Google 订阅仅通过隔离目录和原版 CLI 验证。官方 Neon → 本机模拟网关 → 另一模拟型号执行 `/compact` → 官方 Neon，四次启动同一 ID，最终答出仅出现在压缩摘要里的随机码。两次官方推理，模拟端各一次。临时配置已恢复。

## 待验收

正式安装版、真实终端负载、Windows 模型调用及真实第三方计费仍未验收。此前七项与进程查询相关的回归未在限制环境外复核；未将精准测试视为全量回归。

## 2026-12-14 主会话 macOS 原生实机复核（运行 27–30）

在隔离 HOME、数据目录和工作区启动真实调试客户端与配套 runtime，仅允许本机回环，不读取真实账号。对照方案 B 四个 HTML 标签截图，依次检查空配置、双供应商样例、星月夜 1200×780、深色 980×675。前几轮发现的重复域名、Claude 行距与次序、删除误入编辑、共享表单过长、成功提示顶动内容均经返工并在开发版重看。滚到底时操作栏固定，压缩区可见。真实鼠标选择过窗口和压缩模型、跨页放弃，保存 256K 重启回读；最终构建四页再次截图，验证编辑名称后保存、成功提示出现与自动消失、引用删除拦截，Antigravity 512K 与指定压缩型号写入隔离配置。截图在仓库外验收目录。

差异：官方卡按真实能力显示管理入口。Antigravity、Codex 没有原型中的本机多账号选择器，DSH 不能在此直接切换配置；Claude 账号面板需具备相应会话，本次未操作真实登录。该轮 Codex 独立压缩尚未开放（现已开放受管第三方 Responses），DSH 需先检查支持。供应商实际连接保留地址、密钥和型号字段，非演示用模拟凭据。未实测完整预设切换、付费连接和所有异常状态。以下分轮记录中的待复核项为各轮交付当时状态。

## 2026-12-14 四端设置返工（运行 27）

基于 6a08631c 工作树，对照确认稿 index.html 方案 B。仅改桌面设置及其调用现有账号面板的入口。上文会话与推理证据来自之前轮次，本轮未启动真实客户端、登录、推理或操作任务。

### AC-01 页面与状态

- desktop/src/agent_settings.rs 的 agent_tabs、channel_list、agent_models 统一四端分段栏、官方首卡、共享卡片和分配/压缩分组。通道按连接来源和 ID 识别，不再另列型号列表。宽栏双列、窄栏单列。没有可选型号时保留控件与说明。未保存的端有圆点。
- desktop/src/claude_role_assignments.rs 的 render_panel 展开四档，提供一键全切弹窗、网页搜索和窗口入口。搜索指定通道后保留其额外可编辑项。窗口沿用通道配置，不能用一个值覆盖四档。既有订阅行因含重新登录、配额等操作单独占一行。
- Antigravity 主模型行含供应商/账号、型号、推理、窗口。官方窗口由 Google 管理，网关窗口按目录过滤。Codex 和 DSH 前三列同行，窗口另起一行。压缩三列常驻，当时 Codex 仅跟随原生，DSH 要求受管型号并通过原有预设检查，改变选择可要求重新检查。未支持的档位不可编辑。
- settings_shell.rs 负责固定操作栏、压缩和供应商弹窗。Claude 保存分配同时处理修改过的压缩，放弃恢复两份草稿。分配和压缩保留各自的写入、校验和回执，非原子事务，单项失败仍须查看错误及未保存状态。Claude 受管网关既有会话的档位可能在下一次请求生效，故没有套用其他端的仅新会话提示。

### AC-02 / AC-03 交互与差异

- 先新增共享连接，再在各端的铅笔弹窗内维护本端目录。型号单独保存，协议由端限定为 Messages、Gemini、Responses、OpenAI Completions，不做任意协议转换。删除保留二次确认，已保存、草稿及暂选来源引用均需保护。应用一键全切仅改四档草稿，保留搜索及压缩。
- workspace.rs、footer_claude_accounts.rs 仅复用现有账号入口。符合条件的 Claude 会话可打开本机账号面板，无可用会话显示原因。其余端没有接入同等的账号切换器，运行 27 的诊断与复制命令入口已由运行 28 的弹层内状态刷新替代。未执行命令，不将本机启动规则当成登录凭据或已登录状态。
- GPUI TestAppContext 使用合成回执，覆盖横栏同排、空态卡片、账号弹窗、全切取消、删除确认取消、草稿跨标签引用拦截、Codex 型号及窗口保存。另测 Claude 全切不提交、只改压缩时放弃或单独写入、目录编辑持久化与失败保留。真实账号面板、实际新增/删除完整点击流程、长列表滚动、各窗口尺寸、键盘焦点和双主题视觉待主会话实机验收，Windows 未验。
- 调试中发现 GPUI 旧帧范围仍可查询，改查当前状态和几何。删除测试曾漏送角色加载回执，全切测试曾漏填官方端点。已补齐合成夹具，保留未加载禁止删除和官方来源识别条件。

### AC-04 构建、复测和手动检查

在工作树根执行。运行 27 的本地调试产物和样例仅位于忽略的 target 目录，清理 target 后脚本及样例也会移除。每次启动生成新的 .ui.XXXXXX 隔离目录，脚本打印路径，分别传入 --data-root、--workspace、--shell-home 和 --shell /bin/sh。空 HOME，禁止外网，允许本机回环和 Unix 套接字。桌面从同目录使用配套 runtime。脚本已通过 zsh -n 和沙箱规则加载检查，按分工未运行 GUI。

```sh
apps/native/target/gate/r27/preview.zsh empty
apps/native/target/gate/r27/preview.zsh sample
```

样例由 ProviderConfigStore 写入 sample/provider-config.json，含本地多协议、待配置各一商，回环 19876、19877，无实际服务。sample-main 与 sample-mini 声明 512000、128000，后三端主模型默认 sample-main，窗口 128000。请先看空态，再看样例的已配置和待配置卡。切页后返回原草稿，分别放弃、保存，在同一进程关闭并重开设置核对。重新执行脚本会重置样例，不能据此判断持久化。

隔离验证命令如下。日志在本任务 logs/r27-test12（77 通过，481 未选）、r27-core（20 通过）、r27-build（开发构建完成，有编译警告）。桌面测试含内部函数测试，并非 77 项实机操作。

```sh
lab="$PWD/apps/native/target/gate"
bin="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin"
d="$lab/r27"
sb=$(sed -n '/^sb=/,/^done/p' "$d/preview.zsh"; echo 'print -r -- "$sb"')
sb=$(/bin/zsh -f -c "$sb")
gate() {
  env -i HOME="$d" TMPDIR="$PWD" PATH="$bin:/usr/bin:/bin:/usr/sbin:/sbin" CARGO_HOME="$lab/cargo" CARGO_PROFILE_DEV_OPT_LEVEL=0 sandbox-exec -p "$sb" cargo "$1" --offline --locked --manifest-path apps/native/Cargo.toml -j4 "${@:2}"
}
gate test -p matou-native-desktop --lib -- agent_settings provider_settings claude_role_assignments compaction_settings provider_model_preselection_tests provider_row_layout_tests official_context_picker_tests navigation_tests --test-threads=1
gate test -p matou-native-core --test provider_config_contract -- --test-threads=1
gate build -p matou-native-desktop -p matou-native-runtime
git diff --check
```

## 2026-12-14 实机反馈返工（运行 28）

对照方案 B 四端参考图、空白与样例实机截图，以及主会话补充的星月夜滚动图和暖色图。下列实机素材均为改前基准。改后按分工由主会话打开验证。

### AC-01 布局和滚动

- claude_role_assignments.rs 的 render_panel、row_element 按原角色索引 0、2、3、1 展示 Opus、Sonnet、Haiku、Fable。取消档位图标、重复域名和表头单独背景，保留账号异常、手填型号和重新登录。表头改用当前皮肤次级文字，原表头样式断言已按本次明确要求替换，保留窄屏判断。标准行按 30 像素控件、上下各 6 像素和 1 像素分隔线排列，列距 8。错误和手填时允许增高。
- settings_shell.rs 采用中性新增按钮和「对话压缩」分组。agent_settings.rs、compaction_settings.rs 与 Claude 档位选择共用名称消歧，重名附序号，绑定仍按来源和 ID。奇数末卡与同排占位使用相同尺寸，鼠标点击取消常驻焦点框，保留键盘焦点。
- 主会话确认原版可滚动，保留滚动逻辑。GPUI 合成窗口 1200×950 检查四档实际行距 42–44 和排列；缩至 1200×565 发送滚轮事件，内容向上移动超过 50 像素，底栏位置不变，跟随主模型的压缩三列同排无重叠，整卡在底栏上方。自定义压缩及窄屏换行待实机检查。

### AC-02 通道与账号

- agent_settings.rs 的 removal_dialog 独立于编辑器。存在设置引用时列出涉及端和用途，未加载或记录已变更时禁止确认，运行时仍有最终否决权。运行中会话等未投影给设置的引用不能预先逐一列出。后端拒绝时保留错误，不自动重试。GPUI 检查拦截、取消、Esc、每次确认只发一条删除命令，模拟首次拒绝，第二次明确确认后使用隔离配置存储删除。
- 新增直接进表单，预设仍可选。编辑按名称、本端目录和共享连接排列，取消与本端目录冲突的协议条。型号与连接仍各自保存。测试覆盖新增返回预设、编辑、失败保留输入、恢复再保存和重开不丢另一端目录。曾将型号区置于全部连接字段后，导致首屏编辑点击测试失败，已移至名称后，原断言通过。早期几何夹具未指定活动来源，被判为异常行，已补全合成活动来源，未移除异常提示。
- workspace.rs、footer_claude_accounts.rs 从已加载的本机账号状态读取当前 Claude 配置显示名，可复用原账号管理入口。未知身份明确标记，不从启动默认推定已登录。账号弹层就地刷新已有诊断，取消复制命令。Codex 诊断不返回账号列表，Antigravity、DSH 只查安装情况，不能在此替用户切换登录或原生配置。实际登录和账号管理未测。

### AC-03 调试版与复验

沿用上节隔离 gate 函数、桌面筛选命令和双目标 build 命令。运行 28 日志 logs/r28-testverify 共 78 项通过、481 项未选，logs/r28-dev 为离线调试构建，编译有警告。改动只涉及设置和所需账号显示接线。核心配置契约沿用运行 27 结果，本轮的目录修改、重开与删除测试另用了隔离存储。脚本和样例仍为 apps/native/target/gate/r27/preview.zsh 的 empty、sample 两种入口。未开 GUI、未接触真实账号或模型。待验收重点为暖色和星月夜的四端空态、奇数末卡、键鼠焦点、滚动到底、引用拦截、增改弹窗和可用 Claude 账号入口。

## 2026-12-14 运行 29 · 共享供应商弹窗

主会话已实机复核运行 28 的四端主界面、星月夜、滚动、引用删除和取消。本轮仅返工增改弹窗，依据方案 B 的 provider()、dialog() 和 new-add、new-edit 两张实机图。此前截图不能作为本轮视觉证据。

### AC-01 四端紧凑表单

- apps/native/desktop/src/settings_shell.rs 的 render_editor、render_form_body、render_api_fields 和 editor_form_footer 将共享表单宽度限制在 452px，保留名称、预设选择、API 基础地址、密钥、连接默认型号与获取模型。折叠「更多配置」中的 Claude 推荐、强度和窗口，旧 Codex 连接也可展开改强度。收起后隐藏控件退出 Tab 顺序。操作栏为取消和添加供应商或保存更改，删除仍在主页面通道卡。无默认切换。脏表单取消沿用放弃确认。
- apps/native/desktop/src/agent_settings.rs 的 catalog_editor 保留本端协议、引用和型号编辑。独立保存的型号操作会即时生效，取消连接表单不会撤销之前单独提交的型号操作。长目录、错误提示或小窗口允许内部滚动。
- tabs_keep_pending_source_and_only_save_the_selected_model 在 1200×950 GPUI 测试窗口中逐端点击新增与编辑。断言宽度、新增高度低于 580px、操作栏同排、取消无命令、折叠时无窗口卡、展开改为 512K 后折叠再打开仍为 512K、还原默认、旧 Codex 连接可展开调强度。编辑长列表及小屏下的实际视觉待主会话检查。

### AC-02 数据保护与开发版

- shared_form_save_keeps_collapsed_mappings_and_other_agent_models 从 Antigravity 页面编辑共享连接，仅改名称，点击保存后只发一条 SaveProvider。隔离 ProviderConfigStore 回读保留 ID、主型号、四个不同的推荐和强度、已有密钥状态与 Codex 目录。未碰窗口时不提交窗口覆盖。另有目录编辑失败重试及重开测试。
- 调试记录：最初把页面初始化的 CloseSubscriptionSettings 也计入点击命令，现分段检查。旧记录没有 effortMapping 时原保存逻辑会将空缺写为显式 follow，不承诺文件字节相同。保留原逻辑，显式四档按保存前后相等验收。
- 复用运行 27 的 gate 函数、桌面筛选命令及双目标构建命令。logs/r29-final 为 79 项通过、481 项未选，logs/r29-dev 为开发构建日志。沿用 apps/native/target/gate/r27/preview.zsh empty 和 sample。未开 GUI，未用真实账号、外网和模型。请主会话复核四端新增首屏、已有型号编辑、选填展开、取消和预设返回。

## 2026-12-14 运行 30 · Agent 页成功提示

主会话已验收上轮紧凑表单、选填项和保存重开。实机 cross.png 对比 vcodex.png 可见，供应商保存成功卡挤动通道及模型分组。本次只改此类反馈，未改其他页面或持久化。

- AC-01　desktop/src/settings_shell.rs 仅让错误详情进入原提示区。desktop/src/agent_settings.rs 在操作栏上方居中绘制不占位的成功提示，不注册焦点或点击。每条成功只消费一次，替换时取消旧计时，切换标签或离开页面清除。保留错误详情和关闭入口。
- 隔离 GPUI 用例 agent_success_toast_keeps_geometry_focus_and_newer_feedback 在 Codex 页模拟改名保存与配置刷新，逐次比较标签、新增按钮、供应商卡、模型分配、压缩和操作栏的完整矩形，显示前后及到期均相同。间隔 1200ms 连发相同提示，第二条 2399ms 可见，2400ms 清除。错误 3000ms 后仍可读并可点击关闭。首次焦点检查失败，调整为页面加载后建立焦点基线，主动点击关闭错误后重新建立，保留成功提示全过程焦点断言。删除用例另验删除回执文案。日志 logs/r30-focus、logs/r30-check。
- AC-02　使用运行 27 的隔离 gate 函数。下列回归 28 项通过，533 项未选。离线调试构建成功，有编译警告，见 logs/r30-dev。沿用 apps/native/target/gate/r27/preview.zsh sample，主会话待实机复核真实键入改名后的位置和消退。未开 GUI、未接触真实账号。

```sh
gate test -p matou-native-desktop --lib -- agent_settings provider_settings provider_row_layout_tests --test-threads=1
gate build -p matou-native-desktop -p matou-native-runtime
```
