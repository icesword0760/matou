//! A few clients print a result, usage line or horizontal selector in
//! place of a vertical list. Parse just that result, never prompt/history
//! text, and let the client confirm any changes.
use super::*;
use crate::protocol::{PanelKey, PanelPage, PanelRow};

fn page(revision: u64, title: &str, labels: impl IntoIterator<Item = String>) -> Option<PanelPage> {
    let rows = labels
        .into_iter()
        .filter(|v| !v.trim().is_empty() && panel::safe(v))
        .take(120)
        .map(|label| PanelRow {
            label,
            current: false,
            choice: false,
        })
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return None;
    }
    Some(PanelPage {
        revision,
        title: title.to_owned(),
        rows,
        focus: None,
        capture: false,
        hint: String::new(),
    })
}

pub(super) fn read(
    provider: ProviderId,
    name: &str,
    lines: &[String],
    rev: u64,
) -> Option<PanelPage> {
    let parts = lines
        .iter()
        .map(|l| panel::content(l).trim_start_matches('⎿').trim())
        .collect::<Vec<_>>();
    let first = |s: &str| parts.iter().copied().find(|l| l.starts_with(s));
    match (provider, name) {
        (_, "mcp") => {
            if let Some(s) = first("No MCP servers ") {
                return page(
                    rev,
                    "MCP",
                    [s.split_once(". ").map_or(s, |(v, _)| v).to_owned()],
                );
            }
            if provider == ProviderId::Codex && parts.contains(&"🔌  MCP Tools") {
                return page(
                    rev,
                    "MCP",
                    parts
                        .iter()
                        .filter(|s| {
                            s.starts_with("• ")
                                && (s.contains("connected")
                                    || s.contains("disabled")
                                    || s.contains("failed"))
                        })
                        .map(|s| s.trim_start_matches("• ").into()),
                );
            }
            None
        }
        (ProviderId::Dsh, "plugin") => {
            // The native report lists diagnostics and individual plugin
            // states. Display only those rows, never command history.
            let entries = parts
                .iter()
                .filter(|s| {
                    s.contains(" · ")
                        && (s.contains(" · rows ")
                            || s.contains(" · management-required · ")
                            || s.contains(" · locked (")
                            || s.contains(" · not removable"))
                })
                .map(|s| s.to_string());
            page(rev, "Plugins", entries)
        }
        (ProviderId::Dsh, "hooks") => {
            let s = first("DSH hooks")?;
            if !s.contains("not mounted") {
                return None;
            }
            page(
                rev,
                "Hooks",
                parts
                    .iter()
                    .filter(|l| l.starts_with("DSH hooks") || l.starts_with("Mount the matching"))
                    .map(|l| l.to_string()),
            )
        }
        (ProviderId::Dsh, "config") => page(
            rev,
            "Configuration",
            parts
                .iter()
                .filter(|l| {
                    [
                        "Example config ",
                        "Launch ",
                        "Model route ",
                        "Config source ",
                        "Config file ",
                    ]
                    .iter()
                    .any(|tag| l.starts_with(tag))
                })
                .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")),
        ),
        (ProviderId::Codex, "presets") if parts.contains(&"Presets") => {
            let empty = first("No presets saved.")?;
            page(
                rev,
                "Presets",
                [empty.split_once(". ").map_or(empty, |(v, _)| v).into()],
            )
        }
        (ProviderId::Claude, "plugin") if first("Plugins  ").is_some() => {
            // Loading, empty and unavailable marketplace tabs still allow
            // moving to Installed. Don't turn a subtitle into a selection.
            let header = first("Plugins  ")?;
            let footer = parts
                .iter()
                .find(|l| l.contains("←/→") && l.contains("esc to close"))?;
            let start = parts.iter().position(|s| *s == header)?;
            let body = &parts[start + 1..];
            if body.iter().any(|s| s.starts_with('❯')) {
                return None;
            }
            let mut p = page(
                rev,
                "Plugins",
                body.iter()
                    .take_while(|s| s != &footer)
                    .filter(|s| !s.starts_with("⌕") && s.chars().any(char::is_alphanumeric))
                    .map(|s| {
                        if s.contains("Loading plugins") {
                            "Loading plugins…".to_owned()
                        } else {
                            s.to_string()
                        }
                    }),
            )?;
            p.hint = footer.to_string();
            Some(p)
        }
        (ProviderId::Claude, "autocompact") if parts.contains(&"Auto-compact window") => {
            let current = first("Window: ")?
                .strip_prefix("Window: ")?
                .split_whitespace()
                .next()?;
            let options = first("auto  ")?.split_whitespace().map(str::to_owned);
            let mut p = page(rev, "Auto-compact window", options)?;
            p.focus = Some(p.rows.iter().position(|r| r.label == current)?);
            for row in &mut p.rows {
                row.choice = true;
            }
            p.hint = "←/→ · Enter".into();
            Some(p)
        }
        (ProviderId::Claude, "output-style" | "tui") => {
            let (title, current, labels) = if name == "output-style" {
                let current = first("Output style: ")?.strip_prefix("Output style: ")?;
                let start = parts.iter().position(|l| *l == "Available styles:")?;
                let labels = parts[start + 1..]
                    .iter()
                    .take_while(|l| !l.starts_with("Usage:"))
                    .filter_map(|l| {
                        l.strip_prefix("- ")?
                            .split([':', ' '])
                            .next()
                            .map(str::to_owned)
                    })
                    .collect::<Vec<_>>();
                ("Output style", current, labels)
            } else {
                let current = first("Current renderer: ")?
                    .strip_prefix("Current renderer: ")?
                    .split(['.', ' '])
                    .next()?;
                let options = parts
                    .iter()
                    .find_map(|s| s.split_once("Usage: /tui <")?.1.split_once('>'))?
                    .0;
                (
                    "Renderer",
                    current,
                    options.split('|').map(str::to_owned).collect(),
                )
            };
            if labels.iter().any(|v| !valid_name(v) || v.len() > 64) {
                return None;
            }
            let mut p = page(rev, title, labels)?;
            p.focus = Some(p.rows.iter().position(|r| r.label == current)?);
            for r in &mut p.rows {
                r.current = r.label == current;
                r.choice = true;
            }
            Some(p)
        }
        _ => None,
    }
}

// These two commands describe their allowed values as text. Navigation is
// local. The application can only submit an option it has just read back.
pub(super) fn select(
    launch: &Launch,
    name: &str,
    page: &mut PanelPage,
    key: PanelKey,
    client: &mut Client,
    stop: &AtomicBool,
) -> Result<bool> {
    let i = page.focus.context("no value")?;
    let n = page.rows.len();
    match key {
        PanelKey::Up | PanelKey::Left => page.focus = Some((i + n - 1) % n),
        PanelKey::Down | PanelKey::Right | PanelKey::Tab => page.focus = Some((i + 1) % n),
        PanelKey::Focus(j) if j < n => page.focus = Some(j),
        PanelKey::Choose => {
            if page.rows[i].current {
                return Ok(true);
            }
            let arg = &page.rows[i].label;
            ensure!(
                launch.provider == ProviderId::Claude
                    && matches!(name, "output-style" | "tui")
                    && valid_name(arg)
                    && page.rows.iter().filter(|v| v.label == *arg).count() == 1,
                "ambiguous action"
            );
            let command = format!("/{name} {arg}");
            let lines = client.frame(Duration::from_millis(80))?;
            ensure!(
                lines.iter().any(|l| l == "❯") && !stop.load(Ordering::Acquire),
                "no empty prompt"
            );
            client.process.write(command.as_bytes())?;
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(3) {
                ensure!(!stop.load(Ordering::Acquire), "cancelled");
                let typed = client.frame(Duration::from_millis(100))?;
                if typed
                    .iter()
                    .any(|s| s.strip_prefix('❯').is_some_and(|v| v.trim() == command))
                {
                    shortcuts::backup_claude(launch, name)?;
                    ensure!(!stop.load(Ordering::Acquire), "cancelled");
                    client.process.write(b"\r")?;
                    let until = Instant::now();
                    while until.elapsed() < Duration::from_secs(4) {
                        if stop.load(Ordering::Acquire) {
                            return Ok(true);
                        }
                        let lines = client.frame(Duration::from_millis(120))?;
                        if lines.iter().any(|l| {
                            l.contains(&format!("Output style set to {arg}"))
                                || name == "tui"
                                    && l.contains("renderer")
                                    && l.contains(arg.as_str())
                                    && !l.contains("Usage:")
                        }) {
                            return Ok(true);
                        }
                        if shortcuts::claude_confirmed(launch, name, arg) {
                            return Ok(true);
                        }
                    }
                    bail!("preference not confirmed");
                }
            }
            bail!("input did not match");
        }
        PanelKey::Back => return Ok(true),
        _ => {}
    }
    Ok(false)
}
