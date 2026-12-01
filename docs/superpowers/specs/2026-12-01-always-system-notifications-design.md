# 系统通知「始终发送」与通知声音 / 自定义音效设计（方案 A）

2026-12-01 · 方案 A（已选定 · 已结合 Codex 审阅、macOS 15.6 实测日志与交互稿定稿）

## 意图与要解决的问题

1. **前台/聚焦卡片漏通知**：用户在看副屏网页、远程桌面或短暂离开时，窗口焦点常仍停在码头甚至当前卡片上。现有规则同时拦截「码头在前台」与「当前聚焦卡片」，导致收不到系统通知。
2. **自定义提示声音**：用户希望在「设置 › 通知」里管理通知声音，除了系统默认音，还支持精选内置提示音和导入本地自定义音频（例如塞尔达“呀哈哈！”等 `.mp3`/`.wav` 短音效），并支持一键试听。

### 关于「macOS 同编号静默覆盖」的实测结论（已排除）

在 macOS 15.6（Darwin 24.6.0）上对同一会话编号间隔 8.5 秒连续投递两条通知并核对 `usernoted` / `NotificationCenter` 系统日志，确认：
- 第 2 条同编号通知到达时，`usernoted` 内部先移除同编号旧记录，再以 `updatedExisting: false` 全新投递并请求 `banner (["badge", "sound", "alert"])`。
- 本机当时未弹横幅是 `donotdisturbd` 因 `isScreenShared=1`（屏幕共享/ToDesk）执行了系统「共享屏幕静音」策略。
- 因此**保持 macOS 现有同 `sessionId` 通知编号不变**，不引入额外的异步清理状态机。

## 目标与非目标

**目标：**
- 在「设置 › 通知」中落地两块核心设置（见交互稿 `docs/mockups/notification-settings-sound.html` 方案 A）：
  1. **系统通知**：主开关 + 子开关「始终发送系统通知」（开启后前台及聚焦卡片也投递系统通知）。
  2. **通知声音**：声音总开关（与通知中心底栏双向同步）+ 平铺清单（系统默认 + 4 款内置提示音 + 自定义音频列表，支持点击选中、一键试听、导入本地音频与删除）。
- 保证系统通知与自定义/内置音频播放**不漏响、不多响、不串音**。
- macOS 与 Windows 保持一致的开关语义与音频体验，且不新增外部 Cargo 依赖（离线锁仓可编译）。

**非目标：**
- 不改变应用内通知中心的未读红点规则（当前聚焦卡片仍记为已读，不凭空产生红点）。
- 不做按事件类型（完成/审批/出错）分别配声音（方案 C）。
- 不改变 5 秒防刷屏冷却、通知事件源或现有重启后回跳边界。

## 考虑过的方案

- **始终发送**：选定方案 A（主开关 + 子开关「始终发送系统通知」），排除三选一分段（权限禁用态更重）与空闲时长猜测（容易制造“有时弹有时不弹”）。
- **通知声音布局**：选定方案 A（平铺清单 + 右侧试听 + 底部导入按钮），排除方案 B（下拉框对比试听繁琐）与方案 C（按事件分音，当前阶段保持简洁）。
- **自定义音频播放路径**：选定「拷贝至 `<data_root>/notification-sounds/` + 应用侧原生播放 + 系统横幅静音」方案（支持 `.mp3`/`.wav`/`.m4a`/`.aiff`、双端统一、不改动系统 `~/Library/Sounds/` 目录）；系统默认音仍走系统通知自带声音。

## 设计细节

### 1. 设置界面（设置 › 通知，对齐交互稿方案 A）

页面副标题改为中性文案：`管理 AI 会话的系统通知时机与提示声音。` / `Manage when AI session notifications appear and how they sound.`

#### 区块一：系统通知
- **系统通知**（主开关，默认开，持久化 `<data_root>/notification-system`）：
  - 说明：`在 macOS 通知中心显示 AI 会话提醒，点击通知可回到对应卡片。`（Windows 对应中性文案）
- **始终发送系统通知**（缩进子开关，默认关，持久化 `<data_root>/notification-system-always`）：
  - 说明：`默认仅在码头不在前台时发送；开启后，即使码头在前台或正停在当前卡片，也会发送系统通知。`
  - 读盘规则：仅当文件内容精确等于 `b"1"` 时为开启；缺失、损坏或读失败均默认关闭。
  - 可用与键盘规则：仅在「系统通知可用、主开关开启、非只读、且未处于 `Authorization::Denied`（Windows `NotDetermined` 允许操作）」时可交互并进入 Tab 顺序（排在主开关之后）；其余情况置灰、不挂载 `wire_button`（移出 Tab 顺序），保留已存值待恢复后还原。若权限变化导致焦点落在禁用子开关上，移回可用控件。

#### 区块二：通知声音
- **开启通知声音**（主开关，与通知中心底栏「通知声音」共用 `<data_root>/notification-sound` 状态，双向同步）。
- **声音清单卡片**（声音总开关关闭或只读时置灰且不可交互）：
  - 分组「内置提示音」：
    1. `system` · **系统默认**（跟随 macOS / Windows 系统通知提示音）
    2. `marimba` · **清脆木琴**（轻快两连音）
    3. `chime` · **温和风铃**（柔和清亮泛音）
    4. `double` · **双音提醒**（清晰干脆）
    5. `chord` · **柔和和弦**（温暖收尾）
  - 分组「自定义声音」：列出用户已导入的自定义音频（带「自定义」标签、文件名/大小说明、右侧「试听」与「删除」按钮）；未导入时显示轻量引导文案。
  - 底部操作条：`+ 导入本地音频…` 按钮（调用 GPUI `cx.prompt_for_paths` 原生选文件框）+ 格式与大小提示（支持 MP3 / WAV / M4A / AIFF，单文件 ≤ 5 MB，导入后复制到码头目录保存）。
  - 交互反馈：点击某一行即选中并自动试听一次；点击「试听」立即播放（自动打断上一段正在试听的音效，不重叠）；导入成功自动选中并试听，导入失败（格式不支持、超过 5 MB、文件损坏无法解码）显示明确错误提示；删除当前正在使用的自定义声音时，自动回退到「系统默认」并删除本地副本文件。

### 2. 声音持久化与原生音频播放模块

新增桌面端模块 `apps/native/desktop/src/notification_sound.rs`（不引入新 Cargo 依赖）：
- **持久化**：
  - `<data_root>/notification-sound-config.json`（原子写入）：
    ```json
    {
      "selected": "system",
      "customSounds": [
        { "id": "custom-<id>", "name": "呀哈哈！.mp3", "fileName": "custom-<id>.mp3", "sizeBytes": 28416 }
      ]
    }
    ```
  - 自定义音频文件存放于 `<data_root>/notification-sounds/<fileName>`。
  - 读取容错：配置文件缺失/损坏、或选中 ID 不存在/对应文件丢失时，安全回退为 `"system"`，不报错不崩溃；单次导入文件上限 `5 * 1024 * 1024` 字节。
- **内置 4 款提示音**：
  - 纯 Rust 在内存中合成 44.1kHz 16-bit 单声道 PCM WAV（带平滑起止包络防爆音、克制音量）并 `OnceLock` 缓存，零二进制资产打包和版权问题。
- **跨平台原生播放与试听防重叠**：
  - **macOS**：通过既有 `objc` + AppKit `NSSound`（内置 WAV 走 `initWithData:`，自定义文件走 `initWithContentsOfFile:byReference:`）。全局持有当前活跃播放实例，新播放前先 `stop` 并正确 `release`，主线程安全调用，导入时同样用 `NSSound` 校验可加载性。
  - **Windows**：通过系统内置 `winmm`（`#[link(name = "winmm")]`，零新依赖）：内置 WAV 走 `PlaySoundW`（`SND_MEMORY | SND_ASYNC | SND_NODEFAULT`），自定义音频走 `mciSendStringW`（`close` → `open` → `play`，独立别名防重叠并在导入时校验可打开）；支持 `.mp3`/`.wav`/`.m4a`。
  - **系统默认**：保持既有 `NSBeep`（macOS）/ `MessageBeep(0)`（Windows），以及系统通知自身默认声音。

### 3. 触发条件与声音防重响规则

- **系统通知发送条件** `should_post_system(unread, enabled, always, app_active, authorized)`：
  - `always == false`：`unread && enabled && !app_active && authorized`
  - `always == true`：`enabled && authorized`
  - Windows 共享层维持 `authorized = true` 放行，交由 WinRT worker 实时检查 `Setting()`，保留首次安装 `NotDetermined` 路径。
- `SystemRequest` 增加 `allow_foreground: bool`：macOS 与 Windows 的 `post()` 仅在 `!request.allow_foreground && app_is_active()` 时拦截。
- **声音路由与防重响（区分「系统默认」与「非系统默认」）**：
  - 对每条进入通知列表的事件：
    - `event_allows_sound = event["sound"].as_bool() != Some(false)`
    - `in_app_sound = receipt.unread && sound_enabled && event_allows_sound`
    - `system_sound = sound_enabled && event_allows_sound`
    - `want_sound |= in_app_sound || (attempted_system && system_sound)`
  - **当选中声音为「系统默认」**：
    - `SystemRequest.play_sound = system_sound`；仅将 `system_sound == true` 的投递回执加入 `audible_system_requests`。
    - 若 `want_sound == true`：若任一带声系统请求被系统接受，跳过应用内 `NSBeep`/`MessageBeep`；否则播放一次应用内默认提示音兜底。
  - **当选中声音为「内置提示音」或「自定义音频」**：
    - `SystemRequest.play_sound = false`（系统横幅静音展示，彻底避免系统默认音与自定义音效同时响两声）。
    - 若 `want_sound == true`：本批通知统一由 `notification_sound` 播放一次选中音效（若自定义文件缺失或播放失败，降级播放一次系统默认音）。

## 验收标准

- **单元测试**：
  - `notification-system-always` 默认值（关）、精确 `b"1"` 解析、只读保护与持久化。
  - `should_post_system` 完整决策矩阵与声音路由矩阵（系统默认 vs 自定义音效、聚焦有声成功/失败、静音事件 `sound: false`、有声失败 + 静音成功混批）。
  - `notification_sound` 模块：4 款内置 WAV 合法性（RIFF/WAVE 头与非空采样）、JSON 配置读写与损坏回退、导入扩展名/5MB 大小校验、文件拷贝与删除当前选中自动回退 `"system"`。
  - 设置页：通知页副标题、两块布局、主开关/子开关/声音开关联动（含通知中心底栏同步）、禁用态移出 Tab 顺序、Windows `NotDetermined` 子开关可操作。
- **实机验证（macOS）**：
  - 打开「设置 › 通知」，确认视觉与交互对齐 `docs/mockups/notification-settings-sound.html` 方案 A。
  - 试听 4 款内置提示音，导入一个真实本地 `.mp3` / `.wav` 文件（如“呀哈哈！”）试听、切换、重启后确认持久化、删除后确认自动回退并清理副本。
  - 开启「始终发送系统通知」（并开启 macOS「共享屏幕时允许通知」），在码头前台且聚焦当前卡片时触发真实通知：确认弹出系统横幅、只响一次选中的自定义声音（不叠加系统叮声）、应用内铃铛不新增未读红点、点击通知回到对应卡片。
- **门禁**：`cargo test --manifest-path apps/native/Cargo.toml -p matou-native-desktop --offline --locked`（及新增单测）通过；修改/新增文件通过标识符规范检查。
