use crate::conversation_view::ConversationView;
use anyhow::Context;
use gpui::{Entity, Render, div};
use matou_native_runtime::conversation::{ConversationEvent, EngineState};
const WIDTH: f32 = 520.;
const AGENTS: [ProviderId; 4] = [
    ProviderId::Claude,
    ProviderId::Codex,
    ProviderId::Dsh,
    ProviderId::Antigravity,
];

struct Board(Vec<Entity<ConversationView>>);
impl Render for Board {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        div().size_full().flex().children(self.0.iter().map(|v| {
            div()
                .w(px(WIDTH))
                .h_full()
                .flex_none()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(v.clone())
        }))
    }
}
fn draw(ui: &mut VisualTestContext) {
    ui.update(|w, cx| w.draw(cx).clear());
}
fn hit(ui: &mut VisualTestContext, i: usize, id: &'static str) {
    draw(ui);
    let mut p = ui
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id} on {i}"))
        .center();
    p.x = px(f32::from(p.x) % WIDTH + WIDTH * i as f32);
    ui.simulate_mouse_move(p, None, Modifiers::none());
    ui.simulate_click(p, Modifiers::none());
    draw(ui);
}

#[derive(Default, Debug)]
struct Seen {
    ambiguous: bool,
    review: bool,
    discovery: bool,
    withdrawn: bool,
    mode: bool,
    ready: bool,
    models: bool,
    edits: usize,
    results: usize,
    ended: bool,
    approval: bool,
    cleared: bool,
    receipt: bool,
    failed: bool,
}
#[test]
#[ignore = "private four-card runtime only"]
fn fourcards_shared() -> Result<()> {
    for key in [
        "MATOU_DISABLE_LIVE_EGRESS",
        "MATOU_CONVERSATION_FIXTURES",
        "MATOU_TEST_COMPOSER_CLI",
        "MATOU_COMPOSER_V1",
    ] {
        ensure!(std::env::var(key).as_deref() == Ok("1"));
    }
    let unseeded = std::env::var("MATOU_FOURCARDS")? == "unseeded";
    let home = PathBuf::from(std::env::var("HOME")?);
    let base = home.parent().context("missing private root")?;
    ensure!(
        base.parent() == Some(std::path::Path::new("/tmp"))
            && base
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("m4")
            && home == base.join("h")
            && std::env::temp_dir() == base.join("t")
    );
    ensure!(
        fs::read_dir(&home)?.next().is_none(),
        "nonempty private home"
    );
    let options = LaunchOptions {
        data_root: home.join("data"),
        workspace: home.join("workspace"),
        shell_home: home.clone(),
        shell: "/usr/bin/true".into(),
    };
    for (key, value) in [
        ("MATOU_FOURCARDS", "0"),
        ("MATOU_DISABLE_LIVE_EGRESS", "0"),
        ("MATOU_TEST_PRIMARY_MODEL", "codex"),
    ] {
        let out = runtime_command(&options, &locate_runtime_binary()?)
            .env(key, value)
            .stderr(std::process::Stdio::piped())
            .output()?;
        ensure!(
            !out.status.success()
                && String::from_utf8_lossy(&out.stderr).contains(
                    if key == "MATOU_TEST_PRIMARY_MODEL" {
                        "unexpected override"
                    } else {
                        "missing isolation flag"
                    }
                )
        );
    }
    let missing = runtime_command(&options, &locate_runtime_binary()?)
        .env_remove("MATOU_FOURCARDS")
        .stderr(std::process::Stdio::piped())
        .output()?;
    ensure!(
        !missing.status.success()
            && String::from_utf8_lossy(&missing.stderr).contains("missing isolation flag")
    );
    let mut wrong = options.clone();
    wrong.data_root = home.join("other");
    let out = runtime_command(&wrong, &locate_runtime_binary()?)
        .stderr(std::process::Stdio::piped())
        .output()?;
    ensure!(
        !out.status.success()
            && String::from_utf8_lossy(&out.stderr).contains("wrong private root")
    );
    let sentinel = home.join("foreign");
    fs::File::create_new(&sentinel)?;
    let out = runtime_command(&options, &locate_runtime_binary()?)
        .stderr(std::process::Stdio::piped())
        .output()?;
    ensure!(
        !out.status.success() && !options.data_root.exists() && !home.join(".fourcards").exists()
    );
    fs::rename(sentinel, std::env::temp_dir().join("foreign"))?;
    let mut bridge = RuntimeBridge::start_supervised(
        options.clone(),
        &locate_runtime_binary()?,
        TestHooks::default(),
    )?;
    let mut ids = Vec::new();
    let mut generation = 0;
    for _ in 0..4 {
        next(&bridge, |event| {
            if let BridgeEvent::Runtime {
                generation: g,
                event: Event::Ready { hierarchy, .. } | Event::Navigation { hierarchy, .. },
            } = event
            {
                if generation != 0 {
                    assert_eq!(generation, g);
                }
                generation = g;
                let id = hierarchy.session.unwrap().id;
                if ids.contains(&id) {
                    return false;
                }
                ids.push(id.clone());
                if ids.len() < 4 {
                    bridge
                        .commands
                        .send_at(
                            g,
                            Command::CreateShellSibling {
                                scene_id: hierarchy.scene.unwrap().id,
                                source_session_id: id,
                                parent_session_id: None,
                            },
                        )
                        .unwrap();
                }
                return true;
            }
            false
        })?;
    }
    let pid = bridge.runtime_pid();
    assert!(pid > 0);
    let counts = |i: usize| {
        let key: String = ids[i].bytes().map(|b| format!("{b:02x}")).collect();
        fs::read_to_string(home.join(format!("data/conversation-modes/{key}.fake.counts")))
            .unwrap_or_default()
    };
    let mut cx = TestAppContext::single();
    let mut wiring = ConversationWiring::default();
    let mut views = vec![];
    for (id, agent) in ids.iter().zip(AGENTS) {
        wiring.update_mode(id, ConversationMode::Conversation);
        views.push(cx.update(|cx| {
            wiring.mount(
                &bridge.commands,
                generation,
                id,
                Some(ProviderProfile::for_provider(agent).unwrap()),
                resolve_builtin_skin(AppTheme::Light, 0),
                cx,
            )
        }));
    }
    let window = cx.add_window(|_, _| Board(views.clone()));
    let mut ui = VisualTestContext::from_window(window.into(), &cx);
    ui.simulate_resize(size(px(WIDTH * 4.), px(920.)));
    let mut old_directory = None;
    let mut sessions: [Option<String>; 4] = Default::default();
    let mut approvals = Vec::new();
    let mut seen: [Seen; 4] = Default::default();
    let mut pump = |done: fn(&[Seen; 4]) -> bool| -> Result<()> {
        let result = next(&bridge, |event| {
            let BridgeEvent::Runtime {
                generation: g,
                event: Event::Conversation { card_id, update },
            } = event
            else {
                return false;
            };
            assert_eq!(g, generation);
            let i = ids.iter().position(|v| *v == card_id).unwrap();
            let s = &mut seen[i];
            if let ConversationUpdate::Envelope(e) = &update {
                assert_eq!(e.meta.card_id, card_id);
                assert_eq!(e.meta.provider, AGENTS[i]);
                if matches!(e.event, ConversationEvent::Ready) {
                    sessions[i] = Some(e.meta.session_id.clone());
                }
            }
            match &update {
                ConversationUpdate::SwitchFailed(e) => panic!("switch {i} {e:?}"),
                ConversationUpdate::Mode(ConversationMode::Conversation) => s.mode = true,
                ConversationUpdate::State(EngineState::Ready { idle: true, .. }) => s.ready = true,
                ConversationUpdate::Composer(ComposerUpdate::Discovery {
                    snapshot: matou_native_runtime::protocol::Discovery::Ready(items),
                    scope,
                    sequence,
                }) => {
                    if items.iter().filter(|x| x.name == "review").count() > 1 {
                        s.ambiguous = true;
                    }
                    if items.iter().any(|x| x.name == "new") {
                        assert_eq!(i, 3);
                        old_directory = Some((*scope, *sequence, items.clone()));
                        s.discovery = true;
                    } else if s.discovery && items.is_empty() {
                        s.withdrawn = true;
                    }
                }
                ConversationUpdate::Composer(ComposerUpdate::Catalog {
                    models: Some(_),
                    provider,
                    ..
                }) => {
                    assert_eq!(*provider, AGENTS[i]);
                    s.models = true;
                }
                ConversationUpdate::DraftEdited {
                    accepted: true,
                    draft,
                    ..
                } if draft.text == "/review" => s.review = true,
                ConversationUpdate::DraftEdited {
                    accepted: true,
                    draft,
                    ..
                } if draft.text == ["alpha", "hello", "delta", "gamma"][i] => s.edits += 1,
                ConversationUpdate::Composer(ComposerUpdate::Result { .. }) => s.results += 1,
                ConversationUpdate::Envelope(e)
                    if matches!(e.event, ConversationEvent::TurnEnded { .. }) =>
                {
                    s.ended = true
                }
                ConversationUpdate::Envelope(e)
                    if matches!(e.event, ConversationEvent::ApprovalRequested { .. }) =>
                {
                    if let ConversationEvent::ApprovalRequested { request_id, .. } = &e.event {
                        approvals.push((i, request_id.clone()));
                    }
                    s.approval = true;
                }
                ConversationUpdate::Draft(d) if d.text.is_empty() && s.edits > 0 => {
                    s.cleared = true
                }
                ConversationUpdate::Receipt(r) => {
                    s.receipt = r.accepted;
                    s.failed = !r.accepted;
                }
                ConversationUpdate::Error { code, .. } => panic!("error {i} {code}"),
                _ => {}
            }
            cx.update(|cx| wiring.apply(&card_id, update, cx));
            done(&seen)
        });
        if result.is_err() {
            eprintln!("timeout {seen:?}");
            for i in 0..4 {
                eprintln!("{} {}", i, counts(i));
            }
        }
        result
    };
    pump(|s| s.iter().all(|x| x.mode && x.ready) && s[0].models && s[1].models && s[3].discovery)?;
    eprintln!("four ready");
    let drafts = ["alpha", "hello", "delta", "gamma"];
    let check = |ui: &mut VisualTestContext, focus: usize, expected: [&str; 4]| {
        ui.update(|w, cx| {
            for (i, v) in views.iter().enumerate() {
                let v = v.read(cx);
                assert_eq!(v.input.focus.is_focused(w), focus == i, "focus {i}");
                assert_eq!(
                    v.input.draft.read(cx).text.as_str(),
                    expected[i],
                    "draft {i}"
                );
            }
        })
    };
    let mut prior = None;
    if unseeded {
        for i in 0..3 {
            hit(&mut ui, i, "conversation-draft-area");
            ui.simulate_input(drafts[i]);
        }
        pump(|s| s[..3].iter().all(|x| x.edits > 0))?;
        prior = Some(ui.update(|_, cx| views[1].read(cx).input.authority.clone().unwrap()));
        hit(&mut ui, 1, "conversation-send");
        pump(|s| s[1].receipt && s[1].cleared)?;
        // Leave the editor and send receipts queued on the old bridge.
        hit(&mut ui, 3, "conversation-draft-area");
        ui.simulate_input("g");
        hit(&mut ui, 0, "conversation-draft-area");
        hit(&mut ui, 0, "conversation-send");
        let deadline = Instant::now() + LIMIT;
        while !counts(0).contains("body0") {
            ensure!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(3));
        }
        ui.update(|_, cx| assert!(views[0].read(cx).input.awaiting_receipt()));
        check(&mut ui, 0, ["alpha", "", "delta", "g"]);
    } else {
        hit(&mut ui, 0, "conversation-draft-area");
        ui.simulate_input("/review");
        ui.simulate_keystrokes("escape");
        pump(|s| s[0].review && s[0].ambiguous)?;
        hit(&mut ui, 0, "conversation-send");
        ui.update(|_, cx| {
            let msg = views[0]
                .read(cx)
                .composer
                .feedback
                .as_deref()
                .unwrap_or_default();
            assert!(msg.contains("同名") || msg.contains("Ambiguous"));
        });
        ui.simulate_keystrokes(
            "backspace backspace backspace backspace backspace backspace backspace",
        );
        for (i, text) in drafts.iter().enumerate() {
            assert!(!counts(i).is_empty(), "missing init {i}");
            hit(&mut ui, i, "conversation-draft-area");
            ui.simulate_input(text);
            draw(&mut ui);
            hit(&mut ui, i, "composer-plus");
            ui.simulate_keystrokes("escape");
            draw(&mut ui);
            check(
                &mut ui,
                i,
                std::array::from_fn(|n| if n <= i { drafts[n] } else { "" }),
            );
        }
        pump(|s| s.iter().all(|x| x.edits > 0))?;
        for (i, row, done) in [
            (0, "composer-row-3", 0),
            (0, "composer-row-1", 1),
            (1, "composer-row-1", 2),
            (1, "composer-row-3", 3),
        ] {
            hit(&mut ui, i, "composer-current-model");
            hit(&mut ui, i, row);
            pump(match done {
                0 => |s| s[0].results == 1,
                1 => |s| s[0].results == 2,
                2 => |s| s[1].results == 1,
                _ => |s| s[1].results == 2,
            })?;
            check(&mut ui, i, drafts);
            ui.update(|_, cx| {
                let msg = views[i].read(cx).composer.feedback.as_deref().unwrap();
                assert!(msg.contains("applied") || msg.contains("已生效"));
            });
        }
        eprintln!("settings applied");
        hit(&mut ui, 2, "conversation-send");
        pump(|s| s[2].failed)?;
        hit(&mut ui, 0, "conversation-send");
        hit(&mut ui, 0, "conversation-draft-area");
        ui.simulate_input("z");
        draw(&mut ui);
        pump(|s| s[0].approval && s[0].receipt)?;
        draw(&mut ui);
        assert!(
            ui.debug_bounds("conversation-request-actions")
                .unwrap()
                .right()
                <= px(WIDTH)
        );
        hit(&mut ui, 1, "conversation-send");
        hit(&mut ui, 3, "conversation-send");
        pump(|s| s[1].receipt && s[3].approval && s[3].withdrawn)?;
        hit(&mut ui, 3, "conversation-request-option-0");
        pump(|s| s[3].receipt && s[3].ended)?;
        assert_eq!(counts(3).matches("deny").count(), 1, "{}", counts(3));
        assert_eq!(pid, bridge.runtime_pid());
        assert!(!counts(0).contains("control_response"));
        ui.update(|_, cx| assert!(views[0].read(cx).input.draft.read(cx).text.ends_with('z')));
    }
    drop(pump);
    if !unseeded {
        assert_eq!(approvals.len(), 2);
        assert_eq!(approvals[0].1, approvals[1].1);
        assert_eq!(counts(0).matches("set_model").count(), 1);
        assert_eq!(counts(0).matches("apply_flag_settings").count(), 1);
        assert_eq!(counts(1).matches("thread/settings/update").count(), 2);
    }
    let (scope, sequence, items) = old_directory.unwrap();
    let stale = || {
        ConversationUpdate::Composer(ComposerUpdate::Discovery {
            scope,
            sequence,
            snapshot: matou_native_runtime::protocol::Discovery::Ready(items.clone()),
        })
    };
    if !unseeded {
        cx.update(|cx| wiring.apply(&ids[3], stale(), cx));
        hit(&mut ui, 3, "conversation-draft-area");
        ui.simulate_input("/new");
        ui.simulate_keystrokes("escape");
        next(&bridge, |event| {
            if let BridgeEvent::Runtime {
                generation: g,
                event: Event::Conversation { card_id, update },
            } = event
            {
                assert_eq!(g, generation);
                let done = card_id == ids[3]
                    && matches!(&update,ConversationUpdate::DraftEdited{accepted:true,draft,..} if draft.text=="/new");
                cx.update(|cx| wiring.apply(&card_id, update, cx));
                return done;
            }
            false
        })?;
        hit(&mut ui, 3, "conversation-send");
        ui.update(|_, cx| {
            let v = views[3].read(cx);
            let msg = v.composer.feedback.as_deref().unwrap_or_default();
            assert!(
                msg.contains("没有找到") || msg.contains("not found"),
                "withdrawn command feedback: {msg}"
            );
            assert_eq!(v.input.draft.read(cx).text, "/new");
        });
    }
    bridge
        .commands
        .shared
        .state
        .lock()
        .unwrap()
        .sender
        .as_ref()
        .unwrap()
        .send(Outgoing::Stop)?;
    // Simulate the old connection dropping the two acknowledgements at
    // the UI boundary. Drive disconnect from the supervisor's actual phase.
    let mut held_edit = false;
    next(&bridge, |event| {
        match event {
            BridgeEvent::Connection {
                generation: g,
                phase: ConnectionPhase::Reconnecting,
            } => {
                assert_eq!(g, generation);
                cx.update(|cx| wiring.disconnect(cx));
                return true;
            }
            BridgeEvent::Runtime {
                generation: g,
                event: Event::Conversation { card_id, update },
            } => {
                assert_eq!(g, generation);
                if unseeded
                    && card_id == ids[3]
                    && matches!(&update, ConversationUpdate::DraftEdited { draft, accepted:true, .. } if draft.text=="g")
                {
                    held_edit = true;
                } else if !unseeded || card_id != ids[0] {
                    cx.update(|cx| wiring.apply(&card_id, update, cx));
                }
            }
            _ => {}
        }
        false
    })?;
    if unseeded {
        assert!(held_edit);
        check(&mut ui, 0, ["alpha", "", "delta", "g"]);
    }
    let (g2, _) = ready(&bridge)?;
    assert!(g2 > generation && bridge.runtime_pid() != pid);
    for id in &ids {
        assert!(
            !bridge
                .commands
                .send_conversation(generation, id, ConversationAction::Inspect)
        );
    }
    if unseeded {
        for file in fs::read_dir(home.join("data/conversation-modes"))? {
            ensure!(file?.path().extension().is_none_or(|ext| ext != "json"));
        }
    }
    let second = bridge.runtime_pid();
    for (id, agent) in ids.iter().zip(AGENTS) {
        cx.update(|cx| {
            wiring.mount(
                &bridge.commands,
                g2,
                id,
                Some(ProviderProfile::for_provider(agent).unwrap()),
                resolve_builtin_skin(AppTheme::Light, 0),
                cx,
            )
        });
        wiring.inspect(
            &bridge.commands,
            g2,
            id,
            ProviderProfile::for_provider(agent).ok(),
        );
    }
    let mut idle = [false; 4];
    let mut restored = [false; 4];
    let mut resumed = [false; 4];
    let mut drafts_back = [false; 4];
    let before = ui.update(|_, cx| {
        views
            .iter()
            .map(|v| v.read(cx).input.draft.read(cx).text.clone())
            .collect::<Vec<_>>()
    });
    next(&bridge, |event| {
        if let BridgeEvent::Runtime {
            generation: g,
            event: Event::Conversation { card_id, update },
        } = event
        {
            if g != g2 {
                return false;
            }
            let i = ids.iter().position(|id| *id == card_id).unwrap();
            if let ConversationUpdate::Envelope(e) = &update
                && matches!(e.event, ConversationEvent::Ready)
            {
                assert_eq!(e.meta.card_id, card_id);
                assert_eq!(e.meta.provider, AGENTS[i]);
                if unseeded {
                    if i == 0 {
                        assert_ne!(sessions[i].as_ref(), Some(&e.meta.session_id));
                    }
                } else {
                    assert!(
                        sessions[i].as_ref() == Some(&e.meta.session_id),
                        "changed session {i}"
                    );
                }
                resumed[i] = true;
            }
            if matches!(
                update,
                ConversationUpdate::State(EngineState::Ready { idle: true, .. })
            ) {
                idle[i] = true;
            }
            if let ConversationUpdate::Draft(d) = &update {
                if unseeded {
                    assert!(d.text.is_empty());
                } else {
                    assert!(d.text == before[i], "changed draft {i}");
                }
                drafts_back[i] = true;
            }
            if let ConversationUpdate::Composer(ComposerUpdate::Catalog {
                provider,
                scope: new_scope,
                ..
            }) = &update
            {
                assert_eq!(*provider, AGENTS[i]);
                assert_ne!(scope, *new_scope);
                restored[i] = true;
            }
            cx.update(|cx| wiring.apply(&card_id, update, cx));
        }
        restored
            .iter()
            .chain(&resumed)
            .chain(&drafts_back)
            .chain(&idle)
            .all(|v| *v)
    })
    .inspect_err(|_| {
        eprintln!("restored {restored:?} resumed {resumed:?} drafts {drafts_back:?}")
    })?;
    if let Some(old) = prior {
        cx.update(|cx| wiring.apply(&ids[1], ConversationUpdate::Draft(old), cx));
        let kept = ui.update(|_, cx| {
            std::array::from_fn::<_, 4, _>(|i| {
                views[i].read(cx).input.draft.read(cx).text == before[i]
            })
        });
        assert_eq!(kept, [true; 4], "unseeded retained by card");
        for i in [0, 2, 3] {
            hit(&mut ui, i, "conversation-send");
        }
        for id in &ids {
            ensure!(
                bridge
                    .commands
                    .send_conversation(g2, id, ConversationAction::Inspect)
            );
        }
        let mut checked = [false; 4];
        next(&bridge, |event| {
            if let BridgeEvent::Runtime {
                generation: g,
                event: Event::Conversation { card_id, update },
            } = event
            {
                assert_eq!(g, g2);
                let i = ids.iter().position(|id| *id == card_id).unwrap();
                if let ConversationUpdate::Draft(d) = &update {
                    assert!(d.text.is_empty());
                    checked[i] = true;
                }
                assert!(!matches!(
                    update,
                    ConversationUpdate::DraftEdited { .. } | ConversationUpdate::Receipt(_)
                ));
                cx.update(|cx| wiring.apply(&card_id, update, cx));
            }
            checked.iter().all(|v| *v)
        })?;
        ui.update(|_, cx| {
            for (i, v) in views.iter().enumerate() {
                assert_eq!(v.read(cx).input.draft.read(cx).text, before[i]);
            }
        });
    } else {
        ui.update(|_, cx| {
            for (i, v) in views.iter().enumerate() {
                assert_eq!(v.read(cx).input.draft.read(cx).text, before[i]);
            }
        });
        cx.update(|cx| wiring.apply(&ids[3], stale(), cx));
        hit(&mut ui, 3, "conversation-send");
        ui.update(|_, cx| {
            let v = views[3].read(cx);
            let msg = v.composer.feedback.as_deref().unwrap_or_default();
            assert!(
                msg.contains("没有找到") || msg.contains("not found"),
                "old catalog after reconnect: {msg}"
            );
        });
    }
    assert_eq!(second, bridge.runtime_pid());
    bridge.shutdown()?;
    assert_eq!(bridge.runtime_pid(), 0);
    let foreign = runtime_command(&options, &locate_runtime_binary()?)
        .env("MATOU_FOURCARDS_RUN", Uuid::new_v4().to_string())
        .stderr(std::process::Stdio::piped())
        .output()?;
    ensure!(
        !foreign.status.success()
            && String::from_utf8_lossy(&foreign.stderr).contains("foreign run")
    );
    for i in 0..4 {
        let log = counts(i);
        let expected = usize::from(!unseeded || i < 2);
        assert_eq!(log.matches("body").count(), expected, "card {i}: {log}");
        assert!((expected == 0 || log.contains(&format!("body{i}"))) && !log.contains("wrong"));
    }
    eprintln!(
        "{}",
        if unseeded {
            "unseeded [1,1,0,0]"
        } else {
            "preset [1,1,1,1]"
        }
    );
    Ok(())
}
