use anyhow::Context;
use matou_native_runtime::conversation::{ConversationEvent, EngineState};

// Each invocation is a new desktop test process and a new supervised child.
#[test]
#[ignore = "private offline database only"]
fn quit_process() -> Result<()> {
    let home = PathBuf::from(std::env::var("HOME")?);
    ensure!(home.starts_with("/tmp") && home == std::env::temp_dir().parent().unwrap().join("h"));
    for key in ["MATOU_DISABLE_LIVE_EGRESS", "MATOU_CONVERSATION_FIXTURES"] {
        ensure!(std::env::var(key).as_deref() == Ok("1"));
    }
    let phase: usize = std::env::var("QUIT_PHASE")?.parse()?;
    ensure!(matou_native_runtime::protocol::Features::local().composer_v1 == (phase != 11));
    let root = home.join("data");
    let options = LaunchOptions {
        data_root: root.clone(),
        workspace: home.join("workspace"),
        shell_home: home.clone(),
        shell: "/usr/bin/true".into(),
    };
    let hooks = TestHooks::default();
    #[cfg(target_os = "macos")]
    if phase == 9 {
        *hooks.before_shutdown.lock().unwrap() = Some(Box::new(|_| anyhow::bail!("forced EOF")));
    }
    let mut bridge = RuntimeBridge::start_supervised(options, &locate_runtime_binary()?, hooks)?;
    let result = exercise(&bridge, &root, phase);
    let modes = root.join("conversation-modes");
    let snapshot = || -> Result<Vec<_>> {
        let mut files = fs::read_dir(&modes)?
            .filter_map(|f| f.ok().map(|f| f.path()))
            .filter(|f| f.extension().is_some_and(|e| e == "json"))
            .collect::<Vec<_>>();
        files.sort();
        ensure!(files.len() == 2);
        Ok(files
            .into_iter()
            .map(fs::read)
            .collect::<std::io::Result<Vec<_>>>()?)
    };
    let original = if matches!(phase, 9..=11) {
        Some(snapshot()?)
    } else {
        None
    };
    use std::os::unix::fs::PermissionsExt;
    if phase == 10 {
        fs::set_permissions(&modes, fs::Permissions::from_mode(0o500))?;
    }
    let stopped = bridge.shutdown();
    if phase == 10 {
        fs::set_permissions(&modes, fs::Permissions::from_mode(0o700))?;
    }
    if let Some(original) = original {
        ensure!(snapshot()? == original, "mode records changed");
    }
    match phase {
        9 => ensure!(stopped.is_err_and(|e| format!("{e:#}").contains("forced EOF"))),
        10 => ensure!(stopped.is_err_and(|e| format!("{e:#}").contains("child exit"))),
        _ => stopped?,
    }
    result
}

fn exercise(bridge: &RuntimeBridge, root: &std::path::Path, phase: usize) -> Result<()> {
    let (g, first) = ready(bridge)?;
    if phase == 0 {
        let db = matou_native_core::startup::open_read_only(&root.join("matou.sqlite"))?;
        let scene_id: String = db.query_row(
            "SELECT id FROM scenes WHERE EXISTS(SELECT 1 FROM sessions WHERE id=?) LIMIT 1",
            [&first],
            |r| r.get(0),
        )?;
        bridge
            .commands
            .send_at(
                g,
                Command::CreateShellSibling {
                    scene_id,
                    source_session_id: first.clone(),
                    parent_session_id: None,
                },
            )
            .unwrap();
        next(bridge, |e| {
            matches!(e, BridgeEvent::Runtime {event:Event::Navigation {hierarchy,..},..}
            if hierarchy.session.as_ref().is_some_and(|s|s.id!=first))
        })?;
        return Ok(());
    }
    let db = matou_native_core::startup::open_read_only(&root.join("matou.sqlite"))?;
    let ids = db
        .prepare("SELECT id FROM sessions ORDER BY rowid")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    ensure!(ids.len() == 2);
    if phase >= 7 {
        return editor(bridge, g, &ids[0], phase);
    }
    let before = [
        ["", ""],
        ["one", "two"],
        ["", ""],
        ["three", "four"],
        ["new", "four"],
        ["new", "four"],
    ][phase - 1];
    for (i, id) in ids.iter().enumerate() {
        let send = |action| bridge.commands.send_conversation(g, id, action);
        let receive = |accept: &mut dyn FnMut(ConversationUpdate) -> bool| {
            next(bridge, |event| match event {
                BridgeEvent::Runtime {
                    event: Event::Conversation { card_id, update },
                    ..
                } if card_id == *id => accept(update),
                _ => false,
            })
        };
        ensure!(send(ConversationAction::Inspect));
        let mut draft = None;
        let mut same = false;
        let mut idle = false;
        receive(&mut |u| {
            match u {
                ConversationUpdate::Envelope(e) if matches!(e.event, ConversationEvent::Ready) => {
                    same = e.meta.card_id == *id && e.meta.session_id == format!("private-{i}");
                }
                ConversationUpdate::Draft(d) => draft = Some(d),
                ConversationUpdate::State(EngineState::Ready { idle: true, .. }) => idle = true,
                ConversationUpdate::Error { .. } => panic!("inspect failed"),
                _ => {}
            }
            same && idle && draft.is_some()
        })?;
        let mut d = draft.context("draft")?;
        ensure!(
            d.text == before[i],
            "readback mismatch phase={phase} card={i}"
        );
        if phase == 1 {
            // The adapter has reported Ready. Simulate the normal binding created while running.
            let status = ProcessCommand::new("/usr/bin/sqlite3").arg(root.join("matou.sqlite"))
                .arg(format!("INSERT INTO provider_bindings (id,session_id,provider,provider_session_id,resume_state,metadata_json,created_at,updated_at,validated_at) SELECT 'b{i}',id,'codex','private-{i}','available','{{}}',2,2,2 FROM sessions ORDER BY rowid LIMIT 1 OFFSET {i}")).status()?;
            ensure!(status.success());
        }
        if (phase, i) == (2, 1) || (phase, i) == (4, 0) {
            ensure!(send(ConversationAction::SubmitDraft {
                generation: d.generation.clone(),
                version: d.version,
                operation: None
            }));
            let mut receipt = false;
            let mut clear = false;
            receive(&mut |u| {
                match u {
                    ConversationUpdate::Receipt(r) => receipt = r.accepted,
                    ConversationUpdate::Draft(value) if value.text.is_empty() => {
                        d = value;
                        clear = true;
                    }
                    ConversationUpdate::Error { .. } => panic!("submit failed"),
                    _ => {}
                }
                receipt && clear
            })?;
        }
        let text = match (phase, i) {
            (1, _) => ["one", "two"][i],
            (2, 0) => "",
            (3, _) => ["three", "four"][i],
            (4, 0) => "new",
            _ => continue,
        };
        ensure!(send(ConversationAction::EditDraft {
            view: Default::default(),
            generation: d.generation,
            version: d.version,
            request_id: Some(1),
            text: text.into(),
            edits: None,
            composing: false
        }));
        receive(
            &mut |u| matches!(u,ConversationUpdate::DraftEdited{accepted:true,draft,..} if draft.text==text),
        )?;
    }
    Ok(())
}

fn editor(bridge: &RuntimeBridge, g: u64, id: &str, phase: usize) -> Result<()> {
    use gpui::EntityInputHandler;
    #[derive(Clone)]
    struct Checked(RuntimeCommands);
    impl RuntimeSender for Checked {
        fn send_conversation(&self, g: u64, id: &str, action: ConversationAction) -> bool {
            if let ConversationAction::EditDraft { text, edits, .. } = &action {
                if text == "中文草稿" || text == "临时修改" {
                    assert!(edits.as_ref().is_some_and(|ops| !ops.is_empty()));
                }
            }
            self.0.send_conversation(g, id, action)
        }
    }
    let mut cx = TestAppContext::single();
    let mut wiring = ConversationWiring::default();
    wiring.update_mode(id, ConversationMode::Conversation);
    let view = cx.update(|cx| {
        wiring.mount(
            &Checked(bridge.commands.clone()),
            g,
            id,
            Some(ProviderProfile::for_provider(ProviderId::Codex).unwrap()),
            resolve_builtin_skin(AppTheme::Light, 0),
            cx,
        )
    });
    struct Host(gpui::Entity<crate::conversation_view::ConversationView>);
    impl gpui::Render for Host {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            self.0.clone()
        }
    }
    let host = cx.add_window(|_, _| Host(view.clone()));
    let mut ui = VisualTestContext::from_window(host.into(), &cx);
    let pump = |ack: Option<&str>| {
        let mut same = false;
        let mut idle = false;
        let mut snapshot = false;
        next(bridge, |event| {
            let BridgeEvent::Runtime {
                event: Event::Conversation { card_id, update },
                ..
            } = event
            else {
                return false;
            };
            if card_id != id {
                return false;
            }
            let done = match &update {
                ConversationUpdate::Envelope(e) if matches!(e.event, ConversationEvent::Ready) => {
                    same = e.meta.session_id == "private-0";
                    false
                }
                ConversationUpdate::State(EngineState::Ready { idle: true, .. }) => {
                    idle = true;
                    false
                }
                ConversationUpdate::Draft(_) => {
                    snapshot = true;
                    false
                }
                ConversationUpdate::DraftEdited {
                    accepted: true,
                    draft,
                    ..
                } => Some(draft.text.as_str()) == ack,
                _ => false,
            };
            cx.update(|cx| wiring.apply(id, update, cx));
            done || (ack.is_none() && same && idle && snapshot)
        })
    };
    pump(None)?;
    let expected = if phase == 7 { "new" } else { "中文草稿" };
    ensure!(
        ui.update(|_, cx| view.read(cx).input.draft.read(cx).text == expected),
        "editor mismatch phase={phase}"
    );
    if matches!(phase, 7 | 9 | 10 | 11) {
        let text = if phase == 7 {
            "中文草稿"
        } else {
            "临时修改"
        };
        ui.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.input.draft.update(cx, |e, cx| {
                    e.replace_text_in_range(
                        Some(0..e.text.encode_utf16().count()),
                        text,
                        window,
                        cx,
                    )
                });
                crate::conversation_input::sync_editor(v, cx);
            })
        });
        pump(Some(text))?;
    }
    Ok(())
}
