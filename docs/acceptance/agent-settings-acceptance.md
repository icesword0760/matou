# 四端 Agent 设置与会话恢复验收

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

正式安装版、真实终端负载、Windows、真实第三方模型与计费仍未验收。此前七项与进程查询相关的回归未在限制环境外复核；未将精准测试视为全量回归。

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
