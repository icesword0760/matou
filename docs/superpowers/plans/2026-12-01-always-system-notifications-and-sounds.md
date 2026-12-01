# Always System Notifications & Custom Sounds Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add the "Always send system notifications" sub-toggle and full built-in + custom notification sound management (Plan A) to Matou's native desktop app across macOS and Windows.

**Architecture:** Introduce a dedicated zero-new-dependency `notification_sound` module for synthesized built-in WAV chimes, JSON/file persistence under `<data_root>/notification-sounds/`, and native macOS (`NSSound`) / Windows (`winmm`) playback. Wire `SystemRequest::allow_foreground`, `should_post_system`, unified sound deduplication, and bidirectional sound-toggle sync into `workspace.rs` and `system_notifications.rs`, then render Plan A's two-section Settings › Notifications page in `settings_shell.rs` using GPUI's native file picker.

**Tech Stack:** Rust, GPUI 0.2.2, macOS AppKit (`NSSound` / `UNUserNotificationCenter` via `objc` 0.2), Windows (`winmm` `PlaySoundW` / `mciSendStringW`, WinRT `ToastNotificationManager`), `serde_json`.

**Spec:** `docs/superpowers/specs/2026-12-01-always-system-notifications-design.md`
**Visual Mockup Baseline:** `docs/mockups/notification-settings-sound.html` (Plan A)

## Global Constraints

- Zero new external Cargo dependencies (`--offline --locked` builds and tests must succeed without modifying `Cargo.lock`).
- Follow Matou identifier hygiene rules (`AGENTS.md`): no retired external terminal product identifiers in filenames, code, tests, or copy.
- Keep existing macOS `UNNotificationRequest` per-session `identifier` unchanged (macOS 15.6 logs verified `usernoted` removes old delivered notifications before posting new alerts).
- Keep in-app notification center unread/read rules unchanged (focused card stays marked read; no spurious unread badge dot).
- Keep Windows fresh-install `Authorization::NotDetermined` delivery path intact (shared layer passes through to WinRT worker; sub-toggle remains interactive under Windows `NotDetermined`).
- `<data_root>/notification-system-always` defaults to off; only exact bytes `b"1"` enable it.
- Custom audio imports are copied into `<data_root>/notification-sounds/`, capped at 5 MiB (`5 * 1024 * 1024` bytes), validated before saving, and safe against missing/corrupted files or configs (auto-fallback to `"system"`).

## Review Focus

1. **Corrupted or truncated `notification-sound-config.json` / deleted custom audio file on disk** — must load cleanly with `"system"` selected and without panicking or losing other valid custom entries; playback of a missing file must fall back once to the system default beep.
2. **Importing an oversized (> 5 MiB), unsupported-extension, or fake-extension (e.g. text renamed to `.mp3`) audio file** — must be rejected cleanly with a localized error message without copying garbage into `<data_root>/notification-sounds/` or mutating the active selection.
3. **Mixed notification batch with silent (`sound: false`) + audible events, or focused audible event whose system post fails** — silent system delivery must never suppress audible fallback; audible system delivery must suppress duplicate in-app beep; non-system custom/built-in sound must silence the OS notification payload (`play_sound: false`) and play once through the app player.
4. **Disabling the main "System notifications" switch or losing macOS notification permission while keyboard focus is on the sub-toggle** — sub-toggle must drop out of keyboard Tab order (`wire_button` omitted), reject Enter/Space activation, preserve its stored preference value, and move focus to a valid control when permission changes.
5. **Toggling "Notification sound" in the notification-center footer while Settings › Notifications is open (and vice versa)** — both surfaces must immediately reflect the updated state and persist to `<data_root>/notification-sound`.

---

## File Structure

- **Create:** `apps/native/desktop/src/notification_sound.rs` — Built-in sound definitions & WAV synthesis, `<data_root>/notification-sound-config.json` & `<data_root>/notification-sounds/` persistence/import/delete, cross-platform playback (`NSSound` on macOS, `winmm` on Windows, system default fallback), and unit tests.
- **Modify:** `apps/native/desktop/src/lib.rs` — Export `pub mod notification_sound;`.
- **Modify:** `apps/native/desktop/src/system_notifications.rs` — Add `pub allow_foreground: bool` to `SystemRequest`, respect it in macOS and Windows `post()`, and update existing tests.
- **Modify:** `apps/native/desktop/src/workspace.rs` — Add `system_always` persistence, `sound_library: NotificationSoundLibrary`, updated `should_post_system` and sound routing/dedup logic, Settings › Notifications event handlers (always toggle, sound toggle sync, sound select/preview/import/delete), bidirectional sync from `toggle_notification_sound`, and unit tests.
- **Modify:** `apps/native/desktop/src/settings_shell.rs` — Neutral Notifications page subtitle, Plan A two-section UI (System Notifications + Always sub-toggle; Notification Sound toggle + Built-in/Custom flat list + Preview/Delete + Native File Picker import + inline error feedback), keyboard focus/disable handling, and unit tests.

---

### Task 1: Cross-Platform Notification Sound Module (`notification_sound.rs`)

**Files:**
- Create: `apps/native/desktop/src/notification_sound.rs`
- Modify: `apps/native/desktop/src/lib.rs:20-25`

**Interfaces:**
- Consumes: `std::fs`, `std::path::{Path, PathBuf}`, `serde_json`, macOS `objc`/`core_foundation` (`NSSound`, `NSData`, `NSBeep`), Windows `winmm`/`user32` (`PlaySoundW`, `mciSendStringW`, `MessageBeep`).
- Produces:
  - `pub const SYSTEM_SOUND_ID: &str = "system";`
  - `pub const MAX_CUSTOM_SOUND_BYTES: u64 = 5 * 1024 * 1024;`
  - `pub struct BuiltinSound { pub id: &'static str, pub zh_name: &'static str, pub en_name: &'static str, pub zh_desc: &'static str, pub en_desc: &'static str }`
  - `pub const BUILTIN_SOUNDS: &[BuiltinSound]` (`system`, `marimba`, `chime`, `double`, `chord`)
  - `#[derive(Clone, Debug, PartialEq, Eq)] pub struct CustomSound { pub id: String, pub name: String, pub file_name: String, pub size_bytes: u64 }`
  - `#[derive(Clone, Debug, PartialEq, Eq)] pub struct SoundSnapshot { pub selected: String, pub custom_sounds: Vec<CustomSound> }`
  - `#[derive(Debug, PartialEq, Eq)] pub enum ImportSoundError { UnsupportedFormat, FileTooLarge, Unreadable, InvalidAudio, StorageFailed(String) }`
  - `pub struct NotificationSoundLibrary` with methods:
    - `pub fn load(data_root: Option<PathBuf>) -> Self`
    - `pub fn snapshot(&self) -> SoundSnapshot`
    - `pub fn selected_id(&self) -> &str`
    - `pub fn uses_system_default(&self) -> bool`
    - `pub fn select(&mut self, id: &str) -> bool`
    - `pub fn import_from_path(&mut self, source: &Path) -> Result<CustomSound, ImportSoundError>`
    - `pub fn remove_custom(&mut self, id: &str) -> bool`
    - `pub fn play_selected(&self)`
    - `pub fn preview(&self, id: &str)`
    - `pub fn play_system_default()`

- [ ] **Step 1: Export module in `lib.rs` and write failing unit tests in `notification_sound.rs`**

Add `pub mod notification_sound;` to `apps/native/desktop/src/lib.rs`.
Write unit tests in `apps/native/desktop/src/notification_sound.rs` covering:
- `builtin_wavs_are_valid_pcm_and_nonempty`: every non-`system` built-in sound synthesizes bytes starting with `b"RIFF"` and `b"WAVE"`, valid PCM header, non-empty samples.
- `load_recovers_from_missing_and_corrupted_config`: missing file defaults to `"system"`; invalid JSON or unknown selected ID falls back to `"system"`; custom entries whose audio file was deleted on disk are pruned safely without panicking.
- `import_rejects_unsupported_extension_oversized_and_invalid_audio`: `.txt` -> `Err(UnsupportedFormat)`, > 5 MiB `.wav` -> `Err(FileTooLarge)`, plain text renamed to `.mp3` -> `Err(InvalidAudio)`, leaving `notification-sounds/` clean.
- `import_select_persist_and_delete_round_trip`: importing a valid synthesized `.wav` copies it into `<data_root>/notification-sounds/`, selects it, persists `notification-sound-config.json`, survives reload, and deleting the selected custom sound removes the disk file and resets `selected` back to `"system"`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test --manifest-path apps/native/Cargo.toml -p matou-native-desktop --lib notification_sound --offline --locked`
Expected: FAIL (unimplemented stubs / compile error).

- [ ] **Step 3: Implement WAV synthesis, config persistence, import/delete validation, and native playback in `notification_sound.rs`**

Key implementation details:
- Synthesize 44.1 kHz 16-bit mono PCM WAV for `marimba`, `chime`, `double`, `chord` with smooth attack/release envelopes (cached via `OnceLock`).
- Atomic JSON write (`tmp` + `rename`) for `<data_root>/notification-sound-config.json`; store copied audio in `<data_root>/notification-sounds/<id>.<ext>`.
- Allowed extensions: macOS `mp3`, `wav`, `m4a`, `aiff`, `aif`, `caf`; Windows `mp3`, `wav`, `m4a`. Validate readability/decodability via platform validator (macOS `NSSound::initWithContentsOfFile:byReference:`; Windows `mciSendStringW` open/close probe; unit tests on macOS exercise real `NSSound` validation with a valid `.wav` and an invalid fake `.mp3`).
- Playback:
  - macOS: hold current active `NSSound` pointer under a `Mutex` (dispatching/guarding on main thread or safely managing ObjC `autoreleasepool` + `stop`/`release` before starting new `NSSound`), `initWithData:` for built-in WAV bytes, `initWithContentsOfFile:byReference:` for custom files. Return `bool` indicating playback started so missing/broken files fall back to `play_system_default()`.
  - Windows: `PlaySoundW` (`SND_MEMORY | SND_ASYNC | SND_NODEFAULT`) for built-in WAV bytes, `mciSendStringW` (`close matou_notif` -> `open "<path>" alias matou_notif` -> `play matou_notif`) for custom audio files, falling back to `MessageBeep(0)`.
  - `play_system_default()`: `NSBeep()` on macOS, `MessageBeep(0)` on Windows.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test --manifest-path apps/native/Cargo.toml -p matou-native-desktop --lib notification_sound --offline --locked`
Expected: PASS (all `notification_sound` unit tests green).

- [ ] **Step 5: Commit Task 1**

```bash
git add apps/native/desktop/src/lib.rs apps/native/desktop/src/notification_sound.rs
git commit -m "feat(desktop): add notification sound synthesis, storage, and playback"
```

---

### Task 2: Foreground Delivery Toggle & Unified Sound Routing (`system_notifications.rs` + `workspace.rs`)

**Files:**
- Modify: `apps/native/desktop/src/system_notifications.rs:8-17,273-277,655-663,772-800`
- Modify: `apps/native/desktop/src/workspace.rs:2460-2506,2692-2718,2720-2890,4315-4325,5032-5178`

**Interfaces:**
- Consumes: `crate::notification_sound::{NotificationSoundLibrary, SoundSnapshot, SYSTEM_SOUND_ID}` from Task 1.
- Produces:
  - `SystemRequest::allow_foreground: bool`
  - `should_post_system(unread: bool, enabled: bool, always: bool, app_active: bool, authorized: bool) -> bool`
  - `Notifications::with_system_always_path(self, path: Option<PathBuf>) -> Self`, `Notifications::set_system_always(&mut self, enabled: bool)`, `Notifications::sound_library: NotificationSoundLibrary`
  - Helper `plan_batch_sound(...)` (pure testable decision helper covering system-default vs custom/built-in sound, mixed silent/audible batches, and focused fallback).

- [ ] **Step 1: Write failing unit tests in `workspace.rs` (`system_notification_tests`)**

Add tests asserting exact spec rules:
- `system_always_defaults_off_and_only_exact_one_enables`: missing file -> `false`, `"0"` -> `false`, `"1\n"` / `"true"` / corrupted bytes -> `false`, exact `"1"` -> `true`; `set_system_always(true)` writes `b"1"` and persists across reload.
- `should_post_system_matrix`: full truth table for `always = false` (`unread && enabled && !app_active && authorized`) and `always = true` (`enabled && authorized`, ignoring `app_active` and `unread`).
- `sound_routing_matrix`:
  - System default selected:
    - Focused card (`unread = false`) with `always = true` and `sound = true` sets `SystemRequest.play_sound = true`; if system accepts -> no in-app fallback; if system fails -> plays in-app fallback once.
    - Silent event (`sound: false`) sets `SystemRequest.play_sound = false` and its accepted receipt does NOT suppress fallback for another audible event in the same batch whose system delivery failed.
    - Audible event accepted suppresses in-app fallback even when another event failed.
  - Built-in or custom sound selected:
    - Always sets `SystemRequest.play_sound = false` (OS banner stays silent to avoid double chime).
    - Plays selected custom/built-in sound once per batch when any event qualifies (`in_app_sound || (attempted_system && system_sound)`).
    - Silent event (`sound: false`) alone does not trigger app sound.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test --manifest-path apps/native/Cargo.toml -p matou-native-desktop --lib system_notification_tests --offline --locked`
Expected: FAIL (signature mismatch / missing helpers).

- [ ] **Step 3: Implement `SystemRequest::allow_foreground` and `workspace.rs` notification/sound routing**

- In `apps/native/desktop/src/system_notifications.rs`:
  - Add `pub allow_foreground: bool` to `SystemRequest`.
  - macOS `post()`: guard `if !is_available() || authorization() != Authorization::Authorized || (!request.allow_foreground && app_is_active()) { return None; }`.
  - Windows `post()`: guard `if !request.allow_foreground && app_is_active() { return None; }`.
  - Update debug probe (`allow_foreground: false`) and Windows XML test struct literal.
- In `apps/native/desktop/src/workspace.rs`:
  - Add `system_always: bool`, `system_always_path: Option<PathBuf>`, and `sound_library: NotificationSoundLibrary` to `Notifications`.
  - Wire `<data_root>/notification-system-always` and `NotificationSoundLibrary::load(data_root.clone())` in `Workspace::new`.
  - Update `update_notifications` to use `should_post_system(receipt.unread, system_enabled, self.notifications.system_always, app_active, authorized)` and the unified sound decision helper (keeping `authorized = cfg!(windows) || system_notifications::authorization() == Authorization::Authorized`).
  - Replace direct `play_notification_sound()` calls with `self.notifications.sound_library.play_selected()` (or `NotificationSoundLibrary::play_system_default()` for system-default fallback).
  - In `toggle_notification_sound`, if `self.settings` is open, sync the new `sound_enabled` state into `SettingsShell` and call `cx.notify()`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test --manifest-path apps/native/Cargo.toml -p matou-native-desktop --lib system_notification --offline --locked`
Expected: PASS.

- [ ] **Step 5: Commit Task 2**

```bash
git add apps/native/desktop/src/system_notifications.rs apps/native/desktop/src/workspace.rs
git commit -m "feat(desktop): support always-on system notifications and unified sound routing"
```

---

### Task 3: Settings › Notifications UI (Plan A) & Native Audio Import (`settings_shell.rs` + `workspace.rs`)

**Files:**
- Modify: `apps/native/desktop/src/settings_shell.rs:1107-1115,2170-2185,2220-2305,3955-3970,4945-4960,5850-5988`
- Modify: `apps/native/desktop/src/workspace.rs:4670-4715`
- Modify (if needed for Tab assertions): `apps/native/desktop/examples/settings_shell_probe.rs`

**Interfaces:**
- Consumes: `NotificationSoundLibrary`, `BUILTIN_SOUNDS`, `SoundSnapshot`, `ImportSoundError` from Task 1; `Notifications` setters from Task 2.
- Produces:
  - `SettingsShellEvent` variants:
    - `SetSystemNotifications(bool)` (existing)
    - `SetSystemNotificationsAlways(bool)`
    - `SetNotificationSoundEnabled(bool)`
    - `SelectNotificationSound(String)`
    - `PreviewNotificationSound(String)`
    - `ImportNotificationSound`
    - `DeleteNotificationSound(String)`
  - `SettingsShell::configure_system_notifications(&mut self, enabled: bool, always: bool)` (or separate `configure_notification_settings(...)`) and `configure_notification_sound(&mut self, enabled: bool, snapshot: SoundSnapshot, error: Option<String>)`.

- [ ] **Step 1: Write failing tests for Settings › Notifications logic and focus/enable rules**

Add unit tests in `settings_shell.rs` verifying:
- Neutral subtitle copy for `SettingsPage::Notifications` (no "后台" / "background"-only wording).
- Sub-toggle interactivity helper: interactive ONLY when `available && system_enabled && !read_only && (authorization == Authorized || (cfg!(windows) && authorization == NotDetermined))`; disabled when main switch is off, `Denied`, unavailable, or read-only.
- Sound section interactivity: list/import disabled when `sound_enabled == false` or `read_only`.
- Error copy mapping for every `ImportSoundError` variant in Chinese and English.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test --manifest-path apps/native/Cargo.toml -p matou-native-desktop --lib settings_shell --offline --locked`
Expected: FAIL.

- [ ] **Step 3: Implement Plan A Settings › Notifications UI and wire all events in `workspace.rs`**

- In `apps/native/desktop/src/settings_shell.rs`:
  - Update `SettingsPage::Notifications` subtitle (zh/en) to neutral copy matching the spec.
  - Render Section 1 (`系统通知` / `System notifications`):
    - Main switch with updated neutral description + existing unavailable/denied/Windows notices.
    - Indented sub-row `始终发送系统通知` / `Always send system notifications` with `system_notification_always_toggle_focus`. When non-interactive, render dimmed switch WITHOUT `wire_button` (completely out of Tab order, immune to Enter/Space). When permission transitions to denied while focus is on the sub-toggle, move focus back to `system_notification_toggle_focus`.
  - Render Section 2 (`通知声音` / `Notification sound`):
    - Master switch `开启通知声音` / `Enable notification sound` synced with notification center footer.
    - Flat rounded card matching `docs/mockups/notification-settings-sound.html` Plan A:
      - Group header `内置提示音` / `Built-in sounds` + 5 selectable rows (`system`, `marimba`, `chime`, `double`, `chord`), radio dot, title + short description, right-aligned `试听` / `Preview` button.
      - Group header `自定义声音` / `Custom sounds` + imported custom sound rows (`自定义` / `Custom` badge, filename + KB size, `试听` / `Preview`, `×` delete button) or empty guidance text.
      - Footer bar with format/size hint (`MP3 / WAV / M4A / AIFF · ≤ 5 MB`) and `+ 导入本地音频…` / `+ Import audio…` button; inline error text if last import failed.
    - Light and dark mode tokens strictly from `self.theme.effective().palette()`.
- In `apps/native/desktop/src/workspace.rs`:
  - Configure initial notification + sound state when opening `SettingsShell`.
  - Handle all new `SettingsShellEvent` variants (respecting `self.read_only.is_none()`):
    - `SetSystemNotificationsAlways(always)` -> `set_system_always(always)` + sync settings view.
    - `SetNotificationSoundEnabled(enabled)` -> `set_sound(enabled)` + sync settings view & footer.
    - `SelectNotificationSound(id)` -> `sound_library.select(&id)` + `sound_library.preview(&id)` + sync settings view.
    - `PreviewNotificationSound(id)` -> `sound_library.preview(&id)`.
    - `ImportNotificationSound` -> open `cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some(...) })`, on selection call `sound_library.import_from_path(&path)`, on `Ok` clear error + preview + sync settings view, on `Err` pass localized error message to settings view.
    - `DeleteNotificationSound(id)` -> `sound_library.remove_custom(&id)` + sync settings view.
  - Check `settings_shell_probe.rs` compiles cleanly with updated `SettingsShell` API.

- [ ] **Step 4: Run full desktop test suite and probes build check**

Run:
- `cargo test --manifest-path apps/native/Cargo.toml -p matou-native-desktop --offline --locked`
- `cargo check --manifest-path apps/native/Cargo.toml -p matou-native-desktop --examples --offline --locked`
Expected: PASS with zero errors or warnings in touched code.

- [ ] **Step 5: Commit Task 3**

```bash
git add apps/native/desktop/src/settings_shell.rs apps/native/desktop/src/workspace.rs apps/native/desktop/examples/
git commit -m "feat(desktop): add always-on toggle and custom sound list to notification settings"
```

---

### Task 4: Verification, Identifier Hygiene & Real-Machine Acceptance

**Files:**
- Verify all touched files in Tasks 1–3.

- [ ] **Step 1: Run full test suite and identifier policy check on tracked/changed files**

Run:
- `cargo test --manifest-path apps/native/Cargo.toml -p matou-native-desktop --offline --locked`
- `node tooling/project-identifier-policy.mjs` (or check all newly created/modified source files contain zero retired identifiers)
Expected: All tests PASS, zero identifier violations in changed/new files.

- [ ] **Step 2: Real-machine macOS acceptance check**

Build debug/local signed `.app` bundle (without overwriting `/Applications/码头.app` unless user explicitly asks to install) and verify:
- Visual match of Settings › Notifications in both Light and Dark themes against `docs/mockups/notification-settings-sound.html` Plan A (capture screenshot evidence).
- Preview all 4 built-in sounds + import a real local `.wav`/`.mp3` custom sound, play it, restart to confirm persistence, delete it to confirm fallback to `"system"` and disk cleanup.
- Toggle "Notification sound" from Settings and from the notification center footer to verify bidirectional sync.
- Verify "Always send system notifications" sub-toggle disables & drops out of Tab order when main toggle is off, and restores its saved value when main toggle is turned back on.
- Verify foreground + focused card real notification delivery when "Always send system notifications" is enabled (confirming banner + single custom sound without double system chime + no new in-app unread dot).
