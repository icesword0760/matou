# 卡片第三种排序模式 · macOS 本地试用包

2026-12-05 已完成打包和签名验证，待监工在用户退出码头后安装。

## 产物

- 平台为 macOS arm64，版本为 `0.3.11`，提交为 `d421943577db02a1a1fbcbdcb4062c71319db63c`，父提交为 `459dc497`。此包仅供本机试用，未发布、未公证。
- App 路径为 `/Users/icesword/Documents/AIProjects/matou/apps/native/release/card-position-d4219435-local/码头.app`。
- 同目录包含 `Matou-0.3.11-mac-arm64.zip`、`Matou-0.3.11-mac-arm64.dmg`、`stable-mac.yml` 和 `SHA256SUMS-0.3.11-mac-arm64.txt`。

| 签名后的 App 内程序 | SHA-256 |
| --- | --- |
| `matou-native-desktop` | `c14ef257278727c9dac75e23104d8e038c3f97f8230d6e5c9a1cda44291dcd0a` |
| `matou-native-runtime` | `ee4fad0909e0c4fb706caa599dc04da306874e5eb0e3d3d6be0c6605b9f2adc9` |

两个程序都由现有打包脚本在新的独立 Cargo 目录中编译。已核对两条 SHA-256 均与 `apps/native/release/0.3.11` 的同名程序不同。编译前后 HEAD 均为 `d4219435`，受 Git 跟踪的文件无差异。

## 签名检查

- Authority 为 `Developer ID Application: Lu'an Yidayi Electronic Commerce Co.,Ltd. (JAKX72KQ6X)`，证书链为 `Developer ID Certification Authority` 和 `Apple Root CA`。
- Team 为 `JAKX72KQ6X`，Bundle ID 和签名 Identifier 均为 `com.matou.desktop`。App 的 Apple 安全时间戳为 `2026-12-05 21:03:53 +08:00`。
- App、runtime、model-router、账户引擎和 `libpython3.13.dylib` 的 Authority、Team、Identifier 和指定代码要求（DR）逐项与现装 `0.3.10` 一致。现装 App 从预检到验收的 `CDHash` 一致。
- 原始 App、ZIP 解压副本和 DMG 只读挂载副本均通过 `codesign --verify --deep --strict` 和 `package-native-mac.mjs --verify <app> --require-release-signature`。ZIP、DMG 和本地更新清单的 SHA-256 与清单一致。

App 的指定代码要求为

```text
identifier "com.matou.desktop" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] /* exists */ and certificate leaf[field.1.2.840.113635.100.6.1.13] /* exists */ and certificate leaf[subject.OU] = JAKX72KQ6X
```

## 复核日志

日志目录为 `/Users/icesword/.claude/agent-foreman/runs/matou-card-position-mac-01/logs/`。

- `preflight.log` 和 `installed-packager.json` 记录现装版签名基线。
- `package-mac.log` 记录编译、签名和归档副本的验证。
- `final-verification.log`、`final-packager.json` 和 `designated-requirements.log` 记录最终路径验签、身份比对和二进制哈希。

## 交接安装

用户正常退出码头并等后台进程结束后，监工在仓库根目录执行以下命令。

```sh
pnpm install:mac --source '/Users/icesword/Documents/AIProjects/matou/apps/native/release/card-position-d4219435-local/码头.app'
```

待实测项包括安装、重启、第三种排序的实际交互，以及更新前后的系统授权和文稿访问。当前打包验收期间未退出码头、未替换现装 App。
