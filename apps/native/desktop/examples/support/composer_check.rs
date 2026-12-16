// No GPUI initialization. Only sibling creation , Inspect and catalog refresh are sent.
use anyhow::{Context, Result, bail, ensure};
use matou_native_desktop::runtime_bridge::{
    BridgeEvent, Command, ConnectionPhase, Event, LaunchOptions, RuntimeBridge,
};
use matou_native_runtime::{
    conversation::{ConversationEvent, EngineState, ProviderId},
    owner::ConversationMode,
    protocol::{ComposerUpdate, ConversationAction, ConversationUpdate, Discovery},
};
use std::{
    env, fs,
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, Instant},
};

const PROVIDERS: [ProviderId; 4] = [
    ProviderId::Claude,
    ProviderId::Codex,
    ProviderId::Dsh,
    ProviderId::Antigravity,
];

fn isolate(root: &Path) -> Result<()> {
    use std::ffi::{CString, c_char};
    #[link(name = "sandbox")]
    unsafe extern "C" {
        fn sandbox_init(profile: *const c_char, flags: u64, error: *mut *mut c_char) -> i32;
    }
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("runtime/tests/fixtures")
        .canonicalize()?;
    let fixtures = fixtures.to_str().context("fixture path")?;
    ensure!(!fixtures.contains(['"', '\\']));
    let base = root.canonicalize()?;
    let base = base.display();
    eprintln!("sandbox base={base}");
    // Keep anonymous pipes readable, then restrict named files to the paths below.
    let policy = CString::new(format!(
        r##"(version 1)
        (deny default)
        (allow process-fork sysctl-read file-read* file-map-executable)
        (deny file-read-data (regex #"^/[^/]+"))
        (allow process-exec (literal "{base}/bin/matou-native-runtime") (literal "{base}/bin/node") (literal "/usr/bin/true"))
        (allow file-read-data (literal "/tmp") (subpath "/System") (subpath "/usr/lib") (subpath "/usr/share") (subpath "/private/var/db/timezone") (literal "/dev/null") (literal "/dev/random") (literal "/dev/urandom") (literal "/usr/bin/true") (subpath "{fixtures}") (subpath "{base}"))
        (allow file-write* (literal "/dev/null") (subpath "{base}/h") (subpath "{base}/t"))
        (allow network* (local unix-socket (subpath "{base}")) (remote unix-socket (subpath "{base}")))
        (allow signal (target children))"##
    ))?;
    // The sandbox is inherited by all children. No fallback on failure.
    ensure!(
        unsafe { sandbox_init(policy.as_ptr(), 0, std::ptr::null_mut()) } == 0,
        "sandbox unavailable"
    );
    Ok(())
}

pub fn run() -> Result<()> {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    let uid = unsafe { geteuid() };
    let flags = [
        "MATOU_PREVIEW",
        "MATOU_DISABLE_LIVE_EGRESS",
        "MATOU_CONVERSATION_FIXTURES",
        "MATOU_TEST_COMPOSER_CLI",
        "MATOU_COMPOSER_V1",
    ];
    for key in flags {
        ensure!(
            env::var(key).as_deref() == Ok("1"),
            "missing isolation flag {key}"
        );
    }
    ensure!(env::var("MATOU_FOURCARDS")? == "unseeded");
    let run = uuid::Uuid::parse_str(&env::var("MATOU_FOURCARDS_RUN")?)?;
    for (key, _) in env::vars_os() {
        let key = key.to_str().context("unexpected environment")?;
        ensure!(
            flags.contains(&key)
                || matches!(
                    key,
                    "__CF_USER_TEXT_ENCODING"
                        | "HOME"
                        | "TMPDIR"
                        | "PATH"
                        | "MATOU_FOURCARDS"
                        | "MATOU_FOURCARDS_RUN"
                ),
            "unexpected environment {key}"
        );
    }
    let home = std::path::PathBuf::from(env::var("HOME")?);
    let root = home.parent().context("private root")?;
    let bin = root.join("bin");
    let name = root.file_name().and_then(|n| n.to_str()).unwrap_or("");
    ensure!(
        root.parent() == Some(Path::new("/tmp"))
            && name.len() == 8
            && name.starts_with("m4")
            && name.bytes().all(|b| b.is_ascii_alphanumeric())
            && home == root.join("h")
            && env::temp_dir() == root.join("t")
            && env::var_os("PATH") == Some(bin.clone().into_os_string())
            && env::current_dir()?.canonicalize()? == root.canonicalize()?
            && env::current_exe()?.canonicalize()?
                == bin.join("composer_preview").canonicalize()?,
        "wrong private root"
    );
    for p in [root, &home, &root.join("t"), &bin] {
        let m = fs::symlink_metadata(p)?;
        ensure!(
            m.is_dir() && m.mode() & 0o077 == 0 && m.uid() == uid,
            "unsafe directory"
        );
    }
    for p in [&home, &root.join("t")] {
        ensure!(fs::read_dir(p)?.next().is_none(), "nonempty");
    }
    let runtime = bin.join("matou-native-runtime");
    for path in [&runtime, &bin.join("node")] {
        let m = fs::symlink_metadata(path).context("missing runtime or interpreter")?;
        ensure!(m.uid() == uid && m.is_file() && m.mode() & 0o111 != 0 && m.mode() & 0o022 == 0);
    }
    ensure!(
        fs::read_dir(root)?.count() == 3 && fs::read_dir(&bin)?.count() == 3,
        "unexpected private files"
    );
    isolate(root)?;
    let options = LaunchOptions {
        data_root: home.join("data"),
        workspace: home.join("workspace"),
        shell_home: home.clone(),
        shell: "/usr/bin/true".into(),
    };
    let mut bridge = RuntimeBridge::start_with_binary(options, &runtime)?;
    let result = inspect(&bridge, &home);
    bridge.shutdown()?;
    ensure!(bridge.runtime_pid() == 0);
    let ids = result?;
    ensure!(
        fs::read_to_string(home.join(".fourcards"))? == format!("{}-{run}", std::process::id())
    );
    for id in ids {
        let key: String = id.bytes().map(|b| format!("{b:02x}")).collect();
        let log =
            fs::read_to_string(home.join(format!("data/conversation-modes/{key}.fake.counts")))?;
        ensure!(!log.trim().is_empty() && !log.contains("body") && !log.contains("wrong"));
        println!("{id} fixture operations={} bodies=0", log.lines().count());
    }
    println!("runtime PID=0, supervisor joined");
    Ok(())
}

#[derive(Default, Debug)]
struct Card {
    session: Option<String>,
    mode: bool,
    idle: bool,
    models: Option<matou_native_runtime::protocol::ModelOptions>,
    directory: Option<Discovery>,
}

fn inspect(bridge: &RuntimeBridge, home: &Path) -> Result<Vec<String>> {
    let end = Instant::now() + Duration::from_secs(25);
    let mut ids = Vec::new();
    let mut cards: [Card; 4] = Default::default();
    let mut connection = None;
    loop {
        ensure!(Instant::now() < end, "timeout: {cards:?}");
        let event = match bridge.events.try_recv() {
            Ok(e) => e,
            Err(async_channel::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            Err(e) => bail!("{e}"),
        };
        let (g, event) = match event {
            BridgeEvent::Runtime { generation, event } => (generation, event),
            BridgeEvent::Connection {
                phase: ConnectionPhase::Starting | ConnectionPhase::Ready,
                ..
            } => continue,
            BridgeEvent::Connection { phase, .. } => bail!("unexpected connection {phase:?}"),
            BridgeEvent::TransportDiagnostic { message, .. } => bail!("{message}"),
        };
        let pid = bridge.runtime_pid();
        ensure!(pid > 0 && *connection.get_or_insert((g, pid)) == (g, pid));
        let send = |cmd| {
            bridge
                .commands
                .send_at(g, cmd)
                .map_err(|e| anyhow::anyhow!("{e:?}"))
        };
        match event {
            Event::Ready { hierarchy, .. } | Event::Navigation { hierarchy, .. } => {
                let session = hierarchy.session.context("no session")?;
                ensure!(
                    Path::new(&session.cwd).canonicalize()?
                        == home.join("workspace").canonicalize()?,
                    "unexpected cwd"
                );
                let id = session.id;
                if ids.contains(&id) {
                    continue;
                }
                ensure!(ids.len() < 4);
                ids.push(id.clone());
                if ids.len() < 4 {
                    send(Command::CreateShellSibling {
                        scene_id: hierarchy.scene.context("no scene")?.id,
                        source_session_id: id,
                        parent_session_id: None,
                    })?;
                } else {
                    for card in &ids {
                        send(Command::Conversation {
                            card_id: card.clone(),
                            action: ConversationAction::Inspect,
                        })?;
                        send(Command::Conversation {
                            card_id: card.clone(),
                            action: ConversationAction::Composer(
                                matou_native_runtime::protocol::ComposerAction::Refresh,
                            ),
                        })?;
                    }
                }
            }
            Event::Conversation { card_id, update } => {
                let i = ids
                    .iter()
                    .position(|id| *id == card_id)
                    .context("unknown card")?;
                let card = &mut cards[i];
                match update {
                    ConversationUpdate::Envelope(e) => {
                        ensure!(e.meta.card_id == card_id && e.meta.provider == PROVIDERS[i]);
                        if matches!(e.event, ConversationEvent::Ready) {
                            ensure!(
                                !e.meta.session_id.is_empty()
                                    && card
                                        .session
                                        .as_ref()
                                        .is_none_or(|s| s == &e.meta.session_id)
                            );
                            card.session = Some(e.meta.session_id);
                        }
                    }
                    ConversationUpdate::Mode(mode) => {
                        card.mode = mode == ConversationMode::Conversation
                    }
                    ConversationUpdate::State(state) => {
                        card.idle = matches!(state, EngineState::Ready { idle: true, .. })
                    }
                    ConversationUpdate::Composer(ComposerUpdate::Catalog {
                        provider,
                        models,
                        ..
                    }) => {
                        ensure!(provider == PROVIDERS[i]);
                        card.models = models;
                    }
                    ConversationUpdate::Composer(ComposerUpdate::Discovery {
                        snapshot, ..
                    }) => card.directory = Some(snapshot),
                    ConversationUpdate::Error { code, .. } => bail!("card {i}: {code}"),
                    ConversationUpdate::SwitchFailed(_) | ConversationUpdate::Receipt(_) => {
                        bail!("unexpected update")
                    }
                    _ => {}
                }
            }
            _ => continue,
        }
        if cards.iter().all(|c| {
            c.session.is_some()
                && c.mode
                && c.idle
                && matches!(
                    c.directory,
                    Some(Discovery::Ready(_) | Discovery::Unsupported)
                )
        }) && cards[0].models.is_some()
            && cards[1].models.is_some()
        {
            let has = |i: usize, name: &str| matches!(&cards[i].directory, Some(Discovery::Ready(items)) if items.iter().any(|item|item.name==name));
            ensure!(
                has(0, "review")
                    && has(1, "fixture-skill")
                    && matches!(cards[2].directory, Some(Discovery::Unsupported))
                    && has(3, "new"),
                "unexpected fixture directories: {cards:?}"
            );
            println!(
                "OFFLINE FIXTURES ONLY pid={pid} generation={g} cwd={}",
                home.join("workspace").display()
            );
            for (i, c) in cards.iter().enumerate() {
                println!("{:?} card={} Ready {c:?}", PROVIDERS[i], ids[i]);
            }
            return Ok(ids);
        }
    }
}
