# Claude Code 额度恢复 · 第一关

在隔离的 macOS 数据目录中启动真实 Matou runtime，用夹具 Claude CLI 和本地订阅管理服务复现 Haiku 恢复失败。API 和订阅账号均为夹具。验证结束时，同一张卡、同一段对话已用 DeepSeek 恢复，Sonnet 仍绑定 ChatGPT。

## 桌面可读取的数据

Graph 节点在 Claude binding 的恢复状态为 failed 且存在结构化凭据问题时带有 providerRestoreIssue。时间为 Unix epoch 毫秒。旧会话和普通进程启动失败仍走 providerRestoreError。message 仅用于诊断，第二关以结构化字段拼文案和本地时间。

下面是从运行时事件截取的节点字段。原始节点及完整候选结果均保存在本次运行日志 quota-final.log。

```json
{
  "sessionId": "fd1feedf-a9b1-4fa2-8480-d04dc788512f",
  "currentMode": "claude-code",
  "providerRestoreState": "failed",
  "providerRestoreError": "provider process could not start: 账号「ChatGPT」额度已用尽，预计于 2026-12-10T20:23:41.002118+08:00 恢复。请在档位表更换账号。",
  "providerRestoreIssue": {
    "kind": "quota",
    "account": "ChatGPT",
    "role": "haiku",
    "providerId": "codex-subscription-fixture",
    "model": "codex-haiku",
    "retryAt": 1796905421002,
    "message": "账号「ChatGPT」额度已用尽，预计于 2026-12-10T20:23:41.002118+08:00 恢复。请在档位表更换账号。"
  }
}
```

GetClaudeQuotaRecovery 入参为 session_id 和 request_id。Graph 回复的 type 为 claudeQuotaRecoveryResult。以下是实际回复中的 requestId 与 result。

```json
{
  "requestId": 12,
  "result": {
    "issue": {
      "kind": "quota",
      "account": "ChatGPT",
      "role": "haiku",
      "providerId": "codex-subscription-fixture",
      "model": "codex-haiku",
      "retryAt": 1796905421002,
      "message": "账号「ChatGPT」额度已用尽，预计于 2026-12-10T20:23:41.002118+08:00 恢复。请在档位表更换账号。"
    },
    "currentProviderId": "codex-subscription-fixture",
    "role": "haiku",
    "roleLabel": "Haiku",
    "applyAllowed": true,
    "options": [
      {
        "providerId": "codex-subscription-fixture",
        "providerName": "ChatGPT",
        "kind": "subscription",
        "model": "codex-haiku",
        "effort": "medium",
        "available": false,
        "status": "quota",
        "statusText": "额度用尽",
        "retryAt": 1796905421002,
        "recommended": false,
        "usage": {
          "fiveHour": {
            "used": 100.0,
            "resetsAt": 1796905421000
          },
          "weekly": {
            "used": 97.0,
            "resetsAt": 1796991821000
          }
        }
      },
      {
        "providerId": "mini",
        "providerName": "MiniMax",
        "kind": "api",
        "model": "api-primary",
        "effort": "high",
        "available": true,
        "status": "available",
        "statusText": "无额度限制",
        "retryAt": null,
        "recommended": false,
        "usage": null
      },
      {
        "providerId": "api",
        "providerName": "DeepSeek",
        "kind": "api",
        "model": "api-primary",
        "effort": "high",
        "available": true,
        "status": "available",
        "statusText": "无额度限制",
        "retryAt": null,
        "recommended": true,
        "usage": null
      }
    ]
  }
}
```

ApplyClaudeQuotaRecovery 接收 session_id、request_id、role、provider_id、model、effort。回复 Graph 的 type 为 applyClaudeQuotaRecoveryResult。动作未执行时返回顶层 error。完成一次重试后，result.restored 为布尔值，result.issue 和 result.error 给出新的失败原因。客户端可以按 requestId 区分重复点击的拒绝与原请求的结果。

## 修改位置

| 路径 | 行为 |
|---|---|
| apps/native/runtime/src/subscription_service.rs | prepare_session_routes 在账号准备失败时记录凭据快照。普通和分叉启动都经 safe_launch_error 脱敏。recovery_account 只投影状态、恢复时间和存在的用量窗口。 |
| apps/native/core/src/sessions.rs | change_claude_restore_with_issue 在原恢复事务内写状态和 metadata。重试、成功确认及新绑定清理旧 issue。没有数据库迁移。 |
| apps/native/core/src/session_graph.rs | 当前 Claude 节点从失败 binding 的 metadata 投影 providerRestoreIssue。 |
| apps/native/runtime/src/owner.rs | fail_claude_with_issue 通过原有事务及事件路径传递 issue。 |
| apps/native/runtime/src/host.rs | report_session_launch_issue 补全失败快照。quota_recovery_options 调用档位表的 core 校验。save_quota_role 在现有档位保存队列上读表、只改选中的 role、保存并发布 revision。随后复用 RetryProviderRestore 的入队及身份确认流程，启动前再核对实际准备的路由。 |
| apps/native/runtime/tests/process_contract/subscription_router.rs | 通过真实命令发送 Get 和 Apply，回读 graph、候选、SQLite 档位和 CLI 身份确认。 |
| apps/native/runtime/tests/fixtures/subscription-router.py | 可在一次凭据读取后切换夹具状态，稳定重现“选择时可用、启动时额度用尽”。 |

## 验证场景

- 子进程实际返回 5 小时已用 100%、每周已用 97%，无信号时返回 usage=null。单窗口测试只返回实际存在的窗口。
- 保存候选通过 core 档位校验。夹具包括 ChatGPT、DeepSeek、MiniMax、Anthropic 官方行和引用失效模型的行。缺少有效模型的行不出现。已被 Opus 使用的 DeepSeek 排在推荐规则首位，即使 MiniMax 配置在它前面。列表顺序保持配置顺序。
- SQLite 触发器模拟写入失败。回读仍为旧档位，CLI 没有启动。同卡双击时第二个请求被拒绝。
- 选中可用订阅后，夹具在启动前再耗尽额度。Apply 返回 restored=false 和新的 retryAt（1796991821000）。随后换成 DeepSeek，原会话通过身份确认，binding 不再含 restoreIssue。
- 普通失败和旧 binding 无结构化字段。未知档位允许查看候选，固定模型返回空候选，两者均禁用 Apply。

## 实现取舍和范围

- 固定具体模型的卡可能还存有历史 assignedRole。按 Foreman 回答 #3，额度原因保留，role 为 null，applyAllowed 为 false。档位修改不能用于这类卡。
- 读订阅账号只查本地订阅服务的凭据。API 账号按本地 endpoint、key、model 判断，不发送探测请求。没有推测用量、时间或自动选择其他账号。
- 档位修改会发布新的路由 revision。失败卡按保存后的表重试，其他正在运行的卡在下一次请求时读取最新路由。
- 本关不涉及桌面 UI、倒计时调度、打包安装、版本或发布；没有修改真实用户账号配置。工作区在任务开始前已有未提交改动，host.rs 和 owner.rs 使用任务前快照核对。

## 测试命令和证据

在仓库根目录运行。下列 cargo 命令使用本机已有的 ~/.cargo/bin/cargo。

```sh
cargo test --manifest-path apps/native/Cargo.toml -p matou-native-core
cargo test --manifest-path apps/native/Cargo.toml -p matou-native-runtime --no-fail-fast -- --test-threads=4
cargo test --manifest-path apps/native/Cargo.toml -p matou-native-runtime --test process_contract quota_recovery_changes -- --nocapture
pnpm check:identifiers
```

- Core 全量 365 项通过，0 失败，20 项为仓库已有的 ignored 项。
- Runtime 全量 743 项通过，0 失败，7 项为仓库已有的 ignored 项。
- 定点子进程验收 1 项通过。quota-final.log 中 QUOTA_GRAPH、QUOTA_OPTIONS 是上述 JSON 的来源。子进程夹具目录过长，独立 host-control Unix socket 未启动；本关命令通过子进程协议实际发送，CLI 恢复和 binding 身份确认均完成。
- 标识符检查通过。相对任务前快照校验了 host.rs 的 16 段、owner.rs 的 26 段既有修改，均无重叠改写。仓库全局 diff 含任务开始前的其他改动，任务专属差异保存在本轮 logs/task-only.patch。
