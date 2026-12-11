//! Hidden GPUI interaction and offline Runtime wiring probe.
#[cfg(all(target_os = "macos", debug_assertions))]
pub use matou_native_desktop::{
    assets, macos, recovery_water_view, rename_input, tab_dialog_style, workspace_drag,
};

#[cfg(all(target_os = "macos", debug_assertions))]
#[path = "support/window_capture.rs"]
mod window_capture;

#[cfg(all(target_os = "macos", debug_assertions))]
#[path = "../src/carousel_motion.rs"]
mod carousel_motion;
#[cfg(all(target_os = "macos", debug_assertions))]
#[path = "../src/history_view.rs"]
mod history_view;
#[cfg(all(target_os = "macos", debug_assertions))]
#[path = "../src/provider_settings.rs"]
mod provider_settings;
#[cfg(all(target_os = "macos", debug_assertions))]
#[path = "support/runtime_probe.rs"]
mod runtime_bridge;
#[cfg(all(target_os = "macos", debug_assertions))]
#[path = "../src/settings_shell.rs"]
mod settings_shell;
#[cfg(all(target_os = "macos", debug_assertions))]
#[path = "../src/sidebar_scrollbar.rs"]
mod sidebar_scrollbar;
#[cfg(all(target_os = "macos", debug_assertions))]
#[path = "../src/terminal_input.rs"]
mod terminal_input;
#[cfg(all(target_os = "macos", debug_assertions))]
#[path = "../src/terminal_scrollbar.rs"]
mod terminal_scrollbar;
#[cfg(all(target_os = "macos", debug_assertions))]
#[allow(dead_code)]
mod terminal_surface {
    include!("../src/terminal_surface.rs");

    impl TerminalSurface {
        pub(crate) fn scrollbar_track_center_for_split_probe(&self) -> Point<Pixels> {
            let bounds = self.scrollbar_bounds.expect("painted terminal scrollport");
            point(bounds.right() - px(2.5), bounds.center().y)
        }

        pub(crate) fn scrollport_hovered_for_split_probe(&self) -> bool {
            self.scrollport_hovered
        }

        pub(crate) fn screen_contains_for_canvas_probe(&self, expected: &str) -> bool {
            self.screen.as_ref().is_some_and(|screen| {
                screen.cells.chunks(screen.cols.max(1)).any(|row| {
                    let line: String = row.iter().map(|cell| cell.text.as_str()).collect();
                    line.contains(expected)
                })
            })
        }

        pub(crate) fn grid_bounds_for_canvas_probe(&self) -> Option<Bounds<Pixels>> {
            self.grid.map(|grid| grid.bounds)
        }

        pub(crate) fn assert_no_terminal_drag_for_split_probe(&self) {
            assert!(!self.selecting, "divider started a terminal selection");
            assert!(
                self.scrollbar_drag.is_none(),
                "divider started a scrollbar drag"
            );
        }

        pub(crate) fn reveal_readme_transcript(&self) {
            let history = self
                .session_history
                .as_ref()
                .expect("terminal history is open");
            assert!(history.live() && history.ready);
            history.list.scroll_to(gpui::ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
        }
    }
}
#[cfg(all(target_os = "macos", debug_assertions))]
#[path = "../src/ui_text.rs"]
mod ui_text;

#[cfg(all(target_os = "macos", debug_assertions))]
#[allow(dead_code)]
mod workspace {
    include!("../src/workspace.rs");

    mod live_wiring {
        include!("support/live_wiring_probe.rs");
    }

    mod canvas_cards {
        include!("support/canvas_cards_probe.rs");
    }

    mod readme_capture {
        include!("support/readme_capture.rs");
    }

    use crate::assets::NativeAssets;
    use matou_native_core::link_routing::ControlledBrowserFailure;
    use matou_native_desktop::{
        card_context_menu::CardMenuAction,
        detach_window::probe_detached_header,
        egress_panel::{
            EgressExit, EgressFamily, EgressFamilyStatus, EgressState, EgressStatus,
            EgressTransition, EgressViolation,
        },
        update_popover::{
            UpdateAction, UpdateInstallMode, UpdateProgress, UpdateRelease, UpdateStatus,
        },
    };
    use serde_json::json;
    use workspace_wiring::{LinkOpenTarget, capture_wiring_bounds};

    const A: &str = "shell-a";
    const B: &str = "shell-b";
    const TEAM: &str = "teammate";
    const FIXTURE_BOARD_CARD: &str = "board-card:workspace:task";

    fn graph() -> Value {
        json!({"sceneId":"main", "workspaceSessionCount":3, "nodes":[
            {"sessionId":A, "currentMode":"shell", "title":"First shell", "workStatus":"idle"},
            {"sessionId":B, "currentMode":"shell", "title":"Second shell", "workStatus":"idle"},
            {"sessionId":TEAM, "currentMode":"agent-team-member", "title":"Teammate", "workStatus":"running", "latestLines":["Working on the report"]}
        ]})
    }

    fn install_fixture(view: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
        view.hide_wiring_children_for_probe();
        view.runtime_generation = 1;
        view.transport_connected = true;
        view.domain_ready = true;
        let task = json!({
            "id":"task", "workspaceId":"workspace", "title":"Fixture task", "status":"open",
            "executionContextId":"local", "sortKey":"a", "isPinned":false, "pinSortKey":"",
            "lastOpenedAt":0, "createdAt":0, "updatedAt":0, "version":1
        });
        let workspace = json!({
            "id":"workspace", "name":"Fixture workspace", "rootDirectory":".", "taskOrder":["task"],
            "isDefault":true, "isPinned":false, "pinSortKey":"", "lastOpenedAt":0,
            "createdAt":0, "updatedAt":0, "version":1
        });
        let scene = json!({
            "id":"main", "taskId":"task", "name":"Fixture canvas", "mode":"terminal", "titlePinned":false,
            "sortKey":"a", "layoutRevision":0, "createdAt":0, "updatedAt":0
        });
        view.apply_workspaces(vec![serde_json::from_value(workspace.clone()).unwrap()], cx);
        view.apply_tasks(vec![serde_json::from_value(task.clone()).unwrap()], cx);
        view.apply(BridgeEvent::Runtime {
            generation: 1,
            event: Event::Navigation {
                hierarchy: serde_json::from_value(json!({
                    "workspace":workspace, "task":task, "scene":scene,
                    "session":{"id":A,"taskId":"task","executionContextId":"local","kind":"shell","status":"active",
                    "title":"First shell","cwd":".","createdAt":0,"updatedAt":0,"lastActivityAt":0,"version":1},
                    "navigation":{"windowId":"wiring-probe","activeWorkspaceId":"workspace","taskByWorkspace":{},
                    "sceneByTask":{},"sessionByScene":{}}
                })).unwrap(),
                scenes: vec![serde_json::from_value(scene).unwrap()],
                graph: graph(),
                geometry: vec![],
            },
        }, window, cx);
        for id in [A, B] {
            view.session_frames.insert(id.into());
            // This fixture starts with shells that have already displayed their first prompt.
            view.first_frame_content.insert(id.into());
            view.recovery.insert(id.into(), RecoveryState::Ready);
        }
        view.sync_terminal_input(window, cx);
        window.focus(&view.control_focus["sidebar-board"]);
    }

    type Handle = WindowHandle<Workspace>;

    fn draw(window: AnyWindowHandle, cx: &mut AsyncApp) -> HashMap<String, Bounds<Pixels>> {
        capture_wiring_bounds(|| {
            window
                .update(cx, |_, window, cx| {
                    assert!(!crate::macos::is_window_visible(window).unwrap());
                    window.refresh();
                    window.draw(cx).clear();
                })
                .unwrap()
        })
    }

    fn press(window: Handle, cx: &mut AsyncApp, key: &str) {
        dispatch_key(window.into(), cx, key);
    }

    fn dispatch_key(window: AnyWindowHandle, cx: &mut AsyncApp, key: &str) -> bool {
        window
            .update(cx, |_, window, cx| {
                window.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx)
            })
            .unwrap()
    }

    fn native_view(handle: AnyWindowHandle, cx: &mut AsyncApp) -> (cocoa::base::id, Size<Pixels>) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        handle
            .update(cx, |_, window, _| {
                let RawWindowHandle::AppKit(handle) =
                    HasWindowHandle::window_handle(window).unwrap().as_raw()
                else {
                    unreachable!("macOS window");
                };
                (
                    handle.ns_view.as_ptr() as cocoa::base::id,
                    window.viewport_size(),
                )
            })
            .unwrap()
    }

    fn click(
        window: AnyWindowHandle,
        cx: &mut AsyncApp,
        button: MouseButton,
        position: Point<Pixels>,
    ) {
        use cocoa::{
            appkit::{NSEvent, NSEventModifierFlags, NSEventType},
            base::{id, nil},
            foundation::{NSInteger, NSPoint},
        };
        use objc::{msg_send, sel, sel_impl};
        let (view, size) = native_view(window, cx);
        let location = NSPoint::new(f64::from(position.x), f64::from(size.height - position.y));
        // Send directly to the probe window's NSView, bypassing the desktop event queue.
        unsafe {
            let native: id = msg_send![view, window];
            let number: NSInteger = msg_send![native, windowNumber];
            let event = |kind| {
                NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure_(
                nil, kind, location, NSEventModifierFlags::empty(), 0., number, nil, 0, 1, 1.,
            )
            };
            match button {
                MouseButton::Left => {
                    let _: () = msg_send![view, mouseDown: event(NSEventType::NSLeftMouseDown)];
                    let _: () = msg_send![view, mouseUp: event(NSEventType::NSLeftMouseUp)];
                }
                MouseButton::Right => {
                    use core_foundation::base::CFRelease;
                    use core_graphics::{
                        display::CGDisplay,
                        event::{CGEventType, CGMouseButton},
                        geometry::CGPoint,
                    };
                    use std::ffi::c_void;
                    unsafe extern "C" {
                        fn CGEventCreateMouseEvent(
                            source: *const c_void,
                            kind: CGEventType,
                            position: CGPoint,
                            button: CGMouseButton,
                        ) -> *mut c_void;
                    }
                    let position = CGPoint::new(
                        location.x,
                        CGDisplay::main().bounds().size.height - location.y,
                    );
                    let right_event = |kind| {
                        let event = CGEventCreateMouseEvent(
                            std::ptr::null(),
                            kind,
                            position,
                            CGMouseButton::Right,
                        );
                        assert!(!event.is_null());
                        let native = NSEvent::eventWithCGEvent_(nil, event);
                        CFRelease(event);
                        assert_eq!(native.buttonNumber(), 1);
                        native
                    };
                    let _: () =
                        msg_send![view, rightMouseDown: right_event(CGEventType::RightMouseDown)];
                    let _: () =
                        msg_send![view, rightMouseUp: right_event(CGEventType::RightMouseUp)];
                }
                _ => unreachable!(),
            }
        }
    }

    fn close_native(window: AnyWindowHandle, cx: &mut AsyncApp) {
        use cocoa::base::{id, nil};
        use objc::{msg_send, sel, sel_impl};
        let (view, _) = native_view(window, cx);
        unsafe {
            let native: id = msg_send![view, window];
            let _: () = msg_send![native, performClose: nil];
        }
    }

    fn overlay(window: Handle, cx: &mut AsyncApp, expected: Option<&str>) {
        window
            .update(cx, |view, _, _| {
                assert_eq!(view.wiring_overlay_for_probe(), expected)
            })
            .unwrap();
    }

    fn assert_terminal_input(
        window: Handle,
        sink: &crate::runtime_bridge::ProbeReceiver,
        cx: &mut AsyncApp,
        id: &str,
    ) {
        draw(window.into(), cx);
        window
            .update(cx, |view, window, cx| {
                assert!(view.terminals[id].read(cx).focus.is_focused(window), "{id}");
                assert!(!view.control_focus["graph"].is_focused(window));
            })
            .unwrap();
        press(window, cx, "x");
        press(window, cx, "enter");
        let input: Vec<_> = std::iter::from_fn(|| sink.try_recv().ok())
            .filter_map(|command| match command {
                Command::Input {
                    session_id, bytes, ..
                } => {
                    assert_eq!(session_id, id);
                    Some(bytes)
                }
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(input, b"x\r");
    }

    fn card_bounds(window: Handle, cx: &mut AsyncApp, id: &str) -> Bounds<Pixels> {
        window
            .update(cx, |view, _, _| {
                let index = view.order.iter().position(|card| card == id).unwrap();
                let mut bounds = view
                    .carousel_scroll
                    .bounds_for_item(index)
                    .expect("drawn card");
                bounds.origin += view.carousel_scroll.offset();
                bounds
            })
            .unwrap()
    }

    fn card_header(window: Handle, cx: &mut AsyncApp, id: &str) -> Point<Pixels> {
        card_bounds(window, cx, id).origin + point(px(32.), px(20.))
    }

    fn card_action(window: Handle, cx: &mut AsyncApp, id: &str, action: CardMenuAction) {
        draw(window.into(), cx);
        let header = card_header(window, cx, id);
        click(window.into(), cx, MouseButton::Right, header);
        overlay(window, cx, Some("card menu"));
        window
            .update(cx, |view, _, cx| {
                view.select_card_menu_action_for_probe(action, cx);
            })
            .unwrap();
        draw(window.into(), cx);
        press(window, cx, "enter");
        overlay(window, cx, None);
    }

    fn frozen_status() -> EgressStatus {
        EgressStatus {
            state: EgressState::Abnormal,
            families: vec![EgressFamilyStatus {
                family: EgressFamily::Anthropic,
                state: EgressState::Abnormal,
                exit: None,
                baseline: None,
                violation: Some(EgressViolation::Mainland),
                overridden: false,
                frozen_session_ids: vec![A.into()],
            }],
            checks: vec![],
            rule_mode: Default::default(),
            protection_enabled: true,
            session_families: HashMap::from([(A.into(), EgressFamily::Anthropic)]),
            session_family_sets: HashMap::new(),
            checked_at: Some((9, 21)),
            last_transition: Some(EgressTransition::Frozen),
        }
    }

    fn open_probe_at(
        cx: &mut AsyncApp,
        width: f32,
    ) -> (Handle, crate::runtime_bridge::ProbeReceiver) {
        open_probe_window(cx, width, None)
    }

    fn open_probe_window(
        cx: &mut AsyncApp,
        width: f32,
        title: Option<&str>,
    ) -> (Handle, crate::runtime_bridge::ProbeReceiver) {
        cx.update(|cx| {
            let (commands, sink) = crate::runtime_bridge::probe_channel();
            let (_, events) = async_channel::unbounded();
            let bounds = Bounds::centered(None, size(px(width), px(780.)), cx);
            let handle = cx
                .open_window(
                    WindowOptions {
                        show: title.is_some(),
                        focus: title.is_some(),
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        ..Default::default()
                    },
                    |window, cx| {
                        cx.new(|cx| Workspace::with_launch_options(commands, events, window, cx, None))
                    },
                )
                .unwrap();
            handle.update(cx, install_fixture).unwrap();
            if let Some(title) = title {
                handle
                    .update(cx, |_, window, _| window.set_window_title(title))
                    .unwrap();
            }
            (handle, sink)
        })
        .unwrap()
    }

    fn trigger_point(window: Handle, cx: &mut AsyncApp, egress: bool) -> Point<Pixels> {
        window
            .update(cx, |view, _, _| view.trigger_for_probe(egress).center())
            .unwrap()
    }

    fn verify_theme_shortcut(
        window: Handle,
        sink: &crate::runtime_bridge::ProbeReceiver,
        cx: &mut AsyncApp,
        root: &std::path::Path,
    ) {
        write_theme_preference(root, ThemePreference::Light).unwrap();
        window
            .update(cx, |view, window, cx| {
                view.data_root = Some(root.to_path_buf());
                view.theme.set_preference(ThemePreference::Light);
                view.apply_theme_palette(cx);
                window.focus(&view.terminals[A].read(cx).focus);
            })
            .unwrap();
        while sink.try_recv().is_ok() {}
        for (preference, expected) in [
            (ThemePreference::Dark, AppTheme::Dark),
            (ThemePreference::Light, AppTheme::Light),
            (ThemePreference::Dark, AppTheme::Dark),
            (ThemePreference::Light, AppTheme::Light),
        ] {
            press(window, cx, "cmd-i");
            let chrome = crate::settings_shell::probe_language_zone(|| {
                draw(window.into(), cx);
            })
            .workspace_surfaces;
            let colors = [
                chrome.sidebar.expect("sidebar rendered"),
                chrome.topbar.expect("topbar rendered"),
                chrome.footer.expect("footer rendered"),
                chrome.card.expect("card rendered"),
                chrome.card_header.expect("card header rendered"),
            ];
            if expected == AppTheme::Light {
                assert_eq!(
                    colors,
                    [
                        rgb(0xf2f2f5), // Over the original AppKit sidebar material.
                        rgb(0xffffff),
                        rgb(0xffffff),
                        rgb(0xfcfcfd),
                        rgb(0xffffff),
                    ],
                );
            } else {
                let palette = expected.palette();
                assert_eq!(
                    colors,
                    [
                        rgba(palette.sidebar.background),
                        rgba(palette.tabs.bar),
                        rgba(palette.footer.background),
                        rgba(palette.cards.background),
                        rgba(palette.cards.header),
                    ],
                );
                for color in colors {
                    assert_eq!(color.a, 1.);
                    assert_ne!(color, rgb(0xffffff));
                    assert_ne!(color, rgb(0xeae9e4));
                }
            }
            window
                .update(cx, |view, window, cx| {
                    assert_eq!(view.theme.effective(), expected);
                    assert!(view.terminals[A].read(cx).focus.is_focused(window));
                })
                .unwrap();
            assert_eq!(read_theme_preference(root).unwrap(), preference);
            let commands = std::iter::from_fn(|| sink.try_recv().ok()).collect::<Vec<_>>();
            assert!(commands.iter().any(|command| matches!(
                command,
                Command::Theme { session_id, theme }
                    if session_id == A && *theme == expected.palette().terminal
            )));
        }
        for key in ["cmd-shift-i", "cmd-alt-i", "ctrl-i"] {
            press(window, cx, key);
            assert_eq!(read_theme_preference(root).unwrap(), ThemePreference::Light);
        }
        assert!(
            !std::iter::from_fn(|| sink.try_recv().ok())
                .any(|command| matches!(command, Command::Theme { .. }))
        );
        window
            .update(cx, |view, _, _| view.data_root = None)
            .unwrap();
        println!(
            "theme shortcut: four Cmd+I toggles verify shell colors, preserve terminal focus and persist theme.json"
        );
    }

    fn verify_detached_theme_shortcut(
        main: Handle,
        children: [AnyWindowHandle; 2],
        sink: &crate::runtime_bridge::ProbeReceiver,
        cx: &mut AsyncApp,
        root: &std::path::Path,
    ) {
        write_theme_preference(root, ThemePreference::Light).unwrap();
        let (focuses, dag) = main
            .update(cx, |view, window, cx| {
                view.data_root = Some(root.to_path_buf());
                let mut graph = view.graph.clone();
                graph["edges"] = json!([]);
                for node in graph["nodes"].as_array_mut().unwrap() {
                    node["cwd"] = json!(".");
                }
                let dag = DagWindow::open(&graph, A, None, view.locale, false, false, window, cx)
                    .expect("open hidden DAG");
                view.dag_window = Some(dag);
                (
                    [A, B].map(|id| view.terminals[id].read(cx).focus.clone()),
                    dag,
                )
            })
            .unwrap();
        draw(dag.into(), cx);
        dag.update(cx, |view, window, cx| {
            view.probe_canvas().1.update(cx, |canvas, cx| {
                assert!(!canvas.dark_for_probe());
                canvas.focus_search(window, cx);
            });
        })
        .unwrap();
        for (child, focus) in children.into_iter().zip(&focuses) {
            draw(child, cx);
            child
                .update(cx, |_, window, _| assert!(focus.is_focused(window)))
                .unwrap();
        }
        while sink.try_recv().is_ok() {}
        let verify_theme = |preference: ThemePreference, cx: &mut AsyncApp| {
            let (expected, header, topbar) = if preference == ThemePreference::Dark {
                (
                    AppTheme::Dark,
                    0x11151c,
                    rgba(AppTheme::Dark.palette().tabs.bar),
                )
            } else {
                (AppTheme::Light, 0xffffff, rgb(0xffffff))
            };
            assert_eq!(read_theme_preference(root).unwrap(), preference);
            assert_eq!(
                main.update(cx, |view, _, _| view.theme.effective())
                    .unwrap(),
                expected,
            );
            let chrome = crate::settings_shell::probe_language_zone(|| {
                draw(main.into(), cx);
            });
            assert_eq!(chrome.workspace_surfaces.topbar, Some(topbar));
            let terminal_theme = expected.palette().terminal;
            for (child, focus) in children.into_iter().zip(&focuses) {
                let background = crate::terminal_surface::probe_terminal_background(|| {
                    let (_, color) = probe_detached_header(|| {
                        draw(child, cx);
                    })
                    .expect("detached header rendered");
                    assert_eq!(color, rgb(header));
                });
                assert_eq!(background, Some(terminal_theme.background));
                child
                    .update(cx, |_, window, _| assert!(focus.is_focused(window)))
                    .unwrap();
            }
            draw(dag.into(), cx);
            dag.update(cx, |view, window, cx| {
                let canvas = view.probe_canvas().1;
                let canvas = canvas.read(cx);
                assert_eq!(canvas.dark_for_probe(), expected == AppTheme::Dark);
                assert!(canvas.search_focused(window, cx));
            })
            .unwrap();
            let commands = std::iter::from_fn(|| sink.try_recv().ok()).collect::<Vec<_>>();
            for id in [A, B] {
                assert!(commands.iter().any(|command| matches!(
                    command,
                    Command::Theme { session_id, theme } if session_id == id && *theme == terminal_theme
                )));
            }
            assert!(
                commands
                    .iter()
                    .all(|command| !matches!(command, Command::Input { .. }))
            );
        };
        for (source, preference) in [
            (children[0], ThemePreference::Dark),
            (children[0], ThemePreference::Light),
            (main.into(), ThemePreference::Dark),
            (children[1], ThemePreference::Light),
        ] {
            assert!(dispatch_key(source, cx, "cmd-i"));
            verify_theme(preference, cx);
        }
        assert!(!dispatch_key(children[0], cx, "cmd-shift-i"));
        assert!(!dispatch_key(children[0], cx, "cmd-alt-i"));
        assert_eq!(read_theme_preference(root).unwrap(), ThemePreference::Light);
        assert!(
            !std::iter::from_fn(|| sink.try_recv().ok())
                .any(|command| matches!(command, Command::Theme { .. }))
        );
        for preference in [ThemePreference::Dark, ThemePreference::Light] {
            main.update(cx, |view, window, cx| {
                view.toggle_settings(window, cx);
                view.settings.as_ref().unwrap().0.update(cx, |_, cx| {
                    cx.emit(SettingsShellEvent::SaveTheme(preference));
                });
            })
            .unwrap();
            main.update(cx, |view, window, cx| view.close_settings(window, cx))
                .unwrap();
            verify_theme(preference, cx);
        }
        dag.update(cx, |_, window, _| window.remove_window())
            .unwrap();
        main.update(cx, |view, _, _| {
            view.dag_window = None;
            view.data_root = None;
        })
        .unwrap();
        println!(
            "detached theme shortcut: Cmd+I and Settings synchronize the main window, both child headers and terminal palettes, and DAG; focus and theme.json verified; Cmd+Shift+I/Alt+Cmd+I unhandled"
        );
    }

    fn verify_sidebar_return(cx: &mut AsyncApp) {
        let (window, sink) = open_probe_at(cx, 1260.);
        let click_toolbar = |cx: &mut AsyncApp, board: bool| {
            let board_center = draw(window.into(), cx)["sidebar-board"].center();
            let position = if board {
                board_center
            } else {
                point(px(NOTIFICATION_UI_SIDEBAR_WIDTH - 32.), board_center.y)
            };
            click(window.into(), cx, MouseButton::Left, position);
        };
        let open_editor = |cx: &mut AsyncApp| {
            window
                .update(cx, |view, window, cx| {
                    view.settings.as_ref().unwrap().0.update(cx, |shell, cx| {
                        shell.probe_open_provider_value(
                            json!({
                                "id": "api", "name": "Fixture provider", "cli": "claude-code",
                                "kind": "api", "endpoint": "https://provider.example.test",
                            }),
                            window,
                            cx,
                        );
                        assert!(shell.diagnostics_dialog().is_some());
                    });
                })
                .unwrap();
        };
        let assert_view = |cx: &mut AsyncApp, settings, board, case: &str| {
            window
                .update(cx, |view, _, _| {
                    assert_eq!(view.settings.is_some(), settings, "{case}: settings");
                    assert_eq!(view.wiring.board_open, board, "{case}: board");
                })
                .unwrap();
        };

        for (board, editor) in [(true, false), (false, false), (false, true)] {
            for key in [None, Some("enter"), Some("space")] {
                let case = format!("task activation: board={board}, editor={editor}, key={key:?}");
                click_toolbar(cx, board);
                assert_view(cx, !board, board, "open starting view");
                if editor {
                    open_editor(cx);
                    click_toolbar(cx, false);
                    assert_view(cx, true, false, "settings toggle with editor open");
                }
                draw(window.into(), cx);
                let task = window
                    .update(cx, |view, window, _| {
                        if key.is_some() {
                            window.focus(&view.task_controls["task"][0]);
                        }
                        let bounds = view.task_bounds["task"];
                        point(bounds.left() + px(24.), bounds.center().y)
                    })
                    .unwrap();
                while sink.try_recv().is_ok() {}
                if let Some(key) = key {
                    press(window, cx, key);
                } else {
                    click(window.into(), cx, MouseButton::Left, task);
                }
                assert_view(cx, false, false, &case);
                let commands: Vec<_> = std::iter::from_fn(|| sink.try_recv().ok()).collect();
                assert_eq!(
                    commands
                        .iter()
                        .filter(|command| matches!(command,
                            Command::SelectTask { task_id } if task_id == "task"
                        ))
                        .count(),
                    1,
                    "{case}: SelectTask"
                );
                if !board {
                    assert!(
                        commands.iter().any(|command| matches!(
                            command,
                            Command::CloseSubscriptionSettings { .. }
                        )),
                        "{case}: settings subscription released"
                    );
                }
                assert_terminal_input(window, &sink, cx, A);
                if board {
                    let restored = card_bounds(window, cx, A);
                    assert!(restored.size.width > px(0.) && restored.size.height > px(0.));
                    window
                        .update(cx, |view, _, _| assert_eq!(view.level_focus(), Some(A)))
                        .unwrap();
                }
            }
        }

        for editor in [false, true] {
            click_toolbar(cx, false);
            if editor {
                open_editor(cx);
            }
            click_toolbar(cx, true);
            assert_view(cx, false, true, "settings to board");
            window
                .update(cx, |view, window, _| {
                    assert!(view.control_focus["sidebar-board"].is_focused(window));
                })
                .unwrap();
            click_toolbar(cx, false);
            assert_view(cx, true, false, "board to settings");
            click_toolbar(cx, false);
            assert_view(cx, false, false, "close settings after board");
            assert_terminal_input(window, &sink, cx, A);
        }

        for board in [false, true] {
            click_toolbar(cx, board);
            assert_view(cx, !board, board, "open notification starting view");
            window
                .update(cx, |view, _, _| {
                    view.notifications.push(
                        &json!({
                            "eventId": "sidebar-return", "workspaceId": "workspace",
                            "taskId": "task", "sceneId": "main", "sessionId": B,
                            "title": "Fixture notification", "body": "Second shell is ready",
                            "sound": false,
                        }),
                        Some(A),
                        1,
                    );
                })
                .unwrap();
            let bell = point(
                px(NOTIFICATION_UI_BELL_LEFT + NOTIFICATION_UI_BELL_SIZE / 2.),
                px(NOTIFICATION_UI_BELL_TOP + NOTIFICATION_UI_BELL_SIZE / 2.),
            );
            draw(window.into(), cx);
            click(window.into(), cx, MouseButton::Left, bell);
            draw(window.into(), cx);
            window
                .update(cx, |view, _, _| {
                    assert!(view.notification_open);
                    assert_eq!(view.notifications.entries.len(), 1);
                })
                .unwrap();
            while sink.try_recv().is_ok() {}
            click(
                window.into(),
                cx,
                MouseButton::Left,
                point(px(90.), px(115.)),
            );
            assert_view(cx, false, false, "notification to canvas");
            assert!(std::iter::from_fn(|| sink.try_recv().ok()).any(|command| matches!(
                command,
                Command::FocusSession { scene_id, session_id } if scene_id == "main" && session_id == B
            )));
            window
                .update(cx, |view, window, cx| {
                    let mut hierarchy = view.hierarchy.clone().unwrap();
                    hierarchy.session.as_mut().unwrap().id = B.into();
                    let scenes = view.scenes.clone();
                    view.apply(
                        BridgeEvent::Runtime {
                            generation: 1,
                            event: Event::Navigation {
                                hierarchy,
                                scenes,
                                graph: graph(),
                                geometry: vec![],
                            },
                        },
                        window,
                        cx,
                    );
                    assert_eq!(view.focused.as_deref(), Some(B));
                    assert!(!view.notification_open);
                    assert!(
                        view.notifications
                            .entries
                            .iter()
                            .all(|entry| entry.event_id != "sidebar-return")
                    );
                    view.clear_notifications(cx);
                    install_fixture(view, window, cx);
                })
                .unwrap();
        }
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        println!(
            "sidebar return: task click, Enter and Space; settings editor and subscription cleanup, board/settings toggles, notification jumps and terminal focus"
        );
    }

    async fn verify_board_card_return(window: Handle, cx: &mut AsyncApp) {
        window
            .update(cx, |view, window, cx| {
                view.open_search(window, cx);
                view.search.as_mut().unwrap().query = "keep this query".into();
                window.focus(&view.control_focus["sidebar-board"]);
            })
            .unwrap();
        draw(window.into(), cx);
        let board_toggle = draw(window.into(), cx)["sidebar-board"].center();
        click(window.into(), cx, MouseButton::Left, board_toggle);
        draw(window.into(), cx);
        cx.background_executor()
            .timer(Duration::from_millis(220))
            .await;
        let card = draw_board(window, cx)[FIXTURE_BOARD_CARD];
        window
            .update(cx, |view, _, cx| {
                assert!(view.graph["workspaceSessionCountByTask"].is_null());
                let board = view.board_view_for_probe().unwrap();
                assert_eq!(
                    board.columns[0].cards[0].session_count,
                    view.locale.text("0 个会话", "0 sessions")
                );
                view.graph["workspaceSessionCountByTask"] = json!({"task": 13});
                cx.notify();
            })
            .unwrap();
        let many_sessions = draw_board(window, cx)[FIXTURE_BOARD_CARD];
        assert_eq!(many_sessions.size.height, card.size.height);
        window
            .update(cx, |view, _, _| {
                let board = view.board_view_for_probe().unwrap();
                assert_eq!(
                    board.columns[0].cards[0].session_count,
                    view.locale.text("13 个会话", "13 sessions")
                );
            })
            .unwrap();
        click(window.into(), cx, MouseButton::Left, many_sessions.center());
        window
            .update(cx, |view, _, _| {
                assert!(view.wiring.board_open);
                assert_eq!(view.level_focus(), Some(A));
            })
            .unwrap();
        let board_toggle = draw(window.into(), cx)["sidebar-board"].center();
        click(window.into(), cx, MouseButton::Left, board_toggle);
        window
            .update(cx, |view, _, _| {
                assert!(!view.wiring.board_open);
                assert_eq!(view.level_focus(), Some(A));
                let search = view.search.as_ref().unwrap();
                assert!(search.open);
                assert_eq!(search.query, "keep this query");
                view.graph
                    .as_object_mut()
                    .unwrap()
                    .remove("workspaceSessionCountByTask");
            })
            .unwrap();
        window
            .update(cx, |view, window, cx| {
                view.close_search(window, cx);
                view.pending_focus = None;
                view.level_focus_request = None;
                view.focused = Some(A.into());
                view.refresh_level(cx);
                window.focus(&view.control_focus["sidebar-board"]);
            })
            .unwrap();
        draw(window.into(), cx);
        println!(
            "board: 0 and 13 sessions paint at the same height; card click stays on board; return preserves search and canvas selection"
        );
    }

    async fn verify(cx: &mut AsyncApp, fixture_root: &std::path::Path) {
        let (window, sink) = open_probe_at(cx, 1260.);
        draw(window.into(), cx);
        for key in ["cmd-/", "cmd-?"] {
            press(window, cx, key);
            overlay(window, cx, Some("shortcuts"));
            draw(window.into(), cx);
            press(window, cx, "escape");
            overlay(window, cx, None);
            window
                .update(cx, |view, window, _| {
                    assert!(view.control_focus["sidebar-board"].is_focused(window))
                })
                .unwrap();
            draw(window.into(), cx);
        }
        window
            .update(cx, |view, window, cx| {
                window.focus(&view.terminals[A].read(cx).focus)
            })
            .unwrap();
        draw(window.into(), cx);
        press(window, cx, "ctrl-/");
        press(window, cx, "/");
        overlay(window, cx, None);
        verify_theme_shortcut(window, &sink, cx, &fixture_root.join("theme-shortcut"));
        assert!(!draw(window.into(), cx).contains_key("shortcut-help"));
        press(window, cx, "cmd-/");
        overlay(window, cx, Some("shortcuts"));
        draw(window.into(), cx);
        press(window, cx, "escape");
        overlay(window, cx, None);
        assert_terminal_input(window, &sink, cx, A);

        for outside in [true, false] {
            press(window, cx, "cmd-/");
            overlay(window, cx, Some("shortcuts"));
            draw(window.into(), cx);
            cx.background_executor()
                .timer(Duration::from_millis(220))
                .await;
            draw(window.into(), cx);
            let point = if outside {
                point(px(14.), px(80.))
            } else {
                point(px(998.), px(87.))
            };
            click(window.into(), cx, MouseButton::Left, point);
            overlay(window, cx, None);
        }
        println!(
            "shortcuts: Mod+/ and Mod+?, close button, Escape, backdrop and restored terminal focus"
        );

        let account = draw(window.into(), cx)["footer-account"].center();
        click(window.into(), cx, MouseButton::Left, account);
        overlay(window, cx, Some("accounts"));
        let request_id = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::GetClaudeAccounts { request_id } => Some(request_id),
                _ => None,
            })
            .expect("accounts open the dedicated local roster");
        let mut state = json!({
            "currentId":"first", "accounts":[
                {"id":"first","name":"001","email":"aa•••@example.invalid","needsLogin":true},
                {"id":"second","name":"gmail","email":"gm•••@example.invalid","needsLogin":false,
                 "usage":{"checkedAt":1800000000000_u64,"stale":true,
                    "fiveHour":{"used":90,"resetsAt":"2099-01-01T00:00:00Z"}}}
            ], "rememberScope":true, "renewedIds":[], "loginCodeSubmitted":false, "switched":false
        });
        let supply = |window: Handle, cx: &mut AsyncApp, request_id, state: &Value| {
            window
                .update(cx, |view, window, cx| {
                    view.receive_wiring_reply(
                        "claudeAccountsResult",
                        request_id,
                        &json!({"result":state}),
                        window,
                        cx,
                    );
                })
                .unwrap();
        };
        supply(window, cx, request_id, &state);
        let view = draw(window.into(), cx);
        assert_eq!(view["footer-account-panel"].size.width, px(410.));
        assert!(
            view["claude-account-card-first"].bottom() < view["claude-account-card-second"].top()
        );
        assert!(view.contains_key("claude-account-reauth-first"));

        click(
            window.into(),
            cx,
            MouseButton::Left,
            view["claude-account-refresh"].center(),
        );
        let refresh = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::ClaudeAccountCommand {
                    request_id,
                    action:
                        matou_native_runtime::claude_accounts::ClaudeAccountCommand::RefreshUsage,
                } => Some(request_id),
                _ => None,
            })
            .expect("refresh routes to Claude usage");
        supply(window, cx, refresh, &state);

        let switch = draw(window.into(), cx)["claude-account-switch-second"].center();
        click(window.into(), cx, MouseButton::Left, switch);
        let switched = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::ClaudeAccountCommand {
                    request_id,
                    action:
                        matou_native_runtime::claude_accounts::ClaudeAccountCommand::Switch {
                            id,
                            remember_scope: true,
                        },
                } if id == "second" => Some(request_id),
                _ => None,
            })
            .expect("switch routes to the selected Claude account");
        state["currentId"] = json!("second");
        state["switched"] = json!(true);
        supply(window, cx, switched, &state);
        let manage = draw(window.into(), cx)["footer-manage-accounts"].center();
        click(window.into(), cx, MouseButton::Left, manage);
        assert!(draw(window.into(), cx).contains_key("claude-account-edit-second"));
        press(window, cx, "escape");
        overlay(window, cx, None);
        window
            .update(cx, |view, window, _| {
                assert!(view.control_focus["accounts"].is_focused(window));
            })
            .unwrap();
        println!(
            "accounts: dedicated roster, expired sign-in and quota cards, refresh, switch, manage, Escape and restored trigger focus"
        );

        use matou_native_runtime::claude_accounts::ClaudeAccountCommand as AccountAction;
        let account = draw(window.into(), cx)["footer-account"].center();
        click(window.into(), cx, MouseButton::Left, account);
        overlay(window, cx, Some("accounts"));
        let roster_request = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::GetClaudeAccounts { request_id } => Some(request_id),
                _ => None,
            })
            .expect("reopening refreshes the roster");
        let add = draw(window.into(), cx)["claude-account-add"].center();
        click(window.into(), cx, MouseButton::Left, add);
        let start_login = |window: Handle, cx: &mut AsyncApp| {
            let start = draw(window.into(), cx)["claude-start-login"].center();
            click(window.into(), cx, MouseButton::Left, start);
            let attempt = std::iter::from_fn(|| sink.try_recv().ok())
                .find_map(|command| match command {
                    Command::ClaudeAccountCommand {
                        request_id,
                        action: AccountAction::Login { replace_id: None },
                    } => Some(request_id),
                    _ => None,
                })
                .expect("private window starts login immediately");
            let waiting = draw(window.into(), cx);
            assert!(waiting.contains_key("claude-submit-code"));
            assert!(waiting.contains_key("claude-cancel-login"));
            attempt
        };
        let login = start_login(window, cx);
        state["switched"] = json!(false);
        supply(window, cx, roster_request, &state);
        let mut waiting = state.clone();
        waiting["loginAttemptId"] = json!("fixture-attempt");
        supply(window, cx, login, &waiting);
        assert!(draw(window.into(), cx).contains_key("claude-cancel-login"));

        let mut failed = state.clone();
        failed["error"] = json!("browser-missing");
        supply(window, cx, login, &failed);
        let failed_view = draw(window.into(), cx);
        assert!(failed_view.contains_key("claude-start-login"));
        let panel = failed_view["footer-account-panel"];
        let error = failed_view["claude-account-error"];
        assert!(error.top() >= panel.top() && error.bottom() <= panel.bottom());

        let login = start_login(window, cx);
        let cancel = draw(window.into(), cx)["claude-cancel-login"].center();
        click(window.into(), cx, MouseButton::Left, cancel);
        let cancelled = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::ClaudeAccountCommand {
                    request_id,
                    action: AccountAction::CancelLogin,
                } => Some(request_id),
                _ => None,
            })
            .expect("cancel routes to the worker before the attempt ID arrives");
        supply(window, cx, login, &waiting);
        assert!(draw(window.into(), cx).contains_key("claude-account-add"));
        supply(window, cx, cancelled, &state);
        press(window, cx, "escape");
        println!(
            "accounts: immediate private sign-in, visible browser error and pending cancellation"
        );

        verify_board_card_return(window, cx).await;

        let header = card_header(window, cx, A);
        click(window.into(), cx, MouseButton::Right, header);
        overlay(window, cx, Some("card menu"));
        window
            .update(cx, |view, _, _| {
                let actions = view
                    .wiring_card_menu(A)
                    .items
                    .into_iter()
                    .map(|item| item.action)
                    .collect::<Vec<_>>();
                assert_eq!(
                    actions,
                    [
                        CardMenuAction::Rename,
                        CardMenuAction::RestoreAutomaticTitle,
                        CardMenuAction::OpenDetached
                    ]
                );
            })
            .unwrap();
        draw(window.into(), cx);
        press(window, cx, "escape");
        overlay(window, cx, None);
        window
            .update(cx, |view, window, _| {
                assert!(view.control_focus["sidebar-board"].is_focused(window))
            })
            .unwrap();
        draw(window.into(), cx);
        let header = card_header(window, cx, A);
        click(window.into(), cx, MouseButton::Right, header);
        overlay(window, cx, Some("card menu"));
        draw(window.into(), cx);
        click(
            window.into(),
            cx,
            MouseButton::Left,
            point(px(14.), px(80.)),
        );
        overlay(window, cx, None);
        card_action(window, cx, A, CardMenuAction::Rename);
        window.update(cx, |view, window, cx| {
            assert!(matches!(&view.dialog, Some(TabDialog::RenameSession {session_id, ..}) if session_id == A));
            view.close_dialog(window, cx);
        }).unwrap();
        window
            .update(cx, |view, window, cx| {
                view.request_close_session_by_id(B, window, cx)
            })
            .unwrap();
        assert!(std::iter::from_fn(|| sink.try_recv().ok()).any(|command|
            matches!(command, Command::CloseSessionCard { session_id, .. } if session_id == B)));
        window
            .update(cx, |view, _, _| view.pending_card_action = None)
            .unwrap();
        println!(
            "card menu: right-click, Shell actions, Escape and outside dismissal, focus and rename; close remains available separately"
        );

        card_action(window, cx, A, CardMenuAction::OpenDetached);
        card_action(window, cx, B, CardMenuAction::OpenDetached);
        let (first, second) = window
            .update(cx, |view, _, _| {
                (
                    view.wiring_child_for_probe(A).unwrap(),
                    view.wiring_child_for_probe(B).unwrap(),
                )
            })
            .unwrap();
        assert_ne!(first.window_id(), second.window_id());
        let (left, _) = probe_detached_header(|| {
            draw(first, cx);
        })
        .expect("detached title region rendered");
        assert!(left >= px(76.), "{left:?}");
        verify_detached_theme_shortcut(
            window,
            [first, second],
            &sink,
            cx,
            &fixture_root.join("detached-theme-shortcut"),
        );
        draw(second, cx);
        let mounts = draw(window.into(), cx);
        assert!(
            mounts.contains_key("detached-mount-shell-a")
                && mounts.contains_key("detached-mount-shell-b")
        );
        click(
            window.into(),
            cx,
            MouseButton::Left,
            mounts["detached-mount-shell-a"].center() - point(px(0.), px(35.)),
        );
        window
            .update(cx, |view, window, _| {
                window.focus(&view.control_focus["graph"])
            })
            .unwrap();
        close_native(first, cx);
        let mounts = draw(window.into(), cx);
        assert!(
            !mounts.contains_key("detached-mount-shell-a")
                && mounts.contains_key("detached-mount-shell-b")
        );
        assert_terminal_input(window, &sink, cx, A);

        card_action(window, cx, A, CardMenuAction::OpenDetached);
        let reopened = window
            .update(cx, |view, window, _| {
                window.focus(&view.control_focus["graph"]);
                view.wiring_child_for_probe(A).unwrap()
            })
            .unwrap();
        assert_ne!(first.window_id(), reopened.window_id());
        draw(reopened, cx);
        for key in ["cmd-shift-w", "cmd-alt-w", "cmd-ctrl-w"] {
            assert!(!dispatch_key(reopened, cx, key), "{key} was intercepted");
        }
        assert!(reopened.update(cx, |_, _, _| ()).is_ok());
        assert!(dispatch_key(reopened, cx, "cmd-w"));
        assert!(reopened.update(cx, |_, _, _| ()).is_err());
        assert!(second.update(cx, |_, _, _| ()).is_ok());
        let mounts = draw(window.into(), cx);
        assert!(!mounts.contains_key("detached-mount-shell-a"));
        assert!(mounts.contains_key("detached-mount-shell-b"));
        assert_terminal_input(window, &sink, cx, A);
        println!(
            "detached Cmd+W: target child closed, sibling stayed open, original terminal remounted and received only typed input; Cmd+Shift+W, Cmd+Alt+W and Cmd+Ctrl+W unhandled"
        );

        window
            .update(cx, |view, window, _| {
                window.focus(&view.control_focus["graph"])
            })
            .unwrap();
        let return_at = second
            .update(cx, |_, window, _| {
                point(window.viewport_size().width - px(70.), px(21.))
            })
            .unwrap();
        click(second, cx, MouseButton::Left, return_at);
        let mounts = draw(window.into(), cx);
        assert!(!mounts.contains_key("detached-mount-shell-b"));
        assert!(second.update(cx, |_, _, _| ()).is_err());
        assert_terminal_input(window, &sink, cx, B);
        println!(
            "detached: title inset {}pt; native close and return button remount each shell and route typing to it",
            f32::from(left),
        );

        let release = UpdateRelease {
            version: "99.0.1".into(),
            install_mode: UpdateInstallMode::Automatic,
            size_bytes: Some(100),
            release_day: None,
            notes: vec!["Fixture release".into()],
        };
        let update = trigger_point(window, cx, false);
        click(window.into(), cx, MouseButton::Left, update);
        overlay(window, cx, Some("update"));
        draw(window.into(), cx);
        window
            .update(cx, |view, window, cx| {
                let idle = view.update_view_for_probe();
                assert_eq!(
                    idle.subtitle,
                    format!(
                        "{} {}",
                        view.locale.text("当前版本", "Current version"),
                        env!("CARGO_PKG_VERSION"),
                    )
                );
                assert_eq!(idle.message, None);
                assert!(idle.buttons.iter().any(|button| button.enabled));
                view.request_update_action_for_probe(UpdateAction::Check, window, cx);
                assert!(!view.update_view_for_probe().error);
            })
            .unwrap();
        draw(window.into(), cx);
        let request_id = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::CheckForUpdate { request_id } => Some(request_id),
                _ => None,
            })
            .expect("update check command");
        window
            .update(cx, |view, window, cx| {
                view.apply(BridgeEvent::Runtime {
                    generation: 1,
                    event: Event::Graph(json!({
                        "type": "updateCheckResult", "requestId": request_id, "error": "fixture error"
                    })),
                }, window, cx);
                assert!(view.update_view_for_probe().error);
            })
            .unwrap();
        window
            .update(cx, |view, _, cx| {
                view.accept_update_status(UpdateStatus::Available(release.clone()), cx)
            })
            .unwrap();
        draw(window.into(), cx);
        window
            .update(cx, |view, _, cx| {
                view.accept_update_status(
                    UpdateStatus::Downloading(
                        release.clone(),
                        UpdateProgress {
                            percent: 40.,
                            transferred_bytes: 40,
                            total_bytes: 100,
                            bytes_per_second: 10,
                            remaining_seconds: Some(6),
                        },
                    ),
                    cx,
                )
            })
            .unwrap();
        draw(window.into(), cx);
        window
            .update(cx, |view, _, _| {
                assert!(view.update_view_for_probe().progress.is_some())
            })
            .unwrap();
        press(window, cx, "escape");
        overlay(window, cx, None);
        assert_terminal_input(window, &sink, cx, B);
        println!(
            "update: trigger toggle, idle/checking/error and retry, controlled release and 40% download"
        );

        window
            .update(cx, |view, window, cx| {
                view.set_egress_status(frozen_status(), window, cx)
            })
            .unwrap();
        let painted = draw(window.into(), cx);
        assert!(
            painted.contains_key("egress-banner-shell-a")
                && painted.contains_key("team-member-teammate")
        );
        let egress = trigger_point(window, cx, true);
        click(window.into(), cx, MouseButton::Left, egress);
        overlay(window, cx, Some("egress"));
        draw(window.into(), cx);
        click(window.into(), cx, MouseButton::Left, egress);
        overlay(window, cx, None);
        assert_terminal_input(window, &sink, cx, B);
        println!("egress and team: trigger toggle, frozen session banner, drawn team summary");

        window
            .update(cx, |view, window, cx| {
                assert!(view.order.iter().any(|id| id == A));
                view.apply(
                    BridgeEvent::Runtime {
                        generation: 1,
                        event: Event::ScenesDisposed(vec![A.into()]),
                    },
                    window,
                    cx,
                );
                assert!(
                    view.graph_node(A).is_some(),
                    "graph replacement is still pending"
                );
                assert!(!view.order.iter().any(|id| id == A));
            })
            .unwrap();
        draw(window.into(), cx);
        println!("card disposal: rendered between disposal and graph replacement");

        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        for width in [1260., 820.] {
            let (window, _sink) = open_probe_at(cx, width);
            window
                .update(cx, |view, window, cx| {
                    assert_eq!(window.viewport_size().width, px(width));
                    view.set_egress_status(frozen_status(), window, cx);
                })
                .unwrap();
            for theme in [ThemePreference::Light, ThemePreference::Dark] {
                for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
                    window
                        .update(cx, |view, window, cx| {
                            view.locale = locale;
                            view.theme.set_preference(theme);
                            view.apply_theme_palette(cx);
                            window.focus(&view.control_focus["sidebar-board"]);
                        })
                        .unwrap();
                    draw(window.into(), cx);
                    press(window, cx, "cmd-/");
                    overlay(window, cx, Some("shortcuts"));
                    draw(window.into(), cx);
                    press(window, cx, "escape");
                    press(window, cx, "enter");
                    assert!(draw_board(window, cx).contains_key(FIXTURE_BOARD_CARD));
                    press(window, cx, "enter");
                    draw(window.into(), cx);
                    let header = card_header(window, cx, A);
                    click(window.into(), cx, MouseButton::Right, header);
                    overlay(window, cx, Some("card menu"));
                    draw(window.into(), cx);
                    press(window, cx, "escape");
                    for (is_egress, name) in [(false, "update"), (true, "egress")] {
                        draw(window.into(), cx);
                        let position = trigger_point(window, cx, is_egress);
                        click(window.into(), cx, MouseButton::Left, position);
                        overlay(window, cx, Some(name));
                        draw(window.into(), cx);
                        press(window, cx, "escape");
                    }
                    card_action(window, cx, A, CardMenuAction::OpenDetached);
                    let child = window
                        .update(cx, |view, _, _| view.wiring_child_for_probe(A).unwrap())
                        .unwrap();
                    draw(child, cx);
                    assert!(draw(window.into(), cx).contains_key("detached-mount-shell-a"));
                    child
                        .update(cx, |_, window, _| window.remove_window())
                        .unwrap();
                    let painted = draw(window.into(), cx);
                    assert!(painted.contains_key("egress-banner-shell-a"));
                    assert!(painted.contains_key("team-member-teammate"));
                }
            }
            window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        }
        println!(
            "render matrix: 7 entries × 2 themes × 2 locales × 2 viewport widths; all windows hidden"
        );
    }

    fn dispatch_mouse(window: Handle, cx: &mut AsyncApp, event: impl InputEvent) {
        use cocoa::{
            appkit::{NSEvent, NSEventModifierFlags, NSEventType},
            base::{id, nil},
            foundation::{NSInteger, NSPoint},
        };
        use objc::{msg_send, sel, sel_impl};
        let (kind, position, modifiers, click_count) = match event.to_platform_input() {
            PlatformInput::MouseDown(event) => (
                NSEventType::NSLeftMouseDown,
                event.position,
                event.modifiers,
                event.click_count,
            ),
            PlatformInput::MouseUp(event) => {
                (NSEventType::NSLeftMouseUp, event.position, event.modifiers, event.click_count)
            }
            PlatformInput::MouseMove(event) => {
                let kind = match event.pressed_button {
                    Some(MouseButton::Left) => NSEventType::NSLeftMouseDragged,
                    None => NSEventType::NSMouseMoved,
                    _ => unreachable!(),
                };
                (kind, event.position, event.modifiers, 0)
            }
            _ => unreachable!(),
        };
        let (view, size) = native_view(window.into(), cx);
        let location = NSPoint::new(f64::from(position.x), f64::from(size.height - position.y));
        let mut flags = NSEventModifierFlags::empty();
        flags.set(NSEventModifierFlags::NSCommandKeyMask, modifiers.platform);
        flags.set(NSEventModifierFlags::NSControlKeyMask, modifiers.control);
        unsafe {
            let native: id = msg_send![view, window];
            let number: NSInteger = msg_send![native, windowNumber];
            let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure_(
                nil, kind, location, flags, 0., number, nil, 0, click_count as NSInteger, 1.,
            );
            match kind {
                NSEventType::NSLeftMouseDown => {
                    let _: () = msg_send![view, mouseDown: event];
                }
                NSEventType::NSLeftMouseUp => {
                    let _: () = msg_send![view, mouseUp: event];
                }
                NSEventType::NSLeftMouseDragged => {
                    let _: () = msg_send![view, mouseDragged: event];
                }
                NSEventType::NSMouseMoved => {
                    let _: () = msg_send![view, mouseMoved: event];
                }
                _ => unreachable!(),
            }
        }
    }

    fn mouse_down(position: Point<Pixels>, modifiers: Modifiers) -> MouseDownEvent {
        MouseDownEvent {
            button: MouseButton::Left,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }
    }

    fn mouse_up(position: Point<Pixels>) -> MouseUpEvent {
        MouseUpEvent {
            button: MouseButton::Left,
            position,
            click_count: 1,
            ..Default::default()
        }
    }

    fn draw_board(window: Handle, cx: &mut AsyncApp) -> HashMap<String, Bounds<Pixels>> {
        matou_native_desktop::workspace_board::capture_board_bounds(|| {
            draw(window.into(), cx);
        })
    }

    fn drag_board_card(window: Handle, cx: &mut AsyncApp, source: &str, destination: &str) {
        let bounds = draw_board(window, cx);
        let from = bounds[source].origin + point(px(18.), px(16.));
        let to = bounds[destination].center();
        dispatch_mouse(window, cx, mouse_down(from, Modifiers::default()));
        for position in [from + point(px(10.), px(0.)), to] {
            dispatch_mouse(
                window,
                cx,
                MouseMoveEvent {
                    position,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                },
            );
            draw_board(window, cx);
        }
        assert!(window.update(cx, |_, _, cx| cx.has_active_drag()).unwrap());
        dispatch_mouse(window, cx, mouse_up(to));
        assert!(!window.update(cx, |_, _, cx| cx.has_active_drag()).unwrap());
    }

    fn publish_shell(window: Handle, cx: &mut AsyncApp, id: &str) {
        window
            .update(cx, |view, window, cx| {
                let mut hierarchy = view.hierarchy.clone().unwrap();
                let session = hierarchy.session.as_mut().unwrap();
                session.id = id.into();
                session.title = id.into();
                let mut graph = view.graph.clone();
                graph["focusedSessionId"] = json!(id);
                graph["nodes"].as_array_mut().unwrap().push(json!({
                    "sessionId": id, "currentMode": "shell", "workStatus": "idle", "title": id
                }));
                view.session_frames.insert(id.into());
                view.recovery.insert(id.into(), RecoveryState::Ready);
                view.apply(
                    BridgeEvent::Runtime {
                        generation: 1,
                        event: Event::Navigation {
                            hierarchy,
                            scenes: view.scenes.clone(),
                            graph,
                            geometry: vec![],
                        },
                    },
                    window,
                    cx,
                );
            })
            .unwrap();
    }

    fn verify_horizontal_divider_drag(cx: &mut AsyncApp) {
        use matou_native_desktop::split_tree::with_split_drag_button_for_probe;
        use matou_native_terminal::{Terminal, TerminalOptions};

        const RIGHT: &str = "drag-right";
        const LEFT_PANE: &str = "split-pane-shell-a";
        const RIGHT_PANE: &str = "split-pane-drag-right";
        const RELEASE_COUNT: u32 = 42;
        let (window, sink) = open_probe_at(cx, 1200.);
        window
            .update(cx, |view, _, cx| {
                view.split_pane(
                    A,
                    matou_native_desktop::split_tree::SplitDirection::Horizontal,
                    cx,
                )
            })
            .unwrap();
        publish_shell(window, cx, RIGHT);
        draw(window.into(), cx);
        window
            .update(cx, |view, _, cx| {
                for id in [A, RIGHT] {
                    view.terminals[id].update(cx, |surface, cx| {
                        let (cols, rows, cell_width, cell_height) =
                            surface.target_dimensions().unwrap();
                        let mut terminal = Terminal::new(TerminalOptions::new(
                            cols,
                            rows,
                            cell_width,
                            cell_height,
                        ))
                        .unwrap();
                        for row in 0..180 {
                            terminal.feed(format!("history row {row:03}\r\n").as_bytes());
                        }
                        terminal.scroll(6).unwrap();
                        let screen = terminal.screen().unwrap();
                        assert!(screen.scrollbar.offset > 0);
                        assert!(screen.scrollbar.total > u64::from(rows));
                        surface.set_screen(screen, terminal.input_modes().unwrap(), None, 0, cx);
                    });
                }
            })
            .unwrap();
        let bounds = draw(window.into(), cx);
        let canvas = bounds["split-canvas"];
        let initial = bounds[LEFT_PANE].right();
        let track = window
            .update(cx, |view, _, cx| {
                view.terminals[A]
                    .read(cx)
                    .scrollbar_track_center_for_split_probe()
            })
            .unwrap();
        let move_at = |cx: &mut AsyncApp, position, pressed_button| {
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
        move_at(cx, track, None);
        draw(window.into(), cx);
        window
            .update(cx, |view, _, cx| {
                assert!(view.terminals[A].read(cx).scrollbar_hit(track));
            })
            .unwrap();

        let assert_terminal_isolated = |cx: &mut AsyncApp| {
            window
                .update(cx, |view, _, cx| {
                    for (id, hovered) in [(A, true), (RIGHT, false)] {
                        let surface = view.terminals[id].read(cx);
                        surface.assert_no_terminal_drag_for_split_probe();
                        // A terminal receiving the drag in capture would update its hover.
                        assert_eq!(surface.scrollport_hovered_for_split_probe(), hovered);
                    }
                })
                .unwrap();
        };
        let assert_divider_at = |cx: &mut AsyncApp, expected: Pixels| {
            let painted = draw(window.into(), cx);
            assert_eq!(painted["split-canvas"], canvas);
            let actual = painted[LEFT_PANE].right();
            assert_eq!(actual, painted[RIGHT_PANE].left());
            assert!(
                (actual - expected).abs() <= px(1.),
                "divider was at {actual:?}, expected {expected:?}"
            );
            actual
        };
        let start_drag = |cx: &mut AsyncApp, x, button_state| {
            with_split_drag_button_for_probe(button_state, || {
                dispatch_mouse(
                    window,
                    cx,
                    mouse_down(point(x - px(1.), track.y), Modifiers::default()),
                );
            });
        };
        let y = track.y;
        let left = Some(MouseButton::Left);
        while sink.try_recv().is_ok() {}
        for (origin, sign) in [(initial, 1.), (initial + px(180.), -1.)] {
            start_drag(cx, origin, Some(RELEASE_COUNT));
            let mut previous = origin;
            for step in 1..=35 {
                let x = origin + px(sign * 180. * step as f32 / 35.);
                move_at(cx, point(x, y), left);
                let actual = assert_divider_at(cx, x);
                assert!(
                    (actual - previous) * sign > px(0.),
                    "stalled at step {step}"
                );
                assert_terminal_isolated(cx);
                previous = actual;

                if sign < 0. && step == 13 {
                    with_split_drag_button_for_probe(Some(RELEASE_COUNT), || {
                        move_at(cx, point(x + px(17.), y), None);
                    });
                    assert_eq!(assert_divider_at(cx, x), actual);
                    assert_terminal_isolated(cx);
                }
            }
            dispatch_mouse(window, cx, mouse_up(point(previous, y)));
            move_at(cx, point(previous + px(30.), y), left);
            assert_eq!(assert_divider_at(cx, previous), previous);
            // Restore the pre-gesture hover using an ordinary move.
            let track = window
                .update(cx, |view, _, cx| {
                    view.terminals[A]
                        .read(cx)
                        .scrollbar_track_center_for_split_probe()
                })
                .unwrap();
            move_at(cx, track, None);
            assert_terminal_isolated(cx);
        }

        for (at_down, at_move) in [
            (None, None),
            (Some(RELEASE_COUNT), None),
            (Some(RELEASE_COUNT), Some(RELEASE_COUNT + 1)),
        ] {
            start_drag(cx, initial, at_down);
            with_split_drag_button_for_probe(at_move, || move_at(cx, point(initial, y), None));
            move_at(cx, point(initial + px(30.), y), left);
            assert_divider_at(cx, initial);
        }

        start_drag(cx, initial, Some(RELEASE_COUNT));
        with_split_drag_button_for_probe(None, || {
            let mut release = mouse_up(point(initial, y));
            release.modifiers.control = true;
            dispatch_mouse(window, cx, release);
        });
        move_at(cx, point(initial + px(30.), y), left);
        assert_divider_at(cx, initial);

        assert!(
            !std::iter::from_fn(|| sink.try_recv().ok()).any(|command| matches!(
                command,
                Command::Select { .. }
                    | Command::Scroll { .. }
                    | Command::ScrollTo { .. }
                    | Command::ScrollSelection { .. }
            )),
            "divider gesture generated terminal selection or scrolling"
        );
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        println!(
            "horizontal divider: 35 painted steps each way (±180 pt), scrollback terminals bypassed in capture, buttonless move recovered after repaint, releases ended the drag"
        );
    }

    fn command_scroll(
        window: AnyWindowHandle,
        cx: &mut AsyncApp,
        position: Point<Pixels>,
        units: core_graphics::event::CGScrollEventUnit,
        steps: i32,
    ) {
        scroll_at(
            window,
            cx,
            position,
            units,
            steps,
            core_graphics::event::CGEventFlags::CGEventFlagCommand,
        );
    }

    fn scroll_at(
        window: AnyWindowHandle,
        cx: &mut AsyncApp,
        position: Point<Pixels>,
        units: core_graphics::event::CGScrollEventUnit,
        vertical: i32,
        flags: core_graphics::event::CGEventFlags,
    ) {
        scroll_axes_at(window, cx, position, units, (0, vertical), flags);
    }

    fn scroll_axes_at(
        window: AnyWindowHandle,
        cx: &mut AsyncApp,
        position: Point<Pixels>,
        units: core_graphics::event::CGScrollEventUnit,
        (horizontal, vertical): (i32, i32),
        flags: core_graphics::event::CGEventFlags,
    ) {
        use cocoa::{
            appkit::NSEvent,
            base::{YES, nil},
        };
        use core_foundation::base::CFRelease;
        use core_graphics::{
            display::CGDisplay,
            event::{CGEventFlags, CGScrollEventUnit, ScrollEventUnit},
            geometry::CGPoint,
        };
        use objc::{msg_send, sel, sel_impl};
        use std::ffi::c_void;

        unsafe extern "C" {
            fn CGEventCreateScrollWheelEvent2(
                source: *const c_void,
                units: CGScrollEventUnit,
                wheel_count: u32,
                wheel1: i32,
                wheel2: i32,
                wheel3: i32,
            ) -> *mut c_void;
            fn CGEventSetLocation(event: *mut c_void, location: CGPoint);
            fn CGEventSetFlags(event: *mut c_void, flags: CGEventFlags);
        }
        let (view, size) = native_view(window, cx);
        unsafe {
            let axes = if horizontal == 0 { 1 } else { 2 };
            let event =
                CGEventCreateScrollWheelEvent2(std::ptr::null(), units, axes, vertical, horizontal, 0);
            assert!(!event.is_null());
            CGEventSetLocation(
                event,
                CGPoint::new(
                    f64::from(position.x),
                    CGDisplay::main().bounds().size.height - f64::from(size.height - position.y),
                ),
            );
            CGEventSetFlags(event, flags);
            let native = NSEvent::eventWithCGEvent_(nil, event);
            CFRelease(event);
            assert_eq!(
                native.hasPreciseScrollingDeltas() == YES,
                units == ScrollEventUnit::PIXEL
            );
            assert_eq!(native.locationInWindow().x, f64::from(position.x));
            assert_eq!(
                native.locationInWindow().y,
                f64::from(size.height - position.y)
            );
            let _: () = msg_send![view, scrollWheel: native];
        }
    }

    fn alt_tap(window: AnyWindowHandle, cx: &mut AsyncApp) {
        use cocoa::{
            appkit::{NSEvent, NSEventModifierFlags, NSEventType},
            base::{NO, id, nil},
            foundation::{NSInteger, NSPoint, NSString},
        };
        use objc::{msg_send, sel, sel_impl};
        let (view, _) = native_view(window, cx);
        unsafe {
            let native: id = msg_send![view, window];
            let number: NSInteger = msg_send![native, windowNumber];
            let empty = NSString::alloc(nil).init_str("");
            for flags in [
                NSEventModifierFlags::NSAlternateKeyMask,
                NSEventModifierFlags::empty(),
            ] {
                let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode_(
                    nil, NSEventType::NSFlagsChanged, NSPoint::new(0., 0.), flags, 0., number, nil,
                    empty, empty, NO, 58,
                );
                assert_ne!(event, nil);
                let _: () = msg_send![view, flagsChanged: event];
            }
            let _: () = msg_send![empty, release];
        }
    }

    async fn verify_carousel_focus(cx: &mut AsyncApp) {
        use crate::carousel_motion::WidthRule;

        let (window, sink) = open_probe_at(cx, 1260.);
        let publish_focus = |cx: &mut AsyncApp, id: &str| {
            window
                .update(cx, |view, window, cx| {
                    let mut hierarchy = view.hierarchy.clone().unwrap();
                    hierarchy.session.as_mut().unwrap().id = id.to_owned();
                    let mut graph = view.graph.clone();
                    graph["nodes"][2]["currentMode"] = json!("shell");
                    if graph["nodes"].as_array().unwrap().len() == 3 {
                        // Keep room beyond the preview so the old card can
                        // shrink without clamping the saved viewport position.
                        graph["nodes"].as_array_mut().unwrap().push(json!({
                            "sessionId": "carousel-tail", "currentMode": "shell",
                            "workStatus": "idle", "title": "Tail"
                        }));
                    }
                    graph["focusedSessionId"] = json!(id);
                    view.apply(
                        BridgeEvent::Runtime {
                            generation: 1,
                            event: Event::Navigation {
                                hierarchy,
                                scenes: view.scenes.clone(),
                                graph,
                                geometry: vec![],
                            },
                        },
                        window,
                        cx,
                    );
                })
                .unwrap();
        };
        publish_focus(cx, A);
        draw(window.into(), cx);
        let move_at = |cx: &mut AsyncApp, position| {
            dispatch_mouse(
                window,
                cx,
                MouseMoveEvent {
                    position,
                    ..Default::default()
                },
            );
        };
        let offset = |cx: &mut AsyncApp| {
            window
                .update(cx, |view, _, _| view.carousel_scroll.offset().x)
                .unwrap()
        };
        let hover = |cx: &mut AsyncApp, expected: Option<&str>| {
            window
                .update(cx, |view, _, _| {
                    assert_eq!(view.hovered.as_deref(), expected)
                })
                .unwrap();
        };
        let width_rule = |cx: &mut AsyncApp, id: &str| {
            window
                .update(cx, |view, _, _| {
                    view.card_motion[id].width.as_ref().unwrap().target_rule()
                })
                .unwrap()
        };
        let initial = offset(cx);
        let base_width = card_bounds(window, cx, B).size.width;
        let focus_width = card_bounds(window, cx, A).size.width;
        window
            .update(cx, |view, window, _| {
                assert_eq!(
                    f64::from(f32::from(view.carousel_scroll.bounds().size.width)),
                    view.carousel_viewport_width(window),
                );
                assert_eq!(view.carousel_viewport_width(window), 1000.);
            })
            .unwrap();
        let b = card_header(window, cx, B);
        move_at(cx, b);
        hover(cx, Some(B));
        draw(window.into(), cx);
        assert!(width_rule(cx, B) == WidthRule::WideExpanded);
        cx.background_executor()
            .timer(Duration::from_millis(400))
            .await;
        let painted = draw(window.into(), cx);
        let b = card_bounds(window, cx, B);
        assert!(b.size.width > base_width + px(20.));
        let a = card_bounds(window, cx, A);
        assert_eq!(a.size.width, focus_width);
        window
            .update(cx, |view, _, _| {
                for id in [A, B] {
                    let index = view.order.iter().position(|card| card == id).unwrap();
                    let slot = view.carousel_slot_bounds(index, id).unwrap();
                    let header = painted[&format!("session-header-{id}")];
                    assert!((header.left() - slot.left()).abs() < px(1.));
                    assert!((header.top() - slot.top()).abs() < px(1.));
                    assert!((header.size.width - slot.size.width).abs() < px(1.));
                    assert_eq!(
                        view.carousel_hit(header.center(), false).as_deref(),
                        Some(id)
                    );
                }
            })
            .unwrap();
        move_at(cx, point((a.right() + b.left()) / 2., b.center().y));
        hover(cx, Some(B));
        let viewport = window
            .update(cx, |view, _, _| view.carousel_scroll.bounds())
            .unwrap();
        move_at(cx, point(b.center().x, viewport.top() + px(1.)));
        hover(cx, None);
        draw(window.into(), cx);
        assert!(width_rule(cx, B) == WidthRule::Columns(3));
        assert_eq!(offset(cx), initial);
        cx.background_executor()
            .timer(Duration::from_millis(400))
            .await;
        draw(window.into(), cx);
        assert!((card_bounds(window, cx, B).size.width - base_width).abs() <= px(1.));

        let third = card_header(window, cx, TEAM);
        move_at(cx, third);
        hover(cx, Some(TEAM));
        for _ in 0..20 {
            draw(window.into(), cx);
            cx.background_executor()
                .timer(Duration::from_millis(22))
                .await;
        }
        draw(window.into(), cx);
        let preview_scroll = offset(cx);
        assert!(preview_scroll < initial - px(20.));
        move_at(cx, point(viewport.center().x, viewport.top() + px(1.)));
        hover(cx, None);
        assert_eq!(offset(cx), preview_scroll);
        draw(window.into(), cx);
        assert_eq!(offset(cx), preview_scroll);
        window
            .update(cx, |view, _, _| {
                assert!(view.hover_restore_at.is_some());
                // The explicit draw below keeps this observation to one frame.
                view.hover_restore_at = Some(0.);
            })
            .unwrap();
        draw(window.into(), cx);
        let restore_step = offset(cx) - preview_scroll;
        assert!(restore_step > px(0.) && restore_step <= px(28.));
        for _ in 0..20 {
            draw(window.into(), cx);
            if (offset(cx) - initial).abs() <= px(0.5) {
                break;
            }
        }
        assert!((offset(cx) - initial).abs() <= px(0.5));

        let third = card_header(window, cx, TEAM);
        move_at(cx, third);
        hover(cx, Some(TEAM));
        for _ in 0..20 {
            draw(window.into(), cx);
            cx.background_executor()
                .timer(Duration::from_millis(22))
                .await;
        }
        draw(window.into(), cx);
        let preview_scroll = offset(cx);
        assert!(preview_scroll < initial - px(20.));
        let click_at = card_header(window, cx, TEAM);
        dispatch_mouse(window, cx, mouse_down(click_at, Modifiers::default()));
        window
            .update(cx, |view, _, _| {
                assert_eq!(view.focused.as_deref(), Some(A));
                assert_eq!(view.level_focus(), Some(TEAM));
                assert!(view.hovered.is_none());
                assert!(view.hover_baseline.is_none());
                assert!(view.hover_restore_at.is_none());
                assert!(view.hover_follow_until.is_none());
                assert!(view.focus_follow_until.is_none());
                let geometry = &view.geometry[view.carousel_owner.as_ref().unwrap()].geometry;
                assert_eq!(geometry["anchorSessionId"], TEAM);
                assert_eq!(geometry["scrollLeft"], json!(-f32::from(preview_scroll)));
            })
            .unwrap();
        draw(window.into(), cx);
        assert!(width_rule(cx, A) == WidthRule::Columns(3));
        assert!(width_rule(cx, B) == WidthRule::Columns(3));
        assert!(width_rule(cx, TEAM) == WidthRule::WideExpanded);
        assert_eq!(offset(cx), preview_scroll);
        dispatch_mouse(window, cx, mouse_up(click_at));
        publish_focus(cx, TEAM);
        draw(window.into(), cx);
        assert_eq!(offset(cx), preview_scroll);
        window
            .update(cx, |view, _, _| assert!(view.focus_follow_until.is_none()))
            .unwrap();

        while sink.try_recv().is_ok() {}
        press(window, cx, "cmd-[");
        assert!(std::iter::from_fn(|| sink.try_recv().ok()).any(|command| {
            matches!(command, Command::FocusSession { session_id, .. } if session_id == B)
        }));
        publish_focus(cx, B);
        let before = offset(cx);
        draw(window.into(), cx);
        let first_step = (offset(cx) - before).abs();
        assert!(first_step > px(0.) && first_step <= px(28.));
        window
            .update(cx, |view, _, _| {
                assert_eq!(view.level_focus(), Some(B));
                assert!(view.focus_follow_until.is_some());
            })
            .unwrap();
        let grab = point(viewport.center().x, viewport.top() + px(1.));
        let dragged = grab + point(px(-36.), px(0.));
        let before_drag = offset(cx);
        dispatch_mouse(window, cx, mouse_down(grab, Modifiers::default()));
        dispatch_mouse(
            window,
            cx,
            MouseMoveEvent {
                position: dragged,
                pressed_button: Some(MouseButton::Left),
                ..Default::default()
            },
        );
        dispatch_mouse(window, cx, mouse_up(dragged));
        window
            .update(cx, |view, _, _| {
                assert!(view.focus_follow_until.is_none());
                assert!(view.hover_follow_until.is_none());
                assert!(view.hover_baseline.is_none());
                assert!(view.hover_restore_at.is_none());
                assert!(view.edge_next_at.is_none());
            })
            .unwrap();
        assert_eq!(offset(cx), before_drag - px(36.));
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        println!(
            "carousel focus: gap, blank, bounded preview restore, optimistic preview activation, saved scroll, keyboard follow, and manual drag"
        );
    }

    fn verify_carousel_narrow(cx: &mut AsyncApp) {
        use crate::carousel_motion::{CardElevation, WidthRule};

        let (window, _) = open_probe_at(cx, 970.);
        draw(window.into(), cx);
        let bounds = card_bounds(window, cx, B);
        let offset = window
            .update(cx, |view, window, _| {
                let width = view.carousel_viewport_width(window);
                assert!(width < 720.);
                assert_eq!(view.carousel_scroll.bounds().size.width, px(width as f32));
                assert_eq!(
                    view.carousel_hit(bounds.center(), false).as_deref(),
                    Some(B)
                );
                view.carousel_scroll.offset()
            })
            .unwrap();
        dispatch_mouse(
            window,
            cx,
            MouseMoveEvent {
                position: bounds.center(),
                ..Default::default()
            },
        );
        draw(window.into(), cx);
        window
            .update(cx, |view, window, _| {
                assert!(view.hovered.is_none());
                assert!(view.hover_follow_until.is_none());
                assert!(view.hover_baseline.is_none());
                assert!(view.edge_next_at.is_none());
                assert_eq!(view.carousel_scroll.offset(), offset);
                let motion = &view.card_motion[B];
                assert!(motion.width.as_ref().unwrap().target_rule() == WidthRule::NarrowBase);
                assert_eq!(motion.shadow_target, CardElevation::Resting);
                window.remove_window();
            })
            .unwrap();
        println!("carousel narrow: compact width, no hover elevation or follow");
    }

    fn verify_shell_creation_focus(cx: &mut AsyncApp) {
        let (window, sink) = open_probe_at(cx, 1260.);
        let assert_terminal_focused = |cx: &mut AsyncApp, id: &str| {
            window
                .update(cx, |view, window, cx| {
                    assert!(view.terminals[id].read(cx).focus.is_focused(window), "{id}");
                })
                .unwrap();
        };
        window
            .update(cx, |view, window, _| {
                assert!(view.control_focus["sidebar-board"].is_focused(window));
            })
            .unwrap();
        let toolbar = draw(window.into(), cx)["create-shell"].center();
        click(window.into(), cx, MouseButton::Left, toolbar);
        assert!(std::iter::from_fn(|| sink.try_recv().ok()).any(|command|
            matches!(command, Command::CreateShellSibling { scene_id, source_session_id, parent_session_id: None }
                if scene_id == "main" && source_session_id == A)));
        publish_shell(window, cx, "new-float");
        let bounds = draw(window.into(), cx);
        assert!(!bounds.contains_key("split-canvas"));
        assert_terminal_focused(cx, "new-float");
        press(window, cx, "enter");
        let commands: Vec<_> = std::iter::from_fn(|| sink.try_recv().ok()).collect();
        assert!(
            commands
                .iter()
                .all(|command| !matches!(command, Command::CreateShellSibling { .. }))
        );
        assert!(commands.iter().any(|command| matches!(command,
            Command::Input { session_id, bytes, .. } if session_id == "new-float" && bytes == b"\r"
        )));
        println!(
            "shell creation: toolbar focuses the new floating terminal and Enter sends input without creating another card"
        );

        window
            .update(cx, |view, window, _| {
                window.focus(&view.control_focus["sidebar-board"]);
            })
            .unwrap();
        press(window, cx, "cmd-d");
        assert!(std::iter::from_fn(|| sink.try_recv().ok()).any(|command|
            matches!(command, Command::CreateShellSibling { scene_id, source_session_id, parent_session_id: None }
                if scene_id == "main" && source_session_id == "new-float")));
        publish_shell(window, cx, "new-keyboard");
        draw(window.into(), cx);
        assert_terminal_focused(cx, "new-keyboard");
        println!("shell creation: Cmd+D focuses the new terminal");
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
    }

    async fn verify_carousel_and_zoom(cx: &mut AsyncApp, root: &std::path::Path) {
        use matou_native_terminal::{Terminal, TerminalOptions};

        let (window, sink) = open_probe_at(cx, 1260.);
        let toolbar = draw(window.into(), cx)["create-shell"].center();
        click(window.into(), cx, MouseButton::Left, toolbar);
        assert!(std::iter::from_fn(|| sink.try_recv().ok()).any(|command|
            matches!(command, Command::CreateShellSibling { scene_id, source_session_id, parent_session_id: None }
                if scene_id == "main" && source_session_id == A)));
        publish_shell(window, cx, "new-float");
        let reveal_deadline = std::time::Instant::now() + Duration::from_secs(1);
        loop {
            draw(window.into(), cx);
            if window
                .update(cx, |view, _, _| view.new_card_reveal.is_none())
                .unwrap()
            {
                break;
            }
            assert!(
                std::time::Instant::now() < reveal_deadline,
                "new shell reveal stalled"
            );
            cx.background_executor().timer(Duration::from_millis(16)).await;
        }
        let bounds = draw(window.into(), cx);
        assert!(!bounds.contains_key("split-canvas"));
        assert!(card_bounds(window, cx, "new-float").size.width > px(0.));
        window
            .update(cx, |view, window, cx| {
                view.data_root = Some(root.to_owned());
                let mut terminal = Terminal::new(TerminalOptions::new(80, 48, 9, 18)).unwrap();
                terminal.feed(b"$ ");
                view.first_frame_content.insert("new-float".into());
                let surface = &view.terminals["new-float"];
                surface.update(cx, |surface, cx| {
                    surface.set_screen(
                        terminal.screen().unwrap(),
                        terminal.input_modes().unwrap(),
                        None,
                        0,
                        cx,
                    );
                });
                window.focus(&surface.read(cx).focus);
            })
            .unwrap();
        let metrics = |cx: &mut AsyncApp| {
            draw(window.into(), cx);
            window
                .update(cx, |view, _, cx| {
                    view.terminals["new-float"]
                        .read(cx)
                        .target_dimensions()
                        .unwrap()
                })
                .unwrap()
        };
        let initial = metrics(cx);
        press(window, cx, "cmd-=");
        let zoomed = metrics(cx);
        assert!(
            zoomed.0 < initial.0 && zoomed.1 < initial.1,
            "{initial:?} -> {zoomed:?}"
        );
        assert_eq!(read_terminal_font_size(root), 12);
        let mut minus = Keystroke::parse("cmd-x").unwrap();
        minus.key = "-".into();
        let native_window: AnyWindowHandle = window.into();
        native_window
            .update(cx, |_, window, cx| window.dispatch_keystroke(minus, cx))
            .unwrap();
        assert_eq!(metrics(cx), initial);
        press(window, cx, "cmd-shift-+");
        assert_eq!(metrics(cx), zoomed);
        press(window, cx, "cmd-shift-_");
        assert_eq!(metrics(cx), initial);
        let card = card_bounds(window, cx, "new-float");
        let visible_left = card.left().max(px(262.));
        let visible_right = card.right().min(px(1258.));
        assert!(
            visible_right - visible_left > px(20.),
            "floating card must intersect the viewport: {card:?}"
        );
        let position = window
            .update(cx, |view, _, cx| {
                let grid = view.terminals["new-float"]
                    .read(cx)
                    .grid_bounds_for_canvas_probe()
                    .unwrap()
                    .intersect(&view.carousel_scroll.bounds());
                assert!(grid.size.width > px(20.) && grid.size.height > px(20.));
                grid.center()
            })
            .unwrap();
        dispatch_mouse(
            window,
            cx,
            MouseMoveEvent {
                position,
                modifiers: Modifiers::default(),
                pressed_button: None,
            },
        );
        use core_graphics::event::ScrollEventUnit;
        command_scroll(native_window, cx, position, ScrollEventUnit::PIXEL, 32);
        assert_eq!(metrics(cx), initial);
        assert_eq!(read_terminal_font_size(root), 11);
        while sink.try_recv().is_ok() {}
        command_scroll(native_window, cx, position, ScrollEventUnit::LINE, 1);
        assert_eq!(metrics(cx), zoomed);
        assert_eq!(read_terminal_font_size(root), 12);
        let resize_deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let resized = std::iter::from_fn(|| sink.try_recv().ok()).any(|command| matches!(
                command, Command::Resize { session_id, cols, rows, cell_width_px, cell_height_px }
                if session_id == "new-float"
                    && (cols, rows, cell_width_px, cell_height_px) == zoomed
            ));
            if resized {
                break;
            }
            assert!(
                std::time::Instant::now() < resize_deadline,
                "Runtime did not receive zoomed terminal dimensions {zoomed:?}"
            );
            cx.background_executor().timer(Duration::from_millis(20)).await;
        }
        press(window, cx, "cmd-0");
        assert_eq!(metrics(cx), initial);
        assert_eq!(read_terminal_font_size(root), 11);
        alt_tap(native_window, cx);
        alt_tap(native_window, cx);
        overlay(window, cx, Some("shortcuts"));
        press(window, cx, "escape");
        overlay(window, cx, None);
        press(window, cx, "cmd-shift-?");
        overlay(window, cx, Some("shortcuts"));
        press(window, cx, "escape");
        std::iter::from_fn(|| sink.try_recv().ok()).for_each(drop);
        press(window, cx, "cmd-w");
        assert!(std::iter::from_fn(|| sink.try_recv().ok()).any(|command|
            matches!(command, Command::CloseSessionCard { session_id, .. } if session_id == "new-float")));
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        println!(
            "carousel: toolbar creates a floating sibling; Mod+W closes it; Alt double-tap, Mod+?, font keys and wheel update the hidden terminal"
        );
    }

    fn verify_splits(cx: &mut AsyncApp) {
        let (window, sink) = open_probe_at(cx, 1260.);
        const RIGHT: &str = "new-right";
        const BOTTOM: &str = "new-bottom";
        assert!(!draw(window.into(), cx).contains_key("split-canvas"));
        window
            .update(cx, |view, _, cx| {
                view.split_pane(
                    A,
                    matou_native_desktop::split_tree::SplitDirection::Horizontal,
                    cx,
                )
            })
            .unwrap();
        assert!(std::iter::from_fn(|| sink.try_recv().ok()).any(|command|
            matches!(command, Command::CreateShellSibling { scene_id, source_session_id, parent_session_id: None }
                if scene_id == "main" && source_session_id == A)));
        publish_shell(window, cx, RIGHT);
        let bounds = draw(window.into(), cx);
        assert_eq!(
            bounds["split-pane-shell-a"].right(),
            bounds["split-pane-new-right"].left()
        );
        window
            .update(cx, |view, _, cx| {
                view.split_pane(
                    RIGHT,
                    matou_native_desktop::split_tree::SplitDirection::Vertical,
                    cx,
                )
            })
            .unwrap();
        assert!(std::iter::from_fn(|| sink.try_recv().ok()).any(|command|
            matches!(command, Command::CreateShellSibling { source_session_id, .. } if source_session_id == RIGHT)));
        publish_shell(window, cx, BOTTOM);
        let bounds = draw(window.into(), cx);
        assert_eq!(
            bounds["split-pane-new-right"].bottom(),
            bounds["split-pane-new-bottom"].top()
        );
        assert_eq!(
            bounds["split-pane-new-right"].left(),
            bounds["split-pane-new-bottom"].left()
        );
        assert!(!bounds.contains_key("split-pane-shell-b"));

        for (theme, locale) in [
            (ThemePreference::Dark, InterfaceLocale::Chinese),
            (ThemePreference::Light, InterfaceLocale::English),
        ] {
            window
                .update(cx, |view, _, cx| {
                    view.locale = locale;
                    view.theme.set_preference(theme);
                    view.apply_theme_palette(cx);
                    let actions: Vec<_> = view
                        .wiring_card_menu(RIGHT)
                        .items
                        .iter()
                        .map(|item| item.action)
                        .collect();
                    assert_eq!(
                        actions,
                        [
                            CardMenuAction::Rename,
                            CardMenuAction::RestoreAutomaticTitle,
                            CardMenuAction::OpenDetached
                        ]
                    );
                })
                .unwrap();
            assert_eq!(
                draw(window.into(), cx)["split-pane-new-right"],
                bounds["split-pane-new-right"]
            );
        }

        // The terminal moves into the child while its placeholder keeps the split allocation.
        click(
            window.into(),
            cx,
            MouseButton::Right,
            bounds["split-pane-shell-a"].origin + point(px(32.), px(20.)),
        );
        overlay(window, cx, Some("card menu"));
        window
            .update(cx, |view, _, cx| {
                view.select_card_menu_action_for_probe(CardMenuAction::OpenDetached, cx)
            })
            .unwrap();
        draw(window.into(), cx);
        press(window, cx, "enter");
        let child = window
            .update(cx, |view, _, _| view.wiring_child_for_probe(A).unwrap())
            .unwrap();
        draw(child, cx);
        assert!(draw(window.into(), cx).contains_key("detached-mount-shell-a"));
        window
            .update(cx, |view, _, _| {
                let actions: Vec<_> = view
                    .wiring_card_menu(A)
                    .items
                    .iter()
                    .map(|item| item.action)
                    .collect();
                assert_eq!(
                    actions,
                    [CardMenuAction::ReturnToMain, CardMenuAction::ClosePane]
                );
            })
            .unwrap();
        child
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        assert!(!draw(window.into(), cx).contains_key("detached-mount-shell-a"));

        for (node, pane, horizontal) in [
            ("new-right", "split-pane-shell-a", true),
            ("new-bottom", "split-pane-new-right", false),
        ] {
            let bounds = draw(window.into(), cx);
            let first = bounds[pane];
            let press_at = if horizontal {
                point(first.right() - px(1.), first.center().y)
            } else {
                point(first.center().x, first.bottom() - px(1.))
            };
            dispatch_mouse(window, cx, mouse_down(press_at, Modifiers::default()));
            for (offset, expected) in [(-20., 0.1), (20., 0.9)] {
                let canvas = bounds["split-canvas"];
                let position = if horizontal {
                    point(
                        if offset < 0. {
                            canvas.left()
                        } else {
                            canvas.right()
                        } + px(offset),
                        press_at.y,
                    )
                } else {
                    point(
                        press_at.x,
                        if offset < 0. {
                            canvas.top()
                        } else {
                            canvas.bottom()
                        } + px(offset),
                    )
                };
                dispatch_mouse(
                    window,
                    cx,
                    MouseMoveEvent {
                        position,
                        pressed_button: Some(MouseButton::Left),
                        ..Default::default()
                    },
                );
                window
                    .update(cx, |view, _, _| {
                        assert_eq!(
                            view.active_split_tree()
                                .unwrap()
                                .ratio(&format!("split:{node}")),
                            Some(expected)
                        );
                    })
                    .unwrap();
                let painted = draw(window.into(), cx);
                let size = if horizontal {
                    painted[pane].size.width / painted["split-canvas"].size.width
                } else {
                    painted[pane].size.height / painted["split-canvas"].size.height
                };
                assert!((f64::from(size) - expected).abs() < 0.004, "{node} {size}");
            }
            dispatch_mouse(window, cx, mouse_up(press_at));
        }
        println!(
            "split tree: mixed panes painted in light and dark; both dividers clamp at 10% and 90%; detached pane keeps its slot"
        );

        let focus = |cx: &mut AsyncApp, shortcut: &str, session: &str| {
            draw(window.into(), cx);
            press(window, cx, shortcut);
            window
                .update(cx, |view, window, cx| {
                    assert_eq!(view.active_level_focus(), Some(session));
                    assert!(view.terminals[session].read(cx).focus.is_focused(window));
                })
                .unwrap();
        };
        focus(cx, "cmd-alt-up", RIGHT);
        focus(cx, "cmd-[", A);
        focus(cx, "cmd-]", RIGHT);
        focus(cx, "cmd-]", BOTTOM);
        press(window, cx, "cmd-w");
        let bounds = draw(window.into(), cx);
        assert!(!bounds.contains_key("split-pane-new-bottom"));
        assert_eq!(
            bounds["split-pane-new-right"].size.height,
            bounds["split-pane-shell-a"].size.height
        );
        press(window, cx, "cmd-w");
        assert!(!draw(window.into(), cx).contains_key("split-canvas"));
        assert!(card_bounds(window, cx, A).size.width > px(0.));
        window
            .update(cx, |view, window, _| {
                assert!(view.graph_node(BOTTOM).is_some());
                assert!(view.graph_node(RIGHT).is_some());
                window.remove_window();
            })
            .unwrap();
        assert!(
            std::iter::from_fn(|| sink.try_recv().ok())
                .all(|command| !matches!(command, Command::CloseSessionCard { .. }))
        );
        println!(
            "split focus and close: directional and ordered keyboard movement, branch collapse, carousel restored, sessions preserved"
        );
    }

    #[derive(Clone)]
    struct PromptRecord {
        title: String,
        detail: Option<String>,
        buttons: Vec<PromptButton>,
    }

    struct ProbePrompt {
        focus: FocusHandle,
        record: PromptRecord,
    }

    impl EventEmitter<PromptResponse> for ProbePrompt {}
    impl Focusable for ProbePrompt {
        fn focus_handle(&self, _: &App) -> FocusHandle {
            self.focus.clone()
        }
    }
    impl Render for ProbePrompt {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .occlude()
                .track_focus(&self.focus)
                .child(
                    div()
                        .absolute()
                        .left(px(350.))
                        .top(px(30.))
                        .child(self.record.title.clone())
                        .children(self.record.detail.clone()),
                )
                .child(
                    div().absolute().left(px(30.)).top(px(30.)).children(
                        self.record
                            .buttons
                            .iter()
                            .enumerate()
                            .map(|(index, label)| {
                                div()
                                    .id(index)
                                    .w(px(300.))
                                    .h(px(35.))
                                    .child(label.label().clone())
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(PromptResponse(index))
                                    }))
                            }),
                    ),
                )
        }
    }

    async fn verify_links(cx: &mut AsyncApp) {
        use matou_native_terminal::{Terminal, TerminalOptions};
        use std::cell::RefCell;
        const HTTPS: &str = "https://ip.net.coffee/";
        const LOGIN: &str = "https://auth.openai.com/oauth/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback";
        const KEY_PAGE: &str = "https://platform.deepseek.com/api_keys";
        let visual_locale = match std::env::var("MATOU_LINKS_PROBE").as_deref() {
            Ok("visual-zh") => Some(InterfaceLocale::Chinese),
            Ok("visual-en") => Some(InterfaceLocale::English),
            _ => None,
        };
        let title = visual_locale.map(|_| "Matou browser prompt preview");
        let (window, _) = open_probe_window(cx, 1260., title);
        let calls = Rc::new(RefCell::new(Vec::new()));
        let clips = Rc::new(RefCell::new(Vec::new()));
        let prompts = Rc::new(RefCell::new(Vec::<PromptRecord>::new()));
        let prompt_feed = prompts.clone();
        if let Some(locale) = visual_locale {
            window.update(cx, |view, _, _| view.locale = locale).unwrap();
        } else {
            cx.update(|cx| {
                cx.set_prompt_builder(move |_, title, detail, buttons, handle, window, cx| {
                    let record = PromptRecord {
                        title: title.into(),
                        detail: detail.map(str::to_owned),
                        buttons: buttons.to_vec(),
                    };
                    prompt_feed.borrow_mut().push(record.clone());
                    let prompt = cx.new(|cx| ProbePrompt {
                        focus: cx.focus_handle(),
                        record,
                    });
                    handle.with_view(prompt, window, cx)
                })
            })
            .unwrap();
        }
        window
            .update(cx, |view, _, _| {
                let (calls, clips) = (calls.clone(), clips.clone());
                view.mock_external_links_for_probe(
                    move |url, target, _| {
                        calls.borrow_mut().push((url.to_owned(), target));
                        gpui::Task::ready(match (url, target) {
                            (LOGIN, LinkOpenTarget::System)
                                if calls.borrow().iter().filter(|(value, _)| value == LOGIN).count() <= 2 => {
                                Err(ControlledBrowserFailure::LaunchFailed)
                            }
                            (KEY_PAGE, LinkOpenTarget::System) => {
                                Err(ControlledBrowserFailure::LaunchFailed)
                            }
                            _ => Ok(()),
                        })
                    },
                    move |url, _| clips.borrow_mut().push(url.to_owned()),
                );
            })
            .unwrap();

        let terminal_click = |cx: &mut AsyncApp, value: &str, col: usize, row: usize| {
            let mut terminal = Terminal::new(TerminalOptions::new(44, 8, 9, 18)).unwrap();
            terminal.feed(value.as_bytes());
            window
                .update(cx, |view, _, cx| {
                    view.terminals[A].update(cx, |surface, cx| {
                        surface.set_screen(
                            terminal.screen().unwrap(),
                            terminal.input_modes().unwrap(),
                            None,
                            0,
                            cx,
                        );
                    });
                })
                .unwrap();
            if visual_locale.is_some() {
                let window: AnyWindowHandle = window.into();
                window
                    .update(cx, |_, window, cx| {
                        window.refresh();
                        window.draw(cx).clear();
                    })
                    .unwrap();
            } else {
                draw(window.into(), cx);
            }
            let hit = window
                .update(cx, |view, _, cx| {
                    view.terminals[A]
                        .read(cx)
                        .cell_center_for_link_probe(col, row)
                })
                .unwrap();
            dispatch_mouse(
                window,
                cx,
                mouse_down(
                    hit,
                    Modifiers {
                        platform: true,
                        ..Default::default()
                    },
                ),
            );
            dispatch_mouse(window, cx, mouse_up(hit));
        };
        terminal_click(cx, HTTPS, 4, 0);
        assert_eq!(
            *calls.borrow(),
            [(HTTPS.into(), LinkOpenTarget::System)]
        );
        if visual_locale.is_some() {
            wait_for_link(cx, window, false).await;
            terminal_click(cx, LOGIN, 10, 1);
            println!("Native browser prompt ready for visual review");
            for _ in 0..300 {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                if !window
                    .update(cx, |view, _, _| view.link_in_progress_for_probe())
                    .unwrap()
                {
                    break;
                }
            }
            window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
            return;
        }
        for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
            window
                .update(cx, |view, _, _| view.locale = locale)
                .unwrap();
            for url in [
                "file:///tmp/file",
                "javascript:alert(1)",
                "data:text/plain,hi",
                "cmd:run",
                "http://ip.net.coffee/",
                "https://other.invalid/",
                "https://",
                "https://user@ip.net.coffee/",
            ] {
                terminal_click(cx, url, 3, 0);
                window
                    .update(cx, |view, _, _| {
                        assert_eq!(
                            view.task_toast.as_deref(),
                            Some(LinkRejection::Malformed.message(locale))
                        );
                    })
                    .unwrap();
            }
        }
        assert_eq!(calls.borrow().len(), 1);
        assert!(prompts.borrow().is_empty());
        wait_for_link(cx, window, false).await;

        let choose = |cx: &mut AsyncApp, index: usize| {
            draw(window.into(), cx);
            let position = point(px(50.), px(45. + 35. * index as f32));
            dispatch_mouse(window, cx, mouse_down(position, Modifiers::default()));
            dispatch_mouse(window, cx, mouse_up(position));
        };
        for (index, button) in [2, 0].into_iter().enumerate() {
            // Click a wrapped row of the OAuth URL, through the actual terminal handler.
            terminal_click(cx, LOGIN, 10, 1);
            for _ in 0..100 {
                if prompts.borrow().len() > index {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(10))
                    .await;
            }
            let prompt = prompts.borrow().last().unwrap().clone();
            assert_eq!(prompt.title, "Browser did not open");
            assert_eq!(
                prompt.detail.as_deref(),
                Some("Try again, or copy the link and open it in your browser.")
            );
            assert_eq!(prompt.buttons[0].label().as_ref(), "Try again");
            assert_eq!(prompt.buttons[1].label().as_ref(), "Copy link");
            assert!(matches!(prompt.buttons[2], PromptButton::Cancel(_)));
            assert!(
                calls
                    .borrow()
                    .iter()
                    .all(|(_, target)| *target == LinkOpenTarget::System)
            );
            choose(cx, button);
            wait_for_link(cx, window, false).await;
        }
        assert_eq!(
            calls.borrow().last().unwrap(),
            &(LOGIN.into(), LinkOpenTarget::System)
        );
        window
            .update(cx, |view, window, cx| {
                view.toggle_settings(window, cx);
                view.settings
                    .as_ref()
                    .unwrap()
                    .0
                    .clone()
                    .update(cx, |settings, cx| {
                        settings.focus_provider_key_link_for_probe(window, cx);
                    });
            })
            .unwrap();
        draw(window.into(), cx);
        press(window, cx, "enter");
        for _ in 0..100 {
            if prompts.borrow().len() == 3 {
                break;
            }
            cx.background_executor()
                .timer(Duration::from_millis(10))
                .await;
        }
        let fallback = prompts.borrow().last().unwrap().clone();
        assert_eq!(fallback.title, "Browser did not open");
        assert_eq!(
            fallback.detail.as_deref(),
            Some("Try again, or copy the link and open it in your browser.")
        );
        assert_eq!(fallback.buttons[1].label().as_ref(), "Copy link");
        assert!(clips.borrow().is_empty());
        choose(cx, 1);
        wait_for_link(cx, window, false).await;
        assert_eq!(*clips.borrow(), [KEY_PAGE]);
        assert_eq!(calls.borrow().len(), 5);
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.update(|cx| cx.reset_prompt_builder()).unwrap();
        println!(
            "links: trusted HTTPS, bilingual rejection, system browser retry/cancel, settings key-page copy; opener and clipboard mocked"
        );
    }

    async fn wait_for_link(cx: &mut AsyncApp, window: Handle, pending: bool) {
        for _ in 0..100 {
            if window
                .update(cx, |view, _, _| view.link_in_progress_for_probe())
                .unwrap()
                == pending
            {
                return;
            }
            cx.background_executor()
                .timer(Duration::from_millis(10))
                .await;
        }
        panic!("link did not reach pending={pending}");
    }

    fn draw_hud(
        window: AnyWindowHandle,
        cx: &mut AsyncApp,
    ) -> HashMap<&'static str, Bounds<Pixels>> {
        capture_hud(|| {
            draw(window, cx);
        })
    }

    fn capture_hud(draw: impl FnOnce()) -> HashMap<&'static str, Bounds<Pixels>> {
        FOOTER_READINGS.with_borrow_mut(|slot| *slot = Some(FooterReadings::default()));
        draw();
        FOOTER_READINGS.with_borrow_mut(|slot| {
            let readings = slot.take().unwrap();
            std::mem::take(&mut *readings.bounds.borrow_mut())
        })
    }

    fn hud_text(window: AnyWindowHandle, cx: &mut AsyncApp, key: &'static str) -> Option<String> {
        FOOTER_READINGS.with_borrow_mut(|slot| *slot = Some(FooterReadings::default()));
        draw(window, cx);
        FOOTER_READINGS.with_borrow_mut(|slot| {
            let readings = slot.take().unwrap();
            readings
                .text
                .borrow_mut()
                .remove(key)
                .map(|(text, _)| text.to_string())
        })
    }

    fn assert_full_hud_text(
        window: AnyWindowHandle,
        cx: &mut AsyncApp,
        key: &'static str,
        expected: &str,
    ) {
        FOOTER_READINGS.with_borrow_mut(|slot| *slot = Some(FooterReadings::default()));
        draw(window, cx);
        FOOTER_READINGS.with_borrow_mut(|slot| {
            let readings = slot.take().unwrap();
            let labels = readings.text.borrow();
            let (text, geometry) = &labels[key];
            assert_eq!(text.as_ref(), expected, "{key}");
            let geometry = geometry.borrow();
            let geometry = geometry
                .as_ref()
                .unwrap_or_else(|| panic!("{key} did not paint"));
            assert_eq!(geometry.layout.len, expected.len(), "{key} was truncated");
            assert!(
                geometry.layout.width <= geometry.bounds.size.width + px(0.5),
                "{key} overflowed"
            );
        });
    }

    async fn wait_for_hud_element(
        window: AnyWindowHandle,
        cx: &mut AsyncApp,
        element: &'static str,
    ) -> Bounds<Pixels> {
        for _ in 0..100 {
            if let Some(bounds) = draw_hud(window, cx).get(element) {
                return *bounds;
            }
            cx.background_executor()
                .timer(Duration::from_millis(10))
                .await;
        }
        panic!("HUD did not render {element}");
    }

    fn verify_card_headers(cx: &mut AsyncApp) {
        let (window, sink) = open_probe_at(cx, 1200.);
        let handle = window.into();
        let actions = |id: &str| {
            [
                format!("session-history-open-{id}"),
                format!("session-loader-open-{id}"),
                format!("fork-child-{id}"),
                format!("fork-sibling-{id}"),
                format!("remove-session-{id}"),
            ]
        };
        let count = |bounds: &HashMap<String, Bounds<Pixels>>, id: &str| {
            actions(id)
                .iter()
                .filter(|id| bounds.contains_key(*id))
                .count()
        };

        let shell = draw(handle, cx);
        assert_eq!(count(&shell, A), 2);
        let scene_bar = shell["scene-bar"];
        assert_eq!(scene_bar.size.height, px(48.));
        assert_eq!(shell["session-header-shell-a"].size.height, px(42.));
        assert_eq!(
            shell["session-header-shell-a"].top() - scene_bar.bottom(),
            px(6.)
        );
        assert_eq!(
            shell["session-header-shell-b"].top() - scene_bar.bottom(),
            px(10.)
        );
        window
            .update(cx, |view, _, cx| {
                view.graph["nodes"].as_array_mut().unwrap().truncate(1);
                view.refresh_level(cx);
                cx.notify();
            })
            .unwrap();
        assert_eq!(count(&draw(handle, cx), A), 1);

        for provider in ["claude-code", "codex", "antigravity"] {
            window
                .update(cx, |view, window, cx| {
                    let mut graph = graph();
                    for node in graph["nodes"].as_array_mut().unwrap().iter_mut().take(2) {
                        node["currentMode"] = json!(provider);
                        node["canFork"] = json!(true);
                        node["cwd"] = json!(".");
                    }
                    graph["nodes"][1]["parentSessionId"] = json!(A);
                    view.level_parent_by_scene.remove("main");
                    view.focused = Some(A.into());
                    view.replace_fork_graph(graph, window, cx);
                    view.refresh_terminals(window, cx);
                    cx.notify();
                })
                .unwrap();
            let root = draw(handle, cx);
            assert_eq!(count(&root, A), 4, "{provider} root");
            click(handle, cx, MouseButton::Left, root[&actions(A)[0]].center());
            window
                .update(cx, |view, window, cx| {
                    let Some(TabDialog::SessionLoader(loader)) = &view.dialog else {
                        panic!("{provider} history did not open");
                    };
                    assert_eq!(loader.provider, provider);
                    view.close_dialog(window, cx);
                })
                .unwrap();
            if provider != "claude-code" {
                assert!(
                    std::iter::from_fn(|| sink.try_recv().ok()).any(|command| matches!(
                        (provider, command),
                        ("codex", Command::ProjectSessionCatalog {
                            provider: ProjectSessionProvider::Codex,
                            operation: ProjectSessionCatalogOperation::List { .. }, ..
                        })
                            | ("antigravity", Command::ProjectSessionCatalog {
                                provider: ProjectSessionProvider::Antigravity,
                                operation: ProjectSessionCatalogOperation::List { .. }, ..
                            }),
                    ))
                );
            }
            let root = draw(handle, cx);
            click(handle, cx, MouseButton::Left, root[&actions(A)[2]].center());
            window.update(cx, |view, window, cx| {
                assert!(matches!(
                    &view.dialog,
                    Some(TabDialog::Branch(state)) if state.placement == ForkPlacement::Child
                ), "{provider} child fork");
                view.close_dialog(window, cx);
                view.level_parent_by_scene.insert("main".into(), Some(A.into()));
                view.focused = Some(B.into());
                view.refresh_level(cx);
                cx.notify();
            }).unwrap();
            let child = draw(handle, cx);
            assert_eq!(count(&child, B), 5, "{provider} child");
            click(
                handle,
                cx,
                MouseButton::Left,
                child[&actions(B)[3]].center(),
            );
            window.update(cx, |view, window, cx| {
                assert!(matches!(
                    &view.dialog,
                    Some(TabDialog::Branch(state)) if state.placement == ForkPlacement::Sibling
                ), "{provider} sibling fork");
                view.close_dialog(window, cx);
            }).unwrap();
        }
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        println!(
            "card headers: provider history and fork buttons, four root and five child actions, one/two Shell actions"
        );
    }

    fn verify_environment_actions(
        cx: &mut AsyncApp,
        window: Handle,
        sink: &crate::runtime_bridge::ProbeReceiver,
        cwd: &std::path::Path,
    ) {
        use matou_native_runtime::host::{
            EnvironmentChangeResult, SessionEnvironmentReply, SessionEnvironmentTarget,
        };
        let handle = window.into();
        let press_action = |cx: &mut AsyncApp, key| {
            let point = draw_hud(handle, cx)[key].center();
            click(handle, cx, MouseButton::Left, point);
        };
        let environment_graph = |cx: &mut AsyncApp, kind: &str, state: &str| {
            window
                .update(cx, |view, window, cx| {
                    let mut graph = view.graph.clone();
                    graph["nodes"][0]["environment"] =
                        json!({ "kind": kind, "state": state, "path": cwd });
                    graph["nodes"][0]["hasOwnedWorktree"] = json!(true);
                    view.apply(
                        BridgeEvent::Runtime {
                            generation: 1,
                            event: Event::Graph(graph),
                        },
                        window,
                        cx,
                    );
                })
                .unwrap();
        };
        let deliver = |cx: &mut AsyncApp, event| {
            window
                .update(cx, |view, window, cx| {
                    view.apply(
                        BridgeEvent::Runtime {
                            generation: 1,
                            event,
                        },
                        window,
                        cx,
                    );
                })
                .unwrap();
        };
        let reply = |request_id, result| SessionEnvironmentReply {
            request_id,
            session_id: A.into(),
            result,
        };
        let locale = window.update(cx, |view, _, _| view.locale).unwrap();
        let success = |active_target| EnvironmentChangeResult::Ok {
            active_target,
            cwd: cwd.to_str().unwrap().to_owned(),
        };

        environment_graph(cx, "worktree", "ready");
        for (button, target, kind) in [
            (
                "environment-handoff-local",
                SessionEnvironmentTarget::Local,
                "local",
            ),
            (
                "environment-handoff-worktree",
                SessionEnvironmentTarget::Worktree,
                "worktree",
            ),
        ] {
            press_action(cx, "environment");
            press_action(cx, button);
            let request = std::iter::from_fn(|| sink.try_recv().ok())
                .find_map(|command| match command {
                    Command::HandoffSessionEnvironment {
                        request_id,
                        session_id,
                        target: sent,
                    } if session_id == A && sent == target => Some(request_id),
                    _ => None,
                })
                .expect("enabled handoff sends the selected target");
            assert!(hud_text(handle, cx, "environment-menu-feedback").is_some());
            deliver(
                cx,
                Event::HandoffSessionEnvironmentResult(reply(request, success(target))),
            );
            environment_graph(cx, kind, "ready");
            assert!(!draw_hud(handle, cx).contains_key("footer-environment-menu"));
            press_action(cx, "environment");
            assert_eq!(
                hud_text(handle, cx, "environment-menu-title").as_deref(),
                Some(if kind == "local" { "Local" } else { "Worktree" })
            );
            press(window, cx, "escape");
        }

        environment_graph(cx, "worktree", "missing");
        assert!(draw_hud(handle, cx).contains_key("card-environment-restore"));
        press_action(cx, "environment");
        assert!(draw_hud(handle, cx).contains_key("environment-restore"));
        press_action(cx, "environment-restore");
        let restore = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::RestoreSessionEnvironment {
                    request_id,
                    session_id,
                } if session_id == A => Some(request_id),
                _ => None,
            })
            .expect("enabled recovery menu sends restore");
        assert!(!draw_hud(handle, cx).contains_key("environment-locate"));
        deliver(
            cx,
            Event::RestoreSessionEnvironmentResult(reply(
                restore,
                EnvironmentChangeResult::Rejected {
                    reason: "path-missing".into(),
                },
            )),
        );
        assert_eq!(
            hud_text(handle, cx, "environment-menu-feedback").as_deref(),
            Some(locale.text("所选目录不存在", "The selected directory does not exist"))
        );

        press(window, cx, "escape");
        let moved = cwd.join("moved checkout");
        window
            .update(cx, |view, _, _| {
                view.environment_picker_path = Some(moved.clone())
            })
            .unwrap();
        press_action(cx, "card-environment-locate");
        let locate = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::LocateSessionEnvironment {
                    request_id,
                    session_id,
                    path,
                } if session_id == A && path == moved => Some(request_id),
                _ => None,
            })
            .expect("card overlay sends the injected directory picker result");
        deliver(
            cx,
            Event::LocateSessionEnvironmentResult(reply(
                locate,
                EnvironmentChangeResult::SwitchSession {
                    session_id: B.into(),
                    scene_id: Some("main".into()),
                },
            )),
        );
        assert!(std::iter::from_fn(|| sink.try_recv().ok()).any(|command| matches!(command,
            Command::FocusSession { scene_id, session_id } if scene_id == "main" && session_id == B)));
        environment_graph(cx, "worktree", "ready");
        println!(
            "environment: enabled worktree and owned Local actions, pending feedback, rejection, injected picker and session focus"
        );
    }

    async fn verify_footer_hud(cx: &mut AsyncApp, root: &std::path::Path) {
        let cwd = root.join("footer-hud");
        std::fs::create_dir(&cwd).unwrap();
        let instruction_file = cwd.join("GEMINI.md");
        std::fs::write(&instruction_file, "# Project rules\n").unwrap();
        let (window, sink) = open_probe_at(cx, 1420.);
        let locale = window.update(cx, |view, _, _| view.locale).unwrap();
        assert!(draw(window.into(), cx).contains_key("remove-session-shell-a"));
        window
            .update(cx, |view, _, cx| {
                view.graph["nodes"].as_array_mut().unwrap().truncate(1);
                cx.notify();
            })
            .unwrap();
        assert!(!draw(window.into(), cx).contains_key("remove-session-shell-a"));
        window
            .update(cx, |view, window, cx| {
                view.graph = graph();
                view.graph["nodes"][0]["currentMode"] = json!("claude-code");
                view.refresh_terminals(window, cx);
                cx.notify();
            })
            .unwrap();
        let empty = draw_hud(window.into(), cx);
        assert!(!empty.contains_key("quota") && !empty.contains_key("stats"));
        let live = json!({
            "model":"Long full model name","contextUsedTokens":136000,"contextWindowSize":200000,"permissionMode":"ask","resumable":true,
            "usageWindows":[{"id":"five","label":"5h","usedPercent":91,"resetText":"12:00"},
                {"id":"week","label":"Weekly","usedPercent":65}],
            "allUsageWindows":[{"id":"group","label":"All models","usedPercent":77,"resetText":"13:00"}],
            "runningTools":[{"id":"read","name":"Read","target":"notes.md"}],
            "toolCounts":[{"name":"Find","count":2}],
            "agents":[{"name":"Reader","status":"running","detail":"Indexing","startedAt":1700000000000_f64}],
            "configCounts":{"mcps":2,"hooks":1},"hookNames":["PostToolUse"],"mcpErrors":["server offline"],
            "todos":[{"content":"Check results","status":"in_progress"}],
            "gitBranch":"review/live","gitDirty":true,
            "contextGuard":{"cache":{"hitRatioPercent":90.6}}
        });
        window
            .update(cx, |view, window, cx| {
                let node = &mut view.graph["nodes"][0];
                node["currentMode"] = json!("antigravity");
                node["cwd"] = json!(cwd);
                node["environment"] = json!({"kind":"worktree","state":"ready","path":cwd});
                node["git"] = json!({"state":"ready","branch":"legacy","dirty":false});
                view.refresh_terminals(window, cx);
                view.refresh_live_wiring(cx);
                cx.notify();
            })
            .unwrap();
        let request_id = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::GetAgentHud {
                    request_id,
                    session_id,
                    ..
                } if session_id == A => Some(request_id),
                _ => None,
            })
            .expect("focused agent HUD request");
        window
            .update(cx, |view, window, cx| {
                view.receive_wiring_reply(
                    "agentHudResult",
                    request_id,
                    &json!({"result":{"hud":live}}),
                    window,
                    cx,
                )
            })
            .unwrap();
        wait_for_hud_element(window.into(), cx, "instructions").await;
        let bounds = draw_hud(window.into(), cx);
        for key in [
            "permission",
            "name",
            "context",
            "agents",
            "quota",
            "git",
            "environment",
            "egress",
            "stats",
        ] {
            assert!(
                bounds.contains_key(key),
                "missing painted footer cell {key}"
            );
        }
        assert!(!bounds.contains_key("account"));
        for key in ["mcps", "tools", "hooks", "todos"] {
            assert!(
                hud_text(window.into(), cx, key).is_none(),
                "{key} stayed in the footer"
            );
        }
        assert_eq!(
            hud_text(window.into(), cx, "quota-first").as_deref(),
            Some("5h")
        );
        assert_eq!(
            hud_text(window.into(), cx, "quota-second").as_deref(),
            Some(locale.text("周", "week"))
        );
        click(
            window.into(),
            cx,
            MouseButton::Left,
            bounds["stats"].center(),
        );
        assert!(draw_hud(window.into(), cx).contains_key("footer-stats-menu"));
        for (key, text) in [
            ("mcps", locale.text("2 · 1 错误", "2 · 1 errors")),
            ("tools", locale.text("3 次", "3 calls")),
            ("hooks", "1"),
            ("todos", "0 / 1"),
        ] {
            assert_eq!(hud_text(window.into(), cx, key).as_deref(), Some(text));
        }
        press(window, cx, "escape");
        assert!(!draw_hud(window.into(), cx).contains_key("footer-stats-menu"));
        window
            .update(cx, |view, _, _| {
                assert_eq!(view.permission_chip().unwrap().mode, PermissionMode::Ask);
                assert_eq!(
                    view.footer_fields().unwrap().git.unwrap().label,
                    "review/live*"
                );
            })
            .unwrap();

        click(
            window.into(),
            cx,
            MouseButton::Left,
            bounds["quota"].center(),
        );
        assert!(draw_hud(window.into(), cx).contains_key("footer-quota-menu"));
        press(window, cx, "escape");
        assert!(!draw_hud(window.into(), cx).contains_key("footer-quota-menu"));
        window
            .update(cx, |view, window, _| {
                assert!(view.control_focus["footer-quota"].is_focused(window))
            })
            .unwrap();
        click(
            window.into(),
            cx,
            MouseButton::Left,
            bounds["quota"].center(),
        );
        assert!(draw_hud(window.into(), cx).contains_key("footer-quota-menu"));
        click(
            window.into(),
            cx,
            MouseButton::Left,
            point(px(20.), px(90.)),
        );
        assert!(!draw_hud(window.into(), cx).contains_key("footer-quota-menu"));

        use matou_native_runtime::host::{GitFailure, GitReply};

        let worktree = cwd.with_file_name("isolated-checkout");
        let git_status = |branch: &str, pending: usize, linked: bool, can_push: bool| {
            let mut branches = vec![
                json!({"name":"review/live","current":branch == "review/live","commitTimestamp":1}),
                json!({"name":"fix/popup","current":branch == "fix/popup","commitTimestamp":0}),
            ];
            if !matches!(branch, "review/live" | "fix/popup") {
                branches.push(json!({"name":branch,"current":true,"commitTimestamp":2}));
            }
            let mut worktrees = vec![json!({"path":cwd,"branch":branch,"current":true,
                "main":true,"dirty":pending > 0,"locked":false,"prunable":false})];
            if linked {
                worktrees.push(
                    json!({"path":worktree,"branch":"w","current":false,"main":false,
                    "dirty":false,"locked":false,"prunable":false}),
                );
            }
            serde_json::from_value(json!({
                "repositoryRoot":cwd,"currentBranch":branch,"branches":branches,"dirty":pending > 0,
                "dirtyFileCount":pending,"stagedCount":0,"additions":3,"deletions":1,"upstream":"origin/review/live",
                "ahead":1,"behind":0,"hasRemote":true,"canPush":can_push,"worktrees":worktrees,
            })).unwrap()
        };
        let deliver_git = |event: Event, cx: &mut AsyncApp| {
            window
                .update(cx, |view, window, cx| {
                    view.apply(
                        BridgeEvent::Runtime {
                            generation: 1,
                            event,
                        },
                        window,
                        cx,
                    );
                })
                .unwrap();
        };
        let reply = |request_id, result| GitReply {
            request_id,
            result,
            worktree_session_counts: Default::default(),
        };
        let git_click = |key, cx: &mut AsyncApp| {
            let menu = draw_hud(window.into(), cx);
            click(window.into(), cx, MouseButton::Left, menu[key].center());
        };
        let open_git = |cx: &mut AsyncApp| {
            git_click("git", cx);
            std::iter::from_fn(|| sink.try_recv().ok())
                .find_map(|command| match command {
                    Command::GitStatusDetail {
                        request_id,
                        cwd: path,
                    } if path == cwd => Some(request_id),
                    _ => None,
                })
                .expect("Git menu requests detailed status for the current worktree")
        };

        let inspect = open_git(cx);
        let loading = draw_hud(window.into(), cx);
        assert!(loading["footer-git-menu"].bottom() <= bounds["git"].top());
        assert_eq!(loading["footer-git-menu"].size.width, px(316.));
        assert!(loading.contains_key("hud-menu-git-search"));
        deliver_git(
            Event::GitStatusDetail(reply(
                inspect,
                Ok(git_status("review/live", 1, false, true)),
            )),
            cx,
        );
        let menu = draw_hud(window.into(), cx);
        for id in [
            "hud-menu-git-create-branch",
            "hud-menu-git-worktrees",
            "hud-menu-git-commit-view",
        ] {
            assert!(menu.contains_key(id), "missing original action {id}");
        }
        press(window, cx, "f");
        assert_eq!(
            hud_text(window.into(), cx, "git-menu-other").as_deref(),
            Some("fix/popup")
        );
        assert!(hud_text(window.into(), cx, "git-menu-current").is_none());
        git_click("hud-menu-git-branch-other", cx);
        let checkout = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::GitCheckout {
                    request_id,
                    cwd: path,
                    branch,
                } if path == cwd && branch == "fix/popup" => Some(request_id),
                _ => None,
            })
            .expect("clicking a branch switches the existing checkout");
        deliver_git(
            Event::GitCheckout(reply(checkout, Ok(git_status("fix/popup", 1, false, true)))),
            cx,
        );
        assert!(!draw_hud(window.into(), cx).contains_key("footer-git-menu"));
        assert_eq!(hud_text(window.into(), cx, "git").as_deref(), Some("popup"));
        assert_full_hud_text(window.into(), cx, "git-dirty", "*");

        let inspect = open_git(cx);
        deliver_git(
            Event::GitStatusDetail(reply(inspect, Ok(git_status("fix/popup", 1, false, true)))),
            cx,
        );
        git_click("hud-menu-git-create-branch", cx);
        assert!(draw_hud(window.into(), cx).contains_key("hud-menu-git-name"));
        press(window, cx, "x");
        git_click("hud-menu-git-base", cx);
        assert!(draw_hud(window.into(), cx).contains_key("hud-menu-git-base-input"));
        for key in ["m", "a", "i", "n"] {
            press(window, cx, key);
        }
        git_click("hud-menu-git-create", cx);
        let create = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::GitCreateBranch {
                    request_id,
                    cwd: path,
                    name,
                    start_point,
                } if path == cwd && name == "x" && start_point.as_deref() == Some("main") => {
                    Some(request_id)
                }
                _ => None,
            })
            .expect("branch form sends its name and optional start point");
        deliver_git(
            Event::GitCreateBranch(reply(create, Ok(git_status("x", 1, false, true)))),
            cx,
        );
        assert_eq!(hud_text(window.into(), cx, "git").as_deref(), Some("x"));
        assert_full_hud_text(window.into(), cx, "git-dirty", "*");

        let inspect = open_git(cx);
        deliver_git(
            Event::GitStatusDetail(reply(inspect, Ok(git_status("x", 1, false, true)))),
            cx,
        );
        git_click("hud-menu-git-worktrees", cx);
        assert!(draw_hud(window.into(), cx).contains_key("hud-menu-git-worktree-more-current"));
        git_click("hud-menu-git-worktree-more-current", cx);
        let item = draw_hud(window.into(), cx);
        assert!(item.contains_key("hud-menu-git-reveal-worktree"));
        assert!(!item.contains_key("hud-menu-git-remove-worktree"));
        press(window, cx, "escape");
        git_click("hud-menu-git-create-worktree", cx);
        assert!(draw_hud(window.into(), cx).contains_key("hud-menu-git-name"));
        press(window, cx, "escape");
        assert!(draw_hud(window.into(), cx).contains_key("hud-menu-git-create-worktree"));
        git_click("hud-menu-git-create-worktree", cx);
        press(window, cx, "w");
        press(window, cx, "enter");
        let create_tree = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::GitWorktreeCreate {
                    request_id,
                    cwd: path,
                    branch,
                    path: None,
                } if path == cwd && branch == "w" => Some(request_id),
                _ => None,
            })
            .expect("worktree form sends a create command");
        deliver_git(
            Event::GitWorktreeCreate(reply(create_tree, Ok(git_status("x", 1, true, true)))),
            cx,
        );
        git_click("hud-menu-git-worktree-more-other", cx);
        git_click("hud-menu-git-remove-worktree", cx);
        let remove = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::GitWorktreeRemove {
                    request_id,
                    cwd: path,
                    worktree_path,
                } if path == cwd && worktree_path == worktree => Some(request_id),
                _ => None,
            })
            .expect("worktree menu removes the selected idle checkout");
        deliver_git(
            Event::GitWorktreeRemove(reply(remove, Ok(git_status("x", 1, false, true)))),
            cx,
        );
        assert!(!draw_hud(window.into(), cx).contains_key("hud-menu-git-worktree-more-other"));
        press(window, cx, "escape");
        assert!(draw_hud(window.into(), cx).contains_key("hud-menu-git-search"));

        git_click("hud-menu-git-commit-view", cx);
        let view = draw_hud(window.into(), cx);
        for id in [
            "hud-menu-git-message",
            "hud-menu-git-commit",
            "hud-menu-git-commit-push",
            "hud-menu-git-push",
        ] {
            assert!(view.contains_key(id), "missing commit control {id}");
        }
        assert_eq!(
            hud_text(window.into(), cx, "git-menu-commit-count").as_deref(),
            Some(locale.text("未提交：1 个文件", "1 uncommitted file"))
        );
        press(window, cx, "o");
        press(window, cx, "k");
        git_click("hud-menu-git-commit-push", cx);
        let commit = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::GitCommit {
                    request_id,
                    cwd: path,
                    message,
                    stage_all: true,
                } if path == cwd && message == "ok" => Some(request_id),
                _ => None,
            })
            .expect("commit and push first commits the entered message and staged scope");
        git_click("hud-menu-git-push", cx);
        assert!(
            !std::iter::from_fn(|| sink.try_recv().ok())
                .any(|command| matches!(command, Command::GitPush { .. }))
        );
        deliver_git(
            Event::GitCommit(reply(commit, Ok(git_status("x", 0, false, true)))),
            cx,
        );
        assert_eq!(hud_text(window.into(), cx, "git").as_deref(), Some("x"));
        let push = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::GitPush {
                    request_id,
                    cwd: path,
                } if path == cwd => Some(request_id),
                _ => None,
            })
            .expect("push follows successful commit");
        deliver_git(
            Event::GitPush(reply(
                push,
                Err(GitFailure {
                    code: "GIT_PUSH_REJECTED".into(),
                    message: "non-fast-forward".into(),
                }),
            )),
            cx,
        );
        assert!(
            hud_text(window.into(), cx, "git-menu-feedback")
                .unwrap()
                .starts_with(locale.text("已提交。推送失败。", "Commit complete. Push failed."))
        );
        git_click("hud-menu-git-push", cx);
        let push = std::iter::from_fn(|| sink.try_recv().ok())
            .find_map(|command| match command {
                Command::GitPush {
                    request_id,
                    cwd: path,
                } if path == cwd => Some(request_id),
                _ => None,
            })
            .expect("standalone push works after a failed combined push");
        deliver_git(
            Event::GitPush(reply(push, Ok(git_status("x", 0, false, false)))),
            cx,
        );
        assert_eq!(
            hud_text(window.into(), cx, "git-menu-feedback").as_deref(),
            Some(locale.text("推送已完成", "Push complete"))
        );
        press(window, cx, "escape");
        press(window, cx, "f");
        assert_eq!(
            hud_text(window.into(), cx, "git-menu-other").as_deref(),
            Some("fix/popup")
        );
        assert!(hud_text(window.into(), cx, "git-menu-current").is_none());
        press(window, cx, "escape");
        assert!(!draw_hud(window.into(), cx).contains_key("footer-git-menu"));
        window
            .update(cx, |view, window, _| {
                assert!(view.control_focus["footer-git"].is_focused(window));
            })
            .unwrap();

        click(
            window.into(),
            cx,
            MouseButton::Left,
            bounds["environment"].center(),
        );
        assert_eq!(
            hud_text(window.into(), cx, "environment-menu-title").as_deref(),
            Some("Worktree")
        );
        press(window, cx, "escape");
        window
            .update(cx, |view, _, cx| {
                view.graph["nodes"][0]["environment"]["kind"] = json!("local");
                cx.notify();
            })
            .unwrap();
        let local_trigger = draw_hud(window.into(), cx)["environment"];
        click(window.into(), cx, MouseButton::Left, local_trigger.center());
        let environment = draw_hud(window.into(), cx);
        assert!(environment["footer-environment-menu"].bottom() <= local_trigger.top());
        assert_eq!(environment["footer-environment-menu"].size.width, px(360.));
        assert!(environment.contains_key("hud-menu-environment-title"));
        assert!(environment.contains_key("hud-menu-environment-path"));
        assert_eq!(
            hud_text(window.into(), cx, "environment-menu-title").as_deref(),
            Some("Local")
        );
        assert_eq!(
            hud_text(window.into(), cx, "environment-menu-path").as_deref(),
            cwd.to_str()
        );
        assert!(!environment.contains_key("hud-menu-refresh"));
        let reveal = environment["hud-menu-reveal"];
        let terminal = environment["hud-menu-terminal"];
        assert_eq!(reveal.size, terminal.size);
        assert_eq!(reveal.top(), terminal.top());
        // Bounds are recorded inside the two 1px button borders.
        assert_eq!(terminal.left() - reveal.right() - px(2.), px(7.));
        assert!(
            std::iter::from_fn(|| sink.try_recv().ok()).any(|command| matches!(command,
            Command::GetEnvironmentDiagnostics { cwd: path, repair: None, .. } if path == cwd))
        );
        click(
            window.into(),
            cx,
            MouseButton::Left,
            environment["hud-menu-terminal"].center(),
        );
        assert!(!draw_hud(window.into(), cx).contains_key("footer-environment-menu"));
        verify_environment_actions(cx, window, &sink, &cwd);
        window
            .update(cx, |view, _, cx| {
                view.graph["nodes"][0]["environment"] =
                    json!({"kind":"worktree","state":"ready","path":cwd});
                cx.notify();
            })
            .unwrap();
        draw_hud(window.into(), cx);

        click(
            window.into(),
            cx,
            MouseButton::Left,
            bounds["instructions"].center(),
        );
        for _ in 0..100 {
            draw_hud(window.into(), cx);
            let loaded = window
                .update(cx, |view, window, _| {
                    view.project_instructions
                        .get(&window.window_handle())
                        .and_then(|state| state.preview.as_ref())
                        .is_some_and(|preview| preview.input.is_some())
                })
                .unwrap();
            if loaded {
                break;
            }
            cx.background_executor()
                .timer(Duration::from_millis(10))
                .await;
        }
        let editor = wait_for_hud_element(window.into(), cx, "instructions-editor").await;
        click(
            window.into(),
            cx,
            MouseButton::Left,
            editor.origin + point(px(22.), px(22.)),
        );
        press(window, cx, "home");
        press(window, cx, "a");
        draw_hud(window.into(), cx);
        let save = draw_hud(window.into(), cx)["instructions-save"];
        click(window.into(), cx, MouseButton::Left, save.center());
        for _ in 0..100 {
            if !draw_hud(window.into(), cx).contains_key("instructions-dialog") {
                break;
            }
            cx.background_executor()
                .timer(Duration::from_millis(10))
                .await;
        }
        assert_eq!(
            std::fs::read_to_string(&instruction_file).unwrap(),
            "a# Project rules\n"
        );
        window
            .update(cx, |view, window, _| {
                assert!(view.control_focus["project-instructions"].is_focused(window))
            })
            .unwrap();

        click(
            window.into(),
            cx,
            MouseButton::Left,
            bounds["permission"].center(),
        );
        let permission = draw_hud(window.into(), cx);
        assert!(permission.contains_key("ask"));
        click(
            window.into(),
            cx,
            MouseButton::Left,
            permission["turbo"].center(),
        );
        window.update(cx, |view, window, cx| {
            assert!(matches!(&view.dialog, Some(TabDialog::PermissionMode(state))
                if state.provider == "Antigravity" && state.from == PermissionMode::Ask && state.target == PermissionMode::Turbo));
            view.confirm_dialog(window, cx);
        }).unwrap();
        assert!(std::iter::from_fn(|| sink.try_recv().ok()).any(|command| matches!(command,
            Command::SetProviderPermissionMode { session_id, mode } if session_id == A && mode == "turbo")));
        window
            .update(cx, |view, _, cx| {
                view.graph["nodes"][0]["permissionMode"] = json!("turbo");
                view.reconcile_permission_modes(
                    &[json!({
                        "sessionId": A, "permissionMode": "turbo"
                    })],
                    cx,
                );
                assert_eq!(view.permission_chip().unwrap().mode, PermissionMode::Turbo);
                cx.notify();
            })
            .unwrap();
        let turbo = draw_hud(window.into(), cx)["permission"];
        click(window.into(), cx, MouseButton::Left, turbo.center());
        let ask = draw_hud(window.into(), cx)["ask"];
        click(window.into(), cx, MouseButton::Left, ask.center());
        window
            .update(cx, |view, window, cx| {
                assert!(
                    matches!(&view.dialog, Some(TabDialog::PermissionMode(state))
                if state.from == PermissionMode::Turbo && state.target == PermissionMode::Ask)
                );
                view.close_dialog(window, cx);
            })
            .unwrap();
        card_action(window, cx, A, CardMenuAction::OpenDetached);
        window
            .update(cx, |view, _, cx| {
                view.focused = Some(B.into());
                view.refresh_level(cx);
            })
            .unwrap();
        let child = window
            .update(cx, |view, _, _| view.wiring_child_for_probe(A).unwrap())
            .unwrap();
        assert!(draw_hud(window.into(), cx).contains_key("account"));
        wait_for_hud_element(child, cx, "permission").await;
        let detached = draw_hud(child, cx);
        assert!(detached.contains_key("name"));
        assert!(detached.contains_key("stats"));
        assert!(detached.contains_key("quota"));
        assert!(detached.contains_key("agents"));
        assert!(detached.contains_key("git"));
        assert!(detached.contains_key("environment"));
        assert!(detached.contains_key("egress"));
        assert!(!detached.contains_key("account"));
        click(
            child,
            cx,
            MouseButton::Left,
            detached["permission"].center(),
        );
        assert!(draw_hud(child, cx).contains_key("permission-menu"));
        dispatch_key(child, cx, "escape");
        assert!(!draw_hud(child, cx).contains_key("permission-menu"));
        let _ = child.update(cx, |_, window, _| window.remove_window());
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        println!(
            "HUD: Claude empty quota, live projection, Antigravity quota/permission, Git/environment popovers, edit/save and detached footer"
        );
    }

    const FOOTER_MODES: [&str; 3] = ["claude-code", "codex", "antigravity"];

    fn load_footer_fixture(
        window: Handle,
        cx: &mut AsyncApp,
        sink: &crate::runtime_bridge::ProbeReceiver,
        mode: &str,
        root: &std::path::Path,
        agent_count: usize,
        quota_count: usize,
        with_stats: bool,
        cache_remaining_sec: Option<u64>,
    ) {
        use matou_native_runtime::claude_accounts::{
            AccountUsage, ClaudeAccount, ClaudeAccountsState, UsageWindow,
        };

        let (model, permission, percent, five_hour, weekly, family) = match mode {
            "claude-code" => (
                "matou-role/opus",
                "bypassPermissions",
                26,
                82,
                41,
                EgressFamily::Anthropic,
            ),
            "codex" => (
                "gpt-5.4-codex",
                "acceptEdits",
                41,
                63,
                28,
                EgressFamily::OpenAi,
            ),
            "antigravity" => ("Gemini 3 Pro", "auto", 18, 72, 55, EgressFamily::Google),
            _ => unreachable!(),
        };
        let mut windows = vec![
            json!({"label":"5h","usedPercent":five_hour,"resetText":"2h"}),
            json!({"label":"Weekly","usedPercent":weekly,"resetText":"4d"}),
        ];
        windows.truncate(quota_count);
        let mut hud = json!({
            "model":model, "permissionMode":permission, "contextPercent":percent,
            "contextWindowSize":200000, "resumable":true,
            "usageWindows":windows, "gitBranch":"main", "gitDirty":true,
            "agents":(0..agent_count).map(|n| json!({"name":format!("Agent {}", n + 1), "status":"running"})).collect::<Vec<_>>(),
        });
        if with_stats {
            hud["contextGuard"]["cache"]["hitRatioPercent"] = json!(91.0);
            hud["contextUsedTokens"] = json!(percent * 2000);
            hud["configCounts"] = json!({"mcps":4,"hooks":11});
            hud["hookNames"] = json!(["PostToolUse", "PreToolUse", "SessionStart", "SessionEnd", "Stop", "PreCompact", "PostCompact", "PermissionRequest", "UserPromptSubmit", "SubagentStart", "SubagentStop"]);
            hud["mcpServerNames"] = json!(["browser", "files", "search", "workspace"]);
            if mode != "claude-code" {
                hud["mcpErrors"] = json!(["Server offline"]);
            }
            hud["todos"] = json!(
                (0..7)
                    .map(|index| json!({
                        "content": format!("Task {index}"),
                        "status": if index < 3 { "completed" } else { "pending" }
                    }))
                    .collect::<Vec<_>>()
            );
            hud["toolCount"] = json!(123);
            hud["runningTools"] = json!([{"name":"Read", "target":"src/lib.rs"}]);
            hud["toolCounts"] = json!([{"name":"Bash", "count":122}]);
            if mode != "claude-code" {
                hud["allUsageWindows"] =
                    json!([{"label":"All models","usedPercent":77,"resetText":"13:00"}]);
            }
        }
        if let Some(remaining) = cache_remaining_sec {
            hud["model"] = json!("Mt-Opus/Gemini 4 Neon (High)");
            hud["contextPercent"] = json!(45);
            hud["contextWindowSize"] = json!(1_000_000);
            hud["contextUsedTokens"] = json!(450_000);
            hud["gitBranch"] = json!("codex/default-ink-and-cream-theme");
            hud["agents"][0]["name"] = json!("Reader (Codex)");
            hud["contextGuard"]["cache"] = json!({
                "usedTokens": 450_000, "warm": true, "timing": "estimate",
                "remainingSec": remaining, "hitRatioPercent": 99.3,
            });
        }
        if mode == "claude-code"
            && std::env::var("MATOU_FOOTER_PROBE")
                .is_ok_and(|v| v.starts_with("subscription-screenshots:"))
        {
            hud["model"] = json!("MiniMax-M4");
            hud["subscriptionRemaining"] = json!({"ageSeconds":9,"windows":[{"label":"5h","remaining":100},{"label":"Weekly","remaining":89}]});
        }
        if mode == "claude-code" {
            hud["defaultAccountUsage"] = json!(true);
            hud["usageWindows"] = Value::Null;
        }
        window
            .update(cx, |view, window, cx| {
                view.dismiss_footer_popover(window, cx);
                let node = &mut view.graph["nodes"][0];
                node["currentMode"] = json!(mode);
                node["permissionMode"] = json!(permission);
                node["cwd"] = json!(root);
                node["environment"] = json!({"kind":"local","state":"ready","path":root});
                node["git"] = json!({"state":"ready","branch":"main","dirty":true});
                let mut status = frozen_status();
                status.state = EgressState::Ok;
                status.families = vec![EgressFamilyStatus {
                    family,
                    state: EgressState::Ok,
                    exit: Some(EgressExit {
                        ip: "203.0.113.1".into(),
                        country: "US".into(),
                    }),
                    baseline: None,
                    violation: None,
                    overridden: false,
                    frozen_session_ids: vec![],
                }];
                status.session_families.insert(A.into(), family);
                status.last_transition = None;
                view.set_egress_status(status, window, cx);
                view.refresh_terminals(window, cx);
                view.refresh_live_wiring(cx);
                cx.notify();
            })
            .unwrap();
        let mut hud_request = None;
        for command in std::iter::from_fn(|| sink.try_recv().ok()) {
            match command {
                Command::GetAgentHud {
                    request_id,
                    session_id,
                    ..
                } if session_id == A => {
                    hud_request = Some(request_id);
                }
                Command::GetClaudeAccounts { request_id } if mode == "claude-code" => {
                    let state = ClaudeAccountsState {
                        current_id: Some("preview".into()),
                        accounts: vec![ClaudeAccount {
                            id: "preview".into(),
                            name: "gmail".into(),
                            email: "fixture@example.invalid".into(),
                            needs_login: false,
                            usage: Some(AccountUsage {
                                checked_at: 1,
                                stale: false,
                                five_hour: (quota_count > 0).then_some(UsageWindow {
                                    used: f64::from(five_hour),
                                    resets_at: None,
                                }),
                                weekly: (quota_count > 1).then_some(UsageWindow {
                                    used: f64::from(weekly),
                                    resets_at: None,
                                }),
                            }),
                        }],
                        ..Default::default()
                    };
                    window
                        .update(cx, |view, window, cx| {
                            view.receive_wiring_reply(
                                "claudeAccountsResult",
                                request_id,
                                &json!({"result":state}),
                                window,
                                cx,
                            );
                        })
                        .unwrap();
                }
                _ => {}
            }
        }
        window
            .update(cx, |view, window, cx| {
                view.receive_wiring_reply(
                    "agentHudResult",
                    hud_request.unwrap(),
                    &json!({"result":{"hud":hud}}),
                    window,
                    cx,
                );
            })
            .unwrap();
    }

    fn assert_footer_two_quota_windows(bounds: &HashMap<&'static str, Bounds<Pixels>>) {
        assert!(bounds["quota-first"].bottom() <= bounds["quota-second"].top() + px(0.5));
        assert!(
            bounds["quota-second"].right() <= bounds["primary"].right(),
            "quota-second {:?} is clipped by primary {:?}",
            bounds["quota-second"],
            bounds["primary"]
        );
        for key in ["agents", "git", "environment", "egress"] {
            assert!(bounds.contains_key(key), "missing {key} in compact footer");
        }
        assert!(bounds.contains_key("context"), "missing context at 720pt");
        assert!(
            bounds["context"].right() <= bounds["primary"].right(),
            "context {:?} is clipped by primary {:?}",
            bounds["context"],
            bounds["primary"]
        );
    }

    fn assert_stats_rows(bounds: &HashMap<&'static str, Bounds<Pixels>>) {
        let panel = bounds["footer-stats-menu"];
        assert_eq!(panel.size.width, px(360.));
        assert!(!bounds.contains_key("stats-details"));
        let rows = ["tools", "hooks", "mcps", "todos"].map(|key| bounds[key]);
        for pair in rows.windows(2) {
            assert_eq!(pair[0].left(), pair[1].left());
            assert_eq!(pair[0].right(), pair[1].right());
            assert!(pair[0].bottom() <= pair[1].top());
        }
        assert!(rows.last().unwrap().bottom() < panel.bottom());
    }

    async fn capture_footer_stats(cx: &mut AsyncApp, root: &std::path::Path, output: &std::path::Path) {
        use cocoa::base::nil;
        use objc::{msg_send, sel, sel_impl};

        // A fresh window per theme prevents a stale compositor frame from
        // being exported under the other theme's filename.
        for (preference, variant) in [
            (ThemePreference::Dark, "dark"),
            (ThemePreference::Light, "light"),
        ] {
            let (window, sink) = open_probe_window(cx, 970., Some("Matou · 会话统计"));
            load_footer_fixture(window, cx, &sink, "claude-code", root, 2, 2, true, None);
            let handle: AnyWindowHandle = window.into();
            let draw_preview = |cx: &mut AsyncApp| {
                capture_hud(|| {
                    handle
                        .update(cx, |_, window, cx| {
                            window.refresh();
                            window.draw(cx).clear();
                        })
                        .unwrap();
                })
            };
            window
                .update(cx, |view, _, cx| {
                    view.locale = InterfaceLocale::Chinese;
                    view.graph["nodes"][0]["title"] = json!("根会话");
                    view.graph["nodes"][0]["cwd"] = Value::Null;
                    view.theme.set_preference(preference);
                    view.apply_theme_palette(cx);
                })
                .unwrap();
            let (native_view, _) = native_view(window.into(), cx);
            let window_number: isize = unsafe {
                let native_window: cocoa::base::id = msg_send![native_view, window];
                msg_send![native_window, windowNumber]
            };
            assert!(window_number > 0);
            draw_preview(cx);
            let bounds = draw_preview(cx);
            assert!(!bounds.contains_key("cache") && !bounds.contains_key("handoff"));
            click(window.into(), cx, MouseButton::Left, bounds["stats"].center());
            assert_stats_rows(&draw_preview(cx));
            // The layout probe draws the frame. Ask AppKit to present it even
            // when another window has interrupted the probe's display link.
            unsafe {
                let _: () = msg_send![native_view, displayLayer: nil];
            }
            cx.background_executor().timer(Duration::from_millis(400)).await;
            let path = output.join(format!("footer-stats-{variant}.png"));
            let result = std::process::Command::new("/usr/sbin/screencapture")
                .args(["-x", "-o", "-t", "png", "-l"])
                .arg(window_number.to_string())
                .arg(&path)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "capture {}: {}",
                path.display(),
                String::from_utf8_lossy(&result.stderr),
            );
            assert!(path.metadata().unwrap().len() > 0);
            println!("Saved {}", path.display());
            window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        }
    }

    fn verify_footer_handoff(cx: &mut AsyncApp) {
        let (window, sink) = open_probe_at(cx, 970.);
        let handle = window.into();
        window
            .update(cx, |view, window, cx| {
                let node = &mut view.graph["nodes"][0];
                node["currentMode"] = json!("codex");
                node["codexHud"] = json!({
                    "model": "gpt-5.4-codex",
                    "contextPercent": 34,
                    "contextGuard": {
                        "savedNoiseBytes": 96_000,
                        "cache": {"timing":"precise","remainingSec":1018,"warm":true}
                    }
                });
                view.refresh_terminals(window, cx);
                cx.notify();
            })
            .unwrap();
        let normal = draw_hud(handle, cx);
        assert!(!normal.contains_key("cache") && normal.contains_key("handoff"));
        click(handle, cx, MouseButton::Left, normal["handoff"].center());
        assert!(
            std::iter::from_fn(|| sink.try_recv().ok()).any(|command| matches!(
                command, Command::GetSessionHandoffBrief { session_id, .. } if session_id == A
            )),
            "footer handoff pill requests a brief in the normal state"
        );
        window
            .update(cx, |view, window, cx| view.dismiss_footer_popover(window, cx))
            .unwrap();
        window
            .update(cx, |view, _, cx| {
                let hud = &mut view.graph["nodes"][0]["codexHud"];
                hud["contextPercent"] = json!(68);
                hud["contextGuard"]["contextPressure"] = json!("critical");
                hud["contextGuard"]["cache"]["remainingSec"] = json!(252);
                cx.notify();
            })
            .unwrap();
        let critical = draw_hud(handle, cx);
        assert_full_hud_text(handle, cx, "context", "68%");
        click(handle, cx, MouseButton::Left, critical["handoff"].center());
        assert!(
            std::iter::from_fn(|| sink.try_recv().ok()).any(|command| matches!(
                command, Command::GetSessionHandoffBrief { session_id, .. } if session_id == A
            )),
            "footer handoff pill requests a structured brief"
        );
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        println!("footer handoff | normal and critical states expose the single structured entry");
    }

    fn verify_footer_widths(cx: &mut AsyncApp, root: &std::path::Path) {
        for (mode, model, agent_count, remaining) in [
            ("claude-code", "opus", 2, [0.18, 0.59]),
            ("codex", "gpt-5.4-codex", 1, [0.37, 0.72]),
            ("antigravity", "3 Pro", 3, [0.28, 0.45]),
        ] {
            for width in [970., 720.] {
                let (window, sink) = open_probe_at(cx, width);
                let handle = window.into();
                load_footer_fixture(window, cx, &sink, mode, root, agent_count, 2, true, None);
                draw_hud(handle, cx);
                let bounds = draw_hud(handle, cx);
                let quota = bounds.get("quota");
                assert!(quota.is_some() || width == 720., "{mode}: missing wide quota");
                let mut row = vec!["label", "permission"];
                if bounds.contains_key("agents") { row.push("agents"); }
                row.extend(quota.map(|_| "quota"));
                row.extend(["git", "environment", "egress"]);
                if mode == "claude-code" {
                    row.push("account");
                }
                row.push("stats");
                for cells in row.windows(2) {
                    let lookup = |key| bounds.get(key).unwrap_or_else(|| {
                        panic!("{mode} {width}: missing {key} in {bounds:?}")
                    });
                    let [left, right] = [lookup(cells[0]), lookup(cells[1])];
                    assert!(
                        left.right() <= right.left() + px(0.5),
                        "{mode} {width}: {} {left:?} overlaps {} {right:?} in status {:?}",
                        cells[0],
                        cells[1],
                        bounds["status"]
                    );
                    assert!(
                        (left.center().y - right.center().y).abs() < px(1.5),
                        "{mode} {width}: second row"
                    );
                }
                assert!(bounds["stats"].right() <= px(width - 10.));
                assert_full_hud_text(handle, cx, "name", model);
                assert!(!bounds.contains_key("cache"));
                if mode == "claude-code" && width == 720. {
                    assert_full_hud_text(handle, cx, "context", "26%");
                }
                let quota_git_gap = quota.map(|quota| {
                    assert_footer_two_quota_windows(&bounds);
                    let gap = bounds["git"].left() - quota.right();
                    assert!(gap >= px(2.5), "{mode} {width}: quota and Git gap {gap:?}");
                    gap
                });
                assert_eq!(bounds.contains_key("account"), mode == "claude-code");
                assert_eq!(
                    hud_text(handle, cx, "account").as_deref(),
                    (mode == "claude-code" && width == 970.).then_some("gmail")
                );
                for (key, text) in [
                    ("egress", "🇺🇸"),
                    ("git", "main"),
                    ("git-dirty", "*"),
                ] {
                    assert_full_hud_text(handle, cx, key, text);
                }
                let agents = agent_count.to_string();
                assert_full_hud_text(handle, cx, "agents", &agents);
                assert_eq!(hud_text(handle, cx, "context-usage"), None);
                for stat in ["tools", "hooks", "mcps", "todos"] {
                    assert_eq!(hud_text(handle, cx, stat), None);
                }
                if let Some(quota) = quota {
                    let weekly = window.update(cx, |view, _, _| view.locale.text("周", "week")).unwrap();
                    for (key, text) in [("quota-first", "5h"), ("quota-second", weekly)] {
                        assert_full_hud_text(handle, cx, key, text);
                    }
                    for (key, fraction) in ["quota-first-fill", "quota-second-fill"].into_iter().zip(remaining) {
                        assert!((bounds[key].size.width - px(38. * fraction)).abs() <= px(1.));
                    }
                    click(handle, cx, MouseButton::Left, quota.center());
                    assert!(draw_hud(handle, cx).contains_key("footer-quota-menu"));
                    press(window, cx, "escape");
                    assert!(!draw_hud(handle, cx).contains_key("footer-quota-menu"));
                }
                click(handle, cx, MouseButton::Left, bounds["stats"].center());
                let locale = if width == 970. {
                    InterfaceLocale::English
                } else {
                    InterfaceLocale::Chinese
                };
                window
                    .update(cx, |view, _, cx| {
                        view.locale = locale;
                        cx.notify();
                    })
                    .unwrap();
                let collapsed = draw_hud(handle, cx);
                assert_stats_rows(&collapsed);
                let errors = if mode == "claude-code" { 0 } else { 1 };
                let title = locale.text("会话统计", "Session stats");
                let errors_label = locale.text("错误", "errors");
                for (key, expected) in [
                    ("stats-title", title.into()),
                    ("tools", locale.text("123 次", "123 calls").into()),
                    ("hooks", "11".into()),
                    ("mcps", format!("4 · {errors} {errors_label}")),
                    ("todos", "3 / 7".into()),
                ] {
                    assert_full_hud_text(handle, cx, key, &expected);
                }
                click(handle, cx, MouseButton::Left, collapsed["tools"].center());
                let expanded = draw_hud(handle, cx);
                assert!(expanded["tools"].bottom() <= expanded["stats-details"].top());
                assert!(expanded["stats-details"].bottom() <= expanded["hooks"].top());
                assert_full_hud_text(
                    handle,
                    cx,
                    "stats-first-detail",
                    locale.text("Read · 运行中 · src/lib.rs", "Read · Running · src/lib.rs"),
                );
                click(handle, cx, MouseButton::Left, expanded["hooks"].center());
                let hooks = draw_hud(handle, cx);
                assert_eq!(hooks["tools"].bottom(), hooks["hooks"].top());
                assert_eq!(hooks["stats-details"].size.height, px(174.));
                assert_full_hud_text(handle, cx, "stats-first-detail", "PostToolUse");
                press(window, cx, "enter");
                let collapsed = draw_hud(handle, cx);
                assert_stats_rows(&collapsed);
                click(handle, cx, MouseButton::Left, collapsed["mcps"].center());
                let first_mcp = if errors == 0 {
                    "browser"
                } else {
                    locale.text("错误 · Server offline", "Error · Server offline")
                };
                assert_full_hud_text(handle, cx, "stats-first-detail", first_mcp);
                click(handle, cx, MouseButton::Left, point(px(20.), px(90.)));
                assert!(!draw_hud(handle, cx).contains_key("footer-stats-menu"));
                println!(
                    "footer {mode} {width}pt | {agents} | 🇺🇸 | quota and Git gap {quota_git_gap:?} | visible triggers open and dismiss"
                );
                if mode == "claude-code" && width == 720. {
                    window
                        .update(cx, |view, window, cx| {
                            view.graph["nodes"][0]["parentSessionId"] = json!(B);
                            view.graph["nodes"][1]["title"] =
                                json!("Long parent session title ".repeat(6));
                            view.open_child_level(B, window, cx);
                        })
                        .unwrap();
                    draw_hud(handle, cx);
                    let child = draw_hud(handle, cx);
                    assert!(child.contains_key("return"));
                    assert_full_hud_text(handle, cx, "count", "· 1");
                    assert_full_hud_text(handle, cx, "context", "26%");
                    assert_full_hud_text(handle, cx, "agents", &agents);
                    assert!(child["agents"].right() <= child["primary"].right() + px(0.5));
                    assert!(child["primary"].right() <= child["fixed"].left());
                    if child.contains_key("quota") {
                        assert_footer_two_quota_windows(&child);
                    }
                }
                window
                    .update(cx, |_, window, _| window.remove_window())
                    .unwrap();
            }
        }
        let (window, sink) = open_probe_at(cx, 970.);
        load_footer_fixture(window, cx, &sink, "antigravity", root, 1, 1, false, None);
        let bounds = draw_hud(window.into(), cx);
        assert!(bounds.contains_key("agents") && bounds.contains_key("quota-first"));
        assert!(!bounds.contains_key("quota-second") && !bounds.contains_key("stats"));
        assert!(
            (bounds["quota"].right() - bounds["quota-first"].right()).abs() <= px(0.5),
            "single-window quota leaves space for an orphan separator"
        );
        println!(
            "footer Antigravity | one real usage window remains visible, agents alone do not open stats"
        );
        let expected = window
            .update(cx, |view, window, cx| {
                let mut status = frozen_status();
                status.state = EgressState::Ok;
                status.families.clear();
                status.session_families.clear();
                status.last_transition = None;
                view.set_egress_status(status, window, cx);
                view.locale.text("出口正常", "Exit OK")
            })
            .unwrap();
        assert_full_hud_text(window.into(), cx, "egress", expected);
        println!("footer global egress | healthy session without a family paints {expected}");
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();

        let (window, sink) = open_probe_at(cx, 720.);
        let handle = window.into();
        load_footer_fixture(window, cx, &sink, "claude-code", root, 2, 2, true, None);
        draw_hud(handle, cx);
        let bounds = draw_hud(handle, cx);
        let weekly = window.update(cx, |view, _, _| view.locale.text("周", "week")).unwrap();
        assert_full_hud_text(handle, cx, "quota-second", weekly);
        assert_footer_two_quota_windows(&bounds);
        println!("footer Claude Code 720pt | compact layout checked");
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
    }

    fn footer_plan_a_fixture(
        cx: &mut AsyncApp,
        root: &std::path::Path,
        width: f32,
        title: Option<&str>,
        theme: ThemePreference,
        locale: InterfaceLocale,
    ) -> Handle {
        std::fs::write(root.join("CLAUDE.md"), "# Footer fixture instructions\n").unwrap();
        let (window, sink) = open_probe_window(cx, width, title);
        let mode = std::env::var("MATOU_SUBSCRIPTION_PROBE_MODE").unwrap_or_else(|_| "claude-code".into());
        load_footer_fixture(
            window,
            cx,
            &sink,
            &mode,
            root,
            1,
            2,
            true,
            (mode == "claude-code").then_some(660),
        );
        window
            .update(cx, |view, window, cx| {
                view.locale = locale;
                if view.theme.set_preference(theme) {
                    view.apply_theme_palette(cx);
                }
                let nodes = view.graph["nodes"].as_array_mut().unwrap();
                nodes[0]["title"] = json!("灯光效果");
                nodes[0]["parentSessionId"] = json!(B);
                nodes[1]["title"] = json!("修改灯光的每个效果的交互，核对房间布局与演出参数");
                nodes.push(json!({
                    "sessionId":"footer-child", "parentSessionId":B, "currentMode":"shell",
                    "title":"核对舞台参数", "workStatus":"idle"
                }));
                view.refresh_terminals(window, cx);
                view.open_child_level(B, window, cx);
                view.refresh_project_instructions(window, cx);
                cx.notify();
            })
            .unwrap();
        window
    }

    async fn verify_footer_plan_a(cx: &mut AsyncApp, root: &std::path::Path) {
        let window = footer_plan_a_fixture(
            cx,
            root,
            1320.,
            None,
            ThemePreference::Light,
            InterfaceLocale::Chinese,
        );
        let handle = window.into();
        let mut wide_bounds = None;
        for (width, theme, locale) in [
            (1320., ThemePreference::Light, InterfaceLocale::Chinese),
            (720., ThemePreference::Dark, InterfaceLocale::English),
            (600., ThemePreference::Dark, InterfaceLocale::English),
            (1320., ThemePreference::Light, InterfaceLocale::Chinese),
        ] {
            window
                .update(cx, |view, window, cx| {
                    window.resize(size(px(width), px(780.)));
                    view.locale = locale;
                    if view.theme.set_preference(theme) {
                        view.apply_theme_palette(cx);
                    }
                    cx.notify();
                })
                .unwrap();
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
            window
                .update(cx, |_, window, _| {
                    assert_eq!(window.viewport_size().width, px(width));
                })
                .unwrap();
            if width == 1320. {
                wait_for_hud_element(handle, cx, "instructions").await;
            }
            let bounds = draw_hud(handle, cx);
            for (key, label) in [("count", "· 2"), ("git-dirty", "*")] {
                assert_full_hud_text(handle, cx, key, label);
            }
            assert_eq!(
                hud_text(handle, cx, "git").as_deref(),
                Some("default-ink-and-cream-theme")
            );
            assert_eq!(bounds["git"].size.width, px(94.));
            assert!(bounds["count"].right() <= bounds["return"].right());
            assert!(bounds["primary"].right() <= bounds["fixed"].left());
            assert!(bounds["account"].left() - bounds["egress"].right() <= px(6.));
            if width >= 720. {
                assert!(bounds.contains_key("context") && bounds.contains_key("agents"), "{width}pt session indicators missing: {bounds:?}");
                assert_full_hud_text(handle, cx, "context", "45%");
                assert_full_hud_text(handle, cx, "agents", "1");
            }
            for slot in [
                "instructions",
                "permission",
                "name",
                "context",
                "cache",
                "agents",
                "quota",
            ] {
                if let Some(cell) = bounds.get(slot) {
                    assert!(cell.left() >= bounds["primary"].left());
                    assert!(
                        cell.right() <= bounds["primary"].right() + px(0.5),
                        "{slot}: {cell:?}"
                    );
                }
            }
            if width == 1320. {
                assert_full_hud_text(handle, cx, "name", "Neon");
                assert_full_hud_text(handle, cx, "account", "gmail");
                assert!(bounds.contains_key("cache") && bounds.contains_key("quota"));
                click(handle, cx, MouseButton::Left, bounds["quota"].center());
                assert!(draw_hud(handle, cx).contains_key("footer-quota-menu"));
                press(window, cx, "escape");
                assert!(!draw_hud(handle, cx).contains_key("footer-quota-menu"));
                window
                    .update(cx, |view, window, _| {
                        assert!(view.control_focus["footer-quota"].is_focused(window));
                    })
                    .unwrap();
                click(handle, cx, MouseButton::Left, bounds["cache"].center());
                assert!(draw_hud(handle, cx).contains_key("footer-cache-menu"));
                press(window, cx, "escape");
                assert!(!draw_hud(handle, cx).contains_key("footer-cache-menu"));
                if let Some(original) = &wide_bounds {
                    assert_eq!(&bounds, original, "returning to 1320pt changed the footer");
                } else {
                    wide_bounds = Some(bounds.clone());
                }
            }
            let stable = draw_hud(handle, cx);
            for key in ["primary", "fixed", "agents", "count"] {
                assert_eq!(
                    stable.get(key),
                    bounds.get(key),
                    "{key} shifted after layout"
                );
            }
            println!(
                "Plan A footer {width}pt | {locale:?} | numeric agent, retained child count, measured fixed group"
            );
        }
        card_action(window, cx, A, CardMenuAction::OpenDetached);
        let detached = window
            .update(cx, |view, _, _| view.wiring_child_for_probe(A).unwrap())
            .unwrap();
        detached
            .update(cx, |_, window, _| window.resize(size(px(400.), px(500.))))
            .unwrap();
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
        assert_eq!(
            detached
                .update(cx, |_, window, _| window.viewport_size().width)
                .unwrap(),
            px(400.)
        );
        let bounds = draw_hud(detached, cx);
        assert_full_hud_text(detached, cx, "agents", "1");
        assert!(!bounds.contains_key("return"));
        assert!(bounds["primary"].right() <= bounds["fixed"].left());
        assert!(bounds["agents"].right() <= bounds["primary"].right() + px(0.5));
        assert!(bounds["fixed"].right() <= px(400.));
        println!("Plan A footer 400pt detached | whole agent indicator and no overlap");
        detached
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
    }

    async fn capture_skinned_footer(
        cx: &mut AsyncApp,
        root: &std::path::Path,
        output: &std::path::Path,
    ) {
        use matou_native_core::skin_pack::{InstallConflictPolicy, install_skin_pack};
        use objc::{msg_send, sel, sel_impl};

        let subscription = std::env::var("MATOU_FOOTER_PROBE")
            .is_ok_and(|p| p.starts_with("subscription-screenshots:"));
        let id = "crimson-02";
        install_skin_pack(
            root,
            id,
            include_bytes!("../fixtures/skins/crimson-02.matouskin"),
            InstallConflictPolicy::Reject,
        )
        .unwrap();
        std::fs::create_dir_all(output).unwrap();
        let window = footer_plan_a_fixture(
            cx,
            root,
            1320.,
            Some("Matou · Custom skin footer"),
            ThemePreference::Light,
            if subscription {
                InterfaceLocale::Chinese
            } else {
                InterfaceLocale::English
            },
        );
        window
            .update(cx, |view, window, cx| {
                let config = ThemeConfig {
                    preference: ThemePreference::Light.into(),
                    active_skin: Some(id.into()),
                };
                let request = view.skins.request(&config, window.appearance());
                assert!(matches!(
                    view.skins.apply(request.scan(root, window.scale_factor())),
                    SkinLoadOutcome::Ready { changed: true, .. }
                ));
                assert_eq!(view.skin().id.as_deref(), Some(id));
                view.apply_theme_palette(cx);
                view.apply_window_skin(window);
                cx.notify();
            })
            .unwrap();
        let handle: AnyWindowHandle = window.into();
        let draw_preview = |cx: &mut AsyncApp| {
            capture_hud(|| {
                handle
                    .update(cx, |_, window, cx| {
                        window.refresh();
                        window.draw(cx).clear();
                    })
                    .unwrap();
            })
        };
        for width in [1320., if subscription { 940. } else { 720. }] {
            window
                .update(cx, |_, window, cx| {
                    window.resize(size(px(width), px(780.)));
                    cx.notify();
                })
                .unwrap();
            cx.background_executor().timer(Duration::from_millis(100)).await;
            let bounds = draw_preview(cx);
            assert!(bounds["count"].right() <= bounds["return"].right());
            if !subscription || bounds.contains_key("subscription-remaining") {
                assert_eq!(bounds["git"].size.width, px(94.));
            }
            if subscription && bounds.contains_key("quota") {
                assert!(bounds["name"].right() <= bounds["quota"].left());
                assert!(bounds["quota"].right() <= bounds["primary"].right());
                click(handle, cx, MouseButton::Left, bounds["quota"].center());
                assert!(draw_preview(cx).contains_key("footer-quota-menu"));
                press(window, cx, "escape");
                draw_preview(cx);
            } else if subscription {
                assert!(
                    bounds["name"].right() <= bounds["subscription-remaining"].left() + px(0.5)
                );
                assert!(
                    bounds["subscription-remaining"].right() <= bounds["primary"].right() + px(0.5)
                );
            } else {
                assert!(bounds["agents"].right() <= bounds["primary"].right() + px(0.5));
            }
            assert!(bounds["primary"].right() <= bounds["fixed"].left());
            assert!(bounds["fixed"].right() <= px(width));
            if width == 1320. && bounds.contains_key("cache") {
                click(handle, cx, MouseButton::Left, bounds["cache"].center());
                assert!(draw_preview(cx).contains_key("footer-cache-menu"));
                press(window, cx, "escape");
                assert!(!draw_preview(cx).contains_key("footer-cache-menu"));
            }
            let (native_view, _) = native_view(handle, cx);
            let number: isize = unsafe {
                let native_window: cocoa::base::id = msg_send![native_view, window];
                let _: () = msg_send![native_view, displayLayer: cocoa::base::nil];
                msg_send![native_window, windowNumber]
            };
            cx.background_executor().timer(Duration::from_millis(400)).await;
            let path = output.join(format!("footer-crimson-{width}.png"));
            crate::window_capture::capture_png(number, &path).unwrap();
            println!(
                "Custom footer {width}pt | cache: {:?} | {}",
                bounds.get("cache"),
                path.display()
            );
        }
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
    }

    fn show_board_preview(cx: &mut AsyncApp, theme: ThemePreference) -> Handle {
        let (window, _sink) = open_probe_window(cx, 1220., Some("Matou · 看板验收"));
        window
            .update(cx, |view, window, cx| {
                view.locale = InterfaceLocale::Chinese;
                view.theme.set_preference(theme);
                view.apply_theme_palette(cx);
                let mut current = view.tasks[0].clone();
                current.title = "原生看板卡片对齐".into();
                let mut tasks = vec![current.clone()];
                let mut counts = serde_json::Map::from_iter([("task".into(), json!(13))]);
                for (id, title, status, count) in [
                    ("provider", "模型供应商配置验收", "planned", 0),
                    ("main-page", "统一主页面视觉样式", "active", 3),
                    ("notifications", "通知状态反馈优化", "active", 1),
                    ("settings", "设置入口迁移", "completed", 2),
                ] {
                    tasks.push(Task {
                        id: id.into(),
                        title: title.into(),
                        status: status.into(),
                        sort_key: format!("b{}", tasks.len()),
                        ..current.clone()
                    });
                    counts.insert(id.into(), json!(count));
                }
                view.apply_tasks(tasks, cx);
                view.graph["workspaceSessionCountByTask"] = counts.into();
                view.toggle_board(window, cx);
                window.activate_window();
            })
            .unwrap();
        println!("Matou · 看板验收 ready ({theme:?})");
        window
    }

    async fn capture_board_preview(
        window: Handle,
        cx: &mut AsyncApp,
        theme: ThemePreference,
        output: &std::path::Path,
    ) {
        use cocoa::base::{id, nil};
        use objc::{msg_send, sel, sel_impl};

        let handle: AnyWindowHandle = window.into();
        let (native_view, _) = native_view(handle, cx);
        let window_number: isize = unsafe {
            let native_window: id = msg_send![native_view, window];
            msg_send![native_window, windowNumber]
        };
        let draw = |cx: &mut AsyncApp| {
            let bounds = matou_native_desktop::workspace_board::capture_board_bounds(|| {
                handle
                    .update(cx, |_, window, cx| {
                        window.refresh();
                        window.draw(cx).clear();
                    })
                    .unwrap();
            });
            unsafe {
                let _: () = msg_send![native_view, displayLayer: nil];
            }
            bounds
        };
        let executor = cx.background_executor().clone();
        let save = |name: &'static str| {
            let executor = executor.clone();
            async move {
                executor.timer(Duration::from_millis(100)).await;
                let path = output.join(name);
                let result = std::process::Command::new("/usr/sbin/screencapture")
                    .args(["-x", "-o", "-t", "png", "-l"])
                    .arg(window_number.to_string())
                    .arg(&path)
                    .output()
                    .unwrap();
                assert!(
                    result.status.success() && path.is_file(),
                    "capture {}: {}",
                    path.display(),
                    String::from_utf8_lossy(&result.stderr)
                );
                println!("Saved {}", path.display());
            }
        };
        let move_mouse = |cx: &mut AsyncApp, position, pressed_button| {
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
        draw(cx);
        cx.background_executor()
            .timer(Duration::from_millis(400))
            .await;
        move_mouse(cx, point(px(16.), px(120.)), None);
        let normal = draw(cx);
        if theme == ThemePreference::Dark {
            save("dark-board.png").await;
            return;
        }
        save("light-board.png").await;

        let target = "board-card:workspace:main-page";
        move_mouse(cx, normal[target].center(), None);
        assert_eq!(draw(cx)[target].top(), normal[target].top() - px(1.));
        save("light-hover.png").await;

        let from = normal["board-card:workspace:provider"].center();
        let to = normal[target].center() + point(px(12.), px(9.));
        move_mouse(cx, from, None);
        draw(cx);
        dispatch_mouse(window, cx, mouse_down(from, Modifiers::default()));
        for position in [from + point(px(10.), px(0.)), to] {
            move_mouse(cx, position, Some(MouseButton::Left));
            draw(cx);
        }
        assert!(window.update(cx, |_, _, cx| cx.has_active_drag()).unwrap());
        save("light-drop-before.png").await;

        let tail = normal["board-column-tail:workspace:blocked"].center();
        move_mouse(cx, tail, Some(MouseButton::Left));
        draw(cx);
        save("light-column-drop.png").await;
        dispatch_mouse(window, cx, mouse_up(tail));
        draw(cx);
    }

    pub(super) fn run() {
        if let Some(output) = std::env::var_os("MATOU_README_POSTERS") {
            readme_capture::render_posters(std::path::Path::new(&output)).unwrap();
            return;
        }
        if let Some(output) = std::env::var_os("MATOU_README_CAPTURE") {
            readme_capture::run(output.into());
            return;
        }
        if let Ok(mode) = std::env::var("MATOU_CANVAS_CARDS_PROBE") {
            canvas_cards::run(mode);
            return;
        }
        if let Ok(theme) = std::env::var("MATOU_BOARD_PREVIEW") {
            let theme = match theme.as_str() {
                "light" => ThemePreference::Light,
                "dark" => ThemePreference::Dark,
                _ => panic!("MATOU_BOARD_PREVIEW requires light or dark"),
            };
            let screenshots = std::env::var_os("MATOU_BOARD_SCREENSHOTS");
            Application::new().with_assets(NativeAssets).run(move |cx| {
                cx.spawn(async move |cx| {
                    let window = show_board_preview(cx, theme);
                    if let Some(output) = screenshots {
                        capture_board_preview(window, cx, theme, std::path::Path::new(&output))
                            .await;
                        cx.update(|cx| cx.quit()).unwrap();
                    }
                })
                .detach();
            });
            return;
        }
        let fixture_root = live_wiring::prepare();
        let board_only = std::env::var_os("MATOU_BOARD_PROBE").is_some();
        let links_only = std::env::var_os("MATOU_LINKS_PROBE").is_some();
        let footer_probe = std::env::var("MATOU_FOOTER_PROBE").ok();
        Application::new().with_assets(NativeAssets).run(move |cx| {
            cx.spawn(async move |cx| {
                if links_only {
                    verify_links(cx).await;
                    cx.update(|cx| cx.quit()).unwrap();
                    return;
                }
                if board_only {
                    let (window, _sink) = open_probe_at(cx, 1260.);
                    verify_board_card_return(window, cx).await;
                    window
                        .update(cx, |_, window, _| window.remove_window())
                        .unwrap();
                    live_wiring::verify_board(cx, fixture_root.join("board")).await;
                    cx.update(|cx| cx.quit()).unwrap();
                    return;
                }
                if let Some(probe) = footer_probe {
                    if let Some(path) = probe
                        .strip_prefix("skin-screenshots:")
                        .or_else(|| probe.strip_prefix("subscription-screenshots:"))
                    {
                        capture_skinned_footer(cx, &fixture_root, std::path::Path::new(path)).await;
                        cx.update(|cx| cx.quit()).unwrap();
                        return;
                    }
                    if let Some(path) = probe.strip_prefix("screenshots:") {
                        capture_footer_stats(cx, &fixture_root, std::path::Path::new(path)).await;
                        cx.update(|cx| cx.quit()).unwrap();
                        return;
                    }
                    if let Some(style) = probe.strip_prefix("plan-a-") {
                        let (theme, locale) = match style {
                            "dark" => (ThemePreference::Dark, InterfaceLocale::English),
                            "light" => (ThemePreference::Light, InterfaceLocale::Chinese),
                            _ => panic!("expected plan-a-light or plan-a-dark"),
                        };
                        footer_plan_a_fixture(
                            cx, &fixture_root, 1320., Some("Matou · Footer Plan A"), theme, locale,
                        );
                        return;
                    }
                    if probe == "verify-plan-a" {
                        verify_footer_plan_a(cx, &fixture_root).await;
                        cx.update(|cx| cx.quit()).unwrap();
                        return;
                    }
                    if probe == "verify" {
                        verify_footer_plan_a(cx, &fixture_root).await;
                        verify_footer_handoff(cx);
                        verify_footer_widths(cx, &fixture_root);
                        verify_footer_hud(cx, &fixture_root).await;
                        cx.update(|cx| cx.quit()).unwrap();
                        return;
                    }
                    let (mode, settings) = probe.split_once(':').expect("provider:width[:preview]");
                    let (width, preview) = settings.split_once(':').unwrap_or((settings, ""));
                    assert!(FOOTER_MODES.contains(&mode) && ["970", "720"].contains(&width));
                    assert!(matches!(preview, "" | "stats" | "quota"));
                    let title = if preview.is_empty() {
                        format!("Matou footer · {mode} · {width}pt")
                    } else {
                        format!("Matou footer · {mode} · {width}pt · {preview}")
                    };
                    let (window, sink) =
                        open_probe_window(cx, width.parse().unwrap(), Some(&title));
                    window
                        .update(cx, |view, _, cx| {
                            if view.theme.set_preference(ThemePreference::Dark) {
                                view.apply_theme_palette(cx);
                            }
                        })
                        .unwrap();
                    let agents = match mode {
                        "claude-code" => 2,
                        "codex" => 1,
                        _ => 3,
                    };
                    load_footer_fixture(
                        window,
                        cx,
                        &sink,
                        mode,
                        &fixture_root,
                        agents,
                        2,
                        true,
                        None,
                    );
                    if !preview.is_empty() {
                        let handle: AnyWindowHandle = window.into();
                        let draw_preview = |cx: &mut AsyncApp| {
                            capture_hud(|| {
                                handle
                                    .update(cx, |_, window, cx| {
                                        window.refresh();
                                        window.draw(cx).clear();
                                    })
                                    .unwrap();
                            })
                        };
                        draw_preview(cx);
                        let bounds = draw_preview(cx);
                        click(handle, cx, MouseButton::Left, bounds[preview].center());
                        let panel = if preview == "stats" {
                            "footer-stats-menu"
                        } else {
                            "footer-quota-menu"
                        };
                        assert!(draw_preview(cx).contains_key(panel));
                        println!("{title} ready");
                    }
                    return;
                }
                verify_shell_creation_focus(cx);
                verify_sidebar_return(cx);
                verify(cx, &fixture_root).await;
                verify_card_headers(cx);
                verify_footer_hud(cx, &fixture_root).await;
                verify_footer_widths(cx, &fixture_root);
                verify_horizontal_divider_drag(cx);
                verify_splits(cx);
                verify_carousel_focus(cx).await;
                verify_carousel_narrow(cx);
                verify_carousel_and_zoom(cx, &fixture_root.join("font-zoom")).await;
                verify_links(cx).await;
                live_wiring::verify(cx, fixture_root.clone()).await;
                live_wiring::verify_board(cx, fixture_root.join("board")).await;
                cx.update(|cx| cx.quit()).unwrap();
            })
            .detach();
        });
    }
}

#[cfg(all(target_os = "macos", debug_assertions))]
fn main() {
    workspace::run();
}

#[cfg(not(all(target_os = "macos", debug_assertions)))]
fn main() {}
