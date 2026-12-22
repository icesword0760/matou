use crate::conversation_view::ConversationView;
use gpui::{Entity, EntityInputHandler};
use matou_native_runtime::protocol::{Key, ModelOptions};

struct Host(Entity<ConversationView>);
impl gpui::Render for Host {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        self.0.clone()
    }
}

struct Card {
    bridge: RuntimeBridge,
    generation: u64,
    id: String,
    view: Entity<ConversationView>,
    log: PathBuf,
    menus: Option<(ModelOptions, ModelOptions)>,
}

impl Card {
    fn start(
        cx: &mut TestAppContext,
        wiring: &mut ConversationWiring,
        provider: ProviderId,
    ) -> Result<Self> {
        let (root, bridge, generation, id) = open()?;
        let encoded: String = id.bytes().map(|b| format!("{b:02x}")).collect();
        let log = root
            .join("data/conversation-modes")
            .join(format!("{encoded}.fake.frames"));
        wiring.update_mode(&id, ConversationMode::Conversation);
        let view = cx.update(|cx| {
            wiring.mount(
                &bridge.commands,
                generation,
                &id,
                Some(ProviderProfile::for_provider(provider).unwrap()),
                resolve_builtin_skin(AppTheme::Light, 0),
                cx,
            )
        });
        let mut card = Self {
            bridge,
            generation,
            id,
            view,
            log,
            menus: None,
        };
        card.wait(cx, wiring, has_settings)?;
        Ok(card)
    }

    fn wait(
        &mut self,
        cx: &mut TestAppContext,
        wiring: &ConversationWiring,
        done: fn(&ConversationUpdate) -> bool,
    ) -> Result<()> {
        next(&self.bridge, |event| {
            if let BridgeEvent::Runtime {
                generation,
                event: Event::Conversation { card_id, update },
            } = event
                && generation == self.generation
                && card_id == self.id
            {
                match &update {
                    ConversationUpdate::Composer(ComposerUpdate::Catalog {
                        models,
                        reasoning,
                        ..
                    }) => self.menus = models.clone().zip(reasoning.clone()),
                    ConversationUpdate::Error { .. } => panic!("runtime rejected"),
                    ConversationUpdate::Composer(ComposerUpdate::Result { outcome, .. }) => {
                        assert!(matches!(outcome, OperationOutcome::Applied))
                    }
                    _ => {}
                }
                let stop = done(&update);
                cx.update(|cx| wiring.apply(&self.id, update, cx));
                return stop;
            }
            false
        })
    }

    fn values(&self) -> (String, String) {
        let (m, r) = self.menus.as_ref().unwrap();
        (m.current.clone(), r.current.clone())
    }

    fn check_display(&self, ui: &mut VisualTestContext) {
        let (model, level) = self.values();
        ui.update(|w, cx| {
            w.draw(cx).clear();
            let v = self.view.read(cx);
            let label = v.offline_display().unwrap();
            assert!(
                label == format!("{model} · {level}")
                    || (level.is_empty()
                        && ["未指定", "Not set"]
                            .iter()
                            .any(|l| label == format!("{model} · {l}")))
            );
        });
        assert!(ui.debug_bounds("composer-current-model").is_some());
    }

    fn rows(&self, ui: &mut VisualTestContext) -> Vec<Key> {
        ui.update(|_, cx| self.view.read(cx).offline_rows(cx))
    }

    fn counts(&self) -> String {
        let counts = fs::read_to_string(&self.log).unwrap();
        assert_eq!(counts.lines().filter(|s| *s == "empty").count(), 1);
        assert!(!counts.contains("blocked") && !counts.contains("closed"));
        counts
    }
}

fn has_settings(u: &ConversationUpdate) -> bool {
    matches!(
        u,
        ConversationUpdate::Composer(ComposerUpdate::Catalog {
            models: Some(_),
            reasoning: Some(_),
            ..
        })
    )
}

fn click(ui: &mut VisualTestContext, id: &'static str) {
    ui.update(|w, cx| w.draw(cx).clear());
    let center = ui.debug_bounds(id).expect("visible selector").center();
    ui.simulate_click(center, Modifiers::none());
}

fn row(ui: &mut VisualTestContext, rows: &[Key], target: &Key) {
    let index = rows.iter().position(|k| k == target).unwrap();
    // Scroll via the menu's own keyboard navigation before the pointer click.
    for _ in 0..index {
        ui.simulate_keystrokes("down");
    }
    click(
        ui,
        Box::leak(format!("composer-row-{index}").into_boxed_str()),
    );
}

#[test]
#[ignore = "macOS private offline settings runner only"]
fn installed_settings_from_desktop() -> Result<()> {
    for key in [
        "MATOU_DISABLE_LIVE_EGRESS",
        "MATOU_CONVERSATION_FIXTURES",
        "MATOU_TEST_COMPOSER_CLI",
        "MATOU_COMPOSER_V1",
        "MATOU_OFFLINE_SETTINGS",
    ] {
        ensure!(
            std::env::var(key).as_deref() == Ok("1"),
            "missing isolation flag"
        );
    }
    let root = PathBuf::from(std::env::var_os("HOME").unwrap());
    ensure!(
        root.parent() == Some(std::path::Path::new("/private/tmp"))
            && root
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("ms.")
            && root.canonicalize()? == root
            && root.join("verified").is_file()
            && std::env::temp_dir().canonicalize()? == root
            && std::env::split_paths(&std::env::var_os("PATH").unwrap()).next()
                == Some(root.clone())
    );
    let provider = match std::env::var("MATOU_TEST_PRIMARY_MODEL")?.as_str() {
        "claude" => ProviderId::Claude,
        "codex" => ProviderId::Codex,
        _ => bail!("provider"),
    };
    // Control: same relay and launch contract, no GPUI, bridge or worker.
    if provider == ProviderId::Codex && root.join("direct").is_file() {
        use matou_native_runtime::conversation::{
            Adapter, StartSpec,
            codex::{CodexAdapter, CodexLaunch},
        };
        let run = root.join("matou-supervisor-direct");
        let cwd = run.join("workspace");
        let logs = run.join("data/conversation-modes");
        fs::create_dir_all(&logs)?;
        fs::create_dir(&cwd)?;
        let spec = StartSpec {
            provider,
            card_id: "isolated".into(),
            generation: 1,
            cwd,
        };
        let launch = CodexLaunch {
            executable: root.join("node"),
            args: vec!["/codex/fake-codex.cjs".into()],
            env: [(
                "MATOU_CODEX_LOG".into(),
                logs.join("direct.fake.frames").into_os_string(),
            )]
            .into(),
            inherit_env: false,
            ..Default::default()
        };
        let mut adapter = CodexAdapter::new(launch, spec.clone());
        ensure!(adapter.start(spec).is_ok(), "direct start rejected");
        ensure!(
            adapter.refresh_model_options().is_ok(),
            "direct settings unavailable"
        );
        eprintln!("DIRECT ready");
        return Ok(());
    }
    let mut cx = TestAppContext::single();
    let mut wiring = ConversationWiring::default();
    let mut a = Card::start(&mut cx, &mut wiring, provider)?;
    let mut b = Card::start(&mut cx, &mut wiring, provider)?;
    assert!(a.id != b.id && a.log != b.log);
    let baseline = b.values();
    assert!(a.values() == baseline);
    let untouched = b.counts();
    let host = cx.add_window(|_, _| Host(a.view.clone()));
    let mut ui = VisualTestContext::from_window(host.into(), &cx);
    ui.simulate_resize(size(px(520.), px(920.)));
    a.check_display(&mut ui);
    ui.update(|w, cx| {
        a.view.update(cx, |v, cx| {
            w.focus(&v.input.focus);
            v.input
                .draft
                .update(cx, |e, cx| e.replace_text_in_range(None, "draft", w, cx));
            crate::conversation_input::sync_editor(v, cx);
        })
    });
    a.wait(&mut cx, &wiring, |u| {
        matches!(u, ConversationUpdate::DraftEdited { accepted: true, .. })
    })?;
    let initial = a.counts();
    click(&mut ui, "composer-plus");
    let choices = a.rows(&mut ui);
    row(
        &mut ui,
        &choices,
        choices.iter().find(|k| k.id == "model").unwrap(),
    );
    assert!(a.rows(&mut ui).iter().any(|k| k.id == "model-value"));
    ui.simulate_keystrokes("escape");
    click(&mut ui, "composer-current-model");
    ui.simulate_keystrokes("escape");
    assert!(initial == a.counts());
    let mut changed = false;
    for model in [provider == ProviderId::Codex, provider != ProviderId::Codex] {
        click(&mut ui, "composer-current-model");
        let rows = a.rows(&mut ui);
        let (m, r) = a.menus.clone().unwrap();
        let old = rows
            .iter()
            .find(|k| k.id == "effort-value" && k.version != r.current)
            .unwrap()
            .clone();
        let target = if model {
            rows.iter()
                .find(|k| k.id == "model-value" && k.version != m.current)
                .unwrap()
        } else {
            &old
        };
        row(&mut ui, &rows, target);
        a.wait(&mut cx, &wiring, |u| {
            matches!(
                u,
                ConversationUpdate::Composer(ComposerUpdate::Result { .. })
            )
        })?;
        if a.menus.is_none() {
            a.wait(&mut cx, &wiring, has_settings)?;
        }
        let (new_m, new_r) = a.menus.as_ref().unwrap();
        assert!(if model {
            new_m.current == target.version
        } else {
            new_r.current == target.version && new_m.current == m.current
        });
        a.check_display(&mut ui);
        ui.update(|w, cx| {
            let v = a.view.read(cx);
            assert!(v.input.focus.is_focused(w) && v.input.draft.read(cx).text.as_str() == "draft");
        });
        if model {
            changed = r.values != new_r.values;
            assert!(new_r.source != r.source);
            let before = a.counts();
            click(&mut ui, "composer-current-model");
            assert!(
                a.rows(&mut ui)
                    .iter()
                    .filter(|k| k.id == "effort-value")
                    .map(|k| &k.version)
                    .eq(new_r.values.iter())
            );
            ui.update(|w, cx| {
                a.view
                    .update(cx, |v, cx| v.offline_delayed_choice(old, w, cx))
            });
            ui.simulate_keystrokes("escape");
            assert!(before == a.counts());
        }
    }
    host.update(&mut cx, |h, _, cx| {
        h.0 = b.view.clone();
        cx.notify();
    })?;
    b.check_display(&mut ui);
    assert!(b.values() == baseline && b.counts() == untouched);
    host.update(&mut cx, |h, _, cx| {
        h.0 = a.view.clone();
        cx.notify();
    })?;
    a.check_display(&mut ui);
    let counts = a.counts();
    let count = |name: &str| counts.lines().filter(|s| *s == name).count();
    assert_eq!(count("initialize"), 1);
    if provider == ProviderId::Claude {
        assert_eq!((count("apply_flag_settings"), count("set_model")), (1, 1));
        assert!(count("get_settings") >= 3);
        assert_eq!(count("get_settings"), count("applied"));
    } else {
        assert_eq!(
            (count("thread/start"), count("thread/settings/update")),
            (1, 2)
        );
        assert!(count("thread/read") >= 3);
        assert_eq!(count("thread/read"), count("same-thread"));
    }
    fs::write(a.log.with_extension("closing"), b"")?;
    a.bridge.shutdown()?;
    fs::write(b.log.with_extension("closing"), b"")?;
    b.bridge.shutdown()?;
    let mut fresh = Card::start(&mut cx, &mut wiring, provider)?;
    assert!(fresh.values() == baseline);
    fs::write(fresh.log.with_extension("closing"), b"")?;
    fresh.bridge.shutdown()?;
    eprintln!(
        "OFFLINE applied=2 cancel_writes=0 changed_levels={changed} unset={} reads={} cards=3",
        baseline.1.is_empty(),
        count("get_settings") + count("thread/read")
    );
    Ok(())
}
