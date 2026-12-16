use super::*;
use matou_native_core::journal::{Frame, for_each_frame};
use matou_native_core::sessions::{claude_binding, promote_shell_to_claude};
use matou_native_runtime::{
    conversation::{ConversationEvent, switching::BackfillStatus},
    owner::ConversationMode::{self, Conversation, Terminal},
    protocol::{ConversationAction, ConversationUpdate},
};
use serde_json::json;

#[test]
fn plain_agent_command_opens_the_existing_shell_card_without_starting_a_cli() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stub = root.path().join("codex");
    let log = root.path().join("requests.counts");
    fs::write(
        &stub,
        r#"#!/bin/sh
case "$*" in
  --version) echo 'codex-cli 0.169.1' ;;
  *app-server) unset CODEX_HOME; exec node "$FIXTURE" app-server ;;
  *) echo cli >> "$MATOU_CODEX_LOG"; exit 1 ;;
esac
"#,
    )?;
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o700))?;
    let mut child = RuntimeChild::spawn_configured_with(
        root.path(),
        &format!("PROMPT='{PROMPT} '\ncodex() {{ echo SHELL_ARG_$1; }}\n"),
        Path::new("/bin/zsh"),
        None,
        |cmd| {
            cmd.env("MATOU_CODEX_COMMAND", &stub)
                .env("MATOU_CODEX_SCENARIO", "normal")
                .env("MATOU_CODEX_LOG", &log)
                .env(
                    "FIXTURE",
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("tests/fixtures/codex/fake-codex.cjs"),
                );
        },
    )?;
    child.hello()?;
    let card = child.session.clone();
    let db = Connection::open(child.data.join("matou.sqlite"))?;
    assert_eq!(ConversationMode::agent_launch_mode(&child.data), Terminal);
    Conversation.save_agent_launch_mode(&child.data)?;
    child.input("codex --version")?;
    child.frame(|rows, _, _| rows.iter().any(|row| row == "SHELL_ARG_--version"))?;
    child.input("/bin/sh -c 'echo READING_STDIN; read line; echo RECEIVED_$line'")?;
    child.frame(|rows, _, _| rows.iter().any(|row| row == "READING_STDIN"))?;
    child.input("codex")?;
    child.frame(|rows, _, _| rows.iter().any(|row| row == "RECEIVED_codex"))?;
    child.input_bytes(b"cod")?;
    child.input_bytes(b"ex\r")?;
    let deadline = Instant::now() + TIMEOUT;
    let mut inspected = false;
    let mut in_chat = false;
    loop {
        match child.event(deadline, true)? {
            Event::Graph(graph) if !inspected && graph["nodes"][0]["currentMode"] == "codex" => {
                assert_eq!(graph["nodes"].as_array().unwrap().len(), 1);
                assert_eq!(graph["nodes"][0]["sessionId"], card);
                assert_eq!(graph["nodes"][0]["terminalActive"], false);
                inspected = true;
                child.send(Command::Conversation {
                    card_id: card.clone(),
                    action: ConversationAction::Inspect,
                })?;
            }
            Event::Conversation { card_id, update } if card_id == card => match update {
                ConversationUpdate::Mode(Conversation) => in_chat = true,
                ConversationUpdate::Envelope(e) if e.event == ConversationEvent::Ready => break,
                ConversationUpdate::Error { message, .. } => bail!("agent failed: {message}"),
                _ => {}
            },
            Event::Diagnostic(error) => bail!("unexpected diagnostic: {error}"),
            _ => {}
        }
    }
    assert!(inspected && in_chat);
    assert_eq!(
        fs::read_to_string(&log)?
            .lines()
            .take(3)
            .collect::<Vec<_>>(),
        ["initialize", "initialized", "thread/start"]
    );
    let ptys: i64 = db.query_row(
        "SELECT count(*) FROM session_runs WHERE session_id=? AND pid IS NOT NULL",
        [&card],
        |row| row.get(0),
    )?;
    assert_eq!(ptys, 1, "only the original shell may have owned a PTY");
    close(child)
}

#[test]
fn new_claude_card_returns_to_terminal_without_a_resume_id() -> Result<()> {
    claude_handoff(false)
}

#[test]
fn claude_resume_uses_the_saved_identity_and_only_backfills_new_history() -> Result<()> {
    claude_handoff(true)
}

fn claude_handoff(with_history: bool) -> Result<()> {
    let root = tempfile::tempdir()?;
    let stub = root.path().join("offline-claude");
    fs::write(
        &stub,
        r#"#!/bin/sh
set -eu
print=false
resume=
settings=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --print) print=true ;;
    --resume) resume="$2"; shift ;;
    --settings) settings="$2"; shift ;;
  esac
  shift
done
if "$print"; then
  while IFS= read -r request; do
    request_id=$(printf '%s' "$request" | /usr/bin/sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
    [ -n "$request_id" ]
    printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"commands":[]}}}\n' "$request_id"
  done
  exit 0
fi
printf '%s\n%s\n' "$resume" "$settings" > "$0.terminal"
printf 'offline terminal ready\n'
while IFS= read -r line; do :; done
"#,
    )?;
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o700))?;
    let spawn = || {
        RuntimeChild::spawn_configured_with(
            root.path(),
            &format!("PROMPT='{PROMPT} '\n"),
            Path::new("/bin/zsh"),
            Some(&stub),
            |command| {
                command.env_remove("MATOU_CONVERSATION_FIXTURES");
            },
        )
    };

    let mut bootstrap = spawn()?;
    bootstrap.ready()?;
    let card = bootstrap.session.clone();
    let workspace = bootstrap.workspace.clone();
    let data = bootstrap.data.clone();
    bootstrap.send(Command::Shutdown)?;
    bootstrap.closed()?;
    assert!(bootstrap.wait()?.0.success());
    let db_path = data.join("matou.sqlite");
    promote_shell_to_claude(
        &mut Connection::open(&db_path)?,
        &matou_native_core::storage::CommandMetadata {
            command_id: "switch-fixture-promote".into(),
            command_type: "session.promote".into(),
            request_hash: "switch-fixture-promote".into(),
            causation_id: None,
            correlation_id: None,
        },
        &card,
        10,
    )?;
    let mode_directory = data.join("conversation-modes");
    fs::create_dir_all(&mode_directory)?;
    let encoded: String = card
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    fs::write(
        mode_directory.join(format!("{encoded}.json")),
        r#"{"conversation_mode":"conversation"}"#,
    )?;

    let mut child = spawn()?;
    child.connect()?;
    let db = Connection::open(&db_path)?;
    assert!(claude_binding(&db, &card)?.is_none());
    let launched = stub.with_extension("terminal");
    let begin = |child: &mut RuntimeChild, mode| {
        child.send(Command::Conversation {
            card_id: card.clone(),
            action: ConversationAction::SetMode { mode },
        })
    };
    if !with_history {
        begin(&mut child, Terminal)?;
        assert_eq!(finish(&mut child, Terminal)?, BackfillStatus::NotNeeded);
        let (resume, _) = terminal_launch(&launched)?;
        assert!(resume.is_empty());
        println!("No provider binding: fresh terminal, NotNeeded");

        // Ready can reserve an ID even though the user has never sent a message.
        begin(&mut child, Conversation)?;
        finish(&mut child, Conversation)?;
        assert!(claude_binding(&db, &card)?.is_some());
        begin(&mut child, Terminal)?;
        assert_eq!(finish(&mut child, Terminal)?, BackfillStatus::NotNeeded);
        let (resume, _) = terminal_launch(&launched)?;
        assert!(resume.is_empty());
        println!("Reserved ID with no transcript: fresh terminal, NotNeeded");
        return close(child);
    }

    child.send(Command::Conversation {
        card_id: card.clone(),
        action: ConversationAction::Inspect,
    })?;
    let deadline = Instant::now() + TIMEOUT;
    let identity = loop {
        match child.event(deadline, true)? {
            Event::Conversation {
                card_id,
                update: ConversationUpdate::Envelope(envelope),
            } if card_id == card && envelope.event == ConversationEvent::Ready => {
                break envelope.meta.session_id;
            }
            Event::Conversation {
                card_id,
                update: ConversationUpdate::Error { message, .. },
            } if card_id == card => bail!("conversation error: {message}"),
            Event::Diagnostic(message) => bail!("unexpected terminal diagnostic: {message}"),
            _ => {}
        }
    };
    let transcript = seed_catalog(root.path(), &workspace, &identity)?;
    fs::write(
        &transcript,
        format!(
            "{}\n",
            json!({
                "type": "user", "cwd": workspace, "message": { "content": "history written in conversation" }
            })
        ),
    )?;
    for expected in [BackfillStatus::Applied, BackfillStatus::NotNeeded] {
        begin(&mut child, Terminal)?;
        let (resume, settings) = terminal_launch(&launched)?;
        assert_eq!(resume, identity);
        post_claude_identity(&settings, &identity, "default", "fixture-model")?;
        let actual = finish(&mut child, Terminal)?;
        println!("Production resume with same ID: {actual:?}");
        assert_eq!(actual, expected);
        child.frame(|_, screen, _| screen_has_line(screen, "offline terminal ready"))?;
        begin(&mut child, Conversation)?;
        finish(&mut child, Conversation)?;
        assert_eq!(
            claude_binding(&db, &card)?.unwrap().provider_session_id,
            identity
        );
    }

    close(child)?;
    let text = b"history written in conversation";
    let mut copies = 0;
    for_each_frame(&data, &card, 1, None, |record| {
        if let Frame::Output { data, .. } = record.frame {
            copies += data
                .windows(text.len())
                .filter(|window| *window == text)
                .count();
        }
        Ok(())
    })?;
    assert_eq!(copies, 1, "the appended history is written once");
    Ok(())
}

fn close(mut child: RuntimeChild) -> Result<()> {
    child.send(Command::Shutdown)?;
    child.closed()?;
    let (status, stderr) = child.wait()?;
    ensure!(status.success(), "runtime shutdown: {stderr}");
    Ok(())
}

fn terminal_launch(path: &Path) -> Result<(String, PathBuf)> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Ok(text) = fs::read_to_string(path)
            && let Some((identity, settings)) = text.trim_end_matches('\n').split_once('\n')
        {
            fs::remove_file(path)?;
            return Ok((identity.into(), settings.into()));
        }
        ensure!(Instant::now() < deadline, "Claude terminal did not launch");
        thread::sleep(Duration::from_millis(15));
    }
}

fn finish(child: &mut RuntimeChild, mode: ConversationMode) -> Result<BackfillStatus> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.event(deadline, true)? {
            Event::Conversation { card_id, update } if card_id == child.session => match update {
                ConversationUpdate::SwitchFinished(outcome) => {
                    assert_eq!(outcome.mode, mode);
                    return Ok(outcome.backfill);
                }
                ConversationUpdate::SwitchConfirmation { nonce, .. } => {
                    child.send(Command::Conversation {
                        card_id,
                        action: ConversationAction::ConfirmSwitch { nonce },
                    })?;
                }
                ConversationUpdate::SwitchFailed(error) => bail!("handoff failed: {error:?}"),
                ConversationUpdate::Error { message, .. } => bail!("conversation error: {message}"),
                ConversationUpdate::Envelope(envelope)
                    if envelope.event == ConversationEvent::Ready =>
                {
                    assert_eq!(mode, Conversation);
                }
                _ => {}
            },
            Event::Diagnostic(message) => bail!("unexpected terminal diagnostic: {message}"),
            _ => {}
        }
    }
}
