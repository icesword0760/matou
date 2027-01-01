use super::*;

#[::core::prelude::v1::test]
fn localized_path_source_keeps_the_wire_identity() {
    let row = entry("report.txt", "path", Kind::Reference);
    assert_eq!(row.source_label(InterfaceLocale::Chinese), "路径");
    assert_eq!(row.source_label(InterfaceLocale::English), "Path");
    assert_eq!(row.source, "path");
}

#[::core::prelude::v1::test]
fn typing_is_not_a_command_inside_paths_code_or_mail() {
    for s in [
        "a@b",
        "$PATH", "echo $PATH", "$HOME/src",
        "https://x",
        "/usr/bin",
        "./src",
        "C:\\abc",
        "```\n@a",
        "`$a",
        "hello /c",
    ] {
        assert_eq!(trigger(s, s.len()), None, "{s}");
    }
    assert_eq!(trigger("中文 $a", 9), Some(7..9));
    assert_eq!(trigger("  /c", 4), Some(2..4));
}

#[::core::prelude::v1::test]
fn short_window_reserves_approval() {
    assert_eq!(placement(66., true), Placement::Blocked);
    assert_eq!(placement(66., false), Placement::Page);
    assert_eq!(placement(500., false), Placement::Popup(400.));
}

fn entry(name: &str, source: &str, kind: Kind) -> Entry {
    Entry {
        id: name.into(),
        source: source.into(),
        version: "1".into(),
        label: name.into(),
        native: name.into(),
        aliases: vec![],
        detail: String::new(),
        kind,
        disabled: None,
        exact_only: false,
    }
}

fn snapshot(provider: ProviderId, revision: u64) -> ComposerSnapshot {
    ComposerSnapshot {
        connection: 1,
        provider,
        scope: 7,
        revision,
        status: Status::Ready,
        entries: vec![
            entry("compact", "a", Kind::Command(Args::None)),
            entry("model", "a", Kind::Model),
            entry("review", "a", Kind::Command(Args::Required)),
        ],
        dollar: provider == ProviderId::Codex,
        references: false,
        control: Default::default(),
    }
}

#[::core::prelude::v1::test]
fn four_providers_reject_retired_or_reordered_choices() {
    for provider in [
        ProviderId::Claude,
        ProviderId::Codex,
        ProviderId::Dsh,
        ProviderId::Antigravity,
    ] {
        let mut c = Composer::default();
        c.connection = 1;
        let mut snap = snapshot(provider, 2);
        snap.entries
            .extend(["x", "y"].map(|s| entry("check", s, Kind::Skill)));
        c.install(snap.clone());
        assert!(c.exact("check").is_none());
        let chosen = c.key(4);
        assert_eq!(c.lookup(&chosen).unwrap().source, "y");
        c.install(snapshot(provider, 3));
        c.install(snap);
        assert!(c.lookup(&chosen).is_none());
        assert_eq!(c.catalog.as_ref().unwrap().revision, 3);
        c.disconnect();
        c.install(snapshot(provider, 4));
        assert!(c.catalog.is_none());
    }
}

#[::core::prelude::v1::test]
fn acp_compact_uses_the_current_announcement_for_both_menu_and_typed_tasks() {
    use matou_native_runtime::protocol::{CommandSource, DiscoveredCommand, Discovery};
    let locale = InterfaceLocale::Chinese;
    let mut c = Composer::default();
    c.connection = 1;
    let mut s = snapshot(ProviderId::Antigravity, 1);
    s.entries.clear();
    s.control.permission = Some("默认".into());
    c.install(s);
    let entry = DiscoveredCommand {
        name: "compact".into(), source: CommandSource::AntigravityCompact { revision: 4 }, skill_ticket: None,
    };
    c.discovery = Some((7, Discovery::Ready(vec![entry.clone()])));
    c.project_discovery(locale);
    let Plan::Bind(bare) = c.plan(locale, "/compact").unwrap() else { panic!() };
    assert!(!bare.follow_up);
    let Plan::Bind(task) = c.plan(locale, "/compact 用中文继续").unwrap() else { panic!() };
    assert!(task.follow_up);
    assert_eq!(&"/compact 用中文继续"[task.args.clone()], "用中文继续");
    for command in ["/compact /plan", "/compact next\ncontinue"] {
        assert!(c.plan(locale, command).is_err());
    }
    c.selected = Some(Choice { native: "compact".into(), key: bare.key.clone(), token: None, use_body: true });
    assert!(c.plan(locale, "").is_err());
    let Plan::Bind(selected) = c.plan(locale, "继续").unwrap() else { panic!() };
    assert!(selected.follow_up);
    assert_eq!(selected.args, 0.."继续".len());
    c.discovery = Some((8, Discovery::Ready(vec![entry])));
    c.project_discovery(locale);
    assert!(c.plan(locale, "继续").is_err());
    assert!(c.lookup(&bare.key).is_none());
}

#[::core::prelude::v1::test]
fn tail_cannot_be_promoted_to_a_second_task() {
    for provider in [
        ProviderId::Claude,
        ProviderId::Codex,
        ProviderId::Dsh,
        ProviderId::Antigravity,
    ] {
        let mut c = Composer::default();
        c.connection = 1;
        c.install(snapshot(provider, 1));
        assert!(c.plan(InterfaceLocale::Chinese, "/compact extra").is_err());
        assert!(c.plan(InterfaceLocale::Chinese, "/unknown").is_err());
        assert!(c.plan(InterfaceLocale::Chinese, "/review").is_err());
        assert!(matches!(
            c.plan(InterfaceLocale::Chinese, "/usr/bin"),
            Ok(Plan::Text)
        ));
        let Plan::Bind(typed) = c.plan(InterfaceLocale::Chinese, "/review target").unwrap() else {
            panic!()
        };
        c.selected = Some(Choice {
            native: "review".into(),
            key: c.key(2),
            token: Some(0..7),
            use_body: false,
        });
        let Plan::Bind(selected) = c.plan(InterfaceLocale::Chinese, "/review target").unwrap()
        else {
            panic!()
        };
        assert_eq!(typed, selected);
        c.selected = Some(Choice {
            native: "compact".into(),
            key: c.key(0),
            token: None,
            use_body: false,
        });
        let Plan::Bind(compact) = c.plan(InterfaceLocale::Chinese, "do not send").unwrap() else {
            panic!()
        };
        assert!(compact.args.is_empty() && compact.consume.is_empty());
    }
}

use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
use matou_native_runtime::{
    conversation::provider::ProviderProfile,
    protocol::{ConversationAction, ConversationDraft, ConversationUpdate},
};
use std::sync::Mutex;

#[::core::prelude::v1::test]
fn native_menu_keeps_layout_and_binds_before_sending_once() {
    for (width, theme) in [
        (300., AppTheme::Light),
        (360., AppTheme::Dark),
        (952., AppTheme::Light),
    ] {
        let mut cx = TestAppContext::single();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let actions = Arc::new(Mutex::new(Vec::new()));
        let host = cx.add_window(|_, cx| {
            let skin = if width == 952. {
                crate::skin_engine::test_warm_popover_skin()
            } else {
                resolve_builtin_skin(theme, 0)
            };
            let mut v = ConversationView::new(skin, cx);
            if width == 360. {
                v.strip_locale = matou_native_core::sessions::InterfaceLocale::English
            }
            v.configure_provider(Some(
                ProviderProfile::for_provider(ProviderId::Codex).unwrap(),
            ));
            v.set_engine(
                EngineState::Ready {
                    idle: true,
                    waiting: false,
                    root_running: false,
                    background_tasks: 0,
                },
                cx,
            );
            let log = requests.clone();
            v.composer.connection = 1;
            v.composer.request = Some(Arc::new(move |r| {
                log.lock().unwrap().push(r);
                true
            }));
            let log = actions.clone();
            v.send_action = Some(Arc::new(move |a| {
                if matches!(a, ConversationAction::SetDraftView { .. }) { return true; }
                log.lock().unwrap().push(a);
                true
            }));
            v.handle_runtime_update(
                ConversationUpdate::Draft(ConversationDraft {
                    view: Default::default(),
                    generation: "test".into(),
                    version: 9,
                    text: "keep".into(),
                }),
                cx,
            );
            v
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(width), px(480.)));
        visual.update(|w, cx| w.draw(cx).clear());
        assert!(visual.debug_bounds("composer-plus").is_none());
        #[cfg(feature = "conversation-fake")]
        assert!(visual.debug_bounds("conversation-command-menu").is_some());
        assert!(visual.debug_bounds("conversation-usage-pill").is_none());
        host.update(&mut cx, |v, _, cx| {
            let mut s = snapshot(ProviderId::Codex, 1);
            v.usage = Some(crate::conversation_input::Usage::Tokens(100, 20));
            s.control.model = Some("model long value".into());
            s.entries.push(entry("permission", "a", Kind::Permission));
            s.control.permission = Some("workspace write".into());
            v.install_composer(s, cx);
        })
        .unwrap();
        visual.update(|w, cx| w.draw(cx).clear());
        let card = visual.debug_bounds("conversation-input-card").unwrap();
        // GPUI retains prior selector bounds across draws of the same window.
        #[cfg(feature = "conversation-fake")]
        host.update(&mut cx, |v, _, cx| {
            let colors = v.skin.surface(crate::skin_engine::SurfaceRole::Document);
            assert!(v.render_fixture_commands(colors, cx).is_none());
        }).unwrap();
        assert!(visual.debug_bounds("conversation-usage-pill").is_some());
        let plus = visual.debug_bounds("composer-plus").unwrap();
        visual.simulate_click(plus.center(), Modifiers::none());
        visual.update(|w, cx| w.draw(cx).clear());
        let menu = visual.debug_bounds("composer-menu").unwrap();
        assert_eq!(
            card,
            visual.debug_bounds("conversation-input-card").unwrap()
        );
        assert!(
            (card.top() - menu.bottom() - px(6.)).abs() <= px(1.),
            "{menu:?} {card:?}"
        );
        assert!((menu.size.width - card.size.width).abs() <= px(2.));
        visual.simulate_keystrokes("escape");
        visual.update(|w, cx| w.draw(cx).clear());
        // GPUI 0.2.2 retains debug_bounds across frame reuse. Check the actual
        // element returned after Esc as well as the live focus and menu state.
        host.update(&mut cx, |v, w, cx| {
            assert!(v.input.focus.is_focused(w));
            assert!(v.composer.menu.is_none() && v.composer_menu(w, 1, cx).is_none());
        })
        .unwrap();
        visual.simulate_click(plus.center(), Modifiers::none());
        visual.update(|w, cx| w.draw(cx).clear());
        let first = visual.debug_bounds("composer-row-0").unwrap();
        visual.simulate_click(first.center(), Modifiers::none());
        visual.update(|w, cx| w.draw(cx).clear());
        assert!(requests.lock().unwrap().is_empty());
        let send = visual.debug_bounds("conversation-send").unwrap();
        assert!(send.right() <= card.right(), "{send:?} outside {card:?}");
        visual.simulate_click(send.center(), Modifiers::none());
        let Some(ComposerRequest::Submit(op)) = requests.lock().unwrap().pop() else {
            panic!("no binding")
        };
        assert!(op.binding.consume.is_empty());
        assert!(actions.lock().unwrap().is_empty());
        host.update(&mut cx, |v, _, cx| {
            assert_eq!(v.input.draft.read(cx).text, "keep");
            v.composer_bound(op.op_id, true, cx);
            v.composer_bound(op.op_id, true, cx);
        })
        .unwrap();
        assert!(matches!(
            actions.lock().unwrap().as_slice(),
            [ConversationAction::SubmitDraft { version: 9, .. }]
        ));
    }
}

#[::core::prelude::v1::test]
fn typed_menu_escape_ime_and_late_confirmation_do_not_submit_new_text() {
    let mut cx = TestAppContext::single();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let actions = Arc::new(Mutex::new(Vec::new()));
    let host = cx.add_window(|w, cx| {
        let mut v = ConversationView::new(resolve_builtin_skin(AppTheme::Dark, 0), cx);
        v.configure_provider(Some(
            ProviderProfile::for_provider(ProviderId::Claude).unwrap(),
        ));
        v.set_engine(
            EngineState::Ready {
                idle: true,
                waiting: false,
                root_running: false,
                background_tasks: 0,
            },
            cx,
        );
        let log = requests.clone();
        v.composer.connection = 1;
        v.composer.request = Some(Arc::new(move |r| {
            log.lock().unwrap().push(r);
            true
        }));
        let log = actions.clone();
        v.send_action = Some(Arc::new(move |a| {
            log.lock().unwrap().push(a);
            true
        }));
        v.install_composer(snapshot(ProviderId::Claude, 1), cx);
        v.handle_runtime_update(
            ConversationUpdate::Draft(ConversationDraft {
                view: Default::default(),
                generation: "draft".into(),
                version: 3,
                text: "/compac".into(),
            }),
            cx,
        );
        w.focus(&v.input.focus);
        v
    });
    let mut visual = VisualTestContext::from_window(host.into(), &cx);
    visual.simulate_resize(size(px(360.), px(480.)));
    host.update(&mut cx, |v, w, cx| {
        v.input
            .draft
            .update(cx, |e, cx| e.replace_text_in_range(Some(7..7), "t", w, cx));
    })
    .unwrap();
    visual.update(|w, cx| w.draw(cx).clear());
    assert!(visual.debug_bounds("composer-menu").is_some());
    let Some(ConversationAction::EditDraft {
        request_id, text, ..
    }) = actions.lock().unwrap().pop()
    else {
        panic!()
    };
    host.update(&mut cx, |v, _, cx| {
        v.handle_runtime_update(
            ConversationUpdate::DraftEdited {
                accepted: true,
                request_id,
                draft: ConversationDraft {
                    view: Default::default(),
                    generation: "draft".into(),
                    version: 4,
                    text,
                },
            },
            cx,
        );
    })
    .unwrap();
    visual.simulate_keystrokes("escape enter");
    let Some(ComposerRequest::Submit(op)) = requests.lock().unwrap().pop() else {
        panic!("missing submit")
    };
    assert_eq!(op.binding.key.id, "compact");
    host.update(&mut cx, |v, w, cx| {
        v.input.draft.update(cx, |e, cx| {
            e.replace_and_mark_text_in_range(None, "zhong", None, w, cx)
        });
    })
    .unwrap();
    visual.simulate_keystrokes("enter");
    host.update(&mut cx, |v, _, cx| v.composer_bound(op.op_id, true, cx))
        .unwrap();
    assert!(
        !actions
            .lock()
            .unwrap()
            .iter()
            .any(|a| matches!(a, ConversationAction::SubmitDraft { .. }))
    );
    assert!(requests.lock().unwrap().is_empty());
}

#[::core::prelude::v1::test]
fn slow_reference_result_cannot_reopen_deleted_query_or_cross_approval() {
    let mut cx = TestAppContext::single();
    let req = Arc::new(Mutex::new(Vec::new()));
    let host = cx.add_window(|w, cx| {
        let mut v = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
        v.configure_provider(Some(
            ProviderProfile::for_provider(ProviderId::Codex).unwrap(),
        ));
        v.set_engine(
            EngineState::Ready {
                idle: true,
                waiting: false,
                root_running: false,
                background_tasks: 0,
            },
            cx,
        );
        let log = req.clone();
        v.composer.connection = 1;
        v.composer.request = Some(Arc::new(move |r| {
            log.lock().unwrap().push(r);
            true
        }));
        let mut snap = snapshot(ProviderId::Codex, 1);
        snap.references = true;
        v.install_composer(snap, cx);
        v.handle_runtime_update(
            ConversationUpdate::Draft(ConversationDraft {
                view: Default::default(),
                generation: "g".into(),
                version: 1,
                text: "@a".into(),
            }),
            cx,
        );
        w.focus(&v.input.focus);
        v
    });
    let mut visual = VisualTestContext::from_window(host.into(), &cx);
    visual.update(|w, cx| w.draw(cx).clear());
    visual.simulate_keystrokes("right right");
    host.update(&mut cx, |v, w, cx| {
        assert_eq!(v.input.draft.read(cx).composer_cursor(), Some(2));
        v.composer.menu = Some(Menu::Token(0..2));
        v.sync_composer_draft(cx);
        let Some(ComposerRequest::Material(Material::Search(s))) = req.lock().unwrap().pop() else {
            panic!()
        };
        use matou_native_runtime::protocol::{ComposerUpdate, Reference};
        v.receive_composer(ComposerUpdate::References(s.clone(), ["quote", "other-group", "path"]
            .into_iter().map(|source| Reference { id: source.into(), label: "a".into(), source: source.into(), directory: false })
            .collect(), Default::default()), cx);
        assert_eq!(v.composer.results.len(), 1);
        assert_eq!(v.composer.results[0].source, "path");
        assert!(!v.composer_placeholder().contains("对话"));
        v.input
            .draft
            .update(cx, |e, cx| e.paste_text("\n/compact\n@b", cx));
        v.composer_edited(cx);
        v.composer_results(
            s,
            Status::Ready,
            vec![entry("a", "workspace", Kind::Reference)],
            Default::default(),
            cx,
        );
        assert!(v.composer.results.is_empty() && v.composer.menu.is_none());
        v.set_engine(
            EngineState::Ready {
                idle: false,
                waiting: true,
                root_running: true,
                background_tasks: 0,
            },
            cx,
        );
        v.browse(w, cx);
        assert!(v.composer.menu.is_none());
        assert!(!v.composer_can_send() && !v.composer_can_stop());
        assert!(v.input.draft.read(cx).text.ends_with("@b"));
    })
    .unwrap();
    assert!(req.lock().unwrap().is_empty());
}

#[::core::prelude::v1::test]
fn slash_and_dollar_homonyms_cannot_trade_places() {
    let mut c = Composer::default();
    c.connection = 1;
    let mut catalog = snapshot(ProviderId::Codex, 1);
    catalog
        .entries
        .push(entry("review", "project", Kind::Skill));
    c.install(catalog);
    let Ok(Plan::Bind(command)) = c.plan(InterfaceLocale::Chinese, "/review tests") else {
        panic!("command was shadowed")
    };
    let Ok(Plan::Bind(skill)) = c.plan(InterfaceLocale::Chinese, "$review tests") else {
        panic!("skill fell through")
    };
    assert_eq!(command.key.source, "a");
    assert_eq!(skill.key.source, "project");
    assert_eq!(skill.args, 8..13);
    assert!(matches!(
        c.plan(InterfaceLocale::Chinese, "mail@example.com"),
        Ok(Plan::Text)
    ));
}

#[::core::prelude::v1::test]
fn ime_safe_completion_never_reopens_or_submits_a_fuzzy_match() {
    let mut cx = TestAppContext::single();
    let host = cx.add_window(|w, cx| {
        let mut v = ConversationView::new(resolve_builtin_skin(AppTheme::Dark, 0), cx);
        v.configure_provider(Some(
            ProviderProfile::for_provider(ProviderId::Codex).unwrap(),
        ));
        v.set_engine(
            EngineState::Ready {
                idle: true,
                waiting: false,
                root_running: false,
                background_tasks: 0,
            },
            cx,
        );
        v.composer.connection = 1;
        v.composer.request = Some(Arc::new(|_| panic!("unexpected request")));
        v.install_composer(snapshot(ProviderId::Codex, 1), cx);
        w.focus(&v.input.focus);
        v
    });
    let mut visual = VisualTestContext::from_window(host.into(), &cx);
    visual.simulate_resize(size(px(360.), px(480.)));
    visual.update(|w, cx| w.draw(cx).clear());
    visual.simulate_keystrokes("/ c o");
    host.update(&mut cx, |v, _, cx| {
        assert_eq!(v.input.draft.read(cx).text, "/co");
        assert!(v.composer.menu.is_some(), "token menu missing");
    })
    .unwrap();
    visual.simulate_keystrokes("enter");
    host.update(&mut cx, |v, _, cx| {
        assert_eq!(v.input.draft.read(cx).text, "/co");
        assert!(v.composer.menu.is_some(), "menu closed by fuzzy enter");
    })
    .unwrap();
    visual.simulate_keystrokes("tab");
    host.update(&mut cx, |v, _, cx| {
        assert_eq!(v.input.draft.read(cx).text, "/compact");
        assert!(v.composer.has_selection() && v.composer.menu.is_none());
    })
    .unwrap();
}

#[::core::prelude::v1::test]
fn explicit_tail_decision_never_auto_sends_on_enter_or_cancel() {
    let mut cx = TestAppContext::single();
    let req = Arc::new(Mutex::new(Vec::new()));
    let host = cx.add_window(|w, cx| {
        let mut v = ConversationView::new(resolve_builtin_skin(AppTheme::Dark, 0), cx);
        v.configure_provider(Some(
            ProviderProfile::for_provider(ProviderId::Antigravity).unwrap(),
        ));
        v.set_engine(
            EngineState::Ready {
                idle: true,
                waiting: false,
                root_running: false,
                background_tasks: 0,
            },
            cx,
        );
        v.composer.connection = 1;
        let log = req.clone();
        v.composer.request = Some(Arc::new(move |r| {
            log.lock().unwrap().push(r);
            true
        }));
        v.send_action = Some(Arc::new(|_| panic!("must bind first")));
        let mut s = snapshot(ProviderId::Antigravity, 1);
        s.entries[0].kind = Kind::Command(Args::FollowUp);
        v.install_composer(s, cx);
        v.handle_runtime_update(
            ConversationUpdate::Draft(ConversationDraft {
                view: Default::default(),
                generation: "test".into(),
                version: 7,
                text: "/compact next".into(),
            }),
            cx,
        );
        w.focus(&v.input.focus);
        v
    });
    let mut visual = VisualTestContext::from_window(host.into(), &cx);
    visual.simulate_resize(size(px(360.), px(480.)));
    visual.update(|w, cx| w.draw(cx).clear());
    visual.simulate_keystrokes("enter escape enter enter");
    assert!(req.lock().unwrap().is_empty());
    visual.simulate_keystrokes("enter up enter");
    let Some(ComposerRequest::Submit(op)) = req.lock().unwrap().pop() else {
        panic!()
    };
    assert_eq!(op.binding.consume, 0..8);
    assert!(!op.binding.follow_up);
    assert!(op.binding.args.is_empty());
    host.update(&mut cx, |v, _, cx| {
        v.composer_bound(op.op_id, false, cx);
        assert_eq!(v.input.draft.read(cx).text, "/compact next");
        crate::conversation_input::send(v, cx);
        assert!(matches!(v.composer.menu, Some(Menu::Confirm(_))));
        v.handle_runtime_update(
            ConversationUpdate::Draft(ConversationDraft {
                view: Default::default(),
                generation: "test".into(),
                version: 8,
                text: "/compact changed".into(),
            }),
            cx,
        );
        assert!(v.composer.menu.is_none());
    })
    .unwrap();
}

#[::core::prelude::v1::test]
fn unresolved_reference_or_skill_cannot_fall_through_to_text() {
    let mut c = Composer::default();
    c.connection = 1;
    let mut snap = snapshot(ProviderId::Codex, 1);
    snap.references = true;
    c.install(snap);
    for text in ["引用 @src", "@src", "请用 $review"] {
        assert!(c.plan(InterfaceLocale::Chinese, text).is_err(), "{text}");
    }
    for text in [
        "test@example.org",
        "看 `@src`",
        "https://x/@abc",
        "C:\\src",
        "```\n@a $b\n```",
    ] {
        assert!(
            matches!(c.plan(InterfaceLocale::Chinese, text), Ok(Plan::Text)),
            "{text}"
        );
    }
}

#[::core::prelude::v1::test]
fn large_catalog_browse_search_and_back_keep_the_draft() {
    let mut cx = TestAppContext::single();
    let host = cx.add_window(|w, cx| {
        let mut v = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
        v.configure_provider(Some(
            ProviderProfile::for_provider(ProviderId::Codex).unwrap(),
        ));
        v.set_engine(
            EngineState::Ready {
                idle: true,
                waiting: false,
                root_running: false,
                background_tasks: 0,
            },
            cx,
        );
        v.composer.connection = 1;
        v.composer.request = Some(Arc::new(|_| panic!("search must stay local")));
        let mut snap = snapshot(ProviderId::Codex, 1);
        snap.entries
            .extend((0..40).map(|i| entry(&format!("skill{i}"), "project", Kind::Skill)));
        v.install_composer(snap, cx);
        v.handle_runtime_update(
            ConversationUpdate::Draft(ConversationDraft {
                view: Default::default(),
                generation: "g".into(),
                version: 1,
                text: "keep".into(),
            }),
            cx,
        );
        v.browse(w, cx);
        v
    });
    let mut visual = VisualTestContext::from_window(host.into(), &cx);
    visual.simulate_resize(size(px(360.), px(480.)));
    visual.update(|w, cx| w.draw(cx).clear());
    visual.simulate_keystrokes("up");
    visual.update(|w,cx|w.draw(cx).clear());
    let all = visual.debug_bounds("composer-all-skills").unwrap();
    visual.simulate_click(all.center(), Modifiers::none());
    visual.update(|w, cx| w.draw(cx).clear());
    visual.simulate_keystrokes("escape");
    host.update(&mut cx, |v, w, _| {
        assert!(matches!(v.composer.menu, Some(Menu::Browse)));
        assert!(v.input.focus.is_focused(w));
    })
    .unwrap();
    visual.simulate_keystrokes("up");
    visual.update(|w, cx| w.draw(cx).clear());
    visual.simulate_click(all.center(), Modifiers::none());
    visual.update(|w, cx| w.draw(cx).clear());
    visual.simulate_keystrokes("3 9 enter");
    host.update(&mut cx, |v, w, cx| {
        assert_eq!(v.input.draft.read(cx).text, "keep");
        assert_eq!(v.composer.selected.as_ref().unwrap().key.id, "skill39");
        assert!(v.input.focus.is_focused(w));
    })
    .unwrap();
}

struct Harness {
    host: WindowHandle<ConversationView>,
    visual: VisualTestContext,
    cx: TestAppContext,
    actions: Arc<Mutex<Vec<ConversationAction>>>,
    saved_view: Arc<Mutex<matou_native_runtime::protocol::DraftView>>,
    requests: Arc<Mutex<Vec<ComposerRequest>>>,
}
impl Harness {
    fn new(text: &str) -> Self {
        Self::for_provider(text, ProviderId::Codex)
    }
    fn for_provider(text: &str, provider: ProviderId) -> Self {
        let mut cx = TestAppContext::single();
        let requests = Arc::new(Mutex::new(vec![]));
        let actions = Arc::new(Mutex::new(vec![]));
        let saved_view = Arc::new(Mutex::new(Default::default()));
        let host = cx.add_window(|w, cx| {
            let mut v = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            v.strip_locale = matou_native_core::sessions::InterfaceLocale::English;
            v.configure_provider(Some(
                ProviderProfile::for_provider(provider).unwrap(),
            ));
            v.set_engine(
                EngineState::Ready {
                    idle: true,
                    waiting: false,
                    root_running: false,
                    background_tasks: 0,
                },
                cx,
            );
            let log = requests.clone();
            v.composer.connection = 1;
            v.composer.request = Some(Arc::new(move |r| {
                log.lock().unwrap().push(r);
                true
            }));
            let log = actions.clone();
            let saved = saved_view.clone();
            v.send_action = Some(Arc::new(move |a| {
                if let ConversationAction::SetDraftView { view, .. } = a {
                    *saved.lock().unwrap() = view;
                    return true;
                }
                log.lock().unwrap().push(a);
                true
            }));
            let mut s = snapshot(provider, 1);
            s.entries
                .extend(["one", "two"].map(|source| entry("check", source, Kind::Skill)));
            v.install_composer(s, cx);
            v.handle_runtime_update(
                ConversationUpdate::Draft(ConversationDraft {
                    view: Default::default(),
                    generation: "g".into(),
                    version: 1,
                    text: text.into(),
                }),
                cx,
            );
            w.focus(&v.input.focus);
            v
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(500.), px(540.)));
        visual.update(|w, cx| w.draw(cx).clear());
        Self {
            host,
            visual,
            cx,
            actions,
            saved_view,
            requests,
        }
    }
    fn update(
        &mut self,
        f: impl FnOnce(&mut ConversationView, &mut Window, &mut Context<ConversationView>),
    ) {
        self.host.update(&mut self.cx, f).unwrap();
    }
    fn click(&mut self, id: &'static str) {
        self.visual.update(|w, cx| w.draw(cx).clear());
        let point = self
            .visual
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"))
            .center();
        self.visual.simulate_click(point, Modifiers::none());
    }
    fn ack(&mut self) {
        loop {
            let next = self.actions.lock().unwrap().pop();
            let Some(action) = next else { break };
            let ConversationAction::EditDraft {
                view,
                generation,
                version,
                request_id,
                text,
                edits,
                ..
            } = action
            else {
                panic!("unexpected submit")
            };
            *self.saved_view.lock().unwrap() = view.clone();
            self.update(|v, _, cx| {
                v.handle_runtime_update(
                    ConversationUpdate::DraftEdited {
                        accepted: true,
                        request_id,
                        draft: ConversationDraft {
                            view,
                            generation,
                            version: version + u64::from(edits.is_none_or(|ops| !ops.is_empty())),
                            text,
                        },
                    },
                    cx,
                )
            });
        }
    }
    fn send_text(&mut self, expected: &str) {
        self.ack();
        self.update(|v, _, cx| {
            assert_eq!(v.input.draft.read(cx).text, expected);
            assert!(v.composer.selected.is_none());
            crate::conversation_input::send(v, cx);
        });
        assert!(self.requests.lock().unwrap().is_empty());
        assert!(matches!(
            self.actions.lock().unwrap().as_slice(),
            [ConversationAction::SubmitDraft { .. }]
        ));
    }
    fn bound(&mut self) -> u64 {
        self.visual.simulate_keystrokes("enter");
        let Some(ComposerRequest::Submit(op)) = self.requests.lock().unwrap().pop() else {
            panic!()
        };
        self.update(|v, _, cx| v.composer_bound(op.op_id, true, cx));
        assert!(matches!(
            self.actions.lock().unwrap().pop(),
            Some(ConversationAction::SubmitDraft { .. })
        ));
        op.op_id
    }
}

#[::core::prelude::v1::test]
fn ac05_cancel_shifted_token_keeps_tail_and_undo() {
    let mut h = Harness::new("");
    h.visual.simulate_keystrokes("/ c o tab");
    h.ack();
    h.update(|v, w, cx| {
        v.input.draft.update(cx, |e, cx| {
            e.paste_text(" keep", cx);
            e.replace_text_in_range(Some(0..0), "中文 ", w, cx);
        })
    });
    h.ack();
    h.click("composer-remove");
    h.send_text("中文  keep");
    h.update(|v, _, cx| {
        v.input.draft.update(cx, |e, cx| {
            e.restore_history(false, cx);
            assert_eq!(e.text, "中文 /compact keep");
        })
    });
}

#[::core::prelude::v1::test]
fn ac05_backspace_and_plus_cancel() {
    let mut h = Harness::new("");
    h.visual.simulate_keystrokes("/ c o tab");
    h.ack();
    h.visual.simulate_keystrokes(
        "backspace backspace backspace backspace backspace backspace backspace backspace h i",
    );
    h.send_text("hi");
    let mut h = Harness::new("original");
    h.click("composer-plus");
    h.click("composer-row-0");
    h.click("composer-remove");
    h.send_text("original");
}

#[::core::prelude::v1::test]
fn ac05_correct_a_selected_command_without_deleting_the_whole_token() {
    let mut h = Harness::new("");
    h.visual.simulate_keystrokes("/ c o tab");
    h.ack();
    h.visual.simulate_keystrokes("backspace tab");
    h.ack();
    h.update(|v, _, cx| {
        let input = v.input.draft.read(cx);
        assert_eq!(input.text, "/compact");
        assert_eq!(input.composer_token(), Some(Ok(0..8)));
        assert_eq!(v.composer.selected.as_ref().unwrap().native, "compact");
    });
    assert!(h.requests.lock().unwrap().is_empty() && h.actions.lock().unwrap().is_empty());
}

#[::core::prelude::v1::test]
fn ac05_same_name_never_deletes_a_later_replacement() {
    let mut h = Harness::new("");
    h.visual.simulate_keystrokes("$ c h down enter");
    h.ack();
    h.update(|v, w, cx| {
        assert_eq!(v.composer.selected.as_ref().unwrap().key.source, "two");
        v.input.draft.update(cx, |e, cx| {
            e.replace_text_in_range(Some(0..6), "/model", w, cx)
        });
    });
    h.ack();
    h.click("composer-remove");
    h.update(|v, _, cx| {
        assert_eq!(v.input.draft.read(cx).text, "/model");
        crate::conversation_input::send(v, cx);
    });
    assert!(h.requests.lock().unwrap().is_empty() && h.actions.lock().unwrap().is_empty());
}

#[::core::prelude::v1::test]
fn ac06_disconnect_no_replay_then_new_draft_can_send() {
    let mut h = Harness::new("/compact");
    let id = h.bound();
    h.update(|v, _, cx| {
        let request = v.composer.request.clone();
        v.composer.disconnect();
        v.handle_runtime_update(crate::conversation_input::reconnect_order_tests::ready("original", 1), cx);
        v.input.disconnected(cx);
        v.composer.connection = 2;
        v.composer.request = request;
        let mut s = snapshot(ProviderId::Codex, 1);
        assert_eq!(v.unconfirmed_operations()[0].op_id, id);
        s.connection = 2;
        v.install_composer(s, cx);
        v.handle_runtime_update(
            ConversationUpdate::Draft(ConversationDraft {
                view: Default::default(),
                generation: "g".into(),
                version: 1,
                text: "/compact".into(),
            }),
            cx,
        );
        v.handle_runtime_update(crate::conversation_input::reconnect_order_tests::ready("original", 2), cx);
        crate::conversation_input::send(v, cx);
    });
    assert!(h.requests.lock().unwrap().is_empty());
    h.ack();
    h.update(|v, w, cx| {
        v.input.draft.update(cx, |e, cx| {
            e.replace_text_in_range(Some(0..8), "new", w, cx)
        })
    });
    h.send_text("new");
    h.update(|v, _, cx| {
        v.composer_result(id, true, "stale".into(), cx);
        assert_ne!(v.composer.feedback.as_deref(), Some("stale"));
    });
}

#[::core::prelude::v1::test]
fn ac06_scope_change_isolates_old_result() {
    let mut h = Harness::new("/compact");
    let op = h.bound();
    h.update(|v, _, cx| {
        let mut s = snapshot(ProviderId::Codex, 2);
        s.scope = 100;
        v.install_composer(s, cx);
        v.handle_runtime_update(
            ConversationUpdate::Draft(ConversationDraft {
                view: Default::default(),
                generation: "next".into(),
                version: 1,
                text: "next".into(),
            }),
            cx,
        );
        v.composer_result(op, true, "stale".into(), cx);
        assert_ne!(v.composer.feedback.as_deref(), Some("stale"));
    });
    h.send_text("next");
}

#[::core::prelude::v1::test]
fn ac07_english_feedback() {
    let mut h = Harness::new("/unknown");
    h.visual.simulate_keystrokes("enter");
    h.update(|v, _, _| {
        assert!(
            v.composer
                .feedback
                .as_ref()
                .unwrap()
                .contains("Command not found")
        )
    });
    let mut h = Harness::new("/compact");
    h.update(|v, _, _| v.composer.request = Some(Arc::new(|_| false)));
    h.visual.simulate_keystrokes("enter");
    h.update(|v, _, _| assert!(v.composer.feedback.as_ref().unwrap().contains("Draft kept")));
    let mut h = Harness::new("/compact");
    h.bound();
    h.visual.simulate_keystrokes("space n e x t");
    h.update(|v, _, _| {
        assert!(v.composer_turn_blocked());
        assert!(v.composer_message(None, true).unwrap().contains("Compacting context"));
    });
    let mut h = Harness::new("/compact task");
    h.update(|v, _, cx| {
        let mut s = snapshot(ProviderId::Codex, 2);
        s.entries[0].kind = Kind::Command(Args::FollowUp);
        v.install_composer(s, cx);
    });
    h.visual.simulate_keystrokes("enter");
    h.update(|v, w, cx| {
        assert!(matches!(v.composer.menu, Some(Menu::Confirm(_))) && v.composer_menu(w, 1, cx).is_some());
        let (warning, choices) = v.tail_confirmation();
        assert!(warning.contains("new task") && warning.contains("usage"));
        assert_eq!(
            choices,
            ["Compact and send", "Compact only, keep text", "Cancel"]
        );
    });
}

#[::core::prelude::v1::test]
fn skill_argument_separator_waits_for_ime_commit_and_leaves_with_the_skill() {
    let mut h = Harness::new("");
    h.visual.simulate_keystrokes("$ c h down enter");
    h.ack();
    h.update(|v, w, cx| {
        v.input.draft.update(cx, |e, cx| {
            assert_eq!(e.text, "$check");
            e.replace_and_mark_text_in_range(None, "zhong", None, w, cx);
            assert_eq!(e.text, "$checkzhong");
            e.replace_text_in_range(None, "中文", w, cx);
            assert_eq!(e.text, "$check 中文");
        });
    });
    h.ack();
    h.click("composer-remove");
    h.send_text("中文");
}

#[::core::prelude::v1::test]
fn ac05_cancel_skill_preserves_same_name_in_code() {
    let mut h = Harness::new("");
    h.visual.simulate_keystrokes("$ c h down enter");
    h.ack();
    h.update(|v, _, cx| {
        assert_eq!(v.composer.selected.as_ref().unwrap().key.source, "two");
        v.input
            .draft
            .update(cx, |e, cx| e.paste_text(" keep `$check`", cx));
    });
    h.ack();
    h.click("composer-remove");
    h.send_text(" keep `$check`");
}

#[::core::prelude::v1::test]
fn ac05_replace_plain_releases_old_action() {
    let mut h = Harness::new("");
    h.visual.simulate_keystrokes("/ c o tab");
    h.ack();
    h.update(|v, w, cx| {
        v.input.draft.update(cx, |e, cx| {
            e.replace_text_in_range(Some(0..8), "新正文", w, cx)
        })
    });
    h.send_text("新正文");
}

#[::core::prelude::v1::test]
fn image_preview_owns_zoom_keys_until_escape_without_sending_the_draft() {
    use crate::conversation_materials::{Intent, MaterialTray};
    let mut bytes = std::io::Cursor::new(Vec::new());
    ::image::DynamicImage::new_rgb8(400, 180)
        .write_to(&mut bytes, ::image::ImageFormat::Png).unwrap();
    let selected = Image::from_bytes(ImageFormat::Png, bytes.into_inner());
    let image = MaterialTray::prepare(Intent::Images(vec![selected]), 1)
        .unwrap().1.pop().unwrap();
    let mut h = Harness::new("not submitted");
    h.update(|v, w, cx| v.inspect_image(image, w, cx));
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.visual.simulate_keystrokes("enter right");
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(h.visual.debug_bounds("conversation-image-viewer").is_some());
    h.visual.simulate_keystrokes("escape");
    h.update(|v, w, cx| {
        assert!(v.composer.viewer.is_none());
        assert!(v.input.focus.is_focused(w));
        assert_eq!(v.input.draft.read(cx).text, "not submitted");
    });
    assert!(h.actions.lock().unwrap().is_empty());
    assert!(h.requests.lock().unwrap().is_empty());
}

#[::core::prelude::v1::test]
fn retired_conversation_material_cannot_be_submitted_or_fall_back_to_text() {
    use matou_native_runtime::protocol::{ComposerUpdate, MaterialRow, MaterialView};
    let mut h = Harness::new("my draft");
    h.update(|v, _, cx| {
        v.composer.material_pending = Some(42);
        v.receive_composer(ComposerUpdate::Materials(MaterialView {
            request_id: 42, older: false, newer: false, choices: vec![], scope: 7,
            generation: "g".into(), version: 1, destination: "old destination".into(),
            rows: vec![MaterialRow { id: "legacy".into(), image_id: None, name: "old card".into(),
                kind: "对话选段".into(), bytes: 9, count: 1, text: Some("old reply".into()) }],
            preview: false, blocked: false,
        }), cx);
        assert!(!v.composer.rich && !v.composer_can_send());
        assert_eq!(v.input.draft.read(cx).text, "my draft");
    });
    h.click("conversation-send");
    assert!(h.actions.lock().unwrap().is_empty());
    assert!(h.requests.lock().unwrap().is_empty());
}

#[::core::prelude::v1::test]
fn material_preview_blocks_plain_submit_then_pure_image_binds() {
    use matou_native_runtime::protocol::{ComposerUpdate, MaterialEdit, MaterialRow, MaterialView};
    let mut h = Harness::new("");
    for preview in [true, false] {
        h.update(|v, _, cx| {
            let request_id = v.composer.material_pending.unwrap_or(42);
            v.composer.material_pending = Some(request_id);
            v.receive_composer(
                ComposerUpdate::Materials(MaterialView {
                    request_id,
                    older: false,
                    newer: false,
                    choices: vec![],
                    scope: 7,
                    generation: "g".into(),
                    version: 1,
                    destination: "Codex · test · card".into(),
                    rows: vec![MaterialRow {
                        id: "image".into(),
                        image_id: Some("image".into()),
                        name: "example.png".into(),
                        kind: "image/png".into(),
                        bytes: 68,
                        count: 1,
                        text: None,
                    }],
                    preview,
                    blocked: false,
                }),
                cx,
            );
        });
        h.click("conversation-send");
        assert!(h.actions.lock().unwrap().is_empty());
        if preview {
            let mut requests = h.requests.lock().unwrap();
            assert!(matches!(
                requests.as_slice(),
                [ComposerRequest::EditMaterial(req)]
                    if matches!(&req.edit, MaterialEdit::Confirm(id) if id == "image")
            ));
            requests.clear();
        }
    }
    let Some(ComposerRequest::Submit(op)) = h.requests.lock().unwrap().pop() else {
        panic!("image without text was lost")
    };
    assert_eq!(op.binding.key.id, "materials");
    h.update(|v, _, cx| v.composer_bound(op.op_id, true, cx));
    assert!(matches!(h.actions.lock().unwrap().as_slice(),
        [ConversationAction::SubmitDraft{operation:Some(actual),..}] if *actual==op));
}

#[::core::prelude::v1::test]
fn material_refused_dispatch_does_not_latch_input() {
    let mut h = Harness::new("keep");
    h.update(|v, _, cx| {
        v.composer.request = Some(Arc::new(|_| false));
        v.material_request(matou_native_runtime::protocol::MaterialEdit::Recheck, cx);
        assert!(v.composer_can_send(), "dispatch refused but input locked");
        assert_eq!(v.input.draft.read(cx).text.as_str(), "keep");
    });
}

#[::core::prelude::v1::test]
fn material_requests_match_replies_and_recover_without_plain_fallback() {
    use matou_native_runtime::protocol::{ComposerUpdate, MaterialEdit, MaterialView};
    let mut h = Harness::new("keep");
    h.update(|v, _, cx| {
        let response = |request_id, version| {
            ComposerUpdate::Materials(MaterialView {
                request_id,
                scope: 7,
                version,
                generation: "g".into(),
                older: false,
                newer: false,
                choices: vec![],
                rows: vec![],
                preview: false,
                blocked: false,
                destination: String::new(),
            })
        };
        v.material_request(MaterialEdit::Recheck, cx);
        let first = v.composer.material_pending.unwrap();
        v.receive_composer(
            ComposerUpdate::MaterialRejected {
                scope: 7,
                request_id: first,
            },
            cx,
        );
        assert!(v.composer_can_send());
        v.composer.material_wait = true;
        v.material_request(MaterialEdit::Confirm("ticket".into()), cx);
        let second = v.composer.material_pending.unwrap();
        v.material_request(MaterialEdit::Cancel("ticket".into()), cx);
        assert_eq!(v.composer.material_pending, Some(second));
        v.receive_composer(response(first, 1), cx);
        v.receive_composer(
            ComposerUpdate::MaterialRejected {
                scope: 7,
                request_id: first,
            },
            cx,
        );
        assert_eq!(v.composer.material_pending, Some(second));
        assert!(!v.composer_can_send());
        v.receive_composer(response(second, 0), cx);
        assert!(
            v.composer.material_recover
                && v.composer.material_pending.is_none()
                && !v.composer_can_send()
        );
    });
    assert_eq!(h.requests.lock().unwrap().len(), 2);
    h.click("material-refresh");
    h.update(|v, _, cx| {
        assert!(v.composer.material_pending.is_some());
        v.composer.disconnect();
        assert!(v.composer.material_pending.is_none() && !v.composer_can_send());
        assert_eq!(v.input.draft.read(cx).text.as_str(), "keep");
    });
}

#[::core::prelude::v1::test]
fn verified_unset_effort_is_display_only_and_old_effort_expires() {
    use matou_native_core::sessions::InterfaceLocale::{Chinese, English};
    use matou_native_runtime::protocol::{ComposerUpdate, ModelOptions};
    for (locale, label) in [(English, "Not set"), (Chinese, "未指定")] {
        let mut h = Harness::new("draft");
        h.update(|v, w, cx| {
            v.strip_locale = locale;
            let catalog = |revision, model: &str, effort: &str| ComposerUpdate::Catalog {
                readback: None, plan: Default::default(),
                permission: None,
                codex_approval_change: false,
                codex_plan_change: false,
                codex_profiles: vec![],
                review_scope: None,
                codex_feedback: None,
                codex_goal: None,
                provider: ProviderId::Codex,
                scope: 7,
                revision,
                models: Some(ModelOptions {
                    source: format!("m-{revision}"),
                    option: "model".into(),
                    current: model.into(),
                    values: vec!["a".into(), "b".into()],
                }),
                speed: None,
                reasoning: Some(ModelOptions {
                    source: format!("r-{revision}"),
                    option: "effort".into(),
                    current: effort.into(),
                    values: vec!["low".into(), "high".into()],
                }),
                compact: false,
                steer: false,
                interrupt: false,
                files: false,
                references: false,
                turn: None,
            };
            v.receive_composer(catalog(2, "a", ""), cx);
            let c = v.composer.catalog.as_ref().unwrap();
            assert_eq!(v.model_label(), Some("a"));
            assert_eq!(c.entries.iter().find(|e| e.id == "model").unwrap().detail,
                       format!("a · {label}"));
            assert_eq!(
                c.entries
                    .iter()
                    .filter(|e| e.id == "effort-value"
                        && e.disabled.is_none()
                        && !e.version.is_empty()
                        && !e.label.contains('✓'))
                    .count(),
                2
            );
            assert!(v.composer.exact("high").is_none());
            let old = v.composer.key(4);
            v.receive_composer(catalog(3, "b", "low"), cx);
            v.receive_composer(catalog(2, "a", ""), cx);
            assert_eq!(
                v.composer
                    .catalog
                    .as_ref()
                    .unwrap()
                    .control
                    .model
                    .as_deref(),
                Some("b · low")
            );
            v.composer.menu = Some(Menu::ModelList(None));
            v.choose(old, false, w, cx);
            assert!(v.input.focus.is_focused(w));
        });
        assert!(h.requests.lock().unwrap().is_empty());
    }
}

#[path = "ux_tests.rs"]
mod ux_tests;

#[::core::prelude::v1::test]
fn late_material_receipt_settles_once_and_leaves_replaced_tray_alone() {
    use matou_native_runtime::protocol::{ComposerUpdate, OperationOutcome};
    for (replaced, disconnected) in [(false, false), (true, false), (false, true)] {
        let mut h = Harness::new("new");
        h.update(|v, _, cx| {
            let request = v.composer.request.clone();
            v.configure_provider(Some(
                ProviderProfile::for_provider(ProviderId::Antigravity).unwrap(),
            ));
            v.composer.connection = 1;
            v.composer.request = request;
            v.install_composer(snapshot(ProviderId::Antigravity, 2), cx);
            let mut key = v.composer.key(0);
            key.id = "materials".into();
            let op = Submit {
                selected_skill_token: false,
                feedback: None,
                goal: None,
                op_id: 901,
                generation: "g".into(),
                version: 1,
                expected_turn: None,
                binding: Binding {
                    key,
                    token: None,
                    args: 0..0,
                    consume: 0..0,
                    follow_up: false,
                },
            };
            let receipt = op.receipt(v.composer.card.as_deref().unwrap_or_default());
            v.composer_submitted(Some(op));
            v.composer.material_wait = true;
            v.composer.material_view = 42;
            let result = |op_id, outcome| ComposerUpdate::Result { receipt: receipt.clone(), op_id, outcome };
            v.receive_composer(result(901, OperationOutcome::Unknown), cx);
            if disconnected {
                v.composer.disconnect();
                v.receive_composer(result(901, OperationOutcome::Accepted), cx);
                assert_eq!(v.unconfirmed_operations().len(), 1);
                assert!(v.composer.feedback.is_none());
                return;
            }
            if replaced {
                v.composer.material_view = 43;
                v.composer.rich = true;
                v.composer.material_wait = false;
            }
            v.receive_composer(result(902, OperationOutcome::Accepted), cx);
            assert_eq!(v.unconfirmed_operations().len(), 1);
            v.receive_composer(result(901, OperationOutcome::Accepted), cx);
            assert!(v.unconfirmed_operations().is_empty());
            assert!(
                v.composer
                    .feedback
                    .as_deref()
                    .unwrap()
                    .contains("delivered")
            );
            assert_eq!(v.composer.rich, replaced);
            assert!(!v.composer.material_wait);
            v.composer.feedback = Some("later".into());
            v.receive_composer(result(901, OperationOutcome::Accepted), cx);
            assert_eq!(v.composer.feedback.as_deref(), Some("later"));
            assert_eq!(v.input.draft.read(cx).text.as_str(), "new");
        });
    }
}

#[::core::prelude::v1::test]
fn editing_body_and_repainting_cannot_unlock_the_same_setting_source() {
    use matou_native_runtime::protocol::{ComposerUpdate, OperationOutcome};
    for setting in ["model-value", "effort-value"] {
        let mut h = Harness::new("draft");
        h.update(|v, w, cx| {
            let menu = |revision, source| {
                let mut s = snapshot(ProviderId::Codex, revision);
                s.entries.push(entry(setting, source, Kind::Model));
                s
            };
            v.install_composer(menu(2, "read-a"), cx);
            let op = Submit {
                selected_skill_token: false,
                feedback: None,
                goal: None,
                op_id: 501,
                generation: "g".into(),
                version: 1,
                expected_turn: None,
                binding: Binding {
                    key: v.composer.key(3),
                    token: None,
                    args: 0..0,
                    consume: 0..0,
                    follow_up: false,
                },
            };
            let receipt = op.receipt(v.composer.card.as_deref().unwrap_or_default());
            v.composer_submitted(Some(op));
            v.receive_composer(
                ComposerUpdate::Result {
                    receipt,
                    op_id: 501,
                    outcome: OperationOutcome::Unknown,
                },
                cx,
            );
            v.handle_runtime_update(
                ConversationUpdate::Draft(ConversationDraft {
                    view: Default::default(),
                    generation: "g".into(),
                    version: 2,
                    text: "edited".into(),
                }),
                cx,
            );
            v.install_composer(menu(3, "read-a"), cx);
            let pane = if setting == "model-value" { Menu::ModelList(None) } else { Menu::Efforts };
            v.composer.menu = Some(pane.clone());
            v.choose(v.composer.key(3), false, w, cx);
            assert!(v.composer.pending.is_none());
            v.install_composer(menu(4, "read-b"), cx);
            v.composer.menu = Some(pane);
            v.choose(v.composer.key(3), false, w, cx);
            assert!(v.composer.pending.is_some());
        });
        assert_eq!(h.requests.lock().unwrap().len(), 1);
    }
}

#[::core::prelude::v1::test]
fn live_catalog_shell_and_known_are_distinct() {
    let mut c = Composer::default();
    c.connection = 1;
    let mut snap = snapshot(ProviderId::Codex, 1);
    let mut skill = entry("inspect", "repo", Kind::Skill);
    skill.disabled = Some("当前版本未接入".into());
    skill.exact_only = true;
    snap.entries.push(skill);
    c.install(snap);
    for text in ["$PATH", "echo $PATH", "$HOME/src", "`echo $review`"] {
        assert!(
            matches!(c.plan(InterfaceLocale::Chinese, text), Ok(Plan::Text)),
            "{text}"
        );
    }
    assert!(matches!(
        c.plan(InterfaceLocale::Chinese, "$inspect"),
        Err("当前版本未接入")
    ));
    assert!(
        matches!(c.plan(InterfaceLocale::Chinese, "/inspect"),Err(reason) if reason.contains("没有找到"))
    );
}

fn live_wire(
    v: &mut ConversationView,
    cx: &mut Context<ConversationView>,
    scope: u64,
    revision: u64,
) {
    catalog_wire(v, cx, scope, revision, ProviderId::Codex);
}

fn catalog_wire(
    v: &mut ConversationView,
    cx: &mut Context<ConversationView>,
    scope: u64,
    revision: u64,
    provider: ProviderId,
) {
    v.receive_composer(
        matou_native_runtime::protocol::ComposerUpdate::Catalog {
            readback: None, plan: Default::default(),
            permission: None,
            codex_approval_change: false,
            codex_plan_change: false,
            codex_profiles: vec![],
            review_scope: None,
            codex_feedback: None,
            codex_goal: None,
            scope,
            revision,
            provider,
            models: None,
            speed: None,
            reasoning: None,
            compact: false,
            steer: false,
            interrupt: false,
            files: false,
            references: false,
            turn: None,
        },
        cx,
    );
}

#[::core::prelude::v1::test]
fn tray_changes_preserve_the_insert_point_and_selection_between_multibyte_characters() {
    let mut h = Harness::new("看 @中文 末尾");
    let updated = |version| ConversationUpdate::Draft(ConversationDraft {
        view: Default::default(),
        generation: "g".into(), version, text: "看  末尾".into(),
    });
    h.visual.simulate_keystrokes("left left left");
    h.update(|v, _, cx| {
        assert_eq!(v.input.draft.read(cx).composer_cursor(), Some("看 @中文".len()));
        v.handle_runtime_update(updated(2), cx);
        assert_eq!(v.input.draft.read(cx).composer_cursor(), Some("看 ".len()));
        v.handle_runtime_update(updated(3), cx);
        assert_eq!(v.input.draft.read(cx).composer_cursor(), Some("看 ".len()));
    });
    h.visual.simulate_keystrokes("shift-right");
    h.update(|v, _, cx| v.handle_runtime_update(updated(4), cx));
    h.visual.simulate_keystrokes("z");
    h.update(|v, _, cx| assert_eq!(v.input.draft.read(cx).text, "看 z末尾"));
}

#[::core::prelude::v1::test]
fn local_git_preview_preserves_text_and_rejects_late_and_cross_card_results() {
    use matou_native_runtime::protocol::{ComposerUpdate, GitChanges, GitPatch};
    let mut h = Harness::new("draft, not a review");
    h.update(|v, _, cx| {
        live_wire(v, cx, 7, 2);
        assert!(matches!(v.composer.plan(v.strip_locale, "/diff"), Ok(Plan::Open(_))));
        assert!(v.composer.plan(v.strip_locale, "/diff ../other").is_err());
    });
    h.click("composer-plus");
    h.click("composer-row-1");
    let Some(ComposerRequest::ViewDiff { request_id, .. }) = h.requests.lock().unwrap().pop()
        else { panic!("missing read-only request") };
    let reply = |scope, request_id| ComposerUpdate::Diff {
        scope, request_id,
        changes: GitChanges::Patch {
            unstaged: GitPatch { text: String::new(), partial: false },
            staged: GitPatch { text: "diff --git a/test b/test\n@@ -1 +1 @@\n-a\n+b\n".repeat(50), partial: false },
        },
    };
    h.update(|v, _, cx| {
        v.receive_composer(reply(8, request_id), cx);
        v.receive_composer(reply(7, request_id + 1), cx);
        assert!(v.composer.diff.is_none());
        v.receive_composer(reply(7, request_id), cx);
        assert!(matches!(v.composer.diff, Some(diff::Preview::Patches { active: 1, .. })));
    });
    h.visual.simulate_keystrokes("down enter tab");
    h.update(|v, _, _| assert!(matches!(v.composer.diff, Some(diff::Preview::Patches { active: 0, .. }))));
    h.click("git-tab-1");
    h.visual.simulate_keystrokes("escape");
    h.update(|v, w, cx| {
        v.receive_composer(reply(7, request_id), cx);
        assert!(v.composer.diff.is_none() && v.composer.menu.is_none());
        assert!(v.input.focus.is_focused(w));
        assert_eq!(v.input.draft.read(cx).text, "draft, not a review");
        let c = v.composer.catalog.as_mut().unwrap();
        for word in ["diff", "export"] {
            c.entries.push(entry(word, "another", Kind::Command(Args::None)));
        }
        assert!(v.composer.plan(v.strip_locale, "/diff").is_err());
        assert!(v.composer.plan(v.strip_locale, "/export").is_err());
    });
    assert!(h.requests.lock().unwrap().is_empty());
    assert!(h.actions.lock().unwrap().is_empty());
}

#[::core::prelude::v1::test]
fn local_export_uses_visible_text_at_click_and_preserves_the_draft() {
    use matou_native_runtime::conversation::{
        ConversationEvent as E, EventEnvelope, EventMeta, MessageRole, TurnEndReason,
    };
    let mut h = Harness::new("my private draft");
    let event = |sequence, event| EventEnvelope {
        meta: EventMeta {
            provider: ProviderId::Codex, card_id: "here".into(), session_id: "s".into(),
            generation: 1, sequence,
        },
        event,
    };
    let message = |role, id: &str, text: &str| E::MessageDone {
        item_id: id.into(), turn_id: "t".into(), role, text: text.into(),
    };
    h.update(|v, _, cx| {
        v.composer.card = Some("here".into());
        live_wire(v, cx, 7, 2);
        assert!(v.composer.plan(v.strip_locale, "/export").is_err());
        for (n, e) in [
            E::TurnStarted { turn_id: "t".into() },
            message(MessageRole::User, "u", "请求"),
            message(MessageRole::System, "s", "internal"),
            E::ToolStarted { tool_id: "call".into(), item_id: "tool".into(), name: "Read".into(),
                input: serde_json::json!({"file":"private"}), activity: None },
            message(MessageRole::Assistant, "a", "A **reply**"),
            E::TurnEnded { turn_id: "t".into(), reason: TurnEndReason::Completed, detail: None },
        ].into_iter().enumerate() {
            v.apply(event(n as u64 + 1, e), cx);
        }
        assert!(matches!(v.composer.plan(v.strip_locale, "/export"), Ok(Plan::Open(_))));
        assert!(v.composer.plan(v.strip_locale, "/export /review").is_err());
    });
    h.click("composer-plus");
    h.click("composer-row-0");
    assert!(h.cx.did_prompt_for_new_path());
    h.update(|v, _, cx| {
        v.apply(event(7, message(MessageRole::User, "late", "not approved")), cx);
        live_wire(v, cx, 7, 3);
    });
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("会话.md");
    h.cx.simulate_new_path_selection(|_| Some(path.clone()));
    h.cx.run_until_parked();
    let saved = std::fs::read_to_string(path).unwrap();
    assert!(saved.contains("## You\n\n请求\n\n## Assistant\n\nA **reply**"), "{saved}");
    assert!(!["internal", "private", "not approved"].iter().any(|word| saved.contains(word)));
    h.click("composer-plus");
    h.click("composer-row-0");
    assert!(h.cx.did_prompt_for_new_path());
    h.update(|v, _, cx| live_wire(v, cx, 8, 4));
    let other = temp.path().join("wrong-card.md");
    h.cx.simulate_new_path_selection(|_| Some(other.clone()));
    h.cx.run_until_parked();
    assert!(!other.exists());
    h.update(|v, _, cx| assert_eq!(v.input.draft.read(cx).text, "my private draft"));
    assert!(h.requests.lock().unwrap().is_empty());
}

#[::core::prelude::v1::test]
fn live_catalog_copy_needs_a_complete_reply() {
    let mut h = Harness::new("keep my draft");
    h.update(|v, _, cx| {
        live_wire(v, cx, 7, 2);
        let entries = &v.composer.catalog.as_ref().unwrap().entries;
        assert!(
            entries
                .iter()
                .any(|e| e.id == "local-copy" && e.disabled.is_some())
        );
    });
}

#[::core::prelude::v1::test]
fn restored_copy_uses_the_bound_body_and_expires_before_the_next_answer() {
    for provider in [ProviderId::Codex, ProviderId::Claude, ProviderId::Antigravity, ProviderId::Dsh] {
        check_restored_copy(provider);
    }
}

fn check_restored_copy(provider: ProviderId) {
    use matou_native_runtime::conversation::{
        ConversationEvent, EventEnvelope, EventMeta,
        history::{HistoryItemKind, HistoryResult, HistoryRow, ReplayBinding, ReplayPage},
    };
    let mut h = Harness::for_provider("unsent draft", provider);
    let copy_key = |v: &ConversationView| {
        let catalog = v.composer.catalog.as_ref().unwrap();
        v.composer.key(catalog.entries.iter().position(|e| e.kind == Kind::CopyReply).unwrap())
    };
    let writes = Arc::new(Mutex::new(Vec::new()));
    let sink = writes.clone();
    h.update(|v, _, cx| {
        v.composer.card = Some("here".into());
        v.composer.clipboard = Some(Box::new(move |body| {
            sink.lock().unwrap().push(body.to_owned());
            true
        }));
        catalog_wire(v, cx, 7, 2, provider);
        v.bind_history(ReplayBinding {
            provider,
            session_id: "s".into(),
            generation: 5,
            snapshot: "bound".into(),
            read_on_mount: true,
        }, cx);
        assert!(v.composer.lookup(&copy_key(v)).is_none());
    });
    let Some(ConversationAction::ReadHistory { request: Some(request), .. }) =
        h.actions.lock().unwrap().pop() else { panic!("expected history read") };
    h.update(|v, _, cx| {
        v.handle_runtime_update(ConversationUpdate::HistoryResult {
            request,
            result: HistoryResult::Page(ReplayPage {
                final_reply: Some("saved".into()),
                snapshot: "bound".into(),
                images: vec![],
                rows: vec![HistoryRow {
                    timestamp_ms: None,
                    id: "answered".into(),
                    kind: HistoryItemKind::User,
                    payload: serde_json::json!({"questionReply":[
                        {"prompt":"格式？","answer":"PDF"},{"prompt":"附加？","answer":"已跳过"}]}),
                }, HistoryRow {
                    timestamp_ms: None,
                    id: "saved".into(),
                    kind: HistoryItemKind::Assistant,
                    payload: serde_json::json!("entire\n正文"),
                }],
                earlier: None, later: None, oldest: None, gap: None,
            }),
        }, cx);
        assert_eq!(v.loaded_chat_text().next().unwrap().1, "格式？\nPDF\n\n附加？\n已跳过");
    });
    h.click("composer-plus");
    h.update(|v, w, cx| {
        let before = copy_key(v);
        assert!(!v.composer.rows("unsent draft", cx).iter().any(|i| v.composer.row_key(*i) == before));
        assert!(v.composer.lookup(&before).is_some());
        v.copy_reply(w,cx);
        assert_eq!(v.input.draft.read(cx).text, "unsent draft");
        let other = if provider == ProviderId::Dsh { ProviderId::Codex } else { ProviderId::Dsh };
        assert!(v.replay.final_reply(other).is_none());
        v.browse(w, cx);
        let event = |card: &str| EventEnvelope {
            meta: EventMeta {
                provider, card_id: card.into(), session_id: "s".into(),
                generation: 5, sequence: 2,
            },
            event: ConversationEvent::MessageDelta {
                turn_id: "next".into(), item_id: "new".into(), text: "partial".into(),
            },
        };
        v.apply(event("other"), cx);
        assert!(v.composer.lookup(&before).is_some());
        v.apply(event("here"), cx);
        assert!(v.composer.lookup(&copy_key(v)).is_none());
        v.choose(before, false, w, cx);
    });
    assert_eq!(*writes.lock().unwrap(), ["entire\n正文"]);
}

#[::core::prelude::v1::test]
fn live_catalog_copy_uses_only_the_visible_completed_reply() {
    use matou_native_runtime::conversation::{
        ConversationEvent as E, EventEnvelope, EventMeta, MessageRole, TurnEndReason,
    };
    let mut h = Harness::new("draft and attachments");
    let writes = Arc::new(Mutex::new(Vec::new()));
    let sink = writes.clone();
    let event = |sequence, event| EventEnvelope {
        meta: EventMeta {
            provider: ProviderId::Codex,
            card_id: "here".into(),
            session_id: "s".into(),
            generation: 1,
            sequence,
        },
        event,
    };
    let start = || E::TurnStarted {
        turn_id: "t".into(),
    };
    let done = |id: &str, text: &str| E::MessageDone {
        item_id: id.into(),
        turn_id: "t".into(),
        role: MessageRole::Assistant,
        text: text.into(),
    };
    let end = || E::TurnEnded {
        turn_id: "t".into(),
        reason: TurnEndReason::Completed,
        detail: None,
    };
    h.update(|v, _, cx| {
        v.composer.card = Some("here".into());
        v.composer.clipboard = Some(Box::new(move |body| {
            sink.lock().unwrap().push(body.to_owned());
            true
        }));
        live_wire(v, cx, 7, 2);
        v.composer.rich = true;
        for (n, e) in [
            start(),
            E::MessageDone {
                item_id: "injected".into(),
                turn_id: "t".into(),
                role: MessageRole::System,
                text: "private context".into(),
            },
            done("before", "process"),
            E::ToolStarted {
                tool_id: "a".into(),
                item_id: "tool".into(),
                name: "read".into(),
                input: serde_json::json!({"text":"secret"}),
                activity: None,
            },
            E::ToolOutput {
                tool_id: "a".into(),
                chunk: "hidden".into(),
            },
            E::MessageDelta {
                turn_id: "t".into(),
                item_id: "reply".into(),
                text: "partial".into(),
            },
            done("reply", "complete\n正文"),
        ]
        .into_iter()
        .enumerate()
        {
            v.apply(event(n as u64 + 1, e), cx);
        }
        assert!(v.composer.lookup(&v.composer.key(0)).is_none());
        v.apply(event(8, end()), cx);
        assert!(v.composer.lookup(&v.composer.key(0)).is_some());
    });
    h.click("composer-plus");
    h.visual.simulate_keystrokes("escape");
    assert!(writes.lock().unwrap().is_empty());
    h.click("composer-plus");
    h.update(|v,w,cx|v.copy_reply(w,cx));
    assert_eq!(*writes.lock().unwrap(), ["complete\n正文"]);
    h.update(|v, w, cx| {
        assert_eq!(v.input.draft.read(cx).text, "draft and attachments");
        assert!(v.composer.rich && v.input.focus.is_focused(w));
        assert!(
            v.composer
                .feedback
                .as_deref()
                .unwrap()
                .contains("requested")
        );
        v.composer.clipboard = Some(Box::new(|_| false));
        v.browse(w, cx);
        let old = v.composer.key(0);
        v.copy_reply(w,cx);
        assert_eq!(v.composer.feedback.as_deref(), Some("Copy failed"));
        v.composer.clipboard = Some(Box::new(|_| panic!("stale copy")));
        v.browse(w, cx);
        v.apply(event(9, start()), cx);
        v.apply(
            event(
                10,
                E::MessageDelta {
                    turn_id: "t".into(),
                    item_id: "unfinished".into(),
                    text: "partial".into(),
                },
            ),
            cx,
        );
        v.apply(event(11, end()), cx);
        v.choose(old.clone(), false, w, cx);
        assert!(v.composer.lookup(&v.composer.key(0)).is_none());
        live_wire(v, cx, 8, 3);
        v.choose(old, false, w, cx);
        assert!(v.composer.lookup(&v.composer.key(0)).is_none());
    });
    assert!(h.actions.lock().unwrap().is_empty());
    assert!(h.requests.lock().unwrap().is_empty());
    assert_eq!(writes.lock().unwrap().len(), 1);
}

#[::core::prelude::v1::test]
fn live_catalog_exact_only_revoke_reconnect_and_same_number_late() {
    use matou_native_runtime::protocol::{
        CommandSource, ComposerUpdate, DiscoveredCommand, Discovery,
    };
    let mut h = Harness::new("");
    let update = |scope, sequence, names: Vec<String>| ComposerUpdate::Discovery {
        scope,
        sequence,
        snapshot: Discovery::Ready(
            names
                .into_iter()
                .map(|name| DiscoveredCommand {
                    skill_ticket: None,
                    name,
                    source: CommandSource::Project,
                })
                .collect(),
        ),
    };
    h.update(|v, _, cx| {
        live_wire(v, cx, 7, 2);
        let mut names: Vec<_> = (0..1002).map(|i| format!("skill{i}")).collect();
        names.extend(["审查".into(), "review".into()]);
        v.receive_composer(update(7, 1, names), cx);
        for (text, expected) in [
            ("$skill1001", 1),
            ("$审查", 1),
            ("$review", 1),
            ("/review", 1),
            ("$sk", 0),
            ("/复制上一条回复", 1),
            ("/Copy last reply", 1),
            ("/copy", 0),
        ] {
            let r = trigger(text, text.len()).unwrap();
            v.composer.menu = Some(Menu::Token(r));
            let rows = v.composer.rows(text, cx);
            assert_eq!(rows.len(), expected, "{text}");
            assert!(rows.iter().all(|&i| v.composer.entry(i).disabled.is_some()));
        }
        v.receive_composer(update(7, 2, vec![]), cx);
        v.receive_composer(update(7, 1, vec!["late".into()]), cx);
        live_wire(v, cx, 8, 3);
        v.receive_composer(update(8, 1, vec!["current".into()]), cx);
        v.receive_composer(update(7, 1, vec!["old".into()]), cx);
        v.receive_composer(update(7, 99, vec!["late".into()]), cx);
        let c = v.composer.catalog.as_ref().unwrap();
        assert_eq!(
            c.entries
                .iter()
                .filter(|e| e.id == "discovered")
                .map(|e| e.native.as_str())
                .collect::<Vec<_>>(),
            ["current"]
        );
        v.composer.disconnect();
        v.receive_composer(update(8, 2, vec!["lost".into()]), cx);
        assert!(v.composer.discovery.is_none());
    });
    assert!(h.requests.lock().unwrap().is_empty());
}

#[::core::prelude::v1::test]
fn live_catalog_slash_search_keeps_dollar_read_only_and_native_first() {
    use matou_native_runtime::protocol::{
        CommandSource, ComposerUpdate, DiscoveredCommand, Discovery,
    };
    for (name, native) in [("review", false), ("review", true), ("model", true)] {
        let draft = format!("/{name}");
        let mut h = Harness::new(&draft);
        h.visual.simulate_keystrokes("end");
        let update = |sequence, enabled| ComposerUpdate::Discovery {
            scope: 7,
            sequence,
            snapshot: Discovery::Ready(if enabled {
                vec![DiscoveredCommand {
                    skill_ticket: None,
                    name: name.into(),
                    source: CommandSource::Personal,
                }]
            } else {
                vec![]
            }),
        };
        h.update(|v, w, cx| {
            let mut s = snapshot(ProviderId::Codex, 2);
            if !native {
                s.entries.retain(|e| e.native != name);
            }
            if name == "model" {
                s.control.model = Some("a".into());
                s.entries
                    .push(entry("model-value", "settings", Kind::Model));
            }
            v.install_composer(s, cx);
            v.receive_composer(update(1, true), cx);
            v.composer.menu = Some(Menu::Token(0..draft.len()));
            let rows = v.composer.rows(&draft, cx);
            assert_eq!(rows.len(), 1 + usize::from(native));
            let skill = v.composer.entry(*rows.last().unwrap());
            assert_eq!(skill.label, format!("${name}"));
            assert_eq!(skill.source, "Personal");
            assert!(skill.disabled.is_some());
            assert_eq!(v.composer.entry(rows[0]).kind == Kind::Skill, !native);
            assert_eq!(
                v.composer.plan(InterfaceLocale::English, &draft).is_ok(),
                name == "model"
            );
            assert!(
                v.composer
                    .plan(InterfaceLocale::English, &format!("${name}"))
                    .is_err()
            );
            w.focus(&v.input.focus);
            cx.notify();
        });
        if native {
            h.visual.simulate_keystrokes("down");
        }
        h.visual.simulate_keystrokes("tab enter");
        h.click(if native {
            "composer-row-1"
        } else {
            "composer-row-0"
        });
        h.update(|v, w, cx| {
            assert_eq!(v.input.draft.read(cx).text, draft);
            assert!(v.composer.selected.is_none() && v.composer.submitted.is_none());
            assert!(v.input.focus.is_focused(w));
            assert_eq!(
                v.input.draft.read(cx).composer_cursor(),
                Some(draft.len()),
                "cursor {name}"
            );
            assert!(v.composer.menu.is_some(), "closed {name}");
            v.composer.activate(0);
            v.composer.navigated = false;
            cx.notify();
        });
        h.visual.simulate_keystrokes("enter");
        h.update(|v, _, cx| {
            if name == "model" {
                assert!(matches!(v.composer.menu, Some(Menu::Models)));
            } else {
                assert_eq!(
                    v.composer.selected.is_some(),
                    native,
                    "{name} {:?} menu={} active={}",
                    v.composer.feedback,
                    v.composer.menu.is_some(),
                    v.composer.active
                );
            }
            v.receive_composer(update(2, false), cx);
            v.composer.menu = Some(Menu::Token(0..draft.len()));
            assert_eq!(v.composer.rows(&draft, cx).len(), usize::from(native));
        });
        assert!(h.requests.lock().unwrap().is_empty());
        let actions = h.actions.lock().unwrap();
        if name == "model" {
            // Opening the picker consumes just the slash token. The only
            // outbound action must be a draft clear, never a submission.
            assert!(
                matches!(actions.as_slice(), [ConversationAction::EditDraft { text, .. }] if text.is_empty())
            );
        } else {
            assert!(actions.is_empty());
        }
    }
}

fn codex_menu(revision: u64, running: bool, model: &str, effort: &str) -> matou_native_runtime::protocol::ComposerUpdate {
    setting_menu(ProviderId::Codex, revision, running, model, effort)
}

fn setting_menu(provider: ProviderId, revision: u64, running: bool, model: &str, effort: &str) -> matou_native_runtime::protocol::ComposerUpdate {
    use matou_native_runtime::protocol::{ComposerUpdate, ModelOptions};
    ComposerUpdate::Catalog {
        readback: None, plan: Default::default(),
        permission: None,
        codex_approval_change: false,
        codex_plan_change: false,
        codex_profiles: vec![],
        review_scope: None,
        codex_feedback: None,
        codex_goal: None,
        provider,
        scope: 7,
        revision,
        models: Some(ModelOptions {
            source: "verified:model".into(),
            option: "model".into(),
            current: model.into(),
            values: vec!["a".into(), "b".into()],
        }),
        speed: None,
        reasoning: Some(ModelOptions {
            source: "verified:effort".into(),
            option: "effort".into(),
            current: effort.into(),
            values: vec!["low".into(), "high".into()],
        }),
        compact: false,
        steer: running && provider == ProviderId::Codex,
        interrupt: running,
        files: false,
        references: false,
        turn: running.then(|| "turn".into()),
    }
}

#[::core::prelude::v1::test]
fn vim_is_card_local_and_edits_the_same_unicode_draft_without_sending() {
    use crate::rename_input::composer_vim::Mode;
    use matou_native_runtime::protocol::{CommandItem, CommandMenu, ComposerUpdate};
    let mut h = Harness::new("/vim");
    h.visual.simulate_keystrokes("end");
    h.update(|v, _, cx| {
        v.composer.menu = Some(Menu::Token(0..4));
        v.receive_composer(
            ComposerUpdate::Commands {
                scope: 7,
                sequence: 7,
                menu: CommandMenu::Ready(vec![CommandItem {
                    name: "vim".into(),
                    description: "Toggle Vim".into(),
                    panel: false,
                }]),
            },
            cx,
        );
    });
    h.visual.simulate_keystrokes("enter");
    h.update(|v, _, cx| {
        assert_eq!(v.composer.vim, Mode::Insert);
        v.input
            .draft
            .update(cx, |e, cx| e.complete_word(0..0, "草稿👩‍💻", cx));
    });
    h.visual.simulate_keystrokes("escape x 0 l i a");
    h.update(|v, _, cx| {
        assert_eq!(v.input.draft.read(cx).text, "草a稿");
        assert_eq!(v.composer.vim, Mode::Insert);
    });
    h.visual.simulate_keystrokes("escape d d");
    h.update(|v, _, cx| {
        assert_eq!(v.input.draft.read(cx).text, "");
        v.composer.lose_owner();
        assert_eq!(v.composer.vim, Mode::Off);
    });
    assert!(
        !h.actions
            .lock()
            .unwrap()
            .iter()
            .any(|a| matches!(a, ConversationAction::SubmitDraft { .. }))
    );
}

#[::core::prelude::v1::test]
fn fast_uses_the_current_threads_speed_options_and_never_sends_a_prompt() {
    use matou_native_runtime::protocol::{CommandItem, CommandMenu, ComposerUpdate, ModelOptions};
    let mut h = Harness::new("/fast");
    h.visual.simulate_keystrokes("end");
    h.update(|v, _, cx| {
        let mut catalog = codex_menu(2, false, "a", "low");
        if let ComposerUpdate::Catalog { speed, .. } = &mut catalog {
            *speed = Some(ModelOptions {
                source: "verified:speed".into(),
                option: "serviceTier".into(),
                current: "default".into(),
                values: vec!["default".into(), "priority".into()],
            });
        }
        v.receive_composer(catalog, cx);
        v.composer.menu = Some(Menu::Token(0..5));
        v.receive_composer(
            ComposerUpdate::Commands {
                scope: 7,
                sequence: 2,
                menu: CommandMenu::Ready(vec![CommandItem {
                    name: "fast".into(),
                    description: "Set speed".into(),
                    panel: false,
                }]),
            },
            cx,
        );
    });
    h.visual.simulate_keystrokes("enter");
    h.update(|v, _, cx| {
        assert!(matches!(v.composer.menu, Some(Menu::Speeds)));
        assert_eq!(v.composer.rows("", cx).len(), 2);
        assert_eq!(v.input.draft.read(cx).text, "");
    });
    h.visual.simulate_keystrokes("down enter");
    let requests = h.requests.lock().unwrap();
    let submitted = requests
        .iter()
        .filter_map(|r| match r {
            ComposerRequest::Submit(op) => Some(op),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(
        matches!(&submitted[..], [op] if op.binding.key.id == "speed-value"
        && op.binding.key.source == "verified:speed" && op.binding.key.version == "priority"
        && op.binding.token.is_none() && op.binding.consume.is_empty())
    );
    assert!(matches!(h.actions.lock().unwrap().as_slice(),
        [ConversationAction::EditDraft { text, .. }] if text.is_empty()));
}

#[::core::prelude::v1::test]
fn model_search_drill_back_and_replaced_menu_leave_the_chat_draft_alone() {
    use matou_native_runtime::protocol::ComposerUpdate;
    let mut h = Harness::new("unfinished");
    let menu = |revision| {
        let mut update = codex_menu(revision, false, "flash", "high");
        if let ComposerUpdate::Catalog { models: Some(m), .. } = &mut update {
            m.values = ["a-pro", "plus-ro", "flash", "Pro 2", "extended-name-for-very-long-internal-testing-model-2026-12-16"].map(String::from).to_vec();
            if revision == 3 { m.values.reverse(); }
        }
        update
    };
    h.update(|v, _, cx| v.receive_composer(menu(2), cx));
    h.click("composer-current-model");
    h.visual.simulate_keystrokes("down enter");
    h.update(|v, _, _| {
        assert!(matches!(v.composer.menu, Some(Menu::Efforts)));
        assert_eq!(v.composer.active, 1);
    });
    h.visual.simulate_keystrokes("shift-tab up enter");
    h.update(|v, w, cx| {
        assert!(v.composer.menu.as_ref().unwrap().search().unwrap().read(cx).focus.is_focused(w));
        assert_eq!(v.composer.active, 2);
    });
    h.visual.update(|w, cx| w.draw(cx).clear());
    let width = h.visual.debug_bounds("composer-menu").unwrap().size.width;
    assert!(width > px(240.) && width <= px(420.));
    h.visual.simulate_keystrokes("z z enter");
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert_eq!(h.visual.debug_bounds("composer-menu").unwrap().size.width, width);
    h.update(|v, _, cx| assert!(v.composer.rows("", cx).is_empty()));
    h.click("composer-model-clear");
    h.visual.simulate_keystrokes("p r o");
    h.update(|v, _, cx| {
        let rows = v.composer.rows("", cx);
        assert_eq!(v.composer.entry(rows[0]).native, "Pro 2");
        assert_eq!(v.composer.entry(rows[1]).native, "a-pro");
        assert_eq!(v.input.draft.read(cx).text, "unfinished");
    });
    h.visual.simulate_keystrokes("escape escape");
    h.update(|v, w, _| assert!(v.input.focus.is_focused(w) && v.composer.menu.is_none()));
    h.click("composer-current-model");
    h.visual.simulate_keystrokes("enter down");
    h.update(|v, _, cx| v.receive_composer(menu(3), cx));
    h.visual.simulate_keystrokes("enter");
    assert!(h.actions.lock().unwrap().is_empty() && h.requests.lock().unwrap().is_empty());
    h.visual.simulate_keystrokes("p r o tab");
    h.update(|v, w, cx| {
        assert!(v.input.focus.is_focused(w) && v.composer.menu.is_none());
        assert_eq!(v.input.draft.read(cx).text, "unfinished");
    });
    let requests = h.requests.lock().unwrap();
    assert!(matches!(&requests[..], [ComposerRequest::Submit(op)]
        if op.binding.key.version == "Pro 2" && op.binding.key.revision == 3));
    assert!(h.actions.lock().unwrap().is_empty());
}

#[::core::prelude::v1::test]
fn native_review_confirms_the_exact_range_and_never_sends_a_canceled_or_malformed_command() {
    use matou_native_runtime::protocol::{ComposerUpdate, ReviewTarget};
    let review = |text: &str| {
        let mut h = Harness::new(text);
        h.update(|v, _, cx| {
            let mut menu = codex_menu(2, false, "a", "low");
            if let ComposerUpdate::Catalog { review_scope, .. } = &mut menu {
                *review_scope = Some(matou_native_runtime::protocol::ReviewAccess::Ready("codex-approval:1:2".into()));
            }
            v.receive_composer(menu, cx);
        });
        h
    };
    let draft = "/review --base release/next";
    let mut disabled = review("/review");
    disabled.update(|v, _, cx| {
        let mut menu = codex_menu(3, false, "a", "low");
        if let ComposerUpdate::Catalog { review_scope, .. } = &mut menu {
            *review_scope = Some(matou_native_runtime::protocol::ReviewAccess::SandboxUnavailable);
        }
        v.receive_composer(menu, cx);
    });
    disabled.click("conversation-send");
    disabled.update(|v, _, cx| {
        assert!(v.composer.feedback.as_deref().is_some_and(|s| s.contains("sandbox")));
        assert_eq!(v.input.draft.read(cx).text, "/review");
    });
    assert!(disabled.requests.lock().unwrap().is_empty() && disabled.actions.lock().unwrap().is_empty());
    let mut h = review(draft);
    h.visual.simulate_keystrokes("enter");
    h.update(|v, _, _| {
        assert!(
            v.composer.menu.is_none(),
            "codex-review must start directly without a confirmation dialog"
        );
    });
    let Some(ComposerRequest::Submit(op)) = h.requests.lock().unwrap().pop() else { panic!("review") };
    assert_eq!(op.binding.review_target(draft), Some(ReviewTarget::BaseBranch { branch: "release/next".into() }));
    assert!(h.actions.lock().unwrap().is_empty());

    // Clicking codex-review from the + menu also starts directly without confirmation, preserving draft text.
    let mut from_menu = review("keep draft");
    let mut review_idx = None;
    from_menu.update(|v, w, cx| {
        v.browse(w, cx);
        let rows = v.composer.rows("", cx);
        review_idx = rows
            .iter()
            .position(|&i| v.composer.entry(i).id == "codex-review");
    });
    let review_idx = review_idx.expect("codex-review in + menu");
    from_menu.visual.update(|w, cx| w.draw(cx).clear());
    let selector: &'static str = Box::leak(format!("composer-row-{review_idx}").into_boxed_str());
    from_menu.click(selector);
    from_menu.update(|v, _, cx| {
        assert!(
            v.composer.menu.is_none(),
            "+ menu codex-review must not open Menu::Confirm"
        );
        assert_eq!(v.input.draft.read(cx).text, "keep draft");
    });
    let Some(ComposerRequest::Submit(menu_op)) = from_menu.requests.lock().unwrap().pop() else {
        panic!("+ menu review must submit directly")
    };
    assert_eq!(
        menu_op.binding.review_target("keep draft"),
        Some(ReviewTarget::UncommittedChanges)
    );
    for invalid in ["/review --base", "/review --commit HEAD", "/review --base main --commit 0123456", "/review\nordinary message"] {
        let mut h = review(invalid);
        h.visual.simulate_keystrokes("enter");
        h.update(|v, _, cx| {
            assert_eq!(v.input.draft.read(cx).text, invalid);
            assert!(v.composer.menu.is_none() && v.composer.feedback.is_some());
        });
        assert!(h.actions.lock().unwrap().is_empty() && h.requests.lock().unwrap().is_empty());
    }
}

fn running_codex() -> Harness {
    let mut h = Harness::new("keep this draft");
    h.update(|v, _, cx| {
        v.strip_locale = InterfaceLocale::Chinese;
        v.set_engine(EngineState::Ready {
            idle: false, root_running: true, waiting: false, background_tasks: 0,
        }, cx);
        v.receive_composer(codex_menu(2, true, "a", "low"), cx);
    });
    h.click("composer-current-model");
    h.click("composer-row-0");
    h.click("composer-row-1");
    h.update(|v, _, _| {
        assert_eq!(v.model_label(), Some("下轮生效 · b"));
        assert_eq!(v.composer.catalog.as_ref().unwrap().control.model.as_deref(), Some("a · low"));
        assert!(v.composer_can_send() && v.composer_can_stop());
    });
    assert!(h.requests.lock().unwrap().is_empty());
    h
}

#[::core::prelude::v1::test]
fn codex_next_setting_last_choice_waits_for_completion_and_verified_readback() {
    use matou_native_runtime::conversation::{ConversationEvent, EventEnvelope, EventMeta, TurnEndReason};
    use matou_native_runtime::protocol::{ComposerUpdate, OperationOutcome};

    for reason in [TurnEndReason::Completed, TurnEndReason::Interrupted, TurnEndReason::Failed] {
        let mut h = running_codex();
        h.click("composer-current-model");
        h.click("composer-row-1");
        h.click("composer-row-1");
        h.update(|v, _, cx| {
            assert_eq!(v.model_label(), Some("下轮生效 · high"));
            v.apply(EventEnvelope {
                meta: EventMeta {
                    provider: ProviderId::Codex, card_id: "card".into(),
                    session_id: "s".into(), generation: 1, sequence: 10,
                },
                event: ConversationEvent::TurnEnded { turn_id: "turn".into(), reason, detail: None },
            }, cx);
            v.set_engine(EngineState::Ready {
                idle: true, root_running: false, waiting: false, background_tasks: 0,
            }, cx);
            v.receive_composer(codex_menu(3, false, "a", "low"), cx);
        });
        let Some(ComposerRequest::Submit(op)) = h.requests.lock().unwrap().pop() else {
            panic!("missing setting bind")
        };
        assert_eq!(op.binding.key.id, "effort-value");
        assert_eq!(op.binding.key.version, "high");
        assert_eq!(op.binding.key.revision, 3);
        assert!(h.requests.lock().unwrap().is_empty());
        h.update(|v, _, cx| {
            v.composer_bound(op.op_id, true, cx);
            assert_eq!(v.model_label(), Some("下轮生效 · high"));
            v.receive_composer(codex_menu(4, false, "a", "high"), cx);
            v.receive_composer(ComposerUpdate::Result { receipt: op.receipt(v.composer.card.as_deref().unwrap_or_default()), op_id: op.op_id, outcome: OperationOutcome::Applied }, cx);
            assert_eq!(v.model_label(), Some("a · high"));
            assert_eq!(v.input.draft.read(cx).text.as_str(), "keep this draft");
        });
        assert!(matches!(h.actions.lock().unwrap().as_slice(),
            [ConversationAction::SubmitDraft { operation: Some(sent), .. }] if sent == &op));
    }
}

#[::core::prelude::v1::test]
fn codex_next_setting_expires_without_matching_completion_or_owner() {
    use matou_native_runtime::protocol::ComposerUpdate;
    for case in ["disconnect", "scope", "removed", "missing-end"] {
        let mut h = running_codex();
        h.update(|v, _, cx| {
            let mut update = codex_menu(3, false, "a", "low");
            if let ComposerUpdate::Catalog { scope, models, .. } = &mut update {
                match case {
                    "disconnect" => v.composer.disconnect(),
                    "scope" => *scope += 1,
                    "removed" => models.as_mut().unwrap().values.truncate(1),
                    _ => {}
                }
            }
            v.set_engine(EngineState::Ready {
                idle: true, root_running: false, waiting: false, background_tasks: 0,
            }, cx);
            v.receive_composer(update, cx);
            assert!(v.composer.next_setting.is_none(), "{case}");
            if case != "disconnect" {
                assert_eq!(v.model_label(), Some("a · low"));
                assert!(v.composer.feedback.is_some());
            }
        });
        assert!(h.actions.lock().unwrap().is_empty());
        assert!(h.requests.lock().unwrap().is_empty());
    }
}

#[::core::prelude::v1::test]
fn codex_next_setting_waits_through_approval_and_reverts_on_rejection() {
    use matou_native_runtime::conversation::{ConversationEvent, EventEnvelope, EventMeta, TurnEndReason};
    use matou_native_runtime::protocol::{ComposerUpdate, OperationOutcome};

    let mut h = running_codex();
    h.update(|v, _, cx| {
        v.set_engine(EngineState::Ready {
            idle: false, root_running: true, waiting: true, background_tasks: 0,
        }, cx);
        v.receive_composer(codex_menu(3, false, "a", "low"), cx);
        assert_eq!(v.model_label(), Some("下轮生效 · b"));
    });
    assert!(h.requests.lock().unwrap().is_empty());
    h.update(|v, _, cx| {
        v.apply(EventEnvelope {
            meta: EventMeta {
                provider: ProviderId::Codex, card_id: "card".into(),
                session_id: "s".into(), generation: 1, sequence: 10,
            },
            event: ConversationEvent::TurnEnded {
                turn_id: "turn".into(), reason: TurnEndReason::Completed, detail: None,
            },
        }, cx);
        v.set_engine(EngineState::Ready {
            idle: true, root_running: false, waiting: false, background_tasks: 0,
        }, cx);
    });
    let Some(ComposerRequest::Submit(op)) = h.requests.lock().unwrap().pop() else {
        panic!("missing setting bind")
    };
    h.update(|v, _, cx| {
        v.composer_bound(op.op_id, true, cx);
        v.receive_composer(ComposerUpdate::Result {
            receipt: op.receipt(v.composer.card.as_deref().unwrap_or_default()),
            op_id: op.op_id, outcome: OperationOutcome::Rejected,
        }, cx);
        assert_eq!(v.model_label(), Some("a · low"));
        assert!(v.composer.feedback.as_ref().unwrap().contains("被拒绝"));
    });
    assert_eq!(h.actions.lock().unwrap().len(), 1);
}

#[::core::prelude::v1::test]
fn claude_next_setting_waits_for_matching_turn_and_verified_readback() {
    use matou_native_runtime::conversation::{ConversationEvent, EventEnvelope, EventMeta, TurnEndReason};
    use matou_native_runtime::protocol::{ComposerUpdate, OperationOutcome};

    let provider = ProviderId::Claude;
    for case in ["completed", "disconnect", "wrong-turn", "wrong-provider", "removed"] {
        let mut h = Harness::for_provider("keep this draft", provider);
        h.update(|v, _, cx| {
            v.strip_locale = InterfaceLocale::Chinese;
            v.apply(EventEnvelope {
                meta: EventMeta {
                    provider, card_id: "card".into(), session_id: "s".into(),
                    generation: 1, sequence: 9,
                },
                event: ConversationEvent::TurnStarted { turn_id: "turn".into() },
            }, cx);
            v.set_engine(EngineState::Ready {
                idle: false, root_running: true, waiting: false, background_tasks: 0,
            }, cx);
            v.receive_composer(setting_menu(provider, 2, true, "a", "low"), cx);
        });
        h.click("composer-current-model");
        h.click("composer-row-0");
        h.click("composer-row-1");
        h.update(|v, _, cx| {
            assert_eq!(v.model_label(), Some("下轮生效 · b"));
            v.set_engine(EngineState::Ready {
                idle: false, root_running: true, waiting: true, background_tasks: 0,
            }, cx);
            v.receive_composer(setting_menu(provider, 3, false, "a", "low"), cx);
            assert_eq!(v.model_label(), Some("下轮生效 · b"));
        });
        h.visual.update(|w, cx| w.draw(cx).clear());
        assert!(h.visual.debug_bounds("composer-current-model").is_some());
        h.click("composer-current-model");
        h.update(|v, w, cx| {
            assert!(v.composer.menu.is_none() && v.composer_menu(w, 1, cx).is_none());
            assert_eq!(v.composer.feedback.as_deref(), Some("先处理上方请求"));
            assert_eq!(v.model_label(), Some("下轮生效 · b"));
        });
        assert!(h.requests.lock().unwrap().is_empty());
        h.update(|v, _, cx| {
            if case == "disconnect" {
                v.composer.disconnect();
            }
            v.apply(EventEnvelope {
                meta: EventMeta {
                    provider: if case == "wrong-provider" { ProviderId::Codex } else { provider },
                    card_id: "card".into(), session_id: "s".into(), generation: 1, sequence: 10,
                },
                event: ConversationEvent::TurnEnded {
                    turn_id: if case == "wrong-turn" { "other" } else { "turn" }.into(),
                    reason: TurnEndReason::Completed, detail: None,
                },
            }, cx);
            v.set_engine(EngineState::Ready {
                idle: false, root_running: false, waiting: false, background_tasks: 1,
            }, cx);
        });
        assert!(h.requests.lock().unwrap().is_empty());
        h.update(|v, _, cx| {
            v.set_engine(EngineState::Ready {
                idle: true, root_running: false, waiting: false, background_tasks: 0,
            }, cx);
            let mut refreshed = setting_menu(provider, 4, false, "a", "low");
            if let ComposerUpdate::Catalog { models: Some(m), .. } = &mut refreshed {
                m.source = "fresh:model".into();
                if case == "removed" {
                    m.values.truncate(1);
                }
            }
            v.receive_composer(refreshed, cx);
            assert!(v.composer.next_setting.is_none());
        });
        if case != "completed" {
            assert!(h.requests.lock().unwrap().is_empty(), "{case}");
            assert!(h.actions.lock().unwrap().is_empty());
            continue;
        }
        let Some(ComposerRequest::Submit(op)) = h.requests.lock().unwrap().pop() else {
            panic!("missing model bind")
        };
        assert!(h.requests.lock().unwrap().is_empty());
        assert_eq!(op.binding.key.id, "model-value");
        assert_eq!(op.binding.key.version, "b");
        assert_eq!(op.binding.key.source, "fresh:model");
        h.update(|v, _, cx| {
            v.composer_bound(op.op_id, true, cx);
            assert_eq!(v.model_label(), Some("下轮生效 · b"));
            v.receive_composer(setting_menu(provider, 5, false, "b", "low"), cx);
            v.receive_composer(ComposerUpdate::Result {
                receipt: op.receipt(v.composer.card.as_deref().unwrap_or_default()),
                op_id: op.op_id, outcome: OperationOutcome::Applied,
            }, cx);
            assert_eq!(v.model_label(), Some("b · low"));
            assert_eq!(v.input.draft.read(cx).text.as_str(), "keep this draft");
        });
        assert!(matches!(h.actions.lock().unwrap().as_slice(),
            [ConversationAction::SubmitDraft { operation: Some(sent), .. }] if sent == &op));
    }
}

#[::core::prelude::v1::test]
fn permission_fact_is_read_only_scoped_and_optional_on_the_wire() {
    use matou_native_runtime::protocol::{
        ApprovalPolicy, ClaudeMode, ComposerUpdate, PermissionFact, Reviewer, SandboxScope,
    };
    let codex = PermissionFact::Codex {
        plan: false,
        sandbox: SandboxScope::Workspace { extra_roots: false, temp: true },
        approval: ApprovalPolicy::OnRequest,
        reviewer: Reviewer::User,
    };
    let claude = PermissionFact::Claude(ClaudeMode::Plan);
    let catalog = |provider, revision, fact| {
        let mut update = setting_menu(provider, revision, false, "a", "low");
        if let ComposerUpdate::Catalog { permission, .. } = &mut update {
            *permission = fact;
        }
        let wire = serde_json::to_string(&update).unwrap();
        if fact.is_none() {
            assert!(!wire.contains("permission"));
        }
        serde_json::from_str::<ComposerUpdate>(&wire).unwrap()
    };
    let mut a = Harness::new("draft");
    let mut b = Harness::for_provider("other", ProviderId::Claude);
    a.update(|v, _, cx| {
        v.receive_composer(catalog(ProviderId::Codex, 2, Some(codex)), cx);
        let c = v.composer.catalog.as_ref().unwrap();
        assert!(c.entries.iter().all(|e| e.kind != Kind::Permission));
        assert_eq!(c.control.permission.as_deref(), Some("Workspace write"));
        let detail = c.control.permission_detail.as_deref().unwrap();
        for part in ["Temp folders", "Approval on request", "Reviewer: you", "cannot be verified"] {
            assert!(detail.contains(part), "{detail}");
        }
    });
    a.click("composer-current-permission");
    assert!(a.visual.debug_bounds("composer-permission-caret").is_none());
    b.update(|v, _, cx| {
        v.strip_locale = InterfaceLocale::Chinese;
        v.receive_composer(catalog(ProviderId::Claude, 2, Some(claude)), cx);
        v.receive_composer(catalog(ProviderId::Codex, 3, Some(codex)), cx);
        let c = v.composer.catalog.as_ref().unwrap();
        assert_eq!(c.control.permission.as_deref(), Some("计划模式"));
        assert!(c.control.permission_detail.as_ref().unwrap().contains("无法核实"));
        v.set_engine(EngineState::Recovering, cx);
        if let Some(c) = &v.composer.catalog {
            assert!(c.control.permission.is_none() && c.control.permission_detail.is_none());
        }
    });
    a.update(|v, _, cx| {
        assert_eq!(v.composer.catalog.as_ref().unwrap().control.permission.as_deref(), Some("Workspace write"));
        v.receive_composer(catalog(ProviderId::Codex, 3, None), cx);
        v.receive_composer(catalog(ProviderId::Codex, 2, Some(codex)), cx);
        let c = v.composer.catalog.as_ref().unwrap();
        assert!(c.control.permission.is_none() && c.control.permission_detail.is_none());
        v.receive_composer(catalog(ProviderId::Codex, 4, Some(claude)), cx);
        assert!(v.composer.catalog.as_ref().unwrap().control.permission.is_none());
        v.composer.disconnect();
        v.receive_composer(catalog(ProviderId::Codex, 5, Some(codex)), cx);
        assert!(v.composer.catalog.is_none());
    });
    for h in [&a, &b] {
        assert!(h.requests.lock().unwrap().is_empty());
        assert!(h.actions.lock().unwrap().is_empty());
    }
}

#[::core::prelude::v1::test]
fn local_skill_ticket_selects_source_without_slash_aliasing() {
    use matou_native_runtime::protocol::{CommandSource, DiscoveredCommand, Discovery};
    let mut c = Composer {
        connection: 1,
        ..Default::default()
    };
    c.install(snapshot(ProviderId::Codex, 2));
    let locale = InterfaceLocale::Chinese;
    let item = |source, ticket: &str| DiscoveredCommand {
        name: "review".into(),
        source,
        skill_ticket: Some(ticket.into()),
    };
    let repo = item(CommandSource::Project, "one");
    c.discovery = Some((3, Discovery::Ready(vec![repo.clone()])));
    c.project_discovery(locale);
    let Ok(Plan::Bind(unique)) = c.plan(locale, "$review body") else {
        panic!("missing verified skill")
    };
    assert_eq!(unique.key.version, "3:one");
    assert_eq!(unique.key.source, "repo");
    let Ok(Plan::Bind(slash)) = c.plan(locale, "/review body") else {
        panic!()
    };
    assert_eq!(slash.key.id, "review");
    c.discovery = Some((
        4,
        Discovery::Ready(vec![repo, item(CommandSource::Personal, "two")]),
    ));
    c.project_discovery(locale);
    assert!(c.plan(locale, "$review body").is_err());
    assert!(c.lookup(&unique.key).is_none());
    let key = c.key(c.catalog.as_ref().unwrap().entries.len() - 1);
    c.selected = Some(Choice {
        native: "review".into(),
        key,
        token: Some(0..7),
        use_body: false,
    });
    let Ok(Plan::Bind(clicked)) = c.plan(locale, "$review body") else {
        panic!()
    };
    assert_eq!(clicked.key.version, "4:two");
    assert_eq!(clicked.key.source, "user");
    c.discovery = Some((5, Discovery::Ready(vec![])));
    c.project_discovery(locale);
    assert!(c.plan(locale, "$review body").is_err());
}

fn refresh_review(h: &mut Harness, scope: u64, sequence: u64, sources: &[&str]) {
    use matou_native_runtime::protocol::{CommandSource, ComposerUpdate, DiscoveredCommand, Discovery};
    let items = sources.iter().map(|&source| DiscoveredCommand {
        name: "review".into(),
        source: match source {
            "repo" => CommandSource::Project,
            "user" => CommandSource::Personal,
            _ => unreachable!(),
        },
        skill_ticket: Some(source.into()),
    }).collect();
    h.update(|v, _, cx| v.receive_composer(ComposerUpdate::Discovery {
        scope, sequence, snapshot: Discovery::Ready(items),
    }, cx));
}

#[::core::prelude::v1::test]
fn slash_token_selection_does_not_survive_reopen_as_consent() {
    use matou_native_runtime::protocol::{DraftChoice, DraftView};
    let saved = DraftChoice {
        name: "review".into(), source: "repo".into(), token: Some(0..7), use_body: false,
    };
    for restored in [false, true] {
        let mut h = Harness::for_provider("/review args", ProviderId::Antigravity);
        h.update(|v, _, cx| {
            let mut catalog = snapshot(ProviderId::Antigravity, 2);
            catalog.entries.clear();
            catalog.control.permission = Some("default".into());
            v.install_composer(catalog, cx);
        });
        refresh_review(&mut h, 7, 4, &["repo"]);
        if restored {
            h.update(|v, w, cx| {
                v.handle_runtime_update(ConversationUpdate::Draft(ConversationDraft {
                    view: DraftView { choice: Some(Box::new(saved.clone())), caret: Some(8) },
                    generation: "reopen".into(), version: 3, text: "/review args".into(),
                }), cx);
                crate::conversation_input::send(v, cx);
                v.reselect_skill(&saved, w, cx);
                assert_eq!(v.input.draft.read(cx).composer_cursor(), Some(8));
            });
            assert!(h.requests.lock().unwrap().is_empty() && h.actions.lock().unwrap().is_empty());
        }
        h.update(|v, _, cx| crate::conversation_input::send(v, cx));
        let Some(ComposerRequest::Submit(op)) = h.requests.lock().unwrap().pop() else {
            panic!("no skill submission, restored={restored}")
        };
        assert_eq!(op.selected_skill_token, restored);
        assert_eq!(op.binding.token, Some(0..7));
        assert_eq!(op.binding.args, 8..12);
    }
}

#[::core::prelude::v1::test]
fn saved_skill_keeps_body_and_source_but_requires_a_current_ticket() {
    let mut first = Harness::new("正文 body");
    refresh_review(&mut first, 7, 3, &["user"]);
    first.update(|v, w, cx| {
        let key = v.composer.exact_token("review", true).unwrap();
        v.browse(w, cx);
        v.choose(key, false, w, cx);
    });
    first.click("composer-use");
    first.visual.simulate_keystrokes("left");
    let view = first.saved_view.lock().unwrap().clone();
    let saved = view.choice.as_deref().unwrap();
    assert_eq!((&*saved.name, &*saved.source, saved.use_body), ("review", "user", true));
    assert_eq!(view.caret, Some("正文 bod".len()));
    assert!(first.requests.lock().unwrap().is_empty());
    drop(first);

    let mut reopened = Harness::new("");
    refresh_review(&mut reopened, 7, 4, &["repo"]);
    reopened.update(|v, w, cx| {
        // Initial inspection and the provider's Ready event each issue a
        // generation, rebuilding the editor even when its text is unchanged.
        for generation in ["inspect", "ready"] {
            v.handle_runtime_update(ConversationUpdate::Draft(ConversationDraft {
                view: view.clone(), generation: generation.into(), version: 3, text: "正文 body".into(),
            }), cx);
        }
        assert_eq!(v.input.draft.read(cx).composer_cursor(), view.caret);
        v.reselect_skill(saved, w, cx);
        crate::conversation_input::send(v, cx);
        assert!(v.composer.selected.is_none());
    });
    assert!(reopened.actions.lock().unwrap().is_empty() && reopened.requests.lock().unwrap().is_empty());
    refresh_review(&mut reopened, 7, 5, &["repo", "user"]);
    reopened.update(|v, w, cx| {
        v.reselect_skill(saved, w, cx);
        let Ok(Plan::Bind(b)) = v.composer.plan(v.strip_locale, "正文 body") else { panic!() };
        assert_eq!((&*b.key.version, &*b.key.source, b.args), ("5:user", "user", 0.."正文 body".len()));
    });
    assert!(reopened.actions.lock().unwrap().is_empty() && reopened.requests.lock().unwrap().is_empty());
}

fn review_menu() -> Harness {
    let mut h = Harness::new("$review");
    h.visual.simulate_keystrokes("end");
    refresh_review(&mut h, 7, 3, &["repo", "user"]);
    h.update(|v, _, cx| {
        v.composer.menu = Some(Menu::Token(0..7));
        cx.notify();
    });
    h
}

#[::core::prelude::v1::test]
fn discovery_refresh_never_confirms_a_replacement_row() {
    for (navigate, sources) in [
        (true, &["user", "repo"][..]),
        (true, &["repo"][..]),
        (false, &["user"][..]),
        (false, &["repo"][..]),
    ] {
        for key in ["enter", "tab"] {
            let mut h = review_menu();
            if navigate {
                h.visual.simulate_keystrokes("down");
            }
            let mut old_click = None;
            h.update(|v, _, cx| {
                let rows = v.composer.rows("$review", cx);
                old_click = Some(v.composer.row_key(rows[v.composer.active]));
            });
            refresh_review(&mut h, 7, 4, sources);
            h.update(|v, w, cx| v.choose(old_click.unwrap(), false, w, cx));
            h.visual.simulate_keystrokes(key);
            h.update(|v, w, cx| {
                assert!(v.composer.selected.is_none(), "{sources:?} {key}");
                assert!(v.composer.menu.is_some() && v.input.focus.is_focused(w));
                assert_eq!(v.input.draft.read(cx).text, "$review");
            });
            if key == "enter" {
                h.visual.simulate_keystrokes("down enter");
            } else {
                h.click("composer-row-0");
            }
            h.update(|v, _, _| {
                let selected = &v.composer.selected.as_ref().unwrap().key;
                assert_eq!(selected.source, sources[0]);
                assert_eq!(selected.version, format!("4:{}", sources[0]));
            });
            refresh_review(&mut h, 7, 5, &["repo"]);
            h.visual.simulate_keystrokes("enter");
            h.update(|v, _, cx| {
                assert_eq!(v.composer.selected.as_ref().unwrap().key.version, format!("4:{}", sources[0]));
                assert_eq!(v.input.draft.read(cx).text, "$review");
            });
            assert!(h.requests.lock().unwrap().is_empty());
            assert!(h.actions.lock().unwrap().is_empty());
        }
    }
}

#[::core::prelude::v1::test]
fn discovery_refresh_leaves_unrelated_input_and_navigation_alone() {
    let mut h = review_menu();
    h.visual.simulate_keystrokes("down");
    refresh_review(&mut h, 8, 4, &["repo"]);
    refresh_review(&mut h, 7, 2, &["repo"]);
    h.visual.simulate_keystrokes("tab");
    h.update(|v, _, _| assert_eq!(v.composer.selected.as_ref().unwrap().key.version, "3:user"));

    let mut h = Harness::new("ordinary draft");
    h.update(|v, w, cx| v.browse(w, cx));
    h.visual.simulate_keystrokes("down");
    refresh_review(&mut h, 7, 4, &["user"]);
    h.update(|v, w, _| {
        assert!(v.input.focus.is_focused(w));
        assert!(v.composer.navigated && v.composer.active == 1);
    });
    h.visual.simulate_keystrokes("escape");
    h.send_text("ordinary draft");
}

#[::core::prelude::v1::test]
fn local_skill_slash_click_and_plus_do_not_submit_on_selection() {
    use matou_native_runtime::protocol::{
        CommandSource, ComposerUpdate, DiscoveredCommand, Discovery,
    };
    for draft in ["/review", "body"] {
        let mut h = Harness::new(draft);
        h.visual.simulate_keystrokes("end");
        h.update(|v, w, cx| {
            v.install_composer(snapshot(ProviderId::Codex, 2), cx);
            let items = [CommandSource::Project, CommandSource::Personal]
                .into_iter()
                .enumerate()
                .map(|(i, source)| DiscoveredCommand {
                    name: "review".into(),
                    source,
                    skill_ticket: Some(i.to_string()),
                })
                .collect();
            v.receive_composer(
                ComposerUpdate::Discovery {
                    scope: 7,
                    sequence: 3,
                    snapshot: Discovery::Ready(items),
                },
                cx,
            );
            if draft == "body" {
                v.browse(w, cx);
            } else {
                v.composer.menu = Some(Menu::Token(0..draft.len()));
            }
            let rows = v.composer.rows(draft, cx);
            assert_eq!(rows.len(), if draft == "body" { 4 } else { 3 });
            assert_eq!(v.composer.entry(*rows.last().unwrap()).source, "user");
            cx.notify();
        });
        h.click(if draft == "body" {
            "composer-row-3"
        } else {
            "composer-row-2"
        });
        h.ack();
        h.update(|v, _, cx| {
            assert_eq!(v.composer.selected.as_ref().unwrap().key.source, "user");
            assert_eq!(
                v.input.draft.read(cx).text,
                if draft == "body" { "body" } else { "$review" }
            );
            if draft == "body" {
                crate::conversation_input::send(v, cx);
            }
        });
        assert!(h.requests.lock().unwrap().is_empty());
        if draft == "body" {
            h.click("composer-use");
        }
        h.bound();
    }
}

#[::core::prelude::v1::test]
fn slash_skills_bind_only_the_current_source_and_drop_retired_tickets() {
    use matou_native_runtime::protocol::{CommandSource, DiscoveredCommand, Discovery};
    for (provider, expected_id) in [(ProviderId::Dsh, "dsh-skill"), (ProviderId::Claude, "claude-skill"),
        (ProviderId::Antigravity, "acp-skill")] {
        let mut c = Composer { connection: 1, ..Default::default() };
        let mut catalog = snapshot(provider, 1);
        catalog.control.permission = Some("default".into());
        c.install(catalog);
        let locale = InterfaceLocale::Chinese;
        for (seq, source, ticket) in [(1, CommandSource::Project, "a"), (2, CommandSource::Personal, "b")] {
            c.discovery = Some((seq, Discovery::Ready(vec![DiscoveredCommand {
                name: "inspect".into(), source, skill_ticket: Some(ticket.into()),
            }])));
            c.project_discovery(locale);
            let Ok(Plan::Bind(skill)) = c.plan(locale, "/inspect 项目") else { panic!("lost skill") };
            assert_eq!(skill.key.id, expected_id);
            assert_eq!(skill.key.source, if seq == 1 { "repo" } else { "user" });
            assert_eq!(skill.args, 9..15);
            assert_eq!(skill.key.version, format!("{seq}:{ticket}"));
            if provider == ProviderId::Antigravity {
                for text in ["/inspect /usage", "/inspect\nnext", "/inspect @file"] {
                    assert!(c.plan(locale, text).is_err(), "{text}");
                }
            }
            if seq == 1 {
                c.selected = Some(Choice { native: "inspect".into(), key: skill.key, token: Some(0..8), use_body: false });
                c.discovery = Some((2, Discovery::Ready(vec![])));
                c.project_discovery(locale);
                assert!(c.plan(locale, "/inspect 项目").is_err());
                c.selected = None;
            }
        }
    }
}

#[::core::prelude::v1::test]
fn goal_completion_between_pause_and_enter_never_sends_an_unrelated_draft() {
    use matou_native_runtime::protocol::{CommandSource, ComposerUpdate, Discovery, DiscoveredCommand,
        GoalDecision, GoalChoice, GoalPhase, GoalView, PermissionFact};
    for completed in [true, false] {
        let mut h = Harness::for_provider("do not send", ProviderId::Dsh);
        let set = |v: &mut ConversationView, cx: &mut Context<ConversationView>, revision, finished: bool| {
            let mut menu = setting_menu(ProviderId::Dsh, revision, false, "a", "low");
            let ComposerUpdate::Catalog { permission, scope, turn, .. } = &mut menu else { unreachable!() };
            *permission = Some(PermissionFact::Dsh { workspace_write: false, full_access: false, plan: false });
            if !finished { *turn = Some(format!("t{revision}")); }
            let scope = *scope;
            v.receive_composer(menu, cx);
            v.receive_composer(ComposerUpdate::Discovery { scope, sequence: revision,
                snapshot: Discovery::Ready(vec![DiscoveredCommand {
                    name: "goal".into(), skill_ticket: None, source: CommandSource::DshGoal(GoalView {
                        ticket: if finished { "new" } else { "unchanged" }.into(),
                        phase: if finished { GoalPhase::Blocked } else { GoalPhase::Active },
                        objective: "example".into(), usage: matou_native_runtime::protocol::GoalUsage::Rounds { rounds: revision as u32 - 1, limit: 3 },
                    }),
                }]),
            }, cx);
        };
        h.update(|v, _, cx| set(v, cx, 2, false));
        // The status panel still offers a confirmed pause. A stale Enter
        // there must never submit the underlying draft.
        h.update(|v,_,cx|{
            let (key,_)=v.composer.current_goal().unwrap();
            let mut op=v.setting_op(key).unwrap();
            op.goal=Some(GoalDecision::Confirm(GoalChoice::Pause));
            v.open_goal(op,cx);
        });
        h.update(|v, _, cx| set(v, cx, 3, completed));
        h.visual.simulate_keystrokes("down enter");
        assert!(h.actions.lock().unwrap().is_empty(), "the draft was sent");
        let op = h.requests.lock().unwrap().pop();
        if completed {
            assert!(op.is_none());
        } else {
            let Some(ComposerRequest::Submit(op)) = op else { panic!("pause unavailable") };
            assert_eq!(op.goal, Some(GoalDecision::Confirm(GoalChoice::Pause)));
            assert!(!op.consumes_draft());
            h.update(|v, _, cx| v.composer_bound(op.op_id, true, cx));
            assert!(matches!(h.actions.lock().unwrap().as_slice(),
                [ConversationAction::SubmitDraft { operation: Some(bound), .. }] if bound == &op));
        }
    }
}

#[::core::prelude::v1::test]
fn codex_goal_chooses_tokens_only_and_keeps_pause_bound_to_one_goal() {
    use matou_native_runtime::protocol::{ApprovalPolicy, ComposerUpdate, GoalChoice, GoalDecision,
        GoalPhase, GoalUsage, GoalView, PermissionFact, Reviewer, SandboxScope};
    let menu = |revision, phase, ticket: &str, used| {
        let mut update = codex_menu(revision, phase == GoalPhase::Active, "a", "low");
        let ComposerUpdate::Catalog { codex_goal, permission, codex_approval_change, .. } = &mut update else { unreachable!() };
        *permission = Some(PermissionFact::Codex { plan: false, sandbox: SandboxScope::ReadOnly,
            approval: ApprovalPolicy::OnRequest, reviewer: Reviewer::User });
        *codex_approval_change = true;
        *codex_goal = Some(GoalView {
            ticket: ticket.into(), phase,
            objective: if phase == GoalPhase::None { "".into() } else { "example".into() },
            usage: GoalUsage::Tokens { used, budget: (phase != GoalPhase::None).then_some(2_000) },
        });
        update
    };
    let mut h = Harness::new("/goal say OK");
    h.update(|v, _, cx| v.receive_composer(menu(2, GoalPhase::None, "first", 0), cx));
    h.visual.simulate_keystrokes("enter enter");
    assert!(h.requests.lock().unwrap().is_empty());
    h.visual.simulate_keystrokes("enter down enter");
    let Some(ComposerRequest::Submit(op)) = h.requests.lock().unwrap().pop() else { panic!("goal not bound") };
    assert_eq!(op.goal, Some(GoalDecision::Confirm(GoalChoice::StartTokens(2_000))));
    assert!(h.actions.lock().unwrap().is_empty());
    for changed in [false, true] {
        let mut h = Harness::new("leave this text alone");
        h.update(|v, _, cx| {
            v.set_engine(EngineState::Ready { idle: false, root_running: true, waiting: false, background_tasks: 0 }, cx);
            v.receive_composer(menu(2, GoalPhase::Active, "same", 85), cx);
        });
        // The status panel still offers a confirmed pause. A stale Enter
        // there must never submit the underlying draft.
        h.update(|v,_,cx|{
            let (key,_)=v.composer.current_goal().unwrap();
            let mut op=v.setting_op(key).unwrap();
            op.goal=Some(GoalDecision::Confirm(GoalChoice::Pause));
            v.open_goal(op,cx);
        });
        h.update(|v, _, cx| v.receive_composer(menu(3, GoalPhase::Active,
            if changed { "replacement" } else { "same" }, 108), cx));
        h.visual.simulate_keystrokes("down enter");
        assert!(h.actions.lock().unwrap().is_empty());
        let actual = h.requests.lock().unwrap().pop();
        if changed { assert!(actual.is_none()); } else {
            let Some(ComposerRequest::Submit(op)) = actual else { panic!("pause not bound") };
            assert!(op.pauses_goal() && !op.consumes_draft());
        }
    }
}

#[::core::prelude::v1::test]
fn feedback_needs_explicit_consent_to_the_current_history_and_never_sends_a_prompt() {
    use matou_native_runtime::protocol::{CommandSource, ComposerUpdate, Discovery, DiscoveredCommand,
        FeedbackPreview, PermissionFact};
    for (history, changed, from_plus, keys, submit) in [
        (true, false, false, "enter", false),
        (true, false, false, "escape", false),
        (true, false, false, "tab tab enter", false),
        (true, true, false, "tab space tab enter", false),
        (true, false, false, "tab space tab enter", true),
        (false, false, false, "tab enter", true),
        (false, false, true, "tab enter", false),
        (false, false, true, "shift-tab enter tab tab enter", true),
    ] {
        let text = if from_plus { "Unsent chat draft" } else { "/feedback  搜索建议  " };
        let mut h = Harness::for_provider(text, ProviderId::Dsh);
        let preview = |offset| FeedbackPreview { include_history: history, offset };
        let announce = |scope, sequence| ComposerUpdate::Discovery {
            scope, sequence, snapshot: Discovery::Ready(vec![DiscoveredCommand {
                name: "feedback".into(), source: CommandSource::DshFeedback(preview(sequence)), skill_ticket: None,
            }]),
        };
        h.update(|v, _, cx| {
            let mut menu = setting_menu(ProviderId::Dsh, 2, false, "a", "low");
            let ComposerUpdate::Catalog { permission, scope, .. } = &mut menu else { unreachable!() };
            *permission = Some(PermissionFact::Dsh { workspace_write: false, full_access: false, plan: false });
            let scope = *scope;
            v.receive_composer(menu, cx);
            v.receive_composer(announce(scope, 1), cx);
        });
        if from_plus {
            h.update(|v, w, cx| {
                let c = &v.composer;
                let i = c.catalog.as_ref().unwrap().entries.iter().position(|e| e.id == "dsh-feedback").unwrap();
                v.choose(c.key(i), false, w, cx);
            });
        } else {
            h.visual.simulate_keystrokes("escape enter");
        }
        h.visual.update(|w, cx| w.draw(cx).clear());
        h.update(|v, w, cx| {
            let form = v.composer.feedback_form.as_ref().expect("feedback editor");
            assert!(form.editor.read(cx).focus.is_focused(w));
            assert!(v.menu_handles_tab(false, w, cx) && v.menu_handles_tab(true, w, cx));
            assert_eq!(form.editor.read(cx).text, if from_plus { "" } else { "搜索建议" });
            if changed {
                v.receive_composer(announce(v.composer.catalog.as_ref().unwrap().scope, 2), cx);
            }
        });
        assert!(h.requests.lock().unwrap().is_empty());
        h.visual.simulate_keystrokes(keys);
        assert!(h.actions.lock().unwrap().is_empty());
        let requests = h.requests.lock().unwrap();
        if submit {
            let [ComposerRequest::Submit(op)] = requests.as_slice() else { panic!("one explicit confirmation") };
            assert_eq!(op.binding.key.version, preview(1).version());
            let note = op.feedback.as_ref().unwrap();
            assert_eq!(note.include_history, history);
            assert_eq!(note.text, if from_plus { "" } else { "搜索建议" });
            assert_eq!(note.category.is_some(), from_plus);
            assert_eq!(op.consumes_draft(), !from_plus);
        } else {
            assert!(requests.is_empty());
        }
    }
}

#[::core::prelude::v1::test]
fn dsh_goal_requires_explicit_rounds_and_fresh_state() {
    use matou_native_runtime::protocol::{CommandSource, ComposerUpdate, Discovery, DiscoveredCommand,
        GoalChoice, GoalPhase, GoalView, PermissionFact};
    for (text, choose, expected) in [
        ("/goal", "down enter", None),
        ("/goal status", "down enter", None),
        ("/goal pause now", "down enter", None),
        ("/goal save this", "enter", None),
        ("/goal save this", "down down enter", Some(GoalChoice::Start(3))),
        ("/goal save this", "down enter", None),
    ] {
        let mut h = Harness::for_provider(text, ProviderId::Dsh);
        let announce = |scope, sequence: u64| ComposerUpdate::Discovery {
            scope, sequence, snapshot: Discovery::Ready(vec![DiscoveredCommand {
                name: "goal".into(), source: CommandSource::DshGoal(GoalView {
                    ticket: sequence.to_string(), phase: GoalPhase::None,
                    objective: "".into(), usage: matou_native_runtime::protocol::GoalUsage::Rounds { rounds: 0, limit: 0 },
                }), skill_ticket: None,
            }]),
        };
        h.update(|v, _, cx| {
            let mut menu = setting_menu(ProviderId::Dsh, 2, false, "a", "low");
            let ComposerUpdate::Catalog { permission, scope, .. } = &mut menu else { unreachable!() };
            *permission = Some(PermissionFact::Dsh { workspace_write: false, full_access: false, plan: false });
            let scope = *scope;
            v.receive_composer(menu, cx);
            v.receive_composer(announce(scope, 1), cx);
        });
        h.visual.simulate_keystrokes("escape enter");
        h.update(|v, _, cx| {
            assert!(matches!(v.composer.menu, Some(Menu::Confirm(_))), "{text}");
            if text.ends_with("this") && choose == "down enter" {
                v.receive_composer(announce(v.composer.catalog.as_ref().unwrap().scope, 2), cx);
            }
        });
        assert!(h.requests.lock().unwrap().is_empty());
        h.visual.simulate_keystrokes(choose);
        if text == "/goal" {
            // Explicitly choosing "Write a new goal" appends a space locally.
            // No round is authorized until a nonempty objective is confirmed.
            assert!(matches!(h.actions.lock().unwrap().as_slice(),
                [ConversationAction::EditDraft { text, .. }] if text == "/goal "));
        } else {
            assert!(h.actions.lock().unwrap().is_empty(), "{text}");
        }
        let op = h.requests.lock().unwrap().pop();
        if let Some(choice) = expected {
            let Some(ComposerRequest::Submit(op)) = op else { panic!("missing explicit choice") };
            assert_eq!(op.goal.as_ref().map(|d| d.choice()), Some(choice));
        } else {
            assert!(op.is_none(), "{text}");
        }
    }
}

#[::core::prelude::v1::test]
fn mcp_retry_keeps_the_selection_only_for_an_unchanged_endpoint() {
    use matou_native_runtime::protocol::{CommandSource, DiscoveredCommand, Discovery};
    let mut c = Composer { connection: 1, ..Default::default() };
    let mut catalog = snapshot(ProviderId::Claude, 1);
    catalog.control.permission = Some("default".into());
    c.install(catalog);
    let name = "mcp__garden__petal";
    let announce = |c: &mut Composer, seq: u64, ticket: &str| {
        c.discovery = Some((seq, Discovery::Ready(vec![DiscoveredCommand {
            name: name.into(), source: CommandSource::McpPrompt, skill_ticket: Some(ticket.into()),
        }])));
        c.project_discovery(InterfaceLocale::Chinese);
    };
    announce(&mut c, 1, "first");
    let key = c.exact_token(name, false).unwrap();
    c.selected = Some(Choice { key, native: name.into(), token: Some(0..name.len()+1), use_body: false });
    c.catalog.as_mut().unwrap().revision += 1;
    announce(&mut c, 2, "first");
    let text = format!("/{name} green");
    assert!(matches!(c.plan(InterfaceLocale::Chinese, &text), Ok(Plan::Bind(b)) if b.key.version == "2:first"));
    announce(&mut c, 3, "second");
    assert!(c.plan(InterfaceLocale::Chinese, &text).is_err());
}

#[::core::prelude::v1::test]
fn mcp_prompt_always_confirms_the_current_service_before_requesting() {
    use matou_native_runtime::protocol::{
        ClaudeMode, CommandSource, ComposerUpdate, Discovery, DiscoveredCommand, PermissionFact,
    };
    let ready = |scope, sequence| ComposerUpdate::Discovery {
        scope, sequence, snapshot: Discovery::Ready(vec![DiscoveredCommand {
            name: "mcp__garden__petal".into(), skill_ticket: Some(format!("t{sequence}")),
            source: CommandSource::McpPrompt,
        }]),
    };
    for action in ["send", "expired", "cancel", "short", "empty"] {
        let text = match action {
            "short" => "/garden:petal green",
            "empty" => "/mcp__garden__petal",
            _ => "/mcp__garden__petal green",
        };
        let mut h = Harness::for_provider(text, ProviderId::Claude);
        h.update(|v, _, cx| {
            let mut menu = setting_menu(ProviderId::Claude, 2, false, "a", "low");
            let ComposerUpdate::Catalog { permission, scope, .. } = &mut menu else { unreachable!() };
            *permission = Some(PermissionFact::Claude(ClaudeMode::Default));
            let scope = *scope;
            v.receive_composer(menu, cx);
            v.receive_composer(ready(scope, 1), cx);
        });
        h.visual.simulate_keystrokes("escape enter");
        assert!(h.requests.lock().unwrap().is_empty());
        h.update(|v, _, cx| {
            assert_eq!(matches!(v.composer.menu, Some(Menu::Confirm(_))), action != "short", "{text}");
            if action == "expired" {
                v.receive_composer(ready(v.composer.catalog.as_ref().unwrap().scope, 2), cx);
            }
        });
        if action != "short" {
            h.visual.simulate_keystrokes(if action == "cancel" { "enter" } else { "down enter" });
        }
        assert!(h.actions.lock().unwrap().is_empty(), "{action}");
        let requests = h.requests.lock().unwrap();
        if matches!(action, "send" | "empty") {
            let [ComposerRequest::Submit(op)] = requests.as_slice() else { panic!("{text}") };
            assert_eq!(op.binding.key.source, "mcp");
            assert_eq!(&text[op.binding.args.clone()], if action == "empty" { "" } else { "green" });
        } else {
            assert!(requests.is_empty(), "{action}");
        }
    }
}

#[::core::prelude::v1::test]
fn claude_plugin_reload_requires_live_confirmation_and_leaves_a_menu_draft_unsent() {
    use matou_native_runtime::protocol::{
        ClaudeMode, CommandSource, ComposerUpdate, Discovery, DiscoveredCommand, PermissionFact,
    };
    for (text, decision) in [
        ("draft", "cancel"), ("draft", "reload"), ("/reload-plugins", "reload"),
        ("/reload-plugins", "expired"), ("/reload-plugins --force", "invalid"),
        ("/reload-plugins\nfollow up", "invalid"),
    ] {
        let mut h = Harness::for_provider(text, ProviderId::Claude);
        h.update(|v, w, cx| {
            let mut menu = setting_menu(ProviderId::Claude, 2, false, "a", "low");
            let ComposerUpdate::Catalog { permission, scope, .. } = &mut menu else { unreachable!() };
            *permission = Some(PermissionFact::Claude(ClaudeMode::Default));
            let scope = *scope;
            v.receive_composer(menu, cx);
            v.receive_composer(ComposerUpdate::Discovery {
                scope, sequence: 1, snapshot: Discovery::Ready(vec![DiscoveredCommand {
                    name: "reload-plugins".into(), skill_ticket: None,
                    source: CommandSource::ClaudePlugins { ticket: "first".into() },
                }]),
            }, cx);
            if text == "draft" {
                v.browse(w, cx);
                let c = &v.composer;
                let i = c.catalog.as_ref().unwrap().entries.iter().position(|e| e.id == "claude-plugins").unwrap();
                v.choose(c.key(i), false, w, cx);
            }
        });
        if text != "draft" { h.visual.simulate_keystrokes("escape enter"); }
        assert!(h.requests.lock().unwrap().is_empty());
        h.update(|v, _, cx| {
            assert_eq!(matches!(v.composer.menu, Some(Menu::Confirm(_))), decision != "invalid", "{text}");
            if decision == "expired" {
                v.receive_composer(ComposerUpdate::Discovery {
                    scope: v.composer.catalog.as_ref().unwrap().scope,
                    sequence: 2, snapshot: Discovery::Ready(vec![]),
                }, cx);
            }
        });
        match decision {
            "invalid" => {}
            "cancel" => h.visual.simulate_keystrokes("enter"),
            _ => h.visual.simulate_keystrokes("down enter"),
        }
        assert!(h.actions.lock().unwrap().is_empty(), "{decision}");
        let requests = h.requests.lock().unwrap();
        if decision == "reload" {
            let [ComposerRequest::Submit(op)] = requests.as_slice() else { panic!("{text}") };
            assert_eq!(op.binding.key.version, "first");
            assert_eq!(op.consumes_draft(), text != "draft");
        } else {
            assert!(requests.is_empty(), "{decision}");
        }
    }
}

#[::core::prelude::v1::test]
fn acp_usage_is_a_query_and_dismissing_its_result_never_sends_the_draft() {
    use matou_native_runtime::protocol::{
        AgMode, CommandSource, ComposerUpdate, Discovery, DiscoveredCommand, PermissionFact,
        OperationOutcome, SessionUsage,
    };
    let provider = ProviderId::Antigravity;
    for text in ["draft", "/usage", "/usage other", "/usage\n/plan", "/usage\n"] {
        let mut h = Harness::for_provider(text, provider);
        h.update(|v, w, cx| {
            let mut menu = setting_menu(provider, 2, false, "a", "low");
            let ComposerUpdate::Catalog { permission, scope, .. } = &mut menu else { unreachable!() };
            *permission = Some(PermissionFact::Antigravity(AgMode::Default));
            let scope = *scope;
            v.receive_composer(menu, cx);
            v.receive_composer(ComposerUpdate::Discovery {
                scope, sequence: 1, snapshot: Discovery::Ready(vec![DiscoveredCommand {
                    name: "usage".into(), source: CommandSource::AntigravityUsage { revision: 4 }, skill_ticket: None,
                }]),
            }, cx);
            if text == "draft" {
                v.browse(w, cx);
                let c = &v.composer;
                let i = c.catalog.as_ref().unwrap().entries.iter().position(|e| e.id == "acp-usage").unwrap();
                v.choose(c.key(i), false, w, cx);
            }
        });
        if text != "draft" { h.visual.simulate_keystrokes("escape enter"); }
        assert!(h.actions.lock().unwrap().is_empty());
        if !matches!(text, "draft" | "/usage") {
            assert!(h.requests.lock().unwrap().is_empty(), "{text:?}");
            continue;
        }
        let Some(ComposerRequest::Submit(op)) = h.requests.lock().unwrap().pop() else { panic!("missing query: {text:?}") };
        assert_eq!(op.consumes_draft(), text == "/usage");
        assert!(op.binding.valid_standalone(text));
        h.update(|v, _, cx| {
            v.composer_bound(op.op_id, true, cx);
            let usage = SessionUsage { context: Some((12, 64000)), tokens: 304 };
            v.receive_composer(ComposerUpdate::Result {
                receipt: op.receipt(v.composer.card.as_deref().unwrap_or_default()),
                op_id: op.op_id, outcome: OperationOutcome::Usage(usage),
            }, cx);
            assert!(matches!(v.composer.menu, Some(Menu::Usage(u)) if u == usage));
            if text == "draft" { assert_eq!(v.input.draft.read(cx).text, text); }
        });
        h.visual.simulate_keystrokes(if text == "draft" { "enter" } else { "escape" });
        h.update(|v, _, _| assert!(v.composer.menu.is_none()));
        assert_eq!(h.actions.lock().unwrap().len(), 1);
        assert!(h.requests.lock().unwrap().is_empty());
    }
}

#[::core::prelude::v1::test]
fn acp_plan_is_one_confirmed_task_and_never_a_permission_switch() {
    use matou_native_runtime::protocol::{
        AgMode, CommandSource, ComposerUpdate, Discovery, DiscoveredCommand, PermissionFact,
    };
    let provider = ProviderId::Antigravity;
    for (text, valid, revoke) in [
        ("/plan 写一行摘要", true, false), ("/plan 继续", true, true),
        ("/plan", false, false), ("/plan on", false, false), ("/plan off", false, false),
        ("/plan more /goal test", false, false), ("/plan next\nstep", false, false),
    ] {
        let mut h = Harness::for_provider(text, provider);
        h.update(|v, _, cx| {
            let mut menu = setting_menu(provider, 2, false, "a", "low");
            let ComposerUpdate::Catalog { permission, scope, .. } = &mut menu else { unreachable!() };
            *permission = Some(PermissionFact::Antigravity(AgMode::Default));
            let scope = *scope;
            v.receive_composer(menu, cx);
            v.receive_composer(ComposerUpdate::Discovery {
                scope, sequence: 1, snapshot: Discovery::Ready(vec![DiscoveredCommand {
                    name: "plan".into(), source: CommandSource::AntigravityPlan { revision: 4 }, skill_ticket: None,
                }]),
            }, cx);
        });
        h.visual.simulate_keystrokes("escape enter");
        assert!(h.requests.lock().unwrap().is_empty());
        h.update(|v, _, cx| {
            assert_eq!(matches!(v.composer.menu, Some(Menu::Confirm(_))), valid, "{text}");
            if revoke {
                v.receive_composer(ComposerUpdate::Discovery {
                    scope: v.composer.catalog.as_ref().unwrap().scope,
                    sequence: 2, snapshot: Discovery::Ready(vec![]),
                }, cx);
            }
        });
        if valid { h.visual.simulate_keystrokes("down enter"); }
        assert!(h.actions.lock().unwrap().is_empty());
        let requests = h.requests.lock().unwrap();
        if valid && !revoke {
            let [ComposerRequest::Submit(op)] = requests.as_slice() else { panic!("expected a single request") };
            assert!(!op.changes_policy() && op.consumes_draft());
            assert_eq!(op.binding.antigravity_plan_task(text), Some("写一行摘要"));
        } else {
            assert!(requests.is_empty(), "{text}");
        }
    }
}

#[::core::prelude::v1::test]
fn pure_plan_switches_submit_directly_but_dsh_model_tasks_require_confirmation() {
    use matou_native_runtime::protocol::{ApprovalPolicy, CommandSource, ComposerUpdate, Discovery, DiscoveredCommand, PermissionFact, Reviewer, SandboxScope};
    for provider in [ProviderId::Dsh, ProviderId::Codex] {
        for (active, text, target) in [
            (true, "draft", Some("plan-off")),
            (false, "/plan", Some("plan-on")),
            (true, "/plan off", Some("plan-off")),
            (false, "/plan on", None),
            (false, "/plan 制订测试计划", (provider == ProviderId::Dsh).then_some("plan-on")),
            (false, "/plan off", None),
            (false, "/plan /goal clear", None),
            (false, "/plan task\n/goal clear", None),
            (true, "/plan", None),
            (true, "/plan off\n/goal task", None),
        ] {
            let mut h = Harness::for_provider(text, provider);
            h.update(|v, _, cx| {
                let mut menu = setting_menu(provider, 2, false, "a", "low");
                let ComposerUpdate::Catalog { permission, codex_plan_change, codex_approval_change, scope, .. } = &mut menu else { unreachable!() };
                *permission = Some(if provider == ProviderId::Codex {
                    *codex_plan_change = true;
                    *codex_approval_change = true;
                    PermissionFact::Codex { plan: active, sandbox: SandboxScope::ReadOnly,
                        approval: ApprovalPolicy::OnRequest, reviewer: Reviewer::User }
                } else { PermissionFact::Dsh { workspace_write: false, full_access: false, plan: active } });
                let scope = *scope;
                v.receive_composer(menu, cx);
                v.receive_composer(ComposerUpdate::Discovery {
                    scope, sequence: 1,
                    snapshot: Discovery::Ready(vec![DiscoveredCommand {
                        name: "plan".into(), source: CommandSource::DshPlan { active }, skill_ticket: None,
                    }]),
                }, cx);
            });
            let choose = |h: &mut Harness| {
                if text == "draft" {
                    h.click("composer-plus");
                    h.click("composer-row-0");
                } else {
                    h.visual.simulate_keystrokes("escape enter");
                }
            };
            choose(&mut h);
            let task = text == "/plan 制订测试计划" && provider == ProviderId::Dsh;
            if task {
                h.visual.update(|w,cx|w.draw(cx).clear());
                assert!(h.visual.debug_bounds("composer-cost").is_some());
            }
            assert_eq!(h.requests.lock().unwrap().len(), usize::from(target.is_some() && !task), "{text}");
            assert!(h.actions.lock().unwrap().is_empty(), "{text}");
            h.update(|v, _, cx| {
                assert_eq!(matches!(v.composer.menu, Some(Menu::Confirm(_))), task, "{text}");
                assert_eq!(v.input.draft.read(cx).text, text);
            });
            if let Some(target) = target {
                if task {
                    h.visual.simulate_keystrokes("enter");
                    assert!(h.requests.lock().unwrap().is_empty());
                    choose(&mut h);
                    h.visual.simulate_keystrokes("down enter");
                }
                let Some(ComposerRequest::Submit(op)) = h.requests.lock().unwrap().pop() else { panic!("{text}") };
                assert_eq!(op.consumes_draft(), text != "draft");
                assert_eq!(op.binding.key.version, target);
                assert!(op.changes_policy() && op.binding.valid_plan_switch(text));
                assert_eq!(op.binding.sends_plan_task(), text == "/plan 制订测试计划");
                assert_eq!(op.binding.key.source == "codex-plan", provider == ProviderId::Codex);
            }
        }
    }
}

#[::core::prelude::v1::test]
fn permission_change_requires_a_separate_confirmation_and_keeps_draft() {
    use matou_native_runtime::protocol::{AgMode, ClaudeMode, ComposerUpdate, PermissionFact};
    use matou_native_runtime::protocol::{ApprovalPolicy, SandboxScope, Reviewer};
    let codex = |approval| PermissionFact::Codex { plan: false,
        sandbox: SandboxScope::ReadOnly, approval, reviewer: Reviewer::User,
    };
    for (provider, mode, target, needs_confirm) in [
        (ProviderId::Claude, PermissionFact::Claude(ClaudeMode::Default), "bypassPermissions", true),
        (ProviderId::Claude, PermissionFact::Claude(ClaudeMode::Plan), "default", true),
        (ProviderId::Antigravity, PermissionFact::Antigravity(AgMode::Plan), "default", true),
        (ProviderId::Dsh, PermissionFact::Dsh { workspace_write: true, full_access: false, plan: true }, "danger-full-access", true),
        (ProviderId::Dsh, PermissionFact::Dsh { workspace_write: true, full_access: false, plan: true }, "read-only", false),
        (ProviderId::Codex, codex(ApprovalPolicy::OnRequest), "untrusted", false),
        (ProviderId::Codex, codex(ApprovalPolicy::Untrusted), "on-request", false),
    ] {
        let mut h = Harness::for_provider("unsent", provider);
        h.update(|v, _, cx| {
            if provider == ProviderId::Codex {
                let mut display = setting_menu(provider, 2, false, "a", "low");
                if let ComposerUpdate::Catalog { permission, .. } = &mut display { *permission = Some(mode); }
                v.receive_composer(display, cx);
                assert!(v.composer.catalog.as_ref().unwrap().entries.iter().all(|e| e.kind != Kind::Permission));
            }
            let mut update = setting_menu(provider, 3, false, "a", "low");
            if let ComposerUpdate::Catalog { permission, codex_approval_change, .. } = &mut update {
                *permission = Some(mode);
                *codex_approval_change = provider == ProviderId::Codex;
            }
            v.receive_composer(update, cx);
            let c = v.composer.catalog.as_ref().unwrap();
            let label = c.control.permission.as_deref().unwrap();
            let detail = c.control.permission_detail.as_deref().unwrap();
            assert_eq!(detail.matches(label).count(), 1, "{detail}");
            assert!(!detail.contains("unavailable") && !detail.contains("cannot be verified here"), "{detail}");
            if provider == ProviderId::Codex {
                assert!(label.contains("Read-only sandbox") && label.contains(if target == "untrusted" {
                    "On request"
                } else { "Untrusted" }), "{label}");
            }
        });
        h.click("composer-current-permission");
        let (mut current_row, mut target_row) = (0, 0);
        h.update(|v, _, cx| {
            let entries = &v.composer.catalog.as_ref().unwrap().entries;
            let rows = v.composer.rows("", cx);
            current_row = rows.iter().position(|&i| entries[i].id == "permission").unwrap();
            target_row = rows.iter().position(|&i| entries[i].id == "permission-value" && entries[i].version == target).unwrap();
        });
        const ROWS: [&str; 6] = [
            "composer-row-0",
            "composer-row-1",
            "composer-row-2",
            "composer-row-3",
            "composer-row-4",
            "composer-row-5",
        ];
        h.click(ROWS[current_row]);
        assert!(h.requests.lock().unwrap().is_empty());
        h.update(|v, _, _| assert!(v.composer.menu.is_none(), "current mode does not change anything"));
        h.click("composer-current-permission");
        h.click(ROWS[target_row]);
        if needs_confirm {
            h.update(|v, _, cx| {
                assert!(matches!(v.composer.menu, Some(Menu::Confirm(_))));
                assert_eq!(v.input.draft.read(cx).text.as_str(), "unsent");
            });
            h.visual.simulate_keystrokes("enter"); // Cancel by default on high-risk confirmation.
            assert!(h.requests.lock().unwrap().is_empty());
            h.click("composer-current-permission");
            h.click(ROWS[target_row]);
            h.visual.simulate_keystrokes("down enter");
        }
        let Some(ComposerRequest::Submit(op)) = h.requests.lock().unwrap().pop() else { panic!("missing bind") };
        assert_eq!(op.binding.key.id, "permission-value");
        assert_eq!(op.binding.key.version, target);
        assert_eq!(op.policy_confirmed(), needs_confirm, "confirmation must cross the owner boundary");
        assert!(!op.consumes_draft());
        h.update(|v, _, cx| v.composer_bound(op.op_id, true, cx));
        assert!(matches!(h.actions.lock().unwrap().as_slice(),
            [ConversationAction::SubmitDraft { operation: Some(sent), .. }] if sent == &op));
        h.update(|v, _, cx| {
            v.receive_composer(ComposerUpdate::Result {
                receipt: op.receipt(v.composer.card.as_deref().unwrap_or_default()),
                op_id: op.op_id,
                outcome: matou_native_runtime::protocol::OperationOutcome::Unknown,
            }, cx);
            assert!(!v.composer_can_send());
            assert_eq!(v.input.draft.read(cx).text.as_str(), "unsent");
            v.handle_runtime_update(matou_native_runtime::protocol::ConversationUpdate::Restore(
                matou_native_runtime::protocol::RestoreStatus::Restored,
            ), cx);
            assert!(v.unconfirmed_operations().is_empty());
        });
    }
}

#[::core::prelude::v1::test]
fn image_picker_describes_workspace_scope_and_size_before_selection() {
    use matou_native_runtime::protocol::ComposerUpdate;
    let mut h = Harness::for_provider("", ProviderId::Claude);
    h.update(|v, _, cx| {
        let mut update = setting_menu(ProviderId::Claude, 3, false, "deepseek-flash", "high");
        if let ComposerUpdate::Catalog { files, .. } = &mut update { *files = true; }
        v.receive_composer(update, cx);
        let item = v.composer.catalog.as_ref().unwrap().entries.iter().find(|e| e.kind == Kind::File).unwrap();
        assert_eq!(item.label, "Add images");
        assert!(item.detail.contains("auto-compressed"));
    });
}

#[::core::prelude::v1::test]
fn dropped_documents_use_explicit_paths_without_image_support_and_refusal_blocks_send() {
    use crate::conversation_materials::MaterialTray;
    use matou_native_runtime::protocol::{ComposerUpdate, MaterialEdit};
    let mut h = Harness::for_provider("keep", ProviderId::Antigravity);
    let file = std::path::PathBuf::from("项目 甲/文件.txt");
    h.update(|v, _, cx| {
        let mut update = setting_menu(ProviderId::Antigravity, 3, false, "deepseek-flash", "high");
        if let ComposerUpdate::Catalog { references, files, .. } = &mut update {
            *references = true;
            *files = false;
        }
        v.receive_composer(update, cx);
        let entry = v.composer.catalog.as_ref().unwrap().entries.iter().find(|e| e.kind == Kind::File).unwrap();
        assert_eq!(entry.detail, "Paths only");
        v.prepare_files(MaterialTray::drop_files(std::slice::from_ref(&file)).unwrap(), cx);
    });
    h.cx.run_until_parked();
    let id = match h.requests.lock().unwrap().as_slice() {
        [ComposerRequest::EditMaterial(r)] if matches!(&r.edit,
            MaterialEdit::ReferenceFiles { revision: 3, paths } if paths.as_slice() == std::slice::from_ref(&file)) => r.request_id,
        _ => panic!("expected one path-only preview request"),
    };
    h.update(|v, _, cx| {
        v.receive_composer(ComposerUpdate::MaterialRejected { scope: 7, request_id: id }, cx);
        assert!(v.composer_message(None, false).unwrap().contains("References not added"));
        assert!(!v.composer_can_send());
        crate::conversation_input::send(v, cx);
        assert_eq!(v.input.draft.read(cx).text, "keep");
    });
    assert!(h.actions.lock().unwrap().is_empty());
}

fn start_image_selection(h: &mut Harness) {
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, out.into_inner());
    h.update(|v, w, cx| {
        v.composer
            .catalog
            .as_mut()
            .unwrap()
            .entries
            .push(entry("file", "local", Kind::File));
        v.prepare_files(
            crate::conversation_materials::Intent::Images(vec![image]),
            cx,
        );
        v.input.draft.update(cx, |e, cx| {
            e.replace_text_in_range(Some(0..4), "new text", w, cx)
        });
    });
}

#[::core::prelude::v1::test]
fn image_selection_waits_for_latest_confirmed_text() {
    use matou_native_runtime::protocol::MaterialEdit;
    for early_ack in [false, true] {
        let mut h = Harness::new("keep");
        start_image_selection(&mut h);
        if early_ack {
            h.ack();
        }
        h.cx.run_until_parked();
        h.update(|v, _, _| assert!(!v.composer_can_send()));
        if !early_ack {
            assert!(h.requests.lock().unwrap().is_empty());
            h.ack();
        }
        h.update(|v, _, cx| {
            assert_eq!(v.input.draft.read(cx).text, "new text");
            crate::conversation_input::send(v, cx);
        });
        assert!(h.actions.lock().unwrap().is_empty());
        assert!(
            matches!(h.requests.lock().unwrap().as_slice(), [ComposerRequest::EditMaterial(r)]
            if r.version == 2 && matches!(&r.edit, MaterialEdit::Preview(items) if items.len() == 1))
        );
    }
}

#[::core::prelude::v1::test]
fn image_selection_target_change_keeps_draft_and_blocks_plain_send() {
    let mut h = Harness::new("keep");
    start_image_selection(&mut h);
    h.update(|v, _, _| v.composer.catalog.as_mut().unwrap().revision += 1);
    h.cx.run_until_parked();
    h.ack();
    h.update(|v, _, cx| {
        assert_eq!(v.input.draft.read(cx).text, "new text");
        assert!(!v.composer_can_send());
        assert!(
            v.composer_message(None, false)
                .unwrap()
                .contains("Select again")
        );
    });
    assert!(h.requests.lock().unwrap().is_empty());
}

#[::core::prelude::v1::test]
fn image_selection_no_ack_can_be_removed_without_late_preview() {
    let mut h = Harness::new("keep");
    start_image_selection(&mut h);
    h.cx.run_until_parked();
    h.cx.background_executor
        .advance_clock(std::time::Duration::from_secs(6));
    h.cx.run_until_parked();
    h.update(|v, _, _| assert!(v.composer.file_retry.is_some() && !v.composer_can_send()));
    h.click("composer-discard-selection");
    h.send_text("new text");
}

#[::core::prelude::v1::test]
fn image_selection_never_rebases_onto_another_tray_generation_or_card() {
    for change in ["tray", "generation", "card", "scope"] {
        let mut h = Harness::new("keep");
        start_image_selection(&mut h);
        h.cx.run_until_parked();
        h.update(|v, _, _| match change {
            "tray" => v.composer.material_view += 1,
            "generation" => v.input.authority.as_mut().unwrap().generation = "other".into(),
            "card" => v.composer.card = Some("other".into()),
            _ => v.composer.catalog.as_mut().unwrap().scope += 1,
        });
        h.ack();
        h.update(|v, _, _| {
            assert!(v.composer.preparing_files.is_none());
            assert_eq!(
                v.composer.file_retry.is_some(),
                matches!(change, "tray" | "generation")
            );
        });
        assert!(h.requests.lock().unwrap().is_empty());
    }
}

#[::core::prelude::v1::test]
fn image_selection_rejection_cannot_fall_back_to_text() {
    let mut h = Harness::new("keep");
    start_image_selection(&mut h);
    h.cx.run_until_parked();
    h.ack();
    h.update(|v, _, cx| {
        let request_id = v.composer.material_pending.unwrap();
        v.receive_composer(
            matou_native_runtime::protocol::ComposerUpdate::MaterialRejected {
                scope: 7,
                request_id,
            },
            cx,
        );
        assert!(!v.composer_can_send());
        crate::conversation_input::send(v, cx);
    });
    assert!(h.actions.lock().unwrap().is_empty());
}

#[::core::prelude::v1::test]
fn image_selection_multiple_typing_batches_only_preview_final_version() {
    let mut h = Harness::new("keep");
    start_image_selection(&mut h);
    h.cx.run_until_parked();
    h.update(|v, w, cx| {
        v.input.draft.update(cx, |e, cx| {
            e.replace_text_in_range(Some(0..8), "正文", w, cx)
        });
    });
    h.ack();
    assert!(
        matches!(h.requests.lock().unwrap().as_slice(), [ComposerRequest::EditMaterial(r)] if r.version == 3)
    );
    h.update(|v, _, cx| assert_eq!(v.input.draft.read(cx).text, "正文"));
}

#[::core::prelude::v1::test]
fn mounted_card_waits_for_project_commands_and_retries_without_sending_the_draft() {
    use matou_native_runtime::protocol::{CommandItem, CommandMenu, ComposerUpdate};
    let mut h = Harness::new("/model");
    h.visual.simulate_keystrokes("end");
    let menu = |sequence, menu| ComposerUpdate::Commands {
        scope: 7,
        sequence,
        menu,
    };
    h.update(|v, _, cx| {
        v.composer.card = Some("project".into());
        v.composer.menu = Some(Menu::Token(0..6));
        v.receive_composer(menu(1, CommandMenu::Reading), cx);
        assert!(v.composer.rows("/model", cx).is_empty());
    });
    h.visual.simulate_keystrokes("enter");
    h.update(|v, _, cx| {
        v.receive_composer(menu(1, CommandMenu::Unavailable), cx);
        assert!(v.composer.commands.failed && v.composer.rows("/model", cx).is_empty());
    });
    h.visual.simulate_keystrokes("enter");
    h.update(|v, _, cx| {
        assert!(v.composer.commands.reading);
        assert_eq!(v.input.draft.read(cx).text, "/model");
        v.receive_composer(
            menu(
                2,
                CommandMenu::Ready(vec![CommandItem {
                    name: "model".into(),
                    description: "Pick model".into(),
                    panel: false,
                }]),
            ),
            cx,
        );
        let rows = v.composer.rows("/model", cx);
        assert_eq!(rows.len(), 1);
        assert_eq!(v.composer.entry(rows[0]).native, "model");
    });
    let requests = h.requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .any(|r| matches!(r, ComposerRequest::RefreshCommands { scope: 7 }))
    );
    assert!(
        !requests
            .iter()
            .any(|r| matches!(r, ComposerRequest::Submit(_)))
    );
}

#[::core::prelude::v1::test]
fn local_card_actions_never_create_or_shadow_an_agent_command() {
    use matou_native_runtime::protocol::{CommandItem,CommandMenu,ComposerUpdate};
    let mut h=Harness::for_provider("/", ProviderId::Codex);
    h.update(|v,_,cx|{
        let catalog=v.composer.catalog.as_mut().unwrap();
        continuation::add_card_actions(&mut catalog.entries,v.strip_locale);
        let menu=|sequence,name:&str|ComposerUpdate::Commands{scope:7,sequence,
            menu:CommandMenu::Ready(vec![CommandItem{name:name.into(),description:String::new(),panel:false}])};
        v.composer.menu=Some(Menu::Token(0..1));
        v.receive_composer(menu(1,"clear"),cx);
        let hits=v.composer.rows("/",cx);
        assert_eq!(hits.len(),1);
        assert_eq!(v.composer.key(hits[0]).id,"agent-panel");
        v.receive_composer(menu(2,"rename"),cx);
        assert!(!v.composer.rows("/",cx).iter().any(|&i|v.composer.catalog.as_ref().unwrap().entries[i].native=="clear"));
        v.composer.menu=Some(Menu::Browse);
        assert!(v.composer.rows("",cx).iter().any(|&i|v.composer.catalog.as_ref().unwrap().entries[i].native=="clear"));
    });
}

#[::core::prelude::v1::test]
fn native_commands_follow_the_current_card_and_never_confirm_a_replaced_item() {
    use matou_native_runtime::protocol::{CommandItem, CommandMenu, ComposerUpdate};
    let mut h = Harness::for_provider("/", ProviderId::Antigravity);
    let menu = |scope, sequence, name: &str| ComposerUpdate::Commands {
        scope,
        sequence,
        menu: CommandMenu::Ready(vec![CommandItem {
            name: name.into(),
            description: "Project action".into(),
            panel: false,
        }]),
    };
    h.update(|v, w, cx| {
        v.composer.menu = Some(Menu::Token(0..1));
        v.receive_composer(menu(7, 1, "rename"), cx);
        let rows = v.composer.rows("/", cx);
        assert_eq!(rows.len(), 1);
        let old = v.composer.row_key(rows[0]);
        let key = v.composer.key(rows[0]);
        v.receive_composer(menu(7, 2, "rename"), cx);
        assert_eq!(v.composer.lookup(&key).unwrap().native, "rename");
        v.receive_composer(menu(8, 44, "other"), cx);
        v.receive_composer(menu(7, 3, "resume"), cx);
        assert!(v.composer.lookup(&key).is_none());
        v.receive_composer(menu(7, 1, "rename"), cx);
        v.choose(old, false, w, cx);
        let rows = v.composer.rows("/", cx);
        assert_eq!(rows.len(), 1);
        assert_eq!(v.composer.entry(rows[0]).native, "resume");
        assert_eq!(v.input.draft.read(cx).text, "/");
    });
}

#[::core::prelude::v1::test]
fn agent_panel_uses_the_live_selection_and_drops_events_after_escape() {
    use matou_native_runtime::protocol::{
        CommandItem, CommandMenu, ComposerUpdate, PanelInput, PanelKey, PanelPage, PanelRow,
        PanelState,
    };
    let mut h = Harness::new("/theme");
    h.visual.simulate_keystrokes("end");
    h.update(|v, _, cx| {
        v.composer.menu = Some(Menu::Token(0..6));
        v.receive_composer(
            ComposerUpdate::Commands {
                scope: 7,
                sequence: 25,
                menu: CommandMenu::Ready(vec![CommandItem {
                    name: "theme".into(),
                    description: "Choose theme".into(),
                    panel: true,
                }]),
            },
            cx,
        );
    });
    h.visual.simulate_keystrokes("enter");
    let id = h
        .requests
        .lock()
        .unwrap()
        .iter()
        .find_map(|event| match event {
            ComposerRequest::CommandPanel {
                scope: 7,
                request_id,
                input: PanelInput::Open { name, sequence: 25 },
            } if name == "theme" => Some(*request_id),
            _ => None,
        })
        .expect("Open the actual command");
    let page = |request_id| ComposerUpdate::CommandPanel {
        scope: 7,
        request_id,
        state: PanelState::Ready(PanelPage {
            capture: false,
            revision: 53,
            title: "Theme".into(),
            focus: Some(0),
            hint: String::new(),
            rows: vec![PanelRow {
                label: "Dark".into(),
                current: true,
                choice: true,
            }],
        }),
    };
    h.update(|v, _, cx| {
        assert_eq!(v.input.draft.read(cx).text, "");
        v.receive_composer(page(id), cx);
    });
    h.visual.simulate_keystrokes("down escape");
    h.update(|v, w, cx| {
        v.receive_composer(page(id), cx);
        assert!(v.composer.menu.is_none() && v.input.focus.is_focused(w));
        assert!(v.input.draft.read(cx).text.is_empty());
    });
    let requests = h.requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .any(|r| matches!(r, ComposerRequest::CommandPanel{request_id,
        input:PanelInput::Press{revision:53,key:PanelKey::Down},..} if *request_id==id))
    );
    assert!(
        matches!(requests.last(),Some(ComposerRequest::CommandPanel{request_id,input:PanelInput::Close,..}) if *request_id==id)
    );
    assert!(
        !requests
            .iter()
            .any(|r| matches!(r, ComposerRequest::Submit(_)))
    );
}

#[::core::prelude::v1::test]
fn codex_feedback_requires_a_live_command_and_logs_are_opt_in() {
    use matou_native_runtime::protocol::{CommandItem, CommandMenu, ComposerUpdate};
    for (keys, expected) in [
        ("escape", None),
        ("tab tab enter", Some(false)),
        ("tab space tab enter", Some(true)),
    ] {
        let mut h = Harness::for_provider("/feedback display issue", ProviderId::Codex);
        h.update(|v, _, cx| {
            let mut catalog = codex_menu(2, false, "a", "low");
            let ComposerUpdate::Catalog {
                scope,
                codex_feedback,
                ..
            } = &mut catalog
            else {
                unreachable!()
            };
            *codex_feedback = Some("codex-approval:1:2".into());
            let scope = *scope;
            v.receive_composer(catalog, cx);
            assert!(
                !v.composer
                    .catalog
                    .as_ref()
                    .unwrap()
                    .entries
                    .iter()
                    .any(|e| e.id == "codex-feedback")
            );
            v.receive_composer(
                ComposerUpdate::Commands {
                    scope,
                    sequence: 1,
                    menu: CommandMenu::Ready(vec![CommandItem {
                        name: "feedback".into(),
                        description: "Report an issue".into(),
                        panel: false,
                    }]),
                },
                cx,
            );
            assert!(
                v.composer
                    .catalog
                    .as_ref()
                    .unwrap()
                    .entries
                    .iter()
                    .any(|e| e.id == "codex-feedback")
            );
        });
        h.visual.simulate_keystrokes("escape enter");
        h.visual.update(|w, cx| w.draw(cx).clear());
        h.update(|v, _, cx| {
            let form = v
                .composer
                .feedback_form
                .as_ref()
                .expect("feedback opened in card");
            assert_eq!(form.editor.read(cx).text, "display issue");
        });
        assert!(h.requests.lock().unwrap().is_empty());
        h.visual.simulate_keystrokes(keys);
        assert!(h.actions.lock().unwrap().is_empty());
        let requests = h.requests.lock().unwrap();
        if let Some(logs) = expected {
            let [ComposerRequest::Submit(op)] = requests.as_slice() else {
                panic!("expected one confirmed submission")
            };
            assert_eq!(op.binding.key.id, "codex-feedback");
            assert_eq!(op.feedback.as_ref().unwrap().include_history, logs);
        } else {
            assert!(requests.is_empty());
        }
    }
}

#[cfg(target_os = "macos")]
#[::core::prelude::v1::test]
fn dictation_inserts_only_final_text_on_the_original_card() {
    for (state, changed, inserted) in [
        (4, false, false),
        (1, false, false),
        (3, true, false),
        (3, false, true),
    ] {
        let mut h = Harness::new("原草稿");
        h.update(|v, w, cx| { v.composer.card=Some("voice-card".into()); v.open_card_action("dictate", w, cx); });
        h.visual.update(|w, cx| w.draw(cx).clear());
        h.update(|v, w, cx| {
            if changed {
                v.composer.catalog.as_mut().unwrap().scope += 1;
            }
            v.test_dictation(state, "听写结果", w, cx);
            assert_eq!(
                v.input.draft.read(cx).text,
                if inserted {
                    "原草稿听写结果"
                } else {
                    "原草稿"
                }
            );
        });
        let actions = h.actions.lock().unwrap();
        if inserted {
            assert!(
                matches!(actions.as_slice(),[ConversationAction::EditDraft{text,composing:false,..}] if text=="原草稿听写结果")
            );
        } else {
            assert!(actions.is_empty());
        }
        assert!(
            !h.requests
                .lock()
                .unwrap()
                .iter()
                .any(|r| matches!(r, ComposerRequest::Submit(_)))
        );
    }
    let mut h = Harness::new("");
    h.update(|v, w, cx| { v.composer.card=Some("voice-card".into()); v.open_card_action("dictate", w, cx); });
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.visual.simulate_keystrokes("escape");
    h.update(|v, w, cx| {
        assert!(v.input.focus.is_focused(w));
        assert!(v.input.draft.read(cx).text.is_empty());
    });
}

fn start_history_edit(h: &mut Harness) {
    use matou_native_runtime::conversation::continuation::{Preview, Purpose, Update};
    h.update(|v, _, cx| {
        v.receive_continuation(
            Update::Preview(Preview {
                ticket: "edit-first".into(),
                purpose: Purpose::Edit,
                source: "test".into(),
                count: 0,
                last: String::new(),
                edit: "original".into(),
                native: false,
                partial: false,
                attachments: false,
                files: vec![],
                files_unavailable: None,
                worktree: None,
            }),
            cx,
        );
    });
    h.click("context-accept");
    h.update(|v, _, _| assert!(!v.composer_can_send()));
}

#[::core::prelude::v1::test]
fn rewind_preserves_select_all_between_confirm_and_draft_receipt() {
    use matou_native_runtime::conversation::continuation::{Purpose, Update};
    let paste = |h: &mut Harness| {
        h.visual.update(|w, cx| {
            w.draw(cx).clear();
            cx.write_to_clipboard(ClipboardItem::new_string("changed".into()));
        });
        h.visual.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        });
    };
    for (replace, early, received, expected) in [
        (true, false, "original", "changed"),
        (false, false, "original", "originalchanged"),
        (true, false, "different", "differentchanged"),
        (true, true, "original", "changed"),
        (false, true, "original", "originalchanged"),
    ] {
        let mut h = Harness::new("");
        start_history_edit(&mut h);
        if replace {
            h.visual.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-a"
            } else {
                "ctrl-a"
            });
        }
        if early {
            paste(&mut h);
            // Before the reply, never write the new text onto the previous draft.
            assert!(h.actions.lock().unwrap().is_empty());
        }
        h.update(|v, _, cx| {
            v.receive_continuation(
                Update::Pending {
                    purpose: Purpose::Edit,
                    last: String::new(),
                    files: false,
                },
                cx,
            );
            v.handle_runtime_update(
                ConversationUpdate::Draft(ConversationDraft {
                    generation: "g".into(),
                    version: 2,
                    text: received.into(),
                    view: Default::default(),
                }),
                cx,
            );
        });
        if !early {
            paste(&mut h);
        }
        h.update(|v, _, cx| {
            assert_eq!(v.input.draft.read(cx).text, expected);
        });
        assert!(matches!(
            h.actions.lock().unwrap().as_slice(),
            [ConversationAction::EditDraft { generation, version: 2, text, .. }]
                if generation == "g" && text == expected
        ));
        h.ack();
        h.update(|v, _, _| assert_eq!(v.input.authority.as_ref().unwrap().text, expected));
    }
}

#[::core::prelude::v1::test]
fn rejected_history_edit_keeps_any_new_typing_and_never_sends_it() {
    use matou_native_runtime::conversation::continuation::Update;
    for interrupted in [false, true] {
        for typed in [false, true] {
            let mut h = Harness::new("unsent");
            start_history_edit(&mut h);
            h.update(|v, _, cx| assert_eq!(v.input.draft.read(cx).text, "original"));
            if typed {
                h.visual.simulate_input("8");
            }
            h.update(|v, _, cx| {
                if interrupted {
                    v.input.disconnected(cx);
                } else {
                    v.receive_continuation(Update::Error("Expired".into()), cx);
                }
                assert_eq!(v.input.authority.as_ref().unwrap().text, "unsent");
                assert_eq!(
                    v.input.draft.read(cx).text,
                    if typed { "original8" } else { "unsent" }
                );
                if typed {
                    crate::conversation_input::send(v, cx);
                }
            });
            assert!(h.actions.lock().unwrap().is_empty());
        }
    }
}

fn goal_menu(revision: u64, active: bool, phase: matou_native_runtime::protocol::GoalPhase)
    -> matou_native_runtime::protocol::ComposerUpdate
{
    use matou_native_runtime::protocol::{ApprovalPolicy, ComposerUpdate, GoalUsage,
        GoalView, PermissionFact, Reviewer, SandboxScope};
    let mut update = codex_menu(revision, false, "a", "low");
    let ComposerUpdate::Catalog { permission, codex_plan_change, codex_approval_change, codex_goal, .. }
        = &mut update else { unreachable!() };
    *permission = Some(PermissionFact::Codex { plan: active, sandbox: SandboxScope::ReadOnly,
        approval: ApprovalPolicy::OnRequest, reviewer: Reviewer::User });
    *codex_plan_change = true;
    *codex_approval_change = true;
    let objective = if phase == matou_native_runtime::protocol::GoalPhase::Paused { "existing goal" } else { "" };
    *codex_goal = Some(GoalView { ticket: format!("goal-{revision}"), phase,
        objective: objective.into(), usage: GoalUsage::Tokens { used: 0, budget: None } });
    update
}

#[::core::prelude::v1::test]
fn a01_edit_during_plan_exit_preserves_new_goal_text() {
    use matou_native_runtime::protocol::{ComposerUpdate, GoalPhase, OperationOutcome};
    let mut h = Harness::new("");
    h.update(|v, _, cx| {
        v.receive_composer(goal_menu(2, true, GoalPhase::None), cx);
        v.select_goal_draft(cx);
    });
    let Some(ComposerRequest::Submit(exit)) = h.requests.lock().unwrap().pop() else { panic!("missing exit") };
    h.update(|v, _, cx| v.composer_bound(exit.op_id, true, cx));
    assert!(matches!(h.actions.lock().unwrap().pop(), Some(ConversationAction::SubmitDraft { .. })));
    h.visual.simulate_keystrokes("g o a l");
    h.ack();
    h.update(|v, _, cx| {
        assert_eq!(v.input.draft.read(cx).text, "goal");
        assert_ne!(v.input.authority.as_ref().unwrap().version, exit.version);
        let receipt = exit.receipt(v.composer.card.as_deref().unwrap_or_default());
        let mut snapshot = goal_menu(3, false, GoalPhase::None);
        if let ComposerUpdate::Catalog { readback, .. } = &mut snapshot { *readback = Some(receipt.clone()); }
        v.receive_composer(snapshot, cx);
        v.receive_composer(ComposerUpdate::Result { receipt, op_id: exit.op_id, outcome: OperationOutcome::Applied }, cx);
        assert!(matches!(v.composer.draft_intent(), DraftIntent::GoalDraft));
        assert!(matches!(v.composer.mode_pill(), Some(ModePill::Intent(DraftIntent::GoalDraft))));
        assert_eq!(v.input.draft.read(cx).text, "goal");
    });
    h.click("composer-remove");
    h.update(|v, _, cx| {
        assert!(v.composer.selected.is_none());
        assert_eq!(v.input.draft.read(cx).text, "goal");
    });
}

#[::core::prelude::v1::test]
fn a01_cancel_or_close_plan_exit_drops_only_the_pending_goal_action() {
    use matou_native_runtime::protocol::{GoalPhase, GoalDecision, GoalChoice};
    for restart in [false, true] {
        for close in [false, true] {
            let mut h = Harness::new("keep");
            h.update(|v, _, cx| {
                v.receive_composer(goal_menu(2, true, if restart { GoalPhase::Paused } else { GoalPhase::None }), cx);
                // Unknown permission requires an explicit confirmation.
                v.composer.facts.permission = None;
                if restart {
                    let (key, _) = v.composer.current_goal().unwrap();
                    let mut op = v.setting_op(key).unwrap();
                    op.goal = Some(GoalDecision::Confirm(GoalChoice::Resume));
                    v.submit_goal_control(op, cx);
                    assert!(v.composer.pending_goal_restart.is_some());
                } else {
                    v.select_goal_draft(cx);
                    assert!(v.composer.select_goal_after_exit.is_some());
                }
                let Some(Menu::Confirm(exit)) = &v.composer.menu else { panic!("missing confirmation") };
                let id = exit.op_id;
                v.composer.cancel_goal_exit(id + 1);
                assert_eq!(v.composer.exiting_plan_for_goal(id), restart);
                assert_eq!(v.composer.select_goal_after_exit == Some(id), !restart);
                if close { v.composer.close(); } else { v.confirm_tail(0, cx); }
                assert!(v.composer.pending_goal_restart.is_none());
                assert!(v.composer.select_goal_after_exit.is_none());
                assert_eq!(v.input.draft.read(cx).text, "keep");
            });
            assert!(h.requests.lock().unwrap().is_empty());
        }
    }
}

#[::core::prelude::v1::test]
fn a01_blocked_exit_does_not_leave_goal_selection_pending() {
    let mut h = Harness::new("keep");
    h.update(|v, _, cx| {
        v.receive_composer(goal_menu(2, true, matou_native_runtime::protocol::GoalPhase::None), cx);
        for rich in [true, false] {
            v.composer.rich = rich;
            v.composer.feedback = None;
            if !rich {
                v.engine = EngineState::Ready { idle: false, waiting: false, root_running: true, background_tasks: 0 };
            }
            v.select_goal_draft(cx);
            assert!(v.composer.feedback.is_some());
            assert!(v.composer.select_goal_after_exit.is_none());
        }
    });
    assert!(h.requests.lock().unwrap().is_empty());
}

#[::core::prelude::v1::test]
fn a01_stale_readback_updates_facts_without_advancing_exit() {
    use matou_native_runtime::protocol::{ComposerUpdate, GoalPhase, OperationOutcome};
    let mut h = Harness::new("pause this project");
    h.update(|v, _, cx| {
        v.receive_composer(goal_menu(2, true, GoalPhase::None), cx);
        v.select_goal_draft(cx);
        assert!(matches!(v.composer.mode_pill(), Some(ModePill::ExitingPlanForGoal)));
        assert!(!v.composer_can_send());
        assert_eq!(v.input.draft.read(cx).text, "pause this project");
    });
    let Some(ComposerRequest::Submit(exit)) = h.requests.lock().unwrap().pop() else { panic!("missing exit") };
    assert_eq!(exit.binding.key.version, "plan-off");
    h.update(|v, _, cx| {
        let receipt = exit.receipt(v.composer.card.as_deref().unwrap_or_default());
        v.composer_bound(exit.op_id, true, cx);
        let mut stale = receipt.clone();
        stale.revision += 1;
        v.receive_composer(ComposerUpdate::Result { receipt: stale.clone(), op_id: exit.op_id, outcome: OperationOutcome::Applied }, cx);
        let mut snapshot = goal_menu(3, false, GoalPhase::None);
        if let ComposerUpdate::Catalog { readback, .. } = &mut snapshot { *readback = Some(stale); }
        v.receive_composer(snapshot, cx);
        assert!(!v.composer.facts.plan.active());
        assert_eq!(v.composer.catalog.as_ref().unwrap().revision, 3);
        assert!(matches!(v.composer.transition, ModeTransition::Applying(_)));
        assert!(!v.composer_can_send());
    });
}

#[::core::prelude::v1::test]
fn a01_goal_selection_waits_for_matching_plan_exit_readback() {
    use matou_native_runtime::protocol::{ComposerUpdate, GoalPhase, OperationOutcome};
    let mut h = Harness::new("pause this project");
    h.update(|v, _, cx| {
        v.receive_composer(goal_menu(2, true, GoalPhase::None), cx);
        v.select_goal_draft(cx);
        assert!(matches!(v.composer.mode_pill(), Some(ModePill::ExitingPlanForGoal)));
        assert!(!v.composer_can_send());
        assert_eq!(v.input.draft.read(cx).text, "pause this project");
    });
    let Some(ComposerRequest::Submit(exit)) = h.requests.lock().unwrap().pop() else { panic!("missing exit") };
    assert_eq!(exit.binding.key.version, "plan-off");
    h.update(|v, _, cx| {
        let receipt = exit.receipt(v.composer.card.as_deref().unwrap_or_default());
        v.composer_bound(exit.op_id, true, cx);
        for revision in 3..=4 {
            let mut snapshot = goal_menu(revision, false, GoalPhase::None);
            if let ComposerUpdate::Catalog { readback, .. } = &mut snapshot { *readback = Some(receipt.clone()); }
            v.receive_composer(snapshot, cx);
            assert_eq!(v.composer.catalog.as_ref().unwrap().revision, revision);
            assert!(matches!(v.composer.transition, ModeTransition::AwaitingReadback(_)));
        }
        assert!(!v.composer_can_send());
        v.receive_composer(ComposerUpdate::Result { receipt, op_id:exit.op_id, outcome: OperationOutcome::Applied }, cx);
        assert!(matches!(v.composer.draft_intent(), DraftIntent::GoalDraft));
        assert_eq!(v.input.draft.read(cx).text, "pause this project");
    });
    assert!(h.requests.lock().unwrap().is_empty());
}

#[::core::prelude::v1::test]
fn a02_pause_readback_precedes_plan_and_failed_entry_never_resumes() {
    use matou_native_runtime::protocol::{ApprovalPolicy, ComposerUpdate, GoalPhase, GoalUsage,
        GoalView, OperationOutcome, PermissionFact, Reviewer, SandboxScope};
    let mut h = Harness::new("preserve my task");
    let menu = |revision, phase| {
        let mut update = codex_menu(revision, false, "a", "low");
        let ComposerUpdate::Catalog { permission, codex_plan_change, codex_approval_change, codex_goal, .. }
            = &mut update else { unreachable!() };
        *permission = Some(PermissionFact::Codex { plan: false, sandbox: SandboxScope::ReadOnly,
            approval: ApprovalPolicy::OnRequest, reviewer: Reviewer::User });
        *codex_plan_change = true;
        *codex_approval_change = true;
        *codex_goal = Some(GoalView { ticket: format!("goal-{revision}"), phase,
            objective: "existing goal".into(), usage: GoalUsage::Tokens { used: 10, budget: Some(8000) } });
        update
    };
    h.update(|v, _, cx| {
        v.receive_composer(menu(2, GoalPhase::Active), cx);
        let index = v.composer.catalog.as_ref().unwrap().entries.iter()
            .position(|entry| entry.id == "session-plan").unwrap();
        let op=v.setting_op(v.composer.key(index)).unwrap();
        v.choose_plan_or_policy(op,cx);
        assert!(matches!(v.composer.menu,Some(Menu::Confirm(_))));
    });
    assert!(h.requests.lock().unwrap().is_empty());
    h.visual.simulate_keystrokes("down enter");
    let Some(ComposerRequest::Submit(pause)) = h.requests.lock().unwrap().pop() else { panic!("missing pause") };
    assert!(pause.pauses_goal());
    h.update(|v, _, cx| {
        v.composer_bound(pause.op_id, true, cx);
        let receipt = pause.receipt(v.composer.card.as_deref().unwrap_or_default());
        let mut paused = menu(3, GoalPhase::Paused);
        if let ComposerUpdate::Catalog { readback, .. } = &mut paused { *readback = Some(receipt.clone()); }
        v.receive_composer(paused, cx);
        assert!(v.composer.pending.is_none());
        v.receive_composer(ComposerUpdate::Result { receipt, op_id: pause.op_id, outcome: OperationOutcome::Applied }, cx);
    });
    let Some(ComposerRequest::Submit(enter)) = h.requests.lock().unwrap().pop() else { panic!("missing plan") };
    assert_eq!(enter.binding.key.version, "plan-on");
    h.update(|v, _, cx| {
        v.composer_bound(enter.op_id, true, cx);
        let receipt = enter.receipt(v.composer.card.as_deref().unwrap_or_default());
        v.receive_composer(ComposerUpdate::Result { receipt, op_id:enter.op_id, outcome: OperationOutcome::Rejected }, cx);
        assert!(!v.composer.facts.plan.active());
        assert_eq!(v.composer.facts.goal.as_ref().unwrap().phase, GoalPhase::Paused);
        assert_eq!(v.input.draft.read(cx).text, "preserve my task");
        assert_eq!(v.composer.transition, ModeTransition::Idle);
    });
    assert!(h.requests.lock().unwrap().is_empty());
    assert_eq!(h.actions.lock().unwrap().len(), 2);
}

#[::core::prelude::v1::test]
fn a07_extend_applies_once_and_rejected_resume_never_retries() {
    use matou_native_runtime::protocol::{ApprovalPolicy, ComposerUpdate, GoalPhase, GoalUsage, GoalDecision,
        GoalChoice, GoalView, OperationOutcome, PermissionFact, Reviewer, SandboxScope};
    let mut h = Harness::new("keep my draft");
    let menu = |revision, ticket: &str, budget| {
        let mut update = codex_menu(revision, false, "a", "low");
        let ComposerUpdate::Catalog { permission, codex_approval_change, codex_goal, .. }
            = &mut update else { unreachable!() };
        *permission = Some(PermissionFact::Codex { plan: false, sandbox: SandboxScope::ReadOnly,
            approval: ApprovalPolicy::OnRequest, reviewer: Reviewer::User });
        *codex_approval_change = true;
        *codex_goal = Some(GoalView { ticket: ticket.into(), phase: GoalPhase::BudgetLimited,
            objective: "existing goal".into(), usage: GoalUsage::Tokens { used: 8000, budget: Some(budget) } });
        update
    };
    h.update(|v, _, cx| {
        v.receive_composer(menu(2, "before", 8000), cx);
    });
    h.click("goal-extend");
    let Some(ComposerRequest::Submit(extend)) = h.requests.lock().unwrap().pop() else { panic!("missing extend") };
    assert_eq!(extend.goal, Some(GoalDecision::ExtendAndResume(GoalChoice::ExtendTokens)));
    h.update(|v, _, cx| {
        v.composer_bound(extend.op_id, true, cx);
        let receipt = extend.receipt(v.composer.card.as_deref().unwrap_or_default());
        let mut unchanged = menu(3, "before", 8000);
        if let ComposerUpdate::Catalog { readback, .. } = &mut unchanged { *readback = Some(receipt.clone()); }
        v.receive_composer(unchanged, cx);
        v.receive_composer(ComposerUpdate::Result { receipt, op_id: extend.op_id, outcome: OperationOutcome::Applied }, cx);
        assert!(v.composer.pending.is_none(), "old ticket cannot resume");
        v.receive_composer(menu(4, "after", 16000), cx);
    });
    let Some(ComposerRequest::Submit(resume)) = h.requests.lock().unwrap().pop() else { panic!("missing resume") };
    assert_eq!(resume.goal, Some(GoalDecision::Confirm(GoalChoice::Resume)));
    assert_eq!(resume.binding.key.version, "after");
    h.update(|v, _, cx| {
        v.composer_bound(resume.op_id, true, cx);
        let receipt = resume.receipt(v.composer.card.as_deref().unwrap_or_default());
        v.receive_composer(ComposerUpdate::Result { receipt, op_id: resume.op_id, outcome: OperationOutcome::Rejected }, cx);
        assert!(v.composer.feedback.as_deref().is_some_and(|text| text.contains("尚未恢复") || text.contains("not resumed")));
        assert!(v.composer.pending_goal_restart.is_none());
        v.receive_composer(menu(5, "repaint", 16000), cx);
        assert_eq!(v.input.draft.read(cx).text, "keep my draft");
    });
    assert!(h.requests.lock().unwrap().is_empty());
    assert_eq!(h.actions.lock().unwrap().len(), 2);
}

#[::core::prelude::v1::test]
fn phase2_plus_goal_inline_cost_and_single_pill() {
    use matou_native_runtime::protocol::GoalPhase;
    let mut h = Harness::new("clear my workspace");
    h.update(|v, w, cx| {
        v.receive_composer(goal_menu(2, false, GoalPhase::None), cx);
        v.browse(w, cx);
        let rows = v.composer.rows("clear my workspace", cx);
        assert!(!rows.iter().any(|&i| matches!(
            v.composer.entry(i).kind,
            Kind::Model | Kind::Permission | Kind::CopyReply
        )));
        let goal = rows
            .into_iter()
            .find(|&i| v.composer.entry(i).id == "codex-goal")
            .unwrap();
        v.choose(v.composer.row_key(goal), false, w, cx);
        assert!(v.composer.menu.is_none());
        assert!(matches!(
            v.composer.mode_pill(),
            Some(ModePill::Intent(DraftIntent::GoalDraft))
        ));
    });
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(h.visual.debug_bounds("composer-cost").is_some());
    h.click("composer-remove");
    h.update(|v, _, cx| {
        assert!(v.composer.mode_pill().is_none());
        assert_eq!(v.input.draft.read(cx).text, "clear my workspace");
    });
}

#[::core::prelude::v1::test]
fn phase2_queue_bar_locks_sending_and_steers_only_queued() {
    use matou_native_runtime::protocol::{DraftAction, DraftSlot, DraftStatus::*};
    let mut h = Harness::new("");
    for status in [Sending, Unconfirmed, Saved, Queued] {
        h.update(|v, _, cx| {
            v.set_engine(
                EngineState::Ready {
                    idle: false,
                    waiting: false,
                    root_running: true,
                    background_tasks: 0,
                },
                cx,
            );
            v.composer.catalog.as_mut().unwrap().control.expected_turn = Some("turn".into());
            v.receive_drafts(
                vec![DraftSlot {
                    id: "q".into(),
                    text: "hello".into(),
                    reattach: status == Saved,
                    status,
                }],
                None,
                false,
                cx,
            );
        });
        h.visual.update(|w, cx| w.draw(cx).clear());
        assert!(h.visual.debug_bounds("queue-bar").is_some());
        assert_eq!(h.visual.debug_bounds("draft-steer-0").is_some(), status == Queued);
        assert_eq!(
            h.visual.debug_bounds("draft-take-0").is_some(),
            matches!(status, Queued | Saved)
        );
        if status == Unconfirmed {
            h.click("draft-toggle-0");
            h.visual.update(|w, cx| w.draw(cx).clear());
            assert!(h.visual.debug_bounds("draft-check-0").is_some());
            h.click("draft-toggle-0");
        }
        assert!(h.requests.lock().unwrap().is_empty());
    }
    h.click("draft-steer-0");
    assert!(
        matches!(h.requests.lock().unwrap().as_slice(),[ComposerRequest::Drafts{action:DraftAction::SteerQueued{id,expected_turn},..}] if id=="q" && expected_turn=="turn")
    );
}

#[cfg(target_os = "macos")]
#[::core::prelude::v1::test]
fn a08_dictation_rebases_prefix_and_hands_off_edited_preview() {
    for takeover in [false, true] {
        let mut h = Harness::new("前后");
        h.update(|v, w, cx| {
            v.input.draft.update(cx, |e, _| e.restore_composer_caret(3));
            v.composer.card = Some("voice-card".into());
            v.open_card_action("dictate", w, cx);
            v.test_dictation(1, "你好", w, cx);
            v.test_dictation(1, "你好呀", w, cx);
        });
        assert!(h.actions.lock().unwrap().is_empty());
        h.visual.update(|w, cx| w.draw(cx).clear());
        h.update(|v, w, cx| {
            v.input.draft.update(cx, |e, cx| {
                if takeover {
                    e.place_voice_caret(6);
                } else {
                    e.restore_composer_caret(0);
                }
                e.replace_text_in_range(None, "改", w, cx);
            });
        });
        h.ack();
        h.update(|v, w, cx| {
            v.test_dictation(3, "你好呀！", w, cx);
            assert_eq!(
                v.input.draft.read(cx).text,
                if takeover {
                    "前你改好呀后"
                } else {
                    "改前你好呀！后"
                }
            );
            assert!(!v.voice_active());
        });
        h.visual.update(|w, cx| w.draw(cx).clear());
        assert_eq!(h.visual.debug_bounds("voice-copy").is_some(), takeover);
        assert_eq!(h.actions.lock().unwrap().len(), usize::from(!takeover));
        if takeover {
            h.click("voice-ignore");
        }
    }
}

#[cfg(target_os = "macos")]
#[::core::prelude::v1::test]
fn a08_final_waits_for_ime_then_rechecks_identity() {
    for stale in [false, true] {
        let mut h = Harness::new("原");
        h.update(|v, w, cx| {
            v.composer.card = Some("voice-card".into());
            v.open_card_action("dictate", w, cx);
            v.test_dictation(1, "词", w, cx);
            v.input.draft.update(cx, |e, cx| {
                e.replace_and_mark_text_in_range(None, "pin", None, w, cx)
            });
            v.test_dictation(3, "词语", w, cx);
            assert!(v.voice_active() && !v.composer_can_send());
            assert_eq!(v.input.draft.read(cx).text, "原pin");
            if stale {
                v.composer.connection += 1;
            }
            v.input
                .draft
                .update(cx, |e, cx| e.replace_text_in_range(None, "拼", w, cx));
        });
        h.ack();
        h.update(|v, _, cx| {
            assert_eq!(
                v.input.draft.read(cx).text,
                if stale { "原拼" } else { "原拼词语" }
            );
            assert!(!v.voice_active());
        });
    }
}

#[cfg(target_os = "macos")]
#[::core::prelude::v1::test]
fn a09_finishing_drops_retired_callbacks() {
    for case in 0..6 {
        let mut h = Harness::new("keep");
        h.update(|v, w, cx| {
            v.composer.card = Some("voice-card".into());
            v.open_card_action("dictate", w, cx);
            v.test_dictation(1, "late", w, cx);
            let id = v.voice_id().unwrap();
            v.stop_voice(cx);
            assert!(!v.composer_can_send());
            match case {
                0 => v.composer.card = Some("another".into()),
                1 => v.composer.disconnect(),
                2 => v.switch_voice(w, cx),
                3 => v.input.authority.as_mut().unwrap().generation = "new".into(),
                4 => v.composer.catalog.as_mut().unwrap().scope += 1,
                _ => {
                    v.switch_voice(w, cx);
                    v.switch_voice(w, cx);
                }
            }
            v.voice_snapshot(id, 3, "late".into(), cx);
            assert_eq!(v.input.draft.read(cx).text, "keep");
            assert_ne!(v.voice_id(), Some(id));
            assert_eq!(v.voice_active(), matches!(case, 2 | 5));
        });
        assert!(h.actions.lock().unwrap().is_empty());
    }
}

#[::core::prelude::v1::test]
fn phase2_goal_pause_click_while_composing_with_attachments() {
    use matou_native_runtime::protocol::{ComposerUpdate, GoalPhase};
    let mut h = Harness::new("keep");
    h.update(|v, w, cx| {
        let mut menu = goal_menu(2, false, GoalPhase::Active);
        if let ComposerUpdate::Catalog {
            codex_goal: Some(goal),
            ..
        } = &mut menu
        {
            goal.objective = "objective".into();
        }
        v.receive_composer(menu, cx);
        v.composer.rich = true;
        v.composer.material_wait = true;
        v.input.draft.update(cx, |e, cx| {
            e.replace_and_mark_text_in_range(None, "pin", None, w, cx)
        });
    });
    h.click("goal-pause");
    let Some(ComposerRequest::Submit(op)) = h.requests.lock().unwrap().pop() else {
        panic!("missing brake")
    };
    assert!(op.pauses_goal() && !op.consumes_draft());
    h.update(|v, _, cx| {
        assert!(v.composer.menu.is_none());
        v.composer_bound(op.op_id, true, cx);
        assert!(v.input.composing(cx));
        assert_eq!(v.input.draft.read(cx).text, "keeppin");
    });
    assert!(
        matches!(h.actions.lock().unwrap().last(),Some(ConversationAction::SubmitDraft{operation:Some(bound),..}) if bound==&op)
    );
}

#[::core::prelude::v1::test]
fn phase2_zip_click_opens_picker_cancel_never_stages_archive() {
    let mut h = Harness::for_provider("keep", ProviderId::Dsh);
    h.update(|v, w, cx| {
        let mut s = snapshot(ProviderId::Dsh, 2);
        s.entries = vec![entry("dsh-archive", "dsh-archive:1", Kind::Archive)];
        v.install_composer(s, cx);
        v.browse(w, cx);
    });
    h.click("composer-row-0");
    assert!(h.cx.did_prompt_for_new_path());
    h.cx.simulate_new_path_selection(|_| None);
    h.cx.run_until_parked();
    h.update(|v, _, cx| {
        assert!(v.composer.menu.is_none() && v.composer.archive.is_none());
        assert_eq!(v.input.draft.read(cx).text, "keep");
    });
    assert!(h.requests.lock().unwrap().is_empty());
}

#[cfg(target_os = "macos")]
#[::core::prelude::v1::test]
fn a08_preview_keyboard_selection_owns_the_correct_range() {
    for (keys, expected) in [
        ("secondary-a x", "x"),
        ("right x", "前你好x后"),
        ("shift-right x", "前你x后"),
        ("backspace", "前好后"),
    ] {
        let mut h = Harness::new("前后");
        h.update(|v, w, cx| {
            v.input.draft.update(cx, |e, _| e.restore_composer_caret(3));
            v.composer.card = Some("voice-card".into());
            v.open_card_action("dictate", w, cx);
            v.test_dictation(1, "你好", w, cx);
            v.input.draft.update(cx, |e, _| e.place_voice_caret(6));
        });
        h.visual.simulate_keystrokes(keys);
        h.ack();
        h.update(|v, w, cx| {
            v.test_dictation(3, "你好！", w, cx);
            assert_eq!(v.input.draft.read(cx).text, expected, "{keys}");
        });
    }
}

#[::core::prelude::v1::test]
fn phase2_narrow_resume_discloses_usage_before_click() {
    let mut h = Harness::new("keep");
    h.visual.simulate_resize(size(px(300.), px(500.)));
    h.update(|v, _, cx| {
        v.receive_composer(
            goal_menu(2, false, matou_native_runtime::protocol::GoalPhase::Paused),
            cx,
        )
    });
    h.visual.update(|w, cx| w.draw(cx).clear());
    let usage = h.visual.debug_bounds("goal-usage").unwrap();
    let button = h.visual.debug_bounds("goal-resume").unwrap();
    assert!(
        usage.left() >= px(0.) && usage.right() <= button.left() && button.right() <= px(300.),
        "usage={usage:?} button={button:?}"
    );
}

#[::core::prelude::v1::test]
fn phase2_queue_saved_requires_second_click_and_empty_has_no_height() {
    use matou_native_runtime::protocol::{DraftAction, DraftSlot, DraftStatus};
    let mut h = Harness::new("");
    assert!(h.visual.debug_bounds("queue-bar").is_none());
    let empty = h.visual.debug_bounds("conversation-input").unwrap();
    h.update(|v, _, cx| {
        v.receive_drafts(
            vec![DraftSlot {
                id: "saved".into(),
                text: "retained".into(),
                reattach: true,
                status: DraftStatus::Saved,
            }],
            None,
            false,
            cx,
        )
    });
    h.click("draft-remove-0");
    assert!(h.visual.debug_bounds("conversation-input").unwrap().size.height > empty.size.height);
    assert!(h.requests.lock().unwrap().is_empty());
    h.click("draft-remove-0");
    assert!(
        matches!(h.requests.lock().unwrap().as_slice(),[ComposerRequest::Drafts{action:DraftAction::Remove(id),..}] if id=="saved")
    );
    h.update(|v, _, cx| {
        v.receive_drafts(Vec::new(), None, false, cx);
        assert!(v.queue_bar(cx).is_none());
    });
    h.visual.update(|w, cx| w.draw(cx).clear());
    // GPUI retains removed selectors. Measure the still-mounted parent.
    assert_eq!(h.visual.debug_bounds("conversation-input").unwrap(), empty);
}

#[::core::prelude::v1::test]
fn phase2_save_entry_needs_content_and_an_authorized_card() {
    use matou_native_runtime::protocol::DraftAction;
    for (enabled, text) in [(false, "draft"), (true, "  "), (true, "draft")] {
        let mut h = Harness::new(text);
        h.update(|v, w, cx| {
            if enabled {
                continuation::add_card_actions(
                    &mut v.composer.catalog.as_mut().unwrap().entries,
                    v.strip_locale,
                );
            }
            v.browse(w, cx);
            let row = v
                .composer
                .rows(text, cx)
                .into_iter()
                .find(|&i| v.composer.entry(i).native == "save-draft");
            assert_eq!(row.is_some(), enabled && !text.trim().is_empty());
            if let Some(i) = row {
                v.choose(v.composer.row_key(i), false, w, cx);
            }
        });
        assert_eq!(
            matches!(
                h.requests.lock().unwrap().as_slice(),
                [ComposerRequest::Drafts {
                    action: DraftAction::Save,
                    ..
                }]
            ),
            enabled && !text.trim().is_empty()
        );
    }
}

#[cfg(target_os = "macos")]
#[::core::prelude::v1::test]
fn a08_overflow_and_external_overwrite_disable_auto_commit() {
    for overflow in [true, false] {
        let mut h = Harness::new("original");
        h.update(|v, w, cx| {
            v.composer.card = Some("voice-card".into());
            v.open_card_action("dictate", w, cx);
            v.test_dictation(1, "preview", w, cx);
            if overflow {
                v.input
                    .draft
                    .update(cx, |e, _| e.journal.as_mut().unwrap().overflow = true);
            } else {
                v.handle_runtime_update(
                    ConversationUpdate::Draft(ConversationDraft {
                        generation: "g".into(),
                        version: 2,
                        text: "external".into(),
                        view: Default::default(),
                    }),
                    cx,
                );
            }
            let id = v.voice_id().unwrap();
            v.voice_snapshot(id, 3, "late".into(), cx);
            v.voice_snapshot(id, 3, "duplicate".into(), cx);
            assert_eq!(
                v.input.draft.read(cx).text,
                if overflow { "original" } else { "external" }
            );
            assert!(!v.voice_active());
        });
        assert!(h.actions.lock().unwrap().is_empty());
    }
}

#[::core::prelude::v1::test]
fn phase2_goal_draft_submit_uses_default_budget_without_parsing_control_words() {
    use matou_native_runtime::protocol::{GoalPhase, GoalDecision, GoalChoice};
    let mut h = Harness::new("clear");
    h.update(|v, _, cx| {
        v.receive_composer(goal_menu(2, false, GoalPhase::None), cx);
        v.select_goal_draft(cx);
    });
    h.visual.simulate_keystrokes("enter");
    let Some(ComposerRequest::Submit(op)) = h.requests.lock().unwrap().pop() else {
        panic!("goal did not bind");
    };
    assert_eq!(op.goal, Some(GoalDecision::NewObjective(GoalChoice::StartTokens(8_000))));
    assert_eq!(op.binding.args, 0..5);
    assert!(op.binding.token.is_none());
    h.update(|v, _, cx| {
        assert!(v.composer.menu.is_none());
        assert_eq!(v.input.draft.read(cx).text, "clear");
    });
}

#[::core::prelude::v1::test]
fn phase2_attachment_stays_left_with_or_without_goal() {
    use matou_native_runtime::protocol::GoalPhase;
    let mut harness = Harness::new("draft");
    harness.update(|view, _, cx| {
        view.receive_composer(goal_menu(2, false, GoalPhase::None), cx);
        view.set_material_tray(|_| div().debug_selector(|| "test-attachment".into())
            .size(px(32.)).into_any_element(), cx);
    });
    harness.visual.update(|window, cx| window.draw(cx).clear());
    let card = harness.visual.debug_bounds("conversation-input-card").unwrap();
    let attachment = harness.visual.debug_bounds("test-attachment").unwrap();
    assert!(attachment.left() - card.left() <= px(14.));
    harness.update(|view, _, cx| view.select_goal_draft(cx));
    harness.visual.update(|window, cx| window.draw(cx).clear());
    let mode = harness.visual.debug_bounds("composer-mode").unwrap();
    let close = harness.visual.debug_bounds("composer-remove").unwrap();
    let attachment = harness.visual.debug_bounds("test-attachment").unwrap();
    assert_eq!(mode.size.height, px(26.));
    assert_eq!(close.size, size(px(16.), px(16.)));
    assert_eq!(attachment.left() - mode.right(), px(6.));
    assert_eq!(attachment.center().y, mode.center().y);
}

#[cfg(target_os="macos")]
#[::core::prelude::v1::test]
fn phase2_dictation_blur_cancels_only_recording() {
    for state in [0, 1, 2] {
        let mut harness = Harness::new("draft");
        harness.visual.update(|window, _| window.activate_window());
        harness.cx.run_until_parked();
        harness.update(|view, window, cx| {
            view.composer.card = Some("voice-card".into());
            view.open_card_action("dictate", window, cx);
            if state != 0 {
                view.test_dictation(1, "partial", window, cx);
            }
            if state == 2 {
                view.stop_voice(cx);
            }
        });
        harness.visual.update(|window, cx| window.draw(cx).clear());
        let bar = harness.visual.debug_bounds("voice-bar").unwrap();
        let card = harness.visual.debug_bounds("conversation-input-card").unwrap();
        assert_eq!(bar.size.height, px(28.));
        assert!(bar.right() < card.right() - px(20.));
        harness.update(|_, window, _| window.blur());
        harness.visual.update(|window, cx| window.draw(cx).clear());
        harness.update(|view, window, cx| {
            assert!(!view.input.focus.is_focused(window));
            assert_eq!(view.voice_active(), state != 1, "state {state}");
            if state == 2 {
                view.test_dictation(3, "final", window, cx);
                assert_eq!(view.input.draft.read(cx).text, "draftfinal");
            }
        });
    }
}

#[cfg(target_os="macos")]
#[::core::prelude::v1::test]
fn a09_voice_controls_keep_focus_and_discard_duplicate_final() {
    let mut h=Harness::new("draft");
    h.update(|v,w,cx| {
        v.composer.card=Some("voice-card".into());
        v.open_card_action("dictate",w,cx);
        v.test_dictation(1,"partial",w,cx);
    });
    h.click("voice-switch");
    h.update(|v,w,cx| {
        assert!(v.input.focus.is_focused(w));
        v.test_dictation(1,"new",w,cx);
    });
    h.click("voice-stop");
    h.update(|v,w,cx| {
        assert!(v.input.focus.is_focused(w));
        assert!(!v.composer_can_send());
        let id=v.voice_id().unwrap();
        v.voice_snapshot(id,3,"final".into(),cx);
        v.voice_snapshot(id,3,"late".into(),cx);
        assert_eq!(v.input.draft.read(cx).text,"draftfinal");
    });
    assert_eq!(h.actions.lock().unwrap().len(),1);
}

#[::core::prelude::v1::test]
fn right_drawer_switch_invalidates_old_requests_without_touching_draft() {
    let mut h = Harness::new("keep this draft");
    h.update(|v, _, cx| {
        v.open_project_browser(cx);
        let files = v.drawer_token().unwrap();
        assert_eq!(files.kind, DrawerKind::Files);
        v.session_details("session".into(), None, vec![], false, vec![], cx);
        assert!(!v.drawer_accepts(&files));
        assert_eq!(v.drawer_token().unwrap().kind, DrawerKind::Details);
        assert_eq!(v.input.draft.read(cx).text, "keep this draft");
    });
    h.visual.simulate_keystrokes("escape");
    h.update(|v, w, _| {
        assert!(v.drawer_token().is_none());
        assert!(v.input.focus.is_focused(w));
    });
}

#[::core::prelude::v1::test]
fn right_drawer_a16_escape_cancels_only_focused_preedit() {
    let mut h = Harness::new("留下");
    h.update(|v, _, cx| v.session_details("test".into(), None, vec![], false, vec![], cx));
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.update(|v, w, cx| {
        w.focus(v.focus());
        v.input.draft.update(cx, |e, cx| {
            e.replace_and_mark_text_in_range(None, "zhong", None, w, cx)
        });
    });
    h.visual.simulate_keystrokes("escape");
    h.update(|v, _, cx| {
        assert!(!v.input.composing(cx));
        assert_eq!(v.input.draft.read(cx).text, "留下");
        assert!(v.drawer_token().is_some());
        v.dismiss_drawer(cx);
        v.open_asides(cx);
    });
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.update(|v, w, cx| {
        w.focus(&v.aside_editor_for_test().read(cx).focus);
        v.aside_editor_for_test().update(cx, |e, cx| {
            e.replace_and_mark_text_in_range(None, "pin", None, w, cx)
        });
    });
    h.visual.simulate_keystrokes("escape");
    h.update(|v, w, cx| {
        let editor = v.aside_editor_for_test().read(cx);
        assert!(editor.focus.is_focused(w));
        assert!(!editor.composing());
        assert!(editor.text.is_empty());
        assert_eq!(v.input.draft.read(cx).text, "留下");
    });
}

#[::core::prelude::v1::test]
fn right_drawer_skill_cross_card_late_receipt_and_archive_back() {
    use matou_native_runtime::conversation::continuation::{Archive, Update};
    let mut h = Harness::new("original");
    let host = DrawerHost::default();
    h.update(|v, _, cx| {
        v.bind_drawer(host.clone(), "first");
        let key = v.composer.key(3);
        v.request_skill_text(Some(key.clone()), false, cx);
        let request = v.drawer_token().unwrap();
        v.skill_read(7, request.request_id, Some("verified".into()), cx);
        assert!(matches!(&host.0.borrow().panel,RightDrawer::SkillPreview{body,..} if body=="verified"));
        v.request_skill_text(Some(key), true, cx);
        let late = v.drawer_token().unwrap();
        let other = cx.new(|cx| ConversationView::new(v.skin.clone(), cx));
        other.update(cx, |b, cx| {
            b.bind_drawer(host.clone(), "second");
            b.session_details("second".into(), None, vec![], false, vec![], cx);
        });
        v.skill_read(7, late.request_id, Some("verified".into()), cx);
        assert_eq!(v.input.draft.read(cx).text, "original");
        assert_eq!(host.card().as_deref(), Some("second"));
        assert!(!v.drawer_accepts(&late));
        v.receive_continuation(
            Update::Archives(vec![Archive {
                id: "old".into(),
                title: "Previous".into(),
                count: 1,
            }]),
            cx,
        );
    });
    h.click("previous-context");
    h.click("segment-entry");
    h.update(|v, _, cx| v.receive_continuation(Update::Error("read failed".into()), cx));
    h.click("segment-entry");
    h.update(|v, _, cx| {
        v.receive_continuation(
            Update::Read {
                title: "Previous".into(),
                rows: vec![],
                partial: true,
            },
            cx,
        );
        assert!(matches!(
            &host.0.borrow().panel,
            RightDrawer::PreviousSegments { reading: Some(_), .. }
        ));
    });
    h.click("segment-back");
    assert!(matches!(
        &host.0.borrow().panel,
        RightDrawer::PreviousSegments { reading: None, .. }
    ));
}

#[::core::prelude::v1::test]
fn right_drawer_rewind_reveals_message_then_requests_preview() {
    use matou_native_runtime::conversation::{
        ConversationEvent, EventEnvelope, EventMeta, MessageRole,
        continuation::{Action, Purpose},
    };
    let mut h = Harness::new("untouched");
    h.update(|v, _, cx| {
        v.enable_branch_actions_for_test(ProviderId::Codex);
        v.apply(
            EventEnvelope {
                meta: EventMeta {
                    card_id: "card".into(),
                    session_id: "session".into(),
                    generation: 1,
                    sequence: 1,
                    provider: ProviderId::Codex,
                },
                event: ConversationEvent::MessageDone {
                    turn_id: "turn".into(),
                    item_id: "prompt".into(),
                    role: MessageRole::User,
                    text: "Edit me".into(),
                },
            },
            cx,
        );
        assert!(v.direct_history_command("rewind", cx));
        assert_eq!(v.composer.continuation.rewind.as_deref(), Some("live:1:1"));
        assert_eq!(v.input.draft.read(cx).text, "untouched");
    });
    h.click("message-edit");
    assert!(
        matches!(h.requests.lock().unwrap().last(),Some(ComposerRequest::Continuation{action:Action::Preview{purpose:Purpose::Edit,row:Some(id)},..}) if id=="live:1:1")
    );
}

#[cfg(target_os = "macos")]
#[::core::prelude::v1::test]
fn right_drawer_a16_escape_preserves_main_recording() {
    let mut h = Harness::new("draft");
    h.update(|v, w, cx| {
        v.composer.card = Some("voice".into());
        v.open_card_action("dictate", w, cx);
        v.test_dictation(1, "partial", w, cx);
        v.session_details("Details".into(), None, vec![], false, vec![], cx);
    });
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.visual.simulate_keystrokes("escape");
    h.update(|v, w, cx| {
        assert!(v.drawer_token().is_none());
        assert!(v.voice_active());
        assert!(v.input.focus.is_focused(w));
        v.test_dictation(1, "still recording", w, cx);
        assert!(v.voice_active());
    });
}

#[::core::prelude::v1::test]
fn right_drawer_git_quote_rechecks_patch_and_generation() {
    use matou_native_runtime::protocol::{ChangeRange, ChangeReport, ComposerUpdate, GitChanges, GitPatch};
    let mut h = Harness::new("before");
    let patch = GitPatch {
        text: "diff --git a/a b/a\n@@ -1 +1 @@\n-old\n+new\n".into(),
        partial: false,
    };
    h.update(|v, _, cx| live_wire(v, cx, 7, 2));
    for stale in [true, false] {
        h.update(|v, _, cx| {
            let Ok(Plan::Open(key)) = v.composer.plan(v.strip_locale, "/diff") else {
                panic!()
            };
            v.open_diff(key, cx);
            let request_id = v.drawer_token().unwrap().request_id;
            v.receive_composer(
                ComposerUpdate::Diff {
                    scope: 7,
                    request_id,
                    changes: GitChanges::Patch {
                        unstaged: patch.clone(),
                        staged: GitPatch {
                            text: String::new(),
                            partial: false,
                        },
                    },
                },
                cx,
            );
        });
        h.click("comment-line-3");
        h.update(|v, _, cx| {
            let token = v.drawer_token().unwrap();
            if stale {
                v.session_details("new".into(), None, vec![], false, vec![], cx);
            }
            v.receive_composer(
                ComposerUpdate::Change {
                    scope: 7,
                    request_id: token.request_id,
                    result: Some(ChangeReport {
                        range: ChangeRange::Unstaged,
                        patch: Some(patch.clone()),
                        version: "v1".into(),
                        base: None,
                        commits: vec![],
                        turns: vec![],
                        stale: false,
                    }),
                },
                cx,
            );
            let text = &v.input.draft.read(cx).text;
            if stale {
                assert_eq!(text, "before");
            } else {
                assert!(text.contains("> +new"), "{text}");
            }
        });
    }
}

#[::core::prelude::v1::test]
fn right_drawer_files_open_browse_and_reconnect() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("readme.txt"), "preview").unwrap();
    let mut h = Harness::new("preserve");
    h.update(|v, _, cx| {
        v.agent_directory = Some(root.path().to_string_lossy().into_owned());
        assert!(v.direct_history_command("open", cx));
    });
    h.cx.run_until_parked();
    h.click("project-file-0");
    h.cx.run_until_parked();
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(h.visual.debug_bounds("project-preview").is_some());
    h.update(|v, _, cx| {
        let token = v.drawer_token().unwrap();
        assert_eq!(token.source_version, "readme.txt");
        v.receive_continuation(
            matou_native_runtime::conversation::continuation::Update::Reconnected,
            cx,
        );
        assert!(!v.drawer_accepts(&token));
        assert_eq!(v.input.draft.read(cx).text, "preserve");
    });
}

fn aside_snapshot(
    identity: matou_native_runtime::conversation::continuation::AsideIdentity,
    send_request_id: Option<u64>,
    completed_replies: u64,
) -> matou_native_runtime::conversation::continuation::Update {
    use matou_native_runtime::conversation::continuation::{AsidePhase, Line, Update};
    Update::AsideSnapshot {
        identity,
        phase: AsidePhase::Idle,
        send_request_id,
        completed_replies,
        permission: "Permission unverified · approval required".into(),
        error: None,
        can_abandon_remote: false,
        rows: vec![Line {
            user: false,
            text: "reply".into(),
            time: None,
        }],
    }
}

#[::core::prelude::v1::test]
fn aside_lazy_tabs_cap_and_a12_stale_close_preserves_new_tab() {
    use matou_native_runtime::conversation::continuation::Update;
    let mut h = Harness::new("main draft");
    h.update(|v, _, cx| {
        v.composer.card = Some("card".into());
        v.open_asides(cx);
        let old = v.aside_test_ids()[0].clone();
        v.receive_continuation(
            Update::AsideClosed {
                identity: old.clone(),
            },
            cx,
        );
        v.open_asides(cx);
        let fresh = v.aside_test_ids()[0].clone();
        assert_ne!(old, fresh);
        let token = v.drawer_token().unwrap();
        v.receive_continuation(Update::AsideClosed { identity: old }, cx);
        assert_eq!(v.aside_test_ids(), vec![fresh]);
        assert_eq!(v.drawer_token().unwrap(), token);
        for _ in 0..8 {
            v.aside_test_add(cx);
        }
        assert_eq!(v.aside_test_ids().len(), 5);
        assert_eq!(v.input.draft.read(cx).text, "main draft");
    });
    assert!(
        h.requests.lock().unwrap().is_empty(),
        "DraftOnly must never launch a worker"
    );
}

#[::core::prelude::v1::test]
fn aside_send_receipt_clears_only_exact_request_and_unmodified_editor() {
    use matou_native_runtime::conversation::continuation::Action;
    let mut h = Harness::new("main");
    h.update(|v, _, cx| {
        v.open_asides(cx);
        v.aside_editor_for_test()
            .update(cx, |e, cx| e.set_model_text("first".into(), cx));
        v.aside_test_send(cx);
    });
    let (identity, send_id) = match h.requests.lock().unwrap().last().unwrap() {
        ComposerRequest::Continuation {
            action:
                Action::CreateAside {
                    identity,
                    send_request_id,
                    ..
                },
            ..
        } => (identity.clone(), *send_request_id),
        _ => panic!("first message must lazily create its worker"),
    };
    h.update(|v, _, cx| {
        v.receive_continuation(aside_snapshot(identity.clone(), Some(send_id + 100), 0), cx);
        assert_eq!(v.aside_editor_for_test().read(cx).text, "first");
        v.aside_editor_for_test()
            .update(cx, |e, cx| e.set_model_text("new typing".into(), cx));
        v.receive_continuation(aside_snapshot(identity.clone(), Some(send_id), 1), cx);
        assert_eq!(v.aside_editor_for_test().read(cx).text, "new typing");
        v.aside_test_send(cx);
    });
    let second = match h.requests.lock().unwrap().last().unwrap() {
        ComposerRequest::Continuation {
            action: Action::Ask {
                send_request_id, ..
            },
            ..
        } => *send_request_id,
        _ => panic!("later messages must reuse the thread"),
    };
    h.update(|v, _, cx| {
        v.receive_continuation(aside_snapshot(identity, Some(second), 2), cx);
        assert!(v.aside_editor_for_test().read(cx).text.is_empty());
        assert_eq!(v.input.draft.read(cx).text, "main");
    });
}

#[::core::prelude::v1::test]
fn aside_a11_request_identity_keeps_approval_entities_separate() {
    use matou_native_runtime::conversation::continuation::Update;
    use matou_native_runtime::conversation::{ConversationEvent, EventEnvelope, EventMeta};
    let mut h = Harness::new("main");
    h.update(|v, _, cx| {
        v.composer.card = Some("card".into());
        v.open_asides(cx);
        v.aside_test_add(cx);
        let ids = v.aside_test_ids();
        let views = v.aside_test_requests();
        assert_ne!(views[0], views[1]);
        for (n, identity) in ids.iter().enumerate() {
            v.receive_continuation(
                Update::AsideRequest {
                    identity: identity.clone(),
                    frame: EventEnvelope {
                        meta: EventMeta {
                            card_id: "card".into(),
                            session_id: format!("side-{n}"),
                            generation: 1,
                            sequence: 1,
                            provider: ProviderId::Codex,
                        },
                        event: ConversationEvent::ApprovalRequested {
                            request_id: format!("request-{n}"),
                            tool_id: None,
                            tool: "Write".into(),
                            input: serde_json::json!({"path":format!("file-{n}")}),
                            options: vec![],
                            supports_updated_input: false,
                        },
                    },
                },
                cx,
            );
        }
        assert!(
            views
                .iter()
                .all(|view| view.read(cx).pinned_request.is_some())
        );
        for (n, view) in views.iter().enumerate() {
            let sent = view.read(cx).send_command.as_ref().unwrap()(
                matou_native_runtime::conversation::WorkerCommand::AnswerApproval {
                    meta: EventMeta {
                        card_id: "card".into(),
                        session_id: format!("side-{n}"),
                        generation: 1,
                        sequence: 1,
                        provider: ProviderId::Codex,
                    },
                    request_id: format!("request-{n}"),
                    decision: matou_native_runtime::conversation::ApprovalDecision::Cancel,
                },
            );
            assert!(sent);
        }
        let first = views[0].read(cx).pinned_request.clone();
        let mut stale = ids[0].clone();
        stale.worker_generation += 1;
        v.receive_continuation(Update::AsideClosed { identity: stale }, cx);
        assert_eq!(v.aside_test_ids(), ids);
        assert!(first.is_some());
        assert_eq!(v.input.draft.read(cx).text, "main");
    });
    let requests = h.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for (n, request) in requests.iter().enumerate() {
        let ComposerRequest::Continuation {
            action:
                matou_native_runtime::conversation::continuation::Action::AsideApprove {
                    identity,
                    request_id,
                    ..
                },
            ..
        } = request
        else {
            panic!("expected isolated approval");
        };
        assert_eq!(request_id, &format!("request-{n}"));
        assert_eq!(identity.parent_card_id, "card");
        if n == 1 {
            let ComposerRequest::Continuation {
                action:
                    matou_native_runtime::conversation::continuation::Action::AsideApprove {
                        identity: first,
                        ..
                    },
                ..
            } = &requests[0]
            else {
                unreachable!()
            };
            assert_ne!(identity, first);
        }
    }
}

#[::core::prelude::v1::test]
fn aside_a14_background_reply_records_unread_without_reopening_other_workspace() {
    use crate::right_drawer::AsideStatus;
    let mut h = Harness::new("main");
    let host = DrawerHost::default();
    h.update(|v, _, cx| {
        v.workspace_id = Some("workspace-a".into());
        v.bind_drawer(host.clone(), "card-a");
        v.open_asides(cx);
        let identity = v.aside_test_ids()[0].clone();
        host.close();
        let other = cx.new(|cx| ConversationView::new(v.skin.clone(), cx));
        other.update(cx, |other, cx| {
            other.workspace_id = Some("workspace-b".into());
            other.bind_drawer(host.clone(), "card-b");
            other.session_details("Other workspace".into(), None, vec![], false, vec![], cx);
        });
        let foreground = host.0.borrow().token.clone();
        v.receive_continuation(aside_snapshot(identity, None, 1), cx);
        assert_eq!(v.aside_badge(cx), Some((1, AsideStatus::Unread)));
        assert_eq!(host.0.borrow().token, foreground);
        assert_eq!(host.card().as_deref(), Some("card-b"));
        assert_eq!(v.input.draft.read(cx).text, "main");
    });
}

#[::core::prelude::v1::test]
fn aside_a13_recovery_uses_force_channel_and_explicit_abandon_confirmation() {
    use matou_native_runtime::conversation::continuation::{Action, AsidePhase, Update};
    let mut h = Harness::new("main");
    let mut identity = None;
    h.update(|v, _, cx| {
        v.open_asides(cx);
        let id = v.aside_test_ids()[0].clone();
        identity = Some(id.clone());
        v.receive_continuation(
            Update::AsideSnapshot {
                identity: id,
                phase: AsidePhase::ShutdownUnconfirmed,
                rows: vec![],
                permission: "Remote state unconfirmed".into(),
                error: Some("stop_unconfirmed".into()),
                can_abandon_remote: true,
                send_request_id: None,
                completed_replies: 0,
            },
            cx,
        );
    });
    h.click("aside-reclaim");
    assert!(
        matches!(h.requests.lock().unwrap().last(), Some(ComposerRequest::Continuation {
        action: Action::ForceReclaim { identity: id }, .. }) if Some(id)==identity.as_ref())
    );
    let count = h.requests.lock().unwrap().len();
    h.click("aside-abandon");
    assert_eq!(
        h.requests.lock().unwrap().len(),
        count,
        "first click must only reveal confirmation"
    );
    h.click("aside-abandon");
    assert!(
        matches!(h.requests.lock().unwrap().last(), Some(ComposerRequest::Continuation {
        action: Action::AbandonRemote { identity: id }, .. }) if Some(id)==identity.as_ref())
    );
    h.update(|v, _, cx| assert_eq!(v.input.draft.read(cx).text, "main"));
}

#[::core::prelude::v1::test]
fn aside_bring_back_appends_visible_answer_without_sending() {
    let mut h = Harness::new("main");
    h.update(|v, _, cx| {
        v.open_asides(cx);
        v.receive_continuation(aside_snapshot(v.aside_test_ids()[0].clone(), None, 1), cx);
    });
    h.click("bring-back-0");
    h.update(|v, _, cx| {
        assert!(v.input.draft.read(cx).text.contains("reply"));
        assert!(v.input.draft.read(cx).text.starts_with("main"));
        assert!(v.drawer_token().is_none());
    });
    assert!(h.requests.lock().unwrap().is_empty());
    assert!(h.actions.lock().unwrap().iter().all(|a| !matches!(
        a,
        ConversationAction::Worker(matou_native_runtime::conversation::WorkerCommand::Send(_))
    )));
}

#[::core::prelude::v1::test]
fn aside_bring_back_stale_tab_and_closed_drawer_tokens_are_rejected() {
    let mut h = Harness::new("main");
    h.update(|v, _, cx| {
        v.open_asides(cx);
        let old = v.drawer_token().unwrap();
        v.aside_test_add(cx);
        assert!(!v.aside_bring_back(&old, "wrong tab", cx));
        let current = v.drawer_token().unwrap();
        v.dismiss_drawer(cx);
        assert!(!v.aside_bring_back(&current, "closed drawer", cx));
        assert_eq!(v.input.draft.read(cx).text, "main");
    });
}

#[::core::prelude::v1::test]
fn aside_cleanup_bypasses_parent_lock_catalog_and_failed_ipc_can_retry() {
    use matou_native_runtime::conversation::continuation::{Action, AsidePhase, Update};
    let mut h = Harness::new("main");
    h.update(|v, _, cx| {
        v.open_asides(cx);
        let identity = v.aside_test_ids()[0].clone();
        v.receive_continuation(
            Update::AsideSnapshot {
                identity: identity.clone(),
                phase: AsidePhase::ShutdownUnconfirmed,
                rows: vec![],
                permission: "unknown".into(),
                error: None,
                can_abandon_remote: false,
                send_request_id: None,
                completed_replies: 0,
            },
            cx,
        );
        v.composer.catalog = None;
        v.set_engine(EngineState::Recovering, cx);
        v.open_asides(cx);
    });
    h.click("aside-reclaim");
    assert!(matches!(
        h.requests.lock().unwrap().last(),
        Some(ComposerRequest::Continuation {
            scope: 0,
            action: Action::ForceReclaim { .. }
        })
    ));
    h.update(|v, _, cx| assert_eq!(v.input.draft.read(cx).text, "main"));
}

#[::core::prelude::v1::test]
fn aside_scope_refresh_retains_thread_and_updates_approval_dispatch_scope() {
    use matou_native_runtime::conversation::{ApprovalDecision, EventMeta, WorkerCommand};
    let mut h = Harness::new("main");
    h.update(|v, _, cx| {
        v.open_asides(cx);
        let ids = v.aside_test_ids();
        let mut next = snapshot(ProviderId::Codex, 2);
        next.scope = 99;
        v.install_composer(next, cx);
        assert_eq!(v.aside_test_ids(), ids);
        assert!(v.aside_test_requests()[0]
            .read(cx)
            .send_command
            .as_ref()
            .unwrap()(WorkerCommand::AnswerApproval {
            meta: EventMeta {
                card_id: "card".into(),
                session_id: "side".into(),
                generation: 1,
                sequence: 1,
                provider: ProviderId::Codex
            },
            request_id: "approval".into(),
            decision: ApprovalDecision::Cancel,
        }));
    });
    assert!(matches!(
        h.requests.lock().unwrap().last(),
        Some(ComposerRequest::Continuation { scope: 99, .. })
    ));
}

#[::core::prelude::v1::test]
fn aside_failed_close_ipc_preserves_retry_without_entering_closing() {
    use crate::right_drawer::AsideStatus;
    let mut h = Harness::new("main");
    h.update(|v, _, cx| {
        v.open_asides(cx);
        let identity = v.aside_test_ids()[0].clone();
        v.receive_continuation(aside_snapshot(identity.clone(), None, 0), cx);
        v.composer.request = Some(Arc::new(|_| false));
        v.aside_test_close(identity.clone(), cx);
        assert!(v.drawer_token().is_some());
        assert_eq!(v.aside_badge(cx), Some((1, AsideStatus::Selected)));
        v.composer.request = Some(Arc::new(|_| true));
        v.aside_test_close(identity.clone(), cx);
        // v2.3 keeps recovery reachable until the worker confirms shutdown.
        assert!(v.drawer_token().is_some());
        assert_eq!(v.aside_badge(cx), Some((1, AsideStatus::Running)));
        v.receive_continuation(matou_native_runtime::conversation::continuation::Update::AsideClosed { identity }, cx);
        assert!(v.drawer_token().is_none());
        assert_eq!(v.aside_badge(cx), None);
        assert_eq!(v.input.draft.read(cx).text, "main");
    });
}

#[::core::prelude::v1::test]
fn right_drawer_skill_changed_body_requires_another_explicit_check() {
    let mut h = Harness::new("draft");
    h.update(|v, _, cx| {
        let key = v.composer.key(3);
        for (expand, text) in [(false, "initial"), (true, "changed")] {
            v.request_skill_text(Some(key.clone()), expand, cx);
            v.skill_read(
                7,
                v.drawer_token().unwrap().request_id,
                Some(text.into()),
                cx,
            );
        }
        assert_eq!(v.input.draft.read(cx).text, "draft");
        assert!(matches!(&v.composer.drawer.0.borrow().panel,
            RightDrawer::SkillPreview { body, .. } if body == "changed"));
    });
}
#[::core::prelude::v1::test]
fn right_drawer_files_selector_back_revokes_picker_and_reloads_inflight_page() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("readme.txt"), "preview").unwrap();
    let mut h = Harness::new("preserve");
    h.update(|v, _, cx| {
        v.agent_directory = Some(root.path().to_string_lossy().into_owned());
        v.open_project_browser(cx);
        v.enter_files_directories(cx);
        let picker = v.drawer_token().unwrap();
        assert!(v.exit_files_directories(cx));
        assert!(!v.drawer_accepts(&picker));
        assert!(!v.exit_files_directories(cx));
    });
    h.cx.run_until_parked();
    h.click("project-file-0");
    h.cx.run_until_parked();
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(h.visual.debug_bounds("project-preview").is_some());
    h.update(|v, _, cx| assert_eq!(v.input.draft.read(cx).text, "preserve"));
}

#[::core::prelude::v1::test]
fn right_drawer_files_selector_preserves_preview_and_escape_returns_before_closing() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("readme.txt"), "preview").unwrap();
    let mut h = Harness::new("preserve");
    h.update(|v, _, cx| {
        v.agent_directory = Some(root.path().to_string_lossy().into_owned());
        v.open_project_browser(cx);
    });
    h.cx.run_until_parked();
    h.click("project-file-0");
    h.cx.run_until_parked();
    h.update(|v, _, cx| v.enter_files_directories(cx));
    h.cx.run_until_parked();
    h.update(|v, _, cx| {
        let picker = v.drawer_token().unwrap();
        // A repeated entry cannot replace the saved preview with the selector itself.
        v.enter_files_directories(cx);
        assert_eq!(v.drawer_token(), Some(picker));
    });
    h.visual.simulate_keystrokes("escape");
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(h.visual.debug_bounds("project-preview").is_some());
    h.update(|v, _, _| assert!(v.drawer_token().is_some()));
    h.visual.simulate_keystrokes("escape");
    h.update(|v, _, _| assert!(v.drawer_token().is_none()));
}

#[::core::prelude::v1::test]
fn right_drawer_files_external_previews_cannot_attach_and_root_failure_can_recover() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), "local").unwrap();
    std::fs::write(outside.path().join("a.txt"), "outside").unwrap();
    ::image::RgbaImage::new(1, 1)
        .save(outside.path().join("b.png"))
        .unwrap();
    let mut h = Harness::new("preserve");
    h.update(|v, _, cx| {
        let mut snap = snapshot(ProviderId::Codex, 2);
        snap.references = true;
        snap.entries
            .push(entry("project-file", "project", Kind::File));
        snap.entries.push(entry("image", "image", Kind::File));
        v.install_composer(snap, cx);
        v.agent_directory = Some(root.path().to_string_lossy().into_owned());
        v.open_project_browser(cx);
    });
    h.cx.run_until_parked();
    h.click("project-file-0");
    h.cx.run_until_parked();
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(h.visual.debug_bounds("file-use-path").is_some());
    assert!(h.visual.debug_bounds("file-use-image").is_none());
    // GPUI retains old selector bounds between frames. Use a fresh window so
    // a previously visible local action cannot satisfy an external-page check.
    let mut h = Harness::new("preserve");
    h.update(|v, _, cx| {
        let mut snap = snapshot(ProviderId::Codex, 2);
        snap.references = true;
        snap.entries
            .push(entry("project-file", "project", Kind::File));
        snap.entries.push(entry("image", "image", Kind::File));
        v.install_composer(snap, cx);
        v.agent_directory = Some(root.path().to_string_lossy().into_owned());
        v.open_project_browser(cx);
    });
    h.cx.run_until_parked();
    h.update(|v, _, cx| v.open_project_root(Some(outside.path().into()), cx));
    h.cx.run_until_parked();
    for n in ["project-file-0", "project-file-1"] {
        h.click(n);
        h.cx.run_until_parked();
        h.visual.update(|w, cx| w.draw(cx).clear());
        assert!(h.visual.debug_bounds("file-use-path").is_none());
        assert!(h.visual.debug_bounds("file-use-image").is_none());
        h.update(|v, _, cx| v.open_project_root(Some(outside.path().into()), cx));
        h.cx.run_until_parked();
    }
    h.update(|v, _, cx| v.open_project_root(Some(root.path().join("missing")), cx));
    h.cx.run_until_parked();
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(h.visual.debug_bounds("file-retry").is_some());
    assert!(h.visual.debug_bounds("file-choose-folder").is_some());
    h.click("file-choose-folder");
    h.click("files-dirs-back");
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(h.visual.debug_bounds("file-retry").is_some());
}

#[::core::prelude::v1::test]
fn markdown_link_opens_file_in_drawer_and_exposes_reveal_path_menu() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let review_dir = outside.path().join("独立审查复验");
    std::fs::create_dir_all(&review_dir).unwrap();
    let md_path = review_dir.join("复审报告.md");
    std::fs::write(&md_path, "# 复审结论\n全部通过\n").unwrap();
    let project_doc = root.path().join("notes.md");
    std::fs::write(&project_doc, "line 1\nline 2\n").unwrap();

    let actions: Rc<RefCell<Vec<crate::conversation_view::AgentCardAction>>> =
        Rc::new(RefCell::new(Vec::new()));
    let actions_sink = actions.clone();

    let mut h = Harness::new("links");
    h.update(|v, _, cx| {
        v.agent_directory = Some(root.path().to_string_lossy().into_owned());
        v.agent_card_action = Some(Rc::new(move |act, _, _| {
            actions_sink.borrow_mut().push(act);
        }));
        cx.notify();
    });

    // 1. Clicking a bare Chinese markdown path opens directly in the right Files drawer.
    let bare_md = format!("<{}>", md_path.display());
    h.update(|v, w, cx| v.open_markdown_link(&bare_md, w, cx));
    h.cx.run_until_parked();
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(
        h.visual.debug_bounds("project-preview").is_some(),
        "local markdown file link must open preview directly in the right drawer"
    );
    assert!(
        h.visual.debug_bounds("drawer-files-menu").is_some(),
        "right drawer header must expose top-right menu button"
    );

    // 2. Clicking top-right menu exposes "打开文件所在路径", toggles cleanly, and Escape closes menu before drawer.
    h.click("drawer-files-menu");
    h.cx.run_until_parked();
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(h.visual.debug_bounds("drawer-files-menu-popover").is_some());
    assert!(h.visual.debug_bounds("drawer-files-reveal-path").is_some());
    assert!(h.visual.debug_bounds("drawer-files-open-system").is_some());
    assert!(h.visual.debug_bounds("drawer-files-copy-path").is_some());
    assert!(h.visual.debug_bounds("drawer-files-open-editor").is_none());
    assert!(h.visual.debug_bounds("browse-up").is_none());
    assert!(h.visual.debug_bounds("browse-roots").is_none());
    assert!(h.visual.debug_bounds("file-copy-path").is_none());
    assert!(h.visual.debug_bounds("file-editor").is_none());

    // Clicking the menu button a second time closes it cleanly.
    h.click("drawer-files-menu");
    h.cx.run_until_parked();
    h.update(|v, _, cx| {
        assert!(
            !v.composer.files.menu_open,
            "second click on drawer-files-menu must set menu_open=false"
        );
        assert!(
            v.files_header_menu_popover(cx).is_none(),
            "popover element must not render once menu is closed"
        );
    });

    // Re-open and confirm Escape (step_back_drawer_transient) closes only the menu, keeping the drawer open.
    h.click("drawer-files-menu");
    h.cx.run_until_parked();
    h.update(|v, _, cx| {
        assert!(v.composer.files.menu_open);
        assert!(v.files_header_menu_popover(cx).is_some());
    });

    h.update(|v, _, cx| {
        assert!(v.step_back_drawer_transient(cx));
        assert!(!v.composer.files.menu_open);
        assert!(v.files_header_menu_popover(cx).is_none());
    });
    h.cx.run_until_parked();
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(
        h.visual.debug_bounds("project-preview").is_some(),
        "closing menu must keep the drawer open"
    );

    // 3. Relative project link with #L2 opens in drawer cleanly.
    h.update(|v, w, cx| v.open_markdown_link("notes.md#L2", w, cx));
    h.cx.run_until_parked();
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(h.visual.debug_bounds("project-preview").is_some());

    // 4. Missing local file emits an in-app Toast instead of triggering OS open.
    let missing = root.path().join("不存在的录像.html").display().to_string();
    h.update(|v, w, cx| v.open_markdown_link(&missing, w, cx));
    assert!(
        actions
            .borrow()
            .iter()
            .any(|a| matches!(a, crate::conversation_view::AgentCardAction::Toast(msg) if msg.contains("不存在的录像.html"))),
        "missing local file must emit gentle toast"
    );

    // 5. Chinese https URL routes to OpenExternalUrl with percent-encoding.
    h.update(|v, w, cx| v.open_markdown_link("https://example.com/报告?q=测试", w, cx));
    assert!(
        actions.borrow().iter().any(|a| matches!(
            a,
            crate::conversation_view::AgentCardAction::OpenExternalUrl(url)
                if url == "https://example.com/%E6%8A%A5%E5%91%8A?q=%E6%B5%8B%E8%AF%95"
        )),
        "web URL with CJK must be percent-encoded and routed to OpenExternalUrl"
    );
}

#[::core::prelude::v1::test]
fn aside_closing_keeps_recovery_visible_and_selects_nearest_tab() {
    use matou_native_runtime::conversation::continuation::{AsidePhase, Update};
    let mut h = Harness::new("main");
    h.update(|v, _, cx| {
        v.open_asides(cx);
        v.aside_test_add(cx);
        v.aside_test_add(cx);
        let ids = v.aside_test_ids();
        v.receive_continuation(
            Update::AsideClosed {
                identity: ids[2].clone(),
            },
            cx,
        );
        assert_eq!(v.drawer_token().unwrap().source_version, ids[1].aside_id);
        v.receive_continuation(aside_snapshot(ids[1].clone(), None, 0), cx);
        v.aside_test_close(ids[0].clone(), cx);
        v.aside_test_close(ids[1].clone(), cx);
        assert!(
            v.drawer_token().is_some(),
            "Closing must remain visible for a failed shutdown"
        );
    });
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.update(|v, w, cx| {
        assert!(
            v.composer
                .drawer
                .0
                .borrow()
                .focus
                .as_ref()
                .unwrap()
                .is_focused(w)
        );
        let mut snapshot = aside_snapshot(v.aside_test_ids()[0].clone(), None, 0);
        if let Update::AsideSnapshot {
            phase,
            error,
            can_abandon_remote,
            ..
        } = &mut snapshot
        {
            *phase = AsidePhase::ShutdownUnconfirmed;
            *error = Some("remote may remain".into());
            *can_abandon_remote = true;
        }
        v.receive_continuation(snapshot, cx);
    });
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.update(|v, w, _| {
        assert!(
            v.composer
                .drawer
                .0
                .borrow()
                .focus
                .as_ref()
                .unwrap()
                .is_focused(w)
        )
    });
}

#[::core::prelude::v1::test]
fn aside_second_escape_dismisses_and_restores_main_focus() {
    let mut h = Harness::new("keep");
    h.update(|v, _, cx| v.open_asides(cx));
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.update(|v, w, cx| {
        v.aside_editor_for_test().update(cx, |e, cx| {
            e.replace_and_mark_text_in_range(None, "pin", None, w, cx)
        })
    });
    h.visual.simulate_keystrokes("escape");
    h.update(|v, _, cx| {
        assert!(!v.aside_editor_for_test().read(cx).composing());
        assert!(v.drawer_token().is_some());
    });
    h.visual.simulate_keystrokes("escape");
    h.update(|v, w, _| {
        assert!(v.drawer_token().is_none());
        assert!(v.input.focus.is_focused(w));
    });
}

#[::core::prelude::v1::test]
fn aside_shift_enter_preserves_multiline_draft_across_keyboard_tabs() {
    let mut h = Harness::new("main");
    h.update(|v, _, cx| v.open_asides(cx));
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.visual.simulate_input("first");
    h.visual.simulate_keystrokes("shift-enter");
    h.visual.simulate_input("second");
    h.update(|v, _, cx| {
        assert_eq!(v.aside_editor_for_test().read(cx).text, "first\nsecond");
    });
    h.click("aside-add");
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.visual.simulate_keystrokes("ctrl-shift-tab");
    h.update(|v, _, cx| assert_eq!(v.aside_editor_for_test().read(cx).text, "first\nsecond"));
    assert!(h.requests.lock().unwrap().is_empty());
}

#[::core::prelude::v1::test]
fn aside_retry_distinguishes_uncreated_worker_from_established_stopped_worker() {
    use matou_native_runtime::conversation::continuation::{Action, AsidePhase, Update};
    for established in [false, true] {
        let mut h = Harness::new("main");
        h.update(|v, _, cx| {
            v.open_asides(cx);
            v.aside_editor_for_test()
                .update(cx, |e, cx| e.set_model_text("preserve draft".into(), cx));
            v.aside_test_send(cx);
        });
        let (identity, send_id) = match h.requests.lock().unwrap().last().unwrap() {
            ComposerRequest::Continuation {
                action:
                    Action::CreateAside {
                        identity,
                        send_request_id,
                        ..
                    },
                ..
            } => (identity.clone(), *send_request_id),
            _ => panic!("first send must create"),
        };
        h.update(|v, _, cx| {
            // In the stopped-worker case runtime emits Error then its real snapshot.
            v.receive_continuation(
                Update::AsideError {
                    identity: identity.clone(),
                    send_request_id: Some(send_id),
                    message: "first send interrupted".into(),
                },
                cx,
            );
            if established {
                v.receive_continuation(aside_snapshot(identity.clone(), None, 0), cx);
            }
            assert_eq!(v.aside_editor_for_test().read(cx).text, "preserve draft");
            v.aside_test_send(cx);
        });
        let log = h.requests.lock().unwrap();
        assert!(match log.last().unwrap() {
            ComposerRequest::Continuation {
                action: Action::Ask { .. },
                ..
            } => established,
            ComposerRequest::Continuation {
                action: Action::CreateAside { .. },
                ..
            } => !established,
            _ => false,
        });
        drop(log);
        if established {
            h.update(|v, _, cx| {
                // A snapshot proving creation must also protect an error arriving afterward.
                let mut snapshot = aside_snapshot(identity.clone(), None, 0);
                if let Update::AsideSnapshot { phase, .. } = &mut snapshot {
                    *phase = AsidePhase::Starting;
                }
                v.receive_continuation(snapshot, cx);
            });
        }
    }
}

#[::core::prelude::v1::test]
fn aside_keep_branch_cancel_preview_keeps_live_thread_and_draft() {
    use matou_native_runtime::conversation::continuation::Action;
    let mut h = Harness::new("main");
    h.visual.simulate_resize(size(px(1200.), px(800.)));
    let mut before = vec![];
    h.update(|v, _, cx| {
        v.open_asides(cx);
        before = v.aside_test_ids();
        v.receive_continuation(aside_snapshot(before[0].clone(), None, 1), cx);
        v.aside_editor_for_test()
            .update(cx, |e, cx| e.set_model_text("next question".into(), cx));
    });
    h.click("side-keep");
    assert!(matches!(
        h.requests.lock().unwrap().last(),
        Some(ComposerRequest::Continuation {
            action: Action::KeepAside { .. },
            ..
        })
    ));
    h.update(|v, _, cx| {
        use matou_native_runtime::conversation::continuation::{Preview, Purpose, Update};
        v.receive_continuation(
            Update::Preview(Preview {
                ticket: "aside-keep".into(),
                purpose: Purpose::Branch,
                source: "side chat".into(),
                count: 1,
                last: "reply".into(),
                edit: String::new(),
                native: false,
                partial: false,
                attachments: false,
                files: vec![],
                files_unavailable: None,
                worktree: None,
            }),
            cx,
        );
    });
    h.update(|v, _, _| {
        assert!(v.aside_preview_for_test());
        assert_eq!(v.drawer_token().unwrap().kind, DrawerKind::Aside);
    });
    h.click("context-dismiss");
    h.update(|v, _, _| assert!(!v.aside_preview_for_test()));
    h.update(|v, _, cx| {
        v.receive_continuation(
            matou_native_runtime::conversation::continuation::Update::Cancelled,
            cx,
        );
        assert_eq!(v.drawer_token().unwrap().kind, DrawerKind::Aside);
        assert_eq!(v.aside_test_ids(), before);
        assert_eq!(v.aside_editor_for_test().read(cx).text, "next question");
        assert_eq!(v.input.draft.read(cx).text, "main");
    });
}

#[::core::prelude::v1::test]
fn aside_confirmation_expires_on_tab_change_cross_card_and_escape() {
    use matou_native_runtime::conversation::continuation::{AsidePhase, Update};
    let mut h = Harness::new("main");
    h.update(|v, _, cx| {
        v.open_asides(cx);
        v.aside_test_add(cx);
        let id = v.aside_test_ids()[1].clone();
        let mut snapshot = aside_snapshot(id, None, 0);
        if let Update::AsideSnapshot {
            phase,
            can_abandon_remote,
            ..
        } = &mut snapshot
        {
            *phase = AsidePhase::ShutdownUnconfirmed;
            *can_abandon_remote = true;
        }
        v.receive_continuation(snapshot, cx);
    });
    h.click("aside-abandon");
    h.click("aside-tab-0");
    h.click("aside-tab-1");
    h.update(|v, _, _| assert!(!v.aside_confirming_for_test()));
    h.click("aside-abandon");
    h.visual.simulate_keystrokes("escape");
    h.update(|v, _, _| {
        assert!(
            v.drawer_token().is_some(),
            "first Esc exits danger confirmation"
        )
    });
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.update(|v, _, _| assert!(!v.aside_confirming_for_test()));
    h.click("aside-abandon");
    h.update(|v, _, cx| {
        // Replacing the shared drawer bypasses this card's dismiss path.
        assert!(v.aside_confirming_for_test());
        let other = cx.new(|cx| ConversationView::new(v.skin.clone(), cx));
        other.update(cx, |b, cx| {
            b.bind_drawer(v.composer.drawer.clone(), "other");
            b.session_details("other card".into(), None, vec![], false, vec![], cx);
        });
        v.open_asides(cx);
    });
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.update(|v, _, _| assert!(!v.aside_confirming_for_test()));
    h.click("aside-abandon");
    h.click("drawer-close");
    h.update(|v, _, cx| {
        v.open_asides(cx);
        assert!(!v.aside_confirming_for_test());
    });
    assert!(
        h.requests.lock().unwrap().is_empty(),
        "no cleanup may be dispatched by a stale confirmation"
    );
}

#[::core::prelude::v1::test]
fn aside_narrow_five_long_titles_keep_add_close_and_keyboard_accessible() {
    use matou_native_runtime::conversation::continuation::{Line, Update};
    for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
        let mut h = Harness::new("main");
        h.visual.simulate_resize(size(px(320.), px(650.)));
        h.update(|v, _, cx| {
            v.strip_locale = locale;
            v.open_asides(cx);
            for _ in 1..5 {
                v.aside_test_add(cx);
            }
            for id in v.aside_test_ids() {
                let mut snapshot = aside_snapshot(id, None, 0);
                if let Update::AsideSnapshot { rows, .. } = &mut snapshot {
                    *rows = vec![Line {
                        user: true,
                        text: "这是一段非常非常长的中文标题 Long English title".into(),
                        time: None,
                    }];
                }
                v.receive_continuation(snapshot, cx);
            }
        });
        h.visual.update(|w, cx| w.draw(cx).clear());
        let add = h
            .visual
            .debug_bounds("aside-add")
            .expect("add remains laid out");
        let close = h
            .visual
            .debug_bounds("drawer-close")
            .expect("close remains laid out");
        assert!(add.right() <= px(320.) && close.right() <= px(320.));
        let slots = h.visual.debug_bounds("aside-tabs").unwrap();
        assert!(slots.right() <= add.left());
        h.visual.simulate_keystrokes("ctrl-tab");
        h.update(|v, _, _| {
            assert_eq!(
                v.drawer_token().unwrap().source_version,
                v.aside_test_ids()[0].aside_id
            )
        });
    }
}

#[::core::prelude::v1::test]
fn aside_live_editor_and_approval_view_follow_all_skin_changes() {
    let mut h = Harness::new("main");
    h.update(|v, _, cx| {
        v.open_asides(cx);
        v.aside_test_add(cx);
        let ids = v.aside_test_ids();
        let custom = crate::skin_engine::resolve_custom_skin(
            matou_native_core::skin_pack::parse_and_validate_skin_pack(
                "crimson-02",
                include_bytes!("../../../fixtures/skins/crimson-02.matouskin"),
            )
            .unwrap(),
            2,
            1.,
        )
        .unwrap();
        for skin in [
            resolve_builtin_skin(AppTheme::Light, 0),
            resolve_builtin_skin(AppTheme::Dark, 1),
            custom,
        ] {
            v.set_skin(skin.clone(), cx);
            assert_eq!(v.aside_test_ids(), ids);
            for nested in v.aside_test_requests() {
                assert!(Arc::ptr_eq(&nested.read(cx).skin, &skin));
            }
            let actual = v.aside_editor_for_test().read(cx).text_color;
            let expected = cx.new(|cx| {
                let mut e = crate::rename_input::RenameInput::instructions(
                    String::new(),
                    cx.focus_handle(),
                    cx,
                );
                e.set_composer_skin(&skin);
                e
            });
            assert_eq!(actual, expected.read(cx).text_color);
        }
    });
}

#[::core::prelude::v1::test]
fn aside_approval_preedit_escape_then_edit_exit_then_drawer_dismiss() {
    use matou_native_runtime::conversation::continuation::Update;
    use matou_native_runtime::conversation::{ConversationEvent, EventEnvelope, EventMeta};
    let mut h = Harness::new("main");
    h.update(|v, _, cx| {
        v.open_asides(cx);
        v.receive_continuation(
            Update::AsideRequest {
                identity: v.aside_test_ids()[0].clone(),
                frame: EventEnvelope {
                    meta: EventMeta {
                        card_id: "card".into(),
                        session_id: "aside".into(),
                        generation: 1,
                        sequence: 1,
                        provider: ProviderId::Codex,
                    },
                    event: ConversationEvent::ApprovalRequested {
                        request_id: "approval".into(),
                        tool_id: None,
                        tool: "Write".into(),
                        input: serde_json::json!({"path":"report"}),
                        options: vec![],
                        supports_updated_input: true,
                    },
                },
            },
            cx,
        );
    });
    let created = std::rc::Rc::new(std::cell::RefCell::new(Vec::<
        Entity<crate::rename_input::RenameInput>,
    >::new()));
    let capture = created.clone();
    let mut observer = None;
    h.update(|_, _, cx| {
        observer = Some(
            cx.observe_new::<crate::rename_input::RenameInput>(move |_, _, cx| {
                capture.borrow_mut().push(cx.entity())
            }),
        );
    });
    h.click("conversation-request-edit");
    let editor = created
        .borrow()
        .last()
        .expect("approval edit creates real document editor")
        .clone();
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.update(|_, w, cx| {
        assert!(editor.read(cx).focus.is_focused(w));
        editor.update(cx, |e, cx| {
            e.replace_and_mark_text_in_range(None, "zhong", None, w, cx)
        });
        assert!(editor.read(cx).composing());
    });
    h.visual.simulate_keystrokes("escape");
    h.update(|v, w, cx| {
        assert!(v.drawer_token().is_some());
        assert!(!editor.read(cx).composing());
        assert!(
            editor.read(cx).focus.is_focused(w),
            "first Esc retains approval editor"
        );
    });
    h.visual.simulate_keystrokes("escape");
    h.update(|v, w, cx| {
        assert!(v.drawer_token().is_some());
        assert!(
            !editor.read(cx).focus.is_focused(w),
            "second Esc exits approval edit only"
        );
    });
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(h.visual.debug_bounds("conversation-request-edit").is_some());
    h.visual.simulate_keystrokes("escape");
    h.update(|v, w, _| {
        assert!(v.drawer_token().is_none());
        assert!(v.input.focus.is_focused(w));
    });
    drop(observer);
    assert!(h.requests.lock().unwrap().is_empty());
}

#[::core::prelude::v1::test]
fn details_scope_return_preserves_inventory_filter_and_real_related_cards() {
    let mut h = Harness::new("keep draft");
    h.update(|v, _, cx| {
        v.session_details("Current".into(), None, vec![], false, vec![], cx);
        v.composer.activity_filter = activity::Filter::Attention;
        v.composer.inspector.inventory = Some(Some(vec![]));
    });
    h.click("details-scope");
    h.update(|v, _, cx| {
        assert!(v.composer.inspector.pending_return.is_some());
        v.session_details(
            "Current".into(),
            None,
            vec![],
            true,
            vec!["Current".into(), "Second".into(), "Third".into()],
            cx,
        );
        assert_eq!(v.composer.inspector.related.len(), 3);
        assert!(v.composer.inspector.return_snapshot.is_some());
    });
    h.click("details-back");
    h.update(|v, _, cx| {
        assert!(!v.composer.inspector.accounts);
        assert!(v.composer.activity_filter == activity::Filter::Attention);
        assert!(matches!(v.composer.inspector.inventory, Some(Some(ref rows)) if rows.is_empty()));
        assert!(v.composer.inspector.reading.is_none());
        assert_eq!(v.input.draft.read(cx).text, "keep draft");
    });
}

#[::core::prelude::v1::test]
fn details_scope_cancels_mcp_and_rejects_cross_generation_pending_return() {
    let mut h = Harness::new("");
    h.update(|v, _, cx| v.session_details("Current".into(), None, vec![], false, vec![], cx));
    h.click("inspect-mcp");
    let mut old = None;
    h.update(|v, _, _| {
        assert!(v.composer.inspector.reading.is_some());
        old = v.drawer_token();
    });
    h.click("details-scope");
    h.update(|v, _, cx| {
        assert!(v.composer.inspector.reading.is_none());
        assert!(!v.drawer_accepts(old.as_ref().unwrap()));
        v.receive_composer(
            matou_native_runtime::protocol::ComposerUpdate::McpInventory {
                scope: 7,
                request_id: old.as_ref().unwrap().request_id,
                entries: Some(vec![]),
            },
            cx,
        );
        assert!(v.composer.inspector.inventory.is_none());
        let pending = v.composer.inspector.pending_return.take();
        v.dismiss_drawer(cx);
        v.session_details("New".into(), None, vec![], false, vec![], cx);
        v.composer.inspector.pending_return = pending;
        v.session_details("New".into(), None, vec![], true, vec!["New".into()], cx);
        assert!(v.composer.inspector.return_snapshot.is_none());
        assert!(v.composer.inspector.pending_return.is_none());
    });
}

#[::core::prelude::v1::test]
fn details_rejected_scope_external_account_entry_drops_pending_return() {
    for command in ["account", "login", "auth", "logout"] {
        let mut h = Harness::new("");
        h.update(|v, _, cx| {
            v.agent_card_action = Some(std::rc::Rc::new(|_, _, _| {}));
            v.session_details("Current".into(), None, vec![], false, vec![], cx);
        });
        h.click("details-scope");
        h.update(|v, _, cx| {
            assert!(v.composer.inspector.pending_return.is_some());
            v.direct_history_command(command, cx);
            assert!(v.composer.inspector.pending_return.is_none());
            v.session_details(
                "Current".into(),
                None,
                vec![],
                true,
                vec!["Current".into()],
                cx,
            );
            assert!(v.composer.inspector.return_snapshot.is_none());
        });
    }
}

fn details_activity_frames(
    v: &mut ConversationView,
    count: usize,
    approval: bool,
    cx: &mut Context<ConversationView>,
) {
    use matou_native_runtime::conversation::{
        ConversationEvent as E, EventEnvelope, EventMeta, MessageRole,
    };
    v.composer.card = Some("here".into());
    live_wire(v, cx, 7, 2);
    for n in 0..count {
        let event = if approval {
            E::ApprovalRequested {
                request_id: format!("approval-{n}"),
                tool_id: None,
                tool: "Write".into(),
                input: serde_json::json!({"path":"example.txt"}),
                options: vec![],
                supports_updated_input: false,
            }
        } else {
            E::MessageDone {
                item_id: format!("message-{n}"),
                turn_id: "turn".into(),
                role: MessageRole::Assistant,
                text: format!("Reply {n}"),
            }
        };
        v.apply(
            EventEnvelope {
                meta: EventMeta {
                    provider: ProviderId::Codex,
                    card_id: "here".into(),
                    session_id: "session".into(),
                    generation: 1,
                    sequence: n as u64 + 1,
                },
                event,
            },
            cx,
        );
    }
    v.session_details("Current".into(), None, vec![], false, vec![], cx);
}

#[::core::prelude::v1::test]
fn details_wide_activity_stays_open_narrow_and_pending_approval_close() {
    for (width, approval, stays_open) in [
        (1200., false, true),
        (960., false, true),
        (800., false, false),
        (1200., true, false),
    ] {
        let mut h = Harness::new("keep draft");
        h.visual.simulate_resize(size(px(width), px(1800.)));
        h.update(|v, _, cx| details_activity_frames(v, 1, approval, cx));
        h.click("activity-event-0");
        h.update(|v, _, cx| {
            assert_eq!(
                v.drawer_token().is_some(),
                stays_open,
                "width={width}, approval={approval}"
            );
            assert_eq!(v.input.draft.read(cx).text, "keep draft");
            if approval {
                assert!(v.pinned_request.is_some());
            }
        });
    }
}

#[::core::prelude::v1::test]
fn details_activity_limit_shows_only_when_matching_count_exceeds_150() {
    for (count, truncated) in [(150, false), (151, true)] {
        let mut h = Harness::new("");
        h.visual.simulate_resize(size(px(1200.), px(8000.)));
        h.update(|v, _, cx| details_activity_frames(v, count, false, cx));
        h.visual.update(|w, cx| w.draw(cx).clear());
        assert_eq!(h.visual.debug_bounds("activity-limit").is_some(), truncated);
        assert!(h.visual.debug_bounds("activity-event-149").is_some());
        assert!(h.visual.debug_bounds("activity-event-150").is_none());
    }
}

fn drawer_diff_report(
    range: matou_native_runtime::protocol::ChangeRange,
    patch: Option<matou_native_runtime::protocol::GitPatch>,
) -> matou_native_runtime::protocol::ChangeReport {
    matou_native_runtime::protocol::ChangeReport {
        range,
        patch,
        version: "test-version".into(),
        base: Some("main".into()),
        commits: vec![("abc".into(), "commit".into())],
        turns: vec![],
        stale: false,
    }
}
fn drawer_diff_open(h: &mut Harness) {
    use matou_native_runtime::protocol::{ComposerUpdate, GitChanges, GitPatch};
    h.update(|v, _, cx| {
        live_wire(v, cx, 7, 2);
        let Ok(Plan::Open(key)) = v.composer.plan(v.strip_locale, "/diff") else {
            panic!()
        };
        v.open_diff(key, cx);
        let request_id = v.drawer_token().unwrap().request_id;
        let patch = GitPatch {
            text: "diff --git a/a b/a\n@@ -1 +1 @@\n-old\n+new\n".into(),
            partial: false,
        };
        v.receive_composer(
            ComposerUpdate::Diff {
                scope: 7,
                request_id,
                changes: GitChanges::Patch {
                    unstaged: patch.clone(),
                    staged: patch,
                },
            },
            cx,
        );
    });
}
#[::core::prelude::v1::test]
fn right_drawer_diff_restores_staged_workspace_after_history_and_cancels_late_quote() {
    use matou_native_runtime::protocol::{ChangeRange, ComposerUpdate, GitPatch};
    let mut h = Harness::new("preserve");
    drawer_diff_open(&mut h);
    h.click("git-tab-1");
    h.click("diff-range");
    h.update(|v, _, cx| {
        let id = v.drawer_token().unwrap().request_id;
        v.receive_composer(
            ComposerUpdate::Change {
                scope: 7,
                request_id: id,
                result: Some(drawer_diff_report(ChangeRange::Workspace, None)),
            },
            cx,
        );
    });
    // The hidden patch must not receive keyboard Tab while the range page is visible.
    h.visual.simulate_keystrokes("tab");
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(h.visual.debug_bounds("diff-range-back").is_some());
    // Commit is the third option after unstaged/staged/branch; pick branch.
    h.click("range-row-2");
    h.update(|v, _, cx| {
        let id = v.drawer_token().unwrap().request_id;
        let patch = GitPatch {
            text: "diff --git a/old b/old\n@@ -1 +1 @@\n-before\n+history\n".into(),
            partial: false,
        };
        v.receive_composer(
            ComposerUpdate::Change {
                scope: 7,
                request_id: id,
                result: Some(drawer_diff_report(ChangeRange::Branch, Some(patch))),
            },
            cx,
        );
    });
    h.click("comment-line-3");
    let mut old_request = 0;
    h.update(|v, _, _| old_request = v.drawer_token().unwrap().request_id);
    h.click("diff-scope-reset");
    h.update(|v, _, cx| {
        v.receive_composer(
            ComposerUpdate::Change {
                scope: 7,
                request_id: old_request,
                result: Some(drawer_diff_report(
                    ChangeRange::Branch,
                    Some(GitPatch {
                        text: "late".into(),
                        partial: false,
                    }),
                )),
            },
            cx,
        );
        assert_eq!(v.input.draft.read(cx).text, "preserve");
        assert!(matches!(
            v.composer.diff,
            Some(diff::Preview::Patches { active: 1, .. })
        ));
        assert!(v.drawer_token().is_some());
    });
}
#[::core::prelude::v1::test]
fn right_drawer_diff_return_revokes_pending_commit_and_uncached_failure_is_retryable() {
    use matou_native_runtime::protocol::{ChangeRange, ComposerUpdate, GitPatch};
    let mut h = Harness::new("draft");
    drawer_diff_open(&mut h);
    h.click("diff-range");
    h.update(|v, _, cx| {
        let id = v.drawer_token().unwrap().request_id;
        v.receive_composer(
            ComposerUpdate::Change {
                scope: 7,
                request_id: id,
                result: Some(drawer_diff_report(ChangeRange::Workspace, None)),
            },
            cx,
        );
    });
    h.click("range-row-3");
    let mut late = 0;
    h.update(|v, _, _| late = v.drawer_token().unwrap().request_id);
    h.click("diff-range-back");
    h.update(|v, _, cx| {
        v.receive_composer(
            ComposerUpdate::Change {
                scope: 7,
                request_id: late,
                result: Some(drawer_diff_report(
                    ChangeRange::Commit("abc".into()),
                    Some(GitPatch {
                        text: "late".into(),
                        partial: false,
                    }),
                )),
            },
            cx,
        );
        assert!(v.composer.review.choices.is_none());
        assert!(matches!(
            v.composer.diff,
            Some(diff::Preview::Patches { .. })
        ));
        v.composer.workspace_diff_cache = None;
        let key = v
            .composer
            .diff_key
            .as_ref()
            .expect("workspace key survives drawer initialization");
        assert!(v.composer.lookup(key).is_some());
        v.composer.request = Some(std::sync::Arc::new(|_| false));
        v.restore_workspace_diff(cx);
        assert!(matches!(v.composer.diff, Some(diff::Preview::Notice(_))));
        assert!(v.drawer_token().is_some());
    });
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(h.visual.debug_bounds("diff-retry").is_some());
    h.update(|v, _, _| v.composer.request = Some(Arc::new(|_| true)));
    h.click("diff-retry");
    h.update(|v, _, cx| {
        assert!(v.composer.diff.is_none());
        let request_id = v.drawer_token().unwrap().request_id;
        v.receive_composer(
            ComposerUpdate::Diff {
                scope: 7,
                request_id,
                changes: matou_native_runtime::protocol::GitChanges::MissingGit,
            },
            cx,
        );
        assert!(matches!(v.composer.diff, Some(diff::Preview::Notice(_))));
    });
}
#[::core::prelude::v1::test]
fn right_drawer_diff_all_collapsed_home_end_tab_remain_safe() {
    let mut h = Harness::new("draft");
    drawer_diff_open(&mut h);
    h.click("diff-file-0");
    h.visual.simulate_keystrokes("end home end tab home end");
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(h.visual.debug_bounds("diff-file-0").is_some());
    h.update(|v, _, _| assert!(v.drawer_token().is_some()));
}

#[::core::prelude::v1::test]
fn right_drawer_skill_retry_stale_key_ime_and_deferred_focus() {
    let mut h = Harness::new("draft");
    h.update(|v, w, cx| {
        let key = v.composer.key(3);
        v.request_skill_text(Some(key.clone()), false, cx);
        v.skill_read(7, v.drawer_token().unwrap().request_id, Some("body".into()), cx);
        let request = v.composer.request.take();
        v.request_skill_text(Some(key.clone()), true, cx);
        assert!(matches!(v.composer.continuation.skill_status(), (false, Some(_), _)));
        v.composer.request = request;
        v.composer.catalog.as_mut().unwrap().revision += 1;
        v.request_skill_text(Some(key.clone()), true, cx);
        assert!(matches!(v.composer.continuation.skill_status(), (false, Some(s), _) if s.contains("expired")));
        v.composer.catalog.as_mut().unwrap().revision -= 1;
        v.request_skill_text(Some(key.clone()), true, cx);
        let request = v.drawer_token().unwrap();
        v.request_skill_text(Some(key.clone()), true, cx);
        assert!(v.drawer_accepts(&request));
        assert!(v.composer.continuation.skill_status().0);
        w.focus(&v.input.focus);
        v.input.draft.update(cx, |e, cx| e.replace_and_mark_text_in_range(None, "pin", None, w, cx));
        v.skill_read(7, request.request_id, Some("body".into()), cx);
        assert!(matches!(v.composer.continuation.skill_status(), (false, Some(s), _) if s.contains("composing")));
        assert!(v.cancel_focused_ime(w, cx));
        assert_eq!(v.input.draft.read(cx).text, "draft");
        v.request_skill_text(Some(key), true, cx);
        v.skill_read(7, v.drawer_token().unwrap().request_id, Some("body".into()), cx);
        assert!(v.drawer_token().is_none());
        assert!(v.input.draft.read(cx).text.ends_with("body"));
        assert!(v.composer.continuation.skill_status().2);
    });
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.update(|v, w, _| assert!(v.input.focus.is_focused(w)));
}

#[::core::prelude::v1::test]
fn right_drawer_archive_fifo_discards_stale_errors_and_success_even_across_cards() {
    use matou_native_runtime::conversation::continuation::{Archive, Update};
    for (fail, switch) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut h = Harness::new("draft");
        h.update(|v, _, cx| {
            let host = DrawerHost::default();
            v.bind_drawer(host.clone(), "first");
            v.receive_continuation(
                Update::Archives(
                    (0..24)
                        .map(|i| Archive {
                            id: i.to_string(),
                            title: format!("Segment {i}"),
                            count: 5,
                        })
                        .collect(),
                ),
                cx,
            );
            v.open_drawer(
                DrawerKind::PreviousSegments,
                events::sequence(),
                String::new(),
                cx,
            );
            v.read_archive("A", cx);
            if switch {
                let other = cx.new(|cx| ConversationView::new(v.skin.clone(), cx));
                other.update(cx, |b, cx| {
                    b.bind_drawer(host.clone(), "second");
                    b.session_details("Other".into(), None, vec![], false, vec![], cx);
                });
                v.open_drawer(
                    DrawerKind::PreviousSegments,
                    events::sequence(),
                    String::new(),
                    cx,
                );
            }
            v.read_archive("B", cx);
            assert_eq!(v.composer.continuation.archive_status().0, 2);
            v.receive_continuation(
                if fail {
                    Update::Error("stale".into())
                } else {
                    Update::Read {
                        title: "A".into(),
                        rows: vec![],
                        partial: false,
                    }
                },
                cx,
            );
            assert!(matches!(
                v.composer.continuation.archive_status(),
                (1, Some("B"), None, _)
            ));
            assert!(matches!(
                host.0.borrow().panel,
                RightDrawer::PreviousSegments { reading: None, .. }
            ));
        });
        h.visual.update(|w, cx| w.draw(cx).clear());
        h.update(|v, _, _| {
            v.composer
                .continuation
                .archive_status()
                .3
                .set_offset(point(px(0.), px(-100.)))
        });
        h.visual.update(|w, cx| w.draw(cx).clear());
        h.update(|v,_,cx| {
            assert_eq!(v.composer.continuation.archive_status().3.offset().y, px(-100.));
            v.receive_continuation(Update::Read {title:"B".into(), rows:vec![], partial:false}, cx);
            assert!(matches!(&v.composer.drawer.0.borrow().panel, RightDrawer::PreviousSegments {reading:Some(s),..} if s=="B"));
        });
        h.click("segment-back");
        h.visual.update(|w, cx| w.draw(cx).clear());
        h.update(|v, _, _| {
            let (pending, loading, error, scroll) = v.composer.continuation.archive_status();
            assert_eq!((pending, loading, error), (0, None, None));
            assert_eq!(scroll.offset().y, px(-100.));
        });
    }
}

#[cfg(target_os = "macos")]
#[::core::prelude::v1::test]
fn right_drawer_recording_esc_exits_selectors_then_closes_without_blur() {
    for kind in [DrawerKind::GitDiff, DrawerKind::Files] {
        let mut h = Harness::new("draft");
        h.update(|v, w, cx| {
            v.composer.card = Some("voice".into());
            v.open_card_action("dictate", w, cx);
            v.test_dictation(1, "partial", w, cx);
            v.open_drawer(kind, events::sequence(), String::new(), cx);
            if kind == DrawerKind::GitDiff {
                v.composer.review.choices = Some(drawer_diff_report(
                    matou_native_runtime::protocol::ChangeRange::Workspace,
                    None,
                ));
                v.composer.diff = Some(diff::Preview::Notice("test"));
            } else {
                v.enter_files_directories(cx);
            }
        });
        h.visual.update(|w, cx| w.draw(cx).clear());
        for open in [true, false] {
            h.visual.simulate_keystrokes("escape");
            h.visual.update(|w, cx| w.draw(cx).clear());
            h.update(|v, w, _| {
                assert_eq!(v.drawer_token().is_some(), open);
                assert!(v.composer.review.choices.is_none());
                assert!(v.voice_active());
                assert!(v.input.focus.is_focused(w));
            });
        }
    }
}

#[::core::prelude::v1::test]
fn aside_multiline_editor_grows_within_compact_box_and_keeps_caret_across_tabs() {
    let mut h = Harness::new("main");
    h.update(|v, _, cx| v.open_asides(cx));
    h.visual.update(|w, cx| w.draw(cx).clear());
    let short = h.visual.debug_bounds("aside-editor-area").unwrap();
    assert!(short.size.height >= px(46.) && short.size.height <= px(120.));
    h.update(|v, _, cx| {
        v.aside_editor_for_test()
            .update(cx, |e, cx| e.set_model_text("long line\n".repeat(40), cx))
    });
    h.visual.update(|w, cx| w.draw(cx).clear());
    let tall = h.visual.debug_bounds("aside-editor-area").unwrap();
    assert!(tall.size.height > short.size.height && tall.size.height <= px(120.));
    h.visual.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-down left"
    } else {
        "ctrl-end left"
    });
    h.click("aside-add");
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.visual.simulate_keystrokes("ctrl-shift-tab");
    h.visual.simulate_input("X");
    h.update(|v, _, cx| {
        let text = &v.aside_editor_for_test().read(cx).text;
        assert!(
            text.ends_with("long lineX\n"),
            "switching tabs preserves the caret before the final newline: {text:?}"
        );
    });
}

#[::core::prelude::v1::test]
fn aside_close_button_never_selects_the_tab_being_closed() {
    let mut h = Harness::new("main");
    let mut active = String::new();
    h.update(|v, _, cx| {
        v.open_asides(cx);
        v.aside_test_add(cx);
        active = v.aside_test_ids()[1].aside_id.clone();
    });
    h.click("aside-close-0");
    h.update(|v, _, _| {
        assert_eq!(v.aside_test_ids().len(), 1);
        assert_eq!(v.drawer_token().unwrap().source_version, active);
    });
}

#[::core::prelude::v1::test]
fn right_drawer_escape_revokes_inflight_quote_and_commit_without_late_navigation() {
    use matou_native_runtime::protocol::{ChangeRange, ComposerUpdate, GitPatch};
    for quote in [true, false] {
        let mut h = Harness::new("keep");
        drawer_diff_open(&mut h);
        if quote {
            h.click("comment-line-3");
        } else {
            h.click("diff-range");
            h.update(|v, _, cx| {
                let request_id = v.drawer_token().unwrap().request_id;
                v.receive_composer(
                    ComposerUpdate::Change {
                        scope: 7,
                        request_id,
                        result: Some(drawer_diff_report(ChangeRange::Workspace, None)),
                    },
                    cx,
                );
            });
            h.click("range-row-3");
        }
        let mut before = None;
        h.update(|v, _, _| before = v.drawer_token());
        h.visual.update(|w, cx| w.draw(cx).clear());
        h.visual.simulate_keystrokes("escape");
        h.update(|v, _, cx| {
            let old = before.unwrap();
            assert!(!v.drawer_accepts(&old));
            let range = if quote {
                ChangeRange::Unstaged
            } else {
                ChangeRange::Commit("abc".into())
            };
            let patch = GitPatch {
                text: "diff --git a/a b/a\n@@ -1 +1 @@\n-old\n+new\n".into(),
                partial: false,
            };
            v.receive_composer(
                ComposerUpdate::Change {
                    scope: 7,
                    request_id: old.request_id,
                    result: Some(drawer_diff_report(range, Some(patch))),
                },
                cx,
            );
            assert_eq!(v.drawer_token().unwrap().kind, DrawerKind::GitDiff);
            assert!(v.composer.review.choices.is_none());
            assert!(matches!(
                v.composer.diff,
                Some(diff::Preview::Patches { active: 0, .. })
            ));
            assert_eq!(v.input.draft.read(cx).text, "keep");
        });
    }
}

#[::core::prelude::v1::test]
fn right_drawer_folding_middle_file_preserves_later_quote_text_and_line_numbers() {
    use matou_native_runtime::protocol::{ChangeRange, ComposerUpdate, GitChanges, GitPatch};
    for (line, expected, number) in [(10, "> -old", 90_000), (11, "> +new", 100_000)] {
        let mut h = Harness::new("draft");
        h.visual.simulate_resize(size(px(1000.), px(1000.)));
        let patch=GitPatch{text: "diff --git a/a b/a\n@@ -1 +1 @@\n-a\n+b\ndiff --git a/m b/m\n@@ -2 +2 @@\n-a\n+b\ndiff --git a/dir/last.rs b/dir/last.rs\n@@ -90000 +100000 @@\n-old\n+new\n".into(),partial:false};
        h.update(|v, _, cx| {
            live_wire(v, cx, 7, 2);
            let Ok(Plan::Open(key)) = v.composer.plan(v.strip_locale, "/diff") else {
                panic!()
            };
            v.open_diff(key, cx);
            let request_id = v.drawer_token().unwrap().request_id;
            v.receive_composer(
                ComposerUpdate::Diff {
                    scope: 7,
                    request_id,
                    changes: GitChanges::Patch {
                        unstaged: patch.clone(),
                        staged: patch.clone(),
                    },
                },
                cx,
            );
        });
        h.click("diff-file-1");
        h.click(if line == 10 {
            "comment-line-10"
        } else {
            "comment-line-11"
        });
        h.update(|v, _, cx| {
            let request_id = v.drawer_token().unwrap().request_id;
            v.receive_composer(
                ComposerUpdate::Change {
                    scope: 7,
                    request_id,
                    result: Some(drawer_diff_report(ChangeRange::Unstaged, Some(patch))),
                },
                cx,
            );
            let text = &v.input.draft.read(cx).text;
            assert!(
                text.contains("dir/last.rs")
                    && text.contains(&number.to_string())
                    && text.contains(expected),
                "{text}"
            );
            assert!(v.drawer_token().is_none());
        });
    }
}

#[::core::prelude::v1::test]
fn plan_pill_close_exits_plan_even_when_hidden_restored_command_exists() {
    use matou_native_runtime::protocol::{DraftChoice, GoalPhase};
    let mut h = Harness::new("saved draft body");
    h.update(|v, w, cx| {
        v.receive_composer(goal_menu(2, true, GoalPhase::None), cx);
        v.composer.facts.permission = None;
        v.composer.restored = Some(Box::new(DraftChoice {
            name: "goal".into(),
            source: "command".into(),
            token: None,
            use_body: true,
        }));
        assert!(matches!(v.composer.mode_pill(), Some(ModePill::Plan)));
        v.cancel_choice(w, cx);
        assert!(
            v.composer.restored.is_none(),
            "stale hidden restored choice should be cleared"
        );
        assert!(
            matches!(v.composer.menu, Some(Menu::Confirm(_))),
            "first click on Plan pill close must open plan-exit confirmation instead of being swallowed"
        );
        assert_eq!(v.input.draft.read(cx).text, "saved draft body");
    });
}

#[::core::prelude::v1::test]
fn plan_pill_close_click_keeps_confirm_open_when_composer_unfocused() {
    use matou_native_runtime::protocol::GoalPhase;
    let mut h = Harness::new("saved draft body");
    h.update(|v, w, cx| {
        v.receive_composer(goal_menu(2, true, GoalPhase::None), cx);
        v.composer.facts.permission = None;
        w.blur();
        assert!(!v.input.focus.is_focused(w));
    });
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.click("composer-remove");
    h.visual.update(|w, cx| w.draw(cx).clear());
    h.update(|v, w, cx| {
        assert!(
            v.input.focus.is_focused(w),
            "clicking Plan pill close must focus composer so sync_composer_focus keeps confirm open"
        );
        assert!(
            matches!(v.composer.menu, Some(Menu::Confirm(_))),
            "plan-exit confirmation must stay open after render frame"
        );
        assert_eq!(v.input.draft.read(cx).text, "saved draft body");
    });
    assert!(
        h.visual.debug_bounds("composer-menu").is_some(),
        "plan-exit confirmation menu must be visibly rendered"
    );
}

#[::core::prelude::v1::test]
fn goal_pill_clears_after_applied_result_consumes_draft_and_increments_version() {
    use matou_native_runtime::protocol::{
        ComposerUpdate, ConversationDraft, GoalPhase, OperationOutcome,
    };
    let mut h = Harness::new("run goal task");
    h.update(|v, _, cx| {
        v.receive_composer(goal_menu(2, false, GoalPhase::None), cx);
        v.select_goal_draft(cx);
        assert!(matches!(
            v.composer.mode_pill(),
            Some(ModePill::Intent(DraftIntent::GoalDraft))
        ));
    });
    h.visual.simulate_keystrokes("enter");
    let Some(ComposerRequest::Submit(op)) = h.requests.lock().unwrap().pop() else {
        panic!("goal did not bind");
    };
    let receipt = op.receipt("");
    let consumed_version = op.version + 1;
    h.update(|v, _, cx| {
        v.composer_bound(op.op_id, true, cx);
        v.composer_submitted(Some(op.clone()));
        v.input.authority = Some(ConversationDraft {
            generation: op.generation.clone(),
            version: consumed_version,
            text: String::new(),
            view: Default::default(),
        });
        v.receive_composer(
            ComposerUpdate::Result {
                receipt,
                op_id: op.op_id,
                outcome: OperationOutcome::Applied,
            },
            cx,
        );
        assert!(
            v.composer.selected.is_none() && v.composer.mode_pill().is_none(),
            "goal draft pill must clear once the submitted goal consumes the draft"
        );
        assert!(
            v.composer_cost(cx).is_none(),
            "pre-submit goal cost banner must clear after goal submission succeeds"
        );
    });
}

#[::core::prelude::v1::test]
fn codex_review_sandbox_tooltip_wraps_within_bubble() {
    use matou_native_runtime::protocol::{ComposerUpdate, ReviewAccess};
    use std::time::Duration;

    let mut h = Harness::new("");
    let mut review_row_index = None;
    h.update(|v, w, cx| {
        v.strip_locale = InterfaceLocale::Chinese;
        let mut menu = codex_menu(2, false, "a", "low");
        if let ComposerUpdate::Catalog {
            review_scope,
            compact,
            files,
            references,
            ..
        } = &mut menu
        {
            *review_scope = Some(ReviewAccess::SandboxUnavailable);
            *compact = true;
            *files = true;
            *references = true;
        }
        v.receive_composer(menu, cx);
        v.browse(w, cx);
        let rows = v.composer.rows("", cx);
        review_row_index = rows
            .iter()
            .position(|&i| v.composer.entry(i).id == "codex-review");
    });
    let review_row_index =
        review_row_index.expect("codex-review row must be present in browse menu");
    h.visual.update(|w, cx| w.draw(cx).clear());
    let row_selector: &'static str =
        Box::leak(format!("composer-row-{review_row_index}").into_boxed_str());
    let row_bounds = h
        .visual
        .debug_bounds(row_selector)
        .expect("codex-review row bounds");
    let center = row_bounds.center();

    h.visual.simulate_mouse_move(center, None, Modifiers::none());
    h.visual.executor().advance_clock(Duration::from_millis(700));
    h.visual.update(|w, cx| w.draw(cx).clear());
    let bubble = h
        .visual
        .debug_bounds("wrapped-tooltip-bubble")
        .expect("wrapped tooltip bubble should render on hover");
    let text = h
        .visual
        .debug_bounds("wrapped-tooltip-text")
        .expect("wrapped tooltip text should render inside bubble");
    assert!(
        bubble.size.width <= px(231.),
        "tooltip bubble width {:?} should stay within max_w(230px)",
        bubble.size.width
    );
    assert!(
        text.right() <= bubble.right() + px(0.5),
        "tooltip text right {:?} must not overflow bubble right {:?}",
        text.right(),
        bubble.right()
    );
    assert!(
        text.size.height > px(24.),
        "long Chinese sandbox hint should wrap to multiple lines, got height {:?}",
        text.size.height
    );
}

#[::core::prelude::v1::test]
fn codex_review_sandbox_tooltip_cancels_on_menu_scroll() {
    use matou_native_runtime::protocol::{ComposerUpdate, ReviewAccess};
    use std::time::Duration;

    let mut h = Harness::new("");
    let mut review_row_index = None;
    h.update(|v, w, cx| {
        v.strip_locale = InterfaceLocale::Chinese;
        let mut menu = codex_menu(2, false, "a", "low");
        if let ComposerUpdate::Catalog {
            review_scope,
            compact,
            files,
            references,
            ..
        } = &mut menu
        {
            *review_scope = Some(ReviewAccess::SandboxUnavailable);
            *compact = true;
            *files = true;
            *references = true;
        }
        v.receive_composer(menu, cx);
        v.browse(w, cx);
        let rows = v.composer.rows("", cx);
        review_row_index = rows
            .iter()
            .position(|&i| v.composer.entry(i).id == "codex-review");
    });
    let review_row_index =
        review_row_index.expect("codex-review row must be present in browse menu");
    h.visual.update(|w, cx| w.draw(cx).clear());
    let row_selector: &'static str =
        Box::leak(format!("composer-row-{review_row_index}").into_boxed_str());
    let center = h
        .visual
        .debug_bounds(row_selector)
        .expect("codex-review row bounds")
        .center();

    // Hovering then scrolling before TOOLTIP_SHOW_DELAY elapses must cancel the pending
    // tooltip so it never appears orphaned over whichever row scrolls under the cursor.
    h.visual.simulate_mouse_move(center, None, Modifiers::none());
    h.visual.simulate_event(ScrollWheelEvent {
        position: center,
        delta: ScrollDelta::Pixels(point(px(0.), px(-240.))),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
    });
    h.visual.update(|w, cx| {
        w.draw(cx).clear();
        w.draw(cx).clear();
    });
    h.visual.executor().advance_clock(Duration::from_millis(700));
    h.visual.update(|w, cx| {
        w.draw(cx).clear();
        w.draw(cx).clear();
    });
    h.update(|v, _, _| {
        assert!(
            v.composer.menu_scroll_epoch > 0,
            "scrolling the + menu must advance menu_scroll_epoch"
        );
    });
    assert!(
        h.visual.debug_bounds("wrapped-tooltip-bubble").is_none(),
        "scrolling the + menu must cancel pending disabled-row tooltip so it never orphans over another row"
    );
}

#[::core::prelude::v1::test]
fn scheme_c_attachment_file_tile_opens_in_right_drawer_and_mixed_batch_flushes_refs() {
    use matou_native_runtime::protocol::{ComposerUpdate, MaterialEdit, MaterialRow, MaterialView};

    let root = tempfile::tempdir().unwrap();
    let md_path = root.path().join("设计说明.md");
    std::fs::write(&md_path, "# 方案 C 附件\n\n点击文件块打开右侧抽屉。\n").unwrap();
    let img_path = root.path().join("sample.png");
    let mut png = std::io::Cursor::new(Vec::new());
    ::image::DynamicImage::new_rgb8(4, 4)
        .write_to(&mut png, ::image::ImageFormat::Png)
        .unwrap();
    std::fs::write(&img_path, png.into_inner()).unwrap();

    let mut h = Harness::new("draft");
    h.update(|v, _, cx| {
        v.strip_locale = InterfaceLocale::Chinese;
        v.agent_directory = Some(root.path().to_string_lossy().into_owned());
        v.composer.material_pending = Some(42);
        v.receive_composer(
            ComposerUpdate::Materials(MaterialView {
                request_id: 42,
                scope: 7,
                version: 1,
                generation: "g".into(),
                older: false,
                newer: false,
                choices: vec![],
                rows: vec![MaterialRow {
                    id: "ref-1".into(),
                    name: md_path.display().to_string(),
                    kind: "文件路径".into(),
                    count: 1,
                    bytes: 42,
                    text: Some(format!("仅引用路径：\"{}\"", md_path.display())),
                    image_id: None,
                }],
                preview: false,
                blocked: false,
                destination: "Codex · 工作账号".into(),
            }),
            cx,
        );
    });
    h.cx.run_until_parked();
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(
        h.visual.debug_bounds("material-tile-0").is_some(),
        "Scheme C file attachment tile must render"
    );
    assert!(
        h.visual.debug_bounds("material-0-移除").is_some(),
        "Scheme C tile must expose floating remove badge"
    );

    // Clicking the non-image file tile opens it directly in the right Files drawer.
    h.click("material-tile-0");
    h.cx.run_until_parked();
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(
        h.visual.debug_bounds("project-preview").is_some(),
        "clicking a non-image attachment tile must open the file in the right Files drawer"
    );

    // Mixed batch (image + markdown file) prepares images first, then flushes queued references once confirmed.
    h.update(|v, _, cx| {
        let catalog = v.composer.catalog.as_mut().unwrap();
        catalog.references = true;
        catalog.entries.push(entry("file", "local", Kind::File));
        catalog
            .entries
            .push(entry("project-file", "local", Kind::File));
        let intent = crate::conversation_materials::MaterialTray::drop_files(&[
            img_path.clone(),
            md_path.clone(),
        ])
        .expect("mixed drop produces Intent::Mixed");
        assert!(matches!(
            intent,
            crate::conversation_materials::Intent::Mixed { .. }
        ));
        v.prepare_material_intent(intent, cx);
    });
    h.cx.run_until_parked();
    let img_req_id = {
        let mut reqs = h.requests.lock().unwrap();
        let req = match reqs.pop() {
            Some(ComposerRequest::EditMaterial(r)) => r,
            other => panic!("expected image Preview request, got {other:?}"),
        };
        assert!(matches!(req.edit, MaterialEdit::Preview(_)));
        req.request_id
    };

    // Confirming the image batch triggers the queued ReferenceFiles request automatically.
    h.update(|v, _, cx| {
        v.receive_composer(
            ComposerUpdate::Materials(MaterialView {
                request_id: img_req_id,
                scope: 7,
                version: 1,
                generation: "g".into(),
                older: false,
                newer: false,
                choices: vec![],
                rows: vec![MaterialRow {
                    id: "img-1".into(),
                    name: "sample.png".into(),
                    kind: "image/png".into(),
                    count: 1,
                    bytes: 64,
                    text: None,
                    image_id: Some("img-1".into()),
                }],
                preview: false,
                blocked: false,
                destination: "Codex".into(),
            }),
            cx,
        );
    });
    h.cx.run_until_parked();
    let ref_req = h.requests.lock().unwrap().pop();
    assert!(
        matches!(
            ref_req,
            Some(ComposerRequest::EditMaterial(r))
                if matches!(&r.edit, MaterialEdit::ReferenceFiles { paths, .. } if paths == &[md_path.clone()])
        ),
        "queued non-image references must automatically flush after image batch settles"
    );
}

#[::core::prelude::v1::test]
fn pasting_image_on_non_image_card_consumes_shortcut_and_surfaces_feedback() {
    let mut png = std::io::Cursor::new(Vec::new());
    ::image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut png, ::image::ImageFormat::Png)
        .unwrap();
    let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, png.into_inner());

    let mut h = Harness::new("draft");
    h.cx.write_to_clipboard(gpui::ClipboardItem::new_image(&image));
    h.update(|v, w, cx| {
        v.strip_locale = InterfaceLocale::Chinese;
        // Remove the image-upload file entry so images_enabled() == false.
        v.composer
            .catalog
            .as_mut()
            .unwrap()
            .entries
            .retain(|e| e.kind != crate::conversation_view::composer::Kind::File);
        let event = KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers::secondary_key(),
                key: "v".into(),
                key_char: None,
            },
            is_held: false,
        };
        let handled = v.paste_material_image(&event, w, cx);
        assert!(handled, "Cmd+V with clipboard image must be consumed");
        assert!(
            v.composer
                .feedback
                .as_deref()
                .is_some_and(|msg| msg.contains("不支持发送图片")),
            "non-image card must surface clear feedback instead of failing silently"
        );
    });
}

#[::core::prelude::v1::test]
fn hud_scheme_b_context_ring_and_popover_dispatch_handoff() {
    use crate::conversation_view::AgentCardAction;
    use std::{cell::RefCell, rc::Rc};
    let mut h = Harness::new("draft");
    let emitted = Rc::new(RefCell::new(Vec::<AgentCardAction>::new()));
    let sink = emitted.clone();
    h.update(|v, _, cx| {
        v.strip_locale = InterfaceLocale::Chinese;
        v.composer.card = Some("card-1".into());
        v.agent_card_action = Some(Rc::new(move |action, _, _| {
            sink.borrow_mut().push(action);
        }));
        v.set_card_hud(
            crate::conversation_view::CardContextHud {
                percent: Some(72.0),
                used_tokens: Some(144_000),
                window_size: Some(200_000),
                project_instructions_name: Some("AGENTS.md".into()),
            },
            cx,
        );
    });
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(
        h.visual.debug_bounds("composer-context-ring").is_some(),
        "context ring must render in composer bottom bar"
    );
    assert!(
        h.visual.debug_bounds("composer-context-popover").is_none(),
        "context popover must stay closed before click"
    );
    h.click("composer-context-ring");
    h.visual.update(|w, cx| w.draw(cx).clear());
    assert!(
        h.visual.debug_bounds("composer-context-popover").is_some(),
        "clicking context ring must open compact popover"
    );
    assert!(
        h.visual.debug_bounds("composer-context-handoff").is_some(),
        "context popover must include handoff quick action"
    );
    h.click("composer-context-handoff");
    h.cx.run_until_parked();
    h.update(|v, _, cx| {
        assert!(
            !v.context_popover_open,
            "clicking handoff must close context popover"
        );
        assert!(
            v.composer_context_popover(cx).is_none(),
            "closed context popover must not render"
        );
    });
    assert_eq!(
        *emitted.borrow(),
        vec![AgentCardAction::Handoff],
        "context popover handoff must dispatch AgentCardAction::Handoff"
    );
}

#[::core::prelude::v1::test]
fn hud_scheme_b_plus_menu_exposes_handoff_and_conditional_instructions() {
    use crate::conversation_view::AgentCardAction;
    use std::{cell::RefCell, rc::Rc};
    let mut h = Harness::new("");
    let emitted = Rc::new(RefCell::new(Vec::<AgentCardAction>::new()));
    let sink = emitted.clone();
    h.update(|v, w, cx| {
        v.strip_locale = InterfaceLocale::Chinese;
        v.composer.card = Some("card-1".into());
        if let Some(catalog) = v.composer.catalog.as_mut() {
            continuation::add_card_actions(&mut catalog.entries, v.strip_locale);
        }
        v.agent_card_action = Some(Rc::new(move |action, _, _| {
            sink.borrow_mut().push(action);
        }));
        v.browse(w, cx);
        let rows = v.composer.rows("", cx);
        let natives: Vec<String> = rows
            .iter()
            .map(|&i| v.composer.entry(i).native.clone())
            .collect();
        assert!(
            natives.iter().any(|n| n == "handoff"),
            "plus menu must include handoff for agent cards: {natives:?}"
        );
        assert!(
            !natives.iter().any(|n| n == "instructions"),
            "plus menu must hide instructions when none discovered: {natives:?}"
        );
        v.set_card_hud(
            crate::conversation_view::CardContextHud {
                percent: Some(45.0),
                used_tokens: None,
                window_size: None,
                project_instructions_name: Some("AGENTS.md".into()),
            },
            cx,
        );
        let rows_with_inst = v.composer.rows("", cx);
        let natives_with_inst: Vec<String> = rows_with_inst
            .iter()
            .map(|&i| v.composer.entry(i).native.clone())
            .collect();
        assert!(
            natives_with_inst.iter().any(|n| n == "instructions"),
            "plus menu must show instructions once filename is available: {natives_with_inst:?}"
        );
        v.open_card_action("instructions", w, cx);
        v.open_card_action("handoff", w, cx);
    });
    assert_eq!(
        *emitted.borrow(),
        vec![
            AgentCardAction::ProjectInstructions,
            AgentCardAction::Handoff
        ]
    );
}

#[::core::prelude::v1::test]
fn antigravity_permission_menu_exposes_all_five_modes_and_star_default() {
    use matou_native_runtime::protocol::{AgMode, ComposerUpdate, PermissionFact};
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::for_provider("unsent", ProviderId::Antigravity);
    h.update(|v, _, cx| {
        v.data_root = Some(dir.path().to_path_buf());
        v.strip_locale = matou_native_core::sessions::InterfaceLocale::Chinese;
        let mut menu = setting_menu(ProviderId::Antigravity, 2, false, "gemini-4-neon", "high");
        let ComposerUpdate::Catalog { permission, .. } = &mut menu else {
            unreachable!()
        };
        *permission = Some(PermissionFact::Antigravity(AgMode::Default));
        v.receive_composer(menu, cx);
    });
    h.click("composer-current-permission");
    h.update(|v, _, cx| {
        let entries = &v.composer.catalog.as_ref().unwrap().entries;
        let rows = v.composer.rows("", cx);
        let versions: Vec<&str> = rows.iter().map(|&i| entries[i].version.as_str()).collect();
        assert_eq!(
            versions,
            vec!["default", "accept-edits", "plan", "auto", "bypassPermissions"]
        );
        let labels: Vec<&str> = rows
            .iter()
            .map(|&i| {
                if entries[i].id == "permission" {
                    entries[i].detail.as_str()
                } else {
                    entries[i].label.as_str()
                }
            })
            .collect();
        assert_eq!(
            labels,
            vec![
                "默认审批",
                "自动接受编辑",
                "计划模式",
                "自动审批",
                "跳过权限检查"
            ]
        );
    });
    for star in [
        "composer-perm-star-0",
        "composer-perm-star-1",
        "composer-perm-star-2",
        "composer-perm-star-3",
        "composer-perm-star-4",
    ] {
        assert!(
            h.visual.debug_bounds(star).is_some(),
            "Antigravity permission row must render star default toggle: {star}"
        );
    }
    // Clicking bypassPermissions must open a safety confirmation dialog before binding.
    h.click("composer-row-4");
    h.update(|v, _, cx| {
        assert!(
            matches!(v.composer.menu, Some(Menu::Confirm(_))),
            "bypassPermissions must require safety confirmation"
        );
        assert_eq!(v.input.draft.read(cx).text, "unsent");
    });
    // Scheme A renders horizontal confirm buttons with debug selectors and supports Left/Right keys.
    assert!(
        h.visual.debug_bounds("composer-confirm-0").is_some()
            && h.visual.debug_bounds("composer-confirm-1").is_some(),
        "Scheme A confirmation card must render horizontal cancel/confirm buttons"
    );
    h.visual.simulate_keystrokes("right enter");
    let requests = h.requests.lock().unwrap();
    assert!(
        requests.iter().any(|req| matches!(
            req,
            ComposerRequest::Submit(op)
                if op.binding.key.id == "permission-value"
                    && op.binding.key.version == "bypassPermissions"
                    && op.binding.follow_up
        )),
        "confirming bypassPermissions must bind permission-value=bypassPermissions with follow_up: {requests:?}"
    );
}
