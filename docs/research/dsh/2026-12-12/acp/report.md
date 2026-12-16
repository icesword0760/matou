# mt-dsh-acp-38 · 同卡从 CLI 切聊天，是否改用 DSH ACP

## 一、完成情况

**当前不建议整卡换成默认 ACP。** 想只压缩历史，ACP 却把裸 `/compact` 和带尾文的版本都当作用户消息交给下一轮。换过去还会失去主任务结构化问答和忙时提交下一轮的入口。ACP 确实改善了逐会话中断、模型与推理档切换，而且恢复时对已有模型选择更友好。仅这几项不足以满足同卡交接。

已完成发行包默认组合、公开接口、内部路径与隔离反例核验。完整宿主和真实交接未验。SDK 也未达到受检压缩或无条件交接的标准。研究没有改动产品。

## 二、实际成果

本目录 `.` 含 report.md、run.sh、probe.cjs、probe.jsonl。证据以 2026-12-12 本机安装为限。

- `type -a dsh` 指向 `~/.local/bin/dsh`。包装脚本 4–9 行默认使用 v24.13.0 的 Node 与下述 bin，允许覆盖和后备路径。未检查个人环境、运行进程或 profile 补丁。
- D = `~/.nvm/versions/node/v24.13.0/lib/node_modules/@deepseek-ai/dsh`，realpath 同址。D/package.json:2–15、28、32、122 指向 lib/bin.js 和发行依赖。下文包名均相对 D/node_modules/@deepseek-ai/，未注明文件时指该包 lib/index.js。A = dsh-acp，S = dsh-sdk-jsonrpc-server，L = dsh-agent-loop，Q = dsh-user-questions。D、dsh-acp-app、A、S 各 package.json:4 均为 **0.2.2-rc.1**。A:1122–1125 的握手版本 0.0.1 不能标识发行包。未判断上游最新版本。
- D/lib/profile-boot-e2mS45fC.js:6,76–79 与 dsh-official-bundles:4–9 给出顺序。默认 acp 先载 dsh-base，再载 dsh-acp-app。后者 lib/index.js:20–36 负责启动和输入流生命周期，cordis.patch.yml:11–23 把 A 绑定到启动服务，默认 deepseek-official / deepseek-v4-flash。sdk 同用 base，再由 dsh-sdk-app/cordis.patch.yml:11–24,67–68 挂 S 和 tool-ask-user。base 的 cordis.patch.yml:79–94,138–147,239–276,312–385 装有共享问答服务、存储、权限、技能、命令、目标、计划、压缩和子任务。**内部能执行的动作还要看入口有没有调用它。**
- 本机 D/node_modules/@agentclientprotocol/sdk 1.4.0 的 dist/schema/index.js:8–19,32–49 列有 load、resume、set_mode、request_permission、elicitation/create 等，dist/schema/zod.gen.js:2045 有 available_commands_update。包含可选能力，不能据此推定已接。A:1117–1144,1293–1299 实际注册 initialize、authenticate、session/{new,list,resume,close,set_config_option,prompt} 以及 cancel 通知。没有 load、set_mode、专用命令或问答扩展。SDK 请求全集见 S:713–744。

### 同一张卡的能力矩阵

原生指当前公开入口能触发所述动作。需扩展指有内部组件或需要宿主补足。缺失指默认对外无此路径。未知指证据不足。行号为发行源码，P 指本轮 probe.jsonl 行号。SDK 另参指定验收文档 conversation-composer-probes.md §2，未重复运行其探针。

| 用户动作 | SDK | 默认 ACP |
|---|---|---|
| 一次工具审批、拒绝、撤销 | 原生，初始化 approvalRequests，传工具名、可选原因与调用 ID，接受允许一次、拒绝、取消。能沿存活父链辨认子任务。S:381–395,490,623–632 | 原生但限归属对象且有 callId。先排完更新，再发 session/request_permission，只给允许一次、拒绝一次，可回 cancelled。子任务或缺 ID 转下一处理者。A:1055–1059,1093–1116，P7–13 |
| 结构化答题、取消、子任务 | 原生主任务需 capabilities.userQuestions，按请求与题目 ID 回答，撤销发 user-question.cancelled。子任务可报开始结束，不能直接问人。S:165–202,395,438–459,491，Q:539–543 | 缺失。base 有服务，默认 ACP 未挂 tool-ask-user，也无 user-questions/request 监听或 elicitation 桥。普通文字无法答复原请求。Q:676–719，A:1077–1116，P1–3。子任务可参与等待与清理，未见对应生命周期转发。A:913–919,965–979 |
| 菜单、技能、压缩 | 部分原生。query 根据现场定义和参数认领裸压缩，未匹配落 prompt。已认领后 execute 返回空会报错。无对外完整目录或只执行指定对象的 RPC。S:239–250,525–575,713–744 | 需扩展。无命令公告、技能来源选择、压缩调用。A:105–169,769–782,1295–1298，P14–20,27。base 的自动压缩或模型调用技能不证明用户指定动作执行 |
| 计划与持续目标 | 原生有限，query 认领 plan、goal，计划审阅依赖问答。具体参数与目标暂停读回仍须逐项验。S:247–249，dsh-plan-mode:260–284 | 缺失公开控制。P21–26 均为文字。退出计划调用 userQuestions.ask，审批工具无法替代。目标驱动仍在，dsh-goal-round-driver:217–247 只在特定条件暂停，不能把停止当暂停凭据 |
| 模型、推理档修改与读回 | 需恢复或扩展。初始化指定路由，恢复主动 select，同一路由未指定档位可沿用，换路由可能覆盖。返回空对象。S:470–492,585–596,765–781 | 原生 model、reasoning_effort。new/resume/set 返回 configOptions，适配器变化可推送，无独立 get。选择在下一次准备步骤取用，已准备步骤不保证改动。A:344–365,374–468,711–729,1261–1269，L:666–676,1000–1001，P34–40 |
| 有效权限、账号保持 | 权限命令有限原生，需带参数。完整有效范围与账号一致性未知，不能只看预设名。S:247–249,470–491,713–744 | 权限修改与完整读回缺失，账号未知。authenticate 空实现，provider/model 不证明账号。A:1139–1144,1333–1338，P30–33 |
| 忙时插话、排队 | 原生 followup 排下一轮并回 messageId，未见公开 steer 插进本轮下一步、逐条撤回。S:504–518，L:570–578 | 缺失并发 prompt 排队。已有请求未结束直接拒绝，内部 followup 也指下一轮。A:738–741,782，P15 |
| 中断、关闭 | 缺失单会话 cancel/close。wait、shutdown 可用，停整卡专属进程后的恢复另验。S:605–619,713–744 | 原生 cancel 通知和 close 请求。可触发真正的中止逻辑，未证外部工作全部停止。A:809–813,899–935,940–999,1271–1291，L:579–585，P16–17 |
| 原 ID、历史回放 | 原生 resume，返回 {}。完整历史回放未知，无专门 load。S:585–596,713–744 | 原生 resume 校验活动状态、持久头、非子任务、目录，按原 ID 恢复。缺失 load 与历史重播。list 只列可见候选 ID/cwd，resume 只回配置。A:666–672,1184–1260,1378–1391，P4–6 |
| 图片、文件、@ 引用、+ | 原生图片有存储前提。通用文件、跨会话引用需扩展。新挂上传组件不等于 SDK 请求能使用。S:261–287,315–331，dsh-sdk-app/cordis.patch.yml:46–54,73–77 | 图片有条件原生，先按启动路由与存储决定是否公告，再核当前路由。resource_link 只拼名称和 URI 文本，拒绝嵌入资源和音频。未证读取文件或授权跨卡引用。A:57–126,144–157,1126–1132 |
| 流式和工具进度 | 原生 session.event/status、子任务通知，逐 token 与细粒度工具进度未知。S:415–459 | 原生已提交 assistant/message 转文字、思考块及可选用量，工具开始与完成/失败。未见逐 token 或连续百分比。通知失败可仅记警告。A:518–582,819–859,1068–1076 |

## 三、验证结果

在指定目录执行以下命令。第一条组命令核查版本，第二组独立复核合成输出。

```sh
D=~/.nvm/versions/node/v24.13.0/lib/node_modules/@deepseek-ai/dsh
type -a dsh
realpath "$D"
grep '"version"' "$D/package.json" "$D"/node_modules/@deepseek-ai/dsh-{acp-app,acp,sdk-jsonrpc-server}/package.json "$D/node_modules/@agentclientprotocol/sdk/package.json"
set -o pipefail
/bin/sh run.sh | cmp - probe.jsonl
```

run.sh 用空环境、隔离 HOME/TMP/TMPDIR/cwd 和 Node 权限白名单。probe.cjs 核对三个文件 SHA-256 后在无 require、process 或网络接口的 VM 中取原方法。A.apply 使用内存注册器代替 ACP 传输，按注册回调调用 resume、prompt、cancel 和 setConfigOption。真实 AgentModel 读取合成投影，问答取 Q.assertLiveRoot 与 ask，事件分派仅含 A 的监听。代理、队列、模型目录、存储、路径解析、错误包装和空 MCP 装配均为替身。P3 是注册器短名，公开方法名另核源码。

- 主任务 A/B 选择题得到 NO_PROVIDER，受托子任务得到 DELEGATED_CALLER。阻塞提问和限时提问不同，后者在无人接收时可等至超时转 pending，见 Q:638–650。本轮只跑阻塞问答。工具审批三条分支分别返回 allowed-once、rejected、cancelled。
- P14–32 六个输入各触发一次普通 followup，包括裸压缩、带 extra 压缩、计划、目标、技能和权限。忙时第二条被拒。逐条主动取消后由替身释放 idle，原请求返回 cancelled。没有执行真实压缩或模型调用。
- P4–6 同一合成 ID 目录不符被拒，匹配则保留 saved/high。dsh-agent:149–172,190–203 优先取待用选择、上次请求、最后才是启动默认。A:617–620,666–672 没有 SDK 恢复时的强制 select。未实际重放日志。
- P33–40 权限配置被拒。切到 other 后档位回到提供方默认，再改 low 可读回。改 high 时故意让后续目录读取失败，已记录 high 却收到 catalog failure。随后路由解析失败，仍推送旧模型名，档位消失。A:382–389,421–449 仅在曾成功解析后容许此退路。不能根据报错推断未写，也不能凭显示名确认仍可用。

## 四、验证缺口

按授权没有运行完整宿主、真实 CLI、GUI、个人配置、真实日志、凭据、外部模型或网络。未知包括实际账号路由、用户补丁、完整协议序列化和撤销竞态、持久化往返与锁、平台差异、图片识别、真实压缩边界、任务停止后残留和历史完整性。处理器实验能确认分派，不能确认真实执行成功、耗时或费用。尤其不能把合成模型保留当作 CLI 往返验收。

## 五、方案差异

无。按发起方确认聚焦 ACP 一手核验。SDK 对照取安装源码与指定既有实验。旧评估 review-ui-session-feasibility.md:25,32 的问答缺口仍成立，补充确认 ACP 的命令缺口、忙时拒绝和恢复模型优势。

## 六、自主决策

1. 取固定摘要的处理器片段和合成依赖，避开启动用户插件和读取个人环境。以进入 followup 为误发风险界线，不等模型回应。
2. 追加子任务、目录不符、写后报错、失效路由反例，分别检验请求归属、身份保护、写入结果和旧值误导。无子代理。

## 七、保留意见

支持切换的最强理由是原生逐会话取消、关闭、改档和恢复时优先旧选择。若只做自动化单轮客户端，ACP 很有吸引力。同卡聊天还要求能答题、忙时排队和只执行指定动作，现装默认组合已分别出现反例。保留 SDK 也有代价，初始化路由可改写原选择，未匹配命令可能发给模型。dsh-command-compact:48–64 甚至在无可压缩历史时也返回 success，不能凭命令命中提示已压缩。

## 八、风险与建议

1. **近期保留 SDK 普通输入，受检动作未证实就保稿拒发。** 先在同一写入方验证可信命令对象绑定、撤销和同名替换，零普通入队，再核压缩边界、空历史、取消和写后未知。不得自动重发或开第二个 ACP 补功能。
2. **交接前先判定能否安全恢复。** L:1733–1740 恢复会以写模式打开并可能补记中断轮次。dsh-permission-presets:193–194,376–394 可在创建时从宿主补齐缺失的沙箱和审批策略。不能开目标端试读再决定。原 ID、根目录、账号、有效写范围和审批策略无法核实或权限扩大时拦住交接。模型有差异须可核实并明确选择。先处理目标、队列、待答与后台工作，旧方确认释放后才允许新方接管。
3. **撤销与停止分别核实。** dsh-user-approval:197–213 可在请求中止时先结束决策，A:1111 未把请求信号传给权限回调，迟到的面板应失效。未知 ID 的 cancel 也可静默返回。L:579–585 默认清收件箱及中止活跃阶段，A:965–997 取消时可跳出子任务等待，无结束原因也可返回 cancelled。关闭另有排空、刷盘和释放，失败也可能移除映射。不能据此承诺每条消息撤回、目标已暂停或外部进程已停。
4. **改判条件。** 如新版或单宿主扩展能在同一入口证明命令未命中绝不投正文、压缩可验、问答和计划审批可撤销、子任务审批不丢、忙时有明确去向，并通过同 ID 账号模型权限往返、历史可见范围、停止排空和附件回归，再用 ACP 的取消与改档收益衡量替换成本。若 SDK 无法安全保留路由或实现专用命令，也应放弃把它当完整终局，另评单宿主官方组件组合。两种默认接口均未过关时，维持已验证操作范围。
