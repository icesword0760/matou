//! Headless desktop acceptance. The catalog and receipts below are synthetic.
use super::*;
use matou_native_runtime::conversation::{
    ApprovalDecision, ApprovalOption, ApprovalOptionKind, ConversationEvent, EventEnvelope,
    EventMeta, WorkerCommand,
};
use std::time::Instant;

const PROVIDERS: [ProviderId; 4] = [
    ProviderId::Claude,
    ProviderId::Codex,
    ProviderId::Antigravity,
    ProviderId::Dsh,
];

struct Board(Vec<Entity<ConversationView>>, f32, f32);
impl Render for Board {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().flex().children(self.0.iter().map(|view| {
            div()
                .w(px(self.1))
                .h(px(self.2))
                .debug_selector(|| "board-card".into())
                .flex_none()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(view.clone())
        }))
    }
}

#[derive(Default)]
struct Mail {
    requests: Mutex<Vec<ComposerRequest>>,
    actions: Mutex<Vec<ConversationAction>>,
    commands: Mutex<Vec<WorkerCommand>>,
}
impl Mail {
    fn quiet(&self) {
        assert!(self.requests.lock().unwrap().is_empty());
        assert!(self.commands.lock().unwrap().is_empty());
        assert!(
            self.actions
                .lock()
                .unwrap()
                .iter()
                .all(|a| matches!(a, ConversationAction::EditDraft { .. }))
        );
    }
}

fn catalog(i: usize, skills: usize) -> ComposerSnapshot {
    let mut s = snapshot(PROVIDERS[i], 1);
    s.scope += i as u64;
    s.references = true;
    s.control.model = Some("example-model-with-a-long-name".into());
    s.control.permission = Some("workspace write".into());
    s.entries
        .push(entry("permission", "local", Kind::Permission));
    s.entries.push(entry("model-value", "mock", Kind::Model));
    s.entries
        .extend(["project", "personal"].map(|source| entry("check", source, Kind::Skill)));
    s.entries
        .extend((0..skills).map(|n| entry(&format!("skill{n:04}"), "project", Kind::Skill)));
    s
}

struct Desk {
    ui: VisualTestContext,
    cards: Vec<Entity<ConversationView>>,
    mail: Vec<Arc<Mail>>,
    width: f32,
}
impl Desk {
    fn new(width: f32, theme: AppTheme, locale: InterfaceLocale, skills: usize) -> Self {
        Self::at_height(width, 480., theme, locale, skills)
    }
    fn at_height(
        width: f32,
        height: f32,
        theme: AppTheme,
        locale: InterfaceLocale,
        skills: usize,
    ) -> Self {
        Self::board(width, height, theme, locale, skills, &PROVIDERS, |_| {})
    }
    fn board(
        width: f32, height: f32, theme: AppTheme, locale: InterfaceLocale, skills: usize,
        providers: &[ProviderId], setup: impl Fn(&mut ComposerSnapshot),
    ) -> Self {
        let mut app = TestAppContext::single();
        let mail: Vec<_> = providers
            .iter()
            .map(|_| Arc::new(Mail::default()))
            .collect();
        let mut cards = vec![];
        let host = app.add_window(|_, cx| {
            for (i, m) in mail.iter().enumerate() {
                cards.push(cx.new(|cx| {
                    let mut v = ConversationView::new(resolve_builtin_skin(theme, 0), cx);
                    v.strip_locale = locale;
                    v.configure_provider(Some(
                        ProviderProfile::for_provider(providers[i]).unwrap(),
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
                    let log = m.clone();
                    v.composer.request = Some(Arc::new(move |r| {
                        log.requests.lock().unwrap().push(r);
                        true
                    }));
                    let log = m.clone();
                    v.send_action = Some(Arc::new(move |a| {
                        if matches!(a, ConversationAction::SetDraftView { .. }) { return true; }
                        log.actions.lock().unwrap().push(a);
                        true
                    }));
                    let log = m.clone();
                    v.send_command = Some(Arc::new(move |a| {
                        log.commands.lock().unwrap().push(a);
                        true
                    }));
                    let mut snapshot = catalog(i, skills);
                    snapshot.provider = providers[i];
                    setup(&mut snapshot);
                    v.install_composer(snapshot, cx);
                    v.handle_runtime_update(
                        ConversationUpdate::Draft(ConversationDraft {
                            view: Default::default(),
                            generation: format!("draft-{i}"),
                            version: 1,
                            text: String::new(),
                        }),
                        cx,
                    );
                    v
                }));
            }
            Board(cards.clone(), width, height)
        });
        let ui = VisualTestContext::from_window(host.into(), &app);
        ui.simulate_resize(size(px(width * providers.len() as f32), px(height)));
        let mut desk = Self {
            ui,
            cards,
            mail,
            width,
        };
        desk.draw();
        desk.draw();
        desk
    }
    fn draw(&mut self) {
        self.ui.update(|w, cx| w.draw(cx).clear());
    }
    fn card<T>(
        &mut self,
        i: usize,
        f: impl FnOnce(&mut ConversationView, &mut Window, &mut Context<ConversationView>) -> T,
    ) -> T {
        self.ui
            .update(|w, cx| self.cards[i].update(cx, |v, cx| f(v, w, cx)))
    }
    fn bounds(&mut self, id: &'static str) -> Bounds<Pixels> {
        self.ui
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"))
    }
    // Identical empty cards share selectors. Translate the control's measured
    // in-card x, then assert the receiving card independently of the selector.
    fn hit(&mut self, i: usize, id: &'static str) {
        let mut p = self.bounds(id).center();
        if id == "composer-all-skills" && !self.bounds("composer-menu").contains(&p) {
            let menu = self.bounds("composer-menu");
            self.wheel(menu.center(), -900.);
            p = self.bounds(id).center();
            assert!(menu.contains(&p), "link inaccessible after scrolling");
        }
        p.x = px(f32::from(p.x) % self.width + self.width * i as f32);
        if id == "composer-all-skills" {
            println!(
                "all-skills click {p:?}, menu={:?} link={:?}",
                self.bounds("composer-menu"),
                self.bounds(id)
            );
        }
        self.ui.simulate_mouse_move(p, None, Modifiers::none());
        self.ui.simulate_click(p, Modifiers::none());
        self.draw();
    }
    fn keys(&mut self, keys: &str) {
        self.ui.simulate_keystrokes(keys);
        self.draw();
    }
    fn wheel(&mut self, p: Point<Pixels>, y: f32) {
        self.ui.simulate_mouse_move(p, None, Modifiers::none());
        self.wheel_in_place(p, y);
    }
    fn wheel_in_place(&mut self, p: Point<Pixels>, y: f32) {
        self.ui.simulate_event(ScrollWheelEvent {
            position: p,
            delta: ScrollDelta::Pixels(point(px(0.), px(y))),
            ..Default::default()
        });
        self.draw();
    }
    fn edit(&mut self, i: usize, text: &str) {
        self.card(i, |v, w, cx| {
            assert!(v.input.focus.is_focused(w));
            v.input
                .draft
                .update(cx, |e, cx| e.replace_text_in_range(None, text, w, cx));
        });
        self.draw();
    }
    fn ack(&mut self, i: usize) {
        loop {
            let next = self.mail[i].actions.lock().unwrap().pop();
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
                panic!("unexpected action")
            };
            self.card(i, |v, _, cx| {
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
        self.draw();
    }
    fn text(&mut self, i: usize) -> String {
        self.card(i, |v, _, cx| v.input.draft.read(cx).text.to_string())
    }
    fn event(&mut self, i: usize, sequence: u64, event: ConversationEvent) {
        self.card(i, |v, _, cx| {
            v.apply(
                EventEnvelope {
                    meta: EventMeta {
                        provider: PROVIDERS[i],
                        card_id: format!("card-{i}"),
                        session_id: format!("session-{i}"),
                        generation: 1,
                        sequence,
                    },
                    event,
                },
                cx,
            )
        });
    }
    fn output(&mut self, i: usize, seq: u64) {
        self.event(
            i,
            seq,
            ConversationEvent::MessageDelta {
                turn_id: "t".into(),
                item_id: seq.to_string(),
                text: format!("{seq} 这是一条模拟输出，检查窄卡换行和滚动位置。").repeat(3),
            },
        )
    }
}

#[::core::prelude::v1::test]
fn last_skill_after_keyboard_wrap() {
    check_wrap(952.);
}
#[::core::prelude::v1::test]
fn short_page_wrap() {
    check_wrap(480.);
}
fn check_wrap(height: f32) {
    let mut d = Desk::at_height(300., height, AppTheme::Light, InterfaceLocale::Chinese, 40);
    println!(
        "height={height} viewport={:?}",
        d.card(3, |v, _, _| v.list.viewport_bounds())
    );
    d.hit(3, "composer-plus");
    d.hit(3, "composer-all-skills");
    d.card(3, |v, w, _| {
        println!(
            "skills={} draft_focus={}",
            matches!(v.composer.menu, Some(Menu::Skills(_))),
            v.input.focus.is_focused(w)
        )
    });
    d.keys("up");
    d.draw();
    d.card(3, |v, _, _| {
        println!(
            "active={} scroll={:?}",
            v.composer.active,
            v.composer.scroll.offset()
        )
    });
    d.card(3, |v, _, _| assert_eq!(v.composer.active, 41));
    let menu = d.bounds("composer-menu");
    let last = d.bounds("composer-row-41");
    println!("wrap menu={menu:?} last={last:?}");
    assert!(menu.contains(&last.center()));
    d.hit(3, "composer-row-41");
    d.card(3, |v, _, _| {
        assert_eq!(v.composer.selected.as_ref().unwrap().key.id, "skill0039")
    });
    d.mail[3].quiet();
    println!("verified last click skill0039");
    assert!(
        last.top() >= menu.top().max(px(0.)) && last.bottom() <= menu.bottom().min(px(height)),
        "Up from first must reveal last"
    );
}

#[::core::prelude::v1::test]
fn focus_undo_preedit_and_switch() {
    let mut d = Desk::new(360., AppTheme::Dark, InterfaceLocale::English, 12);
    for i in 0..4 {
        d.hit(i, "conversation-draft-area");
        let plain = format!("{i} a@b /usr/bin ./src C:\\work\n```\n/compact\n```");
        d.card(i, |v, w, cx| {
            assert!(v.input.focus.is_focused(w));
            v.input.draft.update(cx, |e, cx| e.paste_text(&plain, cx));
        });
        d.ack(i);
        assert_eq!(d.text(i), plain);
        d.card(i, |v, _, _| assert!(v.composer.menu.is_none()));
        // The editor takes Cmd on macOS and Ctrl elsewhere. `secondary`
        // resolves to the same key on each platform.
        d.keys("secondary-z");
        d.ack(i);
        assert_eq!(d.text(i), "");
        d.edit(i, "/");
        d.ack(i);
        d.card(i, |v, w, cx| {
            assert!(matches!(v.composer.menu, Some(Menu::Token(_))));
            v.input.draft.update(cx, |e, cx| {
                e.replace_and_mark_text_in_range(None, "zhong", None, w, cx)
            });
        });
        d.draw();
        d.keys("enter");
        d.card(i, |v, w, cx| {
            assert!(v.composer.selected.is_none());
            assert!(v.input.composing(cx));
            v.input
                .draft
                .update(cx, |e, cx| e.replace_text_in_range(None, "中", w, cx));
        });
        d.ack(i);
        d.keys("escape left");
        let before = d.card(i, |v, _, cx| v.input.draft.read(cx).composer_cursor());
        assert_eq!(before, Some(1));
        d.hit(i, "composer-plus");
        d.keys("escape");
        d.card(i, |v, w, cx| {
            assert!(v.input.focus.is_focused(w));
            assert_eq!(v.input.draft.read(cx).composer_cursor(), before);
        });
        d.hit(i, "composer-plus");
        d.hit((i + 1) % 4, "conversation-draft-area");
        d.card(i, |v, w, _| {
            assert!(!v.input.focus.is_focused(w) && v.composer.menu.is_none())
        });
        assert_eq!(d.text(i), "/中");
        println!(
            "focus {:?} paste undo preedit cursor={before:?} switch",
            PROVIDERS[i]
        );
    }
    for i in 0..4 {
        assert_eq!(d.text(i), "/中");
        d.mail[i].quiet();
    }
}

#[::core::prelude::v1::test]
fn homonyms_and_reference() {
    let mut d = Desk::new(360., AppTheme::Light, InterfaceLocale::Chinese, 12);
    for i in 0..4 {
        d.hit(i, "conversation-draft-area");
        d.keys(if i == 1 { "$ c h e c k" } else { "/ c h e c k" });
        d.ack(i);
        d.keys("enter");
        d.card(i, |v, _, _| {
            assert!(v.composer.selected.is_none() && v.composer.feedback.is_some());
        });
        d.keys("down tab");
        d.card(i, |v, _, _| {
            assert_eq!(v.composer.selected.as_ref().unwrap().key.source, "personal")
        });
        d.mail[i].quiet();
        println!(
            "homonym {:?} ambiguous blocked, chose personal",
            PROVIDERS[i]
        );
    }
    let mut d = Desk::new(360., AppTheme::Dark, InterfaceLocale::English, 12);
    d.hit(1, "conversation-draft-area");
    d.edit(1, "@");
    d.ack(1);
    let Some(ComposerRequest::Material(Material::Search(s))) =
        d.mail[1].requests.lock().unwrap().pop()
    else {
        panic!("no search")
    };
    d.card(1, |v, _, cx| {
        v.composer_results(
            s.clone(),
            Status::Ready,
            vec![entry("sample.md", "path", Kind::Reference)],
            Default::default(),
            cx,
        )
    });
    d.draw();
    d.hit(1, "composer-row-0");
    assert!(matches!(d.mail[1].requests.lock().unwrap().as_slice(),
        [ComposerRequest::Material(Material::Select(search,k))] if search==&s && k.id=="sample.md"));
}

#[::core::prelude::v1::test]
fn command_routes() {
    for route in ["browse", "typed", "button"] {
        for name in ["model", "compact", "review"] {
            let mut d = Desk::new(360., AppTheme::Light, InterfaceLocale::English, 10);
            for i in 0..4 {
                if route == "browse" {
                    d.hit(i, "composer-plus");
                    d.hit(
                        i,
                        match name {
                            "compact" => "composer-row-0",
                            // Row 1 is the native permission command.
                            "model" => "composer-row-2",
                            _ => "composer-row-3",
                        },
                    );
                    if name == "review" {
                        d.keys("t a r g e t");
                        // Use draft is immediately before Remove and has no selector.
                        let remove = d.bounds("composer-remove");
                        d.ui.simulate_click(
                            point(remove.left() - px(18.), remove.center().y),
                            Modifiers::none(),
                        );
                        d.draw();
                        d.card(i, |v, _, _| {
                            assert!(v.composer.selected.as_ref().unwrap().use_body)
                        });
                        d.ack(i);
                    }
                    d.mail[i].quiet();
                    if name != "model" {
                        d.keys("enter");
                    }
                } else {
                    d.hit(i, "conversation-draft-area");
                    d.keys(match name {
                        "compact" => "/ c o m p a c t",
                        "model" => "/ m o d e l",
                        _ => "/ r e v i e w space t a r g e t",
                    });
                    d.ack(i);
                    d.keys("escape");
                    d.mail[i].quiet();
                    if route == "button" {
                        d.hit(i, "conversation-send");
                    } else {
                        d.keys("enter");
                    }
                }
                let text = d.text(i);
                println!("route {route} {name} {:?} draft={text:?}", PROVIDERS[i]);
                if name == "model" {
                    d.card(i, |v, _, _| {
                        assert!(matches!(v.composer.menu, Some(Menu::Models)))
                    });
                    d.keys("escape");
                    d.mail[i].quiet();
                } else {
                    let req = d.mail[i].requests.lock().unwrap();
                    let [ComposerRequest::Submit(op)] = req.as_slice() else {
                        panic!("no unique binding {req:?}")
                    };
                    assert_eq!(op.binding.key.id, name);
                    assert_eq!(op.binding.key.scope, 7 + i as u64);
                    assert_eq!(
                        &text[op.binding.args.clone()],
                        if name == "review" { "target" } else { "" }
                    );
                    assert!(d.mail[i].actions.lock().unwrap().is_empty());
                }
            }
        }
    }
}

#[::core::prelude::v1::test]
fn running_controls_fit_and_model_rows_receive_clicks() {
    for width in [300., 360., 442., 520., 952.] {
        for theme in [AppTheme::Dark, AppTheme::Light] {
            for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
                for provider in [ProviderId::Claude, ProviderId::Codex] {
                    let mut d = Desk::board(width, 480., theme, locale, 0, &[provider], |_| {});
                    let idle = d.bounds("conversation-input-card").size.height;
                    let dock = d.bounds("conversation-input").size.height;
                    let dual = provider == ProviderId::Codex;
                    let model = "example-model-with-a-very-long-name".repeat(4);
                    let warning = locale.text("设置失败，请检查权限", "Setting failed. Check permissions. ").repeat(8);
                    d.card(0, |v, _, cx| {
                        v.set_engine(EngineState::Ready {
                            idle: false, waiting: false, root_running: true, background_tasks: 0,
                        }, cx);
                        let c = v.composer.catalog.as_mut().unwrap();
                        c.dollar = dual;
                        c.control.expected_turn = Some("turn".into());
                        c.control.blocked = (!dual).then(|| "Guidance unavailable".into());
                        c.control.model = Some(model.clone());
                        c.control.permission = Some("workspace write ".repeat(6));
                        c.entries.iter_mut().find(|e| e.id == "model-value").unwrap().version = model.clone();
                        c.entries.push(entry("effort-value", "settings:request", Kind::Model));
                        v.composer.claude_turn = Some("turn".into());
                        v.composer.next_setting = None;
                        v.composer.feedback = Some(warning.clone());
                        assert_eq!(v.composer_message(None, true).as_ref(), Some(&warning));
                    });
                    d.draw();
                    assert!(d.bounds("conversation-input-notice").size.height <= px(24.));
                    d.hit(0, "composer-model-caret");
                    let menu = d.bounds("composer-menu");
                    let card = d.bounds("conversation-input-card");
                    let trigger = d.bounds("composer-current-model");
                    assert!((trigger.top() - menu.bottom() - px(8.)).abs() <= px(1.),
                        "model menu {menu:?} should follow its trigger {trigger:?}");
                    let row = d.bounds("composer-row-0");
                    let levels = d.bounds("composer-row-1");
                    assert!(row.bottom() <= levels.top() && menu.contains(&levels.center()));
                    assert!(menu.left() >= card.left() && menu.right() <= card.right(),
                        "width {width}: menu {menu:?} outside card {card:?}");
                    assert!(menu.top() >= px(0.) && menu.bottom() <= trigger.top());
                    assert!(menu.contains(&row.center()));
                    d.hit(0, "composer-row-0");
                    d.card(0, |v, _, _| assert!(matches!(v.composer.menu, Some(Menu::ModelList(None)))));
                    d.hit(0, "composer-row-0");
                    d.card(0, |v, _, _| {
                        assert!(v.composer.menu.is_none());
                        assert_eq!(v.model_label().unwrap(), format!("{} · {model}", locale.text("下轮生效", "Next turn")));
                    });
                    d.draw();
                    assert_eq!(d.bounds("conversation-input-card").size.height, idle);
                    // GPUI retains old debug bounds after an element disappears.
                    assert_eq!(d.bounds("conversation-input").size.height, dock);
                    d.card(0, |v, _, _| assert!(v.composer_message(None, true).is_none()));
                    let plus = d.bounds("composer-plus");
                    let permission = d.bounds("composer-current-permission");
                    let icon = d.bounds("composer-permission-icon");
                    let button = d.bounds("composer-current-model");
                    let compact = width < 952.;
                    let text = d.bounds(if compact { "composer-model-icon" } else { "composer-model-text" });
                    let caret = d.bounds("composer-model-caret");
                    let stop = d.bounds("conversation-stop");
                    let steer = d.ui.debug_bounds("conversation-steer");
                    println!("{width} {theme:?} {locale:?} {provider:?} card={card:?} plus={plus:?} permission={permission:?} icon={icon:?} model={button:?} text={text:?} caret={caret:?} stop={stop:?} steer={steer:?} menu={menu:?}");
                    assert!(plus.right() <= permission.left() && permission.right() <= button.left());
                    assert!(icon.left() >= permission.left() && icon.right() <= permission.right());
                    if let Some(label) = d.ui.debug_bounds("composer-permission-text") {
                        let arrow = d.bounds("composer-permission-caret");
                        assert!(icon.right() <= label.left() && label.right() <= arrow.left());
                        assert!(arrow.right() <= permission.right());
                    }
                    assert!(button.left() <= text.left() && text.right() <= caret.left());
                    assert!(text.size.width >= px(if compact { 16. } else { 65. }) && text.size.height <= px(20.));
                    assert!(caret.right() <= button.right() && button.right() <= stop.left());
                    assert_eq!(steer.is_some(), dual);
                    if let Some(send) = steer {
                        assert!(stop.right() <= send.left());
                    }
                    assert!(steer.unwrap_or(stop).right() <= card.right());
                    if !dual {
                        d.card(0, |v, _, cx| v.set_engine(EngineState::Ready {
                            idle: false, waiting: true, root_running: true, background_tasks: 0,
                        }, cx));
                        d.draw();
                        d.hit(0, "composer-current-model");
                        d.card(0, |v, _, _| assert!(v.composer.menu.is_none()));
                        d.bounds("conversation-input-notice");
                        d.card(0, |v, _, _| assert_eq!(v.composer.feedback.as_deref(),
                            Some(locale.text("先处理上方请求", "Respond to the request above first."))));
                    }
                }
            }
        }
    }
}

#[::core::prelude::v1::test]
fn read_only_permission_explains_without_opening() {
    for width in [300., 360., 442., 520., 952.] {
        for theme in [AppTheme::Dark, AppTheme::Light] {
            for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
                let mut d = Desk::board(width, 480., theme, locale, 0, &[ProviderId::Codex], |c| {
                    c.entries.retain(|e| e.kind != Kind::Permission);
                    c.control.permission = Some(locale.text("工作区内修改", "Workspace write").into());
                    c.control.permission_detail = Some(locale.text(
                        "仅可修改工作区内文件。当前会话不支持切换权限。",
                        "Edits are limited to the workspace. Permissions cannot be changed in this session.",
                    ).into());
                    c.control.model = Some("very-long-model ".repeat(10));
                });
                d.card(0, |v, w, cx| {
                    v.set_engine(EngineState::Ready {
                        idle: false, waiting: false, root_running: true, background_tasks: 0,
                    }, cx);
                    w.focus(&v.input.focus);
                });
                d.draw();
                d.hit(0, "composer-current-permission");
                d.mail[0].quiet();
                d.card(0, |v, w, _| {
                    assert!(v.composer.menu.is_none() && v.input.focus.is_focused(w));
                });
                assert!(d.ui.debug_bounds("composer-permission-caret").is_none());
                assert_eq!(d.ui.debug_bounds("composer-permission-text").is_some(), width >= 520.);
                let badge = d.bounds("composer-current-permission");
                let model = d.bounds("composer-current-model");
                assert!(badge.right() <= model.left());
                assert!(d.bounds(if width < 952. { "composer-model-icon" } else { "composer-model-text" }).left() >= model.left());
                assert!(d.bounds("composer-model-caret").right() <= model.right());
                assert!(model.right() <= d.bounds("conversation-stop").left());
                assert!(d.bounds("conversation-steer").right() <= d.bounds("conversation-input-card").right());
                for _ in 0..6 {
                    d.ui.update(|w, _| w.focus_next());
                    d.draw();
                    if d.ui.debug_bounds("composer-permission-detail").is_some() { break; }
                }
                let tip = d.bounds("composer-permission-detail");
                println!("read-only {width} {theme:?} {locale:?} badge={badge:?} model={model:?} detail={tip:?}");
                assert!(tip.left() >= px(0.) && tip.right() <= px(width) && tip.bottom() <= badge.top());
                d.mail[0].quiet();
            }
        }
    }
}

#[::core::prelude::v1::test]
fn layout_wheel_and_settings() {
    let mut failures = vec![];
    for width in [300., 360., 520., 952.] {
        for theme in [AppTheme::Dark, AppTheme::Light] {
            for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
                let mut d = Desk::new(width, theme, locale, 40);
                // The wide case is also exercised at an actual 952 x 480 viewport.
                if width == 952. {
                    d.ui.simulate_resize(size(px(952.), px(480.)));
                    d.draw();
                }
                for seq in 1..=60 {
                    d.output(0, seq);
                }
                d.draw();
                let viewport = d.card(0, |v, _, _| v.list.viewport_bounds());
                println!(
                    "viewport {viewport:?} input={:?}",
                    d.bounds("conversation-input-card")
                );
                assert_eq!(viewport.size.width, px(width));
                d.wheel(viewport.center(), 220.);
                let top = d.card(0, |v, _, _| {
                    println!(
                        "follow={} rows={} top={:?}",
                        v.follow_tail,
                        v.row_count(),
                        v.list.logical_scroll_top().item_ix
                    );
                    assert!(!v.follow_tail);
                    v.list.logical_scroll_top()
                });
                let mut controls = vec![];
                for id in [
                    "composer-plus",
                    "composer-current-permission",
                    "composer-current-model",
                    "conversation-send",
                ] {
                    let b = d.bounds(id);
                    let left = f32::from(b.left()) % width;
                    assert!(
                        left + f32::from(b.size.width) <= width
                            && b.bottom() <= px(480.)
                            && b.size.width > px(0.),
                        "{id} {b:?}"
                    );
                    controls.push((left, f32::from(b.size.width)));
                }
                println!(
                    "layout {width} {theme:?} {locale:?} plus/permission/model/send x,w={controls:?}"
                );
                assert!(controls.windows(2).all(|p| p[0].0 + p[0].1 <= p[1].0));
                assert_eq!(controls[3].1, 34.);
                assert!(d.ui.debug_bounds("conversation-command-menu").is_none());
                let placeholder = d.bounds("conversation-placeholder");
                assert!(placeholder.size.width <= px(width - 32.));
                d.hit(0, "composer-current-permission");
                assert!(
                    matches!(d.mail[0].requests.lock().unwrap().pop(),Some(ComposerRequest::Open(k)) if k.id=="permission")
                );
                d.hit(0, "composer-current-model");
                d.card(0, |v, _, _| {
                    assert!(matches!(v.composer.menu, Some(Menu::Models)))
                });
                d.keys("escape");
                d.hit(0, "composer-plus");
                d.hit(0, "composer-all-skills");
                let m = d.bounds("composer-menu");
                assert!(m.left() >= px(0.) && m.right() <= px(width));
                d.wheel(m.center(), -4000.);
                let end = d.bounds("composer-row-41");
                println!("menu={m:?} bottom={end:?} anchor={:?}", top.item_ix);
                if !(end.top() >= m.top().max(px(0.))
                    && end.bottom() <= m.bottom().min(px(480.))
                    && m.top() >= px(0.))
                {
                    failures.push((width, theme, locale, "clip"));
                }
                assert!(m.contains(&end.center()));
                d.hit(0, "composer-row-41");
                d.card(0, |v, w, _| {
                    assert_eq!(v.composer.selected.as_ref().unwrap().key.id, "skill0039");
                    assert!(v.input.focus.is_focused(w));
                });
                d.hit(0, "composer-remove");
                d.card(0, |v, _, _| {
                    let after = v.list.logical_scroll_top();
                    println!(
                        "hit skill0039 anchor after {:?} offset {:?}→{:?}",
                        after.item_ix, top.offset_in_item, after.offset_in_item
                    );
                    if (after.item_ix, after.offset_in_item) != (top.item_ix, top.offset_in_item) {
                        failures.push((width, theme, locale, "anchor"));
                    }
                });
                d.mail[0].quiet();
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[::core::prelude::v1::test]
fn approval_and_success_keep_the_original_click_target() {
    for width in [300., 360., 442., 520., 952.] {
        for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
            let mut d = Desk::board(width, 680., AppTheme::Light, locale, 0, &[ProviderId::Claude], |_| {});
            d.event(0, 1, ConversationEvent::ApprovalRequested {
                request_id: "pending".into(),
                tool_id: None,
                tool: "Bash".into(),
                input: serde_json::json!({"command":"echo ok"}),
                options: [
                    ("once", "允许一次", ApprovalOptionKind::Allow),
                    ("session", "为此资源保存允许规则", ApprovalOptionKind::Allow),
                    ("deny", "拒绝", ApprovalOptionKind::Deny),
                    ("cancel", "取消", ApprovalOptionKind::Cancel),
                ].into_iter().map(|(id, label, kind)| ApprovalOption {
                    id: id.into(), label: label.into(), kind,
                }).collect(),
                supports_updated_input: false,
            });
            d.card(0, |v, _, cx| {
                v.usage = Some(crate::conversation_input::Usage::Tokens(13_900, 0));
                v.set_engine(EngineState::Ready {
                    idle: false, waiting: true, root_running: true, background_tasks: 0,
                }, cx);
            });
            d.draw();
            let positions = |d: &mut Desk| [
                d.bounds("conversation-request-option-0"),
                d.bounds("conversation-input-card"),
                d.bounds("conversation-usage-pill"),
            ];
            let before = positions(&mut d);
            let original = before[0].center();
            d.card(0, |v, _, _| {
                v.composer.feedback = Some(locale.text("本会话设置已生效，下轮使用",
                    "Setting applied for this session’s next turn.").into());
            });
            d.draw();
            assert_eq!(before, positions(&mut d));
            d.card(0, |v, _, _| v.composer.feedback = None);
            d.draw();
            d.hit(0, "composer-current-model");
            let after = positions(&mut d);
            println!("approval-stable {width} {locale:?} before={before:?} after={after:?}");
            assert_eq!(before, after);
            d.card(0, |v, _, _| {
                assert!(v.composer.menu.is_none());
                assert_eq!(v.composer_message(None, false).as_deref(),
                    Some(locale.text("先处理上方请求", "Respond to the request above first.")));
                let error = locale.text("送达未确认", "Delivery unconfirmed");
                assert_eq!(v.composer_message(Some(error), false).as_deref(), Some(error));
            });
            let status = d.bounds("conversation-input-notice");
            assert!(status.top() >= before[1].bottom() && status.right() <= before[2].left());
            d.mail[0].quiet();
            d.ui.simulate_click(original, Modifiers::none());
            d.draw();
            assert!(matches!(d.mail[0].commands.lock().unwrap().as_slice(),
                [WorkerCommand::AnswerApproval { request_id, decision: ApprovalDecision::Allow { option_id, .. }, .. }]
                    if request_id == "pending" && option_id == "once"));
        }
    }
}

#[::core::prelude::v1::test]
fn approval_during_menu() {
    for width in [300., 360., 952.] {
        let mut d = Desk::new(width, AppTheme::Light, InterfaceLocale::Chinese, 80);
        d.hit(0, "conversation-draft-area");
        d.keys("k e e p");
        d.ack(0);
        d.hit(0, "composer-plus");
        d.keys("up enter");
        d.card(0, |v, _, _| {
            assert!(matches!(v.composer.menu, Some(Menu::Skills(_))))
        });
        d.event(
            0,
            1,
            ConversationEvent::ApprovalRequested {
                request_id: "pending".into(),
                tool_id: None,
                tool: "读取工作目录".into(),
                input: serde_json::json!({"path":"long-directory/".repeat(36)}),
                options: [
                    ("once", "仅一次", ApprovalOptionKind::Allow),
                    ("session", "本次会话允许", ApprovalOptionKind::Allow),
                    ("deny", "拒绝", ApprovalOptionKind::Deny),
                    ("cancel", "取消", ApprovalOptionKind::Cancel),
                ]
                .into_iter()
                .map(|(id, label, kind)| ApprovalOption {
                    id: id.into(),
                    label: label.into(),
                    kind,
                })
                .collect(),
                supports_updated_input: false,
            },
        );
        d.draw();
        d.hit(1, "conversation-draft-area");
        d.keys("b");
        d.hit(0, "composer-plus");
        d.card(0, |v, _, _| {
            assert!(v.composer.menu.is_none() && v.pinned_request.is_some())
        });
        assert_eq!(d.text(0), "keep");
        assert_eq!(d.text(1), "b");
        d.mail.iter().for_each(|m| m.quiet());
        let pinned = d.bounds("conversation-pinned-pending");
        d.wheel(pinned.center(), -2500.);
        let deny = d.bounds("conversation-request-option-2");
        println!("approval {width} pinned={pinned:?} deny={deny:?}");
        assert!(pinned.contains(&deny.center()) && deny.right() <= px(width));
        d.hit(0, "conversation-request-option-2");
        assert!(
            matches!(d.mail[0].commands.lock().unwrap().as_slice(),[WorkerCommand::AnswerApproval{request_id,decision:ApprovalDecision::Deny{..},meta}] if request_id=="pending" && meta.card_id=="card-0")
        );
        assert_eq!(d.text(0), "keep");
    }
}

#[::core::prelude::v1::test]
fn delayed_catalog() {
    let mut d = Desk::new(300., AppTheme::Dark, InterfaceLocale::English, 10);
    let mut times = vec![];
    for n in 0..30 {
        d.card(0, |v, _, cx| {
            let mut s = catalog(0, 0);
            s.entries.clear();
            s.revision = 2 + n;
            s.status = Status::Loading;
            v.install_composer(s, cx);
        });
        d.draw();
        let start = Instant::now();
        d.hit(0, "composer-plus");
        times.push(start.elapsed().as_micros());
        let m = d.bounds("composer-menu");
        assert!(m.size.height >= px(36.));
        assert!(matches!(
            d.mail[0].requests.lock().unwrap().pop(),
            Some(ComposerRequest::Refresh(7))
        ));
        d.keys("escape x");
        d.ack(0);
        assert_eq!(d.text(0), "x");
        d.keys("backspace");
        d.ack(0);
        d.hit(1, "conversation-draft-area");
        d.card(1, |v, w, _| assert!(v.input.focus.is_focused(w)));
        d.mail.iter().for_each(|m| m.quiet());
    }
    assert!(report("loading", times) <= 100_000);
}

fn report(name: &str, mut times: Vec<u128>) -> u128 {
    assert_eq!(times.len(), 30);
    println!("samples_us {name} {times:?}");
    times.sort_unstable();
    println!("p95_us {name} {}", times[28]);
    times[28]
}

#[::core::prelude::v1::test]
#[ignore = "isolated timing run only"]
fn loaded_frames() {
    // The single-line toolbar leaves room for a popup at 480. Exercise
    // the full-page picker in an explicitly short card as well.
    loaded_at(220.);
    loaded_at(480.);
}
#[::core::prelude::v1::test]
#[ignore = "isolated timing run only"]
fn loaded_popup() {
    loaded_at(952.);
}
fn loaded_at(height: f32) {
    let mut d = Desk::at_height(360., height, AppTheme::Dark, InterfaceLocale::Chinese, 1000);
    for i in 0..4 {
        for seq in 1..=500 {
            d.output(i, seq);
        }
        d.card(i, |v, _, _| assert_eq!(v.timeline().items().len(), 500));
    }
    d.draw();
    println!(
        "load viewport={:?}",
        d.card(0, |v, _, _| v.list.viewport_bounds())
    );
    assert_eq!(
        d.card(0, |v, _, _| v.list.viewport_bounds().size.height < px(104.)),
        height == 220.
    );
    let mut seq = 500;
    let mut open = vec![];
    let mut filter = vec![];
    let mut browse = vec![];
    for n in 0..31 {
        for (id, times) in [
            ("composer-plus", &mut browse),
            ("composer-all-skills", &mut open),
            ("9", &mut filter),
        ] {
            // Queue four batches of live events on the UI thread before each interaction.
            for _ in 0..4 {
                seq += 1;
                for i in 0..4 {
                    d.output(i, seq);
                }
            }
            let start = Instant::now();
            if id == "9" {
                d.keys("9");
            } else if id == "composer-all-skills" {
                d.keys("up enter");
            } else {
                d.hit(0, id);
            }
            let us = start.elapsed().as_micros();
            if n > 0 {
                times.push(us);
            }
            d.card(0, |v, _, cx| {
                let rows = v.composer.rows("", cx);
                assert_eq!(
                    rows.len(),
                    match id {
                        "9" => 271,
                        "composer-plus" => 4,
                        _ => 1002,
                    }
                );
                if id == "9" {
                    let Some(Menu::Skills(input)) = &v.composer.menu else {
                        panic!()
                    };
                    assert_eq!(input.read(cx).text, "9");
                }
            });
            let m = d.bounds("composer-menu");
            assert!(m.contains(&d.bounds("composer-row-0").center()));
        }
        d.keys("escape escape");
        d.card(0, |v, w, _| {
            assert!(v.composer.menu.is_none() && v.input.focus.is_focused(w))
        });
    }
    d.mail.iter().for_each(|m| m.quiet());
    let worst = [
        report("browse", browse),
        report("open", open),
        report("filter", filter),
    ];
    assert!(
        worst.iter().all(|t| *t <= 100_000),
        "100 ms budget exceeded {worst:?}"
    );
}

// Child geometry before clipping is read from the live scroll handle. The
// additional Page back button is not a selectable entry.
fn visible(
    d: &mut Desk,
    height: f32,
    label: &str,
    child: usize,
    active: usize,
) -> (Bounds<Pixels>, bool) {
    d.draw();
    let menu = d.card(0, |v, _, _| v.composer.scroll.bounds());
    let row = d.card(0, |v, _, _| {
        assert_eq!(v.composer.active, active);
        let scroll = &v.composer.scroll;
        let mut b = scroll.bounds_for_item(child).unwrap();
        b.origin = b.origin + scroll.offset();
        b
    });
    let full = row.size.height > px(0.)
        && row.top() >= menu.top().max(px(0.))
        && row.bottom() <= menu.bottom().min(px(height))
        && row.left() >= menu.left()
        && row.right() <= menu.right();
    println!(
        "{height} {label} active={active} child={child} y={:?}..{:?} panel={:?}..{:?} full={full}",
        row.top(),
        row.bottom(),
        menu.top(),
        menu.bottom()
    );
    (row, full)
}

#[::core::prelude::v1::test]
fn navigation_matrix() {
    let mut failures = vec![];
    for height in [952., 480., 220.] {
        let mut d = Desk::at_height(300., height, AppTheme::Light, InterfaceLocale::Chinese, 40);
        let page = height == 220.;
        let viewport = d.card(0, |v, _, _| v.list.viewport_bounds());
        assert_eq!(viewport.size.height < px(104.), page);
        d.hit(0, "composer-plus");
        let menu = d.bounds("composer-menu");
        let back = page.then(|| d.bounds("composer-back"));
        visible(&mut d, height, "group heading", 0, 0);
        if menu.top() < px(0.) {
            failures.push((height, "top clipping"));
        }
        // Browse has one command group heading, then four actions and All skills.
        for (keys, n) in [("up", 4), ("down", 0), ("down", 1), ("up", 0), ("up", 4)] {
            d.keys(keys);
            let (b, full) = visible(&mut d, height, "browse", 1 + n, n);
            if !full {
                failures.push((height, "browse"));
            }
            if n == 4 {
                assert_eq!(b, d.bounds("composer-all-skills"));
            }
        }
        let m = d.bounds("composer-menu");
        d.wheel(m.center(), -2000.);
        if let Some(back) = back {
            assert_eq!(d.bounds("composer-back"), back);
            assert!(menu.contains(&back.center()));
        }
        d.hit(0, "composer-all-skills");
        d.card(0, |v, _, _| {
            assert!(matches!(v.composer.menu, Some(Menu::Skills(_))))
        });
        visible(&mut d, height, "search field", 0, 0);
        visible(&mut d, height, "skills heading", 1, 0);
        for (keys, n) in [("up", 41), ("down", 0), ("down", 1), ("up", 0), ("up", 41)] {
            d.keys(keys);
            let (b, full) = visible(&mut d, height, "skills", 2 + n, n);
            if !full {
                failures.push((height, "skills"));
            }
            if n == 41 {
                assert_eq!(b, d.bounds("composer-row-41"));
            }
        }
        // A real pointer move takes the highlight. Keyboard navigation and
        // scrolling under that stationary pointer must not take it back.
        let parked = d.bounds("composer-row-40").center();
        d.ui.simulate_mouse_move(parked, None, Modifiers::none());
        d.card(0, |v, _, _| assert_eq!(v.composer.active, 40));
        d.keys("down");
        for y in [-3000., 3000., -3000.] {
            d.wheel_in_place(parked, y);
            let n = if y < 0. { 41 } else { 0 };
            let (_, full) = visible(&mut d, height, "wheel", 2 + n, 41);
            if !full {
                failures.push((height, "wheel"));
            }
        }
        d.hit(0, "composer-row-41");
        d.card(0, |v, _, _| {
            assert_eq!(v.composer.selected.as_ref().unwrap().key.id, "skill0039")
        });
        d.hit(0, "composer-remove");
        d.hit(0, "composer-plus");
        d.keys("up enter");
        d.keys("3 9");
        d.card(0, |v, _, cx| assert_eq!(v.composer.rows("", cx).len(), 1));
        let (_, full) = visible(&mut d, height, "search 39", 2, 0);
        if !full {
            failures.push((height, "search"));
        }
        d.keys("enter");
        d.card(0, |v, _, _| {
            assert_eq!(v.composer.selected.as_ref().unwrap().key.id, "skill0039")
        });
        d.mail[0].quiet();
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[::core::prelude::v1::test]
fn confirmation_matrix() {
    let mut failures = vec![];
    for height in [952., 480.] {
        for choice in [2, 0, 1] {
            let mut d =
                Desk::at_height(300., height, AppTheme::Light, InterfaceLocale::Chinese, 40);
            d.card(0, |v, _, cx| {
                let mut s = catalog(0, 40);
                s.revision = 2;
                s.entries[0].kind = Kind::Command(Args::FollowUp);
                v.install_composer(s, cx);
            });
            d.hit(0, "conversation-draft-area");
            d.keys("/ c o m p a c t space n e x t");
            d.ack(0);
            d.keys("escape enter");
            d.card(0, |v, _, _| {
                assert!(matches!(v.composer.menu, Some(Menu::Confirm(_))))
            });
            let mut target = None;
            for (keys, n) in [
                ("down", 0),
                ("up", 2),
                ("up", 1),
                ("down", 2),
                ("down", 0),
                ("down", 1),
            ] {
                d.keys(keys);
                let (b, full) = visible(&mut d, height, "confirm", 1 + n, n);
                if !full {
                    failures.push((height, n));
                }
                if n == choice {
                    target = Some((b, full));
                    break;
                }
            }
            let (b, full) = target.unwrap();
            assert!(
                full,
                "keyboard target must be fully visible before clicking"
            );
            let menu = d.bounds("composer-menu");
            if !menu.contains(&b.center()) || b.center().y < px(0.) {
                failures.push((height, choice));
                continue;
            }
            d.ui.simulate_click(b.center(), Modifiers::none());
            d.draw();
            d.card(0, |v, _, _| assert!(v.composer.menu.is_none()));
            if choice == 2 {
                d.mail[0].quiet();
            } else {
                let req = d.mail[0].requests.lock().unwrap();
                assert!(
                    matches!(req.as_slice(),[ComposerRequest::Submit(op)] if op.binding.follow_up==(choice==0) && op.binding.consume.end==if choice==0{13}else{8})
                );
            }
            println!("verified click height={height} choice={choice}");
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[::core::prelude::v1::test]
fn measure_height() {
    for height in [200., 480., 720., 952.] {
        let mut d = Desk::at_height(300., height, AppTheme::Light, InterfaceLocale::Chinese, 40);
        println!(
            "height {height} wrapper={:?} viewport={:?} list={:?} input={:?} card={:?} draft={:?}",
            d.bounds("board-card"),
            d.ui.update(|w, _| w.viewport_size()),
            d.card(3, |v, _, _| v.list.viewport_bounds()),
            d.bounds("conversation-input"),
            d.bounds("conversation-input-card"),
            d.bounds("conversation-draft-area")
        );
    }
}

#[::core::prelude::v1::test]
fn model_height_control() {
    for width in [300., 360., 952.] {
        let mut d = Desk::new(width, AppTheme::Light, InterfaceLocale::Chinese, 40);
        for (revision, model) in [
            (2, Some("example-model-with-a-long-name")),
            (3, Some("a")),
            (4, None),
        ] {
            d.card(3, |v, _, cx| {
                let mut s = catalog(3, 40);
                s.revision = revision;
                s.control.model = model.map(str::to_owned);
                v.install_composer(s, cx);
            });
            d.draw();
            d.draw();
            println!(
                "width={width} model={model:?} list={:?} input={:?} card={:?}",
                d.card(3, |v, _, _| v.list.viewport_bounds()),
                d.bounds("conversation-input"),
                d.bounds("conversation-input-card")
            );
        }
    }
}

#[::core::prelude::v1::test]
fn group_navigation() {
    let mut failures = vec![];
    for height in [952., 480., 220.] {
        let mut d = Desk::at_height(300., height, AppTheme::Dark, InterfaceLocale::Chinese, 0);
        d.card(0, |v, _, cx| {
            let mut s = catalog(0, 0);
            s.revision = 2;
            s.entries
                .push(entry("goal", "mock", Kind::Command(Args::Required)));
            v.install_composer(s, cx);
        });
        d.draw();
        d.hit(0, "composer-plus");
        for (n, child) in [
            (0, 1),
            (1, 3),
            (2, 4),
            (3, 5),
            (4, 6),
            (5, 8),
            (6, 9),
            (0, 1),
        ] {
            if child != 1 || d.card(0, |v, _, _| v.composer.active) != 0 {
                d.keys("down");
            }
            let (_, ok) = visible(&mut d, height, "grouped", child, n);
            if !ok {
                failures.push((height, n));
            }
        }
        d.keys("up enter");
        d.card(0, |v, _, _| {
            assert_eq!(v.composer.selected.as_ref().unwrap().key.source, "personal")
        });
        d.mail[0].quiet();
        println!("height={height} group keyboard verified personal");
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[::core::prelude::v1::test]
fn initial_cancel_and_tab() {
    let mut failures = Vec::new();
    for height in [952., 480.] {
        let mut d = Desk::at_height(300., height, AppTheme::Light, InterfaceLocale::Chinese, 40);
        d.card(0, |v, _, cx| {
            let mut s = catalog(0, 40);
            s.revision = 2;
            s.entries[0].kind = Kind::Command(Args::FollowUp);
            v.install_composer(s, cx);
        });
        d.hit(0, "conversation-draft-area");
        d.keys("/ c o m p a c t space n e x t");
        d.ack(0);
        d.keys("escape enter");
        for (label, n) in [
            ("default cancel", 2),
            ("Tab send", 0),
            ("Tab compact only", 1),
            ("Tab cancel", 2),
        ] {
            if label.starts_with("Tab") {
                d.keys("tab");
            }
            d.card(0, |v, w, _| {
                assert!(
                    v.input.focus.is_focused(w)
                        && matches!(v.composer.menu, Some(Menu::Confirm(_)))
                )
            });
            if !visible(&mut d, height, label, 1 + n, n).1 {
                failures.push((height, label));
            }
            d.mail[0].quiet();
        }
        d.keys("enter");
        d.card(0, |v, _, _| assert!(v.composer.menu.is_none()));
        assert_eq!(d.text(0), "/compact next");
        d.mail[0].quiet();
        println!("height={height} Tab cancel Enter: no request, draft retained");
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[::core::prelude::v1::test]
fn page_popup_boundary() {
    for (width, theme, locale) in [
        (300., AppTheme::Light, InterfaceLocale::Chinese),
        (360., AppTheme::Dark, InterfaceLocale::English),
    ] {
        // Measure the real input height for this locale, not an assumed font metric.
        let mut probe = Desk::at_height(width, 1800., theme, locale, 40);
        let used = 1800. - f32::from(probe.card(0, |v, _, _| v.list.viewport_bounds().size.height));
        for available in [103., 104., 105., 106., 107.] {
            let height = used + available;
            let mut d = Desk::at_height(width, height, theme, locale, 40);
            d.hit(0, "conversation-draft-area");
            d.keys("k e e p");
            d.ack(0);
            let viewport = d.card(0, |v, _, _| v.list.viewport_bounds());
            assert_eq!(viewport.size.height, px(available));
            d.hit(0, "composer-plus");
            let page = usize::from(available < 106.);
            let menu = d.bounds("composer-menu");
            println!("boundary {width} {theme:?} {locale:?} available={available} menu={menu:?}");
            assert!(menu.top() >= viewport.top() && menu.bottom() <= px(height));
            if page == 0 {
                assert!(menu.size.height <= px(available - 8.));
                assert!(
                    (menu.bottom() + px(6.) - d.bounds("conversation-input-card").top()).abs()
                        <= px(1.)
                );
            }
            for (keys, n) in [("up", 4), ("down", 0), ("up", 4)] {
                d.keys(keys);
                assert!(visible(&mut d, height, "link cycle", 1 + n, n).1);
            }
            d.keys("enter");
            assert!(visible(&mut d, height, "first skill", 2, 0).1);
            d.keys("up");
            assert!(visible(&mut d, height, "last skill", 43, 41).1);
            let pos = d.bounds("composer-row-41").center();
            d.wheel(pos, 3000.);
            d.card(0, |_, _, cx| cx.notify());
            assert!(visible(&mut d, height, "manual top", 2, 41).1);
            d.wheel_in_place(pos, -3000.);
            assert!(visible(&mut d, height, "manual end", 43, 41).1);
            d.hit(0, "composer-row-41");
            d.card(0, |v, w, _| {
                assert!(v.input.focus.is_focused(w));
                assert_eq!(v.composer.selected.as_ref().unwrap().key.id, "skill0039");
            });
            assert_eq!(d.text(0), "keep");
            d.mail[0].quiet();
        }
    }
}

#[::core::prelude::v1::test]
fn thousand_skills_scroll_filter_wrap_and_switch() {
    for height in [220., 480., 952.] {
        let mut d = Desk::at_height(360., height, AppTheme::Dark, InterfaceLocale::Chinese, 1000);
        d.hit(0, "composer-plus");
        d.keys("up enter");
        let menu = d.bounds("composer-menu");
        let first = d.bounds("composer-row-0");
        assert!(menu.contains(&first.center()));
        assert_eq!(first.size.height, px(36.));
        d.wheel(menu.center(), -18000.);
        assert_eq!(d.bounds("composer-row-500"), first);
        d.hit(0, "composer-row-500");
        d.card(0, |v, _, _| {
            assert_eq!(v.composer.selected.as_ref().unwrap().key.id, "skill0498");
        });
        d.hit(0, "composer-remove");
        d.hit(0, "composer-plus");
        d.keys("up enter up");
        let last = d.bounds("composer-row-1001");
        assert!(last.top() >= menu.top() && last.bottom() <= menu.bottom());
        d.card(0, |v, _, _| assert_eq!(v.composer.active, 1001));
        d.keys("down");
        d.card(0, |v, _, _| assert_eq!(v.composer.active, 0));
        assert!(menu.contains(&d.bounds("composer-row-0").center()));
        d.wheel(menu.center(), -50000.);
        assert_eq!(d.bounds("composer-row-1001"), last);
        d.keys("9");
        d.card(0, |v, _, cx| assert_eq!(v.composer.rows("", cx).len(), 271));
        assert_eq!(d.bounds("composer-row-0"), first);
        d.keys("backspace");
        d.card(0, |v, _, cx| assert_eq!(v.composer.rows("", cx).len(), 1002));
        assert_eq!(d.bounds("composer-row-0"), first);
        d.keys("up");
        d.hit(1, "conversation-draft-area");
        d.card(0, |v, _, _| {
            assert!(v.composer.menu.is_none() && v.composer.selected.is_none());
        });
        d.hit(1, "composer-plus");
        d.keys("up enter");
        let other = d.bounds("composer-menu");
        d.wheel(other.center(), -50000.);
        d.hit(1, "composer-row-1001");
        d.card(1, |v, w, _| {
            let key = &v.composer.selected.as_ref().unwrap().key;
            assert_eq!(key.id, "skill0999");
            assert_eq!(key.scope, v.composer.catalog.as_ref().unwrap().scope);
            assert!(v.input.focus.is_focused(w));
        });
        d.mail.iter().for_each(|m| m.quiet());
    }
}
