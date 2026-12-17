# 工作区目录瞬时权限拒绝重试（2026-12-11）

## 用户看到的现象与排查证据

切换 SceneCraft 和 matou 会话时，两张卡片都曾显示「工作区目录不可用」。提示在约 0.5～2.5 秒后消失，期间终端输入受限，待启动会话也可能被判定为启动失败。原目录一直存在且可读。

以下证据来自本次任务提供的排查记录：

- 自 2026-11-15 起，本地数据库的 `domain_events` 中有 29 条 `workspace.path-status-changed` 记录为 `invalid / no-access`，随后都在约 0.5～2.5 秒内恢复为 `valid`。12 月 11 日 11:26～11:50 的失败时间与切换和启动会话重合。
- 同时段 macOS 的 tccd 日志出现 `proc_pidpath_audittoken() failed from PID[...]: (#3) No such process` 和 `Failed to create attribution chain from message.`。在同一应用责任链内循环调用 access()，也测到一次 errno 1（Operation not permitted），下一秒恢复。这些观察支持进程退出时系统短暂无法判定文稿目录访问权限。
- 原有检查线程遇到首次拒绝就交回 no-access，运行时随即记录并广播目录失效。横幅持续的时间包括等待下一轮检查的时间。

## 修改后的行为

既有 workspace-path 线程在收到 no-access 后等待 150ms，再对同一路径执行完整检查，最多检查三次。成功、missing、not-directory 或 unknown 都立即结束本轮。线程仅发送最终结果，并在最终检查完成后取 checked_at。同一工作区的请求在整个重试期间继续合并。

第二或第三次成功时，中间的拒绝不会写入数据库或广播。三次均被拒绝时，线程交回 no-access，既有 record_check 将它映射为 invalid，额外等待共 300ms。首次检查就发现目录被删、改名或变成文件时，仍立即交回相应原因。健康和失效工作区分别沿用 2 秒和 500ms 的轮询间隔。

## 实机验收 · 待验收

本关仅验证代码。安装后需在真实 macOS 文稿目录中反复切换这两个工作区并启动会话，观察横幅、终端输入与启动结果，核对同期路径状态事件。只有在重试窗口内恢复的拒绝才会被吸收；现场恢复耗时仍待确认。

## 自动验证结果

命令在 `apps/native` 中执行。完整标准输出及错误输出保存在本次 Foreman 运行目录 `/Users/icesword/.claude/agent-foreman/runs/matou-path-retry-01/logs/`。

| 命令 | 实测结果 | 完整输出 |
| --- | --- | --- |
| `cargo test -p matou-native-runtime workspace_paths` | 4 项通过，用例耗时 0.00s。覆盖第二、三次恢复，连续三次拒绝，以及成功、目录消失、变成文件或原因未知时立即结束。测试记录每次等待是否为 150ms，无真实休眠。 | runtime.log |
| `cargo test -p matou-native-core workspace_path` | 退出码 0。名称过滤仅匹配一个默认忽略的采集用例，实际执行 0 项。 | core.log |
| `cargo check -p matou-native-runtime` | 退出码 0，有两条本次修改文件以外的编译警告。 | check.log |
| `cargo test -p matou-native-core --test workspace_path_contract` | 补跑目录状态契约，1 项通过。涵盖临时目录删除、变成文件、撤销权限、恢复权限和重开数据库。 | core-contract.log |
