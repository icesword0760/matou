# Session Card Custom Width & Fixed Order Implementation Plan

> **For agentic workers:** Execute task-by-task via Matou's `mt-foreman` dispatch (Codex主力) with gated review and independent verification after each task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add persistent per-card manual width dragging (floored at current expanded card width, unlocked via double-click/context menu) and a Settings › 通用 › 会话卡片 toggle to freeze card order across all scenes without jumping, with header drag-to-reorder in fixed mode and consistent `mt` host-control ordering.

**Architecture:** Extend `session_canvas_memberships` in SQLite (migration v37) with nullable `fixed_order_seq` and `custom_width`, and persist `canvas.dynamicCardSort` in the existing `preferences` table. Runtime exposes three commands (`SetCardDynamicSort`, `ReorderSessionCards`, `SetSessionCardWidth`), projects `dynamicCardSort`, `customWidth`, and `fixedOrderSeq` through `project_scene_graph`, and aligns `host_control` ordering. Desktop GPUI consumes the projected state in `carousel_motion.rs`, `workspace.rs`, `card_context_menu.rs`, and a new `SettingsPage::SessionCards` page in `settings_shell.rs`.

**Tech Stack:** Rust workspace (`apps/native`: `matou-native-core`, `matou-native-runtime`, `matou-native-desktop` / GPUI, SQLite / `rusqlite`), verified against approved interactive mockup `docs/mockups/session-card-width-and-order.html`.

**Spec:** `docs/superpowers/specs/2026-11-30-session-card-width-and-order-design.md`

## Global Constraints

- Brand hygiene: zero forbidden third-party terminal/reference identifiers in any file path or content; verify with `tooling/project-identifier-policy.mjs` (note: untracked `artifacts/` in working tree must be preserved untouched).
- Database floor: `custom_width IS NULL OR custom_width >= 260.0` (SQLite `CHECK`); runtime/UI minimum drag & render floor is `expanded_width(viewport)` (`WideExpanded` = `((viewport - 20.0) * 0.48).min(620.0)` when `viewport >= 720.0`, `NarrowExpanded` = `((viewport - 20.0) * 0.68).clamp(260.0, 560.0)` when `viewport < 720.0`), ceiling = `(viewport - 20.0).max(min_width)`.
- Settings copy: navigation label strictly `会话卡片` / `Session cards` under `通用` (between `语言与时区` and `通知`); toggle title `按最近活动自动排序` / `Auto-sort by recent activity`; default ON (`true`).
- Freeze semantics: disabling dynamic sort freezes ALL existing `session_canvas_memberships` rows (including active, archived/stopped, and detached cards) across ALL workspaces/scenes/levels in one transaction using the exact current visible order (`last_user_interaction_seq DESC, sibling_created_seq ASC, session_id ASC`, NOT flushing `pending_user_interaction_seq`).
- Preserving user workspace: do not touch unrelated modified files (`apps/native/desktop/src/codex_hud.rs`, `context_rescue_ui.rs`, `context_rescue_probe.rs`), untracked `artifacts/`, or `docs/mockups/*.html`.

## Review Focus

1. **Unflushed `pending_user_interaction_seq` on freeze**: Turning off dynamic sort while the currently focused card has uncommitted `pending_user_interaction_seq > 0` must freeze its currently displayed `last_user_interaction_seq` slot so the focused card does not jump on toggle (pinned in Task 1 Step 1).
2. **Archived/stopped & detached cards on freeze**: Cards with `sessions.archived_at IS NOT NULL` or detached windows that still have `session_canvas_memberships` rows must be frozen alongside active cards so they do not jump to the far right (pinned in Task 1 Step 1).
3. **Reparented child cards after `RemoveScope::NodeOnly`**: Removing a parent card with `NodeOnly` promotes children to the grandparent/root level; their `custom_width` must survive and their `fixed_order_seq` must reset to `NULL` so they append cleanly without colliding with target-level `fixed_order_seq` values (pinned in Task 1 Step 1).
4. **Window shrink & re-expand with stored `custom_width`**: Rendering clamps `custom_width` to `[expanded_width(viewport), max_width(viewport)]` without overwriting SQLite; restoring a wide window restores the original `custom_width`; initiating a drag from a resting card starts from `rendered_width.max(expanded_width(viewport))` (pinned in Task 3 Step 1).
5. **Concurrent new card during reorder & read-only rejection**: `reorder_session_cards` must append any newly created sibling absent from `ordered_session_ids` after `1..=N` instead of losing or colliding it, and read-only recovery mode must reject all three write commands (pinned in Task 1 Step 1 & Task 2 Step 1).

---

### Task 1: Core Schema v37, Preferences, Freeze/Reorder/Width Mutations & Graph Projection (`matou-native-core`)

**Files:**
- Modify: `apps/native/core/schema/migrations.json`
- Modify: `apps/native/core/src/session_graph.rs`
- Modify: `apps/native/core/src/hierarchy/cards.rs`
- Modify: `apps/native/core/tests/storage_contract.rs` (if it asserts exact `supported_schema_version()`)
- Modify: `apps/native/core/tests/session_graph_contract.rs`

**Interfaces:**
- Consumes: existing `preferences` table, `session_canvas_memberships`, `session_relations_current`, `storage::execute`, `migrations::validate_catalog`.
- Produces (in `matou_native_core::session_graph`):
  - `pub const DYNAMIC_CARD_SORT_PREFERENCE_KEY: &str = "canvas.dynamicCardSort";`
  - `pub const DB_CUSTOM_WIDTH_MIN: f64 = 260.0;`
  - `pub fn read_dynamic_card_sort(connection: &Connection) -> Result<bool>` (defaults `true` if missing/corrupt)
  - `pub fn set_dynamic_card_sort(connection: &mut Connection, command: &CommandMetadata, enabled: bool, now: i64, committed_at: i64) -> Result<bool>`
  - `pub struct ReorderSessionCardsInput { pub scene_id: String, pub parent_session_id: Option<String>, pub ordered_session_ids: Vec<String>, pub now: i64 }`
  - `pub fn reorder_session_cards(connection: &mut Connection, command: &CommandMetadata, input: &ReorderSessionCardsInput, window_id: Option<&str>, committed_at: i64) -> Result<Value>`
  - `pub struct SetSessionCardWidthInput { pub scene_id: String, pub session_id: String, pub custom_width: Option<f64>, pub now: i64 }`
  - `pub fn set_session_card_width(connection: &mut Connection, command: &CommandMetadata, input: &SetSessionCardWidthInput, window_id: Option<&str>, committed_at: i64) -> Result<Value>`
  - Updated `project_scene_graph`: includes top-level `"dynamicCardSort": bool`, per-node optional `"customWidth": f64` & `"fixedOrderSeq": i64`, and orders by `fixed_order_seq NULLS LAST, sibling_created_seq ASC, sessions.id ASC` when `dynamicCardSort == false` (while remaining backward-compatible via `pragma_table_info` check for partial-migration test fixtures).

- [ ] **Step 1: Write failing contract tests in `apps/native/core/tests/session_graph_contract.rs`**
  - Add contract tests covering:
    1. `migration_v37_adds_card_order_and_width_columns_with_min_check`: verifies v37 migrates cleanly and rejects `custom_width = 259.0` while accepting `NULL` and `260.0` / `780.0`.
    2. `disabling_dynamic_sort_freezes_all_scenes_levels_and_archived_cards_without_flushing_pending`: creates 2 scenes + child level + an archived/stopped card + an active card with `pending_user_interaction_seq > 0`, calls `set_dynamic_card_sort(..., false, ...)`, asserts every level keeps its exact pre-toggle visible order (including archived card and un-flushed focused card), subsequent new card appends at tail by `sibling_created_seq`, subsequent user interactions do not move cards, re-enabling restores dynamic order, and disabling again re-freezes the new order.
    3. `reorder_session_cards_persists_order_appends_concurrent_siblings_and_rejects_when_dynamic`: verifies normal reorder, rejects duplicate IDs or wrong parent or when dynamic sort is enabled, and appends an omitted sibling after `1..=N`.
    4. `set_session_card_width_persists_clears_and_survives_node_only_reparent`: verifies setting `780.0`, rejecting `250.0`/`NaN`, clearing with `None`, and verifying `cards::remove_branch(..., RemoveScope::NodeOnly)` keeps promoted child's `custom_width` while resetting its `fixed_order_seq` to `NULL`.

- [ ] **Step 2: Run tests to verify failure**
  - Run: `PATH="$HOME/.cargo/bin:$PATH" cargo test --manifest-path apps/native/Cargo.toml -p matou-native-core --test session_graph_contract`
  - Expected: FAIL (missing functions / migration v37).

- [ ] **Step 3: Add migration v37 to `apps/native/core/schema/migrations.json`**
  - Add `version: 37`, `name: "session-card-width-and-fixed-order"`, SQL adding `fixed_order_seq INTEGER` and `custom_width REAL CHECK (custom_width IS NULL OR custom_width >= 260.0)` to `session_canvas_memberships`.
  - Compute exact `checksum` (`v2:<sha256("37\0" + sql)>`) and `legacyChecksum` (`<sha256("37\0" + name + "\0" + sql)>`) matching `migrations.rs:244-247`.
  - Update any schema-version assertion in `apps/native/core/tests/storage_contract.rs` if present.

- [ ] **Step 4: Implement preference, freeze, reorder, width, projection, and reparent reset in `core`**
  - In `apps/native/core/src/session_graph.rs`: implement `read_dynamic_card_sort`, `set_dynamic_card_sort` (atomic `ROW_NUMBER()` freeze across all `session_canvas_memberships` partitioned by `(scene_id, COALESCE(parent_session_id, ''))`), `reorder_session_cards`, `set_session_card_width`, and extend `project_scene_graph` + `node_query` + `map_node`.
  - In `apps/native/core/src/hierarchy/cards.rs` (`remove_branch` `RemoveScope::NodeOnly`): reset `fixed_order_seq = NULL` on direct children of the removed node whose structural relation was reparented or made root (preserving their `custom_width`).

- [ ] **Step 5: Run `matou-native-core` tests**
  - Run: `PATH="$HOME/.cargo/bin:$PATH" cargo test --manifest-path apps/native/Cargo.toml -p matou-native-core`
  - Expected: PASS (0 failures).

---

### Task 2: Runtime Protocol Commands, Owner/Host Wiring & `mt` Host Control Alignment (`matou-native-runtime`)

**Files:**
- Modify: `apps/native/runtime/src/owner.rs`
- Modify: `apps/native/runtime/src/host.rs`
- Modify: `apps/native/runtime/src/host_control.rs`
- Modify: `apps/native/runtime/tests/process_contract.rs` (or add submodule under `apps/native/runtime/tests/process_contract/`)
- Modify: `apps/native/runtime/tests/host_control/mt_discovery.rs` (or `socket.rs`)

**Interfaces:**
- Consumes: Task 1's `matou_native_core::session_graph::{read_dynamic_card_sort, set_dynamic_card_sort, reorder_session_cards, set_session_card_width, ReorderSessionCardsInput, SetSessionCardWidthInput}`.
- Produces (in `matou_native_runtime::host`):
  - `Command::SetCardDynamicSort { request_id: u64, enabled: bool }`
  - `Command::ReorderSessionCards { scene_id: String, parent_session_id: Option<String>, ordered_session_ids: Vec<String> }`
  - `Command::SetSessionCardWidth { scene_id: String, session_id: String, custom_width: Option<f64> }`
  - `Event::CardDynamicSortResult { request_id: u64, enabled: bool, error: Option<String> }` (plus `Event::Graph` with refreshed active scene graph so desktop updates immediately)
  - `host_control.rs`: `mt list` (`session_rank`) and fallback focus selection honor `canvas.dynamicCardSort` and `fixed_order_seq`.

- [ ] **Step 1: Write failing runtime & `mt` host-control contract tests**
  - Process contract test:
    - Sends `Command::SetCardDynamicSort { request_id: 1, enabled: false }` -> receives `Event::CardDynamicSortResult` (`enabled: false, error: None`) and `Event::Graph` with `dynamicCardSort == false` and frozen order.
    - Sends `Command::ReorderSessionCards` -> receives updated `Event::Graph` with new order; restarts runtime process on same DB -> startup `Event::Graph` preserves `dynamicCardSort == false` and reordered order.
    - Sends `Command::SetSessionCardWidth` with `Some(780.0)` and `None` -> persists across runtime restart.
    - Verifies read-only mode rejects all 3 commands without mutating DB.
  - Host control test:
    - With dynamic sort OFF and cards reordered via `reorder_session_cards`, `mt list` returns `session_rank` in the exact fixed/dragged order rather than `last_user_interaction_seq DESC`.

- [ ] **Step 2: Run tests to verify failure**
  - Run: `PATH="$HOME/.cargo/bin:$PATH" cargo test --manifest-path apps/native/Cargo.toml -p matou-native-runtime --test process_contract`
  - Expected: FAIL (missing `Command` / `Event` variants).

- [ ] **Step 3: Wire Owner, Host, ReadOnly guards, and `host_control.rs`**
  - Add owner wrappers in `apps/native/runtime/src/owner.rs`.
  - Add `Command` & `Event` variants and handlers in `apps/native/runtime/src/host.rs` (including read-only rejection path alongside existing `SetTimeZoneSettings` / storage commands).
  - Update both ordering SQL queries in `apps/native/runtime/src/host_control.rs` (~lines 1922-1960 and 2596-2605) to check `read_dynamic_card_sort` and order by `fixed_order_seq NULLS LAST, sibling_created_seq, session_id` when disabled.

- [ ] **Step 4: Run `matou-native-runtime` tests**
  - Run: `PATH="$HOME/.cargo/bin:$PATH" cargo test --manifest-path apps/native/Cargo.toml -p matou-native-runtime --test process_contract --test mt_discovery_contract --test protocol_contract`
  - Expected: PASS (0 failures).

---

### Task 3: Desktop Drag-Resize, Fixed-Order Drag-Reorder, Context Menu & Settings › 会话卡片 (`matou-native-desktop`)

**Files:**
- Modify: `apps/native/desktop/src/carousel_motion.rs`
- Modify: `apps/native/desktop/src/card_context_menu.rs`
- Modify: `apps/native/desktop/src/settings_shell.rs`
- Modify: `apps/native/desktop/src/workspace_wiring.rs`
- Modify: `apps/native/desktop/src/workspace.rs`
- Test: unit tests in `carousel_motion.rs`, `card_context_menu.rs`, `settings_shell.rs`, and `workspace.rs`

**Interfaces:**
- Consumes: Task 2's `Command::{SetCardDynamicSort, ReorderSessionCards, SetSessionCardWidth}`, `Event::{Graph, CardDynamicSortResult}`, and `graph["dynamicCardSort"]`, `node["customWidth"]`.
- Produces:
  - In `carousel_motion.rs`:
    - `CarouselLayout::expanded_width(self, viewport: f64) -> f64` (`WideExpanded` if `!self.narrow`, `NarrowExpanded` if `self.narrow`)
    - `CarouselLayout::manual_width_bounds(self, viewport: f64) -> (f64, f64)` -> `(min_w, max_w)` where `min_w = self.expanded_width(viewport)` and `max_w = (viewport - 20.0).max(min_w)`
    - `CarouselLayout::resolved_custom_width(self, custom_width: f64, viewport: f64) -> f64` -> `custom_width.clamp(min_w, max_w)`
  - In `card_context_menu.rs`:
    - `CardMenuAction::RestoreAutomaticWidth`
    - `CardMenuContext::has_custom_width: bool` (shows 「恢复自动宽度」 / `Restore automatic width` on `Attached` and `Detached` presentations when `has_custom_width && !in_split`)
  - In `settings_shell.rs`:
    - `SettingsPage::SessionCards`（「会话卡片」 / `Session cards`）under `通用`, between `Language` and `Notifications`
    - `SettingsShellEvent::SetCardDynamicSort(bool)`
    - `SettingsShell::configure_card_dynamic_sort(&mut self, enabled: bool)`
    - Toggle UI (`44 × 26` pill switch, title `按最近活动自动排序` / `Auto-sort by recent activity`, dynamic description copy matching spec §5.4 and approved mockup `docs/mockups/session-card-width-and-order.html`).
  - In `workspace.rs`:
    - State: `dynamic_card_sort: bool`, `custom_card_widths: HashMap<String, f64>`, `card_resize_drag: Option<CardResizeDrag>`, `card_reorder_drag: Option<CardReorderDrag>`
    - Sync from `Event::Graph`: read `dynamicCardSort` and node `customWidth`s on every graph arrival (including startup, avoiding initial-frame auto-width flash); keep optimistic state consistent during active drag.
    - Per-card width rendering: non-compact cards with active drag width or `custom_width` render directly at `resolved_custom_width` and bypass hover/focus `CardWidth` animation; untouched cards keep existing `CardWidth` animation; split mode ignores `custom_width`.
    - Right-edge `8px` resize handle on `place_card` (active, stopped, detached persistent cards; excluded for `team_cards`, `in_split`, `read_only`, `compact`): hover shows `CursorStyle::ResizeLeftRight` + subtle `2px` accent edge indicator; drag starts from `rendered_width.max(min_w)`, clamps to `[min_w, max_w]`, shows lightweight live width pill (including `最小（展开宽度）N px`), blocks `carousel_drag`/hover/edge-browse; mouse-up commits `Command::SetSessionCardWidth { ..., custom_width: Some(final_w) }` (locks on any completed drag including stopping at floor/ceiling, not on pure click); double-click clears width (`custom_width: None`); `Escape` cancels drag.
    - Fixed-order header drag-to-reorder (active when `!self.dynamic_card_sort && !in_split && !self.wiring.board_open && self.read_only.is_none() && self.order.len() > 1`):
      - Wide mode: active header (`session-header-{id}`), stopped header (`stopped-session-header-{id}`), and detached placeholder non-button area trigger `Pending` -> `Active` after `>= 6px` drag threshold (replacing `carousel_drag` on headers only when dynamic sort is OFF; dynamic sort ON keeps existing `carousel_drag`).
      - Narrow mode: only the focused expanded card's header can drag across compact strips; compact strips keep click-to-focus untouched.
      - Visuals while `Active`: source card `opacity(0.55)`, floating title pill following pointer, `2px` accent vertical insertion line with end dots in the target gap (no live terminal slot mutation during drag), smooth edge auto-scroll within `56px` of left/right viewport edge; `Escape` cancels; mouse-up optimistically updates `self.order` and sends `Command::ReorderSessionCards`.

- [ ] **Step 1: Write failing desktop unit tests**
  - `carousel_motion.rs` tests:
    - `manual_width_bounds_floor_matches_expanded_width_across_wide_and_narrow_viewports`
    - `resolved_custom_width_clamps_to_viewport_without_dropping_below_expanded_width`
  - `card_context_menu.rs` tests:
    - `restore_automatic_width_appears_only_when_custom_width_present_on_attached_and_detached_cards`
  - `settings_shell.rs` tests:
    - `visible_settings_pages_places_session_cards_under_general_after_language`
    - `session_cards_page_titles_and_toggle_copy_match_spec`
  - `workspace.rs` helper tests:
    - reorder target index & array move calculation (leftward, rightward, no-op, single card)
    - resize drag start width calculation when starting from resting width (`>= expanded_width`)

- [ ] **Step 2: Run tests to verify failure**
  - Run: `PATH="$HOME/.cargo/bin:$PATH" cargo test --manifest-path apps/native/Cargo.toml -p matou-native-desktop --lib`
  - Expected: FAIL (missing methods / variants).

- [ ] **Step 3: Implement `carousel_motion.rs`, `card_context_menu.rs`, `workspace_wiring.rs`, `settings_shell.rs`, and `workspace.rs`**
  - Implement width boundary helpers in `carousel_motion.rs`.
  - Implement `RestoreAutomaticWidth` in `card_context_menu.rs` and wire in `workspace_wiring.rs` (pass `has_custom_width: !in_split && self.custom_card_widths.contains_key(id)` and dispatch `SetSessionCardWidth { custom_width: None }`).
  - Implement `SettingsPage::SessionCards` in `settings_shell.rs` and connect `SettingsShellEvent::SetCardDynamicSort` in `workspace.rs`.
  - Implement `custom_card_widths`, right-edge resize handle + double-click reset + Escape cancel + width pill, and fixed-order drag-to-reorder + insertion line + floating pill + edge auto-scroll + Escape cancel in `workspace.rs`.
  - Ensure terminal PTY resize during active width drag stays smooth (throttle or commit cleanly on drag end so dragging is 60fps with zero stutter).

- [ ] **Step 4: Run desktop tests & workspace check**
  - Run: `PATH="$HOME/.cargo/bin:$PATH" cargo test --manifest-path apps/native/Cargo.toml -p matou-native-desktop`
  - Run identifier policy scan on all touched files (excluding pre-existing untracked `artifacts/`).
  - Expected: PASS (0 failures, 0 identifier violations).

---

### Task 4: End-to-End Verification & Real App Check

- [ ] **Step 1: Full native workspace test sweep**
  - Run `PATH="$HOME/.cargo/bin:$PATH" cargo test --manifest-path apps/native/Cargo.toml -p matou-native-core -p matou-native-runtime -p matou-native-desktop`
- [ ] **Step 2: Real app visual & interactive verification**
  - Build and launch dev `matou-native-desktop` (or run interactive verification on a clean temporary data root) to verify:
    1. Drag card right edge wider than 620px -> unfocus/hover other cards -> locked width holds; restart -> holds.
    2. Drag left stops at current expanded width (never shrinks to collapsed resting width); double-click edge & context menu restore automatic width.
    3. Settings › 通用 › 会话卡片 toggle OFF -> zero jump freeze across cards; new card appends at right; activity does not reorder.
    4. Fixed mode header drag reorder -> insertion line + ghost pill + smooth drop; restart preserves order; `mt list` matches screen order.
    5. Toggle ON -> dynamic sort resumes and header drag returns to canvas scroll.
