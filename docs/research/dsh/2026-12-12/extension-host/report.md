# mt-dsh-ext-host-39｜原卡能否共用一个 SDK 宿主

## 一、完成情况

**有条件可行。** 在隔离的最小 Cordis 宿主内，换掉唯一的标准输入输出入口，保留官方 SDK 请求处理器，可以给同一张合成卡、同一个已恢复的真实 Agent 增加方法。问题悬着时切模型，原问题仍能回答，随后审批也能完成。原样默认插件可以让同宿主扩展找到该对象，但未发现给它的既有连接追加方法的公开入口。完整 profile、磁盘交接和实际模型效果仍待验证。保持产品现状。

## 二、实际成果

本目录的 run.sh 启动 client.py 和 probe.mjs，results.txt 是固定合成摘要，问题.md 保留开工对齐。无产品、安装包、用户配置或仓库其他目录改动。macOS 在本目录执行

```sh
set -eo pipefail
./run.sh | cmp - results.txt
```

两次独立执行成功，第二次与首次保存的 27 行逐字相同。可设 DSH_NODE_DIR 为含 bin/node 的安装根，DSH_PACKAGE_DIR 为含 package.json 和 node_modules 的发行根 D，均用绝对路径传入。默认按当前 HOME 下的版本目录发现。依赖系统 /bin/sh、sandbox-exec、Python 3.9.6 标准库、Node v24.13.0。D/package.json:2–4 及下列直接装载的 dsh 包各 package.json:4 为 0.2.2-rc.1，Cordis 4.1.0。版本断言见 probe.mjs:4–30,59–65。下文包名 X 指 D/node_modules/@deepseek-ai/dsh-X/lib/index.js，S 指 sdk-jsonrpc-server，Y 指对应包根 cordis.patch.yml，R 指 results.txt。

run.sh 清空环境，把 HOME、DSH_HOME、缓存、临时目录与工作目录设在新空目录，退出只移除空目录。client.py:1–6,84–92 用系统沙箱禁止宿主网络、派生进程及文件写入，Node 权限只许读取 D 和探针。Python 仅做本地管道客户端，逐次等前一宿主退出。无用户或项目插件发现，无账号、远程请求、安装、真实会话或自动重试。缺沙箱或版本不合即失败。

## 三、验证结果

### 装配与对象如何对应

1. official-bundles:4–9 的 sdk 选 base 和 sdk-app。Y(base):12–13,79–83,172–173,321–322,360–361,517–518 包含问答、Agent、投影、命令、压缩及循环。Y(sdk-app):11–27 让服务等启动和 loader，并关 HMR。D/lib/profile-boot-e2mS45fC.js:225–247,291–315 按 bundle、profile、home、--patch、遥测层组合。probe.mjs:15–23 实调 app-boot:1857–1870,4708 起的公开读补丁与合成函数，验证原行、禁用及插入。新增行是内存描述，未让完整 Loader 解析本地包。
2. 真 Context、SessionStore、SessionProjectionRegistry、AgentRegistry、AgentLoop、UserQuestionService、CommandRuntime、command-compact 和 sdk-app 逐一用 ctx.plugin 挂载。官方 cmdline:27–32 与 sdk-app:36–42 发布启动服务。观察插件等 sdkSessionActivation，前不激活、后只见 ready。Cordis lib/index.js:1257,1672–1700，漏声明 commands 注入时实收 cannot get property "commands" without inject，补声明后通过。该失败发生在恢复之后，不能按未写处理。
3. 合成部分见 probe.mjs:31–58。loader.await 立即完成，启动就绪与退出回调、工作目录服务、模型路由、系统提示、工具解析、压缩后端、存储为桩。存储返回 R 的 A/high 选择，只有一个可写句柄。真实 agent-loop:1710–1774 读取种子，经 session:1424–1430 追加 end-seed，再经 agent-loop:1560–1589 发布。**连恢复也发生一次合成追加**。该桩只计数，不保存后续实时事件。
4. SDK 成功恢复后，比对 agent/created 的 resume 对象、agents.get、roots 和 schedule/resolve-agent 返回值，严格相等。真实问答桥还按自身持有的句柄校验对象。见 agent:704–753、该包 lib/types/index.d.ts:357,378、S:381–414,583–597,623–635,765–790。schedule 包 lib/types/index.d.ts:15–21 和 schedule:1496 说明该事件供提醒恢复使用。这里只调用事件，唯一答者为 SDK。**陌生 ID 会走恢复**，不可充当只读查询。roots 只反映运行时父子关系。任意插件可参与事件的环境不具备本实验的单一答者假设。
5. S 的包 package.json:14–21 公开主入口，lib/types/server.d.ts:29–31,45,81–82,111–115 公开构造和分派，持有表及归属判断私有。S:713–744,817–854 在 apply 内创建唯一连接并固定分派。sdk-protocol:35–77,201–216 的 onRequest 覆盖前一个回调。替换实验仅构造一个官方 server 和一个官方传输，由本地入口分派 local/*，其他请求委托 handleRequest。未读写私有字段。

### 实际往返

|场景|观察和边界|证据|
|---|---|---|
|默认服务加观察插件|真实 apply 占一条 stdin，收到新增方法返回 unknown、-32603。悬着的题仍答 a，审批 allowed-once。|R2–7，S:165–225,381–395|
|替换唯一入口，顺序重开|两次都在绑定前、错卡、错 ID、旧代次拒绝，未多开句柄。第三轮拒绝上一轮代次。同一连接等待答题期间选择 B，收到唯一 model/selection，题答与审批均完成。|R8–21，probe.mjs:67–108,113–172，client.py:43–83|
|切换、插话、停止|下一个 SDK prompt 在准备工具时读到 B，工具桩阻塞。steer 的消息 ID 进入 nextStep。cancel 保留队列，收到 turn/end aborted 和 running→idle，闲置时仍剩一条。未消费，不能承诺重启后保留。默认 cancel 会清队列。|R12,19，agent:190–199，agent-loop:570–588,666–681,801–825，S:504–517|
|压缩|从唯一已装命令取定义对象，同步复核后只走 execute。真实处理器收到同一 Agent，合成 compactNow 仅调用一次返回 null，提示无可压缩历史，队列空。未生成摘要。|R12,19，commands:296–298,327–390，command-compact:49–99|
|子任务反例|给 R 加 origin=subagent，恢复后仍在 roots，扩展按来源拒绝。拒绝前已追加 end-seed，不能据此保证恢复前安全。|R22–27，user-questions:539–543|
|关停|每轮标准输入 data 监听 1→0，stdout 逐帧解析，shutdown 回执后无余帧，Agent 释放一次、句柄一开一关、退出码 0。|R6–7,13–14,20–21,26–27，S:667–705,831–854|

## 四、验证缺口

没有启动真实 CLI 全树，无法证明 --patch 的包寻址、实际覆盖、启动竞态和其它监听器不干扰。合成卡 X、代次和 R 固定，跨进程重用相同种子，不证明真实授权、防伪、历史延续、同号异库或系统锁。未建活的受管子任务。问答和审批由领域调用触发，未测真实工具策略、待答中关停、撤销竞态、断线或崩溃。未测桌面草稿、真实模型、摘要保存、附件等待中的注册变更、跨平台或服务端账单。没有新增产品模型调用。

## 五、方案差异

|路线|判定|
|---|---|
|保留默认入口，叠加插件|同进程、同内核、同对象可证，原连接新增方法未通。再接一个 stdin 读者会破坏唯一所有权。|
|禁用默认入口，自行组合官方组件|最小宿主同一连接实测可行。需维护入口、启动等待、回执、关停、卡绑定和并发约束。补丁合成与实际挂载分开验证。|
|读私有表、改发行包或自写完整宿主|本样本无此需要。若坚持原 apply 原封不动且要新增 wire 方法，优先要上游公开注册点。自行维护完整宿主还要承担插件解析、权限、存储和升级兼容。未尝试私有路径。|

## 六、自主决策

按开工答复优先真实插件。用系统管道和独立客户端检查协议，服务一次只开一个。工具解析处阻塞可观察真实取消且不触达模型。子来源用同号独立样本，避免另开写端。无子代理。

## 七、保留意见

同一对象不足以证明授权。样本仅限制新增入口，原 SDK 方法仍可自行恢复或创建，S:746–790。默认路由也会在恢复 setup 时 select。已拒绝的扩展请求未触发额外写入，先前恢复已有写入。模型选择已写入活动会话并收到通知，持久化未知。丢回执按可能已写未确认处理，保稿、不自动重发、不回落 query。原卡继续聊天的整体安全性仍未通过。

## 八、风险与建议

下一最小实验只验装配缺口。在同样隔离下用官方 Loader 读取白名单化的最小 profile 和真实补丁文件，实际解析替换插件，重跑同一套管道断言，并让未授权来源在 open(write) 前被拒。若要依赖用户插件目录、联网或真实账号就停止。该关通过前不改产品，不迁移 SDK 或 ACP。
