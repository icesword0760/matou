# Matou Custom Skins Implementation Plan

> **For agentic workers:** Execute via `mt-foreman` (Codex主力执行 + 独立工作树隔离 + Claude 看代码与实机截图验收), task-by-task following TDD and verification gates. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement the complete `.matouskin` custom skin system for Matou Desktop so local Coding Agents can author 1:1 collab-grade skins (9 independent color zones, multi-stop gradients, full-color SVG decals, pixel-faded transparent illustrations, parameterized 45° chamfered notification drawer frame, bound terminal 16-color/cursor/history styling, live hot-reload, topbar quick switcher, Appearance settings with import audit/delete/fallback, and editorial dual-window PNG showcase posters).

**Architecture:** `matou-native-core` owns the `.matouskin` ZIP manifest schema (`matou-skin/v2`), security/pixel-budget/WCAG audit, `SKIN_SPEC.md` generation, and `<data_root>/skins/` CRUD; `matou-native-terminal` extends `Theme` for RGBA selection and default cursor style; `matou-native-desktop` replaces `&'static ThemePalette` with a versioned `Arc<ResolvedSkin>` backed by `resvg`/`tiny-skia` rasterized color decals, parameterized `canvas` chamfer frames, `notify` atomic hot-reload, full UI/platform migration, and a pure-Rust `tiny-skia` + `cosmic-text` PNG poster compositor.

**Tech Stack:** Rust (edition 2024), vendored GPUI `0.2.2`, Ghostty C shim, `zip` (deflate only), `notify`, `image` (png/jpeg/webp), `resvg` / `usvg`, `tiny-skia`, `cosmic-text`, `serde` / `serde_json`.

**Spec:** `docs/superpowers/specs/2026-12-01-custom-skins-design.md`

## Global Constraints

- Only `.matouskin` single-file ZIP archives are supported end-to-end (no folder drop-in, no raw JSON paste, no web-AI missing-image workflow, no UI fine-tune sliders, no built-in AI session launcher).
- Skins bind UI chrome and terminal together and lock appearance directly when active; factory defaults (`system` / `light` / `dark`) remain preserved with zero color regression against `theme_tokens.rs`.
- Skin storage path always derives from runtime `LaunchOptions.data_root` + `/skins` (never hardcoded `~/.matou/skins`).
- Security & memory caps: compressed archive `<= 15 MiB`, total uncompressed `<= 24 MiB`, file count `<= 64`, single image `<= 2560 × 2560`, total decoded pixels per skin `<= 12,000,000`, extensions strictly `.json/.png/.webp/.jpg/.jpeg/.svg`, SVG strictly offline with no `<script>`, `on*`, `foreignObject`, or external URLs.
- Brand & IP hygiene: all repository-tracked docs, schemas, fixtures, and verification skins use Matou-owned neutral names (`crimson-02`, `orbit-engine`) and original assets; `pnpm check:identifiers` must report zero violations on all touched/added files.
- Never commit or push automatically without explicit user approval.

## Review Focus

1. **Corrupt or half-written `.matouskin` overwritten live by an Agent**: Hot-reload must debounce, reject invalid ZIP/JSON/SVG/oversized pixels atomically, keep the previous `Arc<ResolvedSkin>` intact without visual flicker, keep export serving the last validated bytes, and surface a copyable error banner in Appearance settings. *(Pinned in Task 1 & Task 3)*
2. **Stale background decode finishing after a newer skin switch or reload**: Switching rapidly from Skin A -> Skin B -> Default (or two rapid reloads) must drop out-of-order decode results via monotonic `request_seq` so an older heavy skin never overwrites a newer selection. *(Pinned in Task 3)*
3. **Topbar decal colliding with crowded tabs or narrow windows**: When tabs expand or the window narrows below `min_free_width`, `decorations.topbar` must hide cleanly without pushing tabs into premature overflow or overlapping the quick-skin/keyboard buttons. *(Pinned in Task 4)*
4. **Deleting the currently active skin (or external file deletion from disk)**: In-app delete must show confirmation, delete `<data_root>/skins/<id>.matouskin`, clear `active_skin`, and fall back immediately to `theme.json.preference` across main, detached, and DAG windows; external deletion must degrade cleanly to factory default on next reload/restart. *(Pinned in Task 1 & Task 6)*
5. **macOS solid crimson sidebar washed out by `NSVisualEffectView` & Windows 138px titlebar / `ReplaceFileW` file lock**: macOS `backdrop: "solid"` must fully occlude/disable vibrancy to traffic-light edges without corrupting OS appearance observation; Windows must close archive file handles before atomic replacement and sync DWM + custom caption button colors. *(Pinned in Task 1 & Task 4)*

---

## File Structure Overview

- **Core (`apps/native/core/`)**
  - Create: `src/skin_pack.rs` — `SkinManifest` (`matou-skin/v2`), `SkinFill`, ZIP safe reader/writer, SVG sanitizer, WCAG contrast auditor + auto-brighten repackager, `SKIN_SPEC.md` generator, `<data_root>/skins/` store, extended `theme.json` preference (`ThemePreferenceFile`).
  - Modify: `Cargo.toml`, `src/lib.rs`.
- **Terminal & Runtime (`apps/native/terminal/`, `apps/native/runtime/`)**
  - Modify: `terminal/src/model.rs`, `terminal/src/ghostty.rs`, `terminal/native/ghostty_shim.c`, `runtime/src/protocol.rs`, `runtime/src/session.rs` — extend `Theme` with RGBA selection, search highlight, and `default_cursor_style` with DEC/OSC precedence.
- **Desktop Skin Engine & Decorations (`apps/native/desktop/`)**
  - Create: `src/skin_engine.rs` — `ResolvedSkin`, zone derivation, `SkinFill` multi-stop renderer, `resvg`/pixel-faded `RenderImage` cache with DPI LRU, `notify` watcher with `150ms` debounce and revision gating.
  - Create: `src/skin_decorations.rs` — non-interactive decoration layer elements (sidebar art, topbar trailing decal, settings header decal, notification drawer header-art / footer-decal / parameterized 45° chamfered `canvas` frame + notches).
  - Create: `src/quick_skin_popover.rs` — topbar quick-skin popover anchored left of keyboard icon.
  - Create: `src/skin_settings.rs` — Appearance & Skins settings page, Agent prompt modal, import preview & audit modal, delete confirmation, export/poster modal.
  - Create: `src/skin_poster.rs` — Route A pure-Rust `tiny-skia` + `resvg` + `cosmic-text` + `image` editorial dual-window 16:9 (`1920×1080`) & 3:4 (`1200×1600`) PNG generator.
  - Create: `assets/icons/palette.svg` — crisp linear palette icon for topbar quick switcher.
  - Modify: `Cargo.toml`, `src/lib.rs`, `src/assets.rs`, `src/theme_tokens.rs`, `src/workspace.rs`, `src/workspace_wiring.rs`, `src/workspace_drag.rs`, `src/tab_dialog_style.rs`, `src/sidebar_scrollbar.rs`, `src/footer_controls.rs`, `src/footer_claude_accounts.rs`, `src/context_rescue_ui.rs`, `src/codex_hud.rs`, `src/terminal_surface.rs`, `src/history_view.rs`, `src/session_history_seam.rs`, `src/session_history_markdown_render.rs`, `src/session_loader_text.rs`, `src/settings_shell.rs`, `src/claude_role_assignments.rs`, `src/provider_context_editor.rs`, `src/dispatch_settings.rs`, `src/dispatch_roles_panel.rs`, `src/context_optimizer_settings.rs`, `src/rename_input.rs`, `src/card_context_menu.rs`, `src/quit_confirmation_dialog.rs`, `src/update_popover.rs`, `src/workspace_board.rs`, `src/dag_canvas.rs`, `src/dag_window.rs`, `src/detach_window.rs`, `src/project_instructions.rs`, `src/team_member_card.rs`, `src/egress_panel.rs`, `src/macos.rs`, `src/main.rs`, `src/windows_theme.rs`, `src/windows_titlebar.rs`.

---

### Task 1: Core `.matouskin` Format, Safe ZIP/SVG Validation, Audit & Store

**Files:**
- Modify: `apps/native/core/Cargo.toml`
- Modify: `apps/native/core/src/lib.rs`
- Create: `apps/native/core/src/skin_pack.rs`
- Test: `apps/native/core/src/skin_pack.rs` (unit tests)

**Interfaces:**
- Consumes: `flate2`, `crc32fast`, `serde`, `serde_json`, `sha2`, newly added `zip = { version = "2", default-features = false, features = ["deflate"] }`.
- Produces:
  - `pub struct SkinManifest` (`matou-skin/v2` with 9 zones: `sidebar`, `topbar`, `canvas`, `card`, `terminal`, `history`, `settings`, `notification_drawer`, `popover`, `footer` — note `card` and `terminal` separate, matching spec §4.2, plus `decorations` and whitelisted `overrides`)
  - `pub enum SkinFill { Solid(u32), LinearGradient { angle_deg: f32, stops: Vec<(u32, f32)> } }`
  - `pub struct ValidatedSkinPack { pub id: String, pub manifest: SkinManifest, pub assets: HashMap<String, Vec<u8>>, pub raw_zip_bytes: Vec<u8>, pub audit: SkinAuditReport }`
  - `pub struct SkinAuditReport { pub security_ok: bool, pub zone_coverage: (usize, usize), pub contrast_warnings: Vec<ContrastWarning>, pub unknown_override_paths: Vec<String>, pub asset_statuses: Vec<AssetStatus> }`
  - `pub fn parse_and_validate_skin_pack(id_hint: &str, bytes: &[u8]) -> Result<ValidatedSkinPack, SkinPackError>`
  - `pub fn auto_brighten_skin_pack(pack: &ValidatedSkinPack) -> Result<ValidatedSkinPack, SkinPackError>`
  - `pub fn sync_skin_spec_doc(data_root: &Path) -> io::Result<PathBuf>`
  - `pub fn build_agent_skin_prompt(data_root: &Path, locale: InterfaceLocale) -> String`
  - `pub fn list_installed_skins(data_root: &Path) -> Vec<InstalledSkinEntry>`
  - `pub fn install_skin_pack(data_root: &Path, target_id: &str, raw_bytes: &[u8], conflict: InstallConflictPolicy) -> Result<String, SkinPackError>`
  - `pub fn delete_skin_pack(data_root: &Path, id: &str) -> io::Result<()>`
  - `pub fn read_theme_config(data_root: &Path) -> io::Result<ThemeConfig>` & `pub fn write_theme_config(data_root: &Path, config: &ThemeConfig) -> io::Result<()>` (atomic write, Windows `ReplaceFileW`-compatible retry)

- [ ] **Step 1: Add `zip` dependency (deflate-only) and expose `pub mod skin_pack` in `matou-native-core`**

Add `zip = { version = "2", default-features = false, features = ["deflate"] }` to `apps/native/core/Cargo.toml` and `pub mod skin_pack;` to `apps/native/core/src/lib.rs`.

- [ ] **Step 2: Write failing unit tests in `apps/native/core/src/skin_pack.rs`**

Write tests covering:
- `parses_valid_v2_skin_pack_and_computes_wcag_audit`: valid ZIP with `skin.json` + PNG + clean SVG parses with `security_ok == true` and `contrast_warnings.is_empty()`.
- `rejects_path_traversal_oversized_zip_bad_ext_and_unsafe_svg`: asserts `Err` for `../evil.png`, duplicate normalized entry names, `.js` file, `>15 MiB` zip, `>64` files, `<script>`, `onclick=`, `foreignObject`, and `http://` SVG href.
- `detects_low_contrast_and_auto_brighten_repackages_valid_zip`: low-contrast `card.title_text` (`2.1:1`) produces a warning; `auto_brighten_skin_pack` adjusts it to `>= 7.0:1`, re-encodes valid `.matouskin` ZIP bytes, and re-validating passes with zero contrast warnings.
- `slug_validation_rejects_reserved_names_and_handles_copy_suffix`: rejects Windows reserved names (`CON`, `NUL`), creates `-2` copy on `InstallConflictPolicy::KeepBoth` and updates inner `skin.json.id`.
- `theme_config_migrates_legacy_preference_and_persists_active_skin`: legacy `{"preference":"dark"}` reads as `active_skin: None`; writing `active_skin: Some("crimson-02")` round-trips atomically and recovers cleanly on corrupt JSON.
- `agent_prompt_and_spec_embed_resolved_data_root_not_hardcoded_home`: verifies `build_agent_skin_prompt` and `sync_skin_spec_doc` embed the exact passed `data_root` (including custom `--data-root` and Windows-style paths) and package instructions.

- [ ] **Step 3: Run tests to verify they fail**

Run: `cargo test -p matou-native-core skin_pack`
Expected: FAIL (module/functions not yet implemented).

- [ ] **Step 4: Implement `apps/native/core/src/skin_pack.rs`**

Implement all schema structs (`SkinManifest`, `SkinFill`, 9 zone structs, `SkinDecorations`, `NotificationDrawerFrameSpec`), ZIP security bounds (`15 MiB` compressed / `24 MiB` uncompressed / `64` files / whitelist extensions), SVG XML security scan, PNG/JPEG/WebP header dimension pre-check (`<= 2560×2560`, total `<= 12,000,000` pixels), WCAG relative luminance & contrast ratio checks across composite zone backgrounds (worst-case gradient stop included), `auto_brighten_skin_pack`, atomic file replacement (with Windows overwrite/retry semantics), `SKIN_SPEC.md` full specification text, and `build_agent_skin_prompt`.

- [ ] **Step 5: Run core unit tests to verify pass**

Run: `cargo test -p matou-native-core skin_pack`
Expected: PASS (all `skin_pack` tests green).

---

### Task 2: Terminal `Theme` Extension for RGBA Selection, Search Highlights & Default Cursor Style

**Files:**
- Modify: `apps/native/terminal/src/model.rs`
- Modify: `apps/native/terminal/src/ghostty.rs`
- Modify: `apps/native/terminal/native/ghostty_shim.c`
- Modify: `apps/native/runtime/src/protocol.rs`
- Modify: `apps/native/runtime/src/session.rs`
- Test: `apps/native/terminal/tests/terminal_contract.rs`

**Interfaces:**
- Consumes: existing `CursorStyle`, `Theme`, `GhosttyTerminal::set_theme`.
- Produces:
  - Extended `matou_native_terminal::Theme` with backward-compatible `#[serde(default)]` fields:
    - `pub selection_background_rgba: Option<u32>`
    - `pub selection_foreground: Option<u32>`
    - `pub default_cursor_style: CursorStyle`
    - `pub search_match_background: u32`
    - `pub search_active_background: u32`
  - `matou_vt_set_theme` C ABI updated to accept `uint8_t default_cursor_style` and apply `GHOSTTY_TERMINAL_OPT_DEFAULT_CURSOR_STYLE` without clobbering an explicit DEC/OSC cursor style set by the active CLI program.

- [ ] **Step 1: Write failing terminal contract tests in `apps/native/terminal/tests/terminal_contract.rs`**

Add tests:
- `set_theme_updates_default_cursor_style_and_preserves_explicit_decscusr`: setting `Theme { default_cursor_style: CursorStyle::Block, .. }` updates the idle terminal cursor shape; if the program emits `\x1b[3 q` (underline), subsequent `set_theme` updates colors without overriding the explicit underline; `\x1b[0 q` resets to the new skin default.
- `theme_serde_backwards_compatible_with_legacy_json`: deserializing old `Theme` JSON without new fields populates defaults cleanly (`bar`, opaque `selection_background`).

- [ ] **Step 2: Run terminal contract tests to verify failure**

Run: `cargo test -p matou-native-terminal --test terminal_contract`
Expected: FAIL (missing fields / cursor style update not implemented).

- [ ] **Step 3: Implement `Theme` extension in Rust & `ghostty_shim.c`**

Update `Theme` in `apps/native/terminal/src/model.rs` (preserving `Theme::LIGHT` and `Theme::DARK` frozen RGB/ANSI values), pass `default_cursor_style` through `ghostty.rs` -> `matou_vt_set_theme` in `ghostty_shim.c` (track whether the program emitted an explicit non-default DECSCUSR; remove hardcoded initial `\x1b[5 q` override if it fights `GHOSTTY_TERMINAL_OPT_DEFAULT_CURSOR_STYLE`), and verify `runtime/src/protocol.rs` & `session.rs` forward the extended `Theme` transparently on `Command::Theme`.

- [ ] **Step 4: Run terminal and runtime tests**

Run: `cargo test -p matou-native-terminal && cargo test -p matou-native-runtime`
Expected: PASS.

---

### Task 3: Desktop `ResolvedSkin` Engine, Multi-Stop Fills, Full-Color SVG/Art Pipeline & `notify` Hot-Reload

**Files:**
- Modify: `apps/native/desktop/Cargo.toml`
- Modify: `apps/native/desktop/src/lib.rs`
- Modify: `apps/native/desktop/src/theme_tokens.rs`
- Create: `apps/native/desktop/src/skin_engine.rs`
- Create: `apps/native/desktop/src/skin_decorations.rs`
- Test: `apps/native/desktop/src/skin_engine.rs`, `apps/native/desktop/src/theme_tokens.rs`

**Interfaces:**
- Consumes: Task 1 (`skin_pack::*`), Task 2 (`matou_native_terminal::Theme`).
- Produces:
  - `pub struct ResolvedSkin`: immutable runtime skin (`revision: u64`, `id: Option<String>`, `display_name: String`, `is_custom: bool`, `palette: ThemePalette`, `fills: ResolvedFills`, `card_states: CardStateStyles`, `settings_ext: SettingsExtendedStyles`, `notification_drawer: NotificationDrawerStyles`, `popover: PopoverSurfaceStyles`, `history: HistoryStyles`, `decorations: ResolvedDecorations`, `raw_validated_zip: Option<Arc<Vec<u8>>>`, plus per-zone luminance helpers `sidebar_is_dark()`, `topbar_is_dark()`, `settings_is_dark()`, `notification_drawer_is_dark()`, `popover_is_dark()`, `terminal_is_dark()`).
  - `pub fn resolve_builtin_skin(theme: AppTheme, revision: u64) -> Arc<ResolvedSkin>`
  - `pub fn resolve_custom_skin(pack: ValidatedSkinPack, revision: u64, scale_factor: f32) -> Result<Arc<ResolvedSkin>, SkinRenderError>`
  - `pub struct SkinWatcher` (`notify`-based watcher on `<data_root>/skins/` with `150ms` debounce emitting `SkinWatchEvent::DirectoryChanged`)
  - `pub struct SkinManager` (tracks `request_seq: u64` to drop stale background decodes, holds `active: Arc<ResolvedSkin>` and `last_reload_error: Option<SkinReloadError>`)
  - `skin_decorations.rs` helpers:
    - `paint_skin_fill(fill: &SkinFill, bounds_key: ..., radius: f32) -> AnyElement` (native 2-stop gradient, pixel-aligned axis split or `tiny-skia` cached `RenderImage` for 3+ stops/rounded buttons)
    - `render_decoration_layers(layers: &[ResolvedDecorationLayer], container_clip: bool) -> AnyElement` (pointer-transparent `img()` with computed anchor/offset/fit + per-pixel alpha `fade_bottom` + optional `tint`)
    - `render_topbar_trailing_decal(layers: &[ResolvedDecorationLayer], available_width: Pixels) -> Option<AnyElement>`
    - `render_notification_drawer_frame(spec: &NotificationDrawerFrameSpec) -> AnyElement` (GPUI `canvas` + `PathBuilder::stroke` + `Window::paint_path` preserving exact 45° corner cuts, top-left accent, header notch, and footer divider gap at any height `W × H`)

- [ ] **Step 1: Update `apps/native/desktop/Cargo.toml` dependencies**

Enable explicit `image` features (`["png", "jpeg", "webp"]`), and add `resvg = "0.45"`, `tiny-skia = "0.11"`, `cosmic-text = "0.14"`, `notify = "8"` (matching existing `Cargo.lock` versions for `resvg`/`tiny-skia`/`cosmic-text` to avoid duplicate crate builds).

- [ ] **Step 2: Write failing tests for `skin_engine.rs` and `skin_decorations.rs`**

Write unit tests covering:
- `builtin_light_and_dark_match_frozen_theme_tokens_exactly`: asserts zero color drift vs `LIGHT` and `DARK`.
- `multi_stop_gradient_and_resvg_color_svg_preserve_rgb_and_alpha`: rasterizes a red-and-blue SVG decal (`/// UNIT-02`) into BGRA `RenderImage` and verifies red (`R>200, B<40`) and blue (`B>200, R<40`) pixels survive without monochrome washing and with unpremultiplied straight alpha.
- `fade_bottom_multiplies_alpha_gradually_without_opaque_color_block`: applies `fade_bottom: { start: 0.5, end: 1.0 }` to a 100px tall RGBA image and asserts top rows keep original alpha, `y=75` is ~50% alpha, and bottom row reaches `0` alpha.
- `chamfer_frame_geometry_keeps_45_degree_cuts_across_drawer_heights`: verifies computed corner cut vectors have `|dx| == |dy| == cut_size` at both `280×400` and `280×950`, and clamps cleanly on narrow `100×120` bounds.
- `stale_decode_completion_is_dropped_by_revision_gate`: starts request #1, starts request #2, delivers #2 then #1, asserts #2 remains active.
- `corrupt_reload_preserves_previous_skin_and_export_bytes`: reloads a broken ZIP over an active valid skin, asserts `active` skin and `raw_validated_zip` stay on previous revision while `last_reload_error` records the structured line/message.

- [ ] **Step 3: Run tests to verify failure**

Run: `cargo test -p matou-native-desktop skin_engine`
Expected: FAIL.

- [ ] **Step 4: Implement `skin_engine.rs`, `skin_decorations.rs`, and update `theme_tokens.rs`**

Implement `ResolvedSkin`, zone derivation rules (spec §4.3), `resvg` full-color DPI-aware SVG rasterizer (BGRA conversion verified against red/blue test), per-pixel `fade_bottom` & `tint`, `SkinFill` rendering, parameterized 45° chamfered frame `canvas` path painter, `SkinWatcher` (`notify` + `150ms` debounce + periodic/resume rescan), and `SkinManager` stale-request gating. Keep `theme_tokens.rs` frozen preference API compatible while wiring `ThemeConfig` (`preference + active_skin`).

- [ ] **Step 5: Run desktop unit tests**

Run: `cargo test -p matou-native-desktop skin_engine && cargo test -p matou-native-desktop theme_tokens`
Expected: PASS.

---

### Task 4: Main Shell, Topbar Quick Switcher, Sidebar, Cards, Notification Drawer, Popovers & Platform Windows

**Files:**
- Create: `apps/native/desktop/assets/icons/palette.svg`
- Create: `apps/native/desktop/src/quick_skin_popover.rs`
- Modify: `apps/native/desktop/src/assets.rs`
- Modify: `apps/native/desktop/src/workspace.rs`
- Modify: `apps/native/desktop/src/workspace_wiring.rs`
- Modify: `apps/native/desktop/src/workspace_drag.rs`
- Modify: `apps/native/desktop/src/tab_dialog_style.rs`
- Modify: `apps/native/desktop/src/sidebar_scrollbar.rs`
- Modify: `apps/native/desktop/src/footer_controls.rs`
- Modify: `apps/native/desktop/src/footer_claude_accounts.rs`
- Modify: `apps/native/desktop/src/context_rescue_ui.rs`
- Modify: `apps/native/desktop/src/codex_hud.rs`
- Modify: `apps/native/desktop/src/update_popover.rs`
- Modify: `apps/native/desktop/src/card_context_menu.rs`
- Modify: `apps/native/desktop/src/rename_input.rs`
- Modify: `apps/native/desktop/src/quit_confirmation_dialog.rs`
- Modify: `apps/native/desktop/src/workspace_board.rs`
- Modify: `apps/native/desktop/src/dag_canvas.rs`
- Modify: `apps/native/desktop/src/dag_window.rs`
- Modify: `apps/native/desktop/src/detach_window.rs`
- Modify: `apps/native/desktop/src/macos.rs`
- Modify: `apps/native/desktop/src/main.rs`
- Modify: `apps/native/desktop/src/windows_theme.rs`
- Modify: `apps/native/desktop/src/windows_titlebar.rs`

**Interfaces:**
- Consumes: Task 3 (`Arc<ResolvedSkin>`, `SkinManager`, `SkinWatcher`, `skin_decorations::*`).
- Produces:
  - `Overlay::QuickSkin` variant and topbar palette button strictly positioned immediately to the left of `icons/keyboard.svg`.
  - `quick_skin_popover(...) -> Stateful<Div>` emitting factory default selection, custom skin selection, copy-agent-prompt, and open-appearance-settings actions.
  - Platform window appearance sync APIs: `macos::apply_window_skin_backdrop(window, backdrop, top_is_dark)` & `windows_theme::apply_window_skin_chrome(hwnd, topbar_is_dark)`.

- [ ] **Step 1: Write failing GPUI / unit tests for shell skinning, quick switcher, and topbar decal crowding**

Add tests verifying:
- `quick_skin_button_is_ordered_immediately_left_of_keyboard_button`: asserts topbar right toolbar icon order places the palette trigger immediately left of keyboard and mutually excludes other `Overlay` panels.
- `topbar_decal_hides_when_free_width_below_min_free_width`: asserts `render_topbar_trailing_decal` returns `None` when remaining gap `< min_free_width` and `Some(...)` when space is sufficient, never inflating tab overflow.
- `card_border_priority_resolves_unread_focused_over_unread_focused_normal`: verifies all 4 card states (`normal`, `focused`, `unread`, `unread_focused`) map to distinct configured borders/shadows and distinct `title_text` vs `title_unread_text`, `env_pill_*`, and `unread_pill_*`.
- `notification_drawer_uses_independent_styles_from_generic_popover`: asserts dark crimson `notification_drawer` does not tint `popover` dropdowns/menus/quick-skin surfaces.
- `windows_titlebar_caption_palette_reads_topbar_skin_tokens`: verifies caption foreground/hover/close-hover derive from `ResolvedSkin.topbar` instead of boolean `dark`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p matou-native-desktop quick_skin`
Expected: FAIL.

- [ ] **Step 3: Migrate shell, topbar, sidebar, cards, notification drawer, footer, secondary windows, and platform hooks to `Arc<ResolvedSkin>`**

Key details from spec §3–§5:
- Register `icons/palette.svg` in `assets.rs`; add trigger immediately left of keyboard button in `workspace.rs` and wire `Overlay::QuickSkin` in `workspace_wiring.rs`.
- Sidebar: render `SkinFill` background, `decorations.sidebar` art layer, `workspace_drag::active_marker` using `sidebar.active_rail` fill (removing hardcoded blue gradient), all icons/unread badges/bell border/bottom board & settings bar from `sidebar` zone.
- Topbar: mount `decorations.topbar` in trailing free space between tabs and right toolbar; wire `tab_status_dot`, close/add hover, path text, and Windows 138px caption buttons.
- Cards: wire 4-state borders & shadows, `card.radius` propagated through outer shell/body/terminal bottom corners/clip, distinct `title_text`/`title_unread_text`/`provider_mark`/`env_pill_*`/`unread_pill_*`.
- Notification drawer: consume `ResolvedSkin.notification_drawer`, mount `render_notification_drawer_frame`, `header-art` peek image, `footer-decal` slash, themed scrollbar and sound switch (`switch_on_bg`/`switch_off_bg`/`switch_knob`).
- Footer & secondary windows: wire `cache_pill_*` in `context_rescue_ui.rs` / `workspace.rs`, `footer_controls.rs`, `footer_claude_accounts.rs`, `update_popover.rs`, `detach_window.rs`, `dag_window.rs`, `dag_canvas.rs`, `workspace_board.rs`, `rename_input.rs`, `card_context_menu.rs`, `quit_confirmation_dialog.rs`.
- macOS (`macos.rs` / `main.rs`): implement `backdrop: Solid` (hide/disable `NSVisualEffectView` & fill solidly under traffic lights to edges) vs `Vibrant`, set traffic-light `NSAppearance` from sidebar top luminance without corrupting `ThemeState.system` observation.
- Windows (`windows_theme.rs` / `windows_titlebar.rs`): sync DWM dark attribute and custom 138px caption colors across main, detached, and DAG windows while preserving `WindowControlArea`.
- Update `theme_tokens.rs` frozen test `session_card_tokens_match_frozen_colors_and_native_light_edge` to assert actual resolved component colors rather than fragile `workspace.rs` source substrings.

- [ ] **Step 4: Run desktop tests to verify pass**

Run: `cargo test -p matou-native-desktop`
Expected: PASS.

---

### Task 5: Terminal Surface, Offline History, In-Card History & Markdown Skinning

**Files:**
- Modify: `apps/native/desktop/src/terminal_surface.rs`
- Modify: `apps/native/desktop/src/history_view.rs`
- Modify: `apps/native/desktop/src/session_history_seam.rs`
- Modify: `apps/native/desktop/src/session_history_markdown_render.rs`
- Modify: `apps/native/desktop/src/session_loader_text.rs`

**Interfaces:**
- Consumes: Task 2 (`Theme` extensions), Task 3 (`Arc<ResolvedSkin>`).
- Produces: full terminal + history + markdown styling driven by `ResolvedSkin.terminal` and `ResolvedSkin.history`.

- [ ] **Step 1: Write failing tests for warm-ivory custom terminal & history styling**

Add tests verifying:
- `terminal_scrollbar_and_selection_do_not_rely_on_exact_fcfcfd_or_theme_light_equality`: with warm ivory background `#faf4e8` and semi-transparent `#e7c66766` selection, scrollbar uses `terminal.scrollbar_thumb/track` and selection preserves alpha.
- `history_view_and_markdown_consume_resolved_skin_history_tokens`: verifies quote background, code background/foreground, link color, and divider color update when switching from default light -> crimson-02 -> dark custom skin, without resetting scroll offset or text selection.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p matou-native-desktop terminal_surface && cargo test -p matou-native-desktop history_view`
Expected: FAIL.

- [ ] **Step 3: Refactor terminal surface and history renderers to consume `Arc<ResolvedSkin>`**

Remove `background == 0xfcfcfd` (`terminal_surface.rs:2316`), `Theme::LIGHT` equality (`terminal_surface.rs:1528`), blue-channel threshold (`session_history_seam.rs:320`), and hardcoded code/slate colors (`history_view.rs:126`, `session_history_markdown_render.rs:39`). Paint RGBA selection with `rgba(selection_background_rgba)`, honor `selection_foreground`, and propagate `Command::Theme` across all live/detached sessions on `skin_revision` changes.

- [ ] **Step 4: Run terminal & history test suites**

Run: `cargo test -p matou-native-desktop terminal_surface && cargo test -p matou-native-desktop history_view && cargo test -p matou-native-desktop session_history`
Expected: PASS.

---

### Task 6: Settings Full Skinning & New `Appearance & Skins` Page (Prompt, Import Audit, Delete, Export)

**Files:**
- Create: `apps/native/desktop/src/skin_settings.rs`
- Modify: `apps/native/desktop/src/settings_shell.rs`
- Modify: `apps/native/desktop/src/claude_role_assignments.rs`
- Modify: `apps/native/desktop/src/provider_context_editor.rs`
- Modify: `apps/native/desktop/src/dispatch_settings.rs`
- Modify: `apps/native/desktop/src/dispatch_roles_panel.rs`
- Modify: `apps/native/desktop/src/context_optimizer_settings.rs`
- Modify: `apps/native/desktop/src/project_instructions.rs`
- Modify: `apps/native/desktop/src/team_member_card.rs`
- Modify: `apps/native/desktop/src/egress_panel.rs`

**Interfaces:**
- Consumes: Task 1 (`skin_pack::*`), Task 3 (`Arc<ResolvedSkin>`, `SkinManager`, `skin_decorations::*`).
- Produces:
  - `SettingsPage::Appearance` placed first under General navigation; legacy Theme block removed from `SettingsPage::Language`.
  - `SettingsShellEvent` variants: `SelectSkin(Option<String>)`, `ImportSkin(PathBuf)`, `DeleteSkin(String)`, `ExportSkin(String)`, `GenerateSkinPoster { skin_id: String, layout: PosterLayout, action: PosterAction }`, `OpenSkinsFolder`.

- [ ] **Step 1: Write failing tests for Appearance settings page, delete fallback, and model assignment table header**

Add tests verifying:
- `appearance_page_is_registered_and_language_page_no_longer_renders_theme_picker`
- `deleting_active_skin_removes_file_and_falls_back_to_saved_default_preference`
- `claude_role_assignments_header_consumes_settings_table_header_tokens_and_handles_narrow_layout`
- `import_modal_auto_brighten_writes_updated_matouskin_and_clears_warning`
- `export_skin_uses_last_validated_in_memory_bytes_even_if_disk_copy_corrupted`

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p matou-native-desktop skin_settings && cargo test -p matou-native-desktop claude_role_assignments`
Expected: FAIL.

- [ ] **Step 3: Implement `skin_settings.rs` and migrate all settings panels to `Arc<ResolvedSkin>`**

Implement:
- `SettingsPage::Appearance` main page: header actions (`导入皮肤` + split `复制 AI 制作提示词 | 查看 ▾`), conditional hot-reload error banner with `复制报错发给 Agent 修复`, Active Skin hero card (preview, metadata, `导出 / 晒图海报`, `打开皮肤目录`, `删除`), factory default 3-way selector (`跟随系统`/`默认浅色`/`默认深色`), installed skins gallery grid (apply / share / delete + `.matouskin` drag-and-drop card).
- Modals: Agent prompt preview modal (dynamic real `<data_root>/skins/SKIN_SPEC.md` path & one-click copy), Import & audit modal (live preview, 4-item audit, conflict overwrite/copy choice, one-click brighten repackage or copy fix prompt), Delete confirmation dialog, Export & Poster modal (wiring `.matouskin` save + Task 7 poster controls).
- Remove hardcoded light `const` colors & hardcoded blue button shadow in `settings_shell.rs`; wire `settings.table_header_bg/text/radius` in `claude_role_assignments.rs` (including narrow/collapsed fallback); mount `decorations.settings_header` reserving close-button space; migrate `provider_context_editor.rs`, `dispatch_settings.rs`, `dispatch_roles_panel.rs`, `context_optimizer_settings.rs`, `project_instructions.rs`, `team_member_card.rs`, `egress_panel.rs`.

- [ ] **Step 4: Run settings test suites**

Run: `cargo test -p matou-native-desktop settings_shell && cargo test -p matou-native-desktop skin_settings && cargo test -p matou-native-desktop claude_role_assignments`
Expected: PASS.

---

### Task 7: Pure-Rust Editorial Dual-Window PNG Showcase Poster Engine (Route A)

**Files:**
- Create: `apps/native/desktop/src/skin_poster.rs`
- Modify: `apps/native/desktop/src/skin_settings.rs` (connect live preview thumbnail, Copy Image via `ClipboardItem::new_image`, and Save PNG)
- Test: `apps/native/desktop/src/skin_poster.rs`

**Interfaces:**
- Consumes: Task 3 (`Arc<ResolvedSkin>`, `SkinFill`, rasterized decorations), `tiny-skia`, `resvg`, `cosmic-text`, `image`.
- Produces:
  - `pub enum PosterLayout { Landscape16x9, Portrait3x4 }` (`1920×1080` and `1200×1600`)
  - `pub fn render_skin_poster_png(skin: &ResolvedSkin, layout: PosterLayout) -> Result<Vec<u8>, PosterError>`
  - `pub fn render_skin_poster_preview(skin: &ResolvedSkin, layout: PosterLayout) -> Result<Arc<RenderImage>, PosterError>`

- [ ] **Step 1: Write failing unit tests in `apps/native/desktop/src/skin_poster.rs`**

Write tests verifying:
- `renders_valid_1920x1080_landscape_and_1200x1600_portrait_png`: decodes output bytes with `image::load_from_memory`, asserts exact dimensions `1920×1080` / `1200×1600`, non-uniform pixels across header/window A/window B/palette ruler, and distinct dominant hues between `crimson-02` and a blue-dark skin.
- `poster_contains_zero_placeholder_words_and_no_runtime_user_data`: asserts built-in showcase copy uses clean engineering text (`orbit-engine`, `渲染管线重构`, `Anthropic`/`OpenAI`/`DeepSeek`) with zero occurrences of `"demo"`, `"示例"`, `"脱敏"`, `"example.com"`, or user environment strings.

- [ ] **Step 2: Run poster tests to verify failure**

Run: `cargo test -p matou-native-desktop skin_poster`
Expected: FAIL.

- [ ] **Step 3: Implement `apps/native/desktop/src/skin_poster.rs` and connect to Share Modal**

Implement Route A pure-Rust compositor matching `docs/mockups/custom-skin-poster-preview.html`:
- Radial dark-accent poster canvas (no decorative grid lines), editorial top header (skin display name, subtitle, `.matouskin` file badge, optional topbar corner mark);
- Dual overlapping (16:9) or vertical-stacked (3:4) high-DPI synthetic Matou windows rendered using the exact `ResolvedSkin` zone colors, `SkinFill` gradients, decoded transparent sidebar/drawer art (with `fade_bottom`), `resvg` decals, and parameterized 45° chamfered drawer frame;
- Fixed monospace cell-grid layout for terminal output and clean CJK + Latin font loading via `cosmic-text` + `fontdb` (with deterministic fallback verification so zero missing-glyph tofu boxes appear);
- Architectural bottom ruler with 5 `#HEX` swatches, ANSI strip, and understated `码头 MATOU` mark;
- Wire Share modal preview, `Copy Poster` (`cx.write_to_clipboard(ClipboardItem::new_image(...))`), and `Save PNG` file dialog + privacy notice.

- [ ] **Step 4: Run poster tests**

Run: `cargo test -p matou-native-desktop skin_poster`
Expected: PASS.

---

### Task 8: Original 1:1 Collab Verification Pack, Full Regression & Cross-Platform Acceptance

**Files:**
- Create: `apps/native/desktop/tests/skin_system_integration.rs`
- Create: `apps/native/desktop/fixtures/skins/crimson-02.matouskin` (Matou-owned original compliant artwork exercising every zone, 3-stop gradient, full-color SVG decal, pixel-faded transparent art, 45° chamfered frame + notches, 4-state card borders, model-assignment header, and warm-ivory terminal)

**Interfaces:**
- Consumes: Tasks 1–7 end-to-end.
- Produces: automated regression suite + generated verification screenshots on macOS (and Windows x64 test PC) for Claude & user visual acceptance.

- [ ] **Step 1: Generate original compliant `crimson-02.matouskin` fixture using `SKIN_SPEC.md` rules**

Verify the fixture passes `parse_and_validate_skin_pack` with zero security or contrast warnings and exercises every single visual feature required to replicate Reference Image 1 & 2.

- [ ] **Step 2: Write end-to-end integration tests in `apps/native/desktop/tests/skin_system_integration.rs`**

Cover:
- Installing `crimson-02.matouskin` -> applying -> verifying locked appearance ignores OS light/dark toggles -> hot-reloading modified `.matouskin` -> rejecting broken `.matouskin` while preserving previous skin & export bytes -> deleting active skin and confirming fallback to saved default preference;
- Rendering both 16:9 and 3:4 showcase PNG posters from `crimson-02.matouskin`.

- [ ] **Step 3: Run full test suite and identifier hygiene gate**

Run:
- `cargo test -p matou-native-core -p matou-native-terminal -p matou-native-runtime -p matou-native-desktop`
- `pnpm check:identifiers` (confirm zero hits across all modified/added files)

Expected: All unit & integration tests PASS; zero identifier policy hits in tracked/new files.

- [ ] **Step 4: Real-app visual acceptance (macOS + Windows)**

Launch the compiled native Matou binary with an isolated `--data-root`, load `crimson-02.matouskin` (and optionally local authorized reference assets for side-by-side 1:1 check against Reference Images 1 & 2), and capture real screenshots verifying:
1. Main workspace (solid crimson gradient sidebar with faded art + gold rail, warm ivory topbar + trailing SVG decal + quick-skin button left of keyboard, dark canvas + dual-tone cards with unread vs normal borders, warm ivory terminal + ANSI 16 colors + footer cache pill);
2. Settings + Notification drawer (warm settings canvas + crimson gradient primary button + deep burgundy model assignment header + top-right decal + rounded crimson notification drawer with sharp 45° chamfered inner frame, header peek art, orange-red switch, bottom triple slash);
3. Narrow window / crowded tabs (topbar decal cleanly hides, no overlap);
4. Exported 16:9 and 3:4 PNG posters inspected directly as images.

---

## Self-Review Check

- **Spec coverage**: Every section of `docs/superpowers/specs/2026-12-01-custom-skins-design.md` (§1–§6) maps to Tasks 1–8 (9 zones, `SkinFill`, `resvg` color SVGs, pixel `fade_bottom`, 45° chamfered `canvas` frame, macOS `solid`/`vibrant`, Windows DWM & 138px caption, Ghostty `cursor_style`/RGBA selection, history/markdown, `claude_role_assignments.rs` table header, `notification_drawer` vs `popover`, topbar quick switcher left of keyboard, delete + fallback, `notify` hot-reload, Route A PNG poster, real `data_root`, security/pixel caps).
- **Review Focus coverage**: All 5 high-risk failure modes have explicit unit/integration tests pinned to owning tasks (Task 1, 3, 4, 6).
- **Type consistency**: `SkinManifest`, `SkinFill`, `ValidatedSkinPack`, `ResolvedSkin`, `SkinManager`, `SkinWatcher`, `PosterLayout`, `SettingsPage::Appearance`, `Overlay::QuickSkin` are consistently named across all tasks.
