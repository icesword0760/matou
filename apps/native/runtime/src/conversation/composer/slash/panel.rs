//! Preferences are owned by the installed agent. Only a verified menu row
//! can open a selector. Keyboard events are enumerated, tied to the last
//! presented page and discarded as soon as that page changes. Session
//! commands always stay on the original conversation adapter.
use super::*;
use crate::protocol::{PanelInput, PanelKey, PanelPage, PanelRow, PanelState};

// These are handlers, never a source of command names. A plugin named like
// a handler still needs an exact, fresh built-in menu match on this client.
pub(super) fn supported(provider: ProviderId, name: &str) -> bool {
    use ProviderId::*;
    matches!(
        (provider, name),
        (_, "theme")
            | (
                Codex,
                "keymap"
                    | "memories"
                    | "presets"
                    | "tui"
                    | "mcp"
                    | "config"
                    | "experimental"
                    | "statusline"
                    | "title"
                    | "plugins"
                    | "hooks"
            )
            | (Claude | Antigravity, "keybindings")
            | (
                Claude,
                "autocompact"
                    | "changelog"
                    | "config"
                    | "plugin"
                    | "hooks"
                    | "mcp"
                    | "output-style"
                    | "tui"
            )
            | (Antigravity, "config" | "hooks" | "mcp")
            | (
                Dsh,
                "settings" | "config" | "lang" | "plugin" | "hooks" | "mcp" | "preset"
            )
    )
}

pub(super) struct Panel {
    request_id: u64,
    stop: Arc<AtomicBool>,
    keys: mpsc::SyncSender<(u64, PanelKey)>,
    events: mpsc::Receiver<PanelState>,
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Menus {
    pub(crate) fn panel(
        &mut self,
        request_id: u64,
        input: PanelInput,
        allowed: bool,
    ) -> Option<PanelState> {
        match input {
            PanelInput::Open { name, sequence } => {
                self.panel = None;
                let from_display = sequence == self.sequence
                    || self.reading.is_some() && sequence.checked_add(1) == Some(self.sequence);
                let listed = matches!(&self.last, Some((_, CommandMenu::Ready(entries)|CommandMenu::Partial(entries)))
                    if entries.iter().any(|e|e.name==name && e.panel));
                let Some(launch) = self.launch.clone().filter(|l| {
                    allowed
                        && request_id > 0
                        && from_display
                        && listed
                        && supported(l.provider, &name)
                }) else {
                    return Some(PanelState::Unavailable);
                };
                let (keys, requests) = mpsc::sync_channel(1);
                let (tx, events) = mpsc::channel();
                let stop = Arc::new(AtomicBool::new(false));
                let cancel = stop.clone();
                if thread::Builder::new()
                    .name("agent-preferences".into())
                    .spawn(move || {
                        let result = interact(&launch, &name, &cancel, requests, &tx);
                        let _ = tx.send(result.unwrap_or(PanelState::Unavailable));
                    })
                    .is_err()
                {
                    return Some(PanelState::Unavailable);
                }
                self.panel = Some(Panel {
                    request_id,
                    keys,
                    events,
                    stop,
                });
                Some(PanelState::Loading)
            }
            PanelInput::Close => {
                if self
                    .panel
                    .as_ref()
                    .is_some_and(|p| p.request_id == request_id)
                {
                    self.panel = None;
                }
                None
            }
            PanelInput::Press { revision, key } => {
                let p = self.panel.as_ref().filter(|p| p.request_id == request_id)?;
                if !allowed || p.keys.try_send((revision, key)).is_err() {
                    self.panel = None;
                    return Some(PanelState::Changed);
                }
                None
            }
        }
    }

    pub(crate) fn poll_panel(&mut self) -> Option<(u64, PanelState)> {
        let p = self.panel.as_ref()?;
        let request = p.request_id;
        let next = match p.events.try_recv() {
            Ok(state) => state,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(_) => PanelState::Unavailable,
        };
        if !matches!(next, PanelState::Ready(_)) {
            self.panel = None;
        }
        Some((request, next))
    }
}

fn key_bytes(key: PanelKey) -> &'static [u8] {
    match key {
        PanelKey::Up => b"\x1b[A",
        PanelKey::Down => b"\x1b[B",
        PanelKey::Right => b"\x1b[C",
        PanelKey::Left => b"\x1b[D",
        PanelKey::Tab => b"\t",
        PanelKey::Back => b"\x1b",
        PanelKey::Choose => b"\r",
        PanelKey::Space => b" ",
        PanelKey::Focus(_) | PanelKey::Shortcut { .. } => b"",
    }
}

// A highlighted suggestion alone can be a fuzzy match. Require the
// independently rendered input line to echo exactly what we typed.
fn echoes(provider: ProviderId, line: &str, query: &str) -> bool {
    let input = match provider {
        ProviderId::Codex => line.strip_prefix('›'),
        ProviderId::Claude => line.strip_prefix('❯'),
        ProviderId::Antigravity => line.strip_prefix('>'),
        ProviderId::Dsh => line
            .strip_prefix('│')
            .and_then(|l| l.trim_start().strip_prefix(['⌘', '❯', '>']))
            .and_then(|l| l.trim_end().strip_suffix('│')),
    };
    input.is_some_and(|s| s.trim() == query)
}

pub(super) fn open_command(launch: &Launch, name: &str, stop: &AtomicBool) -> Result<Client> {
    // Plugin diagnostics are printed as a single long report.
    let rows = if launch.provider == ProviderId::Dsh && name == "plugin" {
        180
    } else {
        ROWS
    };
    let mut client = Client::start(launch, rows)?;
    let query = format!("/{name}");
    let lines = suggestions(&mut client, launch, stop, &query)?;
    let provider = launch.provider;
    // A client may repaint a partial match or highlight the first fuzzy
    // suggestion before it finishes processing the last character. Only
    // choose a stable, unique, exact row; never submit an unmatched query.
    let mut frame = lines;
    let mut stable = false;
    let started = Instant::now();
    loop {
        ensure!(
            !stop.load(Ordering::Acquire) && started.elapsed() < Duration::from_secs(3),
            "selector changed"
        );
        let exact = page(provider, &frame).is_some_and(|(selected, items)| {
            selected == name && items.iter().filter(|i| i.name == name).count() == 1
        }) && frame.iter().any(|s| echoes(provider, s, &query));
        if exact && stable {
            break;
        }
        stable = exact;
        frame = client.frame(Duration::from_millis(100))?;
    }
    client.process.write(b"\r")?;
    Ok(client)
}

fn interact(
    launch: &Launch,
    name: &str,
    stop: &AtomicBool,
    requests: mpsc::Receiver<(u64, PanelKey)>,
    tx: &mpsc::Sender<PanelState>,
) -> Result<PanelState> {
    if name == "keybindings" {
        return shortcuts::edit(launch, stop, requests, tx);
    }
    let mut client = open_command(launch, name, stop)?;
    let provider = launch.provider;
    let mut revision = 1;
    let mut view =
        wait_page(&mut client, provider, name, revision, stop, None)?.context("no selector")?;
    // Claude puts the cursor in its search box by default, while still
    // rendering a marker on the first setting. Focus the list before
    // exposing a clickable row, or the first navigation key is swallowed.
    if provider == ProviderId::Claude && name == "config" && view.hint.contains("↑ to switch tabs")
    {
        client.process.write(key_bytes(PanelKey::Down))?;
        view =
            wait_page(&mut client, provider, name, revision, stop, None)?.context("no settings")?;
    }
    let local_choice = provider == ProviderId::Claude && matches!(name, "output-style" | "tui");
    let mut last_input = Instant::now();
    let mut checked = last_input;
    loop {
        tx.send(PanelState::Ready(view.clone()))?;
        let (sent, key) = loop {
            if last_input.elapsed() > Duration::from_secs(120) {
                return Ok(PanelState::Expired);
            }
            if stop.load(Ordering::Acquire) {
                let _ = client.process.write(b"\x1b");
                return Ok(PanelState::Closed);
            }
            match requests.recv_timeout(Duration::from_millis(80)) {
                Ok(key) => break key,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if checked.elapsed() >= Duration::from_millis(480) {
                        checked = Instant::now();
                        let frame = client.frame(Duration::from_millis(16))?;
                        if let Some(mut fresh) = parse(provider, name, &frame, revision)
                            && !local_choice
                            && fresh != view
                        {
                            revision += 1;
                            fresh.revision = revision;
                            view = fresh;
                            tx.send(PanelState::Ready(view.clone()))?;
                        }
                    }
                    continue;
                }
                Err(_) => return Ok(PanelState::Closed),
            }
        };
        last_input = Instant::now();
        if sent != revision {
            continue;
        }
        let now = client.frame(Duration::from_millis(24))?;
        let Some(fresh) = parse(provider, name, &now, revision) else {
            return Ok(PanelState::Changed);
        };
        if local_choice && fresh.rows == view.rows && fresh.title == view.title {
            if output::select(launch, name, &mut view, key, &mut client, stop)? {
                return Ok(PanelState::Closed);
            }
            revision += 1;
            view.revision = revision;
            continue;
        }
        if fresh != view {
            // Some clients render defaults first, then account settings. Do
            // not apply a click to a different value. Plain movement is safe
            // when neither the list length nor the cursor has changed.
            let move_only = matches!(key, PanelKey::Up | PanelKey::Down)
                && fresh.focus == view.focus
                && fresh.rows.len() == view.rows.len()
                && fresh.title == view.title;
            view = fresh;
            if !move_only {
                revision += 1;
                view.revision = revision;
                continue;
            }
        }
        if stop.load(Ordering::Acquire) {
            return Ok(PanelState::Closed);
        }
        let plugin_tab = provider == ProviderId::Claude
            && name == "plugin"
            && matches!(key, PanelKey::Right | PanelKey::Left)
            && view.hint.contains("←/→");
        if view.focus.is_none() && !view.capture && !plugin_tab {
            if key == PanelKey::Back {
                return Ok(PanelState::Closed);
            }
            continue;
        }
        if view.capture != matches!(key, PanelKey::Shortcut { .. }) && key != PanelKey::Back {
            continue;
        }
        let mut action = key;
        let mut repeats = 1;
        if let PanelKey::Focus(index) = key {
            let from = view.focus.context("no selection")?;
            ensure!(
                view.rows.get(index).is_some_and(|r| r.choice),
                "not a choice"
            );
            if from == index {
                continue;
            }
            repeats = view.rows[from.min(index)..=from.max(index)]
                .iter()
                .filter(|r| r.choice)
                .count()
                .saturating_sub(1);
            ensure!((1..=ROWS as usize).contains(&repeats), "invalid selection");
            action = if index > from {
                PanelKey::Down
            } else {
                PanelKey::Up
            };
        }
        if provider == ProviderId::Claude && name == "autocompact" {
            action = match action {
                PanelKey::Up => PanelKey::Left,
                PanelKey::Down => PanelKey::Right,
                _ => action,
            };
        }
        if matches!(action, PanelKey::Choose | PanelKey::Space) && view.focus.is_none() {
            return Ok(PanelState::Changed);
        }
        if let PanelKey::Shortcut { .. } = action {
            ensure!(
                provider == ProviderId::Codex && name == "keymap" && view.capture,
                "not a recorder"
            );
            let Some(bytes) = shortcuts::codex_bytes(action) else {
                continue;
            };
            shortcuts::before_recording(launch)?;
            if stop.load(Ordering::Acquire) {
                return Ok(PanelState::Closed);
            }
            client.process.write(&bytes)?;
        } else {
            client.process.write(&key_bytes(action).repeat(repeats))?;
        }
        revision += 1;
        let Some(next) = wait_page(&mut client, provider, name, revision, stop, Some(&view))?
        else {
            return Ok(PanelState::Closed);
        };
        view = next;
    }
}

fn wait_page(
    client: &mut Client,
    provider: ProviderId,
    name: &str,
    revision: u64,
    stop: &AtomicBool,
    old: Option<&PanelPage>,
) -> Result<Option<PanelPage>> {
    let started = Instant::now();
    let mut last = None;
    while started.elapsed() < Duration::from_millis(if old.is_some() { 750 } else { 3500 }) {
        ensure!(!stop.load(Ordering::Acquire), "cancelled");
        let lines = client.frame(Duration::from_millis(100))?;
        let current = parse(provider, name, &lines, revision);
        if let Some(p) = &current {
            if last.as_ref() == Some(p)
                || old.is_some_and(|o| o.focus != p.focus && o.title == p.title)
            {
                return Ok(current);
            }
        } else if old.is_some()
            && started.elapsed() > Duration::from_millis(250)
            && lines.iter().any(|l| prompt(provider, l))
        {
            return Ok(None);
        }
        last = current;
    }
    Ok(last)
}

pub(super) fn content(line: &str) -> &str {
    line.trim_matches(|c: char| c.is_whitespace() || matches!(c, '│' | '┃' | '╎' | '┊'))
}

pub(super) fn safe(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    !text
        .chars()
        .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        && ![
            "authorization:",
            "bearer ",
            "token=",
            "api_key",
            "api key:",
            "password",
            "secret",
            "://",
            "sk-",
        ]
        .iter()
        .any(|s| lower.contains(s))
        && !text
            .split_whitespace()
            .any(|w| w.contains('@') && w.contains('.') || w.len() > 160)
}

fn parse(provider: ProviderId, name: &str, lines: &[String], revision: u64) -> Option<PanelPage> {
    // The boxed settings form in DSH also uses "❯ key   value" rows.
    // Distinguish it from the suggestion list by the form header below.
    if provider != ProviderId::Dsh && page(provider, lines).is_some() {
        return None;
    }
    if let Some(result) = output::read(provider, name, lines, revision) {
        return Some(result);
    }
    let marker = match provider {
        ProviderId::Codex => '›',
        ProviderId::Antigravity => '>',
        ProviderId::Claude | ProviderId::Dsh => '❯',
    };
    if provider == ProviderId::Codex && name == "keymap" {
        if let Some(start) = lines.iter().position(|s| content(s) == "Remap Shortcut") {
            let body = &lines[start + 1..];
            let action = body
                .iter()
                .map(|s| content(s))
                .find(|s| s.starts_with("Action:") && safe(s))?;
            let hint = body
                .iter()
                .map(|s| content(s))
                .find(|s| s.starts_with("Press the new key") && safe(s))?;
            return Some(PanelPage {
                capture: true,
                revision,
                title: "Remap Shortcut".into(),
                rows: vec![PanelRow {
                    label: action.into(),
                    current: false,
                    choice: false,
                }],
                focus: None,
                hint: hint.into(),
            });
        }
    }
    let theme = name == "theme";
    let first = lines.iter().position(|s| {
        let t = content(s);
        if !safe(t) || s.starts_with('│') && provider == ProviderId::Dsh && !theme {
            return false;
        }
        if theme {
            return t.starts_with("Select Syntax Theme")
                || t.starts_with("Color Scheme")
                || t.starts_with("Color theme")
                || t == "Theme"
                || t.contains("颜色主题")
                || t == "主题";
        }
        let t = t.to_lowercase();
        (provider == ProviderId::Codex && name == "keymap" && t == "edit shortcut")
            || (provider == ProviderId::Codex && name == "memories" && t == "enable memories?")
            || (provider == ProviderId::Claude
                && name == "autocompact"
                && t == "auto-compact window")
            || (provider == ProviderId::Dsh
                && matches!(
                    (name, t.as_str()),
                    ("lang", "ui language" | "界面语言")
                        | ("preset", "kernel agent preset" | "内核智能体预设")
                ))
            || [
                name,
                "configuration",
                "settings",
                "plugin settings",
                "plugins",
                "keymap",
                "mcp",
                "hooks",
                "experimental",
                "select ",
                "manage ",
                "output style",
                "status line",
                "terminal title",
                "语言",
                "设置",
                "主题",
                "插件",
                "快捷键",
            ]
            .iter()
            .any(|v| t.starts_with(v))
                && !t.contains(" /")
                && t.len() <= 168
    })?;
    let title = content(&lines[first])
        .split("    ")
        .next()?
        .trim()
        .to_owned();
    let mut rows = Vec::new();
    let mut focus = None;
    let mut hint = String::new();
    let mut subtitle = false;
    for full in &lines[first + 1..] {
        if provider == ProviderId::Codex
            && name == "memories"
            && full.starts_with('›')
            && !content(full)
                .trim_start_matches('›')
                .trim_start()
                .starts_with(|c: char| c.is_ascii_digit())
        {
            continue;
        }
        if full.starts_with("› Ask Codex")
            || full.starts_with("› Try ")
            || full.starts_with("│ ❯ Say something")
            || full.starts_with("New version available:")
        {
            break;
        }
        if theme
            && provider == ProviderId::Antigravity
            && (full.starts_with('│') || full.starts_with('╰'))
        {
            continue;
        }
        let raw = content(full);
        let lower = raw.to_ascii_lowercase();
        if (lower.contains("enter")
            && (lower.contains("esc") || lower.contains("toggle") || lower.contains("confirm")))
            || lower.starts_with("keyboard:")
            || lower.contains("to navigate ·")
            || lower.contains("←/→") && lower.contains("esc to close")
        {
            if safe(raw) {
                hint = raw.split_whitespace().collect::<Vec<_>>().join(" ");
            }
            if lower.starts_with("keyboard:") || lower.contains("esc to") {
                break;
            }
            continue;
        }
        if raw.starts_with("╌") && focus.is_some() && theme {
            break;
        }
        if raw.is_empty()
            || raw == marker.to_string()
            || raw.starts_with("⌸")
            || raw.starts_with("╭")
            || raw.starts_with("╰")
            || raw.starts_with("──")
            || raw.starts_with("▔")
            || raw.starts_with("↑")
            || raw.starts_with("↓")
            || !raw.chars().any(char::is_alphanumeric)
        {
            continue;
        }
        // Keymap prints its filter bar, categories and search instructions
        // above every page. Those lines are not shortcut actions. In a
        // narrow card they can otherwise push the selection below the fold.
        if provider == ProviderId::Codex
            && name == "keymap"
            && title == "Keymap"
            && (lower.starts_with("all configurable")
                || lower.contains("customized,")
                || lower.starts_with("all ") && lower.contains("common")
                || lower.contains("vim  navigation")
                || lower.starts_with("type to search")
                || lower.starts_with("agents  approval"))
        {
            continue;
        }
        let active = raw.starts_with(marker);
        let text = raw.strip_prefix(marker).unwrap_or(raw).trim();
        if text.starts_with('/') || text.is_empty() {
            continue;
        }
        if provider == ProviderId::Dsh && matches!(name, "lang" | "preset") {
            if subtitle && !active {
                subtitle = false;
                continue;
            }
            if text.contains("(failed to load)") {
                continue;
            }
            subtitle = true;
        }
        let current = text.contains("(current)") || text.contains('✔') || text.contains('✓');
        let (body, choice) = if theme {
            let body = match provider {
                ProviderId::Dsh => {
                    if !text.contains("██") {
                        continue;
                    }
                    text.split("██").next()?
                }
                ProviderId::Codex => {
                    if text.starts_with("Custom ")
                        || text.starts_with("Type ")
                        || text.starts_with("Filter ")
                    {
                        continue;
                    }
                    let t = text.split("    ").next()?.trim();
                    if t.starts_with(|c: char| c.is_ascii_digit()) && t.contains(' ') {
                        continue;
                    }
                    t
                }
                ProviderId::Claude => {
                    if text.starts_with("Choose ")
                        || text.starts_with("Preview")
                        || text.starts_with("Syntax theme:")
                    {
                        continue;
                    }
                    text
                }
                ProviderId::Antigravity => text.split(['│', '╭', '╰']).next()?,
            };
            (body, true)
        } else {
            let info = provider == ProviderId::Claude
                && name == "plugin"
                && text.contains(" ")
                && !text.starts_with('[')
                && !text.starts_with('◯')
                && !text.starts_with('✔')
                || provider == ProviderId::Codex
                    && name == "memories"
                    && !text.starts_with(|c: char| c.is_ascii_digit())
                || title == "Edit Shortcut"
                    && !active
                    && !text.starts_with(|c: char| c.is_ascii_digit())
                || lower.starts_with("search")
                || lower.contains("changes save automatically")
                || lower == "general  search"
                || lower.starts_with("appearance  ")
                || lower.contains("type to ")
                || lower.starts_with("all configurable")
                || lower.contains("customized,")
                || lower.starts_with("⌕")
                || lower.starts_with('[') && lower.ends_with("items]");
            (text, !info || active)
        };
        let label = body
            .trim_start_matches(['✔', '✓'])
            .trim_end_matches(['✔', '✓'])
            .trim()
            .trim_end_matches("(current)")
            .trim()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !safe(&label) || label.is_empty() {
            if active {
                return None;
            }
            continue;
        }
        if active && focus.replace(rows.len()).is_some() {
            return None;
        }
        rows.push(PanelRow {
            label,
            current,
            choice,
        });
    }
    // A normal command prompt with a slash in its history is not a panel.
    if rows.is_empty() || focus.is_none() {
        return None;
    }
    Some(PanelPage {
        capture: false,
        revision,
        title,
        rows,
        focus,
        hint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_input_line_confirms_an_exact_command() {
        for (agent, input) in [
            (ProviderId::Claude, "❯ /theme"),
            (ProviderId::Antigravity, "> /theme"),
            (ProviderId::Dsh, "│ ⌘ /theme        │"),
            (ProviderId::Codex, "› /theme"),
        ] {
            assert!(echoes(agent, input, "/theme"));
            assert!(!echoes(agent, input, "/them"));
            assert!(!echoes(agent, &format!("{input}  Change colors"), "/theme"));
        }
    }

    #[test]
    fn selectors_keep_the_cursor_separate_from_the_saved_value() {
        for (provider, header, one, two) in [
            (
                ProviderId::Codex,
                "Select Syntax Theme",
                "blue (current)       code",
                "› amber      code",
            ),
            (ProviderId::Claude, "Theme", "✔ blue", "❯ amber"),
            (
                ProviderId::Antigravity,
                "Color Scheme",
                "blue (current)      ╭────",
                "> amber           │ preview",
            ),
            (
                ProviderId::Dsh,
                "Color theme     Theme preview",
                "blue  ██████ ✓          preview",
                "❯ amber  ██████          preview",
            ),
        ] {
            let view = parse(
                provider,
                "theme",
                &[header.into(), one.into(), two.into()],
                4,
            )
            .unwrap();
            assert!(view.rows[0].current && !view.rows[1].current);
            assert_eq!(
                (&view.rows[1].label, view.focus),
                (&"amber".to_owned(), Some(1))
            );
            assert!(parse(provider, "theme", &[header.into(), one.into()], 5).is_none());
        }
    }
}
