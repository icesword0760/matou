# DSH 派活模型选择 · 2026-12-12

macOS arm64，DSH CLI 0.2.2-rc.1。使用临时数据目录和空工作区，未改动日常派活设置。以下结果为开发验收，Windows 和用户验收待完成。

| 场景 | 预期 | 实测与证据 |
| --- | --- | --- |
| 设置 → 派活 → 执行者与模型 | 读取 DSH 和已有执行者的目录 | 独立原生窗口首次进入时显示刷新中。缓存中 DSH 有 DeepSeek 2 项、opencode-go 30 项。目录数目随本机配置变化。 |
| DSH 默认模型搜索 deepseek | 同名模型可按账户区分 | 下拉框向上打开，官方和 Go 分成两组，各有 Flash、Pro 两行，未遮住搜索框或当前选择。 |
| 选择 Go 的 Flash、保存、手动刷新 | 收起后可确认提供商 | 默认模型栏完整显示 opencode-go · DeepSeek V4.1 Flash。保存后显示绿色成功提示，dispatch-roles.json 中 DSH 的 model 为 opencode-go/deepseek-v4.1-flash。 |
| 新任务使用 Go | 请求与选择一致 | 独立派活测试 go-check，8 秒收到 GO_OK。DSH 会话请求记录为 opencode-go、deepseek-v4.1-flash、high。仅验证该模型的实际调用，未核对账单。 |
| 移除提供商、官方旧配置、任务重试 | 无效选择停止，原有官方任务继续按原配置运行 | foreman_process_contract 的两项 DSH 场景均通过，移除提供商时未生成新任务的模型配置。 |
| 目录读取失败 | 保留最近成功的目录 | partial_probe_replaces_only_the_successful_provider 通过，重新加载缓存后仍能取到之前的 DSH 选择。 |

复核命令在 apps/native 运行，cargo test -p matou-native-core --lib dispatch_ 和 cargo test -p matou-native-runtime --test foreman_process_contract 分别通过 17 和 14 项。界面验收后补充了单个提供商的超时处理，复查模型查询仍返回 32 项。刷新仅查询模型元数据，不提交对话或派活请求。

跨配置读取支持 desktop 和 dsh-tui 中以 apiKeyEnv 关联密钥的内置提供商，另支持 headless 自有配置。为避免把敏感请求头写进任务目录，带自定义请求头等额外配置的桌面端提供商不会自动复制。原有官方选择不自动切换。
