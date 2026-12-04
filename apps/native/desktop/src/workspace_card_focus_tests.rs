use super::{BridgeEvent, CardFocusAnchor, Event, RecoveryState, RuntimeCommands, Workspace};
use crate::terminal_surface::{SurfaceEvent, SurfaceEventKind};
use gpui::{
    AnyWindowHandle, Modifiers, MouseButton, ScrollDelta, ScrollWheelEvent, TestAppContext,
    VisualTestContext, point, px, size,
};
use matou_native_terminal::{Terminal, TerminalOptions};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

fn fixture_graph(order: &[&str]) -> Value {
    json!({
        "dynamicCardSort": true,
        "nodes": order.iter().map(|id| json!({
            "sessionId": id, "currentMode": "shell", "title": id, "workStatus": "idle",
            "lastUserInteractionSeq": 0,
        })).collect::<Vec<_>>(),
    })
}

#[test]
fn focus_anchor_preserves_its_offset_and_shows_the_whole_card_at_both_limits() {
    let mut anchor = CardFocusAnchor {
        session_id: "focus".into(),
        viewport_offset: 150.,
    };
    for left in [390., 411.5, 450.] {
        let scroll = anchor.scroll(left, 450., 800., 500.);
        assert!((left - scroll - 150.).abs() <= 1.);
    }

    // At the left limit, the card cannot move any further right.
    assert_eq!(anchor.scroll(30., 450., 800., 500.), 0.);
    // At the right limit, use the available scroll and keep the right edge visible.
    let scroll = anchor.scroll(850., 440., 800., 500.);
    assert_eq!(scroll, 500.);
    assert!(850. + 440. <= scroll + 800.);
    // Preserve both edges when there is less room than the usual padding.
    assert_eq!(anchor.scroll(12., 715., 720., 100.), 12.);

    // An explicit scroll can leave the focus card offscreen.
    anchor.viewport_offset = -470.;
    assert_eq!(anchor.scroll(110., 400., 800., 650.), 580.);
}

#[cfg(debug_assertions)]
#[test]
fn card_focus_stays_under_the_pointer_and_keeps_terminal_input_after_activity_reorder() {
    let (_events, incoming) = async_channel::unbounded();
    let mut app = TestAppContext::single();
    let handle = app.add_window(|window, cx| {
        let mut view =
            Workspace::with_launch_options(RuntimeCommands::for_test(), incoming, window, cx, None);
        view.hierarchy = Some(
            serde_json::from_value(json!({
                "scene": {
                    "id": "scene", "taskId": "task", "name": "Canvas", "mode": "free",
                    "titlePinned": false, "sortKey": "", "layoutRevision": 0,
                    "createdAt": 0, "updatedAt": 0
                },
                "session": {
                    "id": "a", "taskId": "task", "executionContextId": "context",
                    "kind": "shell", "status": "running", "title": "A", "cwd": "/",
                    "createdAt": 0, "updatedAt": 0, "lastActivityAt": 0, "version": 1
                },
                "navigation": { "windowId": "test", "taskByWorkspace": {},
                    "sceneByTask": {}, "sessionByScene": {} }
            }))
            .unwrap(),
        );
        view.domain_ready = true;
        view.transport_connected = true;
        view.focused = Some("a".into());
        view.graph = fixture_graph(&["c", "b", "a", "d", "e", "f"]);
        view.refresh_terminals(window, cx);
        let mut terminal = Terminal::new(TerminalOptions::new(50, 20, 9, 18)).unwrap();
        terminal.feed(b"$ ");
        for (id, surface) in &view.terminals {
            surface.update(cx, |surface, cx| {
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
            view.recovery.insert(id.clone(), RecoveryState::Ready);
        }
        view.sync_terminal_input(window, cx);
        view.restore_geometry = false;
        view.focus_follow_until = None;
        view
    });
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(1320.), px(780.)));
    let mut visual = VisualTestContext::from_window(window, &app);
    let draw = |app: &mut TestAppContext, elapsed| {
        handle
            .update(app, |view, _, _| {
                view.motion_clock = Instant::now() - Duration::from_millis(elapsed);
            })
            .unwrap();
        super::workspace_wiring::capture_wiring_bounds(|| {
            window
                .update(app, |_, window, cx| {
                    window.refresh();
                    window.draw(cx).clear();
                })
                .unwrap();
        })
    };
    let slot = |app: &mut TestAppContext, id| {
        handle
            .update(app, |view, _, _| {
                let index = view.order.iter().position(|card| card == id).unwrap();
                view.carousel_slot_bounds(index, id).unwrap()
            })
            .unwrap()
    };
    draw(&mut app, 1_000);

    let inputs = Rc::new(RefCell::new(Vec::new()));
    handle
        .update(&mut app, |view, _, cx| {
            for id in ["a", "b", "c"] {
                let inputs = inputs.clone();
                cx.subscribe(&view.terminals[id], move |_, _, event: &SurfaceEvent, _| {
                    if let SurfaceEventKind::Input(bytes) = &event.kind {
                        inputs.borrow_mut().push((id, bytes.clone()));
                    }
                })
                .detach();
            }
        })
        .unwrap();

    let target = slot(&mut app, "b");
    let pointer = point(target.center().x, target.top() + px(18.));
    visual.simulate_mouse_move(pointer, None, Modifiers::none());
    visual.simulate_click(pointer, Modifiers::none());
    // The fixture has no connected transport. Measure the last painted frame
    // just before injecting the authoritative reply, after the pointer event.
    let initial = draw(&mut app, 1_010);
    let before = slot(&mut app, "b");
    handle
        .update(&mut app, |view, window, cx| {
            assert!(view.terminals["b"].read(cx).focus.is_focused(window));
            // The click-time activity settlement is covered by the Runtime tests.
            let mut hierarchy = view.hierarchy.clone().unwrap();
            hierarchy.session.as_mut().unwrap().id = "b".into();
            let mut graph = fixture_graph(&["a", "c", "b", "d", "e", "f"]);
            graph["nodes"][0]["lastUserInteractionSeq"] = json!(12);
            view.apply(
                BridgeEvent::Runtime {
                    generation: 0,
                    event: Event::Navigation {
                        hierarchy,
                        scenes: vec![],
                        graph,
                        geometry: vec![],
                    },
                },
                window,
                cx,
            );
            assert_eq!(view.order, ["a", "c", "b", "d", "e", "f"]);
            assert_eq!(view.level_focus(), Some("b"));
            assert_eq!(view.carousel_hit(pointer, false).as_deref(), Some("b"));
        })
        .unwrap();
    let mut max_painted_delta = px(0.);
    for elapsed in [1_020, 1_100, 1_200, 1_450] {
        let frame = draw(&mut app, elapsed);
        let painted_delta =
            (frame["session-header-b"].left() - initial["session-header-b"].left()).abs();
        assert!(
            painted_delta <= px(1.),
            "frame {elapsed}: {painted_delta:?}"
        );
        max_painted_delta = max_painted_delta.max(painted_delta);
        assert!((slot(&mut app, "b").left() - before.left()).abs() <= px(1.));
        handle
            .update(&mut app, |view, _, _| {
                assert_eq!(view.carousel_hit(pointer, false).as_deref(), Some("b"));
                if elapsed == 1_450 {
                    assert_eq!(view.card_motion["a"].drawn_shift, px(0.));
                }
            })
            .unwrap();
    }
    app.simulate_input(window, "x");
    assert_eq!(*inputs.borrow(), [("b", b"x".to_vec())]);

    let viewport = handle
        .update(&mut app, |view, _, _| view.carousel_scroll.bounds())
        .unwrap();
    let scroll = |app: &mut TestAppContext| {
        handle
            .update(app, |view, _, _| view.carousel_scroll.offset().x)
            .unwrap()
    };
    let anchor_offset = |app: &mut TestAppContext| {
        handle
            .update(app, |view, _, _| {
                let anchor = view.card_focus_anchor.as_ref().unwrap();
                assert_eq!(anchor.session_id, "b");
                anchor.viewport_offset
            })
            .unwrap()
    };
    let focused = slot(&mut app, "b");
    assert!(focused.left() >= viewport.left() && focused.right() <= viewport.right());
    let visible_scroll = scroll(&mut app);
    let visible_anchor = anchor_offset(&mut app);
    visual.simulate_mouse_move(focused.center(), None, Modifiers::none());
    draw(&mut app, 1_500);
    draw(&mut app, 1_950);
    assert_eq!(scroll(&mut app), visible_scroll);
    assert_eq!(anchor_offset(&mut app), visible_anchor);

    let old_scroll = scroll(&mut app);
    let before_wheel = slot(&mut app, "b");
    visual.simulate_event(ScrollWheelEvent {
        position: pointer,
        delta: ScrollDelta::Pixels(point(px(-60.), px(0.))),
        modifiers: Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
    });
    let after_wheel = scroll(&mut app);
    assert_eq!(after_wheel, old_scroll - px(60.));
    draw(&mut app, 2_000);
    let wheel_delta = slot(&mut app, "b").left() - before_wheel.left();
    assert!((wheel_delta + px(60.)).abs() <= px(1.), "{wheel_delta:?}");

    let dragged = slot(&mut app, "b");
    let drag_start = point(dragged.left() + px(100.), dragged.top() + px(18.));
    let drag_end = drag_start - point(px(55.), px(0.));
    visual.simulate_mouse_move(drag_start, None, Modifiers::none());
    visual.simulate_mouse_down(drag_start, MouseButton::Left, Modifiers::none());
    let dragged = slot(&mut app, "b");
    visual.simulate_mouse_move(drag_end, MouseButton::Left, Modifiers::none());
    visual.simulate_mouse_up(drag_end, MouseButton::Left, Modifiers::none());
    draw(&mut app, 2_030);
    let drag_delta = slot(&mut app, "b").left() - dragged.left();
    assert!((drag_delta + px(55.)).abs() <= px(1.), "{drag_delta:?}");

    let before_edge = slot(&mut app, "b");
    let edge = point(viewport.right() - px(25.), viewport.center().y);
    let interior = point(viewport.right() - px(100.), viewport.center().y);
    visual.simulate_mouse_move(interior, None, Modifiers::none());
    visual.simulate_mouse_move(edge, None, Modifiers::none());
    draw(&mut app, 2_260);
    let after_edge = slot(&mut app, "b");
    assert!(after_edge.left() < before_edge.left() - px(1.));
    visual.simulate_mouse_move(interior, None, Modifiers::none());
    draw(&mut app, 2_300);
    draw(&mut app, 2_750);
    assert!((slot(&mut app, "b").left() - after_edge.left()).abs() <= px(1.));

    // Expose part of C well inside the edge-cruise zone and move the pointer onto it.
    let outside = point(viewport.center().x, viewport.top() - px(8.));
    visual.simulate_mouse_move(outside, None, Modifiers::none());
    let clip_preview = |app: &mut TestAppContext| {
        handle
            .update(app, |view, window, cx| {
                let (_, left, _) = view
                    .card_geometry
                    .iter()
                    .find(|(id, _, _)| id == "c")
                    .unwrap();
                view.move_carousel(px(-(*left + 100.) as f32), outside, window, cx);
            })
            .unwrap();
    };
    clip_preview(&mut app);
    draw(&mut app, 2_800);
    draw(&mut app, 3_250);
    let baseline = scroll(&mut app);
    let preview = slot(&mut app, "c");
    assert!(preview.left() < viewport.left());
    let hover = point(viewport.left() + px(110.), preview.center().y);
    assert!(preview.contains(&hover));
    visual.simulate_mouse_move(hover, None, Modifiers::none());
    for elapsed in (3_266..=4_000).step_by(16) {
        draw(&mut app, elapsed);
    }
    let preview = slot(&mut app, "c");
    assert!(preview.left() >= viewport.left() - px(1.));
    assert!(preview.right() <= viewport.right() + px(1.));
    assert!(scroll(&mut app) > baseline + px(1.));
    let assert_reanchored = |app: &mut TestAppContext| {
        let actual = slot(app, "b").left() - viewport.left();
        assert!((actual - px(anchor_offset(app) as f32)).abs() <= px(1.));
    };
    assert_reanchored(&mut app);

    let reorder = |app: &mut TestAppContext, order: &[&str]| {
        handle
            .update(app, |view, window, cx| {
                view.apply(
                    BridgeEvent::Runtime {
                        generation: 0,
                        event: Event::Graph(fixture_graph(order)),
                    },
                    window,
                    cx,
                );
            })
            .unwrap();
    };
    let before_preview_reorder = draw(&mut app, 4_010)["session-header-b"].left();
    reorder(&mut app, &["a", "d", "c", "b", "e", "f"]);
    for elapsed in [4_026, 4_100, 4_350] {
        let drawn = draw(&mut app, elapsed)["session-header-b"].left();
        assert!((drawn - before_preview_reorder).abs() <= px(1.));
    }

    visual.simulate_mouse_move(outside, None, Modifiers::none());
    for elapsed in (4_366..=5_450).step_by(16) {
        draw(&mut app, elapsed);
    }
    let restored = scroll(&mut app);
    assert!(
        (restored - baseline).abs() <= px(1.),
        "{restored:?} vs {baseline:?}"
    );
    assert_reanchored(&mut app);
    let before_restore_reorder = draw(&mut app, 5_460)["session-header-b"].left();
    reorder(&mut app, &["a", "d", "c", "e", "b", "f"]);
    for elapsed in [5_476, 5_550, 5_850] {
        let drawn = draw(&mut app, elapsed)["session-header-b"].left();
        assert!((drawn - before_restore_reorder).abs() <= px(1.));
    }
    println!(
        "Hover showed all of C, restored scroll to {restored:?}, and kept B within 1px through both reorders."
    );

    // Move C to the far left while its previously armed preview can still scroll.
    clip_preview(&mut app);
    draw(&mut app, 5_866);
    visual.simulate_mouse_move(hover, None, Modifiers::none());
    let before_interrupted_hover = draw(&mut app, 5_882)["session-header-b"].left();
    handle
        .update(&mut app, |view, _, _| {
            assert!(view.hover_follow_until.is_some());
        })
        .unwrap();
    reorder(&mut app, &["c", "a", "d", "e", "b", "f"]);
    for elapsed in [5_898, 6_050, 6_350] {
        let drawn = draw(&mut app, elapsed)["session-header-b"].left();
        assert!((drawn - before_interrupted_hover).abs() <= px(1.));
    }
    println!("Reorder during hover kept B pinned without a new mouse move.");

    handle
        .update(&mut app, |view, window, cx| {
            view.record_pending_shell_focus();
            let mut hierarchy = view.hierarchy.clone().unwrap();
            hierarchy.session.as_mut().unwrap().id = "new".into();
            view.apply(
                BridgeEvent::Runtime {
                    generation: 0,
                    event: Event::Navigation {
                        hierarchy,
                        scenes: vec![],
                        graph: fixture_graph(&["a", "c", "b", "d", "e", "f", "new"]),
                        geometry: vec![],
                    },
                },
                window,
                cx,
            );
            assert_eq!(view.order, ["a", "c", "b", "new", "d", "e", "f"]);
            assert_eq!(view.level_focus(), Some("new"));
            assert!(view.terminals["new"].read(cx).focus.is_focused(window));
            view.first_frame_content.insert("new".into());
            view.focused = Some("b".into());
            view.cancel_new_card_reveal();
            view.refresh_level(cx);
            assert_eq!(view.order, ["a", "c", "b", "new", "d", "e", "f"]);
            view.graph["nodes"].as_array_mut().unwrap().rotate_right(1);
            view.graph["nodes"][0]["lastUserInteractionSeq"] = json!(13);
            view.refresh_level(cx);
            assert_eq!(view.order, ["new", "a", "c", "b", "d", "e", "f"]);
            view.graph["nodes"][3]["archivedAt"] = json!(1);
            view.refresh_level(cx);
            assert!(view.card_focus_anchor.is_none());
        })
        .unwrap();
    draw(&mut app, 6_900);
    handle
        .update(&mut app, |view, _, cx| {
            assert!(view.card_focus_anchor.is_none());
            view.level_parent_by_scene
                .insert("scene".into(), Some("a".into()));
            view.refresh_level(cx);
            assert!(view.card_focus_anchor.is_none());
            assert_eq!(view.carousel_scroll.offset().x, px(0.));
        })
        .unwrap();
    println!(
        "Maximum painted focus movement {max_painted_delta:?}; terminal B received x; wheel {wheel_delta:?}; drag {drag_delta:?}; edge cruise and new-card placement passed."
    );
}
