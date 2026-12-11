use super::*;

const MISSING: &str = "missing-terminal";
const RECOVERING: &str = "restoring-terminal";
const FAILED: &str = "failed-terminal";
const MANUAL_TITLE: &str = "Manually named fixture shell with a long title";

fn install_case(
    view: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    case: &str,
) {
    super::install_fixture(view, window, cx);
    view.locale = InterfaceLocale::English;
    view.theme.set_preference(ThemePreference::Light);
    let mut graph = json!({"sceneId":"main", "workspaceSessionCount":0, "nodes":[]});
    if case == "workspace" {
        view.apply_tasks(Vec::new(), cx);
        let hierarchy = view.hierarchy.as_mut().unwrap();
        hierarchy.task = None;
        hierarchy.scene = None;
        view.scenes.clear();
    } else if case != "canvas" {
        let nodes = graph["nodes"].as_array_mut().unwrap();
        for (index, id) in [
            A, FAILED, MISSING, "shell-d", RECOVERING, "shell-f", "shell-g", "shell-h",
        ]
        .into_iter()
        .enumerate()
        {
            nodes.push(json!({
                "sessionId":id, "currentMode":"shell", "title": if id == A { MANUAL_TITLE } else { id },
                "titleSource": if id == A { "manual" } else { "default" },
                "cwd":"/probe/elsewhere", "workStatus":"idle",
                "git":{"state":"ready","branch":format!("branch-{index}"),"dirty":index == 0},
                "sharedWorkingDirectory":id == A || id == MISSING,
                "siblingCreatedSeq": index, "latestLines":["Fixtures only"]
            }));
        }
        if case == "missing" {
            nodes.retain(|node| node["sessionId"] == MISSING);
            view.focused = Some(MISSING.into());
        }
        graph["workspaceSessionCount"] = json!(graph["nodes"].as_array().unwrap().len());
        let scene = view.scenes.first_mut().unwrap();
        scene.name = "Shell · Fixture canvas".into();
    }
    view.apply(
        BridgeEvent::Runtime {
            generation: 1,
            event: Event::Graph(graph),
        },
        window,
        cx,
    );
    if let Some(nodes) = view.graph["nodes"].as_array() {
        for id in nodes.iter().filter_map(|node| node["sessionId"].as_str()) {
            view.session_frames.insert(id.to_owned());
            view.recovery.insert(id.to_owned(), RecoveryState::Ready);
        }
    }
    // Exercise the unavailable state of a card that already showed output.
    if case == "missing" {
        view.first_frame_content.insert(MISSING.into());
    }
    view.terminals.remove(MISSING);
    if case == "multi" {
        for (id, state) in [
            (
                FAILED,
                RecoveryState::Failed("Fixture provider exited".into()),
            ),
            (RECOVERING, RecoveryState::Restoring),
        ] {
            view.apply(
                BridgeEvent::Runtime {
                    generation: 1,
                    event: Event::Recovery {
                        session_id: id.into(),
                        state,
                        history_gap: None,
                    },
                },
                window,
                cx,
            );
        }
        view.focused = Some(A.into());
    }
    view.focus_follow_until = None;
    view.restore_geometry = false;
    view.sync_terminal_input(window, cx);
    if let Some(terminal) = view.focused.as_ref().and_then(|id| view.terminals.get(id)) {
        window.focus(&terminal.read(cx).focus);
    }
    cx.notify();
}

fn check_sidebar_pointer(cx: &mut AsyncApp) {
    if reduced_motion() {
        println!("Sidebar pointer probe skipped: system Reduce Motion is enabled");
        return;
    }
    let (window, _) = open_probe_at(cx, 900.);
    draw(window.into(), cx);
    for (position, expected) in [
        (point(px(120.), px(300.)), true),
        (point(px(120.), px(550.)), true),
        (point(px(400.), px(550.)), false),
    ] {
        dispatch_mouse(
            window,
            cx,
            MouseMoveEvent {
                position,
                ..Default::default()
            },
        );
        window
            .update(cx, |view, _, _| {
                assert_eq!(
                    view.sidebar_glass_pointer.get(),
                    expected.then_some(position)
                );
            })
            .unwrap();
        draw(window.into(), cx);
    }
    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    println!(
        "Sidebar pointer: GPUI move dispatch followed both sidebar positions and reset on leaving"
    );
}

fn check_layout(cx: &mut AsyncApp, width: f32) {
    let (window, sink) = open_probe_at(cx, width);
    for (case, message) in [
        ("workspace", "workspace-no-tasks"),
        ("canvas", "canvas-no-sessions"),
        ("missing", "terminal-unavailable"),
    ] {
        window
            .update(cx, |view, window, cx| install_case(view, window, cx, case))
            .unwrap();
        let painted = draw(window.into(), cx);
        assert!(painted.contains_key(message), "{case}: {painted:?}");
        if case == "missing" {
            assert!(painted.contains_key(&format!("session-header-{MISSING}")));
            assert!(painted.contains_key(&format!("remove-session-{MISSING}")));
            window
                .update(cx, |view, _, _| {
                    assert!(view.wiring_card_menu(MISSING).can_open());
                    assert!(!view.recovery_water.contains_key(MISSING));
                })
                .unwrap();
        }
    }

    window
        .update(cx, |view, window, cx| {
            install_case(view, window, cx, "multi")
        })
        .unwrap();
    let painted = draw(window.into(), cx);
    window.update(cx, |view, window, cx| {
        assert_eq!(view.scene_title(&view.scenes[0]), "Shell · Fixture canvas");
        assert_eq!(view.compact_recovery_status(FAILED, view.graph_node(FAILED)),
            Some(("Recovery failed: Fixture provider exited".into(), true)));
        assert_eq!(view.compact_recovery_status(RECOVERING, view.graph_node(RECOVERING)),
            Some(("Restoring".into(), false)));
        let layout = view.carousel_viewport_width(window);
        let range = carousel_terminal_range(&view.card_geometry, 0., layout);
        let mut mounted: Vec<_> = view.carousel_mounted_terminals.iter().cloned().collect();
        mounted.sort();
        assert!(mounted.len() < view.terminals.len());
        assert!(mounted.contains(&A.to_owned()));
        assert!(mounted.iter().all(|id| {
            range.contains(&view.order.iter().position(|card| card == id).unwrap())
                || id == RECOVERING
        }));
        let menu = |id| view.wiring_card_menu(id).items.into_iter()
            .find(|item| item.action == CardMenuAction::RestoreAutomaticTitle).unwrap();
        assert!(menu(A).disabled_reason.is_none());
        assert!(menu("shell-d").disabled_reason.is_some());
        let card_width = view.card_geometry.iter().find(|(id, _, _)| id == A).unwrap().2;
        assert_eq!(painted.contains_key(&format!("card-git-{A}")), card_width > 500.);
        assert_eq!(painted.contains_key(&format!("card-shared-{A}")), card_width > 420.);
        println!("{width}pt: three empty states, card width={card_width:.1}, Git={}, shared={}, terminals={mounted:?}; {} retained surfaces",
            card_width > 500., card_width > 420., view.terminals.len());
        assert_eq!(window.viewport_size().width, px(width));
        assert!(view.terminals[A].read(cx).focus.is_focused(window));
    }).unwrap();
    if width == 1200. {
        card_action(window, cx, A, CardMenuAction::RestoreAutomaticTitle);
        assert!(std::iter::from_fn(|| sink.try_recv().ok()).any(|command| {
            matches!(command, Command::SetSessionTitle { session_id, title: None } if session_id == A)
        }));
        println!(
            "Restore automatic title: enabled only for the manual card; menu emits the existing command"
        );
        check_team_hud(window, &sink, cx);
    }
    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
}

fn check_team_hud(window: Handle, sink: &crate::runtime_bridge::ProbeReceiver, cx: &mut AsyncApp) {
    window
        .update(cx, |view, window, cx| {
            let mut graph = view.graph.clone();
            graph["nodes"][0]["currentMode"] = json!("claude-code");
            view.apply(
                BridgeEvent::Runtime {
                    generation: 1,
                    event: Event::Graph(graph),
                },
                window,
                cx,
            );
            view.refresh_live_wiring(cx);
            window.focus(&view.terminals[A].read(cx).focus);
        })
        .unwrap();
    let request_id = std::iter::from_fn(|| sink.try_recv().ok())
        .filter_map(|command| match command {
            Command::GetAgentHud {
                session_id,
                request_id,
                ..
            } if session_id == A => Some(request_id),
            _ => None,
        })
        .last()
        .expect("existing HUD request");
    let member = json!({"leadSessionId":A,"teammateId":"reviewer@fixture","name":"Reviewer",
        "workStatus":"running","latestLines":["Inspecting fixture output"]});
    window
        .update(cx, |view, window, cx| {
            let reply = json!({"result":{"teammates":[member.clone(), member]}});
            view.receive_wiring_reply("agentHudResult", request_id, &reply, window, cx);
            view.receive_wiring_reply("agentHudResult", request_id, &reply, window, cx);
            let cards = view.canvas_team_members();
            assert_eq!(cards.len(), 1);
            assert!(!view.terminals.contains_key(&cards[0].id));
            assert!(view.terminals[A].read(cx).focus.is_focused(window));
        })
        .unwrap();
    let painted = draw(window.into(), cx);
    assert!(painted.keys().any(|key| key.contains("reviewer@fixture")));
    println!(
        "Existing HUD reply: one read-only member card for repeated observations, no terminal or focus change"
    );
}

fn open_visible(cx: &mut App, width: f32, case: &str) {
    let (commands, _sink) = crate::runtime_bridge::probe_channel();
    let (_, events) = async_channel::unbounded();
    let bounds = Bounds::centered(None, size(px(width), px(690.)), cx);
    let handle = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(format!("Matou Canvas Probe — {case} {width}").into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                ..Default::default()
            },
            |window, cx| {
                cx.new(|cx| Workspace::with_launch_options(commands, events, window, cx, None))
            },
        )
        .unwrap();
    handle
        .update(cx, |view, window, cx| install_case(view, window, cx, case))
        .unwrap();
}

async fn check_card_layout_drag(cx: &mut AsyncApp) {
    use crate::settings_shell::SettingsPage;
    use cocoa::base::{id, nil};
    use matou_native_terminal::{Terminal, TerminalOptions};
    use objc::{msg_send, sel, sel_impl};

    let destination = std::env::var_os("MATOU_CARD_LAYOUT_CAPTURE").map(PathBuf::from);
    let (window, sink) = open_probe_window(
        cx,
        1320.,
        destination
            .as_ref()
            .map(|_| "Matou session card layout probe"),
    );
    let handle = AnyWindowHandle::from(window);
    let (view, _) = native_view(handle, cx);
    let window_number: isize = unsafe {
        let native: id = msg_send![view, window];
        msg_send![native, windowNumber]
    };
    let paint = |cx: &mut AsyncApp| {
        let bounds = capture_wiring_bounds(|| {
            handle
                .update(cx, |_, window, cx| {
                    window.refresh();
                    window.draw(cx).clear();
                })
                .unwrap();
        });
        if destination.is_some() {
            unsafe {
                let _: () = msg_send![view, displayLayer: nil];
            }
        }
        bounds
    };
    let executor = cx.background_executor().clone();
    let save = |name: &'static str| {
        let path = destination
            .as_ref()
            .map(|dir| dir.join(format!("{name}.png")));
        let executor = executor.clone();
        async move {
            if let Some(path) = path {
                executor.timer(Duration::from_millis(120)).await;
                crate::window_capture::capture_png(window_number, &path).unwrap();
                println!("Captured {}", path.display());
            }
        }
    };
    let pointer = |position, pressed_button, cx: &mut AsyncApp| {
        dispatch_mouse(
            window,
            cx,
            MouseMoveEvent {
                position,
                pressed_button,
                ..Default::default()
            },
        );
    };
    let down = |position, click_count, cx: &mut AsyncApp| {
        dispatch_mouse(
            window,
            cx,
            MouseDownEvent {
                click_count,
                ..mouse_down(position, Modifiers::default())
            },
        );
    };
    let up = |position, cx: &mut AsyncApp| dispatch_mouse(window, cx, mouse_up(position));
    let mut fixture = graph();
    let nodes = fixture["nodes"].as_array_mut().unwrap();
    nodes.retain(|node| node["sessionId"] != TEAM);
    for name in ["Third shell", "Fourth shell", "Fifth shell"] {
        nodes.push(
            json!({"sessionId": name, "title": name, "currentMode": "shell", "workStatus": "idle"}),
        );
    }
    let publish = |graph, cx: &mut AsyncApp| {
        window
            .update(cx, |view, window, cx| {
                view.apply(
                    BridgeEvent::Runtime {
                        generation: 1,
                        event: Event::Graph(graph),
                    },
                    window,
                    cx,
                );
                view.restore_geometry = false;
                view.focus_follow_until = None;
            })
            .unwrap();
    };
    publish(fixture.clone(), cx);
    let seed_terminals = |view: &mut Workspace, cx: &mut Context<Workspace>| {
        let theme = view.theme_palette().terminal;
        for session in &view.order {
            let mut terminal = Terminal::new(TerminalOptions {
                theme,
                ..TerminalOptions::new(40, 10, 9, 18)
            })
            .unwrap();
            terminal.feed(b"$ git status --short\r\n M src/workspace.rs\r\n$ ");
            view.terminals[session].update(cx, |surface, cx| {
                surface.set_screen(
                    terminal.screen().unwrap(),
                    terminal.input_modes().unwrap(),
                    None,
                    0,
                    cx,
                );
            });
            view.session_frames.insert(session.clone());
            view.recovery.insert(session.clone(), RecoveryState::Ready);
        }
    };

    window
        .update(cx, |view, window, cx| {
            view.theme.set_preference(ThemePreference::Light);
            view.apply_theme_palette(cx);
            seed_terminals(view, cx);
            window.focus(&view.terminals[A].read(cx).focus);
        })
        .unwrap();
    if destination.is_some() {
        cx.update(|cx| cx.activate(true)).unwrap();
        cx.background_executor()
            .timer(Duration::from_millis(200))
            .await;
    }
    let header = |id: &str, cx: &mut AsyncApp| paint(cx)[&format!("session-header-{id}")];
    let width = |cx: &mut AsyncApp| {
        window
            .update(cx, |view, _, _| view.card_geometry[0].2)
            .unwrap()
    };
    let take_command =
        |accept: fn(&Command) -> bool| std::iter::from_fn(|| sink.try_recv().ok()).find(accept);
    let width_command = |command: &Command| matches!(command, Command::SetSessionCardWidth { .. });
    let reorder_command =
        |command: &Command| matches!(command, Command::ReorderSessionCards { .. });

    let bounds = header(A, cx);
    let start = point(bounds.right(), bounds.bottom() + px(55.));
    let wide = start + point(px(218.), px(0.));
    let rest = width(cx);
    pointer(start, None, cx);
    paint(cx);
    window
        .update(cx, |view, _, _| {
            assert_eq!(view.hovered_resize_card.as_deref(), Some(A))
        })
        .unwrap();
    down(start, 1, cx);
    pointer(wide, Some(MouseButton::Left), cx);
    paint(cx);
    assert!(width(cx) > 620.);
    save("resize-light").await;
    let low = start - point(px(300.), px(0.));
    pointer(low, Some(MouseButton::Left), cx);
    paint(cx);
    assert_eq!(width(cx), rest);
    save("resize-floor-light").await;
    press(window, cx, "escape");
    up(low, cx);
    paint(cx);
    assert_eq!(width(cx), rest);
    assert!(take_command(width_command).is_none());

    down(start, 1, cx);
    pointer(wide, Some(MouseButton::Left), cx);
    up(wide, cx);
    paint(cx);
    let saved = width(cx);
    assert!(matches!(take_command(width_command),
        Some(Command::SetSessionCardWidth { session_id, custom_width: Some(value), .. })
            if session_id == A && value == saved
    ));
    fixture["nodes"][0]["customWidth"] = json!(saved);
    publish(fixture.clone(), cx);
    let rendered = f64::from(header(A, cx).size.width);
    assert!(
        (rendered - saved).abs() <= 1.,
        "{rendered} vs saved {saved}"
    );
    let bounds = header(A, cx);
    let reset = point(bounds.right(), bounds.bottom() + px(55.));
    down(reset, 1, cx);
    let floor = reset - point(px(330.), px(0.));
    pointer(floor, Some(MouseButton::Left), cx);
    paint(cx);
    assert_eq!(width(cx), rest);
    up(floor, cx);
    paint(cx);
    assert_eq!(
        width(cx),
        rest,
        "releasing at the floor must not jump back to the saved width"
    );
    assert!(matches!(take_command(width_command),
        Some(Command::SetSessionCardWidth { session_id, custom_width: None, .. }) if session_id == A
    ));
    window
        .update(cx, |view, window, cx| {
            assert!(!view.custom_card_widths.contains_key(A));
            view.activate_session_card(B, window, cx);
        })
        .unwrap();
    paint(cx);
    executor.timer(Duration::from_millis(400)).await;
    paint(cx);
    assert!(
        width(cx) < rest,
        "unfocused card should shrink after a floor reset"
    );
    window
        .update(cx, |view, _, _| {
            view.pending_focus = None;
            view.level_focus_request = None;
            view.carousel_scroll.set_offset(point(px(0.), px(0.)));
        })
        .unwrap();
    publish(fixture.clone(), cx);
    let bounds = header(A, cx);
    let reset = point(bounds.right(), bounds.bottom() + px(55.));
    down(reset, 1, cx);
    up(reset, cx);
    down(reset, 2, cx);
    up(reset, cx);
    assert!(matches!(take_command(width_command),
        Some(Command::SetSessionCardWidth { session_id, custom_width: None, .. }) if session_id == A
    ));
    fixture["nodes"][0]
        .as_object_mut()
        .unwrap()
        .remove("customWidth");
    publish(fixture.clone(), cx);
    println!(
        "Resize: right-edge hit, {saved:.1} px, {rest:.1} px expanded-width floor, Escape without a write, Graph echo, floor reset on release and double-click restore"
    );

    window
        .update(cx, |view, window, cx| {
            view.toggle_settings(window, cx);
            view.settings
                .as_ref()
                .unwrap()
                .0
                .update(cx, |settings, cx| {
                    settings.select_page(SettingsPage::SessionCards, window, cx);
                    settings.probe_card_sort_focus(0, window);
                });
        })
        .unwrap();
    paint(cx);
    save("settings-enabled-light").await;
    press(window, cx, "enter");
    let request = take_command(|command| matches!(command, Command::SetCardSortMode { .. }));
    let Some(Command::SetCardSortMode {
        request_id,
        mode: CardSortMode::Manual,
    }) = request
    else {
        panic!("radio did not send sort command");
    };
    window
        .update(cx, |view, window, cx| {
            assert_eq!(view.displayed_card_sort_mode(), CardSortMode::Manual);
            assert_eq!(view.card_sort_mode, CardSortMode::RecentActivity);
            view.apply(
                BridgeEvent::Runtime {
                    generation: 1,
                    event: Event::CardSortModeResult {
                        request_id,
                        mode: CardSortMode::Manual,
                        error: Some("probe persistence failure".into()),
                    },
                },
                window,
                cx,
            );
            assert_eq!(
                view.displayed_card_sort_mode(),
                CardSortMode::RecentActivity
            );
            assert!(view.task_toast_error);
            view.task_toast = None;
        })
        .unwrap();
    paint(cx);
    press(window, cx, "enter");
    let request = take_command(|command| matches!(command, Command::SetCardSortMode { .. }));
    let Some(Command::SetCardSortMode {
        request_id,
        mode: CardSortMode::Manual,
    }) = request
    else {
        panic!("radio did not retry the sort command");
    };
    window
        .update(cx, |view, window, cx| {
            view.apply(
                BridgeEvent::Runtime {
                    generation: 1,
                    event: Event::CardSortModeResult {
                        request_id,
                        mode: CardSortMode::Manual,
                        error: None,
                    },
                },
                window,
                cx,
            );
            view.theme.set_preference(ThemePreference::Dark);
            view.apply_theme_palette(cx);
            view.settings.as_ref().unwrap().0.update(cx, |settings, cx| {
                settings.theme_saved(view.theme, cx);
            });
            seed_terminals(view, cx);
        })
        .unwrap();
    fixture["dynamicCardSort"] = json!(false);
    publish(fixture, cx);
    paint(cx);
    save("settings-disabled-dark").await;
    window
        .update(cx, |view, window, cx| view.close_settings(window, cx))
        .unwrap();
    let order = window.update(cx, |view, _, _| view.order.clone()).unwrap();
    assert_eq!(&order[..2], [A, B]);
    println!(
        "Settings: keyboard toggle sends the command, failed save rolls back, acknowledged graph freezes the current order"
    );

    let first = header(A, cx);
    let from = point(first.left() + px(45.), first.center().y);
    let to = header(B, cx).center() + point(px(30.), px(0.));
    down(from, 1, cx);
    pointer(from + point(px(5.), px(0.)), Some(MouseButton::Left), cx);
    window
        .update(cx, |view, _, _| {
            assert!(matches!(
                view.card_reorder_drag,
                Some(CardReorderDrag::Pending { .. })
            ))
        })
        .unwrap();
    pointer(to, Some(MouseButton::Left), cx);
    paint(cx);
    save("reorder-dark").await;
    window
        .update(cx, |view, _, _| {
            assert_eq!(view.order, order);
            assert!(matches!(
                view.card_reorder_drag,
                Some(CardReorderDrag::Active {
                    target_index: 2,
                    ..
                })
            ));
        })
        .unwrap();

    let (edges, original_scroll) = window
        .update(cx, |view, _, _| {
            (
                view.carousel_scroll.bounds(),
                view.carousel_scroll.offset().x,
            )
        })
        .unwrap();
    pointer(
        point(edges.right() - px(8.), to.y),
        Some(MouseButton::Left),
        cx,
    );
    paint(cx);
    let scroll = |cx: &mut AsyncApp| {
        window
            .update(cx, |view, _, _| view.carousel_scroll.offset().x)
            .unwrap()
    };
    let first_scroll = scroll(cx);
    assert!(
        first_scroll < original_scroll,
        "right edge at {edges:?} did not scroll ({original_scroll:?} to {first_scroll:?})"
    );
    paint(cx);
    let scrolled_right = scroll(cx);
    assert!(scrolled_right < first_scroll);
    pointer(
        point(edges.left() + px(8.), to.y),
        Some(MouseButton::Left),
        cx,
    );
    paint(cx);
    assert!(scroll(cx) > scrolled_right);
    press(window, cx, "escape");
    up(to, cx);
    assert!(take_command(reorder_command).is_none());
    window.update(cx, |view, _, _| {
        view.carousel_scroll.set_offset(point(original_scroll, px(0.)));
    }).unwrap();
    paint(cx);
    down(from, 1, cx);
    pointer(to, Some(MouseButton::Left), cx);
    up(to, cx);
    let expected = [B, A, "Third shell", "Fourth shell", "Fifth shell"];
    assert!(matches!(take_command(reorder_command),
        Some(Command::ReorderSessionCards { ordered_session_ids, parent_session_id: None, .. })
            if ordered_session_ids == expected
    ));
    window
        .update(cx, |view, _, _| assert_eq!(view.order, expected))
        .unwrap();
    println!(
        "Reorder: sub-threshold press, insertion slot, unchanged layout during drag, scroll in both edge zones, Escape, and optimistic drop"
    );
}

async fn check_new_card_reveal(
    cx: &mut AsyncApp,
    entry: &str,
    dynamic: bool,
    interrupt: Option<&str>,
    capture: Option<(&std::path::Path, ThemePreference)>,
) {
    use cocoa::base::{id, nil};
    use matou_native_terminal::{Terminal, TerminalOptions};
    use objc::{msg_send, sel, sel_impl};
    use std::time::Instant;

    const NEW: &str = "new-card";
    const TITLE: &str = "New session · Card 7";
    let (window, sink) = open_probe_window(cx, 1320., capture.map(|_| "Matou · New card reveal"));
    let native_handle = AnyWindowHandle::from(window);
    let (ns_view, _) = native_view(native_handle, cx);
    let paint = |cx: &mut AsyncApp| {
        capture_wiring_bounds(|| {
            native_handle
                .update(cx, |_, window, cx| {
                    window.refresh();
                    window.draw(cx).clear();
                })
                .unwrap();
        })
    };
    let sibling = entry == "sibling";
    let child = entry == "child";
    let shell = matches!(entry, "toolbar" | "shortcut");
    let rescue = entry == "rescue";
    let parent = (child || sibling).then_some(A);
    let source = if sibling { B } else { A };
    let mut fixture = graph();
    fixture["dynamicCardSort"] = json!(dynamic);
    let nodes = fixture["nodes"].as_array_mut().unwrap();
    nodes.retain(|node| node["sessionId"] != TEAM && (parent.is_none() || node["sessionId"] != B));
    nodes[0] = json!({"sessionId":A, "currentMode":"codex", "title":"Planning", "workStatus":"idle", "canFork":true});
    let first = if parent.is_some() { B } else { "card-2" };
    if parent.is_none() {
        nodes.retain(|node| node["sessionId"] != B);
    }
    for (index, title) in [
        "Repository",
        "Design review",
        "Build notes",
        "UI tests",
        "Release check",
        "Follow-up",
    ]
    .into_iter()
    .enumerate()
    {
        if parent.is_none() && index == 5 {
            break;
        }
        let session_id = if index == 0 {
            first.to_owned()
        } else {
            format!("card-{}", index + 2)
        };
        let mut node = json!({"sessionId":session_id, "currentMode":"shell", "title":title,
            "workStatus":"idle", "siblingCreatedSeq":index + 1, "lastUserInteractionSeq":index + 10,
            "fixedOrderSeq":index + 20});
        if let Some(parent) = parent {
            node["parentSessionId"] = json!(parent);
        }
        nodes.push(node);
    }
    let seed = |view: &mut Workspace, cx: &mut Context<Workspace>, ids: Vec<String>| {
        for id in ids {
            let mut terminal = Terminal::new(TerminalOptions {
                theme: view.theme_palette().terminal,
                ..TerminalOptions::new(42, 10, 9, 18)
            })
            .unwrap();
            terminal.feed(if id == NEW {
                b"$ pwd\r\n/workspace/matou\r\n$ "
            } else {
                b"$ git status --short\r\n$ "
            });
            view.terminals[&id].update(cx, |surface, cx| {
                surface.set_screen(
                    terminal.screen().unwrap(),
                    terminal.input_modes().unwrap(),
                    None,
                    0,
                    cx,
                );
            });
            view.session_frames.insert(id.clone());
            view.first_frame_content.insert(id.clone());
            view.recovery.insert(id, RecoveryState::Ready);
        }
    };
    let mut scene_geometry = Vec::new();
    if child {
        scene_geometry.push(GeometryUpdate {
            scene_id: "main".into(),
            owner_key: session_levels::owner_key("main", Some(A)),
            layout_revision: 1.,
            geometry: json!({"scrollLeft": 530., "anchorSessionId":"card-4", "anchorViewportOffset":30.}),
            now: 1,
        });
    }
    window
        .update(cx, |view, window, cx| {
            view.locale = InterfaceLocale::English;
            view.theme
                .set_preference(capture.map_or(ThemePreference::Light, |(_, theme)| theme));
            view.apply_theme_palette(cx);
            view.level_parent_by_scene
                .insert("main".into(), sibling.then(|| A.to_owned()));
            view.focused = Some(source.into());
            view.apply(
                BridgeEvent::Runtime {
                    generation: 1,
                    event: Event::Graph(fixture.clone()),
                },
                window,
                cx,
            );
            seed(
                view,
                cx,
                session_levels::nodes(&fixture)
                    .iter()
                    .map(|node| node["sessionId"].as_str().unwrap().into())
                    .collect(),
            );
            view.restore_geometry = false;
            view.focus_follow_until = None;
            view.sync_terminal_input(window, cx);
            window.focus(&view.control_focus["sidebar-board"]);
        })
        .unwrap();
    if capture.is_some() {
        cx.update(|cx| cx.activate(true)).unwrap();
    }
    let existing = paint(cx);
    let viewport = window
        .update(cx, |view, _, _| view.carousel_scroll.bounds())
        .unwrap();
    let pointer = |cx: &mut AsyncApp, position, pressed_button| {
        dispatch_mouse(
            window,
            cx,
            MouseMoveEvent {
                position,
                pressed_button,
                ..Default::default()
            },
        );
    };
    let assert_protected = |cx: &mut AsyncApp, phase: &str| {
        window
            .update(cx, |view, _, _| {
                assert!(view.new_card_in_order(), "{entry} after {phase}");
                assert!(!view.restore_geometry);
                assert!(
                    view.hovered.is_none()
                        && view.hover_follow_until.is_none()
                        && view.hover_restore_at.is_none()
                );
                assert!(view.edge_next_at.is_none() && !view.edge_cruising);
            })
            .unwrap();
    };
    if shell {
        if entry == "toolbar" {
            click(
                native_handle,
                cx,
                MouseButton::Left,
                existing["create-shell"].center(),
            );
        } else {
            press(window, cx, "cmd-d");
        }
        assert!(
            std::iter::from_fn(|| sink.try_recv().ok()).any(|command| matches!(command,
            Command::CreateShellSibling { source_session_id, .. } if source_session_id == A))
        );
    } else if rescue {
        window
            .update(cx, |view, _, cx| view.request_context_rescue(A, cx))
            .unwrap();
    } else {
        let placement = match entry {
            "child" => ForkPlacement::Child,
            "sibling" => ForkPlacement::Sibling,
            "peer" => ForkPlacement::Peer,
            _ => unreachable!(),
        };
        window
            .update(cx, |view, window, cx| {
                view.open_fork(source, placement, window, cx);
                let Some(TabDialog::Branch(state)) = &view.dialog else {
                    panic!("{entry}: Fork dialog missing")
                };
                state.input.update(cx, |input, cx| {
                    input.text = TITLE.into();
                    cx.notify();
                });
                view.submit_fork(window, cx);
            })
            .unwrap();
        let submission_key = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::ForkSession {
                    placement: actual,
                    submission_key,
                    ..
                } if actual == placement => Some(submission_key),
                _ => None,
            })
            .expect("Fork command");
        fixture["forkSessionResult"] = json!({"submissionKey":submission_key,"sessionId":NEW});
    }

    let viewport_edge = point(viewport.right() - px(30.), viewport.center().y);
    let old_card = existing[&format!("session-header-{source}")].center();
    pointer(cx, old_card, None);
    pointer(cx, viewport_edge, None);
    let request_id = rescue.then(|| {
        std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::RescueSessionWithHandoff {
                    request_id,
                    session_id,
                    ..
                } if session_id == A => Some(request_id),
                _ => None,
            })
            .expect("rescue command")
    });
    let reply = |cx: &mut AsyncApp, kind: &str, request_id: u64| {
        window.update(cx, |view, window, cx| {
            view.apply(BridgeEvent::Runtime { generation: 1, event: Event::Graph(json!({
                "type":kind, "requestId":request_id, "result":{"sessionId":NEW, "sceneId":"main", "delivery":"delivered"},
            })) }, window, cx);
        }).unwrap();
    };
    let publish = |cx: &mut AsyncApp, graph: Value, focus: Option<&str>, scene: &str| {
        window
            .update(cx, |view, window, cx| {
                let event = if let Some(focus) = focus {
                    let mut hierarchy = view.hierarchy.clone().unwrap();
                    hierarchy.session.as_mut().unwrap().id = focus.into();
                    hierarchy.scene.as_mut().unwrap().id = scene.into();
                    Event::Navigation {
                        hierarchy,
                        scenes: view.scenes.clone(),
                        graph,
                        geometry: scene_geometry.clone(),
                    }
                } else {
                    Event::Graph(graph)
                };
            view.apply(
                    BridgeEvent::Runtime {
                        generation: 1,
                        event,
                    },
                    window,
                    cx,
                );
                if child && focus == Some(NEW) {
                    assert_eq!(view.level_parent(), Some(A));
                    assert!(
                        view.new_card_in_order(),
                        "fork did not arm the destination owner"
                    );
                    assert_eq!(view.carousel_scroll.offset().x, px(0.));
                    let saved = &view.geometry[view.carousel_owner.as_ref().unwrap()];
                    assert_eq!(saved.geometry["scrollLeft"], 530.);
                    assert_eq!(saved.geometry["anchorSessionId"], "card-4");
                }
            })
            .unwrap();
    };
    if interrupt == Some("scene") {
        window
            .update(cx, |view, _, cx| {
                view.send(
                    Command::SelectScene {
                        scene_id: "other".into(),
                    },
                    cx,
                )
            })
            .unwrap();
        publish(
            cx,
            json!({"sceneId":"other","nodes":[]}),
            Some("other-card"),
            "other",
        );
        // Even returning before the asynchronous result does not revive the intent.
        publish(cx, fixture.clone(), Some(A), "main");
    }
    if let Some(request_id) = request_id {
        reply(cx, "rescueSessionCreated", request_id + 1);
        assert!(
            window
                .update(cx, |view, _, _| view.new_card_reveal.is_none())
                .unwrap()
        );
        reply(cx, "rescueSessionCreated", request_id);
        assert!(std::iter::from_fn(|| sink.try_recv().ok()).all(|command|
            !matches!(command, Command::FocusSession { session_id, .. } if session_id == NEW)));
    }

    let mut new = json!({"sessionId":NEW, "title":TITLE, "currentMode":if shell {"shell"} else {"codex"},
        "workStatus":"idle", "siblingCreatedSeq":20, "lastUserInteractionSeq":30, "fixedOrderSeq":40});
    if let Some(parent) = parent {
        new["parentSessionId"] = json!(parent);
    }
    fixture["nodes"].as_array_mut().unwrap().push(new);
    fixture["focusedSessionId"] = json!(if rescue { A } else { NEW });
    publish(cx, fixture, (!rescue).then_some(NEW), "main");
    window
        .update(cx, |view, window, cx| {
            assert_eq!(view.order.len(), 7, "{entry}");
            assert_eq!(view.order.last().map(String::as_str), Some(NEW));
            assert_eq!(view.card_sort_mode.is_dynamic(), dynamic);
            seed(view, cx, vec![NEW.into()]);
            view.sync_terminal_input(window, cx);
        })
        .unwrap();

    let focus_commands = || {
        std::iter::from_fn(|| sink.try_recv().ok()).filter(|command|
        matches!(command, Command::FocusSession { session_id, .. } if session_id == NEW)).count()
    };
    assert_eq!(
        focus_commands(),
        usize::from(rescue && interrupt != Some("scene"))
    );
    if interrupt == Some("scene") {
        reply(cx, "rescueSessionWithHandoffResult", request_id.unwrap());
        assert_eq!(focus_commands(), 0);
        assert!(
            window
                .update(cx, |view, _, _| view.new_card_reveal.is_none()
                    && view.level_focus() == Some(A))
                .unwrap()
        );
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        println!("Rescue: creating in another canvas, then returning, does not steal focus");
        return;
    }
    if rescue {
        let confirmed = window
            .update(cx, |view, _, _| view.graph.clone())
            .unwrap();
        publish(cx, confirmed, Some(NEW), "main");
    }
    let started = Instant::now();
    paint(cx);
    let offset = |cx: &mut AsyncApp| {
        window
            .update(cx, |view, _, _| view.carousel_scroll.offset().x)
            .unwrap()
    };
    if !reduced_motion() {
        assert_protected(cx, "first frame");
        pointer(cx, old_card, None);
        pointer(cx, viewport_edge, None);
        assert_protected(cx, "old-card and edge hover");
        let old_terminal_position = |cx: &mut AsyncApp| {
            window
                .update(cx, |view, _, cx| {
                    view.order
                        .iter()
                        .filter(|id| *id != NEW && view.carousel_mounted_terminals.contains(*id))
                        .filter_map(|id| view.terminals[id].read(cx).grid_bounds_for_canvas_probe())
                        .map(|grid| grid.intersect(&viewport))
                        .find(|grid| grid.size.width > px(60.) && grid.size.height > px(60.))
                        .expect("painted old terminal in the viewport")
                        .center()
                })
                .unwrap()
        };
        if interrupt == Some("wheel") {
            let terminal = old_terminal_position(cx);
            use core_graphics::event::{CGEventFlags, ScrollEventUnit};
            scroll_axes_at(
                native_handle,
                cx,
                terminal,
                ScrollEventUnit::PIXEL,
                (0, -32),
                CGEventFlags::empty(),
            );
            assert_protected(cx, "vertical terminal wheel");
            scroll_axes_at(
                native_handle,
                cx,
                terminal,
                ScrollEventUnit::PIXEL,
                (-85, 0),
                CGEventFlags::empty(),
            );
        } else if interrupt == Some("drag") {
            let grab = point(viewport.center().x, viewport.top() + px(1.));
            dispatch_mouse(window, cx, mouse_down(grab, Modifiers::default()));
            pointer(cx, grab - point(px(2.), px(0.)), Some(MouseButton::Left));
            assert_protected(cx, "sub-threshold drag");
            let end = grab - point(px(90.), px(0.));
            pointer(cx, end, Some(MouseButton::Left));
            dispatch_mouse(window, cx, mouse_up(end));
        } else if matches!(interrupt, Some("click" | "stationary-click")) {
            let terminal = old_terminal_position(cx);
            if interrupt == Some("click") {
                pointer(cx, terminal, None);
            }
            click(native_handle, cx, MouseButton::Left, terminal);
            let new_still_focused = window
                .update(cx, |view, _, _| view.level_focus() == Some(NEW))
                .unwrap();
            assert_eq!(new_still_focused, interrupt == Some("stationary-click"));
        }
        if interrupt.is_some() {
            let stopped = offset(cx);
            assert!(
                window
                    .update(cx, |view, _, _| view.new_card_reveal.is_none())
                    .unwrap(),
                "{interrupt:?} did not interrupt the reveal"
            );
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            paint(cx);
            if interrupt != Some("click") {
                assert_eq!(offset(cx), stopped);
            }
            window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
            println!("New card interrupted immediately by {}", interrupt.unwrap());
            return;
        }
    }
    let bounds = loop {
        let bounds = paint(cx);
        if window
            .update(cx, |view, _, _| view.new_card_reveal.is_none())
            .unwrap()
        {
            break bounds;
        }
        assert!(
            started.elapsed() < Duration::from_millis(750),
            "{entry} stalled"
        );
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
    };
    let painted = bounds[&format!("session-header-{NEW}")];
    assert!(
        painted.left() >= viewport.left() - px(1.) && painted.right() <= viewport.right() + px(1.),
        "{entry}, dynamic={dynamic}: new card {painted:?} clipped by {viewport:?}"
    );
    assert!(
        offset(cx) < px(-1200.),
        "{entry}: did not cross the old cards"
    );
    assert!(
        window
            .update(cx, |view, _, _| view
                .carousel_mounted_terminals
                .contains(NEW))
            .unwrap()
    );
    if let Some(request_id) = request_id {
        reply(cx, "rescueSessionWithHandoffResult", request_id);
        assert_eq!(
            focus_commands(),
            0,
            "delivery must not refocus the new card"
        );
    }
    println!(
        "Reveal {entry}, dynamic={dynamic}: {} ms, tail visible at {:.0}px",
        started.elapsed().as_millis(),
        -f32::from(offset(cx))
    );
    if let Some((dir, theme)) = capture {
        let number: isize = unsafe {
            let native: id = msg_send![ns_view, window];
            let _: () = msg_send![ns_view, displayLayer: nil];
            msg_send![native, windowNumber]
        };
        let theme = if theme == ThemePreference::Dark {
            "dark"
        } else {
            "light"
        };
        let path = dir.join(format!("canvas-new-card-{theme}.png"));
        cx.background_executor()
            .timer(Duration::from_millis(160))
            .await;
        crate::window_capture::capture_png(number, &path).unwrap();
        println!("Captured {}", path.display());
    }
    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
}

pub(super) fn run(mode: String) {
    let fixture_root = (mode == "test").then(live_wiring::prepare);
    Application::new().with_assets(NativeAssets).run(move |cx| {
        if matches!(mode.as_str(), "new-card-reveal" | "new-card-capture") {
            cx.spawn(async move |cx| {
                if mode == "new-card-reveal" {
                    for dynamic in [true, false] {
                        for entry in ["toolbar", "shortcut", "peer", "sibling", "child", "rescue"] {
                            check_new_card_reveal(cx, entry, dynamic, None, None).await;
                        }
                    }
                    check_new_card_reveal(cx, "rescue", true, Some("scene"), None).await;
                    if !reduced_motion() {
                        for interrupt in ["wheel", "drag", "click", "stationary-click"] {
                            check_new_card_reveal(cx, "toolbar", true, Some(interrupt), None).await;
                        }
                    }
                }
                if let Some(output) = std::env::var_os("MATOU_NEW_CARD_CAPTURE") {
                    let output = PathBuf::from(output);
                    for theme in [ThemePreference::Light, ThemePreference::Dark] {
                        check_new_card_reveal(cx, "toolbar", true, None, Some((&output, theme)))
                            .await;
                    }
                }
                cx.update(|cx| cx.quit()).unwrap();
            })
            .detach();
        } else if mode == "card-layout" {
            cx.spawn(async move |mut cx| {
                check_card_layout_drag(&mut cx).await;
                cx.update(|cx| cx.quit()).unwrap();
            })
            .detach();
        } else if let Some(root) = fixture_root {
            cx.spawn(async move |cx| {
                check_sidebar_pointer(cx);
                for width in [700., 720., 900., 1200.] {
                    check_layout(cx, width);
                }
                verify_carousel_narrow(cx);
                verify_carousel_focus(cx).await;
                live_wiring::verify_canvas_mount_output(cx, root).await;
                cx.update(|cx| cx.quit()).unwrap();
            })
            .detach();
        } else {
            let (case, width) = mode.split_once(':').expect("expected case:width");
            open_visible(cx, width.parse().unwrap(), case);
            cx.activate(true);
        }
    });
}
