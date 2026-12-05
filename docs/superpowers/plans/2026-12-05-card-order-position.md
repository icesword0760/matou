# 会话卡片操作位置保护 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans task-by-task. 本项目禁止二次转包；由顶层 Claude 通过 mt-foreman 派 Codex 执行本批。用户已明确授权实现，无需再等计划审批。禁止自行提交。

**Goal:** 增加主动选择的「活动排序 · 保持操作位置」策略，在真实排序时保护点击目标，冷启动恢复正常布局。
**Architecture:** 在现有 preferences 排序设置中表示三态；核心仍只区分手动与活动 SQL。通过现有 Runtime 请求/回执/图更新传递具体策略。桌面新增模式按当前锚点求实际左右 padding 与偏移，复用原生滚动、终端和动画；旧模式分支不变。
**Tech Stack:** Rust、GPUI 0.2.2、SQLite preferences、现有测试工具。
**Spec:** docs/superpowers/specs/2026-12-05-card-order-position-design.md

## Global Constraints
- 不新增依赖、schema、版本改动，不提交/发布/安装，不打开前台 GUI，不读取或改用户真实数据库。
- 工作区存在其他任务的版本、Windows 启动/更新改动，不得 stash/reset/覆盖。修改范围限定排序链路及对应测试；发现重叠修改先报告。
- 同一批串行开发，设置和渲染需要共享策略定义，不能为并行拆出重复状态。
- 原排序规则、输入路由、手动浏览、皮肤和中英文支持保留。

## Review Focus
- 动画中连点及 A→B→A 回点不能被旧回复/位移清零覆盖（任务2）。
- 目标卡收窄或上抬时真实命中仍成立，不只保左缘（任务2）。
- 缓冲中主动滚动第一步不跳、不锁、不误吞终端纵向输入（任务2）。
- 三态设置保存失败或图更新先后不同，不应退成旧布尔或误开启新模式（任务1）。
- 冷启动/重连区分，两个几何存储字段不能一新一旧（任务3）。

---

### Task 1: 三态设置贯通
**Files:** core/src/session_graph.rs、runtime/src/owner.rs、runtime/src/host.rs、desktop/src/settings_shell.rs、desktop/src/workspace.rs；core/tests/session_graph_contract/card_layout.rs 及现有 runtime/desktop 设置测试。
**Interfaces:** 在 core 排序模块引入共享 `CardSortMode { Manual, RecentActivity, KeepInteractionPosition }`（serde kebab-case）。提供读写三态 API；沿用旧 bool API/图字段作为兼容派生，而非独立可冲突的状态。现有 `canvas.dynamicCardSort` JSON 扩充 `mode` 字段并保留一致的 `enabled`；旧数据无 mode 时按 bool 映射。有效 mode 优先，未知值安全回退旧 bool；缺省 RecentActivity。
- [ ] 写失败测试：旧 true/false/无配置迁移分别为 RecentActivity/Manual/RecentActivity；新模式持久读写；两种活动模式排名一致；切入 Manual 冻结当前序列且不提交 pending。
- [ ] 运行定向 core 测试记录失败，再实现事务读写与图投影 `cardSortMode`，`dynamicCardSort` 始终由 mode 派生。旧 bool setter 不应保留冲突 mode。
- [ ] 在 Runtime 接入三态命令/回执，沿用 request_id、generation、graph_dirty 和失败反馈；旧命令如保留则映射旧模式，不改变旧调用契约。
- [ ] Settings 三单选替代开关，文案逐字按 spec；英文对应 Manual order / Sort by recent activity / Activity order · Keep interaction position，说明等义。复用原有皮肤与键盘控件，不能仅改变文字不接数据。
- [ ] 测试 UI 请求、选中值、保存失败回滚、断连回滚、重复点击/旧回执、只读禁用、无新字段旧图兼容及新策略值不被 bool 刷回。运行对应测试通过。

### Task 2: 新模式位置保护
**Files:** desktop/src/workspace.rs、desktop/src/carousel_motion.rs、desktop/src/workspace_card_focus_tests.rs。若需要小的纯几何模块可新增 desktop/src/card_order_anchor.rs 并正常注册，不做全文件重构。
**Interfaces:** 三态策略来自 Task1。点击锚点记录目标、owner、实际点击点和上一帧画面；不要给非鼠标导航硬造落点。纯几何求解输出「逻辑滚动、左右额外空间」，所有消费者共享转换。
- [ ] 先写失败的三卡测试：1320px 卡片视口，B/C/A，点最左 B 后提交 A/B/C；每帧 B 左缘±1px，鼠标仍命中 B，终端输入只到 B。
- [ ] 按评审定位实现：同帧增加真实 padding 让 GPUI 接受滚动偏移，不能只放宽自定义 clamp。自然总宽不含已有 buffer；从当前目标求绝对需求。右向不足补右空间；负向补偿用左空间与原生非负 scroll 的统一换算。只在新模式启用。
- [ ] 点击动画中的卡时从已画出位置接续目标，不能先 snap 位移后求锚。其他卡动画从已画位置接续，即使只换基准未换顺序；保留 180ms 曲线及 reduced motion 支持。
- [ ] 写并运行连续 632→632→1264 反例与同一状态重复绘制测试：无历史累加；动画中合法点击、同帧多次切换/回点；旧回执的实际可达路径先验证再做必要防护，不发明新调度器。
- [ ] 写并运行右缘/底缘/圆角落点、宽度变化、抬升测试。优先保持整个画面位置；仅遇到实际命中失效用最小调整，不能笼统保证左缘而让鼠标落空。装饰动画不能牺牲点击对象。
- [ ] 在 move_carousel、hover/edge、drawn hit、mount、reveal 中贯通同一坐标。用户明确浏览接管需保留 5b5939b2 语义；按需余量撤销不得引起首帧跳动，不能用超时清除。
- [ ] 回归旧两种模式和六卡测试；增加缓冲中滚轮/拖动、空白不可命中、隐藏卡不抢输入、边缘浏览、分屏/画布切换/删除/新卡生命周期测试。不要把普通后台输出变成排序事件。

### Task 3: 恢复与集成验证
**Files:** workspace.rs 的 capture_geometry、save_geometry、恢复路径及 workspace_card_focus_tests.rs；必要对应 core 几何契约测试。
**Interfaces:** 使用 Task2 自然布局坐标，临时 buffer 仅当前视图内存；保存 `scrollLeft` 和 `anchorViewportOffset` 均基于同一正常范围投影，并保留其他 splitLayout 字段。
- [ ] 写失败测试：关闭前存在左右 buffer，重建视图仍记住第三策略，但无 buffer、正常活动顺序排满，首帧之后不跳。runtime 重连但窗口未关闭时有效本地锚不被当冷启动清空。
- [ ] 实现一致的保存/恢复投影，不改数据库 schema；旧保存几何继续可读。多窗口不共享临时点击点，正常可见性按 spec。
- [ ] 跑新增定向测试、全部 card_focus/card_layout/core排序/runtime相关测试，`cargo check -p matou-native-desktop`、`git diff --check`、`pnpm check:identifiers`。cargo PATH 添加 $HOME/.cargo/bin；测试命令保留真实 exit code，禁止 pipe tail 掩盖失败。
- [ ] 交付修改清单、失败→通过证据、测试输出路径、未验证项和「我自己做的决定」。无头测试与原生实机验收明确分开；不得声称已解决用户现场问题。

## 交代书
### 目标
完成上述三态设置与新模式的最小可测试实现。
### 实际场景
用户点最左卡片时上一活跃卡结算排名，正常滚动空间不足，现有锚被 clamp 后目标被推走。
### 开发者意图
用户已经确认完整 spec 并明确「让codex实现」。允许两侧留白、取消一格上限、冷启动重新排满、第三选项手动启用。
### 项目意图
先读 AGENTS.md，产品体验与交互性能第一；连续执行已确认规格，不重复产品确认。
### 已经定下的决定
spec 为最终权威，覆盖旧 brief 的一格限制与冷启动待定项。现有演示仅供参考；不实施其他备选。
### 原因与方案
原有 CardFocusAnchor::scroll/渲染 max_scroll 只认正常内容宽，GPUI prepaint 也会夹紧。动画焦点 snap 会丢点击位置。采用真实布局余量、统一画面坐标和点击锚点。细节证据见 docs/review-card-order-buffer.md；自行核对当前行号和历史。
### 范围
工作目录 /Users/icesword/Documents/AIProjects/matou；本任务独占上述排序相关文件及测试，保留所有其他修改。允许写 docs/acceptance/card-order-position-implementation.md、临时测试日志到 /tmp。不得改 Cargo.toml/lock/release-config、main.rs、instance_open.rs、window_registry.rs、安装器等其他任务文件，不得 stash/reset。
### 必须先问的地方
需新增依赖/schema、改变已定排名/点击规则、与其他任务同文件冲突时报告。禁止提交、安装、对外发布、前台 GUI；禁止二次转包。不为常规具体函数命名提问。
### 失败与边界情况
保存失败回滚到原策略并提示；断连不误改模式。测试失败如确属基线/其他任务说明证据，不顺手改无关文件。
### 关卡与交付物
一批完成 Task1–3，30–40分钟一轮；超时报告完成状态可续。每完成一段记录进度。交回代码与验收记录，不提交。
### 验收
按上文逐项，包括源码与参数取值可复核、真实命中和输入测试、旧模式保持、冷启动正常化、静默无头验证。禁止把只检查 bool focus 当真实交互通过。
