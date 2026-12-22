//! Use the production card, worker, SQLite schema and Codex adapter. Only the
//! connection facts, local provider process and native selection are simulated.
use super::*;
use crate::conversation::{ProviderId::Codex, codex::CodexLaunch, launch::ConversationLaunchPlan};
use crate::owner::{
    ConversationAction, ConversationCard, ConversationMode, ConversationModeRecord,
    ConversationUpdate, ShellOwner,
};
use crate::protocol::{
    Binding, ComposerAction, ComposerUpdate, Key, MaterialRequest, OperationOutcome, Submit,
};
#[cfg(unix)]
use base64::{Engine, engine::general_purpose::STANDARD};
use matou_native_core::startup::{self, BootstrapResult};
#[cfg(unix)]
use std::fs::File;
use std::{
    fs,
    time::{Duration, Instant},
};

#[cfg(unix)]
#[test]
fn native_originals_reach_receiver() -> anyhow::Result<()> {
    for (format, mime) in [
        (image::ImageFormat::Png, "image/png"),
        (image::ImageFormat::Jpeg, "image/jpeg"),
        (image::ImageFormat::WebP, "image/webp"),
    ] {
        receive(format, mime, None)?;
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn consecutive_native_originals() -> anyhow::Result<()> {
    for action in [Append::Confirm, Append::Cancel, Append::Reroute] {
        receive(image::ImageFormat::Png, "image/png", Some(action))?;
    }
    Ok(())
}

#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Append {
    Confirm,
    Cancel,
    Reroute,
}

#[cfg(unix)]
fn receive(format: image::ImageFormat, mime: &str, append: Option<Append>) -> anyhow::Result<()> {
    let (_dir, root, mut owner, mut card, target, log) = receiver()?;
    let generation = card.worker_generation;
    let limits = Limits {
        mime: vec![mime.into()],
        count: 2,
        bytes: 4096,
        literal: true,
    };
    let path = root.join("sample");
    let neighbor = root.join("other");
    let mut buf = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(3, 2, image::Rgb([17, 78, 201])).write_to(&mut buf, format)?;
    let bytes = buf.into_inner();
    fs::write(&path, &bytes)?;
    fs::write(&neighbor, &bytes)?;
    let mixed = format == image::ImageFormat::Jpeg;
    if mixed {
        card.set_draft("before".into());
    }
    owner.conversation_cards.insert("c".into(), card);
    let dispatch = |owner: &mut ShellOwner, action| {
        owner.apply_conversation_action(&root, "c", action).unwrap()
    };
    let composer =
        |owner: &mut ShellOwner, action| dispatch(owner, ConversationAction::Composer(action));
    let ConversationUpdate::Composer(ComposerUpdate::Catalog {
        scope,
        revision,
        files: false,
        references: false,
        ..
    }) = composer(&mut owner, ComposerAction::Refresh)[0]
    else {
        panic!()
    };
    let edit = |owner: &mut ShellOwner, edit| {
        let draft = &owner.conversation_cards["c"].draft;
        let request = MaterialRequest {
            request_id: 1,
            scope,
            generation: draft.generation.clone(),
            version: draft.version,
            edit,
        };
        let wire = serde_json::to_vec(&ComposerAction::Material(request)).unwrap();
        let Some(ConversationUpdate::Composer(ComposerUpdate::Materials(view))) =
            composer(owner, serde_json::from_slice(&wire).unwrap()).pop()
        else {
            panic!("expected material response")
        };
        view
    };
    let pick = || MaterialEdit::Preview(vec![MaterialPick::Original(path.clone())]);
    assert!(edit(&mut owner, pick()).blocked);
    edit(&mut owner, MaterialEdit::Remove("discard".into()));
    let issue = |owner: &mut ShellOwner, t: Target, g, handle| {
        owner.refresh_originals("c", g, t, limits.clone(), vec![(path.clone(), handle)])
    };
    let open = || File::open(&path).unwrap();
    for field in 0..6 {
        let mut invalid = target.clone();
        match field {
            0 => invalid.account.clear(),
            1 => invalid.route.clear(),
            2 => invalid.user.push('x'),
            3 => invalid.workspace.push('x'),
            4 => invalid.session.push('x'),
            _ => invalid.card = "other".into(),
        }
        assert!(issue(&mut owner, invalid, generation, open()).is_err());
    }
    assert!(issue(&mut owner, target.clone(), generation + 1, open()).is_err());
    for bad in [
        File::open(&neighbor)?,
        File::open(&root)?,
        File::options().read(true).write(true).open(&path)?,
    ] {
        assert!(issue(&mut owner, target.clone(), generation, bad).is_err());
    }
    for forged in [
        MaterialPick::Original(neighbor),
        MaterialPick::Path(path.clone()),
        MaterialPick::Text {
            path: path.clone(),
            range: 0..1,
        },
        MaterialPick::Quote {
            source: "other".into(),
            other: false,
            ids: vec!["q".into()],
        },
    ] {
        issue(&mut owner, target.clone(), generation, open()).unwrap();
        if matches!(forged, MaterialPick::Quote { .. }) {
            let draft = &owner.conversation_cards["c"].draft;
            let request = MaterialRequest {
                request_id: 2,
                scope,
                generation: draft.generation.clone(),
                version: draft.version,
                edit: MaterialEdit::Preview(vec![forged]),
            };
            assert!(matches!(
                composer(&mut owner, ComposerAction::Material(request)).as_slice(),
                [ConversationUpdate::Composer(ComposerUpdate::MaterialRejected { request_id: 2, .. })]
            ));
            continue;
        }
        assert!(edit(&mut owner, MaterialEdit::Preview(vec![forged])).blocked);
        edit(&mut owner, MaterialEdit::Remove("discard".into()));
    }
    fs::write(&path, &bytes[..bytes.len() / 2])?;
    issue(&mut owner, target.clone(), generation, open()).unwrap();
    assert!(edit(&mut owner, pick()).blocked);
    edit(&mut owner, MaterialEdit::Remove("discard".into()));
    fs::write(&path, &bytes)?;
    issue(&mut owner, target.clone(), generation, open()).unwrap();
    let cancelled = edit(&mut owner, pick());
    edit(
        &mut owner,
        MaterialEdit::Cancel(cancelled.rows[0].id.clone()),
    );
    assert!(snapshot(&owner.conversation_cards["c"].materials.grants).is_err());
    issue(&mut owner, target.clone(), generation, open()).unwrap();
    let preview = edit(&mut owner, pick());
    assert!(preview.preview && preview.destination.contains("Offline"));
    assert_eq!(preview.rows[0].kind, mime);
    assert!(
        !edit(
            &mut owner,
            MaterialEdit::Confirm(preview.rows[0].id.clone())
        )
        .blocked
    );
    let bind = |owner: &mut ShellOwner, op_id| {
        let draft = &owner.conversation_cards["c"].draft;
        let op = Submit {
            selected_skill_token: false,
            feedback: None,
            goal: None,
            op_id,
            expected_turn: None,
            generation: draft.generation.clone(),
            version: draft.version,
            binding: Binding {
                token: None,
                args: 0..0,
                consume: 0..draft.text.len(),
                follow_up: false,
                key: Key {
                    connection: 1,
                    scope,
                    revision,
                    source: "owner".into(),
                    id: "materials".into(),
                    version: "1".into(),
                },
            },
        };
        assert!(matches!(
            composer(owner, ComposerAction::Bind(op.clone()))[..],
            [ConversationUpdate::Composer(ComposerUpdate::Bound {
                accepted: true,
                ..
            })]
        ));
        op
    };
    let send = |owner: &mut ShellOwner, op: Submit| {
        dispatch(
            owner,
            ConversationAction::SubmitDraft {
                generation: op.generation.clone(),
                version: op.version,
                operation: Some(op),
            },
        )
    };
    let meta = EventMeta {
        provider: Codex,
        card_id: "c".into(),
        session_id: target.session.clone(),
        generation,
        sequence: 0,
    };
    let mut second = std::io::Cursor::new(Vec::new());
    if let Some(action) = append {
        let confirm = action != Append::Cancel;
        let draft = &owner.conversation_cards["c"].draft;
        let text = "说明";
        let change = ConversationAction::EditDraft {
            view: Default::default(),
            request_id: Some(8),
            generation: draft.generation.clone(),
            version: draft.version,
            text: text.into(),
            composing: false,
            edits: Some(vec![crate::protocol::DraftEdit::Replace {
                start: 0,
                end: 0,
                insert: text.len(),
                group: 1,
                grouped: false,
            }]),
        };
        assert!(
            dispatch(&mut owner, change)
                .iter()
                .any(|u| matches!(u, ConversationUpdate::DraftEdited { accepted: true, .. }))
        );
        let b = root.join("b.png");
        image::RgbImage::from_pixel(4, 3, image::Rgb([220, 15, 41]))
            .write_to(&mut second, format)?;
        fs::write(&b, second.get_ref())?;
        let add = |owner: &mut ShellOwner| {
            owner.refresh_originals(
                "c",
                generation,
                target.clone(),
                limits.clone(),
                vec![(b.clone(), File::open(&b).unwrap())],
            )
        };
        let pick_b = || MaterialEdit::Preview(vec![MaterialPick::Original(b.clone())]);
        let still_a = |owner: &mut ShellOwner| {
            let view = edit(owner, MaterialEdit::Inspect);
            assert!(
                !view.blocked
                    && !view.preview
                    && view.rows.len() == 1
                    && view.rows[0].name == "sample"
            );
            assert_eq!(owner.conversation_cards["c"].draft.text, text);
        };
        // Each selection alone fits, but A + the new selection exceeds the grant.
        fs::write(&b, vec![0u8; limits.bytes])?;
        assert_eq!(add(&mut owner), Err(Error::Limit));
        still_a(&mut owner);
        fs::write(&b, second.get_ref())?;
        let extra = root.join("extra.png");
        fs::write(&extra, &bytes)?;
        assert_eq!(
            owner.refresh_originals(
                "c",
                generation,
                target.clone(),
                limits.clone(),
                vec![
                    (b.clone(), File::open(&b)?),
                    (extra.clone(), File::open(&extra)?)
                ]
            ),
            Err(Error::Limit)
        );
        still_a(&mut owner);
        assert!(issue(&mut owner, target.clone(), generation, File::open(&extra)?).is_err());
        still_a(&mut owner);
        let saved = root.join("saved");
        fs::rename(&path, &saved)?;
        fs::rename(&extra, &path)?;
        assert!(issue(&mut owner, target.clone(), generation, open()).is_err());
        assert!(
            !owner.conversation_cards["c"]
                .materials
                .check("c", &target.session)
        );
        fs::rename(&saved, &path)?;
        still_a(&mut owner);
        fs::write(&b, b"broken")?;
        add(&mut owner).unwrap();
        let failed = edit(&mut owner, pick_b());
        assert!(!failed.preview && !failed.blocked && failed.rows.len() == 1);
        still_a(&mut owner);
        fs::write(&b, second.get_ref())?;
        let old_write = owner.conversation_cards["c"]
            .materials
            .write(&meta, text.into());
        add(&mut owner).unwrap();
        assert!(old_write.blocks("before-append").is_err());
        let expired = edit(&mut owner, pick_b()).rows[0].id.clone();
        fs::write(&b, b"changed")?;
        assert!(!edit(&mut owner, MaterialEdit::Confirm(expired.clone())).blocked);
        still_a(&mut owner);
        fs::write(&b, second.get_ref())?;
        add(&mut owner).unwrap();
        let batch = edit(&mut owner, pick_b());
        assert!(
            batch.preview && batch.rows.len() == 1 && batch.rows[0].name == "b.png",
            "B must append without invalidating A"
        );
        let ticket = batch.rows.last().unwrap().id.clone();
        // Same draft version, different ticket. Neither stale edits nor a late picker
        // callback can consume the current preview's weak snapshot.
        let reject_ticket = |owner: &mut ShellOwner, edit| {
            let draft = &owner.conversation_cards["c"].draft;
            let req = MaterialRequest {
                request_id: 32,
                scope,
                generation: draft.generation.clone(),
                version: draft.version,
                edit,
            };
            assert!(matches!(
                composer(owner, ComposerAction::Material(req))[..],
                [ConversationUpdate::Composer(
                    ComposerUpdate::MaterialRejected { .. }
                )]
            ));
        };
        for stale in [
            MaterialEdit::Confirm(expired.clone()),
            MaterialEdit::Cancel(expired),
            MaterialEdit::Confirm(preview.rows[0].id.clone()),
            pick_b(),
        ] {
            reject_ticket(&mut owner, stale);
        }
        assert_eq!(add(&mut owner), Err(Error::Busy));
        assert!(issue(&mut owner, target.clone(), generation + 1, open()).is_err());
        assert_eq!(edit(&mut owner, MaterialEdit::Inspect).rows[0].id, ticket);
        let repeated = ticket.clone();
        let view = edit(
            &mut owner,
            if confirm {
                MaterialEdit::Confirm(ticket)
            } else {
                MaterialEdit::Cancel(ticket)
            },
        );
        assert!(!view.blocked && !view.preview);
        assert_eq!(view.rows.len(), if confirm { 2 } else { 1 });
        reject_ticket(&mut owner, MaterialEdit::Confirm(repeated));
        if !confirm {
            still_a(&mut owner);
        }
        if action == Append::Reroute {
            let op = bind(&mut owner, 1);
            let queued = owner.conversation_cards["c"]
                .materials
                .write(&meta, text.into());
            let mut next = target.clone();
            next.route = "different".into();
            next.label = "New destination".into();
            let reissue = |owner: &mut ShellOwner| {
                owner
                    .refresh_originals(
                        "c",
                        generation,
                        next.clone(),
                        limits.clone(),
                        vec![(path.clone(), open()), (b.clone(), File::open(&b).unwrap())],
                    )
                    .unwrap()
            };
            reissue(&mut owner);
            assert!(queued.blocks("old-route").is_err());
            assert!(send(&mut owner, op).iter().any(|u| matches!(
                u,
                ConversationUpdate::Composer(ComposerUpdate::Result {
                    outcome: OperationOutcome::Rejected,
                    ..
                })
            )));
            let batch = edit(&mut owner, MaterialEdit::Recheck);
            assert!(
                batch.preview
                    && batch.rows.len() == 2
                    && batch.destination.contains("New destination")
            );
            let stale = batch.rows[0].id.clone();
            owner
                .conversation_cards
                .get_mut("c")
                .unwrap()
                .materials
                .revoke();
            assert!(
                !owner.conversation_cards["c"]
                    .materials
                    .check("c", &target.session)
            );
            reissue(&mut owner);
            let batch = edit(&mut owner, MaterialEdit::Recheck);
            reject_ticket(&mut owner, MaterialEdit::Confirm(stale));
            assert!(batch.preview && batch.rows.len() == 2);
            assert!(!edit(&mut owner, MaterialEdit::Confirm(batch.rows[0].id.clone())).blocked);
        }
        assert!(!fs::read_to_string(&log)?.contains("turn/start"));
    } else {
        let op = bind(&mut owner, 1);
        let card = &owner.conversation_cards["c"];
        let queued = card.materials.write(&meta, card.draft.text.clone());
        assert!(card.validate_draft_send().is_err());
        owner
            .connection
            .execute("UPDATE tasks SET archived_at=2 WHERE id='t'", [])?;
        assert!(queued.blocks("archived").is_err());
        owner
            .connection
            .execute("UPDATE tasks SET archived_at=NULL WHERE id='t'", [])?;
        let mut next = target.clone();
        next.route = "route-2".into();
        next.label = "Second".into();
        issue(&mut owner, next, generation, open()).unwrap();
        assert!(queued.blocks("rerouted").is_err());
        assert!(send(&mut owner, op).iter().any(|u| matches!(
            u,
            ConversationUpdate::Composer(ComposerUpdate::Result {
                outcome: OperationOutcome::Rejected,
                ..
            })
        )));
        assert_eq!(
            owner.conversation_cards["c"].draft.text,
            if mixed { "before" } else { "" }
        );
        assert!(!fs::read_to_string(&log)?.contains("turn/start"));
        let preview = edit(&mut owner, MaterialEdit::Recheck);
        assert!(preview.preview && preview.destination.contains("Second"));
        assert!(
            !edit(
                &mut owner,
                MaterialEdit::Confirm(preview.rows[0].id.clone())
            )
            .blocked
        );
    }
    let op = bind(&mut owner, 2);
    assert!(send(&mut owner, op).is_empty());
    let card = owner.conversation_cards.get_mut("c").unwrap();
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        if card.poll_events(false, 64).iter().any(|u| {
            matches!(
                u,
                ConversationUpdate::Composer(ComposerUpdate::Result {
                    outcome: OperationOutcome::Accepted,
                    ..
                })
            )
        }) {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(3));
    }
    let frames = fs::read_to_string(log)?;
    assert_eq!(frames.matches("turn/start").count(), 1);
    let frame: Value =
        serde_json::from_str(frames.lines().find(|l| l.contains("turn/start")).unwrap())?;
    let input = frame["params"]["input"].as_array().unwrap();
    if let Some(action) = append {
        let confirm = action != Append::Cancel;
        assert_eq!(input.len(), if confirm { 3 } else { 2 });
        assert_eq!(
            input[0]["url"],
            format!("data:{mime};base64,{}", STANDARD.encode(&bytes))
        );
        assert_eq!(input[1]["text"], "说明");
        if confirm {
            assert_eq!(
                input[2]["url"],
                format!(
                    "data:{mime};base64,{}",
                    STANDARD.encode(second.into_inner())
                )
            );
        }
    } else {
        assert_eq!(input.len(), if mixed { 2 } else { 1 });
        if mixed {
            assert_eq!(input[0]["text"], "before");
        }
        assert_eq!(
            input.last().unwrap()["url"],
            format!("data:{mime};base64,{}", STANDARD.encode(bytes))
        );
    }
    assert!(snapshot(&card.materials.grants).is_err());
    card.worker.shutdown()?;
    Ok(())
}

// Synthetic policy exercises redaction and recovery only. No database record
// currently grants permission to publish a conversation to another session.
#[test]
fn legacy_quotes_are_blocked_even_with_share_and_can_be_discarded() {
    let mut tray = Tray::default();
    let ctx = Context {
        target: Target {
            user: "u".into(),
            workspace: "w".into(),
            card: "c".into(),
            session: "s".into(),
            provider: Codex,
            account: "a".into(),
            route: "r".into(),
            label: "example".into(),
        },
        limits: Limits {
            literal: true,
            bytes: 4096,
            count: 1,
            ..Default::default()
        },
        files: vec![],
    };
    let source = Source {
        id: "source".into(),
        card: "other".into(),
        title: "restricted".into(),
        provider: Codex,
        user: "u".into(),
        workspace: "w".into(),
        account: "a".into(),
        read: true,
        share: true,
        messages: vec![
            Message {
                id: "q".into(),
                version: 1,
                role: Role::User,
                text: "excluded".into(),
            },
            Message {
                id: "a".into(),
                version: 1,
                role: Role::Assistant,
                text: "selected".into(),
            },
        ],
    };
    let mut body = crate::protocol::ConversationDraft {
        view: Default::default(),
        text: "keep this".into(),
        generation: "one".into(),
        version: 1,
    };
    tray.authorize_fixture(ctx, vec![source]);
    let preview = tray.edit(
        MaterialEdit::Preview(vec![MaterialPick::Quote {
            source: "source".into(),
            other: false,
            ids: vec!["a".into()],
        }]),
        1,
        &mut body,
        "c",
        "s",
    );
    assert!(preview.blocked && preview.rows.is_empty() && preview.choices.is_empty());
    assert!(!tray.ready());
    assert_eq!(body.version, 1);
    let removed = tray.edit(MaterialEdit::Remove("discard".into()), 1, &mut body, "c", "s");
    assert!(!removed.blocked && !tray.occupied());
    assert_eq!(body.text, "keep this");
}

include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/codex/peer.rs"));

// These isolated databases share the fixed card id "c". Its real worker
// ownership is process-wide, so keep the fixture reserved until teardown.
static TEST_CARD: Mutex<()> = Mutex::new(());
type WorkspaceFixture = (tempfile::TempDir, std::sync::MutexGuard<'static, ()>);

pub(super) fn isolated_workspace() -> anyhow::Result<(WorkspaceFixture, PathBuf, ShellOwner, ConversationModeRecord)> {
    let reserved = TEST_CARD.lock().unwrap_or_else(|e| e.into_inner());
    // Use a visible workspace root. The normal tempfile prefix is a dot,
    // and the Windows path policy intentionally excludes hidden components.
    let dir = tempfile::Builder::new().prefix("matou-paths-").tempdir()?;
    #[cfg(unix)]
    let root = dir.path().canonicalize()?;
    #[cfg(windows)]
    let root = dir.path().to_owned();
    let BootstrapResult::Writable {
        connection,
        ownership,
        ..
    } = startup::open(&root, "isolated")?
    else {
        panic!()
    };
    connection.execute("INSERT INTO workspaces(id,name,root_directory,created_at,updated_at) VALUES('w','local',?,1,1)",[root.to_str()])?;
    connection.execute("INSERT INTO execution_contexts(id,workspace_id,kind,cwd,created_at) VALUES('e','w','plain-directory',?,1)",[root.to_str()])?;
    connection.execute_batch("INSERT INTO tasks(id,workspace_id,execution_context_id,title,status,created_at,updated_at) VALUES('t','w','e','local','active',1,1);
        INSERT INTO sessions(id,task_id,execution_context_id,kind,status,created_at,updated_at,last_activity_at) VALUES
        ('c','t','e','codex','running',1,1,1),('other','t','e','codex','running',1,1,1);")?;
    let owner = ShellOwner::new(connection, ownership, || Uuid::new_v4().to_string())?;
    let record = ConversationModeRecord {
        conversation_mode: ConversationMode::Conversation,
        ..Default::default()
    };
    record.save(&root, "c")?;
    Ok(((dir, reserved), root, owner, record))
}

fn stdio_plan(root: &std::path::Path, log: &std::path::Path) -> anyhow::Result<ConversationLaunchPlan> {
    let launch = CodexLaunch {
        executable: std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|p| p.join(if cfg!(windows) { "node.exe" } else { "node" }))
            .find(|p| p.is_absolute() && p.is_file())
            .unwrap(),
        args: vec![write_codex_peer(root)?],
        env: [
            #[cfg(windows)]
            ("SystemRoot".into(), std::env::var_os("SystemRoot").unwrap()),
            ("MATOU_CODEX_LOG".into(), log.as_os_str().to_owned()),
            ("MATOU_CODEX_SCENARIO".into(), "normal".into()),
        ]
        .into(),
        inherit_env: false,
        ..Default::default()
    };
    Ok(ConversationLaunchPlan::Codex { launch, resume_id: None, reservation: None })
}

fn receiver() -> anyhow::Result<(
    WorkspaceFixture,
    PathBuf,
    ShellOwner,
    ConversationCard,
    Target,
    PathBuf,
)> {
    let (dir, root, owner, record) = isolated_workspace()?;
    let log = root.join("received");
    let plan = stdio_plan(&root, &log)?;
    let mut card = ConversationCard::real(owner.session("c")?.unwrap(), &record, plan, None, None)?;
    let deadline = Instant::now() + Duration::from_secs(6);
    while !card.materials_available() {
        assert!(Instant::now() < deadline);
        card.poll_events(false, 64);
        std::thread::sleep(Duration::from_millis(3));
    }
    let target = Target {
        user: Workspace::principal(std::path::Path::new(owner.connection.path().unwrap()))
            .unwrap()
            .0,
        workspace: "w".into(),
        card: "c".into(),
        session: card.identity.clone().unwrap(),
        provider: Codex,
        account: "offline".into(),
        route: "route-1".into(),
        label: "Offline".into(),
    };
    Ok((dir, root, owner, card, target, log))
}

#[test]
fn managed_card_requests_one_path_probe_and_refuses_unverified_stdio() -> anyhow::Result<()> {
    use crate::conversation::codex::CodexAdapter;
    let (_dir, root, mut owner, record) = isolated_workspace()?;
    owner.composer_v1 = true;
    owner.restore_verification_v1 = true;
    owner.conversation_fixtures = false;
    let plan = stdio_plan(&root, &root.join("received"))?;
    let card = ConversationCard::real(owner.session("c")?.unwrap(), &record, plan, None, Some(&root))?;
    assert!(card.gate.managed_codex.is_some());
    owner.conversation_cards.insert("c".into(), card);
    owner.conversation_modes.insert("c".into());
    owner.apply_conversation_action(
        &root,
        "c",
        ConversationAction::Composer(ComposerAction::Refresh),
    )?;
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        owner.poll_conversations();
        assert!(!owner.conversation_cards["c"].materials.has_paths());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(owner.conversation_cards["c"].conversation_run_id.is_some());
    owner.conversation_cards["c"].worker.shutdown()?;
    assert_eq!(
        CodexAdapter::test_path_probes(&root),
        1,
        "missing or repeated worker probe"
    );
    Ok(())
}

#[test]
#[ignore = "requires isolated native 0.169.1 and empty offline root; no turn or model request"]
fn managed_native_card_paths_find_select() -> anyhow::Result<()> {
    use crate::owner::OwnerEvent;
    let (mut launch, home, endpoint) = crate::conversation::codex::isolated_launch();
    let (_dir, root, mut owner, _) = isolated_workspace()?;
    fs::write(root.join("样例 文件"), "never sent")?;
    fs::write(
        home.path().join("config.toml"),
        toml::to_string(&serde_json::json!({
            "check_for_update_on_startup":false, "model":"deepseek-chat",
            "model_provider":"local-only", "model_providers":{"local-only":{
                "name":"Local test", "env_key":"EXAMPLE_API_KEY", "base_url":"http://127.0.0.1:1/v1", "wire_api":"responses"
            }},
            "sandbox_mode":"read-only", "approval_policy":"on-request", "analytics":{"enabled":false},
            "projects":{(root.to_str().unwrap()):{"trust_level":"trusted"}}
        }))?,
    )?;
    launch
        .env
        .insert("EXAMPLE_API_KEY".into(), "synthetic".into());
    owner.composer_v1 = true;
    owner.restore_verification_v1 = true;
    owner.conversation_fixtures = false;
    let mut card = ConversationCard::real(
        owner.session("c")?.unwrap(),
        &ConversationModeRecord::load(&root, "c")?,
        ConversationLaunchPlan::Codex {
            launch,
            resume_id: None,
            reservation: None,
        },
        None,
        Some(&endpoint),
    )?;
    card.set_draft("@样例".into());
    owner.conversation_cards.insert("c".into(), card);
    owner.conversation_modes.insert("c".into());
    let dispatch = |owner: &mut ShellOwner, action| {
        owner.apply_conversation_action(&root, "c", ConversationAction::Composer(action))
    };
    dispatch(&mut owner, ComposerAction::Refresh)?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let next = |owner: &mut ShellOwner, want: fn(&ComposerUpdate) -> bool| loop {
        for event in owner.poll_conversations() {
            if let OwnerEvent::Conversation {
                update: ConversationUpdate::Composer(update),
                ..
            } = event
                && want(&update)
            {
                return update;
            }
        }
        assert!(
            Instant::now() < deadline,
            "managed card failed to publish path capability or results"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    let ComposerUpdate::Catalog {
        scope, revision, ..
    } = next(&mut owner, |u| {
        matches!(
            u,
            ComposerUpdate::Catalog {
                references: true,
                files: false,
                ..
            }
        )
    })
    else {
        unreachable!()
    };
    let draft = &owner.conversation_cards["c"].draft;
    let search = Search {
        directory: None,
        scope,
        revision,
        seq: 1,
        other: false,
        range: 0..draft.text.len(),
        word: draft.text.clone(),
        generation: draft.generation.clone(),
        version: draft.version,
    };
    assert!(dispatch(&mut owner, ComposerAction::Find(search.clone()))?.is_empty());
    let ComposerUpdate::References(_, rows, _) =
        next(&mut owner, |u| matches!(u, ComposerUpdate::References(..)))
    else {
        unreachable!()
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].label, "样例 文件");
    let key = Key {
        connection: 1,
        scope,
        revision,
        source: "path".into(),
        id: rows[0].id.clone(),
        version: "1".into(),
    };
    let result = dispatch(&mut owner, ComposerAction::Select(search, key))?;
    assert!(
        matches!(result.as_slice(), [ConversationUpdate::Composer(ComposerUpdate::Materials(view))]
        if view.preview && view.destination.contains("local-only") && view.destination.contains("deepseek-chat")
        && view.rows[0].name == root.join("样例 文件").to_str().unwrap())
    );
    assert_eq!(
        crate::conversation::codex::CodexAdapter::test_path_probes(&root),
        1
    );
    owner.conversation_cards["c"].worker.shutdown()?;
    Ok(())
}

#[test]
fn workspace_paths_confirm_only_the_selected_literal() -> anyhow::Result<()> {
    for action in [
        "file",
        "directory",
        "browse",
        "limited",
        "disconnected",
        "replace",
        "delete",
        "binding",
        "revoke",
        "context",
        "scope",
    ] {
        path_roundtrip(action)?;
    }
    Ok(())
}
#[test]
fn workspace_paths_restart_after_add_delete_and_rename() -> anyhow::Result<()> {
    path_roundtrip("restart")
}

#[test]
fn workspace_paths_empty_directory_can_find_first_file() -> anyhow::Result<()> {
    path_roundtrip("empty")
}

#[test]
fn workspace_paths_revoke_during_scan_discards_reply() -> anyhow::Result<()> {
    path_roundtrip("cancel-scan")
}

fn bind_local_card(owner: &mut ShellOwner, card: ConversationCard, root: &std::path::Path, target: &Target)
    -> anyhow::Result<(u64, String, Limits)> {
    let generation = card.worker_generation;
    let scope_id = card
        .worker
        .models
        .lock()
        .unwrap()
        .material_scope
        .clone()
        .unwrap();
    owner.conversation_cards.insert("c".into(), card);
    let limits = Limits {
        literal: true,
        count: 4,
        bytes: 4096,
        mime: vec![],
    };
    owner
        .connection
        .execute("UPDATE sessions SET cwd=? WHERE id='c'", [root.to_str()])?;
    owner.connection.execute("INSERT INTO session_runs(id,session_id,ordinal,runtime_generation,profile,status,cols,rows,started_at) VALUES('run','c',1,?,'codex','running',80,24,1)",[&owner.generation])?;
    owner.connection.execute("INSERT INTO provider_bindings(id,session_id,provider,provider_session_id,resume_state,metadata_json,created_at,updated_at,validated_at) VALUES('bind','c','codex',?,'available','{}',1,1,1)",[&target.session])?;
    owner
        .conversation_cards
        .get_mut("c")
        .unwrap()
        .conversation_run_id = Some("run".into());
    Ok((generation, scope_id, limits))
}

#[test]
fn desktop_image_preview_checks_revision_scope_confirmation_and_withdrawal() -> anyhow::Result<()> {
    use crate::protocol::DesktopImage;
    let (_dir, root, mut owner, card, target, log) = receiver()?;
    let (generation, scope_id, limits) = bind_local_card(&mut owner, card, &root, &target)?;
    // A restored notice must allow a new grant, without authorizing the
    // missing image or lifting the send guard when the picker is canceled.
    owner.conversation_cards.get_mut("c").unwrap().materials = Tray::restored(true);
    // Exercise the private card protocol and the worker separately. This
    // deliberately disconnected witness must never pass the write guard.
    let mut dest = crate::conversation::codex::PathDestination::disconnected_fixture(
        target.session.clone(),
        generation,
        scope_id.clone(),
    );
    dest.images = true;
    let lease = owner
        .refresh_paths(
            "c",
            generation,
            &scope_id,
            target.clone(),
            &root,
            limits,
            paths::Authority::Native(Arc::new(dest)),
        )
        .unwrap();
    let card = owner.conversation_cards.get_mut("c").unwrap();
    card.materials
        .poll_paths(Some(&owner.connection), generation, Some(&scope_id));
    let (scope, revision) = card
        .subscribe()
        .into_iter()
        .find_map(|update| match update {
            ConversationUpdate::Composer(ComposerUpdate::Catalog {
                scope,
                revision,
                files: true,
                references: true,
                ..
            }) => Some((scope, revision)),
            _ => None,
        })
        .expect("images and paths available on this card");
    assert!(!card.materials.files_available("other", &target.session));
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(2, 2).write_to(&mut out, image::ImageFormat::Png)?;
    let bytes = out.into_inner();
    let file = root.join("照片.png");
    fs::write(&file, &bytes)?;
    let image = DesktopImage::selected(file.clone()).unwrap();
    let preview = |revision| {
        MaterialEdit::Preview(vec![MaterialPick::Image(
            image.clone().at_revision(revision),
        )])
    };
    let send = |owner: &mut ShellOwner, scope, edit| {
        let d = &owner.conversation_cards["c"].draft;
        let req = MaterialRequest {
            scope,
            request_id: 1,
            generation: d.generation.clone(),
            version: d.version,
            edit,
        };
        let wire = serde_json::to_vec(&req).unwrap();
        owner
            .conversation_cards
            .get_mut("c")
            .unwrap()
            .composer_request(ComposerAction::Material(
                serde_json::from_slice(&wire).unwrap(),
            ))
            .pop()
            .unwrap()
    };
    let clip = DesktopImage::clipboard(bytes)
        .unwrap()
        .at_revision(revision);
    let edit = MaterialEdit::Preview(vec![MaterialPick::Image(clip)]);
    let ConversationUpdate::Composer(ComposerUpdate::Materials(clipboard)) =
        send(&mut owner, scope, edit)
    else {
        panic!()
    };
    assert!(clipboard.preview && clipboard.rows[0].kind == "image/png");
    let canceled = send(
        &mut owner,
        scope,
        MaterialEdit::Cancel(clipboard.rows[0].id.clone()),
    );
    assert!(matches!(canceled, ConversationUpdate::Composer(ComposerUpdate::Materials(v))
        if v.blocked && v.rows[0].kind == "reattach"));
    assert!(owner.conversation_cards["c"].materials.missing());
    for (s, r) in [(scope, revision - 1), (scope + 1, revision)] {
        assert!(matches!(
            send(&mut owner, s, preview(r)),
            ConversationUpdate::Composer(ComposerUpdate::MaterialRejected { .. })
        ));
    }
    let ConversationUpdate::Composer(ComposerUpdate::Materials(view)) =
        send(&mut owner, scope, preview(revision))
    else {
        panic!()
    };
    assert!(view.preview && view.destination.contains("Offline"));
    assert_eq!(view.rows[0].name, "照片.png");
    assert!(!owner.conversation_cards["c"].materials.ready());
    let confirm = MaterialEdit::Confirm(view.rows[0].id.clone());
    assert!(
        matches!(send(&mut owner,scope,confirm.clone()),ConversationUpdate::Composer(ComposerUpdate::Materials(v)) if !v.preview && !v.blocked)
    );
    assert!(matches!(
        send(&mut owner, scope, confirm),
        ConversationUpdate::Composer(ComposerUpdate::MaterialRejected { .. })
    ));
    let card = &owner.conversation_cards["c"];
    assert!(card.materials.ready() && card.draft.text.is_empty());
    let meta = EventMeta {
        provider: Codex,
        card_id: "c".into(),
        session_id: target.session.clone(),
        generation,
        sequence: 0,
    };
    let mut write = card.materials.write(&meta, String::new());
    write.scope = Some(scope_id.clone());
    let blocks = write.blocks("before").unwrap();
    assert_eq!(blocks.as_array().unwrap().len(), 1);
    assert_eq!(blocks[0]["type"], "image");
    assert!(!fs::read_to_string(&log)?.contains("turn/start"));
    let id = card.materials.anchored()[0].0.to_string();
    let operation = crate::conversation::CheckedOperation::materials(meta, "expired".into(), write);
    assert_eq!(
        card.worker
            .operation(operation)?
            .recv_timeout(Duration::from_secs(3))?,
        OperationOutcome::Rejected
    );
    assert!(!fs::read_to_string(&log)?.contains("turn/start"));
    assert!(card.materials.occupied());
    // The outer owner must also revoke a disconnected listener, independently
    // of the final adapter check. No draft can reuse its previous ticket.
    owner.poll_path_destination("c");
    assert!(!owner.conversation_cards["c"].materials.has_paths());
    drop(lease);
    let _ = send(&mut owner, scope, MaterialEdit::Remove(id));
    let card = &owner.conversation_cards["c"];
    assert!(!card.materials.occupied());
    card.worker.shutdown()?;
    Ok(())
}

fn path_roundtrip(action: &str) -> anyhow::Result<()> {
    let (_dir, root, mut owner, mut card, target, log) = receiver()?;
    let data_root = root.clone();
    let root = if action == "empty" {
        let empty = root.join("empty");
        fs::create_dir(&empty)?;
        owner
            .connection
            .execute("UPDATE workspaces SET root_directory=?", [empty.to_str()])?;
        owner
            .connection
            .execute("UPDATE execution_contexts SET cwd=?", [empty.to_str()])?;
        card.spec.cwd = empty.clone();
        empty
    } else {
        root
    };
    for folder in ["甲 目录", "乙", ".hidden"] {
        if action == "empty" {
            break;
        }
        fs::create_dir(root.join(folder))?;
        fs::write(root.join(folder).join("同名 文件"), "not for transmission")?;
    }
    #[cfg(unix)]
    if action != "empty" {
        std::os::unix::fs::symlink(root.join("乙"), root.join("链接"))?;
    }
    if action == "limited" {
        for n in 0..65 { fs::write(root.join(format!("同名-{n}")), "hidden content")?; }
    }
    let (word, label) = if matches!(action, "directory" | "browse") {
        ("@目录", "甲 目录")
    } else {
        (
            "@同名",
            if cfg!(windows) {
                r"甲 目录\同名 文件"
            } else {
                "甲 目录/同名 文件"
            },
        )
    };
    card.set_draft(format!("说明 {word}"));
    let (generation, scope_id, limits) = bind_local_card(&mut owner, card, &root, &target)?;
    let issue = |owner: &mut ShellOwner, target: Target| {
        owner.refresh_paths("c", generation, &scope_id, target, &root, limits.clone(), paths::Authority::Fixture)
    };
    let mut wrong = target.clone();
    wrong.card = "other".into();
    assert!(issue(&mut owner, wrong).is_err());
    let lease = issue(&mut owner, target.clone()).unwrap();
    let dispatch = |owner: &mut ShellOwner, action| {
        owner
            .apply_conversation_action(&data_root, "c", ConversationAction::Composer(action))
            .unwrap()
            .pop()
            .unwrap()
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    let (scope, revision) = loop {
        let c = owner.conversation_cards.get_mut("c").unwrap();
        c.poll_events_with_store(false, 64, Some((&owner.connection, "c")));
        if let ConversationUpdate::Composer(ComposerUpdate::Catalog {
            scope,
            revision,
            references: true,
            files: false,
            ..
        }) = dispatch(&mut owner, ComposerAction::Refresh)
        {
            break (scope, revision);
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    };
    let card = &owner.conversation_cards["c"];
    assert!(!card.materials.has_references("other", &target.session));

    let draft = &card.draft;
    let search = Search {
        directory: None,
        other: false,
        scope,
        revision,
        seq: 1,
        range: "说明 ".len()..draft.text.len(),
        word: word.into(),
        generation: draft.generation.clone(),
        version: draft.version,
    };
    let forged = MaterialRequest {
        scope,
        request_id: 1,
        generation: draft.generation.clone(),
        version: draft.version,
        edit: MaterialEdit::Preview(vec![MaterialPick::Path(root.join("乙/同名 文件"))]),
    };
    assert!(matches!(
        dispatch(&mut owner, ComposerAction::Material(forged)),
        ConversationUpdate::Composer(ComposerUpdate::MaterialRejected { .. })
    ));
    assert!(
        owner
            .apply_conversation_action(
                &data_root,
                "c",
                ConversationAction::Composer(ComposerAction::Find(search.clone()))
            )?
            .is_empty()
    );
    if action == "cancel-scan" {
        drop(lease);
        let tray = &mut owner.conversation_cards.get_mut("c").unwrap().materials;
        tray.poll_paths(Some(&owner.connection), generation, Some(&scope_id));
        assert!(!tray.has_paths());
        assert!(tray.path_reply(&owner.connection, generation).is_none());
        owner.conversation_cards["c"].worker.shutdown()?;
        return Ok(());
    }
    let (rows, coverage) = loop {
        let c = owner.conversation_cards.get_mut("c").unwrap();
        if let Some(rows) = c
            .poll_events_with_store(false, 64, Some((&owner.connection, "c")))
            .into_iter()
            .find_map(|event| match event {
                ConversationUpdate::Composer(ComposerUpdate::References(q, rows, coverage))
                    if q == search =>
                {
                    Some((rows, coverage))
                }
                _ => None,
            })
        {
            break rows;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    };
    if action == "browse" {
        let folder = rows.iter().find(|r| r.directory && r.label == label).unwrap();
        let c = owner.conversation_cards.get_mut("c").unwrap();
        let mut navigate = |seq, directory| {
            let request = Search { seq, directory, ..search.clone() };
            assert!(c.materials.find_paths(&request));
            loop {
                if let Some((reply, rows, _)) = c.materials.path_reply(&owner.connection, generation) {
                    assert_eq!(reply, request);
                    break rows;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let children = navigate(2, Some(folder.id.clone()));
        assert_eq!(children.len(), 1);
        assert!(!children[0].directory && children[0].label.ends_with("同名 文件"));
        assert!(navigate(3, Some("../".into())).is_empty());
        assert!(navigate(4, None).iter().any(|r| r.id == folder.id));
        assert_eq!(c.draft.text, format!("说明 {word}"));
        assert!(!c.materials.occupied());
        c.worker.shutdown()?;
        return Ok(());
    }
    if matches!(action, "restart" | "empty") {
        assert_eq!(rows.len(), if action == "empty" { 0 } else { 2 });
        if action == "restart" {
            let key = Key {
                connection: 1,
                scope,
                revision,
                source: "path".into(),
                id: rows[0].id.clone(),
                version: "1".into(),
            };
            let ConversationUpdate::Composer(ComposerUpdate::Materials(view)) =
                dispatch(&mut owner, ComposerAction::Select(search.clone(), key))
            else {
                panic!()
            };
            assert!(view.preview);
            let cancel = MaterialRequest {
                scope,
                request_id: 2,
                generation: search.generation.clone(),
                version: search.version,
                edit: MaterialEdit::Cancel(view.rows[0].id.clone()),
            };
            assert!(
                matches!(dispatch(&mut owner, ComposerAction::Material(cancel)),
                ConversationUpdate::Composer(ComposerUpdate::Materials(v)) if !v.preview && !v.blocked)
            );
            assert_eq!(owner.conversation_cards["c"].draft.text, "说明 @同名");
            fs::rename(root.join(label), root.join("同名-renamed"))?;
            fs::remove_file(root.join("乙/同名 文件"))?;
        }
        fs::write(root.join("同名-added"), "new")?;
        let c = owner.conversation_cards.get_mut("c").unwrap();
        c.set_draft(String::new());
        let query = |c: &mut ConversationCard, seq, text: &str| {
            c.set_draft(format!("说明 {text}"));
            let q = Search {
                seq,
                word: text.into(),
                range: search.range.start..c.draft.text.len(),
                version: c.draft.version,
                ..search.clone()
            };
            assert!(c.materials.find_paths(&q));
        };
        let receive = |c: &mut ConversationCard| loop {
            if let Some(reply) = c.materials.path_reply(&owner.connection, generation) {
                break reply;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        };
        query(c, 3, "@");
        query(c, 4, "@同");
        query(c, 5, "@同名");
        let (q, hits, _) = receive(c);
        assert_eq!(q.seq, 5);
        let names: Vec<_> = hits.iter().map(|r| r.label.as_str()).collect();
        if action == "restart" {
            assert_eq!(names, ["同名-added", "同名-renamed"]);
        } else {
            assert_eq!(names, ["同名-added"]);
        }
        query(c, 6, "@同名-a");
        let (_, narrowed, _) = receive(c);
        assert_eq!(narrowed[0].id, hits[0].id, "typing rescanned the directory");
        c.worker.shutdown()?;
        return Ok(());
    }
    if action == "limited" {
        assert_eq!(rows.len(), 64);
        assert!(coverage.more, "truncated results presented as complete");
        assert!(!rows[0].label.contains("仅显示前"), "search hint included in the filename");
        owner.conversation_cards["c"].worker.shutdown()?;
        return Ok(());
    }
    assert_eq!(rows.len(), 2);
    let row = rows.iter().find(|r| r.label == label).unwrap();
    let key = Key {
        connection: 1,
        scope,
        revision,
        source: row.source.clone(),
        id: row.id.clone(),
        version: "1".into(),
    };
    let ConversationUpdate::Composer(ComposerUpdate::Materials(view)) =
        dispatch(&mut owner, ComposerAction::Select(search, key))
    else {
        panic!()
    };
    assert!(view.preview && view.destination.contains("Offline"));
    assert_eq!(view.rows[0].name, root.join(label).to_str().unwrap());
    assert!(!fs::read_to_string(&log)?.contains("turn/start"));
    let draft = &owner.conversation_cards["c"].draft;
    let req = MaterialRequest {
        scope,
        request_id: 2,
        generation: draft.generation.clone(),
        version: draft.version,
        edit: MaterialEdit::Confirm(view.rows[0].id.clone()),
    };
    assert!(
        matches!(dispatch(&mut owner,ComposerAction::Material(req)),ConversationUpdate::Composer(ComposerUpdate::Materials(v)) if !v.blocked)
    );
    let draft = &owner.conversation_cards["c"].draft;
    assert_eq!(draft.text, "说明 ");
    let bind = |owner: &mut ShellOwner, op_id| {
        let draft = &owner.conversation_cards["c"].draft;
        let op = Submit {
            selected_skill_token: false,
            feedback: None,
            goal: None,
            op_id,
            expected_turn: None,
            generation: draft.generation.clone(),
            version: draft.version,
            binding: Binding {
                token: None,
                args: 0..0,
                consume: 0..draft.text.len(),
                follow_up: false,
                key: Key {
                    connection: 1,
                    scope,
                    revision,
                    source: "owner".into(),
                    id: "materials".into(),
                    version: "1".into(),
                },
            },
        };
        assert!(matches!(
            dispatch(owner, ComposerAction::Bind(op.clone())),
            ConversationUpdate::Composer(ComposerUpdate::Bound { accepted: true, .. })
        ));
        op
    };
    let op = bind(&mut owner, 3);
    if !matches!(action, "file" | "directory") {
        let card = owner.conversation_cards.get_mut("c").unwrap();
        let id = card.materials.anchored()[0].0.to_string();
        let meta = EventMeta {
            provider: Codex,
            card_id: "c".into(),
            session_id: target.session.clone(),
            generation,
            sequence: 0,
        };
        let mut write = card.materials.write(&meta, card.draft.text.clone());
        write.scope = Some(scope_id.clone());
        assert!(write.blocks("before").is_ok());
        if action == "disconnected" {
            use crate::conversation::{CheckedOperation, codex::{CodexAdapter, PathDestination}};
            write.destination = Some(Arc::new(PathDestination::disconnected_fixture(
                meta.session_id.clone(), generation, scope_id.clone(),
            )));
            let operation = CheckedOperation::materials(meta, "isolated-write".into(), write);
            let outcome = card.worker.operation(operation)?.recv_timeout(Duration::from_secs(3))?;
            assert_eq!(outcome, OperationOutcome::Rejected);
            assert_eq!(CodexAdapter::test_path_probes(&root), 1);
            assert!(!fs::read_to_string(&log)?.contains("turn/start"));
            assert!(card.materials.occupied());
            card.worker.shutdown()?;
            return Ok(());
        }
        match action {
            "revoke" => {
                drop(lease);
                assert!(card.poll_events_with_store(false,64,Some((&owner.connection,"c"))).iter().any(|u| matches!(u,ConversationUpdate::Composer(ComposerUpdate::Materials(v)) if v.blocked && v.destination.is_empty() && v.rows.iter().all(|r|r.name.is_empty()))));
            }
            "delete" => fs::remove_file(root.join(label))?,
            "binding" => {
                owner
                    .connection
                    .execute("UPDATE provider_bindings SET invalidated_at=2", [])?;
            }
            "replace" => {
                fs::rename(root.join("甲 目录"), root.join("旧"))?;
                fs::create_dir(root.join("甲 目录"))?;
                fs::rename(root.join("旧/同名 文件"), root.join(label))?;
                let current = write.grant_is_current().unwrap();
                let again = Search {
                    directory: None,
                    seq: 10,
                    word: word.into(),
                    other: false,
                    scope,
                    revision,
                    range: 0..word.len(),
                    generation: card.draft.generation.clone(),
                    version: card.draft.version,
                };
                assert!(card.materials.find_paths(&again));
                loop {
                    if let Some((_, fresh, _)) =
                        card.materials.path_reply(&owner.connection, generation)
                    {
                        let replacement = fresh.iter().find(|r| r.label == label).unwrap();
                        assert_ne!(replacement.id, row.id);
                        break;
                    }
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert!(current(), "refresh changed the queued grant");
            }
            "context" => {
                owner.connection.execute(
                    "UPDATE execution_contexts SET cwd=? WHERE id='e'",
                    [root.join("乙").to_str()],
                )?;
            }
            "scope" => {
                card.worker.models.lock().unwrap().material_scope = Some("changed".into());
                card.poll_events_with_store(false, 64, Some((&owner.connection, "c")));
            }
            _ => unreachable!(),
        }
        assert!(write.blocks("after").is_err(), "{action}");
        let _ = owner.apply_conversation_action(
            &root,
            "c",
            ConversationAction::SubmitDraft {
                generation: op.generation.clone(),
                version: op.version,
                operation: Some(op),
            },
        )?;
        let draft = &owner.conversation_cards["c"].draft;
        let remove = MaterialRequest {
            scope,
            request_id: 3,
            generation: draft.generation.clone(),
            version: draft.version,
            edit: MaterialEdit::Remove(id),
        };
        let _ = dispatch(&mut owner, ComposerAction::Material(remove));
        let card = &owner.conversation_cards["c"];
        assert!(!card.materials.occupied(), "{action}");
        assert_eq!(card.draft.text, "说明 ");
        assert!(!fs::read_to_string(&log)?.contains("turn/start"));
        card.worker.shutdown()?;
        return Ok(());
    }
    assert!(
        owner
            .apply_conversation_action(
                &root,
                "c",
                ConversationAction::SubmitDraft {
                    generation: op.generation.clone(),
                    version: op.version,
                    operation: Some(op)
                }
            )?
            .is_empty()
    );
    let card = owner.conversation_cards.get_mut("c").unwrap();
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        if card.poll_events(false, 64).iter().any(|u| {
            matches!(
                u,
                ConversationUpdate::Composer(ComposerUpdate::Result {
                    outcome: OperationOutcome::Accepted,
                    ..
                })
            )
        }) {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(3));
    }
    let frames = fs::read_to_string(log)?;
    assert_eq!(frames.matches("turn/start").count(), 1);
    let frame: Value =
        serde_json::from_str(frames.lines().find(|l| l.contains("turn/start")).unwrap())?;
    let input = frame["params"]["input"].as_array().unwrap();
    assert_eq!(input.len(), 2);
    assert_eq!(input[0]["text"], "说明 ");
    assert_eq!(
        input[1]["text"],
        format!("仅引用路径：{}", serde_json::json!(root.join(label)))
    );
    assert!(!frames.contains("not for transmission"));
    drop(lease);
    card.worker.shutdown()?;
    Ok(())
}

#[test]
fn desktop_image_is_private_bounded_and_not_a_path() {
    let frame = serde_json::json!({"Image":{"data":"cHJpdmF0ZQ==","file":null,"revision":1}});
    let excess = serde_json::json!({"Preview":vec![frame.clone();5]});
    assert!(serde_json::from_value::<MaterialEdit>(excess).is_err());
    let pick: MaterialPick = serde_json::from_value(frame).expect("private image frame");
    assert!(!format!("{pick:?}").contains("cHJpdmF0ZQ"));
    let MaterialPick::Image(image) = pick else { panic!() };
    // The private pipe reader must recompute pixel validity. Never defer
    // expensive decoding of this invalid payload to the owner event loop.
    assert!(image.selection(std::path::Path::new(".")).is_err());
    let oversized = serde_json::json!({"Image":{"data":"A".repeat(6_000_000),"file":null,"revision":1}});
    assert!(serde_json::from_value::<MaterialPick>(oversized).is_err());
}

#[test]
fn git_worktree_and_subdirectory_sessions_allow_workspace_path_references() -> anyhow::Result<()> {
    let ((_dir, _reserved), root, owner, _record) = isolated_workspace()?;
    let worktree = root.join("wt-feature");
    let sub = worktree.join("packages").join("app");
    std::fs::create_dir_all(&sub)?;
    std::fs::write(worktree.join("README.md"), b"hello")?;
    owner.connection.execute(
        "UPDATE execution_contexts SET kind='git-worktree', cwd=?1 WHERE id='e'",
        [worktree.to_str()],
    )?;
    owner.connection.execute(
        "UPDATE sessions SET cwd=?1 WHERE id='c'",
        [sub.to_str()],
    )?;
    let target = Target {
        user: Workspace::principal(std::path::Path::new(owner.connection.path().unwrap()))
            .unwrap()
            .0,
        workspace: "w".into(),
        card: "c".into(),
        session: "s".into(),
        provider: ProviderId::Codex,
        account: "acct".into(),
        route: "route".into(),
        label: "Codex".into(),
    };
    let resolved = Workspace::resolve(&owner.connection, &target, 1).expect("worktree + subdir resolved");
    assert_eq!(resolved.root, worktree.canonicalize()?);
    assert_eq!(resolved.cwd, sub);
    Ok(())
}

#[test]
fn concurrent_typing_and_chinese_edits_preserve_pending_anchors_and_reference_tokens() -> anyhow::Result<()> {
    use crate::protocol::{DraftEdit, MaterialRequest, Search};

    // 1. P1-05: Replace single-byte "a" with multi-byte "中文" while preview is pending.
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let file_path = root.join("note.txt");
    std::fs::write(&file_path, "hello world")?;
    let ctx = Context {
        target: Target {
            user: "u".into(),
            workspace: "w".into(),
            card: "c".into(),
            session: "s".into(),
            provider: ProviderId::Claude,
            account: "a".into(),
            route: "r".into(),
            label: "Claude".into(),
        },
        limits: Limits {
            count: 4,
            bytes: 65536,
            literal: true,
            ..Default::default()
        },
        files: vec![Grant {
            selected: None,
            root,
            path: file_path.clone(),
            reference: true,
            attach: false,
        }],
    };
    let mut tray = Tray::default();
    tray.authorize_fixture(ctx.clone(), vec![]);
    let mut body = crate::protocol::ConversationDraft {
        view: Default::default(),
        text: "a".into(),
        generation: "g1".into(),
        version: 1,
    };
    let preview = tray.edit(
        MaterialEdit::Preview(vec![MaterialPick::Path(file_path.clone())]),
        1,
        &mut body,
        "c",
        "s",
    );
    assert!(preview.preview && !preview.blocked);
    let ticket = preview.rows[0].id.clone();

    // User replaces "a" (0..1) with "中文" (6 bytes) while confirm at version=1 is on the pipe.
    let op = DraftEdit::Replace {
        start: 0,
        end: 1,
        insert: "中文".len(),
        group: 1,
        grouped: false,
    };
    body.text = "中文".into();
    body.version = 2;
    tray.apply_draft_edits(std::slice::from_ref(&op), 2);

    let confirm_from_v1 = MaterialRequest {
        request_id: 2,
        scope: 1,
        generation: "g1".into(),
        version: 1,
        edit: MaterialEdit::Confirm(ticket.clone()),
    };
    assert!(tray.accepts(&confirm_from_v1, 1));
    let confirmed = tray.edit(MaterialEdit::Confirm(ticket), 1, &mut body, "c", "s");
    assert!(!confirmed.preview && !confirmed.blocked && tray.ready());
    assert_eq!(tray.anchors, vec!["中文".len()]);
    let meta = EventMeta {
        provider: ProviderId::Claude,
        card_id: "c".into(),
        session_id: "s".into(),
        generation: 1,
        sequence: 0,
    };
    let write = tray.write(&meta, body.text.clone());
    let blocks = write.blocks("unused").expect("UTF-8 char boundary preserved");
    assert!(blocks.to_string().contains("中文"));

    // 2. P1-03: @file selection followed immediately by prefix + suffix typing.
    let mut tray2 = Tray::default();
    tray2.authorize_fixture(ctx, vec![]);
    let mut body2 = crate::protocol::ConversationDraft {
        view: Default::default(),
        text: "帮我看看 @note".into(),
        generation: "g2".into(),
        version: 5,
    };
    let at_start = "帮我看看 ".len();
    let at_end = body2.text.len();
    let search = Search {
        scope: 1,
        revision: 1,
        seq: 1,
        generation: "g2".into(),
        version: 5,
        range: at_start..at_end,
        word: "note".into(),
        other: false,
        directory: None,
    };
    let sel_view = tray2.select(
        &search,
        MaterialPick::Path(file_path.clone()),
        &mut body2,
        "c",
        "s",
    );
    assert!(sel_view.preview && !sel_view.blocked);
    let sel_ticket = sel_view.rows[0].id.clone();

    // User immediately types " 这里为什么报错" at the end and inserts "先" at offset 0.
    let suffix = " 这里为什么报错";
    let op_suffix = DraftEdit::Replace {
        start: body2.text.len(),
        end: body2.text.len(),
        insert: suffix.len(),
        group: 1,
        grouped: false,
    };
    body2.text.push_str(suffix);
    body2.version = 6;
    tray2.apply_draft_edits(std::slice::from_ref(&op_suffix), 6);

    let prefix = "先";
    let op_prefix = DraftEdit::Replace {
        start: 0,
        end: 0,
        insert: prefix.len(),
        group: 2,
        grouped: false,
    };
    body2.text.insert_str(0, prefix);
    body2.version = 7;
    tray2.apply_draft_edits(std::slice::from_ref(&op_prefix), 7);

    let confirmed2 = tray2.edit(MaterialEdit::Confirm(sel_ticket), 1, &mut body2, "c", "s");
    assert!(!confirmed2.preview && !confirmed2.blocked && tray2.ready());
    assert_eq!(body2.text, "先帮我看看  这里为什么报错");
    assert_eq!(tray2.anchors, vec!["先帮我看看 ".len()]);

    // 3. Deleting the @token itself drops pending cleanly so Inspect never loops.
    let mut body3 = crate::protocol::ConversationDraft {
        view: Default::default(),
        text: "@note".into(),
        generation: "g3".into(),
        version: 1,
    };
    let search3 = Search {
        scope: 1,
        revision: 1,
        seq: 2,
        generation: "g3".into(),
        version: 1,
        range: 0..5,
        word: "note".into(),
        other: false,
        directory: None,
    };
    let sel3 = tray2.select(&search3, MaterialPick::Path(file_path), &mut body3, "c", "s");
    assert!(sel3.preview);
    let del_op = DraftEdit::Replace {
        start: 0,
        end: 5,
        insert: 0,
        group: 1,
        grouped: false,
    };
    body3.text.clear();
    body3.version = 2;
    tray2.apply_draft_edits(std::slice::from_ref(&del_op), 2);
    let inspected = tray2.edit(MaterialEdit::Inspect, 1, &mut body3, "c", "s");
    assert!(!inspected.preview);
    Ok(())
}

#[test]
fn high_resolution_6k_retina_screenshot_decodes_and_compresses_within_budget() {
    // 6016 x 3384 = 20,358,144 pixels (> old 16.77 MP limit).
    let mut img = ::image::RgbaImage::new(6016, 3384);
    for y in (0..3384).step_by(8) {
        for x in (0..6016).step_by(8) {
            let v = ((x * 31 + y * 17) % 255) as u8;
            img.put_pixel(x, y, ::image::Rgba([v, 255 - v, (v / 2) + 40, 255]));
        }
    }
    // Encode with uncompressed PNG filter so raw bytes exceed 768 KiB quickly.
    let mut raw_png = Vec::new();
    let encoder = ::image::codecs::png::PngEncoder::new_with_quality(
        &mut raw_png,
        ::image::codecs::png::CompressionType::Fast,
        ::image::codecs::png::FilterType::NoFilter,
    );
    use ::image::ImageEncoder;
    encoder
        .write_image(img.as_raw(), 6016, 3384, ::image::ExtendedColorType::Rgba8)
        .unwrap();
    let (bytes, thumb, compressed) =
        crate::conversation::composer::materials::ImageBytes::with_thumbnail_and_compression(
            raw_png.clone(),
        )
        .expect("6K Pro Display XDR screenshot should decode and downscale cleanly");
    assert!(thumb.width() <= 240 && thumb.height() <= 240);
    if raw_png.len() > 768 * 1024 {
        assert!(compressed);
        assert!(bytes.len() <= crate::protocol::DesktopImage::SINGLE_IMAGE_TARGET_BYTES);
    }

    // R2 P1-03: Low-complexity < 768 KiB 6016x3384 white PNG (> 16.77 MP) must ALSO
    // downscale and pass final attachment + raster::validate checks end-to-end!
    let blank_6k =
        ::image::RgbaImage::from_pixel(6016, 3384, ::image::Rgba([255, 255, 255, 255]));
    let mut small_6k_png = Vec::new();
    ::image::codecs::png::PngEncoder::new(&mut small_6k_png)
        .write_image(
            blank_6k.as_raw(),
            6016,
            3384,
            ::image::ExtendedColorType::Rgba8,
        )
        .unwrap();
    assert!(
        small_6k_png.len() < 768 * 1024,
        "blank 6K PNG should be < 768 KiB (got {} bytes)",
        small_6k_png.len()
    );
    let (small_bytes, small_thumb, small_compressed) =
        crate::conversation::composer::materials::ImageBytes::with_thumbnail_and_compression(
            small_6k_png.clone(),
        )
        .expect("small 6K PNG must downscale for raster limit");
    assert!(small_compressed, "6K PNG > 16.77 MP must compress/downscale even when < 768 KiB");
    assert!(small_thumb.width() <= 240 && small_thumb.height() <= 240);

    let desktop_img = crate::protocol::DesktopImage::clipboard(small_6k_png)
        .expect("DesktopImage::clipboard succeeds on < 768 KiB 6K PNG");
    let ws_dir = tempfile::tempdir().unwrap();
    let ws_root = ws_dir.path().canonicalize().unwrap();
    let ctx = Context {
        target: Target {
            user: "u".into(),
            workspace: "w".into(),
            card: "c".into(),
            session: "s".into(),
            provider: ProviderId::Codex,
            account: "a".into(),
            route: "r".into(),
            label: "Codex".into(),
        },
        limits: Limits {
            mime: vec!["image/png".into(), "image/jpeg".into()],
            count: 4,
            bytes: crate::protocol::DesktopImage::MAX_BYTES,
            literal: true,
        },
        files: vec![],
    };
    let selection = desktop_img
        .selection(&ws_root)
        .expect("DesktopImage selection");
    let candidate =
        crate::conversation::composer::materials::preview(&ctx, &selection, &[])
            .expect("6K image must pass final attachment + raster::validate in preview");
    let mut tray = Tray::default();
    tray.draft
        .add(candidate)
        .expect("add 6K image to materials draft");
    let summaries = tray
        .draft
        .review(&ctx, &[])
        .expect("final review + raster validation must pass");
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].kind, "image/jpeg");
    assert!(small_bytes.len() <= crate::protocol::DesktopImage::SINGLE_IMAGE_TARGET_BYTES);
}

#[test]
fn subdirectory_session_offers_isolated_worktree_branch() -> anyhow::Result<()> {
    use crate::conversation::continuation::{Cut, Line, Purpose};
    use crate::owner::continuations::checkout;

    let dir = tempfile::tempdir()?;
    let repo = git2::Repository::init(dir.path())?;
    let sub = dir.path().join("apps").join("desktop");
    std::fs::create_dir_all(&sub)?;
    std::fs::write(sub.join("main.rs"), "fn main() {}\n")?;
    let mut index = repo.index()?;
    index.add_path(std::path::Path::new("apps/desktop/main.rs"))?;
    index.write()?;
    let tree_id = index.write_tree()?;
    let tree = repo.find_tree(tree_id)?;
    let sig = git2::Signature::now("Test", "test@example.com")?;
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])?;

    let cut = Cut {
        purpose: Purpose::Branch,
        provider: ProviderId::Codex,
        source: "Subdir Branch".into(),
        source_card: "card-sub".into(),
        original: "orig-session".into(),
        cwd: sub.clone(),
        checkpoint: None,
        partial: false,
        attachments: false,
        edit: String::new(),
        rows: vec![Line {
            user: true,
            text: "branch from subdir".into(),
            time: None,
        }],
    };
    let offered = checkout::offer(&cut, "t1").expect("isolated worktree offer must work from subdirectories");
    assert!(!offered.fallback_to_root, "committed subdir exists in HEAD");

    let uncommitted_sub = dir.path().join("packages").join("new-uncommitted");
    std::fs::create_dir_all(&uncommitted_sub)?;
    let uncommitted_cut = Cut {
        cwd: uncommitted_sub,
        ..cut
    };
    let uncommitted_offer =
        checkout::offer(&uncommitted_cut, "t2").expect("uncommitted subdir still offers branch");
    assert!(
        uncommitted_offer.fallback_to_root,
        "uncommitted subdir must warn that new worktree opens at root"
    );

    // R2 P2-05: Subdirectory isolated worktree session must pass exclusive_directory
    // and return the worktree root for checkpoint file rollback.
    let data_dir = tempfile::tempdir()?;
    let owner =
        crate::owner::interrupted_switch_recovery_tests::open_owner_with_card(data_dir.path(), "sub-wt")?;
    let wt_root = dir.path().canonicalize()?;
    let sub_canon = sub.canonicalize()?;
    let ctx_id: String = owner.connection.query_row(
        "SELECT execution_context_id FROM sessions WHERE id='sub-wt'",
        [],
        |r| r.get(0),
    )?;
    owner.connection.execute(
        "UPDATE execution_contexts SET kind='git-worktree', cwd=?1 WHERE id=?2",
        rusqlite::params![wt_root.to_str().unwrap(), ctx_id],
    )?;
    owner.connection.execute(
        "UPDATE sessions SET cwd=?1 WHERE id='sub-wt'",
        [sub_canon.to_str().unwrap()],
    )?;
    owner.connection.execute(
        "INSERT INTO worktrees (id, execution_context_id, repository_root, worktree_path, branch_name, base_revision, state, created_at, updated_at)
         VALUES ('wt-1', ?1, ?2, ?2, 'feat/sub', 'HEAD', 'ready', 1, 1)",
        rusqlite::params![ctx_id, wt_root.to_str().unwrap()],
    )?;
    let lease = owner
        .exclusive_directory("sub-wt", &sub_canon)
        .expect("exclusive subdirectory isolated worktree must allow file rollback");
    assert_eq!(lease.id, "wt-1");
    assert_eq!(lease.directory, wt_root);
    Ok(())
}
