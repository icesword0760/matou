# 审批卡对照验收

2026-12-13，集成树 5220f291 及已有未提交改动。macOS GPUI 无头布局，单位为逻辑像素。没有操作 Windows、正式应用或真实会话。坐标能证明位置和可见范围，不能证明 Windows 字形、色差或鼠标悬停效果。

## AC01 · 结构与样式

参考包 dsh-client-ui-approval 的 src/client/ApprovalCard.tsx:60–88、ApprovalPanel.module.css 和 locales.ts:5–11。该版本 locale/zh.json 只有包说明。历史视觉审阅第 5 项没有待审批样本。下表行号对应 apps/native/desktop/src/conversation_cards.rs。

| 部位 | 参考 CSS | 原生实现与验证 |
| --- | --- | --- |
| .strip 20 | 13/18，上下 10、左右 16，间隔 8，警示色浅底 | 742–779，warning_surface / warning，6×6 同色圆点加“等待审批”，常规高度 38 |
| .body 31 | 上 12、左右 16、下 0，纵向间隔 6，正文限高滚动 | 487–519、781–790，沿用原生正文滚动区 |
| .headline 41 | 15/24、500、主文字色 | 498–507，“需要你的批准”，MEDIUM，实测高 24 |
| .description 191 | 13/20、次级色 | 415–423、508–519，待审批不生成此行，提交中与失败时恢复，高 20 |
| .command 155 | 等宽 13/20、三级色、break-all | 536–543、820 起，工具 · 参数，Windows Consolas、macOS Menlo，未知键沿用项数摘要。GPUI 在连续长串超宽时按字形断开（vendor/gpui/src/text_system/line_layout.rs:184–201），混排断点未与浏览器逐字比对 |
| .actionRow 163 | 右对齐，间隔 8，上下 14、左右 16 | 487、561–601、791–798，窄卡按拒绝和允许两组折行。按任务要求两项拒绝使用 danger 描边，参考 .reject:171 单列悬停态 |
| Button 80–88 | 拒绝、允许一次、可选的始终允许，最后一个允许项为主按钮 | 430–464、561–601，保留原始下标、事件 ID、焦点与文案映射。仅一个允许项时它是主按钮 |

相对三键参考，唯一有意增加的操作为“拒绝并结束回合”（Cancel），位于拒绝之后。按开工答复，授权期限以提供方为准。Codex 的 acceptForSession 显示“本次会话内允许”，占主按钮位置。原文为“始终允许”时才显示该文案。未新增权限。沿用 5220f291 的矮窗例外，空间不足时隐藏待审批标题，紧凑条省去上下内边距。

## AC02 · 首轮坐标（320、360 的 3+1 排列未通过，最新结果见文末）

同一运行命令样本 echo ok，视口高 540。改前在原组件加无头定位标记，未改布局。300、320、360 宽的条左边均为 33，内容左边为 49。改前条顶 140、无圆点，标题顶 190，重复状态顶 220，工具与参数顶 246、272。改后条顶 192，圆点 (49,208)，标题顶 242，详情顶 272，无重复行，底部操作区位置不变，正文节省 52。

按钮按屏幕从左到右列出左边坐标。第一排 y=306，第二排 y=350，按钮高 36。拒绝、结束回合、一次、会话四键宽分别为 43、85、60、85。

| 视口宽 | 改前第一排 / 第二排 | 改后第一排 / 第二排 | 内容右界 |
| --- | --- | --- | --- |
| 300 | 一次 98、会话 166 / 拒绝 115、结束 166 | 拒绝 115、结束 166 / 一次 98、会话 166 | 251 |
| 320 | 一次 67、会话 135、拒绝 228 / 结束 186 | 拒绝 67、结束 118、一次 211 / 会话 186 | 271 |
| 360 | 一次 107、会话 175、拒绝 268 / 结束 226 | 拒绝 107、结束 158、一次 251 / 会话 226 | 311 |

952×480 和 952×452 工作区中，短路径改前后正文都是 (303,147,391,36)，首行 (319,159,359,20)，操作区 (303,183,391,64)，草稿顶 300.5。改前需滚动才能看完目标，改后同一行完整可读。首次沿用旧滚动断言时，8 次滚轮使外层横移 192。按答复 #2 保留 conversation_view.rs:664 的既有规则，只在正文溢出时接管滚轮。短路径检查最大滚动量为零。另用 example.txt 连写 20 次，正文内容高 120，视口分别高 45 和 36，实测可读首尾，操作区和外层卡片不动。问题卡仍按原断言验证。

## AC03 · 行为

桌面库 conversation_cards::tests 下 8 项通过。

- narrow_approval_card_wraps_all_four_buttons_within_card_width 验证三宽坐标及四个真实控件的模拟点击。每次点击后在提交状态再次点同键，记录依次仅增加 once、session、deny、Cancel 各一条。回送失败后显示 20 高说明，测试把上次提交时间回拨 500ms，下一次可操作。没有计量真实等待时间。
- conversation_cards_keep_approval_actions_stable_and_send_exactly_once 覆盖编辑参数、重复提交和过期。approval_copy_is_localized_without_rewriting_provider_specific_labels 与 tool_summary_hides_internal_keys_and_details_are_pretty_printed 覆盖映射与参数摘要。
- request_keyboard_activation_and_safe_focus_skip_allow_by_default 验证 Enter、Space 键判断及安全焦点。conversation_cards_escape_closes_parameter_editor_and_restores_focus_without_sending 模拟 Esc 收起并恢复焦点。typed_menu_escape_ime_and_late_confirmation_do_not_submit_new_text、focus_undo_preedit_and_switch 与输入控件 IME 测试通过。审批编辑器组合输入期间的 Esc 保护代码未改，未单独用实体输入法验证。
- conversation_cards_require_each_answer_and_preserve_provider_ids、long_question_scrolls_only_the_body_and_keeps_submit_and_cancel_visible 及 workspace_card_focus_tests.rs:3171 的矮窗问题分支通过。approval_during_menu 在 300、360、952 宽保留两卡草稿，点击拒绝后仅原卡发出拒绝。

## AC04 · 复跑与缺口

在仓库根运行，构建缓存使用本机已有 Cargo、Rustup 目录。无外网、无真实服务。证据目录为 .superpowers/sdd/composer-fourcards-1213/，文件前缀 approval-parity-。

```sh
w=$(mktemp -d /tmp/mcp.XXXXXX)
mkdir "$w/home" "$w/tmp"
check_approval_desktop() {
  env -i HOME="$w/home" TMPDIR="$w/tmp/" LANG=en_US.UTF-8 \
    CARGO_HOME="$HOME/.cargo" RUSTUP_HOME="$HOME/.rustup" \
    PATH="$(dirname "$(command -v cargo)"):/opt/homebrew/bin:/usr/bin:/bin" \
    MATOU_DISABLE_LIVE_EGRESS=1 /usr/bin/sandbox-exec -p '(version 1)(allow default)(deny network*)' \
    cargo test --manifest-path apps/native/Cargo.toml --offline --locked -j2 \
      -p matou-native-desktop --features conversation-fake --lib -- "$@" --test-threads=1 --nocapture
}
check_approval_desktop
check_approval_desktop 'conversation_view::composer::tests::ux_tests::' --include-ignored
bash .superpowers/sdd/composer-fourcards-1213/windows-test-link.sh -p matou-native-desktop --features conversation-fake --lib
```

- baseline.log 记录改前坐标与时间线失败，targeted.log 记录第一次改后短路径滚轮差异。desktop.log 记录最终无头坐标。桌面全套 698 通过、6 失败、8 忽略。ux.log 含两项单独计时，17/17 通过。
- ipc.log 对其中 5 项使用短临时目录 /tmp/XXXXXX，仍禁外网，仅放行本机 Unix socket，私有桌面通信恢复 1 项。其余 4 项 supervisor 测试仍报 Operation not permitted，分别涉及关机、启动退避、旧输入与只读导出。它们均调用 runtime_bridge.rs:1073 的子进程归属检查，同一沙箱直接启动 /bin/ps 即失败（ps-check.log）。旧 desktop-full-macos.y0v1NY 也有这 4 项失败，未取消隔离或绕过归属检查。
- conversation_workspace_paints_messages_and_tool_above_first_approval 在 workspace.rs:29558 改前后均失败。第三条时间线在审批出现前后都取不到坐标。审批占高从 280 减至 228，上方可用高度从 295 增至 347。未改动该范围外用例。桌面全套仍未全绿。
- windows.log 与 link.Ij9rl0 记录 MSVC 测试链接成功，file 回读 matou_native_desktop-67b2f423e7275fb7.exe 为 PE32+ x86-64。未在 Windows 运行。最终仍需在用户实机核对字体、颜色、按钮折行和实际焦点。

## 首轮发起方独立复验（返工前）

2026-12-13 晚，在 macOS 隔离环境复跑 `conversation_cards::tests` 与 `approval_during_menu` 共 9 项通过；`ux_tests` 与 `workspace::card_focus_tests` 共 59 项通过、2 项按既有标记忽略。记录 `approval-verify.ZvxmFd`、`approval-ux.T3OLA4`。

在 Parallels Windows 11 ARM64 虚拟机上，用 x64 测试程序运行 8 项审批卡测试全部通过（`approval-parity/windows-tests.txt`）。同一台虚拟机上用本分支 ARM64 调试构建实拍：顶部条为警示圆点 +「等待审批」，正文不再重复状态，详情为等宽「读取会议记录 · 已提供 1 项参数」，按钮依次为拒绝、拒绝并结束回合、仅允许这一次、本次会话内允许（实心主按钮）。截图 `approval-parity/windows-approval.png`。

仍是产品与参考之间的有意差异：①保留 Codex 的第四个选项「拒绝并结束回合」；②应答后正文会显示「已允许／已拒绝」等投递状态，参考只改圆点状态；③问题卡（Question）本轮未按 DSH 提问组件对齐。三者未改产品行为，待后续决定。

## 第二轮 · AC02 按钮成组换行

首轮只检查了顺序、越界、可点击，漏掉了同组按钮是否同排。Windows 实拍中“仅允许这一次”留在第一排，“本次会话内允许”单独落在第二排。先加行组成断言再改布局，旧代码在 320 宽报 `split approval group`，两键顶部分别为 306 和 350。360 宽也有相同错位。

conversation_cards.rs:575–600 只把审批选项按现有顺序分为拒绝组和允许组。布局按两组的实际宽度排版，没有固定视口断点。四键放得下时保持一排，放不下时允许组整体移到下一排，两排右边缘一致。单组过宽时按钮可以收窄，文字可在按钮内折行，避免把两键拆成两个单键行。原下标、事件、焦点、命令、文案、滚轮和问题卡未改。

### 坐标和判定

无头视口高 540，按钮高 36。表中依次记录 **拒绝、拒绝并结束回合、允许一次、本次会话内允许** 的左上角 (x,y)。五宽均检查同组两键顶边相等、组内间距 8、主按钮在最右。窄卡再检查拒绝组与允许组的右边缘相同，排间距 8。宽卡检查四键同排、两组间距 8。见 conversation_cards.rs:1362–1416。

| 视口宽 | 返工前 | 返工后 | 行组成 |
| --- | --- | --- | --- |
| 300 | (115,306) (166,306) (98,350) (166,350) | (115,306) (166,306) (98,350) (166,350) | 2+2 保持 |
| 320 | (67,306) (118,306) (211,306) (186,350) | (135,306) (186,306) (118,350) (186,350) | 3+1 → 2+2 |
| 360 | (107,306) (158,306) (251,306) (226,350) | (175,306) (226,306) (158,350) (226,350) | 3+1 → 2+2 |
| 520 | (174,350) (225,350) (318,350) (386,350) | (174,350) (225,350) (318,350) (386,350) | 四键同排 |
| 952 | (536,350) (587,350) (680,350) (748,350) | (536,350) (587,350) (680,350) (748,350) | 四键同排 |

额外测试 240 宽，允许组可用宽度 142，两个按钮宽度从 60、85 收至 56、78，间隔 8，仍为 2+2。无头坐标不证明实机字形是否完整。

证据目录为 `.superpowers/sdd/composer-fourcards-1213/approval-parity/`。原始数据 `r2-before.txt`、`r2-after.txt` 按原始下标记录（一次、会话、拒绝、结束）。[返工前 Windows 实拍](../../.superpowers/sdd/composer-fourcards-1213/approval-parity/windows-approval.png) 和 [示意图，按坐标绘制](../../.superpowers/sdd/composer-fourcards-1213/approval-parity/r2-layout.png) 分开留存。TestWindow::draw 不输出像素，返工后实拍由发起方补验，尤其需核对真实中文字宽及“仅允许这一次”长文案。

### AC01、AC03、AC04 回归

采用上文断网环境和 check_approval_desktop，复跑命令如下。

```sh
check_approval_desktop conversation_cards:: conversation_view::composer::tests:: short_pending_requests vertical_wheel_reads_the_pending_request --skip '::ux_tests::'
check_approval_desktop workspace::card_focus_tests:: --skip short_pending_requests --skip vertical_wheel_reads_the_pending_request
check_approval_desktop conversation_view::provider_matrix_tests::
check_approval_desktop conversation_view::composer::tests::ux_tests:: --include-ignored
bash .superpowers/sdd/composer-fourcards-1213/windows-test-link.sh -p matou-native-desktop --features conversation-fake --lib
```

- macOS 无头共 104 项通过。卡片、输入区和矮窗 41 项（r2-after.log），其余工作区焦点 42 项（r2-focus.log），四提供方离线矩阵 4 项（r2-matrix.log），含计时的 UX 矩阵 17 项（r2-ux.log）。保留四键单次提交、重复点击、错误恢复、键盘和 IME 相关检查。改前失败见 r2-before.log。
- Windows x64 测试链接成功，见 r2-win.log 与上级目录 link.HvbAFe。file 回读为 PE32+ x86-64。未运行 Windows。本轮按返工范围执行相关套件，首轮桌面全套遗留的 4 项权限失败和 1 项时间线失败没有复测，仍待处理。

## 第二轮返工 · 按钮成组

首轮按 flex-wrap 排成 3+1，主按钮单独掉到第二行，用户实拍指出错位。返工改为按决策组整组换行：拒绝组（拒绝、拒绝并结束回合）一行，允许组（允许一次、会话内允许，主按钮在后）一行，均右对齐；520 及以上仍为单行。测试新增行组成断言，禁止孤儿行。

独立复验：macOS `conversation_cards::tests` 与 `approval_during_menu` 9 项通过；Windows 物理测试机（FYN，原生 x64）8 项通过，记录 `approval-parity/physical-tests.txt`。物理机本分支 x64 调试构建实跑截图 `approval-parity/physical-approval.png`：顶部条、标题、等宽详情与 2+2 成组按钮与预期一致；窗口宽 520 以上为单行。示意图与坐标见 `.superpowers/sdd/composer-fourcards-1213/approval-parity/r2-*`。

仍未对齐：问题卡（Question）的提示行仍是原生摘要样式；应答后的状态行与 DSH 只变圆点的做法不同。两者待后续决定。
