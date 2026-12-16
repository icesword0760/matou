# 原生四卡离线预检

2026-12-13 · 5220f291 加已有 188 项现场。**只提供构建和无头预检。没有可启动的前台入口。** 运行结果全来自本机模拟端，不代表真实账号、模型或线上权限。

## 从集成树根目录复跑

需要 macOS、系统 sandbox-exec 和 libsandbox、Rust、已缓存的锁定依赖、Node（本次 v22.16.0）。脚本信任本机工具链、Node 和本树构建产物。没有新增依赖。产物为 apps/native/target/debug/examples/composer_preview 及同一 debug 目录的 matou-native-runtime，实测均为 arm64 Mach-O 可执行文件。示例随桌面库链接 AppKit，未初始化 GPUI Application、创建系统窗口或注册应用。

```sh
bash apps/native/desktop/tests/mt-cmp-fourcards-1213/preview.sh
bash apps/native/desktop/tests/mt-cmp-fourcards-1213/preview.sh --check
```

第一条仅构建。第二条先按相同配置构建，再验证拒绝路径与正常路径。脚本输出中前面的 Error 是预期负例，拒绝原因不匹配即失败。以退出码 0、四份 bodies=0、supervisor joined 和 removed 为成功依据。不要直接启动桌面或运行时。

## 本轮证据

- AC01 · macOS、debug_assertions 和 conversation-fake 同时成立才编入检查逻辑。分别用 rustc 编译关闭调试和缺 feature 的拒绝分支，带 --check 均退出 2，未做整套 release 构建。无参数运行示例、请求 GUI、多余参数、预览或禁外发开关失效、混入旧单卡配置、错误 HOME、缺运行时、非空 HOME 全部拒绝。
- AC02 · 构建与检查各用新建的短私有目录。检查清空环境，仅放入固定开关、随机轮次、空 HOME 和 TMPDIR，PATH 只有本轮 bin。验证目录权限、属主、启动位置与二进制。沙箱默认拒绝，限定文件正文读取和写入范围，仅允许根内 Unix socket，子进程只能执行暂存的运行时、Node 和原夹具的 /usr/bin/true 空占位。无交互终端。启动失败不回退。预检只创建同级卡、查询状态和刷新目录。退出等待 supervisor，核对本轮父进程标记和四份非空计数，脚本清理临时根。未模拟强杀或断电。
- AC03 · 预检没有创建视图。原生视图另用 [原四卡测试](composer-fourcards.md) 的 TestAppContext、ConversationWiring 和四个 ConversationView 验证，固定每卡 520 × 920。没有改正式布局。
- AC04 · 原四卡两组各 1 通过，预置和无预置累计合成正文分别为 [1,1,1,1]、[1,1,0,0]。复用 run.sh 的 test 1 与 test unseeded，在调用时为临时根补退出清理。单独运行桌面与运行时开启 conversation-fake 的全目标检查、运行时无默认功能全目标检查，均用 cargo check --offline --locked -j2。没有运行旧单卡终端回归、Windows 或完整测试库。

本轮 --check 的共享进程为 87907，连接代次 1。四个不同卡 ID 各自报告会话模式、Ready 原生身份与空闲状态，工作目录均核对到本轮 /tmp/m4Yjplg3/h/workspace。退出 PID 归零，两处临时根已清理。运行时接收 Inspect 后还需 Refresh 才订阅目录，只有 Ready 无法证明菜单数据到达。

| 离线模拟端 | 实际目录 | 本次读到的模型 | 正文 |
| --- | --- | --- | --- |
| Claude | plugin:review、两个 review | first-id、second-id | 0 |
| Codex | 项目 fixture-skill | fake-model、other | 0 |
| DSH | Unsupported | 未收到 | 0 |
| Antigravity | new | 未收到 | 0 |

任务日志位于本机 ~/.claude/agent-foreman/runs/mt-cmp-preview-1213/logs，default、check、gate、original-1、original-unseeded、all、no-default、identifiers、diff 分别记录默认构建、预检、拒绝分支与动态依赖、两组原四卡及工程检查。初版沙箱阻断运行时握手，后续将匿名管道和具名文件的读取分开处理，保留禁网和指定文件范围。

## 何时才能验前台

原生复制路径 conversation_view/composer/copy.rs、rename_input.rs 与技能搜索编辑器可接触系统剪贴板。composer/materials.rs 能启动文件选择器，conversation_materials.rs 接收外部拖入。私有 HOME 与禁网无法隔离这些入口。按首次对齐决定，所有 GUI 请求一律拒绝。

1. 另行授权隔离的图形测试环境，优先用无个人数据、关闭共享剪贴板、共享目录、拖放和网络的虚拟机。若使用独立测试账户，还需批准专用输入接口，隔断复制粘贴、文件选择、拖入和外部打开，验证隔离后再允许启动。不得接触真实剪贴板。
2. 单独授权开发和手动启动前台入口。复用同一私有进程和四个原生视图，顶部明确标出离线模拟及各卡身份，随窗宽四等分。未获授权前保持拒绝。
3. 待实机核对 300、360 与常规卡宽，矮窗滚动、菜单和模型、键鼠焦点、中文组合输入、审批可达性与不串卡、退出清理。现有无头结果不能证明可见帧、输入法和真实焦点表现。
