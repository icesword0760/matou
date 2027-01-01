<p align="center">
  <img src="assets/logo.png" width="128" alt="Matou logo">
</p>

<h1 align="center">Matou (码头)</h1>

<p align="center">
  <strong>A native multi-agent desktop workbench for AI coding</strong><br>
  Built in Rust + GPUI + <code>libghostty-vt</code> for macOS and Windows. Run Claude Code, Codex, Antigravity and DSH side by side —<br>
  with a native conversation UI, unified right drawer &amp; multi-tab aside chat, multi-provider &amp; account hot-swap, cross-agent project memory, built-in custom-role dispatch, custom skins &amp; sounds, fork DAG, kanban and Git worktrees.
</p>

<p align="center">
  <a href="https://github.com/icesword0760/matou/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/icesword0760/matou/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="License: GPL-3.0" src="https://img.shields.io/github/license/icesword0760/matou?color=blue"></a>
  <img alt="Stack: Rust + GPUI + libghostty-vt" src="https://img.shields.io/badge/stack-Rust%20%7C%20GPUI%20%7C%20Ghostty-000000">
  <img alt="Platforms: macOS and Windows" src="https://img.shields.io/badge/platform-macOS%20%7C%20Windows-2563eb">
  <a href="#feedback"><img alt="QQ Group: 454249629" src="https://img.shields.io/badge/QQ%20Group-454249629-12b7f5?logo=tencentqq&logoColor=white"></a>
</p>

<p align="center">
  <a href="#native-conversation-ui-right-drawer--aside-chat">Conversation &amp; Drawer</a> ·
  <a href="#custom-skins--voice-alerts">Custom Skins</a> ·
  <a href="#multi-provider-routing-account-switching--live-model-hot-swap">Providers &amp; Accounts</a> ·
  <a href="#built-in-zero-config-multi-agent-dispatch">Agent Dispatch</a> ·
  <a href="#cross-agent-project-memory--context-handoff">Memory &amp; Handoff</a> ·
  <a href="#multi-session-workbench--cross-card-collaboration">Workbench &amp; DAG</a> ·
  <a href="#download">Download</a> ·
  <a href="#build-from-source">Build</a> ·
  <a href="#feedback">Community</a> ·
  <a href="README.zh-CN.md">简体中文</a>
</p>

<br>

Matou is a native desktop workbench for AI coding on macOS and Windows with zero Node.js runtime dependency. It brings **Claude Code, Codex, Antigravity, DSH**, and regular shell sessions into a single recoverable workspace hierarchy — **Workspace → Task → Canvas → Session Card** — so you can run many agents in parallel in a native conversation interface, switch accounts and providers in place, share project memory across agents, dispatch subtasks to custom specialist roles, and always see what every session is doing, how much context it has used, and where it branched from.

> **Status**: Native release in active development. Published downloads are on [Releases](https://github.com/icesword0760/matou/releases/latest).
>
> **What's new in v0.3.11**: [Native Conversation UI across all 4 agents](#native-conversation-ui-right-drawer--aside-chat) (Claude Code, Codex, Antigravity, and DSH with inline diff approvals, compact horizontal confirmation cards, clipboard image/file attachment tiles, voice dictation, and 4-state draft queue), [Unified Right Drawer & Multi-Tab Aside Chat](#native-conversation-ui-right-drawer--aside-chat) (Aside, Git Diff, Files with Reveal, Session Details, Skill Preview, and History Rewind), full 4-agent permission alignment with `☆` star defaults (including Antigravity 5-tier `bypassPermissions` with silent reconnect), empty-card recovery water & seamless history-preserving reconnect, topbar + per-card HUD migration with refined sidebar filters, [Unified Multi-Provider & Native Account Trays](#multi-provider-routing-account-switching--live-model-hot-swap) (auto-detected Claude Code, Codex, Antigravity, and DSH accounts), [Cross-Agent Project Memory & Frozen-Brief Handoff](#cross-agent-project-memory--context-handoff), custom dispatch roles decoupled from CLI agents, opt-in activity card ordering, and automatic quit during Windows installer updates.
>
> **Video walkthrough**: [YouTube (Chinese, 5 min)](https://youtu.be/B95aYXkY6iU) · [Bilibili (Chinese, 5 min)](https://www.bilibili.com/video/BV1ZC1WzFEZC)
>
> **Community**: Join QQ Group **454249629** ([QR code](#feedback)) · [GitHub Issues](https://github.com/icesword0760/matou/issues)

<details>
<summary>Scan QQ Group QR code (454249629) / 扫码加入 QQ 体验反馈群</summary>

<br>
<img src="assets/qq-group.png" width="180" alt="Matou QQ group QR code (454249629)">

</details>

![Matou native multi-agent desktop workbench walkthrough](assets/shots/en/workspace-demo.gif)

> A full native workflow in one pass: Claude Code, Codex, and Antigravity cards run side by side with distinct agent icons; a background task raises an unread badge and opens through the tiered notification center; the DAG view maps parent/child branches; and the workspace board tracks task status via drag-and-drop. All screenshots and GIFs were captured in an isolated demo environment.

---

## Pure Native Stack (Rust + GPUI + libghostty-vt)

Matou has fully moved off Electron to a single native stack:

- **GPU-accelerated UI & terminal**: Rust + GPUI for crisp native rendering paired with `libghostty-vt` for fast terminal emulation under heavy multi-card output.
- **Zero Node.js runtime**: The session host, platform PTYs, `mt` control plane, agent hooks, and built-in `mt-foreman` dispatch engine all ship inside `matou-native-runtime`.
- **macOS & Windows native**: Supports Apple Silicon / Intel macOS and x64 / ARM64 Windows, including native titlebars, Windows Acrylic sidebar & recovery water animation, automatic graceful quit during Windows updates, ferrofluid startup loader, CJK IME composition, OS notifications, and external file drag-and-drop.

---

## Native Conversation UI, Right Drawer & Aside Chat

All four supported agents (**Claude Code, Codex, Antigravity, and DSH**) now run through protocol-native adapters inside a shared **GPUI conversation interface** (while plain shells remain zero-overhead `libghostty-vt` terminals, and any agent session can still hand off to its native CLI terminal whenever needed):

- **Zero-process Choose-Agent Launchpad**: New session cards open without spawning an idle subprocess — press `1–4` or click to start Codex, Claude Code, Antigravity, or DSH on demand, and star (`☆`) your default primary agent.
- **Rich timeline, inline diff approvals & compact confirmations**: Settled turns fold cleanly with hybrid summaries and a single turn-tail action bar; `Edit / MultiEdit / Write / Patch` approvals render **before/after diffs and content previews** directly in the card; all composer confirmations (unrestricted permissions, plan tasks, goal pause, MCP prompts, plugin reloads) use a **compact horizontal confirmation card** with `← / →` keyboard navigation.
- **Streamlined composer, clipboard paste & 4-state queue**: Paste screenshots or files straight from the OS clipboard (`Cmd/Ctrl + V`) into visual attachment tiles, toggle **Plan / Goal** inline mode pills, trigger voice dictation, and queue or steer follow-up drafts cleanly without blocking active turns.
- **Full 4-agent Shield permissions & `☆` defaults**: Switch permissions directly from each card's Shield button across Claude Code, Codex, DSH, and **all 5 Antigravity tiers** (Default, Accept Edits, Plan, Auto live in-process, plus red-badged `Bypass permissions` via `--dangerously-skip-permissions` with silent reconnect) — and star any tier as that agent's default for new cards.
- **Unified flush-right overlay drawer & Multi-Tab Aside Chat**: Open a side drawer right alongside any conversation card without spawning extra cards, switching seamlessly across 6 unified views:
  - **Multi-Tab Aside Chat (旁聊)**: Ask side questions in parallel tabs without polluting the main session context, with a live status badge on the card header.
  - **Git Diff**, **Project Files & Preview** (with one-click Reveal in Finder / Explorer), **Session Details** (MCP, hooks, tools, todos), **Skill Preview**, and **History Archive / Inline Rewind**.
- **Empty-card recovery water & seamless reconnect**: Empty cards show skin-aware animated **recovery water** while starting up; populated cards keep existing messages visible in place with zero blank flash during permission or account reconnects.

---

## Custom Skins & Voice Alerts

Beyond official Light / Dark / System themes, Matou ships a **full-surface native skin engine** paired with **custom notification sounds** — so you can bring your favorite art, game, or anime aesthetics into your daily coding workbench and co-create new packs with your local coding agents.

![Matou custom skin showcase poster: Van Gogh Starry Night (pre-installed starter pack)](assets/shots/custom-skin-starry.png)

![Matou custom skin showcase poster: Crimson Unit-02 (original geometric art)](assets/shots/custom-skin-crimson.png)

> Both showcase posters above were rendered directly by Matou's built-in offline poster generator — automatically redacted, complete with zone palette swatches and the bound 16-color ANSI terminal strip. Starting in **v0.3.3**, Matou automatically pre-imports the **Van Gogh Starry Night** pack into your custom skin library on first launch so you can try full-surface theming in one click (and rename, export, or delete it anytime like any user-imported pack).

![Switch custom skins live in Settings and the topbar quick switcher, copy the AI creation prompt, and preview showcase posters](assets/shots/en/custom-skin-demo.gif)

- **Pair custom skins with custom voice alerts**: Match a custom theme with a local audio file in **Settings → Notifications** — e.g. let your favorite character voice call you back whenever a background agent finishes a test run or waits for approval.
- **Shell + terminal themed as one**: Supports cross-tone zone palettes (e.g. dark sidebar paired with light paper terminal), multi-stop linear gradients, alpha-faded character/scene art, multi-color SVG badges, and parametric 45° chamfered notification drawer frames — covering every popover, settings page, DAG view, and bound 16-color terminal palette, with instant fallback to official themes from the topbar.
- **Let your local AI build `.matouskin` packs**: Copy the ready-to-use creation prompt from **Settings → Appearance & Skins** or the topbar quick skin switcher and hand your idea or reference artwork to Claude Code, Codex, or Antigravity. Guided by the bundled `SKIN_SPEC.md`, the agent writes a `.matouskin` pack into your chosen folder (default Desktop) for import inspection.
- **Single `.matouskin` format, safe hot-reload & poster export**: Validates contrast and asset safety on import, supports inline renaming, export/share, `mt skin check` CLI verification, and instant hot-reload (broken packs keep the last good frame and copy diagnostics for quick agent fixes). Built-in pure-Rust offline renderer exports clean 16:9 and 3:4 PNG showcase posters ready to share without leaking real project names or paths.

---

## Multi-Provider Routing, Account Switching & Live Model Hot-Swap

Real daily coding rarely stays on one subscription or one model. Matou manages both account quotas and model supply in one place so you do not have to juggle shell environment variables or restart active terminals.

### 1. Unified provider sharing, per-role assignment & zero-restart hot-swap

![Configure multiple model providers, assign models per role, and hot-swap live](assets/shots/en/provider-routing-demo.gif)

Open **Settings → Agent** to wire up all your model sources once and share them across **Claude Code, Antigravity, Codex, and DSH**:

- **Unified provider pool & cross-agent sharing**: Configure **Official subscriptions**, **DeepSeek**, **Zhipu GLM**, **Kimi**, **MiniMax**, and custom compatible API endpoints once and share them across all four agents, assigning target models and concrete reasoning effort independently per agent or role (`Opus`, `Sonnet`, `Haiku`, `Fable`) with live model discovery.
- **Zero-restart hot-swap & persistence**: Switch models or reasoning effort on official subscriptions or third-party endpoints — **the next message applies immediately without restarting running sessions**, with draft protection and persistence across cold resume, permission restarts, and forks.
- **Safe switching**: Rejected keys or timeouts keep your form intact for immediate retry, and editing a provider without changing its endpoint preserves the stored key.

API keys stay strictly on your machine and are sent only to the configured endpoint. Built-in presets are derived from [cc-switch](https://github.com/farion1231/cc-switch) (MIT).

### 2. Native multi-account auto-detection & inline switching across all 4 agents

![Switch between Claude subscription accounts from the footer bar](assets/shots/en/account-switch-demo.gif)

Manage multiple work and personal subscriptions side by side directly inside **Settings → Agent** (with quick account access from the top bar):

- **Auto-detected inline account trays**: Automatically discovers and manages native accounts for **Claude Code**, **Codex (ChatGPT Official)**, **Antigravity (Google Official, with 4-tier quota bars)**, and **DSH**, plus inline multi-account dropdowns for shared subscription providers.
- **Clean isolated sign-in & live quotas**: Adding accounts isolates browser logins so existing sessions never collide; each account displays remaining 5-hour / weekly quotas with refresh timestamps and keeps the last valid reading during transient network blips.
- **Seamless switching**: Switch the active account in one click — idle native sessions silently reconnect in place without closing cards or losing history or drafts.

Claude account storage and usage lookups are powered by [claude-swap](https://github.com/realiti4/claude-swap) (MIT) and stay compatible with the `cswap` CLI.

---

## Built-in Zero-Config Multi-Agent Dispatch

![Configure multi-agent dispatch roles in Settings and monitor live delegated tasks in the footer](assets/shots/en/dispatch-foreman-demo.gif)

Different coding agents shine at different jobs — let Claude Code plan and verify while delegating heavy coding or refactors to Codex, UI work to DSH, or targeted tasks to Antigravity.

Matou builds native dispatch (`mt-foreman`) directly into the runtime with zero external Node scripts required:

- **Settings → Dispatch → Roles & responsibilities** lets you define **custom dispatch roles decoupled from specific CLI agents** — bind any role to **Codex**, **DSH**, **Antigravity**, or **Claude Code** with its own default model, reasoning effort, activation mode (default worker / auto by specialty / on-demand), specialty notes, and cross-role delegation rules.
- **Project-local dispatch artifacts & trade-off visibility**: Dispatch briefs and delivery materials are stored per task inside the project (preserving resume for prior tasks), surface explicit trade-offs on delivery, and support verifying user quotes and disagreements during dispatch.
- **Switch DSH providers for dispatch.** After configuring a provider in DSH, click **Refresh local models**. Search for the provider or model in the DSH default model picker, choose the entry under the intended provider, and save. New assignments use that provider. Existing official selections keep using the official API. Chat model choices are independent.
- **Settings → Dispatch → Handbook** lets you edit and reset shared principles, kickoff and communication rules, and review rules separately for all projects. Each round keeps its own copy for both parties. Changes apply to active tasks from the next round.
- **Settings → Dispatch → Templates** lets you edit, preview and restore the brief and delivery report independently. Expand the brief’s attachment note to see when Matou includes the conversation path and review feedback. Fill every field, using “None” where inapplicable. A saved brief template applies to future briefs. The collaborator and reviewer use the report template saved at the start of their round. Personal settings stay separate from the standalone skill. The runner flags missing or empty sections it recognizes in the initial brief and each report. The lead checks free-form text and evidence.
- **Settings → Dispatch → Guides → Reference** shows the bundled skill’s guidance on task sizing, review, parallel work, merging, commands and troubleshooting.
- **Settings → Dispatch → Guides → Instructions** previews first-run and follow-up instructions using saved principles and wait times. Separate tabs show agent-specific rules and delegation conditions. Expand the handbook to see the full prompt or select Edit principles to change the source. Sample paths and feedback keep real conversations private.
- **Delivery and review**. The lead checks the result and fills evidence gaps before accepting it. `mt-foreman review` records acceptance, rework, or a pending user decision without calling a model. Follow-up turns include the feedback.
- **Cross-agent sub-delegation with no artificial concurrency cap**: Optionally allow an executing agent to delegate sub-tasks matching another enabled specialist's niche, and run as many parallel delegated workers as your workflow needs.
- **Full live visibility**: Every running delegated task appears as a live card in the footer **Agents** popover showing the agent, task name, model, and effort level — with interactive Q&A, resume-from-checkpoint, and completion notifications.

> Want the same supervisor workflow outside Matou in any plain terminal? See the standalone [agent-foreman](https://github.com/icesword0760/agent-foreman) skill.

---

## Cross-Agent Project Memory & Context Handoff

![Context handoff and memory workflow across parallel agents](assets/shots/en/context-optimizer-demo.gif)

Long projects span many sessions and multiple coding agents. Matou keeps project knowledge and context continuity first-class without requiring external MCP servers:

- **Shared cross-agent project memory (`Settings → Memory`)**: Maintain project-scoped memory shared across **Claude Code, Codex, Antigravity, and DSH** — automatically injected on session start and available for on-demand lookup so every agent shares the same architectural conventions and decisions.
- **Frozen-brief context handoff**: When a session's context ring nears capacity or you want to switch agents mid-task, open the card's **Handoff** dialog to generate a frozen, untruncated handoff brief with selectable content modes — resume seamlessly in a peer fork of the same agent or hand off directly into a different agent card.
- **Per-card context ring & details drawer**: Track live context usage right inside each card's composer bar, and open the unified right drawer to inspect MCP servers, hooks, tools, and todos without cluttering the bottom bar.

---

## Multi-Session Workbench & Cross-Card Collaboration

### 1. Four-level workspace with mixed agents side by side

Organize work by **Workspace → Task → Canvas → Session Card**, mixing **Claude Code, Codex, Antigravity, DSH**, and plain shells on the same canvas:

![Three parallel agent cards with distinct icons and unified footer HUD](assets/shots/en/workspace-demo.png)

![Drag any session card edge to resize its width while keeping card order fixed](assets/shots/en/card-width-drag-demo.gif)

- **Instant agent recognition, width dragging & opt-in activity ordering**: Every card header displays its official agent brand logo; drag individual card edges to custom widths, and optionally enable **activity-based ordering** (keeping the clicked card anchored under your pointer, with a subtle flying-card and breathing left-stack cue when active cards park off-screen).
- **Refined sidebar with live status & filters**: Track running and attention-needing tasks with live sidebar status dots and a collapsible search bar with **All / Active / Pending** filters.
- **Flexible splits & detached windows**: Use tabs plus horizontal/vertical splits, or detach any card into its own window and re-dock it anytime — both windows share the same live runtime session.

### 2. Natural-language cross-card control (`mt`)

Skip manual tab-hopping and copy-pasting. Ask your active agent directly:

> "Check the card on the right — did the regression suite pass?"
>
> "Read the parent session's latest output and compare Option A vs Option B."
>
> "Fork three child cards from here to test performance, compatibility, and rollback separately."

Every managed session receives the built-in `mt` control plane to inspect sibling/parent/child cards, read live screen or history, send inputs, and manage workspaces, tasks, canvases, and forks.

<details>
<summary>Built-in mt control commands</summary>

Supports `mt identify`, `mt list`, `mt read`, `mt history`, `mt commands`, `mt send`, `mt key`, `mt create`, `mt fork`, `mt remove`, `mt close`, `mt focus`, `mt switch`, and `mt-foreman`. Targets accept `self`, `left`, `right`, `parent`, `child:N`, `sibling:N`, or an explicit session ID.

</details>

### 3. Fork DAG & Git Worktree isolation

Press `Option + Tab` to open the DAG view and see how every session relates:

![Native GPUI session fork DAG visualization](assets/shots/en/session-dag-demo.png)

- **Two clear edge types**: Solid lines mark **Forks** (inheriting conversation context); dashed lines mark **relations** (linked in the same workflow without inheriting chat history).
- **Parallel Git Worktrees**: Fork alternative implementations into isolated Git worktrees, compare them safely, and merge or discard when done.
- **Search, zoom & jump**: Filter by title, path, branch, or recent output, then click any node to jump straight back to that card.

### 4. Clean top-bar & per-card controls, four-tier notifications & OS-level alerts

![Unified controls across all agents, tiered notification center, and card badges](assets/shots/en/agent-hud-notifications-demo.png)

- **Top bar + per-card controls (no crowded footer)**: Global controls (network egress status, notification center, right-drawer/terminal toggles, skin switcher, keyboard shortcuts) live cleanly in the **top bar**, while each card's own composer hosts its **Shield permission menu, context usage ring, model & effort picker, and handoff entry** — consistent across **Claude Code, Codex, Antigravity, and DSH**.
- **Four-tier in-app notifications**: When a background agent finishes, waits for confirmation, needs input, or hits an error, unread and status indicators bubble up across all four levels — **Session Card → Canvas Tab → Task → Workspace** — so you can trace attention from anywhere in the app while the card you are already watching stays quiet. The notification center lists summaries, source paths, and sound controls, jumping straight to the source card on click.
![Enable always-on OS notifications, pick a custom audio file, and test notifications in Settings](assets/shots/en/notification-settings-demo.gif)

- **Always-on native OS notifications & custom sounds**: Important agent events deliver native **macOS Notification Center** and **Windows Toast** alerts reliably whether Matou is focused or in the background (suppressing idle/auth noise). Under **Settings → Notifications**, import custom local audio files (MP3 / WAV / M4A, etc.), verify macOS alert style with a built-in **Send test notification** button, and click any OS alert to bring Matou forward to the exact session card.
- **Network egress status**: Live footer indicator checks network egress posture without blocking terminal responsiveness.

### 5. Workspace kanban board

![Native four-column workspace kanban board](assets/shots/en/workspace-board-demo.png)

Track tasks across **Ready, Running, Blocked, and Done** with compact cards showing title and session count, updated via drag-and-drop.

### 6. Automatic session recovery, full-content search & one-click session loading

![In-card seamless Markdown history view](assets/shots/en/history-seam-demo.png)

- **Automatic session recovery**: Persists workspaces, tasks, tabs, splits, working directories, Git worktrees, segmented terminal journals, and every agent's session binding. After a restart or unexpected exit, Matou automatically restores your full working state instead of making you rebuild terminals by hand.
- **Session content search**: Press `Cmd + F` (`Ctrl + F` on Windows) inside any card to search across live output and long terminal history with match navigation; search by title, path, branch, or conversation content in the DAG view and project session browser to find where any decision happened.
- **One-click session loading & seamless Markdown history**: Skip copying session IDs or typing `--resume` flags — browse existing local Claude Code, Codex, Antigravity, and DSH conversations grouped by project (with virtualized fast history scrolling and synced renamed titles) and load any of them straight into a card in one click. Inside a card, scroll up seamlessly into full **Markdown-rendered** conversation history above the live terminal.
- **External file drag-and-drop**: Drag files from Finder or Windows Explorer directly into a card to insert quoted paths and focus the terminal immediately.

---

## Download

1. Download the latest release for your platform from [Releases](https://github.com/icesword0760/matou/releases/latest) (macOS Apple Silicon: `Matou-<version>-mac-arm64.dmg`; Windows x64: `Matou-<version>-win-x64.exe`).
2. On macOS, open the DMG and drag **码头** into **Applications** (if macOS blocks the first launch, allow it under **System Settings → Privacy & Security → Open Anyway**). On Windows, run the installer (if SmartScreen warns on first launch, choose **More info → Run anyway**).
3. Install and sign in to whichever agent CLIs you plan to use (Claude Code, Codex, Antigravity, DSH). In-app update notifications alert you when newer builds are available.

---

## Build from source

Requires stable Rust & Cargo, Python 3.12+, Zig `0.17.0`, Git, and `curl`. macOS requires Xcode Command Line Tools; Windows requires Visual Studio C++ build tools and the Windows SDK. Tooling and packaging scripts use Node.js 22.16+ and pnpm 10.17.1 (zero npm dependencies); Python account sidecar tests and builds use `uv`.

Prepare the pinned GPUI and `libghostty-vt` libraries, fetch locked crates, and build (Apple Silicon example):

```bash
python3 apps/native/scripts/prepare-gpui.py
python3 apps/native/terminal/scripts/build-libs.py --target aarch64-apple-darwin
cargo fetch --manifest-path apps/native/Cargo.toml --locked
pnpm build:native
```

Use `--target x86_64-apple-darwin` on Intel Macs, or `python` with `x86_64-pc-windows-msvc` / `aarch64-pc-windows-msvc` on Windows. See the [native workspace guide](apps/native/README.md) for platform details.

### Common commands

| Command | Purpose |
| --- | --- |
| `pnpm test` | Run identifier checks, tooling tests, Python sidecar tests, and Rust workspace tests on macOS |
| `pnpm test:native` | Run Rust workspace tests on macOS or Windows (build debug runtime first) |
| `pnpm accounts:build` | Build the local Claude accounts sidecar |
| `pnpm router:build` | Build the patched Go model router sidecar |
| `pnpm package:mac` | Package signed macOS DMG and ZIP releases |
| `pnpm package:win --model-router <dir>` | Build Windows x64 / ARM64 installer or portable ZIP |
| `pnpm install:mac --source <abs-path.app> [--no-backup]` | Update `/Applications/码头.app` after quitting Matou. Use `--no-backup` to skip the old ZIP and automatic rollback |

See the [release guide](docs/release/cloud-updates.md) for signing and update feed configuration.

---

## Project layout & privacy

```text
apps/native/
├── desktop/               GPUI native desktop UI and terminal rendering
├── runtime/               Session host, platform PTYs, multi-agent hooks, context optimizer & mt / mt-foreman
├── core/                  Domain model, SQLite metadata and segmented journal
├── terminal/              libghostty-vt Rust bindings and patches
└── packaging/             Icons, signing entitlements and Finder quick action

tooling/claude-accounts/   Python Claude accounts sidecar
tooling/model-router/      Go model router build & verification scripts
tooling/packaging/         Native macOS & Windows packagers
docs/                      Product specs, architecture and release guides
```

- **Local-first data**: Workspace metadata lives in local SQLite, terminal output in segmented journals, and account credentials / provider API keys remain strictly on disk. Matou only makes explicit utility requests (update checks, account usage refreshes, manual model discovery, and egress checks); conversation traffic always flows from your agent CLIs directly to your chosen providers.
- **Archive**: The legacy Electron codebase is preserved at Git tag `archive/electron-0.2-final`.

---

## FAQ

**Which platforms are supported?**
Source builds target macOS (Apple Silicon & Intel) and Windows (x64 & ARM64). Check [Releases](https://github.com/icesword0760/matou/releases/latest) for currently published prebuilt installers.

**How is Matou different from other AI terminal managers?**
Instead of just wrapping tabs or worktrees in a sidebar, Matou combines **a native 4-agent conversation UI with unified right drawer & aside chat, multi-provider & multi-account live hot-swap, built-in custom-role dispatch, cross-agent project memory & context handoff, three synchronized views (cards / DAG / kanban), and `mt` cross-card control** in a single native app.

**Does it support both English and Chinese?**
Yes. The UI follows your OS language automatically and supports manual switching in settings / menu. See [#4](https://github.com/icesword0760/matou/issues/4).

---

## Feedback

- Open an [issue](https://github.com/icesword0760/matou/issues) for bugs or feature ideas.
- For recovery, fork, notification, or multi-window reports, include reproduction steps, OS version, and shareable demo data.
- Join the user feedback QQ group **454249629**, or scan the QR code below:

<img src="assets/qq-group.png" width="200" alt="Matou QQ group QR code (454249629)">

## License

Released under the [GNU General Public License v3.0](LICENSE). You are free to use, modify, and redistribute it; derivative works must be released under the same license.

---

If Matou saves you time juggling multiple AI coding agents, a ⭐ is appreciated.
