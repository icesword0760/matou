# 任务：修复第 1 期「跨 Agent 确定性现场交接」独立审计检出的 7 项核心缺陷

## 目标

逐项修复独立审计报告 `/Users/icesword/Documents/AIProjects/matou/docs/review-phase1-handoff-audit.md` 中监工裁决必修的全部 7 项高/中危缺陷与 2 项顺手细节，确保第 1 期「跨 Agent 确定性现场交接」在真机上做到：
- 空闲卡片不误报“原卡仍在输出”；
- 补充交代输入框支持 120 字（不再被 20 字截断）；
- 预览 / 仅复制 / 实际发送 100% 同源脱敏一致，绝不绕过脱敏；
- 超大 200MB+ 长会话读取快速且不阻塞 runtime 主循环，输入带防抖、请求有超时回收绝不死锁；
- Claude `<task-notification>` 等系统注入行被准确过滤，不污染近期 6 轮与轮次计数；
- DSH v3/legacy、自定义 `dsh_session_root` 和 Antigravity 路径回退全部打通。

## 实际场景

用户在 Matou 原生桌面端打开底栏 `交接 ↗`，切换目标 Agent、输入最多 120 字的中文补充交代、查看预览或仅复制、点击交接在右侧建卡。如果这些缺陷不修，用户真机一上手就会遇到：空闲卡误报仍在输出、打字 20 字卡死、每打一字卡死整个工作台、复制漏脱敏、Claude 交接单被后台通知塞满、DSH v3 和 Antigravity 报未落盘。

## 开发者意图

- 用户已审阅独立审计报告并明确拍板：同意立刻修完这 7 项核心问题，且确认**跨家交接时新卡沿用目标 Agent 自身默认权限模式**（不强行跨家映射源卡权限）；
- 严守原则：零后台 LLM、宁缺毋滥、诚实降级、绝不破坏既有功能、绝不运行 `cargo fmt --all` 污染无关文件。

## 项目意图

- 项目：**码头（Matou）**，纯原生 Rust + GPUI + `libghostty-vt` 多 Agent 桌面工作台。
- 必读文件：
  - `/Users/icesword/Documents/AIProjects/matou/AGENTS.md`
  - `/Users/icesword/Documents/AIProjects/matou/docs/review-phase1-handoff-audit.md`（本轮全部缺陷的精准 `file:line` 证据）
  - `/Users/icesword/Documents/AIProjects/matou/docs/mockups/cross-agent-handoff.html`（定稿视觉与文案基准）

## 已经定下的决定（照做，不要改）

### 1. 修复 H7：`sourceBusy` 真实活跃态判断（`apps/native/runtime/src/owner.rs`）
- 禁止用 `!shell.worker.is_finished() && !shell.ended` 充当 `source_busy`；
- 改为读取该会话真实的活跃工作状态（复用 `owner` / `hook` 中已有的会话状态判断：仅当会话明确处于运行中/输出中/等待工具执行等活跃态时才为 `true`；空闲等待用户输入的存活会话必须为 `false`）；
- 补单测验证：空闲存活的受管 Agent 会话 `source_busy == false`，真正活跃运行中才为 `true`。

### 2. 修复 M1：补充交代输入框支持 120 字符（`apps/native/desktop/src/rename_input.rs`、`footer_controls.rs`）
- 为 `RenameInput` 增加受控最大长度配置（例如 `max_units: Option<usize>`，默认维持原 20 个 UTF-16 单元以完全兼容所有卡片/页签重命名行为）；
- 交接浮层的补充交代输入框显式配置为 **120**（对齐 Mockup `maxlength=120`），保持中文 IME 组合态与粘贴安全裁剪；
- 补单测验证：默认 `RenameInput` 仍为 20 上限，交接补充交代输入框可正常输入超过 20 字直至 120 字并正确裁剪。

### 3. 修复 H5 + M2：预览 / 复制 / 实际发送 100% 同源一致，严禁前端自拼原文绕过脱敏（`context_rescue_ui.rs`、`footer_controls.rs`）
- 彻底删除 `context_rescue_ui.rs:744-748` 前端把原文 `supplement` 硬拼到 `markdown` 的代码；
- 在 `HandoffMenu` 状态中记录与当前 `brief` 对应的 `(target_kind, supplement)` 快照（或输入变更时立即标记 `brief_stale = true` / 清空旧 `brief` 并进入 loading）；
- 补充交代输入框变更时加短防抖（约 180~250ms），防抖到期后以最新 `request_id` 向 runtime 请求最新 `GetSessionHandoffBrief`；
- **「仅复制交接单」按钮**只能复制当前已就绪且与最新 `(target_kind, supplement)` 匹配的 runtime 脱敏结果 `brief.markdown`；正在刷新时按钮呈等待/禁用态（或在点击时明确提示等待刷新完成），确保复制、预览、自动投喂三者标题、位置、脱敏结果 100% 一致。

### 4. 修复 H3：超大 transcript 极速首尾采样 + 异步脱离 owner 主循环（`handoff.rs`、`owner.rs`、`host.rs`）
- **文件读取提速**：对未压缩的超大 JSONL 文件（如文件大小 > 4MB），不再傻傻顺序扫描 237MB 中间全量内容——改为：
  - 头部最多扫描前 2MB 定位首条有效用户请求（原始目标）；
  - 尾部 `SeekFrom::End` 定位最后 4MB（跳过首个不完整断行边界）提取最近 6 轮核心对话；
  - 无法精确统计中间被跳过的总轮数时，在 `warnings` 中诚实提示（中文：`会话记录较大，已快速采样首尾轮次，中间轮次已省略，可按原厂会话 ID … 只读回查。` / 英文：`Large transcript fast-sampled from head and tail; middle turns were omitted…`），彻底把 200MB+ 文件耗时压到毫秒级；
  - 对 <=4MB 普通 JSONL 和 `.zstd` 保持原有流式逐行读取与末尾半行容错。
- **异步脱离 runtime 主循环**：将 `GetSessionHandoffBrief` 的 transcript 文件读取 + Git 快照放到后台只读任务线程执行（`owner` 仅同步拍下轻量只读上下文快照，绝不阻塞处理其他终端输入和 HUD），完成后按 `request_id` 异步回发 `sessionHandoffBriefResult`；同时对同一 session 的过期 `GetSessionHandoffBrief` 请求直接跳过或丢弃回包。

### 5. 修复 H6：预览与交接请求超时回收，永不永久锁死（`footer_controls.rs`、`workspace_wiring.rs`）
- 为 `HandoffMenu` 的预览请求设置前端超时（8 秒）：超时后清除 loading，展示温和可重试错误提示与「重试」按钮；
- 为 `context_rescue_requests` 设置超时回收（25 秒）并在 runtime 重启/断连清理路径中确保清理：超时后移除进行中状态（按钮从 `正在交接…` 恢复为 `交接 ↗`）并弹清晰 toast，允许用户立刻重新发起。

### 6. 修复 H4：严格过滤 Claude / 四家系统注入行与非正文噪音（`handoff.rs`）
- 过滤掉 Claude 真实记录中混入 `user` 角色的后台任务通知与系统注入块：包括但不限于 `<task-notification>`、`<system-reminder>`、`<SYSTEM_MESSAGE>`、`<command-name>`、`<local-command-stdout>`、`<local-command-caveat>`、`<environment_context>` 等系统包络标签，以及 Claude `message.content` 数组中仅含 `tool_result` / `thinking` / `image` 而无有效用户 `text` 的行；
- 被过滤的行绝不计入 `turn_count`，也不会挤占最近 6 轮窗口或被误当成“原始目标”；
- 补齐覆盖上述真实混合行形态（`<task-notification>`、`tool_result`-only user 行、Codex `developer` 行、Antigravity `SYSTEM_MESSAGE`/`GENERIC` 行）的单元测试。

### 7. 修复 H1 + H2 + M4：打通 DSH v3/legacy、自定义 `dsh_session_root` 与 Antigravity 路径回退（`dsh_catalog.rs`、`owner.rs`）
- `dsh_catalog.rs` 的 `find_transcript` 同时兼容 `session.v4.jsonl.zstd`、`session.v4.jsonl`、`session.v3.jsonl.zstd`、`session.v3.jsonl`、`session.jsonl.zstd`、`session.jsonl`（按新版本优先）；
- `owner.rs` 中 DSH transcript 定位优先使用 `owner` 已配置的 `dsh_session_root`，无自定义配置时再回退 `default_session_root()`；
- 抽出 Antigravity 默认 transcript 路径回退 helper（保留现有 canonical root 安全校验），让 `owner.rs` 的 HUD 轮询与 handoff 路径定位共用同一回退逻辑，消除“HUD 能读、交接说未落盘”的分裂；
- 补齐 DSH v3 + 自定义目录、Antigravity 路径回退的单元测试。

### 8. 顺手清干净 L1 + L2（零额外复杂度）
- **L1 脱敏计数去重**：`transcript_path` 只在一个层级做脱敏和计数，不再在 `mod.rs` 和 `handoff.rs` 重复计数；补单测断言精确次数；
- **L2 浮层脚注**：在交接浮层底部操作栏下方补上一行极淡脚注：`打包在本地完成，不调用模型；原卡只读保留` / `Packed locally without calling a model; original card stays intact.`（严格对齐定稿 Mockup），并在预览头显示简洁的只读脱敏标记。
- **跨家权限模式**：保持沿用目标 Agent 自身默认权限（不改）。

## 范围

- 工作目录：`/Users/icesword/Documents/AIProjects/matou`
- 允许写的路径：仅限与上述 8 点直接相关的 `apps/native/runtime/src/**`、`apps/native/desktop/src/**`、`apps/native/desktop/examples/**` 与对应测试文件。
- 不能碰的：工作区所有未追踪文档、mockup、审查报告与 `问题.md` 原样保留；**严禁运行 `cargo fmt --all`**（如需格式化，只对本次改动的文件跑 `rustfmt <file>`）；严禁修改 `~/.claude` / `~/.codex` / `~/.gemini` / `~/.dsh` 真实数据。
- 不做的事：不做二期联邦记忆、不做版本号变更、不做 git commit、不做打包发布、不新增外部 crate 依赖。

## 必须先问的地方

- 本次全部 8 项修法与产品取舍（含权限模式保持目标默认）已由用户和监工拍板，无需中途暂停提问，直接修完跑绿测试交卷。

## 失败与边界情况

- 大文件 `SeekFrom::End` 切入点落在多字节 UTF-8 字符中间或某行 JSON 中间：务必先丢弃到第一个 `\n` 之前的不完整字节片段，再按行安全 UTF-8 解析，绝不能 panic 或产生乱码；
- 后台异步 `GetSessionHandoffBrief` 线程执行时如果用户关闭了浮层或切换了会话：通过 `request_id` 自动丢弃过期结果，不污染 UI 状态也不泄露线程；
- 输入框防抖与快速切换目标组合时：确保最终看到的预览永远匹配当前目标和最新输入。

## 关卡与交付物

- 共 1 关，直接交付全部 8 项修复代码 + 新增回归单元测试，并全量跑绿验收命令。

## 验收（校验标准）

1. `/Users/icesword/.cargo/bin/cargo test --manifest-path apps/native/Cargo.toml -p matou-native-runtime rescue` 全绿；
2. `/Users/icesword/.cargo/bin/cargo test --manifest-path apps/native/Cargo.toml -p matou-native-runtime handoff` 全绿（覆盖：空闲不误报 busy、>4MB 大文件首尾快速采样、Claude `<task-notification>` 与 `tool_result` 过滤、DSH v3 & 自定义目录、Antigravity 路径回退、精确不重计的 `redactionCount`）；
3. `/Users/icesword/.cargo/bin/cargo test --manifest-path apps/native/Cargo.toml -p matou-native-desktop --lib` 全绿（覆盖：120 字输入上限、原 20 字重命名不受影响、仅复制走脱敏同源结果、超时回收逻辑）；
4. `/Users/icesword/.cargo/bin/cargo check --manifest-path apps/native/Cargo.toml --workspace --tests` 全绿且 `matou-native-runtime` 零新增编译警告；
5. `pnpm check:identifiers` 退出码 0，且 `git diff --name-only` 只包含与本次功能直接相关的文件（零无关格式噪音）。
