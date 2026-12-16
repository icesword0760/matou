// Offline only. Run separately with the opt-ins documented in acceptance.
use super::*;
use crate::{
    conversation_wiring::{ConversationMode, ConversationWiring, RuntimeSender},
    skin_engine::resolve_builtin_skin,
    theme_tokens::AppTheme,
};
use gpui::{Modifiers, TestAppContext, VisualTestContext, prelude::*, px, size};
use matou_native_runtime::{
    conversation::{ProviderId, provider::ProviderProfile},
    protocol::{ComposerUpdate, ConversationAction, ConversationUpdate, OperationOutcome},
};

#[test]
#[ignore = "requires an isolated runtime binary and offline CLI"]
fn composer_menu_to_private_runtime() -> Result<()> {
    for key in [
        "MATOU_DISABLE_LIVE_EGRESS",
        "MATOU_CONVERSATION_FIXTURES",
        "MATOU_TEST_COMPOSER_CLI",
        "MATOU_COMPOSER_V1",
    ] {
        ensure!(
            std::env::var(key).as_deref() == Ok("1"),
            "missing isolation flag {key}"
        );
    }
    let primary = std::env::var("MATOU_TEST_PRIMARY_MODEL").ok();
    let acp = std::env::var("MATOU_TEST_ACP_MODEL").ok();
    let (root, mut bridge, generation, card) = open()?;
    let mut cx = TestAppContext::single();
    let mut wiring = ConversationWiring::default();
    wiring.update_mode(&card, ConversationMode::Conversation);
    let view = cx.update(|cx| {
        wiring.mount(
            &bridge.commands,
            generation,
            &card,
            // Match the shell card mounted by the workspace, without supplying
            // the expected provider from the test itself.
            (primary.as_deref() != Some("codex")).then(|| {
                ProviderProfile::for_provider(if primary.as_deref() == Some("dsh") {
                    ProviderId::Dsh
                } else if primary.as_deref() == Some("claude") {
                    ProviderId::Claude
                } else if acp.is_some() {
                    ProviderId::Antigravity
                } else {
                    ProviderId::Codex
                })
                .unwrap()
            }),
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
    let mut visual = VisualTestContext::from_window(host.into(), &cx);
    visual.simulate_resize(size(px(360.), px(480.)));
    let receipt = std::cell::Cell::new(false);
    let completed = std::cell::Cell::new(false);
    let idle = |u: &ConversationUpdate| {
        matches!(
            u,
            ConversationUpdate::State(matou_native_runtime::conversation::EngineState::Ready {
                idle: true,
                ..
            })
        )
    };
    let returned_idle = std::cell::Cell::new(false);
    let target = std::cell::RefCell::new(None);
    let active = std::cell::Cell::new(false);
    let catalog = std::cell::RefCell::new(None);
    let levels = std::cell::RefCell::new(None);
    let immediate = std::env::var_os("MATOU_TEST_IMMEDIATE").is_some();
    let hold = std::cell::Cell::new(false);
    let delayed_send = std::cell::RefCell::new(Vec::new());
    let mut receive = |done: fn(&ConversationUpdate) -> bool| {
        next(&bridge, |event| {
            if let BridgeEvent::Runtime {
                generation: g,
                event: Event::Conversation { card_id, update },
            } = event
                && g == generation
                && card_id == card
            {
                if let ConversationUpdate::Error { code, .. } = &update {
                    panic!("runtime error {code}");
                }
                if hold.get()
                    && matches!(
                        &update,
                        ConversationUpdate::Draft(_) | ConversationUpdate::Receipt(_)
                    )
                {
                    delayed_send.borrow_mut().push(update);
                    return false;
                }
                match &update {
                    ConversationUpdate::Receipt(r) => receipt.set(r.accepted),
                    ConversationUpdate::Envelope(e)
                        if matches!(
                            e.event,
                            matou_native_runtime::conversation::ConversationEvent::TurnEnded { .. }
                        ) =>
                    {
                        completed.set(true)
                    }
                    ConversationUpdate::Composer(ComposerUpdate::Catalog {
                        turn,
                        scope,
                        revision,
                        models,
                        reasoning,
                        ..
                    }) => {
                        levels.replace(reasoning.clone());
                        if let Some(m) = models {
                            catalog.replace(Some((*scope, *revision, m.clone())));
                        }
                        if let Some(t) = turn {
                            target.replace(Some((*scope, *revision, t.clone())));
                        }
                        active.set(turn.is_some())
                    }
                    _ => {}
                }
                if completed.get() && idle(&update) {
                    returned_idle.set(true);
                }
                let stop = done(&update);
                cx.update(|cx| wiring.apply(&card, update, cx));
                return stop;
            }
            false
        })
    };
    let type_text = |visual: &mut VisualTestContext, text: &str| {
        use gpui::EntityInputHandler;
        visual.update(|window, cx| {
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
    };
    let click = |visual: &mut VisualTestContext, id: &'static str| {
        visual.update(|w, cx| w.draw(cx).clear());
        let center = visual
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"))
            .center();
        visual.simulate_click(center, Modifiers::none());
    };
    if std::env::var_os("MATOU_TEST_DISCOVERY").is_some() {
        use matou_native_runtime::protocol::Discovery;
        let mode = primary.as_deref().or(acp.as_deref()).unwrap();
        let encoded: String = card.bytes().map(|b| format!("{b:02x}")).collect();
        let log = root
            .join("data/conversation-modes")
            .join(format!("{encoded}.fake.frames"));
        let frames = || std::fs::read_to_string(&log).unwrap_or_default();
        visual.simulate_resize(size(px(520.), px(920.)));
        let rejected =
            |visual: &mut VisualTestContext, text: &str, zh: &str, en: &str| -> Result<()> {
                type_text(visual, text);
                receive(|u| matches!(u, ConversationUpdate::DraftEdited { accepted: true, .. }))?;
                visual.simulate_keystrokes("escape");
                click(visual, "conversation-send");
                visual.update(|_, cx| {
                    let v = view.read(cx);
                    assert_eq!(v.input.draft.read(cx).text.as_str(), text);
                    let reason = v.composer.feedback.as_deref().unwrap_or("");
                    assert!(
                        reason.contains(zh) || reason.contains(en),
                        "{text}: {reason}"
                    );
                });
                Ok(())
            };
        match mode {
            "catalog" => {
                receive(|u| {
                    matches!(
                        u,
                        ConversationUpdate::Composer(ComposerUpdate::Discovery {
                            snapshot: Discovery::Failed,
                            ..
                        })
                    )
                })?;
                assert_eq!(frames().matches("skills/list").count(), 2);
                visual.update(|w, cx| {
                    view.update(cx, |v, cx| {
                        use gpui::EntityInputHandler;
                        w.focus(&v.input.focus);
                        v.input
                            .draft
                            .update(cx, |e, cx| e.replace_text_in_range(None, "$", w, cx));
                    })
                });
                receive(|u| matches!(u, ConversationUpdate::DraftEdited { accepted: true, .. }))?;
                click(&mut visual, "composer-empty");
                receive(|u| {
                    if let ConversationUpdate::Composer(ComposerUpdate::Discovery {
                        snapshot: Discovery::Ready(items),
                        ..
                    }) = u
                    {
                        assert_eq!(
                            items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
                            ["review", "review", "审查", "model"]
                        );
                        return true;
                    }
                    false
                })?;
                rejected(&mut visual, "$review", "同名", "Ambiguous")?;
                rejected(&mut visual, "$审查", "未接入", "Unavailable")?;
                rejected(&mut visual, "$model", "未接入", "Unavailable")?;
                rejected(&mut visual, "/review", "没有找到", "not found")?;
                rejected(&mut visual, "/compact extra", "无参", "no arguments")?;
                rejected(&mut visual, "$revoked", "没有找到", "not found")?;
                assert_eq!(frames().matches("skills/list").count(), 3);
                assert_eq!(frames().matches("model/list").count(), 1);
                assert!(levels.borrow().is_some());
            }
            "slow" => {
                receive(|u| {
                    matches!(
                        u,
                        ConversationUpdate::Composer(ComposerUpdate::Discovery {
                            snapshot: Discovery::Loading,
                            ..
                        })
                    )
                })?;
                type_text(&mut visual, "echo $PATH a@b.test /usr/bin");
                receive(|u| matches!(u, ConversationUpdate::DraftEdited { accepted: true, .. }))?;
                click(&mut visual, "conversation-send");
                receive(|u| matches!(u,ConversationUpdate::Receipt(r) if r.accepted))?;
                assert_eq!(frames().matches("skills/list").count(), 1);
                assert_eq!(frames().matches("turn/start").count(), 1);
                assert!(frames().contains("echo $PATH a@b.test /usr/bin"));
                if !completed.get() {
                    receive(
                        |u| matches!(u,ConversationUpdate::Envelope(e) if matches!(e.event,matou_native_runtime::conversation::ConversationEvent::TurnEnded{..})),
                    )?;
                }
                type_text(&mut visual, "unsent draft");
                receive(|u| matches!(u, ConversationUpdate::DraftEdited { accepted: true, .. }))?;
                let before = frames();
                let writes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                visual.update(|_, cx| {
                    view.update(cx, |v, _| {
                        let sink = writes.clone();
                        v.composer.clipboard = Some(Box::new(move |s| {
                            sink.borrow_mut().push(s.to_owned());
                            true
                        }));
                    })
                });
                click(&mut visual, "composer-plus");
                click(&mut visual, "composer-row-2");
                assert_eq!(*writes.borrow(), ["visible body"]);
                visual.update(|w, cx| {
                    let v = view.read(cx);
                    assert!(v.input.focus.is_focused(w));
                    assert_eq!(v.input.draft.read(cx).text, "unsent draft");
                });
                assert_eq!(before, frames());
                return bridge.shutdown();
            }
            "dsh" => {
                receive(|u| {
                    matches!(
                        u,
                        ConversationUpdate::Composer(ComposerUpdate::Discovery {
                            snapshot: Discovery::Unsupported,
                            ..
                        })
                    )
                })?;
                rejected(&mut visual, "/goal", "没有找到", "not found")?;
                assert!(frames().contains("initialize"));
            }
            "claude" => {
                receive(
                    |u| matches!(u,ConversationUpdate::Composer(ComposerUpdate::Discovery{snapshot:Discovery::Ready(items),..}) if items.iter().any(|i|i.name=="plugin:review")),
                )?;
                rejected(&mut visual, "/plugin:review", "未接入", "Unavailable")?;
                rejected(&mut visual, "/plugin:review/sub", "未接入", "Unavailable")?;
                rejected(&mut visual, "/review", "同名", "Ambiguous")?;
                rejected(&mut visual, "/copy", "没有找到", "not found")?;
            }
            "replace" => {
                receive(
                    |u| matches!(u,ConversationUpdate::Composer(ComposerUpdate::Discovery{snapshot:Discovery::Ready(items),..}) if items.len()==1 && items[0].name=="new"),
                )?;
                rejected(&mut visual, "/old", "没有找到", "not found")?;
                rejected(&mut visual, "/new", "未接入", "Unavailable")?;
                rejected(&mut visual, "/private", "没有找到", "not found")?;
                assert!(!frames().contains("session/prompt"));
                // Two private children use the same provider session ID and command
                // spelling. Hold actual snapshots from the other workspace in flight.
                let (other_root, mut other, g, id) = open()?;
                assert_ne!(root, other_root);
                let mut delayed = Vec::new();
                for _ in 0..4 {
                    ensure!(
                        other
                            .commands
                            .send_conversation(g, &id, ConversationAction::Inspect)
                    );
                    next(&other, |e| {
                        if let BridgeEvent::Runtime {
                            generation,
                            event:
                                Event::Conversation {
                                    card_id,
                                    update:
                                        ConversationUpdate::Composer(
                                            update @ ComposerUpdate::Discovery { .. },
                                        ),
                                },
                        } = e
                            && generation == g
                            && card_id == id
                            && matches!(&update,ComposerUpdate::Discovery{snapshot:Discovery::Ready(items),..} if items.iter().any(|i|i.name=="new"))
                        {
                            delayed.push(update);
                            return true;
                        }
                        false
                    })?;
                }
                other.shutdown()?;
                type_text(&mut visual, "ordinary message");
                receive(|u| matches!(u, ConversationUpdate::DraftEdited { accepted: true, .. }))?;
                // The provider notification and the worker receipt race. Gate
                // only delivery to GPUI, never typing or the real child.
                hold.set(immediate);
                click(&mut visual, "conversation-send");
                receive(
                    |u| matches!(u,ConversationUpdate::Composer(ComposerUpdate::Discovery{snapshot:Discovery::Ready(items),..}) if items.is_empty()),
                )?;
                hold.set(false);
                if immediate {
                    assert!(!receipt.get());
                    type_text(&mut visual, "下一条");
                    for update in delayed_send.take() {
                        if let ConversationUpdate::Receipt(r) = &update {
                            receipt.set(r.accepted);
                        }
                        cx.update(|cx| wiring.apply(&card, update, cx));
                    }
                    receive(
                        |u| matches!(u, ConversationUpdate::DraftEdited { accepted: true, draft, .. } if draft.text == "下一条"),
                    )?;
                }
                if !receipt.get() {
                    receive(|u| matches!(u,ConversationUpdate::Receipt(r) if r.accepted))?;
                }
                for late in delayed.into_iter().rev() {
                    cx.update(|cx| wiring.apply(&card, ConversationUpdate::Composer(late), cx));
                }
                if immediate {
                    let before = frames();
                    assert_eq!(before.matches("session/prompt").count(), 1);
                    assert!(before.contains("ordinary message") && !before.contains("下一条"));
                    if !completed.get() {
                        receive(
                            |u| matches!(u, ConversationUpdate::Envelope(e) if matches!(e.event, matou_native_runtime::conversation::ConversationEvent::TurnEnded { .. })),
                        )?;
                    }
                    if !returned_idle.get() {
                        receive(idle).context("first turn idle")?;
                    }
                    // ACP cannot steer. The idle state and the removal of
                    // the previous turn target are separate pipe events.
                    if active.get() {
                        receive(|u| {
                            matches!(
                                u,
                                ConversationUpdate::Composer(ComposerUpdate::Catalog {
                                    turn: None,
                                    ..
                                })
                            )
                        })
                        .context("first target retired")?;
                    }
                    completed.set(false);
                    visual.update(|_, cx| {
                        let v = view.read(cx);
                        assert_eq!(v.input.draft.read(cx).text, "下一条");
                        assert!(v.composer_can_send());
                    });
                    click(&mut visual, "conversation-send");
                    receive(|u| matches!(u, ConversationUpdate::Receipt(r) if r.accepted))
                        .context("second submit")?;
                    if !completed.get() {
                        receive(
                            |u| matches!(u, ConversationUpdate::Envelope(e) if matches!(e.event, matou_native_runtime::conversation::ConversationEvent::TurnEnded { .. })),
                        ).context("second turn complete")?;
                    }
                    let wire = frames();
                    assert_eq!(wire.matches("session/prompt").count(), 2);
                    assert_eq!(wire.matches("下一条").count(), 1);
                    return bridge.shutdown();
                }
                rejected(&mut visual, "/new", "没有找到", "not found")?;
                let wire = frames();
                assert_eq!(wire.matches("session/prompt").count(), 1);
                assert!(
                    wire.contains("ordinary message")
                        && !wire.contains("/new")
                        && !wire.contains("/private")
                );
                return bridge.shutdown();
            }
            _ => panic!("unknown fixture"),
        }
        let wire = frames();
        for forbidden in [
            "turn/start",
            "thread/compact/start",
            "thread/settings/update",
            "session/prompt",
            "session/query",
            "\"type\":\"user\"",
        ] {
            assert!(!wire.contains(forbidden), "{forbidden}");
        }
        return bridge.shutdown();
    }
    if let Some(mode) = primary {
        let claude = mode == "claude";
        visual.simulate_resize(size(px(520.), px(920.)));
        let encoded: String = card.bytes().map(|b| format!("{b:02x}")).collect();
        let log = root
            .join("data/conversation-modes")
            .join(format!("{encoded}.fake.frames"));
        let frames = || std::fs::read_to_string(&log).unwrap();
        #[cfg(target_os = "macos")]
        if mode == "codex" && std::env::var_os("MATOU_TEST_UNLISTED_MODEL").is_some() {
            receive(|u| matches!(u, ConversationUpdate::Composer(ComposerUpdate::Catalog {
                models: Some(m), reasoning: None, ..
            }) if m.current == "deepseek-chat" && m.values == ["deepseek-chat"]))?;
            visual.update(|w, cx| {
                w.draw(cx).clear();
                let v = view.read(cx);
                assert_eq!(v.offline_display(), Some("deepseek-chat"));
                assert!(v.composer_can_send());
            });
            // The model button is rendered only for a ready catalog.
            click(&mut visual, "composer-current-model");
            visual.update(|_, cx| assert_eq!(view.read(cx).offline_rows(cx).len(), 1));
            visual.simulate_keystrokes("escape");
            type_text(&mut visual, "hello");
            receive(|u| matches!(u, ConversationUpdate::DraftEdited { accepted: true, .. }))?;
            click(&mut visual, "conversation-send");
            receive(|u| matches!(u, ConversationUpdate::Envelope(e)
                if matches!(e.event, matou_native_runtime::conversation::ConversationEvent::TurnEnded {
                    reason: matou_native_runtime::conversation::TurnEndReason::Completed, ..
                })))?;
            let wire = frames();
            assert_eq!(wire.matches("turn/start").count(), 1);
            assert!(!wire.contains("thread/settings/update"));
            println!("ready: deepseek-chat only, one turn/start, completed without model switch");
            return bridge.shutdown();
        }
        receive(|u| {
            matches!(
                u,
                ConversationUpdate::Composer(ComposerUpdate::Catalog {
                    models: Some(_),
                    reasoning: Some(_),
                    ..
                })
            )
        })?;
        if mode == "codex" {
            visual.update(|w, cx| w.draw(cx).clear());
            for id in ["composer-plus", "composer-current-model", "conversation-send", "conversation-placeholder"] {
                println!("{id} {:?}", visual.debug_bounds(id).expect(id));
            }
            visual.update(|_, cx| {
                let v = view.read(cx);
                println!("placeholder={}", v.composer_placeholder());
            });
            println!("permission {:?}", visual.debug_bounds("composer-current-permission"));
        }
        #[cfg(target_os = "macos")]
        if (claude || mode == "codex") && std::env::var("MATOU_TEST_NEXT_SETTING").as_deref() == Ok("1") {
            let (initial, selected, effort, write, read) = if claude {
                ("first-id", "second-id", "low", "set_model", "get_settings")
            } else {
                ("fake-model", "other", "medium", "thread/settings/update", "thread/read")
            };
            let status = claude && std::env::var_os("MATOU_TEST_CLAUDE_STATUS").is_some();
            let approval = status && std::env::var("MATOU_TEST_CLAUDE_STATUS").as_deref() == Ok("approval");
            type_text(&mut visual, if approval {
                "hold-status-permissionMode"
            } else if status {
                "hold-status-running"
            } else {
                "hold-for-next-setting"
            });
            receive(|u| matches!(u, ConversationUpdate::DraftEdited { accepted: true, .. }))?;
            click(&mut visual, "conversation-send");
            if approval {
                receive(|u| matches!(u, ConversationUpdate::State(
                    matou_native_runtime::conversation::EngineState::Ready { waiting: true, .. }
                )))?;
                receive(|u| matches!(u, ConversationUpdate::Composer(ComposerUpdate::Catalog {
                    turn: None, models: Some(_), reasoning: Some(_), ..
                })))?;
                click(&mut visual, "composer-current-model");
                visual.update(|w, cx| {
                    w.draw(cx).clear();
                    let v = view.read(cx);
                    assert_eq!(v.offline_display(), Some("first-id · low"));
                    assert!(matches!(v.composer.feedback.as_deref(),
                        Some("先处理上方请求" | "Respond to the request above first.")));
                    println!("approval: model visible, feedback {:?}", v.composer.feedback);
                });
                assert!(visual.debug_bounds("composer-menu").is_none());
                assert!(!frames().contains(write));
                fs::write(log.with_extension("frames.complete"), b"complete")?;
                receive(|u| matches!(u, ConversationUpdate::State(
                    matou_native_runtime::conversation::EngineState::Ready { idle: true, .. }
                )))?;
                assert!(!frames().contains(write));
                return bridge.shutdown();
            }
            receive(|u| matches!(u, ConversationUpdate::Composer(ComposerUpdate::Catalog {
                turn: Some(_), models: Some(_), reasoning: Some(r), ..
            }) if r.current == "low"))?;
            assert_eq!(catalog.borrow().as_ref().unwrap().2.current, initial);
            click(&mut visual, "composer-current-model");
            click(&mut visual, "composer-row-1");
            visual.update(|_, cx| {
                let label = view.read(cx).offline_display().unwrap();
                assert!(label.contains(selected) && label.contains("下轮生效"), "{label}");
                println!("running: {label}");
            });
            let before = frames();
            assert!(!before.contains(write));
            fs::write(log.with_extension("frames.complete"), b"complete")?;
            receive(|u| matches!(u, ConversationUpdate::Composer(ComposerUpdate::Result {
                outcome: OperationOutcome::Applied, ..
            })))?;
            assert!(completed.get() && returned_idle.get());
            assert_eq!(catalog.borrow().as_ref().unwrap().2.current, selected);
            assert_eq!(levels.borrow().as_ref().unwrap().current, effort);
            let verified = format!("{selected} · {effort}");
            visual.update(|_, cx| assert_eq!(view.read(cx).offline_display(), Some(verified.as_str())));
            let wire = frames();
            assert_eq!(wire.matches(if claude { r#""type":"user""# } else { "turn/start" }).count(), 1);
            assert_eq!(wire.matches(write).count(), 1);
            // Permission updates require one idle validation before the write
            // in addition to the single post-write readback.
            assert_eq!(wire.matches(read).count(), before.matches(read).count() + 1 + usize::from(status));
            if status {
                let (before_write, after_write) = wire.split_once(write).unwrap();
                assert_eq!(before_write.matches(read).count(), before.matches(read).count() + 1);
                assert_eq!(after_write.matches(read).count(), 1);
                println!("idle: verified fresh settings before applying");
            }
            assert!(wire.rfind(read) > wire.rfind(write));
            println!("completed: one {write}, one post-write {read}, catalog {verified}");
            return bridge.shutdown();
        }
        type_text(&mut visual, "draft");
        receive(|u| matches!(u, ConversationUpdate::DraftEdited { accepted: true, .. }))?;
        let initial = frames();

        visual.update(|_, cx| {
            let v = view.read(cx);
            assert!(v.composer_can_send());
        });
        click(&mut visual, "composer-plus");
        click(
            &mut visual,
            if claude {
                "composer-row-0"
            } else {
                "composer-row-1"
            },
        );
        visual.update(|w, cx| w.draw(cx).clear());
        assert!(visual.debug_bounds("composer-row-2").is_some());
        visual.simulate_keystrokes("escape");
        click(&mut visual, "composer-current-model");
        visual.simulate_keystrokes("escape");
        assert_eq!(frames(), initial);
        if mode == "recover" {
            for (index, row) in [
                "composer-row-1",
                "composer-row-0",
                "composer-row-3",
                "composer-row-2",
            ]
            .into_iter()
            .enumerate()
            {
                let before = levels.borrow().as_ref().unwrap().source.clone();
                click(&mut visual, "composer-current-model");
                click(&mut visual, row);
                receive(|u| {
                    matches!(
                        u,
                        ConversationUpdate::Composer(ComposerUpdate::Result { .. })
                    )
                })?;
                visual.update(|w, cx| {
                    let v = view.read(cx);
                    let feedback = v.composer.feedback.as_deref().unwrap();
                    let (zh, en) = if index % 2 == 0 {
                        ("未确认", "unconfirmed")
                    } else {
                        ("已生效", "applied")
                    };
                    assert!(feedback.contains(zh) || feedback.contains(en), "{feedback}");
                    assert!(v.input.focus.is_focused(w));
                    assert_eq!(v.input.draft.read(cx).text.as_str(), "draft");
                });
                if levels.borrow().is_none() {
                    receive(|u| {
                        matches!(
                            u,
                            ConversationUpdate::Composer(ComposerUpdate::Catalog {
                                reasoning: Some(_),
                                ..
                            })
                        )
                    })?;
                }
                let levels = levels.borrow();
                let current = levels.as_ref().unwrap();
                assert_ne!(current.source, before);
                assert_eq!(current.current, ["medium", "low", "high", "low"][index]);
                assert_eq!(
                    frames().matches("thread/settings/update").count(),
                    index + 1
                );
            }
            assert!(!frames().contains("turn/start"));
            return bridge.shutdown();
        }
        let rows = match mode.as_str() {
            "claude" => vec!["composer-row-3", "composer-row-1"],
            "codex" => vec!["composer-row-1", "composer-row-3"],
            "null" => vec!["composer-row-2"],
            _ => vec!["composer-row-1"],
        };
        for row in rows {
            click(&mut visual, "composer-current-model");
            click(&mut visual, row);
            receive(|u| {
                matches!(
                    u,
                    ConversationUpdate::Composer(ComposerUpdate::Result { .. })
                )
            })?;
            visual.update(|w, cx| {
                let v = view.read(cx);
                assert_eq!(v.input.draft.read(cx).text.as_str(), "draft");
                assert!(v.input.focus.is_focused(w));
                let feedback = v.composer.feedback.as_deref().unwrap();
                let (zh, en) = match mode.as_str() {
                    "mismatch" => ("不一致", "differs"),
                    "foreign" => ("未确认", "unconfirmed"),
                    _ => ("已生效", "applied"),
                };
                assert!(feedback.contains(zh) || feedback.contains(en), "{feedback}");
            });
        }
        if matches!(mode.as_str(), "claude" | "codex" | "null") {
            let levels = levels.borrow();
            let menu = levels.as_ref().unwrap();
            assert_eq!(menu.current, if mode == "codex" { "high" } else { "low" });
            if claude {
                assert_eq!(menu.values, ["low", "medium"]);
            }
            if mode == "codex" {
                assert_eq!(menu.values, ["medium", "high"]);
            }
        }
        let wire = frames();
        assert!(!wire.contains("turn/start") && !wire.contains("draft"));
        if claude {
            assert_eq!(wire.matches("set_model").count(), 1);
            assert_eq!(wire.matches("apply_flag_settings").count(), 1);
            assert_eq!(wire.matches("get_settings").count(), 3);
            assert_eq!(catalog.borrow().as_ref().unwrap().2.current, "second-id");
        } else {
            assert_eq!(
                wire.matches("thread/settings/update").count(),
                if mode == "codex" { 2 } else { 1 }
            );
            assert_eq!(
                catalog.borrow().as_ref().unwrap().2.current,
                if mode == "codex" {
                    "other"
                } else {
                    "fake-model"
                }
            );
        }
        return bridge.shutdown();
    }
    if std::env::var_os("MATOU_TEST_TEXT_ONLY").is_some() {
        let encoded: String = card.bytes().map(|b| format!("{b:02x}")).collect();
        let log = root.join("data/conversation-modes").join(format!("{encoded}.fake.frames"));
        receive(|u| matches!(u, ConversationUpdate::Composer(ComposerUpdate::Catalog {
            references: false, compact: false, ..
        })))?;
        let edited = |u: &ConversationUpdate| {
            matches!(u, ConversationUpdate::DraftEdited { accepted: true, .. })
        };
        type_text(&mut visual, "ordinary body");
        receive(edited)?;
        click(&mut visual, "conversation-send");
        receive(|u| matches!(u, ConversationUpdate::Receipt(r) if r.accepted))?;
        if !active.get() {
            receive(|u| {
                matches!(
                    u,
                    ConversationUpdate::Composer(ComposerUpdate::Catalog {
                        turn: Some(_),
                        steer: true,
                        interrupt: true,
                        ..
                    })
                )
            })?;
        }
        type_text(&mut visual, "guide");
        receive(edited)?;
        click(&mut visual, "conversation-send");
        receive(|u| {
            matches!(
                u,
                ConversationUpdate::Composer(ComposerUpdate::Result {
                    outcome: OperationOutcome::Accepted,
                    ..
                })
            )
        })
        .context("independent steer")?;
        click(&mut visual, "conversation-stop");
        receive(|u| {
            matches!(
                u,
                ConversationUpdate::Composer(ComposerUpdate::Stopped {
                    outcome: OperationOutcome::Accepted,
                    ..
                })
            )
        })
        .context("independent interrupt")?;
        let frames = fs::read_to_string(log)?;
        assert_eq!(frames.matches("turn/steer").count(), 1);
        assert_eq!(frames.matches("turn/interrupt").count(), 1);
        assert!(!frames.contains("thread/compact/start"));
        assert_eq!(frames.matches("turn/start").count(), 1);
        assert!(frames.contains("ordinary body"));
        return bridge.shutdown();
    }
    if let Some(mode) = acp {
        receive(|u| {
            matches!(
                u,
                ConversationUpdate::Composer(ComposerUpdate::Catalog {
                    models: Some(_),
                    ..
                })
            )
        })?;
        let original = catalog.borrow().clone().unwrap();
        let mut other = None;
        if mode == "ok" {
            use matou_native_runtime::protocol::{Binding, ComposerAction, Key, Submit};
            let (root2, b, g, c) = open()?;
            let send = |a| b.commands.send_conversation(g, &c, a);
            ensure!(send(ConversationAction::Inspect));
            let mut draft = None;
            let mut target = None;
            next(&b, |e| {
                if let BridgeEvent::Runtime {
                    event: Event::Conversation { card_id, update },
                    ..
                } = e
                    && card_id == c
                {
                    match update {
                        ConversationUpdate::Draft(d) => draft = Some(d),
                        ConversationUpdate::Composer(ComposerUpdate::Catalog {
                            scope,
                            revision,
                            models: Some(m),
                            ..
                        }) => target = Some((scope, revision, m)),
                        _ => {}
                    }
                }
                draft.is_some() && target.is_some()
            })?;
            let d = draft.unwrap();
            let (scope, revision, m) = target.unwrap();
            assert_ne!(scope, original.0);
            assert_ne!(m.source, original.2.source);
            for (scope, source) in [(original.0, m.source), (scope, original.2.source.clone())] {
                let op = Submit {
                    selected_skill_token: false,
                    feedback: None,
                    goal: None,
                    op_id: 87,
                    expected_turn: None,
                    generation: d.generation.clone(),
                    version: d.version,
                    binding: Binding {
                        token: None,
                        args: 0..0,
                        consume: 0..0,
                        follow_up: false,
                        key: Key {
                            connection: g,
                            scope,
                            revision,
                            source,
                            id: "model-value".into(),
                            version: "b".into(),
                        },
                    },
                };
                ensure!(send(ConversationAction::Composer(ComposerAction::Bind(op))));
                next(&b, |e| {
                    matches!(
                        e,
                        BridgeEvent::Runtime {
                            event: Event::Conversation {
                                update: ConversationUpdate::Composer(ComposerUpdate::Bound {
                                    accepted: false,
                                    op_id: 87
                                }),
                                ..
                            },
                            ..
                        }
                    )
                })?;
            }
            other = Some((root2, b, g, c));
        }
        click(&mut visual, "composer-plus");
        click(&mut visual, "composer-row-0");
        visual.simulate_keystrokes("escape");
        let encoded: String = card.bytes().map(|b| format!("{b:02x}")).collect();
        let log = root
            .join("data/conversation-modes")
            .join(format!("{encoded}.fake.frames"));
        type_text(&mut visual, "/model");
        receive(|u| matches!(u, ConversationUpdate::DraftEdited { accepted: true, .. }))?;
        click(&mut visual, "conversation-send");
        visual.update(|w, cx| w.draw(cx).clear());
        assert!(visual.debug_bounds("composer-row-1").is_some());
        visual.simulate_keystrokes("escape");
        assert!(!log.exists());
        click(&mut visual, "composer-current-model");
        click(&mut visual, "composer-row-1");
        let expected = match mode.as_str() {
            "wrong" => OperationOutcome::Mismatch,
            "reject" => OperationOutcome::Rejected,
            "hold" | "late" => OperationOutcome::Unknown,
            _ => OperationOutcome::Applied,
        };
        receive(|u| {
            matches!(
                u,
                ConversationUpdate::Composer(ComposerUpdate::Result { .. })
            )
        })?;
        visual.update(|_, cx| {
            assert_eq!(view.read(cx).input.draft.read(cx).text.as_str(), "/model");
            let feedback = view.read(cx).composer.feedback.as_deref().unwrap();
            let (zh, en) = match expected {
                OperationOutcome::Applied => ("已生效", "applied"),
                OperationOutcome::Mismatch => ("不一致", "differs"),
                OperationOutcome::Rejected => ("未送达", "Not delivered"),
                _ => ("未确认", "unconfirmed"),
            };
            assert!(feedback.contains(zh) || feedback.contains(en));
        });
        if mode == "late" {
            receive(
                |u| matches!(u,ConversationUpdate::Composer(ComposerUpdate::Catalog{models:Some(m),..}) if m.current=="b"),
            )?;
        }
        if matches!(mode.as_str(), "ok" | "late" | "wrong") {
            let now = catalog.borrow();
            let updated = now.as_ref().unwrap();
            assert_ne!(updated.2.source, original.2.source);
            assert_eq!(updated.2.current, if mode == "wrong" { "a" } else { "b" });
        }
        if let Some((root2, mut b, g, c)) = other {
            ensure!(
                b.commands
                    .send_conversation(g, &c, ConversationAction::Inspect)
            );
            next(
                &b,
                |e| matches!(e,BridgeEvent::Runtime{event:Event::Conversation{update:ConversationUpdate::Composer(ComposerUpdate::Catalog{models:Some(m),..}),..},..} if m.current=="a"),
            )?;
            let encoded: String = c.bytes().map(|b| format!("{b:02x}")).collect();
            assert!(
                !root2
                    .join("data/conversation-modes")
                    .join(format!("{encoded}.fake.frames"))
                    .exists()
            );
            b.shutdown()?;
        }
        let frames = fs::read_to_string(log)?;
        assert_eq!(frames.matches("session/set_config_option").count(), 1);
        assert!(!frames.contains("session/prompt"));
        return bridge.shutdown();
    }
    receive(|u| {
        matches!(
            u,
            ConversationUpdate::Composer(ComposerUpdate::Catalog { compact: true, .. })
        )
    })?;
    let body = std::env::var_os("MATOU_TEST_MENU_BODY").is_some();
    if body {
        type_text(&mut visual, "ordinary body");
        receive(|u| matches!(u, ConversationUpdate::DraftEdited { accepted: true, .. }))?;
    }
    for id in ["composer-plus", "composer-row-0", "conversation-send"] {
        visual.update(|w, cx| w.draw(cx).clear());
        let bounds = visual
            .debug_bounds(id)
            .with_context(|| format!("missing {id}"))?;
        visual.simulate_click(bounds.center(), Modifiers::none());
    }
    receive(|u| match u {
        ConversationUpdate::Composer(ComposerUpdate::Result { outcome, .. }) => {
            assert_eq!(*outcome, OperationOutcome::Accepted);
            true
        }
        _ => false,
    })?;
    if body {
        visual.update(|_, cx| {
            let v = view.read(cx);
            assert_eq!(v.input.draft.read(cx).text.as_str(), "ordinary body");
            assert!(v.composer_can_send(), "menu action locked unrelated text");
        });
        click(&mut visual, "conversation-send");
        receive(|u| matches!(u,ConversationUpdate::Receipt(r) if r.accepted))?;
        if !active.get() {
            receive(|u| {
                matches!(
                    u,
                    ConversationUpdate::Composer(ComposerUpdate::Catalog {
                        turn: Some(_),
                        steer: false,
                        interrupt: false,
                        ..
                    })
                )
            })?;
        }
        visual.update(|_, cx| {
            let v = view.read(cx);
            assert!(!v.composer_can_stop() && !v.composer_can_send());
        });
        // Even a direct IPC caller with a real turn ID must not acquire
        // guidance or interrupt just because the card can compact.
        use matou_native_runtime::protocol::{Binding, ComposerAction, Key, Submit};
        type_text(&mut visual, "blocked guide");
        receive(|u| matches!(u, ConversationUpdate::DraftEdited { accepted: true, .. }))?;
        let d = visual.update(|_, cx| view.read(cx).input.authority.clone().unwrap());
        let (scope, revision, turn) = target.borrow().clone().unwrap();
        let op = Submit {
            selected_skill_token: false,
            feedback: None,
            goal: None,
            op_id: u64::MAX - 1,
            expected_turn: Some(turn.clone()),
            generation: d.generation,
            version: d.version,
            binding: Binding {
                token: None,
                args: 0..d.text.len(),
                consume: 0..d.text.len(),
                follow_up: false,
                key: Key {
                    connection: generation,
                    scope,
                    revision,
                    source: "turn".into(),
                    id: "steer".into(),
                    version: "1".into(),
                },
            },
        };
        let send = |action| {
            bridge.commands.send_conversation(
                generation,
                &card,
                ConversationAction::Composer(action),
            )
        };
        ensure!(send(ComposerAction::Bind(op)));
        receive(|u| {
            matches!(
                u,
                ConversationUpdate::Composer(ComposerUpdate::Bound {
                    accepted: false,
                    ..
                })
            )
        })?;
        ensure!(send(ComposerAction::Stop {
            scope,
            revision,
            op_id: u64::MAX,
            expected_turn: turn
        }));
        receive(|u| {
            matches!(
                u,
                ConversationUpdate::Composer(ComposerUpdate::Stopped {
                    outcome: OperationOutcome::Rejected,
                    ..
                })
            )
        })?;
        let encoded: String = card.bytes().map(|b| format!("{b:02x}")).collect();
        let frames = fs::read_to_string(
            root.join("data/conversation-modes")
                .join(format!("{encoded}.fake.frames")),
        )?;
        assert_eq!(frames.matches("thread/compact/start").count(), 1);
        assert_eq!(frames.matches("turn/start").count(), 1);
        assert_eq!(frames.matches("ordinary body").count(), 1);
        assert!(!frames.contains("turn/steer") && !frames.contains("turn/interrupt"));
        return bridge.shutdown();
    }
    // An uncorrelated compaction acknowledgement cannot authorize retrying
    // this version. A new draft with trailing text must also stay local.
    click(&mut visual, "conversation-send");
    type_text(&mut visual, "/compact trailing");
    receive(|u| matches!(u, ConversationUpdate::DraftEdited { accepted: true, .. }))?;
    click(&mut visual, "conversation-send");
    visual.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(v.input.draft.read(cx).text.as_str(), "/compact trailing");
        let explanation = v.composer.feedback.as_deref().unwrap();
        assert!(explanation.contains("无参") || explanation.contains("no arguments"));
    });
    visual.simulate_keystrokes("escape");
    for text in ["/compact", "begin", "guide"] {
        type_text(&mut visual, text);
        receive(|u| matches!(u, ConversationUpdate::DraftEdited { accepted: true, .. }))?;
        click(&mut visual, "conversation-send");
        if text == "begin" {
            receive(|u| {
                matches!(
                    u,
                    ConversationUpdate::Composer(ComposerUpdate::Catalog { turn: Some(_), .. })
                )
            })?;
            if !receipt.get() {
                receive(|u| matches!(u, ConversationUpdate::Receipt(_)))?;
            }
        } else {
            receive(|u| {
                matches!(
                    u,
                    ConversationUpdate::Composer(ComposerUpdate::Result {
                        outcome: OperationOutcome::Accepted,
                        ..
                    })
                )
            })?;
        }
        if text == "/compact" {
            visual.update(|_, cx| {
                let v = view.read(cx);
                assert_eq!(v.input.draft.read(cx).text.as_str(), "/compact");
                assert!(!v.composer_can_send());
            });
            click(&mut visual, "conversation-send");
        }
    }
    click(&mut visual, "conversation-stop");
    receive(|u| {
        matches!(
            u,
            ConversationUpdate::Composer(ComposerUpdate::Stopped {
                outcome: OperationOutcome::Accepted,
                ..
            })
        )
    })?;
    if active.get() {
        receive(|u| {
            matches!(
                u,
                ConversationUpdate::Composer(ComposerUpdate::Catalog { compact: true, .. })
            )
        })?;
    }
    let encoded: String = card.bytes().map(|b| format!("{b:02x}")).collect();
    let frames = fs::read_to_string(
        root.join("data/conversation-modes")
            .join(format!("{encoded}.fake.frames")),
    )?;
    assert_eq!(frames.matches("thread/compact/start").count(), 2);
    assert_eq!(frames.matches("turn/start").count(), 1);
    assert_eq!(frames.matches("turn/steer").count(), 1);
    assert_eq!(frames.matches("turn/interrupt").count(), 1);
    assert!(frames.find("turn/steer") < frames.find("turn/interrupt"));
    bridge.shutdown()
}

fn open() -> Result<(PathBuf, RuntimeBridge, u64, String)> {
    let (root, bridge) = setup()?;
    let (generation, card) = ready(&bridge)?;
    #[cfg(target_os = "macos")]
    if matches!(std::env::var("MATOU_TEST_PRIMARY_MODEL").as_deref(), Ok("codex" | "claude"))
        && std::env::var("MATOU_TEST_INPUTBAR_RESTORE").as_deref() == Ok("1")
    {
        // Seed only the new private shell's mode, with no identity or catalog.
        // Restore does not require the idle PTY inspection forbidden by sandbox-exec.
        let mut bridge = bridge;
        bridge.shutdown()?;
        let dir = root.join("data/conversation-modes");
        fs::create_dir_all(&dir)?;
        let encoded: String = card.bytes().map(|b| format!("{b:02x}")).collect();
        if std::env::var_os("MATOU_TEST_UNLISTED_MODEL").is_some() {
            fs::write(dir.join(format!("{encoded}.fake.frames.unlisted")), b"")?;
        }
        fs::write(dir.join(format!("{encoded}.json")),
            br#"{"conversation_mode":"conversation","fixture_kind":"shell"}"#)?;
        let bridge = RuntimeBridge::start_with_binary(LaunchOptions {
            data_root: root.join("data"),
            workspace: root.join("workspace"),
            shell_home: root.join("home"),
            shell: "/bin/zsh".into(),
        }, &locate_runtime_binary()?)?;
        let (generation, restored) = ready(&bridge)?;
        ensure!(restored == card);
        return Ok((root, bridge, generation, card));
    }
    let send = |action| bridge.commands.send_conversation(generation, &card, action);
    ensure!(send(ConversationAction::SetMode {
        mode: ConversationMode::Conversation
    }));
    next(&bridge, |event| {
        if let BridgeEvent::Runtime {
            event: Event::Conversation { card_id, update },
            ..
        } = event
            && card_id == card
        {
            match update {
                ConversationUpdate::SwitchConfirmation { nonce, .. } => {
                    assert!(send(ConversationAction::ConfirmSwitch { nonce }))
                }
                ConversationUpdate::Mode(ConversationMode::Conversation) => return true,
                ConversationUpdate::SwitchFailed(e) => panic!("switch {e:?}"),
                _ => {}
            }
        }
        false
    })?;
    Ok((root, bridge, generation, card))
}

#[cfg(target_os = "macos")]
mod offline {
    use super::*;
    include!("../tests/mt-cmp-realsettings-1213/desktop.rs");
}

#[cfg(all(unix, debug_assertions))]
mod fourcards {
    use super::*;
    include!("../tests/mt-cmp-fourcards-1213/shared.rs");
}

#[cfg(all(unix, debug_assertions))]
mod quit_draft {
    use super::*;
    include!("../tests/mt-cmp-fourcards-1213/quit-draft/process.rs");
}
