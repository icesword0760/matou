# 三态卡片排序独立审查

基线为 `1c30e52b`，含 `5b5939b2` 的主动浏览修复。本轮审查当前工作树，以 [已确认规格](../superpowers/specs/2026-12-05-card-order-position-design.md) 为准。下列“源码确认”表示触发条件成立时，代码会走到所述分支。输入分发与屏幕表现仍待实机复核。

## 疑点

### P1 · 重叠时底层终端能接到顶层卡的点击（源码确认，旧输入路径在新模式中仍存在）

- **触发。** 活动重排时，滑动中的 A 从选中的 B 下方经过，两张卡的终端都已挂载。在远离边缘、按钮和滚动条的重叠终端区点击 B。B 采用默认的终端文字选择行为。若底层 A 开启了终端鼠标报告，还能观察到发往 A 的鼠标输入。
- **后果。** 画布判定点中 B，卡片锚点也留在 B。B 的普通终端点击继续传播，下面的 A 仍可收到点击，取得键盘焦点或直接向自己的进程报告鼠标输入。用户看着 B 被选中，下一次键入却可能写进 A。
- **证据。** 卡片外层的捕获和冒泡都检查 `carousel_hit`，这个检查没有传入终端子视图。可见的滑动卡仍挂载终端，叠放按卡片层级排序，卡体与普通终端区域使用默认命中行为。GPUI 0.2.2 的 `window.rs:569、775、3703` 显示，普通命中框允许后方命中框继续收到鼠标，并按前到后执行冒泡。终端左键处理直接调用自己的 `focus`，只有鼠标协议、链接等特定分支会停止传播。已有连点测试点卡片中心，且夹具给各终端都开启了鼠标报告。即使出现重叠，顶层终端也会先停止传播，覆盖不到这里的普通文字选择分支。见 [卡片双层监听](../../apps/native/desktop/src/workspace.rs#L23238)、[移动中终端挂载](../../apps/native/desktop/src/workspace.rs#L23082)、[叠放顺序](../../apps/native/desktop/src/workspace.rs#L23717)、[终端左键处理](../../apps/native/desktop/src/terminal_surface.rs#L3123)、[终端鼠标报告](../../apps/native/desktop/src/terminal_surface.rs#L2541)、[连点测试](../../apps/native/desktop/src/workspace_card_focus_tests.rs#L543)、[终端模式夹具](../../apps/native/desktop/src/workspace_card_focus_tests.rs#L1920)。
- **建议。** 让新模式的顶层卡判定延伸到真正消费鼠标或获取键盘焦点的终端入口。用两个真实挂载的终端检验重叠点的点击和下一键，只允许 B 收到。改动需保留正常终端选择、滚轮和空白拖动画布。

### P2 · 滚轮只挪了一点，普通悬停能吞掉剩余整段留白（源码与数值确认，新问题）

- **触发。** 三张卡各宽 620 px，视口宽 2,000 px。重排后 B 留在左侧，逻辑滚动为 632 px，自然滚动上限为 0。向正常范围滚 24 px，先得到 608 px。随后把鼠标移到中间区域的另一张可见卡 C，触发普通预览，也可以移出再回到 C。此时尚未滚完留白，且没有边缘巡航。
- **后果。** 普通悬停的第一帧把 608 px 当作 0 计算，再把 0 写回实际滚动。卡片会突然横移约 608 px，临时留白被清除。此前滚轮只请求移动 24 px，普通预览额外接管了画布。
- **证据。** `move_carousel` 清掉点击锚并将剩余留白交给 `Browse`。鼠标进中部后 `edge_intent` 解除边缘阻止。悬停另一卡设置 `hover_follow_until`，渲染里只有边缘巡航会从缓冲内的实际偏移起步。普通预览先取 `scroll.clamp(0., max_scroll)`，再以该结果覆盖实际 `scroll`。用固定卡宽复算得内容宽 1,904、自然上限 0、滚轮后 608、预览后 0。现有测试只检查滚轮和画布拖动步长，以及明确进入边缘和新卡揭示。见 [滚轮和拖动画布](../../apps/native/desktop/src/workspace.rs#L10254)、[中部解除边缘阻止](../../apps/native/desktop/src/workspace.rs#L10350)、[普通悬停](../../apps/native/desktop/src/workspace.rs#L10437)、[渲染中的截断](../../apps/native/desktop/src/workspace.rs#L22625)、[滚动测试](../../apps/native/desktop/src/workspace_card_focus_tests.rs#L450)。
- **建议。** 剩余留白期间让普通悬停更新预览宽度。滚轮、拖动和明确导航继续从当前实际偏移接管。左右各测一次“滚一步、悬停另一卡、移出画布”。

### P2 · 真实画面已命中正在移动的卡，第一次按下仍可被吞掉（源码确认，旧规则在新模式中违反规格）

- **触发。** 在重排前把鼠标停在另一张卡或两卡之间。等一张未选中的卡滑到鼠标下，保持鼠标不动并按下。最后一次物理鼠标移动记录的卡片 ID 与这帧判出的顶层卡不同。
- **后果。** 第一击只更新缓存的鼠标目标，并停止传播。卡片及终端都没有激活，需要再点击一次。
- **证据。** 新模式先用上一幅实际绘制的槽位、位移和层级校验当前命中，再无条件走旧的 `click_requires_confirm`。它仍比较物理鼠标移动时记录的 `pointer_card`。命中实际卡后，提前返回发生在 `activate_session_card` 之前。连点测试的帮助函数主动发送 `MouseMove`，预先更新了这个缓存。见 [确认条件](../../apps/native/desktop/src/workspace.rs#L671)、[鼠标目标缓存](../../apps/native/desktop/src/workspace.rs#L10301)、[吞掉第一次点击的分支](../../apps/native/desktop/src/workspace.rs#L23275)、[测试点击帮助函数](../../apps/native/desktop/src/workspace_card_focus_tests.rs#L372)。
- **建议。** 新模式在当前绘制命中已确认时直接处理本次按下。旧模式继续沿用原确认规则。测试先移动鼠标一次，交换绘制帧，中间不再移动鼠标，断言第一击就发出目标请求。

### P2 · 重连只保住已经写入 Runtime 的点击（源码确认分支，实际断线窗口待复现）

- **触发。** 同一画布上从 A 点 B。桌面已接受点击并为 B 建立位置锚，但 Runtime 在写入 B 的焦点事务前掉线。重连的 `Ready` 因而仍报告 A。B 本身仍是这个画布里的可用卡。
- **后果。** 断线时 B 可继续显示为选中。新连接一就绪，画布选中身份回到 A，B 的锚在下一帧被清除。正在操作的窗口丢失了有效本地点击。若 UI 焦点已在 B，恢复后还需实测画布和键盘的焦点是否一致。
- **证据。** `send_at` 成功只表示进了写入队列，下一代连接不复用旧队列。换代时只保留 `CardOnReady`，丢掉已入队的 `Card(Some(request_id))`。点击锚只在断线中参与选中判定。收到 `Ready` 先把连接设为在线，再应用 Runtime 焦点。重发入口也只看 `CardOnReady`，渲染再按当前选中卡检查锚。现有重连测试手动把 `Ready` 的焦点写为 B，覆盖的是事务已提交但确认丢失的分支。见 [入队](../../apps/native/desktop/src/runtime_bridge.rs#L199)、[写入前复检](../../apps/native/desktop/src/runtime_bridge.rs#L668)、[换代清理](../../apps/native/desktop/src/workspace.rs#L7108)、[断线期间的选中身份](../../apps/native/desktop/src/workspace.rs#L15917)、[Ready 切回在线](../../apps/native/desktop/src/workspace.rs#L7498)、[重发入口](../../apps/native/desktop/src/workspace.rs#L8081)、[锚失效判定](../../apps/native/desktop/src/workspace.rs#L22400)、[重连测试夹具](../../apps/native/desktop/src/workspace_card_focus_tests.rs#L749)。
- **建议。** 将最后一次仍有效的点击延续到同一画布的新连接。若 Ready 已确认该会话，沿用原锚。若仍是 A，则复用已有的 Ready 后焦点流程再确认 B。换画布、目标停止或移除时作废。分别验收事务提交前和提交后失联。

### P3 · 自定义皮肤的实际圆角与新模式的命中计算不同（源码与数值确认，部分为旧限制）

- **触发。** 使用卡片圆角不同于 12 px 的自定义皮肤，点击圆角附近，或在卡片升起、缩窄时让落点进入圆角区域。对于距卡片左上各 4 px 的点，半径 12 px 的公式判命中，半径 15 px 的实际圆角裁掉该点。
- **后果。** 画布可能把已经裁掉的角算进卡体，在留白或与别卡重叠的点上选中错误对象。旧模式的共有命中函数已固定 12 px，新模式新增的锚定也用同一固定圆角来判断是否还保有实际命中。
- **证据。** 卡体渲染读当前皮肤半径，项目有 15 px 的现成夹具。几何命中和锚定调整共同硬编码 `CARD_RADIUS`。验收点做圆方程复算，半径 12 时距离约 11.31，半径 15 时约 15.56。见 [锚定的圆角计算](../../apps/native/desktop/src/workspace.rs#L451)、[通用命中函数](../../apps/native/desktop/src/workspace.rs#L652)、[卡体裁切](../../apps/native/desktop/src/workspace.rs#L23019)、[15 px 皮肤夹具](../../apps/native/desktop/src/workspace.rs#L25799)。
- **建议。** 新模式以实际绘制的同一圆角计算命中和补偿。补查两种半径的角点，且避开宽度拖柄和卡片按钮。

## 已核对的关键路径

- 偏好读取以合法 `mode` 为准，再读旧布尔值，最后默认原活动排序。切到手动用同一事务保存旧活动顺序的快照和偏好，保留待提交活动。Runtime 的新旧设置回执各自保持原结果类型。源码与迁移测试的预期一致。见 [偏好与事务](../../apps/native/core/src/session_graph.rs#L57)、[迁移测试](../../apps/native/core/tests/session_graph_contract/card_layout.rs#L179)。
- 同一连接内，成功点击的编号随导航快照返回。旧成功回执仍更新实际排名，需要同时匹配编号、场景与会话才会结束最新点击。较晚到的旧失败按编号丢弃。前一条导航若等待 worker 退出，后续成功导航及新设置回执沿队列发布。当前失败路径有实际回焦的定向断言，普通已挂载卡的 A→B→A 分支未发现编号串用。见 [Runtime 发布](../../apps/native/runtime/src/host.rs#L6406)、[设置回执排队](../../apps/native/runtime/src/host.rs#L7865)、[窗口确认](../../apps/native/desktop/src/workspace.rs#L7891)、[最新失败测试](../../apps/native/desktop/src/workspace_card_focus_tests.rs#L1052)。
- Runtime 仍走原会话焦点事务。旧会话离开且没有其他窗口仍将它记为活动时，才提交其待定排名。终端输入仍按发出事件的会话 ID 发送。读取模式和后台画面更新没有新增排名写入。见 [焦点事务](../../apps/native/core/src/hierarchy/navigation.rs#L245)、[Runtime 调用](../../apps/native/runtime/src/host.rs#L12377)、[输入路由](../../apps/native/desktop/src/workspace.rs#L9026)。
- 正常滚轮和拖动把当前原生偏移换回逻辑坐标，从实际偏移消费手势，两侧余量按绝对偏移重算。冷启动首帧只在自然范围内恢复和揭示选中卡。两条几何保存入口共用同一次自然范围投影计算 `scrollLeft` 与 `anchorViewportOffset`。切层级清除窗口局部补偿，分屏、连线板、停止与脱出使点击锚退出。见 [绝对几何](../../apps/native/desktop/src/carousel_motion.rs#L344)、[两字段保存](../../apps/native/desktop/src/workspace.rs#L10101)、[切层级](../../apps/native/desktop/src/workspace.rs#L16033)、[首帧恢复](../../apps/native/desktop/src/workspace.rs#L22592)、[分屏和失效目标测试](../../apps/native/desktop/src/workspace_card_focus_tests.rs#L1075)。
- 核对了旧模式的活动排序、手动拖动入口和 `5b5939b2` 的 `Browse` 锚定分支。新补偿在第三模式下开启。正常分屏和手动排序没有进入新补偿路径。延续了旧模式的点击确认和终端输入路径，其共享限制在上面按实际影响单列。
- 定向核对了原生主窗口和脱出窗口的边界。基线 Native 入口只持有一个主画布窗口句柄，Runtime 以 `MAIN_WINDOW_ID` 建立当前路径。脱出窗口复用单个会话终端，点击锚保存在画布 Workspace。普通图推送会更新排序，不会凭会话 ID 假冒点击回执。双主画布跨窗口广播没有本轮可用的原生入口，运行中的脱出与归还待实机验收。见 [画布焦点投影](../../apps/native/desktop/src/workspace.rs#L8341)、[Runtime 窗口身份](../../apps/native/runtime/src/host.rs#L4756)、[脱出窗口](../../apps/native/desktop/src/workspace_wiring.rs#L1746)。

## 待验证项

- macOS、Windows 实际画面与输入，包括重叠处的端到端终端输入 ID、被遮住的终端滚轮和滚动条、修饰键及触控板动量、IME、减弱动画、恢复遮罩、脱出归还和冷启动首个可见帧。
- 从真实 Runtime 管道在焦点入队后、事务提交前断开，再核对 Ready、画布选中、键盘输入和保存几何。已读的 Runtime 定向测试验证请求编号、失败回执和策略重启，桌面夹具验证人工注入后的状态。两者尚未连成这个故障时序。
- 设置在旧导航快照排队时保存或遇连接中断的实测反馈。现有源码会保留最后确认策略并在新投影恢复时重新对齐。没有从测试推断真实点击手感。
- 范围内的 `git diff --check` 已执行。只运行了最小数值复算，未构建或重跑测试套件，未启动 GUI。

## 我自己做的决定

- 按用户后果排序。错发终端输入优先于画布跳位，其次是丢掉一次点击、重连分支和圆角边界。对基线已有的处理，单列它在第三模式里如何影响当前规格。
- 以源码可推出的触发条件作证据，把真实窗口、输入设备与断线时机留给验收。测试只读其入口和断言，本轮没有修改产品代码。建议均沿用已选的三态方案与现有 Runtime/GPUI 路径。

## 修复复核

以 [执行者修复记录](card-position-review-fixes.md)、当前源码、定向测试及 Foreman 保存的实际日志为依据。以下状态仅针对原五项和这次要求核对的输入入口。

| 原疑点 | 状态 | 复核证据 |
| --- | --- | --- |
| 1. 重叠时底层终端截走输入 | **still open** | 原复现已关闭。新模式把顶层命中传入终端，鼠标按下、滚轮和无按键鼠标报告都检查归属。测试验证上层普通选择和键入、上下两层互换鼠标协议、底层「回到输入区」按钮均不再穿透。终端自己的历史读取失败横幅仍有一个被遮按钮漏口，见下文。见 [画布绑定](../../apps/native/desktop/src/workspace.rs#L8895)、[终端入口](../../apps/native/desktop/src/terminal_surface.rs#L3173)、[重叠测试](../../apps/native/desktop/src/workspace_card_focus_tests.rs#L2030)。 |
| 2. 滚轮后普通悬停吞掉留白 | **fixed** | 仍有留白且没有边缘巡航时，渲染在消费悬停状态前清掉自动跟随及退出恢复，仍允许卡片预览变宽。前后留白测试各取六帧，覆盖滚轮后进入另一卡和移出画布。原边缘巡航、新卡揭示测试仍通过。见 [留白时的悬停处理](../../apps/native/desktop/src/workspace.rs#L22719)、[两侧测试](../../apps/native/desktop/src/workspace_card_focus_tests.rs#L2258)、[边缘和揭示测试](../../apps/native/desktop/src/workspace_card_focus_tests.rs#L970)。 |
| 3. 卡滑到静止鼠标下，首击被吞 | **fixed** | 新模式通过当前绘制命中检查后直接进入激活。旧的再次确认只用于已有路径。测试把指针停在间隙，直到 A 滑到落点，中途没有再发送 MouseMove。首击只请求 A，随后键入也只送至 A。见 [首击分支](../../apps/native/desktop/src/workspace.rs#L23337)、[静止指针测试](../../apps/native/desktop/src/workspace_card_focus_tests.rs#L2357)。 |
| 4. 焦点事务提交前断线导致本地点击丢失 | **fixed** | 换代时保留有效点击并转为待 Ready。Ready 仍报告 A 时以新请求号重发 B。Ready 已报告 B 时直接结算。切画布、停止、移除或更新的导航都使旧意图作废。夹具确实更新连接代次，验证了旧代失败不会清掉 B，断线键入不补发，恢复后键入仍到 B。真实管道故障注入另属验收边界。见 [换代保留](../../apps/native/desktop/src/workspace.rs#L7129)、[Ready 结算](../../apps/native/desktop/src/workspace.rs#L8109)、[连接代次夹具](../../apps/native/desktop/src/runtime_bridge.rs#L198)、[重连定向测试](../../apps/native/desktop/src/workspace_card_focus_tests.rs#L2439)。 |
| 5. 实际皮肤圆角与命中不同 | **fixed** | 新模式用当前绘制半径判定卡体、顶层命中和补偿落点。测试核对同一距左上各 4 px 的点在 12 px 下激活 C、在 15 px 下不激活，并验证 15 px 下已接受的右下角落点在收窄和抬升时仍命中。旧模式仍沿用原来半径。见 [绘制半径选择](../../apps/native/desktop/src/workspace.rs#L22440)、[顶层命中](../../apps/native/desktop/src/workspace.rs#L10043)、[补偿求解](../../apps/native/desktop/src/workspace.rs#L22650)、[定向点击测试](../../apps/native/desktop/src/workspace_card_focus_tests.rs#L2606)、[动态形变测试](../../apps/native/desktop/src/workspace_card_focus_tests.rs#L916)。 |

### 第一项余下的最小触发路径

1. 让 A 的终端显示「读取不到更早的记录」横幅，保留「重试」和关闭按钮。可以用已有终端测试的失败状态，测试中已构造可继续使用的终端网格与横幅。见 [失败状态夹具](../../apps/native/desktop/src/terminal_surface.rs#L4083)。
2. 沿已有重叠夹具，让 A 在普通文字选择的 B 下方滑过。取重叠帧，在 A 的隐藏关闭按钮处按下并松手，断言 `carousel_hit` 是 B。B 该处为普通终端区域，无自己的浮层或滚动条。见 [重叠构造](../../apps/native/desktop/src/workspace_card_focus_tests.rs#L2003)。
3. **预期**只有 B 处理点击，A 的横幅保持。**按源码可达的结果**是 A 的关闭回调仍被调用，清除 A 的历史失败状态。同处换成「重试」可发起 A 的历史读取。B 的普通选择不会像鼠标报告那样停止冒泡。GPUI 的按钮命中允许同一位置的多个普通命中框参与分发，且 `on_click` 从自己的按下与松手状态产生点击。A 的失败横幅仍无条件停止左键按下冒泡，它的两个按钮共用直接执行动作的回调。外层终端按下过滤和已修复的页脚按钮检查均未包住该回调。见 [横幅和按钮](../../apps/native/desktop/src/terminal_surface.rs#L1493)、[共用点击回调](../../apps/native/desktop/src/session_history_seam.rs#L1713)、[重试及关闭副作用](../../apps/native/desktop/src/terminal_surface.rs#L1360)。GPUI 0.2.2 `window.rs:775、3703` 和 `elements/div.rs:2134、2212` 对应命中、冒泡和点击生成。此路径为静态复核，未执行这个组合用例。

只需把失败横幅的按下拦截和鼠标点击接到已存在的顶层命中检查，再用上述重叠点断言 A 无动作。保留横幅可见时的原操作和键盘触发。

### 拖拽及证据边界

- 起手按下先检查顶层命中。已起手的普通选择继续按 `selecting` 更新，鼠标协议拖动按已按下的按钮位路由，滚动条按自己的拖动状态更新。松手仍由原终端的窗口级捕获收尾，不按松手时鼠标下的卡重新选择目标。源码未发现此次过滤截断已起手手势。定向测试覆盖普通选择延伸，以及协议的按下和松手分别产生 `M`、`m`。跨卡或出视口松手的设备验证仍待验收。见 [选择状态](../../apps/native/desktop/src/terminal_surface.rs#L2137)、[滚动条松手](../../apps/native/desktop/src/terminal_surface.rs#L2404)、[拖拽和释放分发](../../apps/native/desktop/src/terminal_surface.rs#L3357)、[输入事件断言](../../apps/native/desktop/src/workspace_card_focus_tests.rs#L2101)。
- 读回 `review-red.log` 的 6 项失败、`review-overlap-footer-actual.log` 的页脚定向失败、`review-card-suite-final.log` 的 30 项通过，以及终端 63、Core 5、Runtime 3 项通过记录。它们证明已覆盖的测试场景。本轮未重跑套件、未操作前台 GUI。真实 Runtime 事务前失联、IME、触控板和平台窗口实测仍待验收。

### 我自己做的决定

- 以原触发路径是否关闭判定状态。重叠项保留 `still open`，因为同一个终端内仍有可定位的被遮按钮漏口，同时保留原终端体和页脚用例已修复的结论。
- 将验证限制在这五项、直接相邻的终端按钮与手势生命周期。把新增漏口标为可从源码推导，保留实际组合复现与设备验收的边界。
