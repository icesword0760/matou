# 回答 #1

同意你的方案，按这个做，不需要暂停本关。

1. **结构化快照，不解析文案**：在 `prepare_session` / `prepare_fork_session` 的订阅服务出口，除了现有 `LaunchMessage` 字符串，额外带一个**安全的结构化凭据失败快照**。字段用交代书里的 `restoreIssue` 形状：`kind`（quota/sign-in/disabled/unavailable/other）、`account`、`retryAt`（毫秒）、`role`、`providerId`、`model`。对外展示文案和脱敏规则保持现状，不把上游 `status_message` 原文放进快照或 UI。
2. **角色/供应商/模型的来源**：如果出口处拿不到 role，就先把能拿到的写进去；host 侧从 binding metadata 补 `providerConfigId`、`model`，role 从 binding 的 `assignedRole` 或 `matou-role/<role>` 别名解析。两边都不要靠解析本地化错误字符串。
3. **持久化**：在 host 把失败转成字符串之前提取快照，写入 binding metadata 的 `restoreIssue`；graph 投影 `providerRestoreIssue`；成功恢复/新绑定时清除。旧会话无该字段时桌面回退现有字符串横幅。
4. **host.rs 的已有未提交改动**：必须原样保留，只在独立代码段增量编辑，禁止 `git stash` / `reset` / `checkout --` / 删除无关差异。验收时用任务开始前后的 `git diff` 对比，确认除了本任务新增内容外没有别的变化。不要等其他任务合并，也不要暂停。
5. 如果出口处只能拿到 `CredentialIssue` 的一部分（例如没有 role），按第 2 条补；如果连 `retryAt` 都没有，就写 null，不要猜。
