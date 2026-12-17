# 任务：实现「跨 Agent 确定性现场交接」后端引擎与协议（阶段 1 / Runtime）

## 目标

升级 Matou 原生运行时（`apps/native/runtime` 及必要的 `apps/native/desktop` 命令枚举兼容编译）现有的会话交接骨架，使其支持：
1. **任意跨 Agent 交接**：从 Claude Code / Codex / Antigravity / DSH 任一会话发起交接，可指定任意目标 Agent（含同家新卡）在同一 `cwd` / worktree 创建兄弟卡片并自动送入交接单；
2. **确定性现场脉络抽取（零后台 LLM）**：交接单不仅包含现有的改动文件、最近工具与截断日志 ID，还按篇幅预算只读抽取源会话原厂落盘记录中的**原始目标 + 近期关键对话轮次**，并附带**原会话只读回查指针、活跃输出/Git 超时降级标记、脱敏命中计数**以及用户可选填写的**一句话补充交代**；
3. 为阶段 2 的 GPUI 底栏交接浮层提供结构化预览数据（供预览交接单、显示体积与降级提示条）。

## 实际场景

用户在 Matou 同一张画布中把深度工作中的 Claude Code / Codex / Antigravity / DSH 会话一键交接给另一个 Agent：
- 以前 `create_rescue_sibling` 写死只能开同家新卡，且 `build_handoff_with_observations` 只含文件与工具账单，缺少“讨论了什么、否决了什么、下一步交代什么”；
- 本次改造完成后，前端（阶段 2）点开底栏「交接 ↗」浮层可先拉取结构化预览，点「交给目标 Agent 接着干」即可跨家建卡、等新终端就绪、自动注入脱敏后的完整交接单。

## 开发者意图

- 用户已正式拍板通过定稿 Mockup `/Users/icesword/Documents/AIProjects/matou/docs/mockups/cross-agent-handoff.html`；
- 先做第一步（跨 Agent 确定性现场交接），**不引入后台 LLM 提炼，不做二期原厂记忆联邦**；
- 宁缺毋滥、诚实降级：原卡仍在输出、Git 快照超过 400ms、原厂 transcript 暂不可读或未落盘时，绝不阻塞卡死，也不假装完整，必须在结构化结果和 Markdown 交接单里明确标出降级原因。

## 项目意图

- 项目：**码头（Matou）**，纯原生 Rust + GPUI + `libghostty-vt` 桌面工作台。
- 必读规则文件：
  - `/Users/icesword/Documents/AIProjects/matou/AGENTS.md`（产品体验第一、最小方案、品牌与命名卫生——绝不引入任何禁用外部终端标识）；
  - `/Users/icesword/Documents/AIProjects/matou/docs/review-cross-agent-memory.md`（重点参考 H4、M2、M4 与 4.3 节关于现有 Handoff 的真实源码证据与补全项）；
  - `/Users/icesword/Documents/AIProjects/matou/docs/mockups/cross-agent-handoff.html`（作为交接单结构、降级提示语义、字段对齐的视觉/产品基准）。

## 已经定下的决定（照做，不要改）

1. **命令与协议兼容扩展**：
   - 扩展 `Command::GetSessionHandoffBrief`：增加可选字段 `target_kind: Option<String>`（或对应枚举/profile 字符串：`"claude-code" | "codex" | "antigravity" | "dsh"`）与 `supplement: Option<String>`；默认 `None` 时保持旧行为兼容；
   - 扩展 `Command::RescueSessionWithHandoff`：增加可选字段 `target_kind: Option<String>` 与 `supplement: Option<String>`；`target_kind` 为 `None` 时默认与源会话同家，传入有效目标时由 `create_rescue_sibling` 创建对应目标 `LaunchProfile` 的兄弟卡片，沿用源会话 `cwd`（及同一工作区/事项/画布归属），且绝不修改、关闭或覆盖源会话卡片；
   - `GetSessionHandoffBrief` 返回给前端的 JSON 结构除保留现有字段（如 `markdown` 等，避免破坏既有调用点）外，增加结构化元数据，供阶段 2 浮层直接渲染，不用前端正则硬抠：
     - `sourceKind`: 源 Agent 类型
     - `targetKind`: 目标 Agent 类型（缺省等于 `sourceKind`）
     - `sourceSessionId`: Matou 会话 ID
     - `providerSessionId`: 原厂会话 ID（如有）
     - `cwd`: 工作目录（脱敏后）
     - `branch`: 当前 Git 分支（如有）
     - `transcriptPath`: 原厂落盘记录只读路径（如有，供回查指针用）
     - `turnCount`: 抽到的对话轮次估算或源对话总轮数（如有）
     - `includedTurns`: 实际放进交接单的近期轮次数量
     - `modifiedFileCount`: 改动文件数
     - `recentToolCount`: 最近工具数
     - `logIdCount`: 截断日志数
     - `estimatedChars`: 交接单字符数（前端可格式化如 `6.2K`）
     - `sourceBusy`: `bool`（原卡当前是否仍在活跃输出 / running）
     - `gitSnapshotTimedOut`: `bool`（400ms Git 快照是否超时降级）
     - `transcriptUnavailable`: `bool`（未找到或暂时无法读取原厂 transcript）
     - `redactionCount`: `usize`（本次脱敏命中的凭据/Token 替换次数）
     - `warnings`: `Vec<String>`（按 locale 生成的简明降级提示列表）
2. **四家原厂对话脉络只读抽取规则（确定性、零阻塞、预算受控）**：
   - 复用 Matou 现有四家 catalog/transcript 定位与解析能力（`provider_catalog.rs`、`codex_catalog.rs`、`antigravity_catalog.rs`、`dsh_catalog.rs`），严格**只读**（SQLite 必须只读打开，绝不写盘、绝不改原厂文件）；
   - **抽取策略（按字符预算，默认总对话脉络预算约 6,000 ~ 8,000 字符，整份交接单硬上限约 14,000 字符）**：
     - 保留**首条有效用户请求**（原始目标，单条截断上限约 1,200 字符）；
     - 保留**最近若干轮有效用户消息与助手结论**（最多取最近 6 轮，过滤掉纯系统注入/空工具噪音，单条过长时保留头尾或合理截断，防止单条巨型贴图/日志挤爆预算）；
     - 若总轮数大于已选轮数，在交接单中明确注明省略了中间多少轮，并给出**原会话只读回查路径 / provider session ID**；
   - **用户可选补充交代（`supplement`）**：经去首尾空白与脱敏后非空时，置顶放在交接单最前面醒目位置（`## 本次交接补充交代` / `## Handoff instructions`），确保目标 Agent 第一眼就看到；
   - **脱敏**：所有新纳入的对话片段、补充交代、路径与回查字段必须统一经过 `rescue::redact` 凭据脱敏，并准确统计 `redactionCount`（脱敏替换次数，供界面提示「已自动脱敏 N 处凭据」）。
3. **交接单 Markdown 结构清晰、双语对齐（跟随现有 `InterfaceLocale`）**：
   - 中文 / 英文清晰分段：
     1. 头部元信息（来源 Agent → 目标 Agent、源会话标题与 ID、工作目录与分支、状态/降级说明如有）；
     2. `本次交接补充交代`（仅当 `supplement` 非空时出现）；
     3. `原始目标与近期对话脉络`（首条目标 + 最近关键轮次，若 transcript 暂不可用则明确写明降级原因）；
     4. `当前改动文件`、`最近工具与执行状态`、`可检索的截断日志`（复用现有逻辑）；
     5. `原会话只读回查指针`（provider session ID + 原厂只读记录路径，注明“仅只读回查，切勿修改源会话”）。
4. **Desktop 编译兼容**：
   - 本阶段暂不改 GPUI 界面布局（那是阶段 2），仅同步更新 `apps/native/desktop` 中对 `Command::GetSessionHandoffBrief` / `Command::RescueSessionWithHandoff` 枚举构造与模式匹配的调用点（传 `None`），保证整个 Cargo workspace 干净编译且全部现有测试通过。

## 范围

- 工作目录：`/Users/icesword/Documents/AIProjects/matou`
- 允许写的路径：
  - `apps/native/runtime/src/**`（`context_guard/`、`owner.rs`、`host.rs`、四家 `*_catalog.rs` 如需暴露轻量只读抽取辅助函数）
  - `apps/native/core/src/**`（仅当需要共享类型或枚举时）
  - `apps/native/desktop/src/**`（仅做新命令字段的最小编译适配，不改 UI 视觉）
- 不能碰的：工作区已有未追踪文档与 mockup 文件（`docs/**`、`generated_images/`、`问题.md` 等全部保留，禁止 `git stash` / `git reset`）；绝不修改 `~/.claude`、`~/.codex`、`~/.gemini`、`~/.dsh` 里的任何真实文件。
- 不做的事：不做二期“原厂联邦记忆索引”、不做 `mt mem`、不改 GPUI 底栏和浮层 UI、不改版本号、不做 git commit、不新增外部 crate 依赖（尽量复用现有依赖）。

## 必须先问的地方

- 仅当发现某个目标 Agent（如 Codex / Antigravity / DSH）在 Matou 现有 `create_rescue_sibling` + `RescuePrompt` 链路里存在根本无法跨家送入首条 prompt 的阻塞性架构冲突、需要改变产品行为时，通过 `ask` 提问；常规代码组织与解析细节自主决策并记入「我自己做的决定」。

## 失败与边界情况

- 源会话是普通 Shell（非四家 Agent）：维持现有拒绝对话交接的清晰错误返回；
- 源会话刚开还没落盘原厂 transcript、或原厂文件正在被写入出现半行 JSONL / zstd 读取失败 / SQLite 占锁：只读容错，标记 `transcriptUnavailable: true` 并附温和 `warnings`，仍然顺利产出包含改动文件 + 工具观察 + 补充交代的交接单，绝不 panic 或报错阻断交接；
- 400ms Git 快照超时：标记 `gitSnapshotTimedOut: true`，保留 hook 记录的改动文件并附降级提示；
- 目标 Agent 不可用或参数非法：返回结构化错误，不创建残缺空白卡片；
- 凭据/Token 出现在对话脉络或 `supplement` 中：100% 替换为 `[REDACTED]` 并计入 `redactionCount`。

## 关卡与交付物

- 共 1 关，直接完成代码实现与完备单元测试/集成测试：
  1. 四家跨家交接（例如 Claude→Codex、Claude→Antigravity、Claude→DSH、Codex→Claude、DSH→Claude）以及同家交接测试；
  2. 四家合成 fixture 原厂 transcript 只读抽取测试（验证首条目标 + 近期轮次预算截断 + 省略提示 + 只读回查指针 + 活跃写入/损坏降级）；
  3. 凭据脱敏与 `redactionCount` 统计、400ms Git 超时标记、`supplement` 置顶注入测试；
  4. 全部已有 `rescue_tests` 及 workspace 相关测试保持全绿。

## 验收（校验标准）

1. `cargo test --manifest-path apps/native/Cargo.toml -p matou-native-runtime rescue` 与新增跨家交接测试全部通过；
2. `cargo check --manifest-path apps/native/Cargo.toml --workspace --tests` 全绿无编译错误；
3. `pnpm check:identifiers` 退出码 0；
4. 汇报中列出改动文件清单、新增测试清单与运行结果、以及「我自己做的决定」。
