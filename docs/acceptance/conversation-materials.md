# 会话输入材料验收

2026-12-12 · B 线第二轮 · [输入规格 §5](../superpowers/specs/2026-12-12-conversation-composer-design.md) · [技术边界 §6](../design/conversation-composer-technical.md)

## 用户能确认什么

预览给出接收方、账号、卡片和逐项范围。路径只传名称，目录不遍历。原件显示类型和字节数，选段显示来源、条数和实际文字。选中材料只做本地准备。无授权时隐藏旧预览，整条阻断，保留可移除的材料标识。

同卡切换路由后，旧确认失效。点「重新核验」只请求新预览。整组展示新目的地和内容后，用户明确确认才更新草稿，发送仍需独立操作。任一项撤权、变化、未决、已交付，或预览期间改了草稿，确认失败且保留原目标、顺序和锚点。不跨用户、工作区、卡片转移。原用户、工作区和卡片的归属只存摘要，不能充当授权凭证。

## 接入顺序

1. 文件选择用 `cx.prompt_for_paths(MaterialTray::picker_options())`，结果交 `MaterialTray::pick(paths)`。拖入用 `MaterialTray::bind_drop(composer, handler)`。仅在已协商安全内存通道时处理 `MaterialTray::paste(&item)`，返回 None 继续原文本粘贴。选择、拖入和粘贴共用本地准备流程。图片先在后台用 `MaterialTray::valid_image(bytes, max_bytes)` 检查原始数据。失败保留失败提示并阻断整条，不把失败项筛掉后发送。
2. owner 注入当前可信 Context，包括目标身份、路由代次、能力限制、授权根、精确路径和目的端可达性。只从根问答可见文字构造 Source，剔除系统、工具、推理、子对话和附件。默认使用 Group::Same，显式展开才加载 Other。先 candidates 过滤，再做计数和展示。Selection::Quote 的空 ids 在预览时固定为最近一组消息 ID。Text 使用 UTF-8 字节范围，Path 与 File 分开。
3. `preview(&ctx, &selection, &sources)?` 的 destination 和 summary 构成 MaterialTray 的行。确认后 `draft.add(p)?`，按返回的 ID 建立正文锚点。重开用 `MaterialDraft::restore(saved)`，需要重新附加剪贴板图片；单项替换用 `replace(id, p)`。只保存 `draft.save()`，不保存预览或原生块。
4. 收到 Intent::Recheck 后，按下例在 owner 保留本次批次。行 ID 只用于定位，不能作为发送许可。原卡输入代次及正文版本仍由集成复查。

```rust
let batch = draft.repreview(&ctx, &sources)?;
for (id, p) in batch.rows() {
    // 按 id 展示 p.destination() 和 p.summary()，等用户确认整组。
}
// 仅在明确确认后重新获取最新授权，失败时丢弃临时预览。
draft.reconfirm(batch, &fresh_ctx, &fresh_sources)?;
// 仅在另一次发送操作中执行。任何 Err 均不得调用适配器。
let out = draft.prepare(&latest_ctx, &latest_sources, &op_id)?;
for (id, block) in out.ids.iter().zip(out.blocks()) {
    // 按对应锚点合并，不对摘录做指令解析。
}
// 写前校验后整批发送。只有确定送达或确定未送达才结算。
draft.finish(&op_id, delivered);
```

## 四家输入依据和限制

| 目标 | 已核对的本地协议依据 | 已验证范围 |
|---|---|---|
| Claude | 本机 @anthropic-ai/sdk 的 resources/messages/messages.d.ts 第 95–104、463–470、494–498 行 | user.message.content 的 base64 图片和 PDF document |
| Codex | 本机禁网生成的 app-server v2/UserInput.ts，见 apps/native/target/materials/schema/v2/UserInput.ts | turn/start 的 input 使用 image.url 数据 URL，未证明支持通用文档 |
| Antigravity | agent-client-protocol 5.6.1 的 v1::schema::ContentBlock | ACP prompt 图片块经真实协议类型反序列化。需目标协商图片能力 |
| DSH | [SDK 取证说明](../research/dsh/2026-12-12/sdk/report.md)，0.2.2-rc.1 的 sdk-protocol/lib/types/types.d.ts 第 72–89 行，sdk-jsonrpc-server/lib/index.js 第 318–332、504–516 行 | session/prompt 的 contentBlocks 接受 image、data、mimeType，需有附件库。现有适配器仍拒附件 |

上述结果只证明离线材料块形状。无可靠 MIME、大小、数量、路径可达性或字面文本处理能力时阻断相应选项。除 Claude PDF 外，原件文档均拒绝。只在用户另选时发送路径或文字。

## 图片检查与资源边界

先受当前目标声明的原始字节限额约束。单边不超过 8192 像素，总像素不超过 16,777,216。桌面复用 image 的解码限制及 128 MiB 输出预算，不能视作整个进程的内存上限。运行时在预览和提交时对实际读取的字节独立检查。PNG 核对块边界、CRC、zlib 流、普通扫描行长度和过滤器，以 16 KiB 分段解压。GIF、JPEG、WebP 检查帧结构、尺寸和边界，不保证任意损坏都可检出。静态图以外的格式只有本机可解码且通过运行时检查时才能开放。桌面完整解码接口需集成接线，不能仅凭扩展名或运行时结构检查跳过。二进制和 base64 均不进入草稿协议。

## 离线复测

macOS 本树从仓库根执行。两个声明仍未集成时使用以下完整命令。已接线时跳过补丁应用和撤销，只设置独立构建目录并运行 cargo。原补丁另存于 apps/native/target/materials-evidence/declarations.patch。

```sh
(
set -e
export CARGO_TARGET_DIR="$PWD/apps/native/target/materials" CARGO_PROFILE_TEST_OPT_LEVEL=0
mkdir -p "$CARGO_TARGET_DIR"
export TMPDIR="$CARGO_TARGET_DIR"
patch_file="$CARGO_TARGET_DIR/materials-test.patch"
cat > "$patch_file" <<'PATCH'
--- a/apps/native/runtime/src/conversation/composer/mod.rs
+++ b/apps/native/runtime/src/conversation/composer/mod.rs
@@ -2,3 +2,4 @@
 pub(crate) mod handoff;
 pub(crate) mod operation;
 pub(crate) mod resolve;
+pub(crate) mod materials;
--- a/apps/native/desktop/src/lib.rs
+++ b/apps/native/desktop/src/lib.rs
@@ -69,3 +69,4 @@
 #[cfg(any(target_os = "windows", test))]
 pub mod windows_theme;
 pub mod windows_titlebar;
+mod conversation_materials;
PATCH
git apply --check "$patch_file"
git apply "$patch_file"
trap 'git apply -R "$patch_file"' EXIT
cargo test --manifest-path apps/native/Cargo.toml --offline --locked -j2 -p matou-native-runtime -p matou-native-desktop --lib materials
)
```

## 第二轮结果

macOS 本机，合成样本、离线模块测试。桌面 6 项、运行时 15 项通过，包含 1 项原有准入测试。桌面仅构造 GPUI 组件并核对意图，未打开正式应用。原始日志在 apps/native/target/materials-evidence 下，b2-red 记录初版错误接受残缺图、替换失败却修改目标的两项失败，b2-red-api 和 b2-red-ui 记录新接口缺失，b2-green 记录联合复跑。

| 验收 | 实际证据 | 尚待验证 |
|---|---|---|
| AC-01 | 选择和拖入形成相同文件意图，粘贴路径留给文本编辑器。预览构造不派发意图。纯图片生成四家原生块，Claude PDF 通过，其他三家拒绝 PDF | 系统选择、实际粘贴拖入、安全内存通道、提供方接收及端到端零外发 |
| AC-02 | 中文空格、目录不展开、越界链接、撤回可达授权、显式 UTF-8 文件选段 | Windows 跨盘、真实远端路径和权限 |
| AC-03 | 同名区分、拒绝自引及伪造 ID、跨账号和工作区隔离、跨 Agent 显式筛选、固定消息 ID | 真实账号授权和历史来源 |
| AC-04 | 换卡、文件和选段变化、失败重试、旧回执、重启脱敏、未决阻断 | 真实存储和传输中断 |
| AC-05 | route_confirmation_is_atomic_and_preserves_two_anchors 等覆盖两项材料、撤权、重新确认、保序、跨卡及恢复后归属。changed_action_only_requests_new_review 核对按钮仅请求复查 | 卡片接线、实际按钮位置与交互、写前最终复核 |
| AC-06 | corrupt_rasters_never_become_attachments 拒绝 GIF 头、残缺 JPEG/WebP、截断及损坏 PNG 和超大尺寸。desktop_decode_checks_real_pixels_and_budget 验证合成 PNG 像素解码和字节预算 | 各格式真实样本兼容性、实机内存峰值和解码接口接线 |
