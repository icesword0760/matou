//! Discover UI-only command names from this installation in the card's
//! working directory. The API/SDK remains the authority for this conversation.
//! No resume id, bridge, control lease, draft, or terminal screen crosses the
//! boundary. The menu reader can only type '/' and move through suggestions.
mod folder;
mod output;
mod panel;
mod shortcuts;

use crate::{
    conversation::{ProviderId, launch::ConversationLaunchPlan},
    protocol::{CommandItem, CommandMenu},
};
use anyhow::{Context, Result, bail, ensure};
use matou_native_core::pty::{LaunchProfile, PtyProcess, ShellLaunch};
use matou_native_terminal::{Terminal, TerminalOptions};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsString,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const COLS: u16 = 132;
const ROWS: u16 = 40;
const LIMIT: usize = 768;

#[derive(Clone)]
struct Launch {
    english: bool,
    provider: ProviderId,
    executable: PathBuf,
    prefix_args: Vec<String>,
    cwd: PathBuf,
    env: BTreeMap<OsString, OsString>,
}

fn node_script_prefix(executable: &Path, args: &[OsString]) -> Vec<String> {
    let is_node = executable
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("node"));
    if !is_node {
        return Vec::new();
    }
    let Some(first) = args.first() else {
        return Vec::new();
    };
    let is_js = Path::new(first)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("js")
                || ext.eq_ignore_ascii_case("mjs")
                || ext.eq_ignore_ascii_case("cjs")
        });
    if is_js {
        vec![first.to_string_lossy().into_owned()]
    } else {
        Vec::new()
    }
}

#[derive(Default)]
pub(crate) struct Menus {
    launch: Option<Arc<Launch>>,
    reading: Option<Reading>,
    panel: Option<panel::Panel>,
    last: Option<(Instant, CommandMenu)>,
    pub(crate) sequence: u64,
}

struct Reading {
    rx: mpsc::Receiver<CommandMenu>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl Menus {
    pub(crate) fn for_card(plan: &ConversationLaunchPlan, cwd: &Path) -> Self {
        let mut env = plan.environment();
        let english =
            matou_native_core::pty::get_var(&env, "MATOU_LOCALE").is_some_and(|s| s == "en");
        // Preserve the exact CLI profile and project. Do not inherit
        // Matou's session hooks, ownership markers or IPC endpoints.
        env.retain(|key, _| {
            let key = key.to_string_lossy().to_ascii_uppercase();
            !key.starts_with("MATOU_")
                && !key.starts_with("DSH_MATOU_")
                && !matches!(
                    key.as_str(),
                    "CLAUDE_CODE_ENTRYPOINT"
                        | "CLAUDECODE"
                        | "CODEX_THREAD_ID"
                        | "CODEX_INTERNAL_ORIGINATOR_OVERRIDE"
                )
        });
        let prefix_args = node_script_prefix(plan.executable(), &plan.args());
        let launch = Launch {
            english,
            provider: plan.provider(),
            cwd: cwd.into(),
            executable: plan.executable().into(),
            prefix_args,
            env,
        };
        Self {
            launch: Some(Arc::new(launch)),
            ..Self::default()
        }
    }

    pub(crate) fn reset(&mut self) {
        self.reading = None;
        self.panel = None;
        self.last = None;
    }

    pub(crate) fn reported(&self, name: &str) -> bool {
        self.reading.is_none()
            && matches!(&self.last,Some((_,CommandMenu::Ready(rows)))
            if rows.iter().filter(|item| item.name==name).count()==1)
    }

    pub(crate) fn request(&mut self) -> CommandMenu {
        if self.reading.is_some() {
            return CommandMenu::Reading;
        }
        if let Some((when, result)) = &self.last
            && matches!(result, CommandMenu::Ready(_))
            && when.elapsed() < Duration::from_secs(2)
        {
            return result.clone();
        }
        let Some(launch) = self.launch.clone() else {
            return CommandMenu::Unavailable;
        };
        let (tx, rx) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        // Refreshes leave the last complete menu available until replaced.
        let first_read = !matches!(self.last, Some((_, CommandMenu::Ready(_))));
        self.sequence += 1;
        if thread::Builder::new()
            .name("command-menu".into())
            .spawn(move || {
                let commands = read_menu(&launch, &stop, |items| {
                    if first_read {
                        let _ = tx.send(CommandMenu::Partial(items.to_vec()));
                    }
                })
                .map(CommandMenu::Ready)
                .unwrap_or(CommandMenu::Unavailable);
                let _ = tx.send(commands);
            })
            .is_err()
        {
            return CommandMenu::Unavailable;
        }
        self.reading = Some(Reading { rx, cancelled });
        CommandMenu::Reading
    }

    pub(crate) fn poll(&mut self) -> Option<CommandMenu> {
        let menu = match self.reading.as_ref()?.rx.try_recv() {
            Ok(menu) => menu,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => CommandMenu::Unavailable,
        };
        self.last = Some((Instant::now(), menu.clone()));
        if !matches!(menu, CommandMenu::Partial(_)) {
            self.reading = None;
        }
        Some(menu)
    }
}

struct Client {
    process: PtyProcess,
    terminal: Terminal,
    bytes: mpsc::Receiver<Vec<u8>>,
    _scratch: tempfile::TempDir,
}

impl Client {
    fn start(launch: &Launch, rows: u16) -> Result<Self> {
        let scratch = tempfile::Builder::new()
            .prefix("matou-commands-")
            .tempdir()?;
        let mut env = launch.env.clone();
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("DISABLE_AUTOUPDATER".into(), "1".into());
        env.insert("NO_UPDATE_NOTIFIER".into(), "1".into());
        // A background preferences panel cannot open an external editor.
        #[cfg(unix)]
        for key in ["EDITOR", "VISUAL", "BROWSER"] {
            env.insert(key.into(), "/usr/bin/false".into());
        }
        let mut argv = launch.prefix_args.clone();
        let profile = match launch.provider {
            ProviderId::Claude => LaunchProfile::ClaudeCode,
            ProviderId::Codex => {
                argv.extend([
                    "--no-alt-screen".into(),
                    "-c".into(),
                    "check_for_update_on_startup=false".into(),
                ]);
                LaunchProfile::Codex
            }
            ProviderId::Antigravity => LaunchProfile::Antigravity,
            ProviderId::Dsh => {
                let mut dump_argv: Vec<OsString> =
                    launch.prefix_args.iter().map(OsString::from).collect();
                dump_argv.push(crate::dsh_launch::DUMP_CONFIG_ARGS[0].into());
                let plan = crate::dsh_launch::DshLaunchPlan {
                    executable: launch.executable.clone(),
                    cwd: launch.cwd.clone(),
                    argv: dump_argv,
                    environment: env.clone(),
                    mode: crate::dsh_launch::DshLaunchMode::Fresh,
                };
                let dump = crate::host::dump_dsh_config(&plan, scratch.path())?;
                let patch = crate::dsh_launch::terminal_compatibility(&dump);
                argv.push("dsh-tui".into());
                if !patch.trim().is_empty() {
                    let path = scratch.path().join("menu.yml");
                    std::fs::write(&path, patch)?;
                    argv.extend([
                        "--patch".into(),
                        path.to_str().context("command directory")?.into(),
                    ]);
                }
                LaunchProfile::Dsh
            }
        };
        let mut options = TerminalOptions::new(COLS, rows, 8, 16);
        options.history_lines = 0;
        let terminal = Terminal::new(options)?;
        let (process, mut reader) = PtyProcess::spawn(&ShellLaunch {
            profile,
            executable: launch.executable.clone(),
            argv,
            cwd: launch.cwd.clone(),
            data_root: scratch.path().to_path_buf(),
            inherited_env: BTreeMap::new(),
            env,
            cols: COLS,
            rows,
        })?;
        let (tx, bytes) = mpsc::sync_channel(24);
        thread::Builder::new()
            .name("command-output".into())
            .spawn(move || {
                let mut buf = [0u8; 16384];
                while let Ok(n) = reader.read(&mut buf) {
                    if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            process,
            terminal,
            bytes,
            _scratch: scratch,
        })
    }

    fn frame(&mut self, wait: Duration) -> Result<Vec<String>> {
        let deadline = Instant::now() + wait;
        let mut first = true;
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let timeout = if first {
                remaining
            } else {
                remaining.min(Duration::from_millis(14))
            };
            match self.bytes.recv_timeout(timeout) {
                Ok(chunk) => {
                    self.terminal.feed(&chunk);
                    let response = self.terminal.drain_responses();
                    if !response.is_empty() {
                        self.process.write(&response)?;
                    }
                    first = false;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(_) => bail!("agent menu ended"),
            }
        }
        let screen = self.terminal.screen()?;
        Ok(screen
            .cells
            .chunks(screen.cols)
            .filter_map(|row| {
                let mut text = String::new();
                for cell in row {
                    if cell.width == 0 {
                        continue;
                    }
                    if cell.has_content && !cell.invisible && !cell.text.is_empty() {
                        text.push_str(&cell.text);
                    } else {
                        text.push(' ');
                    }
                }
                let text = text.trim();
                (!text.is_empty()).then(|| text.to_owned())
            })
            .collect())
    }
}

fn prompt(provider: ProviderId, line: &str) -> bool {
    match provider {
        ProviderId::Claude => line.starts_with('❯'),
        ProviderId::Codex => line.starts_with('›'),
        ProviderId::Antigravity => line == ">" || line.starts_with("> "),
        ProviderId::Dsh => {
            line.starts_with("│ ⌘")
                || line.starts_with("│ ❯")
                || line.starts_with("│ >")
                || line.starts_with("❯ ")
        }
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.chars().next().is_some_and(|c| c.is_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ':' | '.' | '@'))
}

fn page(provider: ProviderId, lines: &[String]) -> Option<(String, Vec<CommandItem>)> {
    let mut items = Vec::new();
    let mut selected = None;

    // The prompt, banners and command list can all be boxed. Only
    // inspect the box containing the selected command, never its siblings.
    let lines = if provider == ProviderId::Dsh {
        let selected = lines
            .iter()
            .position(|s| s.starts_with("│ ❯ ") && s.ends_with('│'))?;
        let from = lines[..selected]
            .iter()
            .rposition(|s| !s.starts_with('│'))
            .map_or(0, |i| i + 1);
        // The empty input also uses ❯ and looks like a selected item. Only a
        // list has a labelled top border. Do not depend on the UI language.
        let header = lines.get(from.checked_sub(1)?)?;
        if !header.starts_with('╭') || !header.chars().any(char::is_alphanumeric) {
            return None;
        }
        let len = lines[from..]
            .iter()
            .take_while(|s| s.starts_with('│'))
            .count();
        &lines[from..from + len]
    } else {
        lines
    };
    for line in lines {
        let raw = if provider == ProviderId::Dsh {
            let Some(s) = line.strip_prefix('│').and_then(|s| s.strip_suffix('│')) else {
                continue;
            };
            s.trim()
        } else {
            line.trim()
        };
        let marker = match provider {
            ProviderId::Codex => '›',
            ProviderId::Claude | ProviderId::Dsh => '❯',
            ProviderId::Antigravity => '>',
        };
        let marked = raw.starts_with(marker);
        let raw = raw.trim_start_matches(marker).trim_start();
        let command = if provider == ProviderId::Dsh {
            raw
        } else if let Some(r) = raw.strip_prefix('/') {
            r
        } else {
            continue;
        };
        let Some((name, rest)) = command.split_once(char::is_whitespace) else {
            continue;
        };
        if !valid_name(name)
            || rest.trim().is_empty()
            || provider != ProviderId::Dsh && !rest.starts_with(' ') && !rest.starts_with('(')
        {
            continue;
        }
        if marked {
            if selected.is_some() {
                return None;
            }
            selected = Some(name.to_string());
        }
        let description = rest.split_whitespace().collect::<Vec<_>>().join(" ");
        if description.chars().any(char::is_control) {
            continue;
        }
        items.push(CommandItem {
            panel: panel::supported(provider, name),
            name: name.into(),
            description,
        });
    }
    Some((selected?, items))
}

fn optional_review(provider: ProviderId, lines: &[String]) -> bool {
    provider == ProviderId::Codex
        && lines.iter().any(|line| line == "Hooks need review")
        && lines.iter().any(|line| line.contains("esc skip"))
}

fn suggestions(
    client: &mut Client,
    launch: &Launch,
    stop: &AtomicBool,
    query: &str,
) -> Result<Vec<String>> {
    let started = Instant::now();
    let mut requested = false;
    let mut prompt_at = None;
    let mut skipped_review = false;
    let mut skipped_at = None;
    let mut retried = false;
    while started.elapsed() < Duration::from_secs(10) {
        ensure!(!stop.load(Ordering::Acquire), "menu cancelled");
        let lines = client.frame(Duration::from_millis(145))?;
        if launch.provider == ProviderId::Antigravity
            && lines.iter().any(|line| line == folder::QUESTION)
        {
            bail!("workspace confirmation required");
        }
        if launch.provider == ProviderId::Claude
            && lines.iter().any(|line| {
                line.contains("Yes, I trust this folder")
                    || line.contains("Itrustthisfolder")
            })
        {
            bail!("workspace confirmation required");
        }
        // Codex may present an optional hook review before its input.
        // Escape is the documented skip action. Never select a trust option
        // or confirm a project, migration, sign-in or install prompt.
        if optional_review(launch.provider, &lines) {
            // Some terminals post this sheet twice during cold startup.
            // Repeat Escape only after the same explicit skip hint returns.
            if skipped_at.is_some_and(|at: Instant| at.elapsed() > Duration::from_millis(900)) {
                skipped_review = false;
            }
            if !skipped_review {
                skipped_at = Some(Instant::now());
                client.process.write(b"\x1b")?;
                skipped_review = true;
                prompt_at = None;
                requested = false;
            }
            ensure!(
                started.elapsed() < Duration::from_secs(9),
                "review required"
            );
            continue;
        }
        if !requested {
            ensure!(started.elapsed() < Duration::from_secs(9), "no prompt");
            if lines.iter().any(|s| prompt(launch.provider, s)) {
                // Codex paints its input before optional startup dialogs.
                // A slash typed into the dialog can otherwise be discarded.
                let visible = prompt_at.get_or_insert_with(Instant::now);
                if launch.provider == ProviderId::Codex
                    && visible.elapsed()
                        < Duration::from_millis(if skipped_review { 100 } else { 300 })
                {
                    continue;
                }
                if skipped_review {
                    if query == "/" && page(launch.provider, &lines).is_some() {
                        requested = true;
                        continue;
                    }
                    if lines.iter().any(|line| line.starts_with("› /")) {
                        client.process.write(b"\x15")?;
                    }
                }
                client.process.write(query.as_bytes())?;
                requested = true;
            }
            continue;
        }
        if page(launch.provider, &lines).is_some() {
            return Ok(lines);
        }
        if launch.provider == ProviderId::Codex
            && !retried
            && prompt_at.is_some_and(|at| at.elapsed() > Duration::from_secs(3))
            && lines.iter().any(|s| s == "›" || s.starts_with("› Try "))
        {
            retried = true;
            client.process.write(query.as_bytes())?;
        }
    }
    bail!("no suggestions")
}

fn read_menu(
    launch: &Launch,
    stop: &AtomicBool,
    mut publish: impl FnMut(&[CommandItem]),
) -> Result<Vec<CommandItem>> {
    let mut client = Client::start(launch, ROWS)?;
    let mut first = Some(suggestions(&mut client, launch, stop, "/")?);
    let started = Instant::now();
    let mut missed = 0;
    let mut reviewed = false;
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    let mut last = None;
    let mut unchanged = 0;
    let mut step = 1;
    let mut published = None::<Instant>;
    let mut complete = false;
    while started.elapsed() < Duration::from_secs(20) && items.len() < LIMIT {
        ensure!(!stop.load(Ordering::Acquire), "menu cancelled");
        let lines = match first.take() {
            Some(first) => first,
            None => client.frame(Duration::from_millis(95))?,
        };
        // A late startup dialog can replace an already painted menu.
        // Never navigate the dialog or accept any of its choices.
        if optional_review(launch.provider, &lines) {
            ensure!(!reviewed, "review required");
            reviewed = true;
            first = Some(suggestions(&mut client, launch, stop, "/")?);
            last = None;
            unchanged = 0;
            missed = 0;
            continue;
        }
        let Some((selected, entries)) = page(launch.provider, &lines) else {
            if items.is_empty() {
                ensure!(
                    started.elapsed() < Duration::from_secs(10),
                    "no suggestions"
                );
            } else {
                // Long plugin names can be ellipsized by the provider. They
                // cannot be used as identities. Continue to the next full row.
                missed += 1;
                if missed > 12 {
                    break;
                }
                if missed % 2 == 0 {
                    client.process.write(b"\x1b[B")?;
                }
            }
            continue;
        };
        missed = 0;
        if last.as_ref() == Some(&selected) {
            unchanged += 1;
            if unchanged == 8 {
                // Some clients clamp at the last item instead of wrapping.
                complete = entries.last().is_some_and(|e| e.name == selected);
                break;
            }
            if unchanged == 5 {
                client.process.write(b"\x1b[B")?;
            }
            continue;
        }
        unchanged = 0;
        let count = items.len();
        let size = entries.len();
        for entry in entries {
            if seen.insert(entry.name.clone()) {
                items.push(entry);
            }
        }
        if count < items.len()
            && published.is_none_or(|t| t.elapsed() >= Duration::from_millis(350))
        {
            publish(&items);
            published = Some(Instant::now());
        }
        if count == items.len() && items.first().is_some_and(|e| e.name == selected)
            || count == items.len()
                && last.is_some()
                && size > 1
                && items.iter().position(|e| e.name == selected).unwrap_or(0)
                    < items
                        .iter()
                        .position(|e| Some(&e.name) == last.as_ref())
                        .unwrap_or(0)
        {
            complete = true;
            break;
        }
        last = Some(selected);
        if launch.provider == ProviderId::Codex {
            // Walk with overlap. A stable page carries multiple visible
            // commands even if the CLI coalesces several arrow presses.
            step = (size / 2).clamp(1, 2);
        } else if size > 2 {
            step = (size / 2).clamp(1, 6);
        }
        client.process.write(&b"\x1b[B".repeat(step))?;
    }
    ensure!(complete && !items.is_empty(), "incomplete menu");
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_accepts_the_native_selection_and_ignores_plain_text() {
        assert!(page(ProviderId::Codex, &["/fake  test".into()]).is_none());
        let (focus, visible) = page(
            ProviderId::Claude,
            &[
                "❯ /plug:review  Review this change".into(),
                "/team  Team list".into(),
                "❯\u{a0}/".into(),
                "/x;sh  anything".into(),
            ],
        )
        .unwrap();
        assert_eq!(focus, "plug:review");
        assert_eq!(visible.len(), 2);
        assert!(
            page(
                ProviderId::Dsh,
                &[
                    "╭────────────────────────╮".into(),
                    "│ ❯ Say something, or type / for commands… │".into(),
                    "╰────────────────────────╯".into(),
                ]
            )
            .is_none()
        );
        let (focus, visible) = page(
            ProviderId::Dsh,
            &[
                "│ Say hello to your agent │".into(),
                "╭─ commands · 2 items ───────╮".into(),
                "│ ❯ new     Start a new conversation │".into(),
                "│   clear   Clear the conversation   │".into(),
                "│ ⌘ /  │".into(),
            ],
        )
        .unwrap();
        assert_eq!(focus, "new");
        assert_eq!(visible.len(), 2);
    }
}
