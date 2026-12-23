//! Only an explicit folder decision can reach this path. Menu discovery
//! never answers a native setup question and no existing thread is resumed.
use super::*;
use crate::conversation::antigravity::handoff;
use matou_native_core::pty::get_var;

pub(super) const QUESTION: &str = "Do you trust the contents of this project?";

fn native_prompt(lines: &[String], cwd: &Path, home: &Path) -> bool {
    // The CLI may shorten the current user's home. Do not match an
    // ellipsis, a parent path, a similar name, or a different selected row.
    let Some(path) = cwd.to_str() else {
        return false;
    };
    let abbreviated = cwd
        .strip_prefix(home)
        .ok()
        .map(|suffix| Path::new("~").join(suffix));
    let Some(question) = lines.iter().position(|s| s == QUESTION) else {
        return false;
    };
    if lines.first().map(String::as_str) != Some("Accessing workspace:") || question < 2 {
        return false;
    }
    let shown = lines[1..question].concat();
    let expected = [
        "Antigravity CLI requires permission to read, edit, and execute files here.",
        "> Yes, I trust this folder",
        "No, exit",
    ];
    (shown == path || abbreviated.as_ref().and_then(|p| p.to_str()) == Some(shown.as_str()))
        && lines
            .get(question + 1..question + 4)
            .is_some_and(|choices| choices == expected)
        && lines
            .get(question + 4)
            .is_some_and(|s| s.contains("Navigate") && s.ends_with("enter Confirm"))
        && lines.iter().filter(|s| s.starts_with('>')).count() == 1
}

impl Menus {
    pub(crate) fn confirm_ag_folder(
        &mut self,
        cwd: &Path,
        client: &handoff::Client,
    ) -> Result<mpsc::Receiver<bool>> {
        let launch = self
            .launch
            .clone()
            .filter(|l| l.provider == ProviderId::Antigravity && l.cwd == cwd)
            .context("folder changed")?;
        let client = client.clone();
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("confirm-agent-folder".into())
            .spawn(move || {
                let _ = tx.send(confirm(&launch, &client).is_ok());
            })?;
        self.reset();
        Ok(rx)
    }
}

fn confirm(launch: &Launch, expected: &handoff::Client) -> Result<()> {
    let home = Path::new(get_var(&launch.env, "HOME").context("missing home")?);
    let cwd = &launch.cwd;
    ensure!(
        home.is_absolute()
            && cwd.canonicalize()? == *cwd
            && handoff::Client::capture(&launch.executable).as_ref() == Some(expected),
        "project or client changed"
    );
    let settings = home.join(".gemini/antigravity-cli/settings.json");
    let confirmed = |bytes: &[u8]| -> Result<bool> {
        Ok(handoff::folder_confirmed(
            &serde_json::from_slice(bytes)?,
            cwd,
        ))
    };
    let original = shortcuts::read(&settings)?;
    if confirmed(&original)? {
        return Ok(());
    }
    let mut client = Client::start(launch, ROWS)?;
    let start = Instant::now();
    loop {
        ensure!(start.elapsed() < Duration::from_secs(8), "no folder prompt");
        let frame = client.frame(Duration::from_millis(130))?;
        if !native_prompt(&frame, cwd, home) {
            continue;
        }
        shortcuts::backup(&settings, &original)?;
        ensure!(
            native_prompt(&client.frame(Duration::from_millis(70))?, cwd, home)
                && cwd.canonicalize()? == *cwd
                && shortcuts::read(&settings)? == original,
            "folder confirmation changed"
        );
        // One confirmation on the native folder screen. Never answer
        // follow-up prompts, open a conversation or retry the mode change.
        client.process.write(b"\r")?;
        let saved = Instant::now();
        while saved.elapsed() < Duration::from_secs(4) {
            if shortcuts::read(&settings)
                .ok()
                .is_some_and(|bytes| matches!(confirmed(&bytes), Ok(true)))
            {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        bail!("folder approval unconfirmed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_question_must_match_the_folder_and_the_selected_native_action() {
        let mut lines = [
            "Accessing workspace:",
            "~/project",
            QUESTION,
            "Antigravity CLI requires permission to read, edit, and execute files here.",
            "> Yes, I trust this folder",
            "No, exit",
            "↑/↓ Navigate · enter Confirm",
        ]
        .map(String::from);
        let home = Path::new("/home/sample");
        let cwd = home.join("project");
        assert!(native_prompt(&lines, &cwd, home));
        assert!(!native_prompt(&lines, &home.join("project2"), home));
        lines[1] = cwd.to_str().unwrap().to_owned();
        assert!(native_prompt(&lines, &cwd, home));
        lines[4] = "> Continue with Google".into();
        assert!(!native_prompt(&lines, &cwd, home));
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "uses the installed Antigravity CLI with an offline temporary home"]
    fn offline_ag_folder_confirmed_by_client() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let root = scratch.path().canonicalize()?;
        let cwd = root.join("体验目录");
        let home = root.join("home");
        let config = home.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(config.join("cache"))?;
        std::fs::create_dir_all(&cwd)?;
        std::fs::write(
            config.join("cache/onboarding.json"),
            r#"{"onboardingComplete":true}"#,
        )?;
        let original = r#"{"modelProvider":"gemini"}"#;
        std::fs::write(config.join("settings.json"), original)?;
        let executable = PathBuf::from(std::env::var_os("MATOU_TEST_AGY").context("test binary")?);
        let client = handoff::Client::capture(&executable).context("installed Antigravity")?;
        let launch = Launch {
            provider: ProviderId::Antigravity,
            cwd,
            executable,
            prefix_args: Vec::new(),
            english: true,
            env: BTreeMap::from([
                ("PATH".into(), std::env::var_os("PATH").unwrap_or_default()),
                ("HOME".into(), home.into_os_string()),
                ("LANG".into(), "en_US.UTF-8".into()),
                ("GEMINI_API_KEY".into(), "offline-test".into()),
                (
                    "GOOGLE_GEMINI_BASE_URL".into(),
                    "http://127.0.0.1:1/".into(),
                ),
            ]),
        };
        confirm(&launch, &client)?;
        let backup = std::fs::read_dir(config)?
            .flatten()
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".matou-settings-")
            })
            .context("recoverable before-image")?;
        assert_eq!(std::fs::read_to_string(backup.path())?, original);
        Ok(())
    }
}
