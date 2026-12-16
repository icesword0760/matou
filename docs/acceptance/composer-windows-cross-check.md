# 会话输入区 · Windows x64 交叉检查

2026-12-13，集成树 5220f291 加未提交改动，正常退出保稿第一轮。**没有 Windows 实机运行结果。** 首轮检查 Windows 条件编译下的 Rust 类型和构建脚本，后续另行链接两个单元测试程序。不验证正式应用链接、DLL 实际加载或操作效果。

## 环境和复跑

在 Apple Silicon macOS 上用已安装的 `x86_64-pc-windows-msvc` Rust 目标、LLVM clang-cl 与本机既有 Windows SDK 和 CRT 头文件。只向集成树补入已有、忽略的 `apps/native/terminal/vendor/ghostty-vt/windows-x86_64` 本地依赖副本，复制前确认没有软链，复制后目录比较一致。未下载、未修改原件。独立 target、临时空 HOME 和断网沙箱。脚本和本机记录相对 `.superpowers/sdd/composer-fourcards-1213/`，在项目根运行：

```sh
s=.superpowers/sdd/composer-fourcards-1213/windows-check.sh
bash "$s" -p matou-native-runtime --no-default-features --lib
bash "$s" -p matou-native-desktop -p matou-native-runtime --lib --bins
bash "$s" -p matou-native-desktop -p matou-native-runtime --features conversation-fake --tests
```

三次 `cargo check --target x86_64-pc-windows-msvc --locked --offline -j2` 均退出 0，有编译警告。分别见 `msvc.sn3VUn`、`msvc.qFODSC`、`msvc.VyLhgo`。初次使用 GNU 目标被 terminal/build.rs 拒绝，切换 MSVC 后依次遇到 C 头文件及终端依赖缺失，记录 `win-check.CmfdF5`、`msvc-check.VzYXut`、`sdk-check.vAQCE5`。未改产品代码绕过这些检查。

正常退出保稿第二轮增加控制提交状态及交接判断后，按相同顺序再次检查，三个命令均退出 0。记录分别为 `msvc.FwOCFx`、`msvc.D4BuQn`、`msvc.J9vYgl`。

## Windows 测试程序链接

终端合同修正后两包测试目标 `cargo check` 退出 0（`msvc.5qidqp`）。再以 `cargo test --no-run`、既有 SDK、lld-link、独立 target 生成单元测试程序。运行时 `link.ViRUlS` 和桌面 `link.6bqb45` 均成功。以下从根目录运行，不启动 Windows 程序：

```sh
d=.superpowers/sdd/composer-fourcards-1213
bash "$d/windows-test-link.sh" -p matou-native-runtime --features conversation-fake --lib
bash "$d/windows-test-link.sh" -p matou-native-desktop --features conversation-fake --lib
/usr/bin/python3 -I "$d/windows-link-check.py"
```

`windows-linked.Frp60d` 记录两份 EXE 与配套终端 DLL 的 SHA-256。三者均为 PE x64；DLL 与项目依赖逐字节相同。导入表还包括 VCRUNTIME140.dll 和系统运行库。二进制静态核对发现 17 个菜单交互、7 个重连顺序、5 个退出草稿和 11 个控制提交用例全名。只表示编入，不计为 40 项通过；未传出二进制、未启动测试机、未安装任何依赖。

## 不能从这次检查推断的行为

- `--tests` 不执行测试。桌面的 `runtime_bridge.rs` 中 `supervisor_tests` 仅编译于 macOS，包含跨进程四卡和退出测试；本次 Windows 检查不覆盖这些用例。
- `owner/materials.rs` 中原件授权路径限 Unix。Windows 编译成功不等于可从文件选择器、剪贴板或拖入发送材料。
- Windows 本地构建、启动、中文输入法、焦点、滚动、正常退出再打开、长会话及高负载按键至可见帧的延迟仍需在专用测试环境验证。未连接远端、未操作正式版。
