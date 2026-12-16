# macOS 四卡隔离窗口 · 首轮无头验收

2026-12-13，集成树 5220f291 加原有 198 项，macOS arm64，任务 mt-cmp-isolated-window-1213。

**无头预检通过。前台仍锁定。** 没有创建系统窗口、操作其他应用、截图、访问真实剪贴板、选择或拖入真实文件、登录、调用线上模型、安装或发布。仅检查测试平台内的合成操作。四家共用一个本轮私有运行时。

## 复测与启动边界

从本树根目录使用系统 Python。已有验收产物直接用第二条命令。无参数与 --check 等价。

```sh
tool=apps/native/desktop/tests/mt-cmp-fourcards-1213/isolated.py
/usr/bin/python3 -I "$tool" --check
```

仅在没有同名生成目录的干净现场执行一次 `/usr/bin/python3 -I "$tool" --build`。脚本拒绝覆盖已有目录。需要本次固定的源码、arm64 静态库、已缓存的 Rust 工具链与依赖、Node。本次先补齐 Cargo 显式测试源及 debug 库引用的 dag_window_probe.rs，再分阶段执行脚本同一组构建函数，未另做全新目录的第二次冷构建。debug 引用的探针未运行。首次不完整副本留在忽略目录 target/m4-isolated，入口只认下方 v2 路径。

**仅供后续核验的命令**为 `/usr/bin/python3 -I "$tool" --gui`。本轮未调用这个入口。当前版本即使显式请求也会在 main 的 GUI sealed 检查处退出，不会进入 Application::new。没有环境变量可以解锁。不要直接启动二进制。要进入下一轮，须先单独审查 WindowServer、输入服务及系统隐式拖放、剪贴板通路，保证只接收获准的本窗口合成事件，重新构建和复核拒绝测试，获得单独前台授权。当前策略未授予任何 Mach 服务。现有无头证据不能证明 AppKit 能正常启动或接入这些服务后仍然隔离。

前台代码设计为用本窗口关闭按钮退出，180 秒到期或桥接异常也请求退出，应用退出回调等待 supervisor。计时器依赖事件循环，未验证卡死、强杀、断电或前台退出。没有全局键鼠、外部截图或跨窗口控制。1280 × 800 为测试宿主初始尺寸，四列等分，仅增加提供方及「离线模拟」标记。布局、美观、焦点、滚动、动画、输入性能及窗口可用性均待实机验收。

## 证据

生成根为 `apps/native/target/m4-isolated-v2/`。查看其中的 `changes.diff`、`manifest.json`、`desktop/examples/isolated_window.rs`。构建产物在该根的 `target/debug/examples/isolated_window` 和 `target/debug/matou-native-runtime`。日志位于本机 `~/.claude/agent-foreman/runs/mt-cmp-isolated-window-1213/logs/`。

| 契约 | 实际结果 | 回读 |
| --- | --- | --- |
| AC01 | 590 份固定输入，独立普通文件副本 591 份，10 处改动加 1 份宿主。两份可执行文件均为 arm64 Mach-O。原树代码、vendor、原脚本未改。实际挂载 ConversationWiring 和四个 ConversationView，离线目录逐卡回到视图，2080 × 920 测试平台绘制一帧。 | rebuild、audit-final、check，生成宿主 mount、headless、foreground |
| AC02 | Node、宿主、运行时分别替换成软链接及合成内容，六次均在执行前拒绝。搜索框内输入 fixture 并全选，依次执行复制、剪切、粘贴，内容不变，再输入 z 只剩 z，证明选区仍在。未触碰真实剪贴板。选文件、外部打开和拖入仅静态核验。 | check、changes.diff、脚本 generated 和 verify_stage |
| AC03 | 关闭预览或禁外发标记、混入单卡设置、非空 HOME 均以对应原因拒绝。未列入白名单的合成文件在沙箱前可读，进入后宿主和运行时均收到 PermissionDenied。最终 PID 10838，generation 1，四卡目录掩码 15，模拟操作计数按 Claude、Codex、DSH、Antigravity 为 3、6、1、2，正文均 0。结束 PID 0，supervisor joined，/tmp/m4jBhzvM 已清理。 | check、生成宿主 verify_sandbox、POLICY、运行时 main |
| AC04 | 原 preview.sh --check 在未裁剪副本通过。原脚本内置的旧预检参数负例仍返回 only --check, GUI disabled。PID 1178，四份正文为零，supervisor joined，两处短目录清理。未运行新宿主 --gui，未复跑原长流程发送、审批、重连及 Windows 回归。 | baseline3、audit-final |

## 隔离是怎样生效的

- 独立脚本以完整输入摘要锁定行范围，单处模板替换核对命中数，拒绝越界路径与链接。运行前重建预期源码并逐文件比对，核对脚本、原件、生成物、宿主、Node 和运行时摘要，再复核私有目录实际待执行文件。信任审过的脚本、本地工具链和构建清单，不抵御同时篡改验证器和清单的同用户攻击。构建用清空后列出的环境、禁网沙箱及 Cargo --offline --locked -j2。运行环境仅放固定模拟标记、轮次及私有 HOME、TMPDIR、PATH。
- 仅裁剪副本。GPUI mac/platform.rs 移除系统剪贴板初始化、辅助读写、菜单剪切复制粘贴、文件面板、凭据、URL 注册与打开、系统打开、定位及重启。mac/window.rs 去掉外部拖入注册、回调和数据读取。两处类注册延至创建 MacPlatform。桌面 terminal_input 禁直读，rename_input 的三种快捷键不改选区，覆盖草稿和技能搜索。copy.rs 不写剪贴板，materials.rs 和 conversation_materials.rs 停用选择、拖入和托盘粘贴。另关 skin_settings 原生面板及 system_notifications 外部打开。运行时要求固定四组路径参数和原私有守卫，不接受其它启动模式。
- 初试从进程外直接套默认拒绝策略会 SIGABRT，叠加两层沙箱时系统拒绝第二次初始化。最终使用原预检的系统 sandbox_init 方式。动态加载和私有路径、合成文件预检先发生，随后在运行时、视图和 GPUI 应用初始化前强制安装内嵌策略，安装或合成拒读验证失败即退出。没有进程加载前全程沙箱的证明。旧预检使用其原有策略，独立于新宿主。
- 默认拒绝。为匿名管道保留读权限后，拒绝具名绝对路径，再单列系统库、时区、必要设备、私有目录及固定模拟夹具。Node 解析夹具只增加各级父目录元数据权限。仅私有 h、t 和空设备可写，仅允许运行时、Node 和 /usr/bin/true 空占位执行，仅保留私有根下 Unix socket。没有放行互联网、账号或剪贴板服务。未使用真实网络、用户资料或系统服务做探测。合成拒读结果只证明该文件在父子进程被拦，其余边界由策略与代码审查支持。

## 第二轮 · 仅验证分离的显示权限，未开放前台

macOS 15.7.4 (24G517)，本轮只在独立无头核查进程验证一个候选服务。v2 脚本、模板、清单和产物不变。下面的检查不创建 AppKit 或 GPUI 应用，不连接候选服务，不查询真实窗口、账号、剪贴板、网络或用户文件。

```sh
/usr/bin/python3 -I apps/native/desktop/tests/mt-cmp-fourcards-1213/v3/check.py --check
```

### AC01–04 回读

发起方已独立复跑上一轮 v2。此次复用该结果并重新比对 590 份固定输入、生成副本、脚本与实际产物清单。宿主 SHA-256 仍为 9db225ef8ccf785af1fd28b1782a5980894037f125fb2ec1504a4affc26e8ff2。原负例、正文零发和四卡结果属于 v2。本轮新编译的是无头 C 探针，没有重新构建或启动 GPUI。原有 198 项及首轮工具未改。

### AC05 权限判断

证据在任务日志 v3-verified 和 v3-host-audit。探针由本机 clang 禁网构建，仅链接系统库，每次使用新的私有目录并复核暂存摘要。通过 sandbox-exec 分别启动，未叠加沙箱。权限判断只针对自身 PID。系统 SDK 未公开 sandbox_check 过滤器定义，先在独立对照策略核验两个合成名分别返回 0 和 1。结果只适用于本机本次策略。

| 角色 | 允许范围与依据 | 实测 |
|---|---|---|
| 显示候选 | 唯一 Mach 例外为精确的 com.apple.windowserver.active。本机 /System/Library/LaunchDaemons/com.apple.WindowServer.plist 第 19–26 行列出服务归属，/System/Library/Sandbox/Profiles/application.sb 第 678–680 行分别列出拖放、窗口管理与该服务。没有导入整份系统策略。 | PID 22708 查询该名返回 0，相似后缀和另一个非 active 名均为 1。禁 fork，Node 和 runtime 路径的执行判断均为 1。 |
| 运行时及继承 | 原 v2 profile 只替换私有根路径，不增加 Mach 权限。 | 探针 PID 22709 和 fork 子进程 22717 对 active 均返回 1。证明策略继承，未冒充真实模拟端已在新架构启动。 |
| 共同拒绝 | application.sb 第 560、631、670、678 行分别涉及客户端、剪贴板、输入服务和拖放。字体候选见 /usr/share/sandbox/com.apple.USBAgent.sb 第 59 行。均未放行。 | policy.c 中 11 个对照名均拒绝，含剪贴板、拖放、账号、安全、字体和外部打开相关名称。网络入站、出站无过滤查询返回 1，已存在的合成文件读写均被拒绝。运行时仍保留私有 Unix socket。临时目录已清理。 |

显示候选仅放行自身执行路径、系统动态库与基础设备、必要路径元数据、sysctl 读取和匿名管道，具名路径沿用先拒绝再列单项的规则。没有用户目录、夹具、私有数据写入或网络例外。自执行的 process-exec 无路径及自身路径查询曾返回 -1，不能据此判断，正例使用 sandbox-exec 成功执行该探针，两个禁止路径仍要求明确返回 1。探针摘要为 3d0b73d8dad6eaace17e2619ccf56f69d89c05b0c21f62f6bedd0ac40c7a1c13。上述结果不能证明该策略足够初始化 AppKit、Metal 或字体。

### 为什么仍拒绝启动

1. 本机 SDK usr/include/sandbox.h 第 23–26 行明确已有沙箱时再次初始化失败。v2 的 desktop/src/runtime_bridge.rs 第 617–624 行从宿主 spawn 子进程。直接给宿主显示权限会让子进程继承，当前候选又禁止 fork。两份独立探针无法代替两端真实握手。
2. 本机 SDK CoreGraphics.framework/Headers/CGWindow.h 第 138–177 行描述会话窗口列表能力。仅授权服务名无法证明调用范围。已查 v2 实际二进制及副本，未发现 CGWindowList、CGEventPost、CGEventTap 或截图相关的被查直接导入。CGGetActiveDisplayList 枚举显示器。mac/window.rs 第 848–881 行的 mainWindow 和 orderedWindows 属于本应用，未见宿主主动枚举其他应用窗口。mac/platform.rs 第 525–538 行仍有隐藏和恢复其他应用的方法，二进制含对应选择器，未见四卡宿主调用。更直接的路径是 gpui/src/window.rs 第 1001–1003 行创建窗口时读取鼠标位置、修饰键及大写锁定状态，mac/window.rs 第 1053 行起使用窗口相对位置和系统当前键状态。不能将这条路径称作完全合成输入。以上都只做静态检查。
3. v2 启动器只认无头输出，尚无双进程异常回收和实窗首帧证据。因此保留 GUI sealed。没有可交给主会话执行的前台命令。上一节的 --gui 仅为封锁入口说明。未实测菜单、取消、焦点、关窗、超时和启动失败回收。

### 下一步的最小改动

保留运行时父子关系。将已有桥和运行时留在无 Mach 的独立无头进程，仍由桥启动运行时并核对父 PID。受信启动器先建两根单向匿名管道，独立启动已施加原策略的桥进程，等父子拒读、服务拒绝、四卡就绪后，再以单服务策略启动显示宿主。双方只继承需要的管道端，启动器关闭多余端。显示端先自检，再创建应用。仅在生成副本用既有 RuntimeSender 和按卡更新接口适配管道，只收固定轮次、卡 ID 和允许的合成事件，不转发任意命令或路径。裁去隐藏其他应用、无用窗口枚举与实时全局键状态读取，保留本窗口关闭，用本窗口 dispatch_event 验证固定菜单路径。先用无头显示替身验证任一端失败、断管和超时时另一端退出，监督器等待两端及模拟端回收，残留即失败。独立记录窗口创建、首帧、四卡目录、菜单取消及焦点、关闭和回收计数。通过后才交付单一显式入口。

本机证据尚未表明必须换独立图形会话。当前缺口是进程分离、输入裁剪与异常回收。若单项服务不足，保持关闭，不能自动追加权限。

## 第三轮 · v4 独立只读窗口

**以本节为当前入口。前两轮仍可复测。** macOS 15.7.4 arm64，实际后台和实际显示程序的无头路径通过。本轮未运行前台。预览能查看真实模拟目录、打开和取消菜单，标记「离线模拟 · 只读不派发」。不提供写入、发送或设置生效验收。

从集成树根目录复测，默认等同 --check。

```sh
/usr/bin/python3 -I apps/native/desktop/tests/mt-cmp-fourcards-1213/v4/preview.py --check
```

仅供主会话审核后手动启动的唯一命令如下。请勿直接执行生成的二进制。

```sh
/usr/bin/python3 -I apps/native/desktop/tests/mt-cmp-fourcards-1213/v4/preview.py --gui
```

每次先完成全部无头门禁，再复核摘要。随后才允许同一实际显示程序在相同策略下创建窗口。等待窗口内自动打开加号菜单并按 Esc，再手动查看。点击窗口关闭按钮退出，或等待 180 秒自动关窗。启动器限制前台进程最长 210 秒。窗口创建、平台提交首帧、四卡目录、菜单开关、焦点、关闭分别要求 created=1、present=1、cards=4 catalogs=4、menu=1 cancel=1、focus=1、closed=1。自动关闭另打印 timeout=1。缺标记或异常退出均失败，不自动重试或扩大权限。首帧标记仅表示 GPUI 已向平台提交绘制，实际可见性、美观、键鼠、性能、焦点及两种关闭仍待实机验收。若单一服务无法满足 AppKit 或 Metal，保持失败。

### 实测与边界

| 契约 | 证据 |
|---|---|
| AC01 | v4/preview.py、guard.rs.in、display.rs.in。独立 apps/native/target/m4-split 下 590 份固定输入生成 592 份，changes.diff 为 11 处副本修改和两个示例。manifest.json 记录输入、生成物、脚本、Node 和三个 arm64 二进制摘要。额外预热 --lib 暴露测试字段条件问题，已修正，未单独重跑预热。最终按脚本内函数分段完成 --offline --locked -j2 构建，未再冷建。仅在没有 m4-split 的同版本现场用 --build，保留 v2 构建供 v3 比对。 |
| AC02 | 四个暂存文件各测软链接和内容替换，8 次拒绝。保留旧裁剪，另裁去应用窗口排序、隐藏和恢复其他应用、全局键状态与事件流外鼠标读取。静态检查显示端未发现所查窗口列表、事件注入、剪贴板及拖入入口，CGGetActiveDisplayList 是显示器查询。合成搜索框复制剪切粘贴保留选区。未操作真实系统能力。 |
| AC03 | 运行时缺标记、桥端四种错误配置共 5 个负例。桥 43932 与运行时 43933 均 display=false。四家操作数 3、6、1、2，正文全零，PID 归零并等待 supervisor。 |
| AC04 | 原 v2、v3 未变，复用旧预检证据。v4 实际显示程序 43987 的 TestWindow 绘制四卡，以加号实际中心派发本窗口事件，菜单出现、Esc 关闭、唯一输入焦点各 1。首次取消检查失败，查明复用画面未清除 debug_bounds，在副本清理旧坐标后原断言通过。未跑实窗。 |
| AC05 | 启动器先复测 v3。桥与显示分别从 sandbox-exec 启动，单次独立沙箱，只有显示可查询 active。三个实际程序各检查 12 个服务、网络及合成文件读写。显示禁止 fork。缺 active、空管、截断、超长、错轮次、错卡 ID、错提供方共 7 次拒绝。另保持管道打开不写入，2 秒后回收 43951。共 15 个独立进程组确认消失，两个临时根已清理。未模拟断电或强杀启动器。 |
| AC06 | 上述显式命令已提供，前台路径仅编译与审查，未执行。 |

两个程序由同一启动器顺序运行。后台真实桥仍为私有运行时的父进程，策略只补自身可执行文件路径以便外层启动，不增加 Mach 服务。完成回收后，启动器以两段匿名管道转交一份最多 65536 字节的快照。固定轮次、四个顺序一致的 UUID，每卡仅就绪状态、菜单、发现目录三项。显示端核对提供方及目录作用域，用 ConversationWiring 挂载 ConversationView，所有发送回调返回失败。显示端没有后台回传通道，无头和前台使用同一份快照。信任本机工具链、已审核启动器和清单。未获取系统截图或操作其他应用。

本机任务 logs 下查 v4-build-final、v4-static、v4-stale-bounds、v4-check。最终显示程序 SHA-256 为 ccda55dd33ba06e980df69fffa40a71592c69962c7fe7f2db587b810a19aeff6。

## 第四轮 · v4 首次前台未通过，暂停重复启动

**第三轮的手动入口已由主会话执行一次，未取得窗口创建或显示成功证据。请勿按第三轮说明在当前会话重复启动。** 本轮只复核该次日志、构建副本及本机 SDK 和系统样本。未连接服务、枚举窗口或读取个人资料，未改策略或系统设置。

### AC06 能确定失败在哪里吗

- 主会话原始日志 `.superpowers/sdd/composer-fourcards-1213/split-gui.log` SHA-256 为 fe771d489fa8a90ad577a2341fbd9c3e5769fd38210b70d17f809618cbb7deb3。126–130 行的菜单、取消、焦点与四卡属于无头 PID 46016。132–144 行才是前台 PID 46018 的结果。输出来自缓冲管道，启动器先打印 reaped，再打印已收集的子进程输出。
- 46018 的策略检查已通过。134 行 HIServices 连接失效，随后有多次无效回复，140 行工作区应用通知调度报告 _LSModifyNotification 未返回 noErr。日志没有具体返回值、拒绝原因、堆栈或终止信号。两条错误相隔约 40 毫秒，不能由先后顺序推断因果。没有 created=1 或 present=1，不能把日志缺失推成 open_window 确定没有被调用。启动器状态 1 来自主会话记录，不能当作显示进程退出码。两个临时根均已清理。
- 实际 v4 生成根 apps/native/target/m4-split。desktop/examples/card_display.rs:397–420 先查策略、标准输入类型和参数，再接收快照。341–355 依次构造 Application、挂资源、run、进入回调、挂载四卡、计算窗口位置、open_window 成功后才输出 created。379 行 present 另需观察到平台提交。策略之后、创建成功标记之前没有细分计数。
- vendor/gpui/src/app.rs:132–141、174–186 及 platform/mac/platform.rs:182–202、456–477、806–843 显示，构造平台时初始化类、文本系统与键盘布局，run 时获取 NSApplication 并进入系统事件循环，did_finish_launching 才调用宿主回调。这里显式监听的是默认 NSNotificationCenter 的键盘布局变化，日志报错的是 NSWorkspaceNotificationCenter。未找到本宿主直接调用 _LSModifyNotification 的证据。不能判定卡在构造、系统事件循环还是开窗内部。

### 本机依据与安全边界

以下头文件相对本机 MacOSX.sdk/System/Library/Frameworks，系统样本相对 /System/Library/Sandbox/Profiles。

| 依据 | 可支持的结论 |
|---|---|
| AppKit.framework/Headers/NSApplication.h:193、252–253、632，NSWorkspace.h:33–40、283–291 | 应用启动、工作区应用通知和打开 URL 是不同 API。应用通知可包含相关应用对象，不能假定只含本窗口消息。 |
| CoreServices.framework/Frameworks/LaunchServices.framework/Headers/LSInfo.h:237–264、LSOpen.h:86–119 | LSRegisterURL 用于登记应用处理文档或 URL 的声明，LSOpenCFURLRef 请求打开 URL。日志不证明需要登记应用、安装或外部打开。公开头文件没有查到该私有通知函数的服务授权契约。 |
| ApplicationServices.framework/Frameworks/HIServices.framework/Headers/HIServices.h:38–50 | 框架包含进程、剪贴板和辅助功能 API。不等于同名 XPC 服务必然拥有或仅提供其中任何一项。 |
| container.sb:13、20–43，com.apple.WindowManager.sb:197–198，com.apple.RAQL-Inline-Service.sb:20–35，application.sb:27、631 | 系统样本分别列出 lsopen、文件面板、HIServices 和剪贴板。不同组件对同名服务还采用不同匹配方式。这些是各自的权限组合，不能推断当前应用的最小授权。 |

现有证据只能确定应用通知调度出现错误，无法证明放行某个服务是必要且充分的修复。保留唯一显示服务，不额外开放 HIServices、LaunchServices、lsopen、文件面板或系统通知。若需下一次前台定位，建议使用无个人账号、无主机共享剪贴板、文件夹和拖放、无网络的专用 macOS 图形环境，保留原沙箱与真实进程门禁。专用环境降低暴露风险，不能保证修复启动，也不自动授权放宽策略。

### v5 独立诊断与无头复测

主会话选定 B。保留 v4 文件和首次失败记录。v5 位于 apps/native/desktop/tests/mt-cmp-fourcards-1213/v5。下列命令只做无头复测，默认参数等价。

```sh
/usr/bin/python3 -I apps/native/desktop/tests/mt-cmp-fourcards-1213/v5/diagnose.py --check
```

- AC01 以 v4 清单 SHA-256 88ffa515a42a2bc9c562583d494a842eb8ede4efa36b36b7c00c9b0e2f8c0871 为基准，复核原脚本、裁剪副本和产物。仅在 apps/native/target/m4-diagnostic-v5 编译显示程序。使用 v4 Cargo 指纹定位六个直接依赖，离线 rustc 链接，无 Cargo 依赖变更。v5/manifest.json 固定诊断脚本、生成源与显示程序摘要。构建入口 --build 要求全新目录，依赖原 v4 构建缓存，摘要漂移拒绝运行。初次编译的 m4-diagnostic 未用于验收，最终版把取消标志移到焦点断言之前。
- AC02–03 原 v4 的两套策略、快照、负例及成功条件原样复用。v5/check.txt 第 1–27 行记录 v3 复核、4 个产物各 2 个拒绝、运行时缺标志拒绝、桥 4 个配置拒绝及正常退出。正常桥需两个无显示策略检查、四卡正文发送均为零、私有运行时停止并完成等待。第 28–54 行缺显示例外时无通过标志，空管道、截断、超长、错轮次、错卡、错提供方均仅通过策略，退出码 1。
- AC04–05 第 55–70 行，阻塞管道超时前收到 policy_ok，终止信号 15，无正常退出码。正常显示进程通过策略、快照、打开菜单、取消、单卡焦点和无头绘制检查，四卡四目录、零派发。共 15 组确认退出，两个私有根删除，启动器退出 0。初次调试中桥退出 0 后进程组查询曾返回 PermissionError，该次未通过，不能追认已回收。最终版给后代短暂退出时间并对查询权限错误限时重查，只有进程组不存在才通过，未改策略。
- AC06 在显示程序内逐条刷新标准错误，启动器独立读取并只转发白名单阶段，原始输出仅供内部判定。按 role 和 mode 分辨无头与前台。仅 window 分支的 snapshot_ok → app_begin → app_ready → run_begin → run_callback → board_ready → window_begin → window_created → present_observed → menu_open → cancel_ok → focus_ok 可用于前台定位。present_observed 表示轮询观察到 GPUI 已提交绘制，无法证明用户实际看到首帧。窗口关闭记录 closed，180 秒自动退出路径另记 timer_exit，运行循环若返回则记 run_returned。启动器 210 秒超时回收。正常退出码和终止信号分列，launcher_exit 单列。本轮未执行前台，未验证上述窗口阶段或实窗关闭。
- 后续仅由主会话在前述专用离线图形环境核验产物、数据隔离及无头结果后，才考虑将同一入口的参数换为 `--gui`，使用本窗口关闭按钮或等待自动退出。环境条件由主会话核实，脚本不会识别宿主是否专用。不得在当前桌面重试。若启动仍失败，保留最后阶段及退出状态，不根据日志服务名开权限。
