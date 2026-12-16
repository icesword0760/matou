# DSH 会话接入选型与扩展验证

2026-12-12 · DSH 0.2.2-rc.1 · TUI 0.19.0 · Node 24.13.0 · macOS arm64

## 决策摘要

**保留 SDK。官方组件可在同一进程中扩展，但暂不替换正式会话入口。** 官方 Loader 能用文件补丁禁用默认通信插件，加载一个替代入口；原 SDK 请求仍由官方处理器处理。不是给默认入口直接追加方法，也不需要第二个会话写入者。已验证的范围是最小白名单宿主，不是完整用户环境。

**阻断项：恢复时，校验过的记录与开始写入的记录可能不是同一份。** 见 [官方 Loader 实验](extension-host/loader/report.md) 和 [第 32–34 行反例](extension-host/loader/results.txt#L32)。同一 ID 的合成记录在只读检查与写打开之间被替换。恢复先追加一次 `session/end-seed`，入口才报告身份不符。真实磁盘上的可达性未知。这是恢复路径的约束，不是说已经发生用户数据损坏，也不是换 ACP 就能解决。

**下一步仅验证存储边界**：能否在同一写锁内、任何修复或追加前比对预期记录身份。若缺少公开保障，优先向上游争取接口，保持现有保护，不靠重复读取、事后回滚或第二条连接规避。另需证明停止时冻结输入与队列处置、原模型权限延续、断线后不重复执行。未批准生产迁移。

## 为什么不直接改用 ACP

当前保留 SDK。默认 ACP 有会话级取消和配置切换，但缺少主任务结构化问答，忙时拒绝第二个请求，`/compact` 经 prompt 进入普通消息。SDK 同样不保证安全压缩：`query` 未认领时会投递正文，命令被替换时同名和同 ID 也不足以证明来源。成功返回不等于已生成并保存摘要。

| 证据 | 可复核的结论 |
| --- | --- |
| [SDK 调研](sdk/report.md) · [实验结果](sdk/results.txt) | 内存双向 RPC、根问答与子任务、命令撤销与同名替换、模型恢复 |
| [ACP 调研](acp/report.md) · [实验结果](acp/probe.jsonl) | 当前发行包处理器的命令分派、取消、配置读回及异常行为 |
| [迁移成本与竞品](migration/report.md) · [静态检查](migration/check.sh) | 存储根、项目、锁和账号路由；两份固定版本源码的接入差异 |

原始比较不含真实账号、模型调用、完整终端与聊天双向交接或 Windows 验收。源码行号和结论限报告内版本，升级后须重新检查。

## 如何复跑

从本目录运行。脚本默认使用本机 NVM 下的 Node v24.13.0；其他布局可设置 `DSH_NODE_DIR` 为含 `bin/node` 的目录，`DSH_PACKAGE_DIR` 为已安装的 `@deepseek-ai/dsh` 包根目录。仅使用可信、本地已安装的指定版本，不会自动下载包。脚本和结果保存在本目录；独立 HOME 和运行缓存可丢弃。归档时将 ACP 合成工作目录统一为 `/synthetic/project`，两套脚本已与归档结果逐字节比对。

```sh
set -eo pipefail
sh sdk/run.sh | cmp - sdk/results.txt
sh acp/run.sh | cmp - acp/probe.jsonl
# 可选：设置 ORCA_SRC 和 T3_SRC 指向报告所列提交的本地只读检出
sh migration/check.sh
```

## 补充材料

- [早期命令分派验证](command-baseline/report.md) · [56 行合成结果](command-baseline/probe.jsonl)；运行 `sh command-baseline/run.sh | cmp - command-baseline/probe.jsonl`。
- [Orca 接入与切换](../../conversation/2026-12-12/orca.md) · [T3 Code 接入与切换](../../conversation/2026-12-12/t3code.md)。源码位置以迁移报告的固定提交为准。

- [DSH 输入菜单与底栏的早期对照](menu-parity.md)（其中其他版本不代表本次实测）。

## 同进程扩展：离线验证

| 研究 | 可复跑证据 | 边界 |
| --- | --- | --- |
| [唯一通信入口](extension-host/report.md) | [27 行结果](extension-host/results.txt)：真实 Agent 与 SDK 共用对象，默认插件不接收额外方法，替换入口后问答、审批可继续 | 最小宿主，恢复子任务来源时在拒绝前已写入，不能据此放行 |
| [压缩命令](extension-command/report.md) | [22 行结果](extension-command/results.txt)：等待后重查能拦替换，真正的压缩引擎会改写历史 | 模型与持久层为替身；保存失败可能已改内存，断线不重试 |
| [模型、插话与停止](extension-controls/report.md) | [42 行结果](extension-controls/results.txt)：插话进入当前轮下一步，普通消息进入下一轮，切换模型在下一步生效 | 合成模型；保留队列会被下一条消息唤醒，停止时必须冻结新提交 |
| [官方 Loader 与文件补丁](extension-host/loader/report.md) | [34 行结果](extension-host/loader/results.txt)：十个样本，唯一替代入口可加载，七种固定错误均在写打开前拦截 | 检查后替换记录的反例未通过安全门槛 |

四组实验分别验证不同层面，不能拼成一次完整产品验收。使用 macOS 内置沙箱，按各报告要求安装指定版本后，从本目录运行：

```sh
set -eo pipefail
for part in extension-host extension-command extension-controls extension-host/loader; do
  sh "$part/run.sh" | cmp - "$part/results.txt"
done
```

### 解读结果

- 以 `results.txt` 中对应的输入和实际结果为准。脚本复跑匹配表示观察结果可重现，包含已复现的失败反例，并非全部安全条件成立。
- 真实运行组件与合成依赖按各报告标注。未使用真实账户、真实模型或真实会话存储。
