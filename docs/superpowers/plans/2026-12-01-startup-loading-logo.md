# Startup Loading Logo Animation Implementation Plan

> **For agentic workers:** Handed to Codex via `mt-foreman` per project dispatch policy. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the plain 6px blue dot on the full-window `startup-neutral` waiting screen with the approved pure-2D Matou ferrofluid momentum pass-through + blinking CLI cursor animation (`01 · 动量直穿 @ 1.35×`) across macOS and Windows.

**Architecture:** Add a self-contained cross-platform module `apps/native/desktop/src/startup_logo_loader.rs` containing (1) pure deterministic motion pose & 2D SDF straight-BGRA rasterizer with AABB culling, and (2) a GPUI `StartupLogoLoader` entity that renders frames on `cx.background_executor()` with inflight deduplication, proper `drop_image` cleanup, theme sync, and `reduced_motion` static fallback. Mount it exclusively inside `Workspace`'s `startup-neutral` loading/reconnecting branch and tear it down immediately once `self.hierarchy.is_some()` or an error banner is shown.

**Tech Stack:** Rust, GPUI `=0.2.2`, `image = "=0.25.10"` (no new dependencies).

**Spec:** `docs/superpowers/specs/2026-12-01-startup-loading-logo-design.md`

## Global Constraints

- Exact animation spec: mode `01 · 动量直穿`, speed multiplier `1.35` (`period = 2.8`, real cycle `~2.074s`), blinking `_` cursor (`blink_period = 1.06`, `bar_alpha = 0.06..1.0`), `>` always solid.
- Pure 2D flat vector look (no 3D highlights/shadows), exact `assets/logo.svg` layer interleaving (`orange-green` & `green-blue` behind `_`, `orange-blue` & three balls in front of `_`).
- GPUI `RenderImage` pixel format MUST be straight BGRA (`[B, G, R, A]`), matching `recovery_water_macos.rs:164-173`.
- Cross-platform: compiles and runs identically on macOS and Windows (no `#[cfg(target_os = "macos")]` gating on the loader).
- Preserve `"startup-neutral"` element ID and exact localized status labels (`"正在打开会话…"`, `"Opening session…"`, `"正在重新连接…"`, `"Reconnecting…"`).
- Do NOT touch `runtime-connection-status` (in-workspace floating reconnect pill) or `connection_message` error screen.
- Must pass `pnpm check:identifiers`, `cargo test -p matou-native-desktop`, and desktop probes.

## Review Focus

- **BGRA vs RGBA channel swap:** Swapping R/B silently turns orange `#D77553` into blue and blue `#0768F4` into orange; unit test must assert raw BGRA bytes at orange/green/blue node centers.
- **GPU texture leak on 60fps loop:** Replacing `RenderImage` every frame without `window.drop_image` / `cx.drop_image` leaks atlas memory during long 30s loads; ensure every replaced frame and unmount path drops old `Arc<RenderImage>`.
- **Background task survival after leaving `startup-neutral`:** Once `self.hierarchy` becomes `Some(_)`, `Workspace` must release `startup_logo` and stop scheduling new frames immediately so zero CPU/GPU work continues in the workspace.
- **NaN in bridge pinch exponent:** `sin(h * PI)` can dip slightly negative at `h = 1.0` due to float rounding; must clamp with `.max(0.0)` before `.powf(0.72)`.
- **Reduced motion & zero-size bounds:** When `reduced_motion()` is true, render exactly one static frame at `t = 0.0` (standard static Logo, `bar_alpha = 1.0`) and stop scheduling; when window bounds are zero, skip rasterizing without panicking.

---

### Task 1: Pure Rust 2D SDF Pose & Straight-BGRA Rasterizer (`startup_logo_loader.rs`)

**Files:**
- Create: `apps/native/desktop/src/startup_logo_loader.rs`
- Modify: `apps/native/desktop/src/lib.rs` (export `pub mod startup_logo_loader;`)

**Interfaces:**
- Produces:
  - `pub const LOGO_STAGE_PX: f32 = 248.0;`
  - `pub const ANIMATION_SPEED: f32 = 1.35;`
  - `pub struct LogoPose { ... }`
  - `pub fn sample_pose(elapsed_secs: f32, reduced_motion: bool) -> LogoPose`
  - `pub fn rasterize_pose_bgra(pose: &LogoPose, width: u32, height: u32, dark: bool) -> Vec<u8>`
  - `pub fn render_image_for_pose(pose: &LogoPose, width: u32, height: u32, dark: bool) -> Arc<RenderImage>`

- [ ] **Step 1: Write unit tests for pose geometry, 1.35× timing, cursor blink, reduced_motion, BGRA channel order, and NaN safety.**
- [ ] **Step 2: Implement `sample_pose` and AABB-accelerated `rasterize_pose_bgra` matching `docs/mockups/startup-loading-logo.html` 1:1.**
- [ ] **Step 3: Run `cargo test -p matou-native-desktop startup_logo_loader` and verify all tests pass.**

---

### Task 2: GPUI `StartupLogoLoader` View & `Workspace` Integration

**Files:**
- Modify: `apps/native/desktop/src/startup_logo_loader.rs` (add `StartupLogoLoader` GPUI `Entity` with background rasterization, inflight guard, theme updates, `drop_image` cleanup, `reduced_motion` support)
- Modify: `apps/native/desktop/src/workspace.rs` (hold `startup_logo: Option<Entity<StartupLogoLoader>>`, mount inside `startup-neutral` when `connection_message.is_none()`, sync theme on `apply_theme`, clear & drop when leaving `startup-neutral`)

**Interfaces:**
- Consumes: `sample_pose`, `render_image_for_pose`, `AppTheme` (`theme_tokens.rs`), `reduced_motion`
- Produces:
  - `pub struct StartupLogoLoader`
  - `impl StartupLogoLoader { pub fn new(theme: AppTheme, reduced_motion: bool) -> Self; pub fn set_theme(&mut self, theme: AppTheme, cx: &mut Context<Self>); pub fn release_images(&mut self, window: &mut Window, cx: &mut Context<Self>); }`

- [ ] **Step 1: Add GPUI view implementation with clean frame lifecycle (`window.drop_image` on frame swap + `cx.drop_image` on `Drop`), zero-bounds guard, and `reduced_motion` single-frame stop.**
- [ ] **Step 2: Wire into `Workspace::render` `startup-neutral` branch (keep `runtime-connection-status` and `connection_message` untouched) and release `startup_logo` when `self.hierarchy.is_some()` or error is active.**
- [ ] **Step 3: Add a workspace-level test verifying `startup-neutral` mounts the loader, retains `"正在打开会话…"`, and drops `startup_logo` once `hierarchy` arrives; also verify `runtime-connection-status` is unchanged.**
- [ ] **Step 4: Run `cargo test -p matou-native-desktop`, check desktop examples/probes build (`database_recovery_probe`, `session_levels_probe`), and run `pnpm check:identifiers`.**
