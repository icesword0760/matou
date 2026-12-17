//! Edit only the shortcut selected by the user. The agent supplies the
//! action list. Never render a free-form settings file or launch an editor.
use super::*;
use crate::protocol::{PanelKey, PanelPage, PanelRow, PanelState, ShortcutKey};
use matou_native_core::pty::get_var;
use serde_json::Value;
use std::fs;
use std::io::Write;

fn chord(input: PanelKey) -> Option<String> {
    use ShortcutKey::*;
    let PanelKey::Shortcut {
        key,
        control,
        alt,
        shift,
    } = input
    else {
        return None;
    };
    let mut label = String::new();
    if control {
        label.push_str("ctrl+");
    }
    if alt {
        label.push_str("alt+");
    }
    if shift {
        label.push_str("shift+");
    }
    label.push_str(&match key {
        Character(c) if c.is_ascii_alphanumeric() || "-=,./[]".contains(c) => {
            c.to_ascii_lowercase().to_string()
        }
        Function(n @ 1..=12) => format!("f{n}"),
        Space => "space".into(),
        Tab => "tab".into(),
        Up => "up".into(),
        Down => "down".into(),
        Right => "right".into(),
        Left => "left".into(),
        Home => "home".into(),
        End => "end".into(),
        Delete => "delete".into(),
        _ => return None,
    });
    Some(label)
}

// Only called on the verified Codex shortcut recorder. Refuse control
// characters that would submit, interrupt, suspend or end input instead.
pub(super) fn codex_bytes(input: PanelKey) -> Option<Vec<u8>> {
    use ShortcutKey::*;
    let PanelKey::Shortcut {
        key,
        control,
        alt,
        shift,
    } = input
    else {
        return None;
    };
    chord(input)?;
    let mut bytes = Vec::new();
    if alt {
        bytes.push(27);
    }
    match key {
        Character(c) if control && !shift && c.is_ascii_alphabetic() => {
            let code = c.to_ascii_uppercase() as u8 - 64;
            if matches!(code, 3 | 4 | 8 | 9 | 10 | 13 | 26) {
                return None;
            }
            bytes.push(code);
        }
        _ if control => return None,
        Character(c) if !shift || c.is_ascii_alphabetic() => {
            bytes.push(if shift { c.to_ascii_uppercase() } else { c } as u8)
        }
        Tab if shift => bytes.extend_from_slice(b"\x1b[Z"),
        _ if shift => return None,
        Function(n @ 1..=12) => {
            let keys = [
                "\x1bOP", "\x1bOQ", "\x1bOR", "\x1bOS", "\x1b[15~", "\x1b[17~", "\x1b[18~",
                "\x1b[19~", "\x1b[20~", "\x1b[21~", "\x1b[23~", "\x1b[24~",
            ];
            bytes.extend_from_slice(keys[usize::from(n - 1)].as_bytes());
        }
        Up => bytes.extend_from_slice(b"\x1b[A"),
        Down => bytes.extend_from_slice(b"\x1b[B"),
        Right => bytes.extend_from_slice(b"\x1b[C"),
        Left => bytes.extend_from_slice(b"\x1b[D"),
        Home => bytes.extend_from_slice(b"\x1b[H"),
        End => bytes.extend_from_slice(b"\x1b[F"),
        Delete => bytes.extend_from_slice(b"\x1b[3~"),
        Space => bytes.push(b' '),
        Tab => bytes.push(b'\t'),
        _ => return None,
    }
    Some(bytes)
}

fn config_path(launch: &Launch) -> Option<PathBuf> {
    let dir = |key: &str| {
        get_var(&launch.env, key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let home = dir("HOME")
        .or_else(|| dir("USERPROFILE"))
        .or_else(std::env::home_dir)?;
    Some(match launch.provider {
        ProviderId::Claude => dir("CLAUDE_CONFIG_DIR")
            .unwrap_or_else(|| home.join(".claude"))
            .join("keybindings.json"),
        ProviderId::Antigravity => home.join(".gemini/antigravity-cli/keybindings.json"),
        ProviderId::Codex => dir("CODEX_HOME")
            .unwrap_or_else(|| home.join(".codex"))
            .join("config.toml"),
        _ => return None,
    })
}

pub(super) fn read(path: &Path) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && meta.len() <= 512 * 1024,
        "unsupported settings file"
    );
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(512 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == meta.len(), "settings changed");
    Ok(bytes)
}

pub(super) fn backup(path: &Path, bytes: &[u8]) -> Result<()> {
    let prefix = if path.file_name().is_some_and(|s| s == "settings.json") {
        ".matou-settings-"
    } else {
        ".matou-shortcuts-"
    };
    let mut file = tempfile::Builder::new()
        .prefix(prefix)
        .suffix(".bak")
        .tempfile_in(path.parent().context("no parent")?)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.keep()?;
    Ok(())
}

pub(super) fn before_recording(launch: &Launch) -> Result<()> {
    let path = config_path(launch).context("no profile")?;
    if path.try_exists()? {
        backup(&path, &read(&path)?)?;
    }
    Ok(())
}

struct Binding {
    action: String,
    shortcut: String,
    index: usize,
    context: Option<String>,
}

fn valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.is_ascii()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-_,.<>/:;[]\\'{}`=?!@#$%^&*()|~ ".contains(c))
}

fn bindings(provider: ProviderId, value: &Value) -> Option<Vec<Binding>> {
    let mut list = Vec::new();
    match provider {
        ProviderId::Claude => {
            for (index, group) in value["bindings"].as_array()?.iter().enumerate() {
                let context = group["context"].as_str().filter(|s| valid(s))?;
                for (shortcut, a) in group["bindings"].as_object()? {
                    if a.is_null() {
                        continue;
                    }
                    let action = a.as_str().filter(|s| valid(s))?;
                    if !valid(shortcut) {
                        continue;
                    }
                    list.push(Binding {
                        action: action.into(),
                        shortcut: shortcut.clone(),
                        index,
                        context: Some(context.into()),
                    });
                }
            }
        }
        ProviderId::Antigravity => {
            for (action, keys) in value.as_object()? {
                if action.starts_with('$') || !valid(action) {
                    continue;
                }
                for (index, key) in keys.as_array()?.iter().enumerate() {
                    let Some(shortcut) = key.as_str().filter(|s| valid(s)) else {
                        continue;
                    };
                    list.push(Binding {
                        action: action.clone(),
                        shortcut: shortcut.into(),
                        index,
                        context: None,
                    });
                }
            }
        }
        _ => return None,
    }
    (!list.is_empty() && list.len() <= 1024).then_some(list)
}

fn assign(list: &[Binding], selected: usize, value: &mut Value, next: &str) -> bool {
    let Some(item) = list.get(selected) else {
        return false;
    };
    if list.iter().enumerate().any(|(i, b)| {
        i != selected && b.context == item.context && b.shortcut.eq_ignore_ascii_case(next)
    }) {
        return false;
    }
    if item.context.is_some() {
        let keys = &mut value["bindings"][item.index]["bindings"];
        keys[&item.shortcut] = Value::Null; // Disable the prior inherited shortcut.
        keys[next] = Value::String(item.action.clone());
    } else {
        value[&item.action][item.index] = Value::String(next.into());
    }
    true
}

fn store(path: &Path, original: &[u8], value: &Value) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("no parent")?)?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    ensure!(read(path)? == original, "settings changed");
    backup(path, original)?;
    ensure!(read(path)? == original, "settings changed");
    file.persist(path)?;
    Ok(())
}

fn row(label: impl Into<String>, choice: bool) -> PanelRow {
    PanelRow {
        label: label.into(),
        choice,
        current: false,
    }
}

fn input(
    rx: &mpsc::Receiver<(u64, PanelKey)>,
    stop: &AtomicBool,
    revision: u64,
) -> Option<PanelKey> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(120) && !stop.load(Ordering::Acquire) {
        match rx.recv_timeout(Duration::from_millis(80)) {
            Ok((seq, key)) if seq == revision => return Some(key),
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => break,
        }
    }
    None
}

pub(super) fn edit(
    launch: &Launch,
    stop: &AtomicBool,
    rx: mpsc::Receiver<(u64, PanelKey)>,
    tx: &mpsc::Sender<PanelState>,
) -> Result<PanelState> {
    let path = config_path(launch).context("shortcut profile")?;
    let tr = |zh: &'static str, en: &'static str| if launch.english { en } else { zh };
    let title = tr("快捷键", "Shortcuts");
    let mut revision = 1;
    if !path.try_exists()? {
        #[cfg(not(unix))]
        return Ok(PanelState::Unavailable);
        #[cfg(unix)]
        {
            // Some CLIs create their version's default key map on first use.
            // Opening the panel alone must not create a global file.
            tx.send(PanelState::Ready(PanelPage{revision,title:title.into(),capture:false,
            rows:vec![row(tr("用当前 Agent 生成默认快捷键","Create the agent’s default key map"),true),
                row(tr("会在该 Agent 的用户目录新建 keybindings.json，现有会话保持不变。","Creates keybindings.json in the agent’s user profile. Open sessions stay unchanged."),false)],
            focus:Some(0),hint:tr("确认后创建","Confirm to create").into()}))?;
            if input(&rx, stop, revision) != Some(PanelKey::Choose) {
                return Ok(PanelState::Closed);
            }
            if path.try_exists()? {
                return Ok(PanelState::Changed);
            }
            let mut client = panel::open_command(launch, "keybindings", stop)?;
            let start = Instant::now();
            while !stop.load(Ordering::Acquire)
                && !path.try_exists()?
                && start.elapsed() < Duration::from_secs(4)
            {
                client.frame(Duration::from_millis(90))?;
            }
            client.frame(Duration::from_millis(90))?;
            revision += 1;
        }
    }
    let mut bytes = read(&path)?;
    let mut settings: Value = serde_json::from_slice(&bytes)?;
    let mut list = bindings(launch.provider, &settings).context("unsupported shortcut format")?;
    let mut selected = 0;
    let mut capture = false;
    let mut pending = None::<String>;
    let mut hint = "";
    loop {
        let item = &list[selected];
        let mut page = PanelPage {
            title: title.into(),
            revision,
            rows: Vec::new(),
            focus: Some(selected),
            capture,
            hint: hint.into(),
        };
        if let Some(next) = &pending {
            page.rows.push(row(
                format!("{}   {} → {next}", item.action, item.shortcut),
                true,
            ));
            page.rows.push(row(
                tr(
                    "将备份原文件并更新该 Agent 的全局快捷键。",
                    "Backs up and updates this agent’s global shortcuts.",
                ),
                false,
            ));
            page.hint = tr("确认保存", "Confirm to save").into();
            page.focus = Some(0);
        } else if capture {
            page.title = item.action.clone();
            page.rows.push(row(
                format!("{}  ·  {}", tr("当前按键", "Current"), item.shortcut),
                false,
            ));
            page.focus = None;
        } else {
            page.rows = list
                .iter()
                .map(|binding| {
                    let context = binding
                        .context
                        .as_ref()
                        .map_or(String::new(), |c| format!("{c} · "));
                    row(
                        format!("{context}{}   {}", binding.action, binding.shortcut),
                        true,
                    )
                })
                .collect();
        }
        tx.send(PanelState::Ready(page))?;
        let Some(key) = input(&rx, stop, revision) else {
            return Ok(PanelState::Expired);
        };
        revision += 1;
        hint = "";
        if key == PanelKey::Back {
            if !capture && pending.is_none() {
                return Ok(PanelState::Closed);
            }
            capture = false;
            pending = None;
        } else if capture {
            if let Some(key) = chord(key) {
                capture = false;
                if key != item.shortcut {
                    pending = Some(key);
                }
            } else {
                hint = tr("这个按键不可用，请重新输入", "Unsupported key. Try again.");
            }
        } else if pending.is_some() {
            if key != PanelKey::Choose {
                continue;
            }
            let next = pending.take().unwrap();
            let action = item.action.clone();
            let context = item.context.clone();
            if !assign(&list, selected, &mut settings, &next) {
                hint = tr("快捷键已被占用", "Shortcut in use");
                continue;
            }
            if stop.load(Ordering::Acquire) {
                return Ok(PanelState::Closed);
            }
            if read(&path)? != bytes {
                return Ok(PanelState::Changed);
            }
            store(&path, &bytes, &settings)?;
            bytes = read(&path)?;
            ensure!(
                serde_json::from_slice::<Value>(&bytes)? == settings,
                "shortcut did not persist"
            );
            list = bindings(launch.provider, &settings).context("shortcut verification")?;
            selected = list
                .iter()
                .position(|b| b.action == action && b.shortcut == next && b.context == context)
                .context("shortcut not found")?;
            hint = tr("已保存，按 Agent 规则生效", "Saved in the agent profile");
        } else {
            match key {
                PanelKey::Focus(i) if i < list.len() => selected = i,
                PanelKey::Up => selected = (selected + list.len() - 1) % list.len(),
                PanelKey::Down | PanelKey::Tab => selected = (selected + 1) % list.len(),
                PanelKey::Choose => capture = true,
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn remap_only_the_selected_context_and_reject_a_duplicate() {
        let mut claude = json!({"bindings":[{"context":"Global","bindings":{"ctrl+t":"todos","ctrl+o":"show"}},
            {"context":"Composer","bindings":{"ctrl+t":"edit"}}]});
        let found = bindings(ProviderId::Claude, &claude).unwrap();
        let index = found.iter().position(|b| b.action == "todos").unwrap();
        let old = claude.clone();
        assert!(!assign(&found, index, &mut claude, "ctrl+o"));
        assert_eq!(old, claude);
        assert!(assign(&found, index, &mut claude, "ctrl+j"));
        assert_eq!(claude["bindings"][0]["bindings"]["ctrl+j"], "todos");
        assert!(claude["bindings"][0]["bindings"]["ctrl+t"].is_null());
        assert_eq!(old["bindings"][1], claude["bindings"][1]);
        let mut ag = json!({"cli.clear":["ctrl+l","f8"],"edit.undo":["ctrl+z"]});
        let list = bindings(ProviderId::Antigravity, &ag).unwrap();
        let index = list.iter().position(|b| b.shortcut == "f8").unwrap();
        assert!(assign(&list, index, &mut ag, "f9"));
        assert_eq!(ag["cli.clear"], json!(["ctrl+l", "f9"]));
    }

    #[test]
    fn never_overwrite_a_concurrent_user_edit_and_keep_a_recoverable_copy() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("keybindings.json");
        let newer = br#"{"a":["f3"]}"#;
        fs::write(&path, newer).unwrap();
        let next = json!({"a":["f2"]});
        assert!(store(&path, br#"{"a":["f1"]}"#, &next).is_err());
        assert_eq!(read(&path).unwrap(), newer);
        store(&path, newer, &next).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&read(&path).unwrap()).unwrap(),
            next
        );
        assert!(
            fs::read_dir(temp.path())
                .unwrap()
                .flatten()
                .any(|entry| entry.path().extension().is_some_and(|e| e == "bak")
                    && read(&entry.path()).unwrap() == newer)
        );
    }

    #[test]
    fn shortcut_recorder_does_not_encode_submit_or_abort() {
        let ctrl = |c| PanelKey::Shortcut {
            key: ShortcutKey::Character(c),
            control: true,
            alt: false,
            shift: false,
        };
        for c in ['\n', '\r', '\x1b', 'c', 'd', 'm', 'j', 'z'] {
            assert_eq!(codex_bytes(ctrl(c)), None);
        }
        assert_eq!(codex_bytes(ctrl('l')), Some(vec![12]));
        assert!(codex_bytes(PanelKey::Choose).is_none());
    }
}

fn claude_path(launch: &Launch, name: &str) -> Option<PathBuf> {
    if launch.provider != ProviderId::Claude {
        return None;
    }
    match name {
        "tui" => Some(config_path(launch)?.with_file_name("settings.json")),
        "output-style" => Some(launch.cwd.join(".claude/settings.local.json")),
        _ => None,
    }
}

pub(super) fn backup_claude(launch: &Launch, name: &str) -> Result<()> {
    let path = claude_path(launch, name).context("no profile")?;
    if path.try_exists()? {
        backup(&path, &read(&path)?)?;
    }
    Ok(())
}

pub(super) fn claude_confirmed(launch: &Launch, name: &str, option: &str) -> bool {
    let Some(path) = claude_path(launch, name) else {
        return false;
    };
    let Some(config) = read(&path)
        .ok()
        .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
    else {
        return false;
    };
    match name {
        "tui" => {
            config["tui"]
                == if option == "classic" {
                    "default"
                } else {
                    option
                }
        }
        "output-style" => config["outputStyle"] == option,
        _ => false,
    }
}
