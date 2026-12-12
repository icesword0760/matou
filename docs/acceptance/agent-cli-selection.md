# Agent 程序选择与模型刷新验收

2026-12-12，macOS arm64，基于本地工作区。以下结果来自模型探测和派活程序，未覆盖安装版图形界面。

| 场景 | 预期 | 结果与证据 |
| --- | --- | --- |
| 本机同时有旧版全局 Codex 和桌面更新版 | 跟随桌面当前版本，保留原系列 | 探测命中 0.177.3。high 档下 best 和 astra 显示 gpt-6.3-astra，sol 显示 gpt-6.2-sol。独立临时运行目录执行 `--mt-foreman models` 返回相同的 best、sol，没有发起付费任务 |
| 升级和回退，旧缓存未满一天 | 切换后首次重新解析，重复查询使用缓存 | `active_cli_switch_invalidates_fresh_aliases_even_on_rollback` 通过，模拟 6.2 → 6.3 → 6.2 |
| 四种 Agent 显式指定程序 | 优先使用非空的各自 BIN，再使用码头命令覆盖。无覆盖时使用已识别的受管入口、用户本地安装、系统命令 | `explicit_commands_win_and_missing_local_binaries_fall_back` 通过。DSH 沿用现有型号，Claude Code 保留自身配置 |
| Antigravity 更新与故障 | 更换程序后刷新，失败时保留上次成功目录，恢复后读取新目录 | 临时命令依次返回 neon-high、退出码 1、neon-low。探测更新标记依次为 true、false、true，失败时原列表保持一致。真实程序被环境拒绝监听本地端口，待实机验收 |
| 交互与权限 | 设置打开不等待 CLI，手动刷新不和自动检测重复触发。升级不打断进行中的任务 | 已通过桌面编译检查。签名安装、授权连续性、键鼠、焦点、滚动、真实终端负载与运行中任务均待验收。Windows 未实测 |

## 运行记录

- 核心库 135 项通过，运行时启动、诊断及版本检测 19 项通过，派活进程 10 项通过。
- 派活另 1 项 `macos_network_activity_prevents_a_false_stall_during_silent_generation` 失败。当前环境禁止执行该项依赖的 /bin/ps，需在可读取进程列表的环境复测。
- 桌面端 cargo check 和 pnpm check:identifiers 通过。当前环境可见的有效签名身份为 0，未替换已安装应用。
