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
        intent: super::CardFocusAnchorIntent::KeepFocusVisible,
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
fn card_sort_modes_handle_pending_selection_legacy_graphs_and_failed_saves() {
    use super::{CardSortMode, Command, ConnectionPhase, SettingsPage};

    let (_events, incoming) = async_channel::unbounded();
    let (commands, drain) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let window = AnyWindowHandle::from(handle);
    handle
        .update(&mut app, |view, window, cx| {
            view.toggle_settings(window, cx);
            view.settings
                .as_ref()
                .unwrap()
                .0
                .update(cx, |settings, cx| {
                    settings.select_page(SettingsPage::SessionCards, window, cx);
                    settings.probe_card_sort_focus(2, window);
                });
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(window, &app);
    draw_wheel_browsing_frame(&mut app, handle, 1_000);
    visual.simulate_keystrokes("enter enter");
    let third = CardSortMode::KeepInteractionPosition;
    let requests: Vec<_> = drain()
        .into_iter()
        .filter_map(|command| match command {
            Command::SetCardSortMode { request_id, mode } => Some((request_id, mode)),
            _ => None,
        })
        .collect();
    assert_eq!(requests.len(), 1);
    let (first, mode) = requests[0];
    assert_eq!(mode, third);
    let event = |request_id, error| BridgeEvent::Runtime {
        generation: 0,
        event: Event::CardSortModeResult {
            request_id,
            mode: third,
            error,
        },
    };
    handle
        .update(&mut app, |view, window, cx| {
            assert_eq!(view.displayed_card_sort_mode(), third);
            let selected = |view: &Workspace, cx: &gpui::App| {
                view.settings
                    .as_ref()
                    .unwrap()
                    .0
                    .read(cx)
                    .test_card_sort_selection()
            };
            assert_eq!(selected(view, cx), third);
            assert_eq!(view.card_sort_mode, CardSortMode::RecentActivity);
            let mut new_projection = fixture_graph(&["a", "b", "c", "d", "e"]);
            new_projection["cardSortMode"] = json!(third);
            view.replace_fork_graph(new_projection, window, cx);
            view.apply(event(first + 100, None), window, cx);
            assert_eq!(view.card_sort_mode, CardSortMode::RecentActivity);
            view.apply(event(first, Some("test write failed".into())), window, cx);
            assert_eq!(
                view.displayed_card_sort_mode(),
                CardSortMode::RecentActivity
            );
            assert_eq!(selected(view, cx), CardSortMode::RecentActivity);
            assert!(view.task_toast_error);

            view.set_card_sort_mode(third, cx);
            let request = view.pending_card_sort.unwrap().0;
            view.apply(
                BridgeEvent::Connection {
                    generation: 0,
                    phase: ConnectionPhase::Reconnecting,
                },
                window,
                cx,
            );
            view.apply(event(request, None), window, cx);
            assert_eq!(
                view.displayed_card_sort_mode(),
                CardSortMode::RecentActivity
            );

            view.set_card_sort_mode(third, cx);
            let request = view.pending_card_sort.unwrap().0;
            view.apply(event(request, None), window, cx);
            view.replace_fork_graph(fixture_graph(&["a", "b", "c", "d", "e"]), window, cx);
            assert_eq!(view.card_sort_mode, third);
            let mut manual = fixture_graph(&["a", "b", "c", "d", "e"]);
            manual["cardSortMode"] = json!(CardSortMode::Manual);
            // The explicit mode takes precedence even over a contradictory legacy flag.
            view.replace_fork_graph(manual, window, cx);
            assert_eq!(view.card_sort_mode, CardSortMode::Manual);

            view.read_only = Some(super::ReadOnlyState::default());
            view.settings
                .as_ref()
                .unwrap()
                .0
                .update(cx, |settings, cx| {
                    settings.update_notification_workspace_read_only(true, window, cx);
                    settings.probe_card_sort_focus(2, window);
                });
        })
        .unwrap();
    let _ = drain();
    draw_wheel_browsing_frame(&mut app, handle, 1_050);
    visual.simulate_keystrokes("enter space");
    assert!(
        !drain()
            .into_iter()
            .any(|command| matches!(command, Command::SetCardSortMode { .. }))
    );
}

#[cfg(debug_assertions)]
#[test]
fn protected_card_stays_painted_and_receives_input_with_three_cards() {
    three_cards_follow_selected_order_strategy(super::CardSortMode::KeepInteractionPosition);
}

#[cfg(debug_assertions)]
fn assert_left_card_hint_position(
    view: &Workspace,
    frame: &std::collections::HashMap<String, gpui::Bounds<gpui::Pixels>>,
    count: usize,
    phase: &str,
) {
    let viewport = view.carousel_scroll.bounds();
    let tab = frame["left-card-tab"];
    let badge = frame[&format!("left-card-hint-{count}")];
    let first_visible_left = frame
        .iter()
        .filter(|(id, bounds)| {
            id.starts_with("session-header-")
                && bounds.right() > viewport.left() + px(0.5)
                && bounds.left() < viewport.right()
        })
        .map(|(_, bounds)| bounds.left().max(viewport.left()))
        .reduce(|left, right| left.min(right))
        .unwrap();
    let available_gap = first_visible_left - viewport.left() - px(7.);
    let expected_gap = if available_gap >= px(2.) {
        available_gap.min(px(11.))
    } else {
        available_gap.min(px(0.))
    };
    let tab_gap = first_visible_left - tab.right();
    println!(
        "{phase}: scroll={:.2}, leading={:.2}, viewport={viewport:?}, tab={tab:?}, gap={tab_gap:?}, ‹{count}={badge:?}",
        view.carousel_logical_scroll(),
        view.carousel_scroll_space.leading,
    );
    assert_eq!(tab.size.width, px(7.), "{phase}");
    assert!(
        tab.left() >= viewport.left() && tab.right() <= viewport.right(),
        "{phase}"
    );
    assert_eq!(tab.top(), viewport.top() + px(10.), "{phase}");
    assert_eq!(tab.bottom(), viewport.bottom() - px(10.), "{phase}");
    assert!(
        (tab_gap - expected_gap).abs() <= px(1.),
        "{phase}: gap={tab_gap:?}, room for {available_gap:?}"
    );
    assert_eq!(badge.left(), tab.left(), "{phase}");
    assert!(badge.right() <= viewport.right(), "{phase}");
    assert_eq!(badge.top(), tab.bottom(), "{phase}");
    assert_eq!(badge.bottom(), viewport.bottom(), "{phase}");
}

#[test]
fn left_card_breath_has_three_peaks_and_stops_after_3600_ms() {
    let since = 500.;
    let breath = |elapsed| super::left_card_breath(since + elapsed, since);
    for elapsed in [
        -1.,
        3_600.,
        3_601.,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert_eq!(breath(elapsed), None, "elapsed {elapsed}");
    }
    assert_eq!(super::left_card_breath(since, f64::NAN), None);
    for (elapsed, expected) in [
        (0., 1.),
        (300., 0.5),
        (600., 0.),
        (1_200., 1.),
        (1_800., 0.),
        (2_400., 1.),
        (3_000., 0.),
    ] {
        let actual = breath(elapsed).unwrap();
        assert!(
            (actual - expected).abs() < 1e-6,
            "elapsed {elapsed}: {actual}"
        );
    }
    let samples: Vec<_> = (0..3_600)
        .map(|elapsed| breath(f64::from(elapsed)).unwrap())
        .collect();
    let interior_peaks: Vec<_> = samples
        .windows(3)
        .enumerate()
        .filter(|(_, window)| window[0] < window[1] && window[1] > window[2])
        .map(|(index, _)| index + 1)
        .collect();
    assert_eq!(interior_peaks, [1_200, 2_400]);
    assert!(samples[0] > samples[1]);
    let valleys: Vec<_> = samples
        .windows(3)
        .enumerate()
        .filter(|(_, window)| window[0] > window[1] && window[1] < window[2])
        .map(|(index, _)| index + 1)
        .collect();
    assert_eq!(valleys, [600, 1_800, 3_000]);
}

#[test]
fn left_card_breath_lightens_the_accent_without_changing_alpha() {
    use gpui::{Styled, rgba};

    let accent = 0xd33a327f;
    let peak = 0xe7938e7f;
    assert_eq!(super::lighten_left_card_accent(accent, 0.), accent);
    assert_eq!(super::lighten_left_card_accent(accent, 0.45), peak);

    let mut palette = *super::AppTheme::Dark.palette();
    palette.workspace.accent = accent;
    for (elapsed, progress, expected_color) in [
        (0., 0., peak),
        (600., 1., accent),
        (3_599., 1., peak),
        (3_600., 1., peak),
        (3_601., 1., peak),
    ] {
        let breath = super::left_card_breath(elapsed, 0.);
        let [mut tab, _] = super::left_card_hint(1, px(0.), progress, breath, &palette);
        let style = tab.style();
        assert_eq!(style.background, Some(rgba(expected_color).into()));
        assert_eq!(style.opacity, Some(progress));
    }
}

#[cfg(debug_assertions)]
thread_local! {
    static LEFT_CARD_FRAMES: RefCell<Option<Vec<Value>>> = const { RefCell::new(None) };
    static LEFT_CARD_PAINT: RefCell<Option<Vec<Value>>> = const { RefCell::new(None) };
}

#[cfg(debug_assertions)]
pub(super) fn left_card_paint_probe(id: &str) -> Option<gpui::Canvas<()>> {
    use gpui::Styled;

    LEFT_CARD_PAINT.with_borrow(Option::is_some).then(|| {
        let id = id.to_owned();
        gpui::canvas(|_, _, _| (), move |bounds, _, window, _| {
            let clipped = bounds.intersect(&window.content_mask().bounds);
            LEFT_CARD_PAINT.with_borrow_mut(|paint| {
                if let Some(paint) = paint {
                    paint.push(json!({"id": id,
                        "left": f32::from(bounds.left()), "right": f32::from(bounds.right()),
                        "top": f32::from(bounds.top()), "bottom": f32::from(bounds.bottom()),
                        "clipped_left": f32::from(clipped.left()), "clipped_right": f32::from(clipped.right()),
                        "clipped_width": f32::from(clipped.size.width),
                        "clipped_height": f32::from(clipped.size.height)}));
                }
            });
        }).absolute().inset_0().size_full()
    })
}

#[cfg(debug_assertions)]
pub(super) fn record_left_card_frame(frame: impl FnOnce() -> Value) {
    LEFT_CARD_FRAMES.with_borrow_mut(|frames| {
        if let Some(frames) = frames {
            frames.push(frame());
        }
    });
}

#[cfg(debug_assertions)]
#[test]
fn left_card_hint_stays_inside_the_carousel_with_sidebar_and_small_gutter() {
    use super::GeometryUpdate;

    for (gutter, expected_gap) in [(10., 3.), (9., 2.), (8., 0.), (7., 0.), (0., -7.)] {
        let (_events, incoming) = async_channel::unbounded();
        let mut app = TestAppContext::single();
        let handle =
            add_wheel_browsing_window(&mut app, RuntimeCommands::for_test(), incoming, "b", &[]);
        let window = AnyWindowHandle::from(handle);
        app.simulate_window_resize(window, size(px(1_160.), px(780.)));
        let mut visual = VisualTestContext::from_window(window, &app);
        install_protected_fixture(&mut app, handle, &["a", "b", "c"], Some(860.));
        handle.update(&mut app, |view, _, _| {
            let owner = view.carousel_owner.clone().unwrap();
            view.geometry.insert(owner.clone(), GeometryUpdate {
                scene_id: "scene".into(), owner_key: owner, layout_revision: 0., now: 0,
                geometry: json!({"focusedSessionId": "b", "anchorSessionId": "b", "anchorViewportOffset": gutter}),
            });
            view.card_focus_anchor = None;
            view.card_geometry.clear();
            view.card_motion.clear();
            view.restore_geometry = true;
        }).unwrap();
        draw_wheel_browsing_frame(&mut app, handle, 1_000);
        LEFT_CARD_PAINT.with_borrow_mut(|paint| *paint = Some(Vec::new()));
        draw_wheel_browsing_frame(&mut app, handle, 1_220);
        let paint = LEFT_CARD_PAINT.with_borrow_mut(|paint| paint.take().unwrap());
        let bounds = |id| paint.iter().find(|record| record["id"] == id).unwrap();
        let sidebar = visual.debug_bounds("workspace-sidebar").unwrap();
        let (viewport, scroll) = handle
            .update(&mut app, |view, _, _| {
                (
                    view.carousel_scroll.bounds(),
                    view.carousel_logical_scroll(),
                )
            })
            .unwrap();
        let viewport_left = f64::from(f32::from(viewport.left()));
        let viewport_right = f64::from(f32::from(viewport.right()));
        let card = bounds("b");
        let tab = bounds("tab");
        let badge = bounds("badge");
        let card_left = card["clipped_left"].as_f64().unwrap();
        let tab_right = tab["right"].as_f64().unwrap();
        let gap = card_left - tab_right;
        println!(
            "LEFT_CARD_SIDEBAR_FRAME {}",
            json!({"gutter": gutter, "gap": gap, "scroll": scroll,
            "sidebar_right": f32::from(sidebar.right()), "viewport": {"left": viewport_left, "right": viewport_right,
            "top": f32::from(viewport.top()), "bottom": f32::from(viewport.bottom())},
            "card": card, "tab": tab, "badge": badge})
        );
        assert_eq!(sidebar.right(), viewport.left());
        assert_eq!(viewport.size.width, px(900.));
        assert_eq!(card_left - viewport_left, gutter);
        for cue in [tab, badge] {
            assert!(
                cue["left"].as_f64().unwrap() >= viewport_left,
                "cue entered the sidebar: {cue}"
            );
            assert!(cue["right"].as_f64().unwrap() <= viewport_right);
        }
        assert_eq!(tab["clipped_width"], 7.);
        assert_eq!(tab["left"], badge["left"]);
        assert_eq!(gap, expected_gap);
    }
}

#[cfg(debug_assertions)]
#[test]
fn left_card_visibility_trace() {
    use super::{Command, GeometryUpdate};

    for (case, window_width, width, initial, steps, restored_offset) in [
        (
            "a-click",
            2_260.,
            620.,
            &["b", "c", "a"][..],
            &[(1, &["a", "b", "c"][..])][..],
            None,
        ),
        (
            "b-input",
            2_260.,
            620.,
            &["b", "c", "a", "d", "e"][..],
            &[(1, &["a", "b", "c", "d", "e"][..])][..],
            None,
        ),
        (
            "c-sliver",
            1_160.,
            860.,
            &["d", "b", "a", "c"][..],
            &[(1, &["a", "b", "d", "c"][..])][..],
            Some(15.),
        ),
        (
            "c-occluded",
            1_160.,
            860.,
            &["d", "b", "a", "c"][..],
            &[(1, &["a", "b", "d", "c"][..])][..],
            Some(0.),
        ),
        (
            "d-repeat",
            1_160.,
            860.,
            &["b", "a", "c", "d"][..],
            &[
                (1, &["a", "b", "c", "d"][..]),
                (7, &["a", "c", "b", "d"][..]),
                (13, &["c", "a", "b", "d"][..]),
                (22, &["a", "b", "c", "d"][..]),
            ][..],
            None,
        ),
    ] {
        super::TEST_REDUCED_MOTION.set(Some(false));
        let (_events, incoming) = async_channel::unbounded();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let mut app = TestAppContext::single();
        let focus = if case == "a-click" { "a" } else { "b" };
        let handle = add_wheel_browsing_window(&mut app, commands, incoming, focus, &[]);
        let window = AnyWindowHandle::from(handle);
        app.simulate_window_resize(window, size(px(window_width), px(780.)));
        let mut visual = VisualTestContext::from_window(window, &app);
        install_protected_fixture(&mut app, handle, initial, Some(width));
        if case != "a-click" {
            handle
                .update(&mut app, |view, _, _| {
                    view.card_focus_anchor = None;
                    view.card_geometry.clear();
                    view.card_motion.clear();
                })
                .unwrap();
        }
        if let Some(offset) = restored_offset {
            handle.update(&mut app, |view, _, _| {
                let owner = view.carousel_owner.clone().unwrap();
                view.geometry.insert(owner.clone(), GeometryUpdate {
                    scene_id: "scene".into(), owner_key: owner, layout_revision: 0., now: 0,
                    geometry: json!({"focusedSessionId": "b", "anchorSessionId": "b", "anchorViewportOffset": offset}),
                });
                view.restore_geometry = true;
            }).unwrap();
        }

        let paint = |app: &mut TestAppContext, elapsed, stage| {
            LEFT_CARD_FRAMES.with_borrow_mut(|frames| *frames = Some(Vec::new()));
            LEFT_CARD_PAINT.with_borrow_mut(|paint| *paint = Some(Vec::new()));
            let bounds = super::workspace_wiring::capture_wiring_bounds(|| {
                draw_wheel_browsing_frame(app, handle, elapsed)
            });
            let mut frames = LEFT_CARD_FRAMES.with_borrow_mut(|frames| frames.take().unwrap());
            assert_eq!(frames.len(), 1);
            let mut frame = frames.pop().unwrap();
            frame["paint_order"] =
                json!(LEFT_CARD_PAINT.with_borrow_mut(|paint| paint.take().unwrap()));
            handle
                .update(app, |view, window, _| {
                    let viewport = view.carousel_scroll.bounds();
                    let bounds_value = |bounds: &gpui::Bounds<gpui::Pixels>| {
                        json!({"left": f32::from(bounds.left()), "right": f32::from(bounds.right()),
                            "top": f32::from(bounds.top()), "bottom": f32::from(bounds.bottom())})
                    };
                    frame["case"] = json!(case);
                    frame["stage"] = json!(stage);
                    frame["elapsed"] = json!(elapsed);
                    frame["actual_scroll"] = json!(view.carousel_logical_scroll());
                    frame["viewport_left"] = json!(f32::from(viewport.left()));
                    frame["viewport_bounds"] = bounds_value(&viewport);
                    frame["mouse_inside"] = json!(viewport.contains(&window.mouse_position()));
                    if let Some(badge) =
                        bounds.get(&format!("left-card-hint-{}", frame["hidden_count"]))
                    {
                        frame["badge_bounds"] = bounds_value(badge);
                    }
                    for card in frame["cards"].as_array_mut().unwrap() {
                        let id = card["id"].as_str().unwrap();
                        if let Some(header) = bounds.get(&format!("session-header-{id}")) {
                            card["painted_left"] =
                                json!(f32::from(header.left() - viewport.left()));
                            card["painted_right"] =
                                json!(f32::from(header.right() - viewport.left()));
                            card["visible_width"] = json!(
                                f32::from(
                                    header.right().min(viewport.right())
                                        - header.left().max(viewport.left())
                                )
                                .max(0.)
                            );
                        }
                    }
                })
                .unwrap();
            println!("LEFT_CARD_FRAME {frame}");
            let viewport = &frame["viewport_bounds"];
            for cue in frame["paint_order"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item["id"] == "tab" || item["id"] == "badge")
            {
                assert!(cue["left"].as_f64().unwrap() >= viewport["left"].as_f64().unwrap());
                assert!(cue["right"].as_f64().unwrap() <= viewport["right"].as_f64().unwrap());
            }
            frame
        };
        paint(&mut app, 740, "mount");
        if case != "a-click" {
            let outside = point(px(20.), px(200.));
            visual.simulate_mouse_move(outside, None, Modifiers::none());
            handle
                .update(&mut app, |view, window, cx| {
                    assert!(
                        !view
                            .carousel_scroll
                            .bounds()
                            .contains(&window.mouse_position())
                    );
                    assert!(view.card_interaction_anchor.is_none());
                    view.terminals["b"].read(cx).focus.clone().focus(window);
                })
                .unwrap();
        }
        let before = paint(&mut app, 1_000, "before");
        let mut last = Value::Null;
        let mut a_flew = false;
        for index in 1..=61 {
            if let Some((_, order)) = steps.iter().find(|(step, _)| *step == index) {
                let graph = protected_fixture(order, Some(width));
                if case == "a-click" {
                    click_card(&mut app, &mut visual, handle, "b");
                    handle
                        .update(&mut app, |view, window, cx| {
                            let request = view.pending_card_focus_request().unwrap();
                            reply_to_card_click(view, window, cx, "b", request, graph);
                        })
                        .unwrap();
                } else {
                    let _ = drain();
                    app.simulate_input(window, "x");
                    assert!(drain().iter().any(|command| matches!(command,
                        Command::Input { session_id, bytes, .. } if session_id == "b" && bytes == b"x"
                    )), "{case}: input must reach B");
                    handle
                        .update(&mut app, |view, window, cx| {
                            view.apply(
                                BridgeEvent::Runtime {
                                    generation: 0,
                                    event: Event::Graph(graph),
                                },
                                window,
                                cx,
                            );
                            assert!(view.card_interaction_anchor.is_none());
                        })
                        .unwrap();
                }
            }
            last = paint(&mut app, 1_000 + 16 * index, "activity");
            a_flew |= last["flights"]
                .as_array()
                .unwrap()
                .iter()
                .any(|id| id == "a");
        }
        if case == "c-occluded" {
            assert!(a_flew);
            assert_eq!(last["hidden"], json!(["a"]));
            assert_eq!(last["flights_count"], 0);
            assert_eq!(last["actual_scroll"], before["actual_scroll"]);
        }
        if case != "c-sliver" {
            let paint = last["paint_order"].as_array().unwrap();
            let tab = paint.iter().find(|item| item["id"] == "tab").unwrap();
            let badge = paint.iter().find(|item| item["id"] == "badge").unwrap();
            let nearest_card_left = paint
                .iter()
                .filter(|item| {
                    item["id"] != "tab"
                        && item["id"] != "badge"
                        && item["clipped_width"].as_f64().unwrap() > 0.5
                })
                .map(|item| item["clipped_left"].as_f64().unwrap())
                .reduce(f64::min)
                .unwrap();
            let tab_left = tab["left"].as_f64().unwrap();
            let tab_right = tab["right"].as_f64().unwrap();
            let gap = nearest_card_left - tab_right;
            let viewport = &last["viewport_bounds"];
            let available_gap = nearest_card_left - viewport["left"].as_f64().unwrap() - 7.;
            let expected_gap = if available_gap >= 2. {
                available_gap.min(11.)
            } else {
                available_gap.min(0.)
            };
            let top = viewport["top"].as_f64().unwrap();
            let bottom = viewport["bottom"].as_f64().unwrap();
            assert_eq!(tab["clipped_width"], 7., "{case}");
            assert_eq!(tab["clipped_height"], bottom - top - 20., "{case}");
            assert!((gap - expected_gap).abs() <= 0.5, "{case}: gap={gap}");
            assert_eq!(tab["left"], badge["left"], "{case}");
            assert_eq!(tab["top"], top + 10., "{case}");
            assert_eq!(tab["bottom"], badge["top"], "{case}");
            assert_eq!(badge["bottom"], bottom, "{case}");
            assert_eq!(badge["clipped_height"], 10., "{case}");
            assert_eq!(badge["clipped_left"], badge["left"], "{case}");
            assert_eq!(badge["clipped_right"], badge["right"], "{case}");
            assert!(
                paint
                    .iter()
                    .filter(|item| item["id"] != "tab" && item["id"] != "badge")
                    .all(|item| {
                        item["clipped_right"].as_f64().unwrap() <= tab_left
                            || item["clipped_left"].as_f64().unwrap()
                                >= badge["right"].as_f64().unwrap()
                            || item["bottom"].as_f64().unwrap() <= badge["top"].as_f64().unwrap()
                            || item["clipped_width"] == 0.
                    }),
                "{case}: the badge must not cover a card"
            );
        }
        if case.starts_with("c-") {
            let pointer = handle
                .update(&mut app, |view, _, _| {
                    view.carousel_scroll.bounds().center()
                })
                .unwrap();
            let offsets: &[f32] = if case == "c-sliver" {
                &[-2.25, -0.5]
            } else {
                &[5., 3., 7.]
            };
            for (step, &dx) in offsets.iter().enumerate() {
                wheel_at(&mut visual, pointer, dx, 0.);
                paint(&mut app, 1_992 + step as u64 * 16, "manual-wheel");
            }
        }
        if case == "a-click" {
            super::TEST_REDUCED_MOTION.set(Some(true));
            let reduced = paint(&mut app, 1_992, "reduced-motion");
            let peak = handle
                .update(&mut app, |view, _, _| {
                    let fill: gpui::Fill = gpui::rgba(super::lighten_left_card_accent(
                        view.theme_palette().workspace.accent,
                        0.45,
                    ))
                    .into();
                    format!("{:?}", Some(fill))
                })
                .unwrap();
            assert_eq!(reduced["tab_style"], json!([peak, 1.]));
        }
        println!("LEFT_CARD_RESULT {case} {last}");
        super::TEST_REDUCED_MOTION.set(None);
    }
}

#[cfg(debug_assertions)]
#[test]
fn left_card_flight_paints_above_b_without_taking_mouse_or_keyboard_input() {
    use super::Command;
    let (_events, incoming) = async_channel::unbounded();
    let (commands, drain) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(2260.), px(780.)));
    let mut visual = VisualTestContext::from_window(window, &app);
    promote_a_behind_pinned_b(&mut app, &mut visual, handle);
    let paint = |app: &mut TestAppContext, time| {
        super::workspace_wiring::capture_wiring_bounds(|| {
            draw_wheel_browsing_frame(app, handle, time)
        })
    };
    let initial = paint(&mut app, 1_220)["session-header-b"];
    let pointer = handle
        .update(&mut app, |view, _, cx| {
            let surface = view.terminals["b"].read(cx);
            let point = surface.cell_center_for_link_probe(22, 4);
            assert!(surface.contains_position(point));
            point
        })
        .unwrap();
    let mut crossing = None;
    for time in (1_220..1_521).step_by(10) {
        let frame = paint(&mut app, time);
        assert_eq!(frame["session-header-b"], initial);
        if let Some(flight) = frame.get("left-card-flight-a")
            && flight.contains(&pointer)
        {
            crossing = Some((time, *flight));
            break;
        }
    }
    let (time, flight) = crossing.expect("the departing whole card must fly over B's terminal");
    assert!(flight.top() < initial.top());
    let _ = drain();
    visual.simulate_mouse_move(pointer, None, Modifiers::none());
    visual.simulate_click(pointer, Modifiers::none());
    wheel_at(&mut visual, pointer, 0., 60.);
    app.simulate_input(window, "q");
    let input: Vec<_> = drain()
        .into_iter()
        .filter_map(|command| match command {
            Command::Input {
                session_id, bytes, ..
            } => Some((session_id, bytes)),
            _ => None,
        })
        .collect();
    assert!(input.iter().all(|(id, _)| id == "b"), "{input:?}");
    assert!(
        input
            .iter()
            .any(|(_, bytes)| bytes.starts_with(b"\x1b[<0;") && bytes.ends_with(b"M")),
        "{input:?}"
    );
    assert!(
        input
            .iter()
            .any(|(_, bytes)| bytes.starts_with(b"\x1b[<0;") && bytes.ends_with(b"m")),
        "{input:?}"
    );
    assert!(
        input
            .iter()
            .any(|(_, bytes)| bytes.starts_with(b"\x1b[<64;")),
        "{input:?}"
    );
    assert!(input.contains(&("b".into(), b"q".to_vec())), "{input:?}");
    let _ = paint(&mut app, 1_850);
    let fading = paint(&mut app, 1_880);
    let settled = paint(&mut app, 2_050);
    assert_eq!(settled["session-header-b"], initial);
    assert!(!settled.contains_key("left-card-flight-a"));
    assert!(settled.contains_key("left-card-hint-1"));
    handle
        .update(&mut app, |view, _, _| {
            assert_left_card_hint_position(view, &settled, 1, "settled");
            assert_left_card_hint_position(view, &fading, 1, "fade-in");
            assert!(settled["left-card-hint-1"].top() >= drawn_bounds(view, "b").bottom());
        })
        .unwrap();
    println!(
        "Flight at {time} ms: {flight:?}; B: {initial:?}; hint: {:?}",
        settled["left-card-hint-1"]
    );
}

#[cfg(debug_assertions)]
#[test]
fn left_card_breath_does_not_restart_when_a_visible_hint_survives_resize() {
    let (_events, incoming) = async_channel::unbounded();
    let (commands, _drain) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(2260.), px(780.)));
    let mut visual = VisualTestContext::from_window(window, &app);
    promote_a_behind_pinned_b(&mut app, &mut visual, handle);
    draw_wheel_browsing_frame(&mut app, handle, 1_220);
    draw_wheel_browsing_frame(&mut app, handle, 1_850);
    let hint_since = |app: &mut TestAppContext| {
        handle
            .update(app, |view, _, _| view.left_card_cues.hint_since)
            .unwrap()
    };
    let since = hint_since(&mut app).expect("the hidden card must show a hint");
    draw_wheel_browsing_frame(&mut app, handle, 6_000);
    app.simulate_window_resize(window, size(px(2260.), px(820.)));
    let resized = super::workspace_wiring::capture_wiring_bounds(|| {
        draw_wheel_browsing_frame(&mut app, handle, 6_010)
    });
    assert!(resized.contains_key("left-card-hint-1"));
    assert_eq!(hint_since(&mut app), Some(since));
}

#[cfg(debug_assertions)]
#[test]
fn left_card_cue_counts_all_hidden_cards_and_caps_simultaneous_flights() {
    for reduced in [false, true] {
        super::TEST_REDUCED_MOTION.set(Some(reduced));
        let (_events, incoming) = async_channel::unbounded();
        let (commands, _drain) = RuntimeCommands::recording_for_test();
        let mut app = TestAppContext::single();
        let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
        let window = AnyWindowHandle::from(handle);
        app.simulate_window_resize(window, size(px(3760.), px(780.)));
        let mut visual = VisualTestContext::from_window(window, &app);
        install_protected_fixture(&mut app, handle, &["b", "c", "d", "e", "a"], Some(620.));
        handle
            .update(&mut app, |view, _, _| {
                view.card_focus_anchor = None;
                view.card_geometry.clear();
                view.card_motion.clear();
            })
            .unwrap();
        let paint = |app: &mut TestAppContext, time| {
            super::workspace_wiring::capture_wiring_bounds(|| {
                draw_wheel_browsing_frame(app, handle, time)
            })
        };
        let cold = paint(&mut app, 1_000);
        assert!(!cold.keys().any(|id| id.starts_with("left-card-")));
        let pointer = click_card(&mut app, &mut visual, handle, "b");
        handle
            .update(&mut app, |view, window, cx| {
                let request = view.pending_card_focus_request().unwrap();
                reply_to_card_click(
                    view,
                    window,
                    cx,
                    "b",
                    request,
                    protected_fixture(&["a", "b", "c", "d", "e"], Some(620.)),
                );
            })
            .unwrap();
        paint(&mut app, 1_010);
        let first = paint(&mut app, 1_220);
        assert_eq!(first.contains_key("left-card-flight-a"), !reduced);
        let hint_since = |app: &mut TestAppContext| {
            handle
                .update(app, |view, _, _| view.left_card_cues.hint_since)
                .unwrap()
        };
        let first_hint_since = hint_since(&mut app);
        handle
            .update(&mut app, |view, window, cx| {
                view.apply(
                    BridgeEvent::Runtime {
                        generation: 0,
                        event: Event::Graph(protected_fixture(
                            &["a", "c", "d", "e", "b"],
                            Some(620.),
                        )),
                    },
                    window,
                    cx,
                );
            })
            .unwrap();
        paint(&mut app, 1_230);
        let frame = paint(&mut app, 1_440);
        let flights = frame
            .keys()
            .filter(|id| id.starts_with("left-card-flight-"))
            .count();
        assert_eq!(flights, if reduced { 0 } else { 3 });
        assert_eq!(frame.contains_key("left-card-flight-a"), !reduced);
        assert!(frame.contains_key("left-card-hint-4"));
        let shown_since = hint_since(&mut app).unwrap();
        if reduced {
            assert_eq!(first_hint_since, Some(shown_since));
        }
        let settled = paint(&mut app, 1_800);
        assert!(settled.contains_key("left-card-hint-4"));
        assert!(!settled.keys().any(|id| id.starts_with("left-card-flight-")));
        for (delta, time) in [(632.25, 1_910), (0.5, 1_920)] {
            wheel_at(&mut visual, pointer, delta, 0.);
            let scrolled = paint(&mut app, time);
            handle
                .update(&mut app, |view, _, _| {
                    assert_eq!(view.left_card_cues.hint_since, Some(shown_since));
                    assert_left_card_hint_position(view, &scrolled, 3, "after horizontal wheel");
                })
                .unwrap();
        }
        wheel_at(&mut visual, pointer, 2_000., 0.);
        assert!(
            !paint(&mut app, 2_010)
                .keys()
                .any(|id| id.starts_with("left-card-"))
        );
        assert_eq!(hint_since(&mut app), None);
        if !reduced {
            handle
                .update(&mut app, |view, _, cx| {
                    // Reproduce an in-flight card that is left of the viewport
                    // while the canvas is using leading compensation.
                    view.carousel_scroll_space = super::CarouselScrollSpace::for_scroll(
                        -128.,
                        view.carousel_content_width(),
                        3_500.,
                    );
                    view.carousel_scroll.set_offset(point(px(0.), px(0.)));
                    view.capture_card_focus_anchor("b", super::CardFocusAnchorIntent::Browse);
                    view.card_motion
                        .get_mut("a")
                        .unwrap()
                        .reorder_shift
                        .snap(-800.);
                    cx.notify();
                })
                .unwrap();
            let _ = paint(&mut app, 2_020);
            let padded = paint(&mut app, 2_220);
            assert!(hint_since(&mut app).unwrap() > shown_since);
            handle
                .update(&mut app, |view, _, _| {
                    assert_eq!(view.carousel_scroll_space.leading, 128.);
                    assert_left_card_hint_position(view, &padded, 1, "128 px leading space");
                })
                .unwrap();
            wheel_at(&mut visual, pointer, -60., 0.);
            let less_padding = paint(&mut app, 2_240);
            handle
                .update(&mut app, |view, _, _| {
                    assert_eq!(view.carousel_scroll_space.leading, 68.);
                    assert_left_card_hint_position(view, &less_padding, 1, "68 px leading space");
                })
                .unwrap();
        }
        super::TEST_REDUCED_MOTION.set(None);
    }
}

#[cfg(debug_assertions)]
#[test]
fn left_card_cues_drop_the_flight_on_scope_change_and_do_not_replay_it() {
    use matou_native_desktop::split_tree::{SplitDirection, SplitTree};

    for change in [
        "resize",
        "split",
        "level",
        "canvas",
        "reconnect",
        "manual",
        "recent",
    ] {
        let (_events, incoming) = async_channel::unbounded();
        let (commands, _drain) = RuntimeCommands::recording_for_test();
        let mut app = TestAppContext::single();
        let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
        let window = AnyWindowHandle::from(handle);
        app.simulate_window_resize(window, size(px(2260.), px(780.)));
        let mut visual = VisualTestContext::from_window(window, &app);
        promote_a_behind_pinned_b(&mut app, &mut visual, handle);
        let paint = |app: &mut TestAppContext, time| {
            super::workspace_wiring::capture_wiring_bounds(|| {
                draw_wheel_browsing_frame(app, handle, time)
            })
        };
        assert!(
            paint(&mut app, 1_220).contains_key("left-card-flight-a"),
            "{change}"
        );
        if change == "resize" {
            app.simulate_window_resize(window, size(px(2260.), px(820.)));
        } else {
            handle
                .update(&mut app, |view, window, cx| match change {
                    "split" => {
                        view.capture_geometry(Some("b".into()), false, window, cx);
                        let mut split = SplitTree::single("scene".into(), "b");
                        assert!(split.split_session("b", "c", SplitDirection::Horizontal));
                        let owner = view.carousel_owner.as_ref().unwrap();
                        view.geometry.get_mut(owner).unwrap().geometry["splitLayout"] =
                            split.canvas_layout();
                        view.sync_split_layout();
                    }
                    "level" => {
                        view.level_parent_by_scene
                            .insert("scene".into(), Some("b".into()));
                        view.refresh_level(cx);
                    }
                    "canvas" => {
                        let mut hierarchy = view.hierarchy.clone().unwrap();
                        hierarchy.scene.as_mut().unwrap().id = "another-scene".into();
                        let mut graph = protected_fixture(&["a", "b", "c"], Some(620.));
                        graph["sceneId"] = json!("another-scene");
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
                    }
                    "reconnect" => {
                        let hierarchy = view.hierarchy.clone().unwrap();
                        view.retire_transport(0, cx);
                        view.apply(
                            BridgeEvent::Runtime {
                                generation: 0,
                                event: Event::Ready {
                                    hierarchy,
                                    scenes: vec![],
                                    graph: protected_fixture(&["a", "b", "c"], Some(620.)),
                                    geometry: vec![],
                                },
                            },
                            window,
                            cx,
                        );
                        mark_fixture_terminals_ready(view);
                    }
                    "manual" => view.configure_card_sort_mode(super::CardSortMode::Manual, cx),
                    "recent" => {
                        view.configure_card_sort_mode(super::CardSortMode::RecentActivity, cx)
                    }
                    _ => unreachable!(),
                })
                .unwrap();
        }
        let frame = paint(&mut app, 1_260);
        assert!(
            !frame.keys().any(|id| id.starts_with("left-card-flight-")),
            "{change}"
        );
        if matches!(change, "split" | "level" | "canvas" | "manual" | "recent") {
            assert!(
                !frame.keys().any(|id| id.starts_with("left-card-")),
                "{change}"
            );
        }
    }
}

#[cfg(debug_assertions)]
#[test]
fn protected_click_on_second_card_keeps_natural_scroll_when_ranks_are_unchanged() {
    use super::Command;
    let (_events, incoming) = async_channel::unbounded();
    let (commands, drain) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(1776.), px(780.)));
    let mut visual = VisualTestContext::from_window(window, &app);
    let order = ["a", "b", "c", "d"];
    install_protected_fixture(&mut app, handle, &order, None);
    handle
        .update(&mut app, |view, _, _| {
            view.card_motion.clear();
            view.card_geometry.clear();
        })
        .unwrap();
    draw_wheel_browsing_frame(&mut app, handle, 1_000);
    click_card(&mut app, &mut visual, handle, "a");
    draw_wheel_browsing_frame(&mut app, handle, 1_010);
    handle
        .update(&mut app, |view, _, _| {
            let viewport = view.carousel_scroll.bounds();
            let a = drawn_bounds(view, "a");
            let b = drawn_bounds(view, "b");
            assert_eq!(viewport.size.width, px(1516.));
            assert_eq!(view.carousel_logical_scroll(), 0.);
            assert!(!view.carousel_scroll_space.has_padding());
            assert_eq!(a.left() - viewport.left(), px(10.));
            assert_eq!(a.size.width, px(620.));
            assert_eq!(b.left() - viewport.left(), px(642.));
            assert_eq!(b.size.width, px(365.));
        })
        .unwrap();

    let pointer = click_card(&mut app, &mut visual, handle, "b");
    handle
        .update(&mut app, |view, window, cx| {
            let request = view.pending_card_focus_request().unwrap();
            let mut ranked = protected_fixture(&order, None);
            ranked["nodes"][0]["lastUserInteractionSeq"] = json!(12);
            reply_to_card_click(view, window, cx, "b", request, ranked);
            assert_eq!(view.order, order);
        })
        .unwrap();
    let mut frames = Vec::new();
    for elapsed in [1_020, 1_080, 1_220, 1_450, 1_650] {
        draw_wheel_browsing_frame(&mut app, handle, elapsed);
        handle
            .update(&mut app, |view, window, cx| {
                let viewport = view.carousel_scroll.bounds();
                assert_eq!(view.carousel_hit(pointer, false).as_deref(), Some("b"));
                assert!(view.terminals["b"].read(cx).focus.is_focused(window));
                frames.push((
                    view.carousel_logical_scroll(),
                    view.carousel_scroll_space.leading,
                    view.carousel_scroll_space.trailing,
                    f32::from(drawn_bounds(view, "b").left() - viewport.left()),
                ));
            })
            .unwrap();
    }
    // The fixture also emits terminal mouse reports for both accepted clicks.
    let _ = drain();
    app.simulate_input(window, "x");
    let input: Vec<_> = drain()
        .into_iter()
        .filter_map(|command| match command {
            Command::Input {
                session_id, bytes, ..
            } => Some((session_id, bytes)),
            _ => None,
        })
        .collect();
    assert_eq!(input, [("b".into(), b"x".to_vec())]);
    assert!(
        frames.iter().all(|&(scroll, leading, trailing, _)| {
            scroll.abs() <= 0.05 && leading == 0. && trailing == 0.
        }),
        "unchanged order should not scroll or add padding: (scroll, leading, trailing, B left) {frames:?}"
    );
    assert!((frames.last().unwrap().3 - 387.).abs() <= 1., "{frames:?}");
    println!("(scroll, leading, trailing, B left): {frames:?}");
}

#[cfg(debug_assertions)]
#[test]
fn legacy_activity_sort_moves_the_card_when_the_normal_scroll_range_is_too_short() {
    three_cards_follow_selected_order_strategy(super::CardSortMode::RecentActivity);
}

#[cfg(debug_assertions)]
#[test]
fn protected_card_stays_under_the_pointer_with_reduced_motion() {
    super::TEST_REDUCED_MOTION.set(Some(true));
    three_cards_follow_selected_order_strategy(super::CardSortMode::KeepInteractionPosition);
    super::TEST_REDUCED_MOTION.set(None);
}

#[cfg(debug_assertions)]
fn three_cards_follow_selected_order_strategy(mode: super::CardSortMode) {
    let keep_position = mode == super::CardSortMode::KeepInteractionPosition;

    let (_events, incoming) = async_channel::unbounded();
    let (commands, _drain) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(1580.), px(780.)));
    let mut visual = VisualTestContext::from_window(window, &app);
    let graph = |ids: &[&str]| {
        let mut graph = fixture_graph(ids);
        graph["cardSortMode"] = json!(mode);
        graph
    };
    let inputs = Rc::new(RefCell::new(Vec::new()));
    handle
        .update(&mut app, |view, window, cx| {
            view.replace_fork_graph(graph(&["b", "c", "a"]), window, cx);
            view.card_focus_anchor = None;
            view.card_motion.clear();
            view.card_geometry.clear();
            view.carousel_scroll.set_offset(point(px(0.), px(0.)));
            view.refresh_level(cx);
            view.restore_geometry = false;
            view.focus_follow_until = None;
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
    let paint = |app: &mut TestAppContext, elapsed| {
        super::workspace_wiring::capture_wiring_bounds(|| {
            draw_wheel_browsing_frame(app, handle, elapsed)
        })
    };
    let first = paint(&mut app, 1_000);
    let body = handle
        .update(&mut app, |view, _, _| {
            assert_eq!(view.carousel_scroll.bounds().size.width, px(1320.));
            view.carousel_slot_bounds(0, "b").unwrap()
        })
        .unwrap();
    let pointer = point(body.center().x, body.top() + px(18.));
    visual.simulate_mouse_move(pointer, None, Modifiers::none());
    visual.simulate_click(pointer, Modifiers::none());
    handle
        .update(&mut app, |view, window, cx| {
            assert_eq!(view.carousel_hit(pointer, false).as_deref(), Some("b"));
            assert_eq!(view.level_focus(), Some("b"));
            assert!(view.terminals["b"].read(cx).focus.is_focused(window));
            let mut hierarchy = view.hierarchy.clone().unwrap();
            hierarchy.session.as_mut().unwrap().id = "b".into();
            let mut ranked = graph(&["a", "b", "c"]);
            ranked["nodes"][0]["lastUserInteractionSeq"] = json!(12);
            if let Some(request_id) = view.pending_card_focus_request() {
                ranked["cardFocusRequestId"] = json!(request_id);
            }
            view.apply(
                BridgeEvent::Runtime {
                    generation: 0,
                    event: Event::Navigation {
                        hierarchy,
                        scenes: vec![],
                        graph: ranked,
                        geometry: vec![],
                    },
                },
                window,
                cx,
            );
            assert_eq!(view.order, ["a", "b", "c"]);
        })
        .unwrap();
    for elapsed in [1_010, 1_070, 1_190, 1_450, 1_600] {
        let frame = paint(&mut app, elapsed);
        let delta = (frame["session-header-b"].left() - first["session-header-b"].left()).abs();
        if keep_position {
            assert!(delta <= px(1.), "frame {elapsed}: B moved {delta:?}");
        } else {
            assert!(
                delta > px(100.),
                "legacy frame {elapsed} unexpectedly held B in place"
            );
        }
        handle
            .update(&mut app, |view, window, cx| {
                assert_eq!(
                    view.carousel_hit(pointer, false).as_deref() == Some("b"),
                    keep_position
                );
                assert!(view.terminals["b"].read(cx).focus.is_focused(window));
                if super::TEST_REDUCED_MOTION.get() == Some(true) {
                    assert!(
                        view.card_motion
                            .values()
                            .all(|motion| motion.drawn_shift == px(0.))
                    );
                }
            })
            .unwrap();
        app.simulate_input(window, "x");
    }
    assert_eq!(*inputs.borrow(), vec![("b", b"x".to_vec()); 5]);
}

#[cfg(debug_assertions)]
fn protected_fixture(order: &[&str], width: Option<f64>) -> Value {
    let mut graph = fixture_graph(order);
    graph["sceneId"] = json!("scene");
    graph["cardSortMode"] = json!(super::CardSortMode::KeepInteractionPosition);
    if let Some(width) = width {
        for node in graph["nodes"].as_array_mut().unwrap() {
            node["customWidth"] = json!(width);
        }
    }
    graph
}

#[cfg(debug_assertions)]
fn install_protected_fixture(
    app: &mut TestAppContext,
    handle: gpui::WindowHandle<Workspace>,
    order: &[&str],
    width: Option<f64>,
) {
    handle
        .update(app, |view, window, cx| {
            view.replace_fork_graph(protected_fixture(order, width), window, cx);
            view.refresh_level(cx);
            view.restore_geometry = false;
            view.focus_follow_until = None;
        })
        .unwrap();
}

#[cfg(debug_assertions)]
fn mark_fixture_terminals_ready(view: &mut Workspace) {
    for id in view.terminals.keys() {
        view.first_frame_content.insert(id.clone());
        view.session_frames.insert(id.clone());
        view.restoring_sessions.remove(id);
        view.recovery.insert(id.clone(), RecoveryState::Ready);
    }
}

#[cfg(debug_assertions)]
fn reply_to_card_click(
    view: &mut Workspace,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<Workspace>,
    id: &str,
    request_id: u64,
    mut graph: Value,
) {
    let mut hierarchy = view.hierarchy.clone().unwrap();
    hierarchy.session.as_mut().unwrap().id = id.into();
    graph["focusedSessionId"] = json!(id);
    graph["cardFocusRequestId"] = json!(request_id);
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
}

#[cfg(debug_assertions)]
fn click_card(
    app: &mut TestAppContext,
    visual: &mut VisualTestContext,
    handle: gpui::WindowHandle<Workspace>,
    id: &str,
) -> gpui::Point<gpui::Pixels> {
    let pointer = handle
        .update(app, |view, _, _| {
            let index = view
                .drawn_session_cards()
                .find(|(_, card)| *card == id)
                .unwrap()
                .0;
            let bounds = view.carousel_slot_bounds(index, id).unwrap();
            let position = point(bounds.center().x, bounds.top() + px(110.));
            assert_eq!(view.carousel_hit(position, false).as_deref(), Some(id));
            position
        })
        .unwrap();
    click_card_at(app, visual, handle, id, pointer);
    pointer
}

#[cfg(debug_assertions)]
fn click_card_at(
    app: &mut TestAppContext,
    visual: &mut VisualTestContext,
    handle: gpui::WindowHandle<Workspace>,
    id: &str,
    pointer: gpui::Point<gpui::Pixels>,
) {
    visual.simulate_mouse_move(pointer, None, Modifiers::none());
    visual.simulate_click(pointer, Modifiers::none());
    handle
        .update(app, |view, window, cx| {
            assert_eq!(view.level_focus(), Some(id));
            assert!(view.terminals[id].read(cx).focus.is_focused(window));
        })
        .unwrap();
}

#[cfg(debug_assertions)]
#[test]
fn protected_promotion_padding_is_absolute_and_browsing_consumes_only_the_gesture() {
    let (_events, incoming) = async_channel::unbounded();
    let (commands, _drain) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(2260.), px(780.)));
    let mut visual = VisualTestContext::from_window(window, &app);
    install_protected_fixture(&mut app, handle, &["b", "c", "a"], Some(620.));
    draw_wheel_browsing_frame(&mut app, handle, 1_000);
    for (step, (id, order, scroll, padding)) in [
        ("b", ["a", "b", "c"], 632., 728.),
        ("c", ["b", "a", "c"], 632., 728.),
        ("a", ["c", "b", "a"], 1264., 1360.),
    ]
    .into_iter()
    .enumerate()
    {
        let pointer = click_card(&mut app, &mut visual, handle, id);
        handle
            .update(&mut app, |view, window, cx| {
                let request = view.pending_card_focus_request().unwrap();
                reply_to_card_click(
                    view,
                    window,
                    cx,
                    id,
                    request,
                    protected_fixture(&order, Some(620.)),
                );
            })
            .unwrap();
        let start = 1_010 + 250 * step as u64;
        for elapsed in [start, start + 90, start + 220, start + 220] {
            draw_wheel_browsing_frame(&mut app, handle, elapsed);
            handle
                .update(&mut app, |view, _, _| {
                    assert!((view.carousel_logical_scroll() - scroll).abs() <= 0.05);
                    assert!((view.carousel_scroll_space.trailing - padding).abs() <= 0.05);
                    assert_eq!(view.carousel_scroll_space.leading, 0.);
                    assert_eq!(view.carousel_hit(pointer, false).as_deref(), Some(id));
                })
                .unwrap();
        }
    }

    let terminal_input = Rc::new(RefCell::new(Vec::new()));
    let (terminal, blank) = handle
        .update(&mut app, |view, _, cx| {
            let viewport = view.carousel_scroll.bounds();
            let surface = &view.terminals["a"];
            let terminal = surface.read(cx).cell_center_for_link_probe(1, 18);
            assert!(surface.read(cx).contains_position(terminal));
            let blank = point(viewport.right() - px(30.), terminal.y);
            assert!(view.carousel_hit(blank, false).is_none());
            assert!(!view.carousel_mounted_terminals.contains("c"));

            let terminal_input = Rc::clone(&terminal_input);
            cx.subscribe(surface, move |_, _, event: &SurfaceEvent, _| {
                if let SurfaceEventKind::Input(bytes) = &event.kind {
                    terminal_input.borrow_mut().extend_from_slice(bytes);
                }
            })
            .detach();
            (terminal, blank)
        })
        .unwrap();

    // The focused terminal keeps vertical wheel dispatch. Moving farther into
    // the empty tail cannot increase the protected range.
    visual.simulate_mouse_move(terminal, None, Modifiers::none());
    wheel_at(&mut visual, terminal, 0., 60.);
    assert!(
        terminal_input.borrow().starts_with(b"\x1b[<64;"),
        "{:?}",
        terminal_input.borrow()
    );
    wheel_at(&mut visual, blank, -24., 0.);
    draw_wheel_browsing_frame(&mut app, handle, 1_800);
    let scroll = |app: &mut TestAppContext| {
        handle
            .update(app, |view, _, _| view.carousel_logical_scroll())
            .unwrap()
    };
    assert!((scroll(&mut app) - 1264.).abs() <= 0.05);
    wheel_at(&mut visual, blank, 24., 0.);
    draw_wheel_browsing_frame(&mut app, handle, 1_810);
    assert!((scroll(&mut app) - 1240.).abs() <= 0.05);
    visual.simulate_mouse_down(blank, MouseButton::Left, Modifiers::none());
    visual.simulate_mouse_move(
        point(blank.x + px(16.), blank.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    draw_wheel_browsing_frame(&mut app, handle, 1_820);
    visual.simulate_mouse_up(
        point(blank.x + px(16.), blank.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    assert!((scroll(&mut app) - 1224.).abs() <= 0.05);
}

#[cfg(debug_assertions)]
#[test]
fn protected_colliding_focus_replies_leave_the_latest_click_and_animated_frame_in_charge() {
    use super::Command;
    let (_events, incoming) = async_channel::unbounded();
    let (commands, drain) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(2260.), px(780.)));
    let mut visual = VisualTestContext::from_window(window, &app);
    install_protected_fixture(&mut app, handle, &["b", "c", "a"], Some(620.));
    draw_wheel_browsing_frame(&mut app, handle, 1_000);
    click_card(&mut app, &mut visual, handle, "b");
    let ranked = || protected_fixture(&["a", "b", "c"], Some(620.));
    handle
        .update(&mut app, |view, window, cx| {
            let request = view.pending_card_focus_request().unwrap();
            reply_to_card_click(view, window, cx, "b", request, ranked());
        })
        .unwrap();
    let _ = drain();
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
    let mut latest_click = None;
    for (id, time) in [("a", 1_015), ("b", 1_019), ("a", 1_023)] {
        draw_wheel_browsing_frame(&mut app, handle, time);
        // The center can lie under another card while the order animation is interrupted.
        let (pointer, scroll) = handle
            .update(&mut app, |view, _, _| {
                let card = drawn_bounds(view, id);
                let pointer = [0.5, 0.25, 0.75, 0.1, 0.9]
                    .into_iter()
                    .map(|fraction| {
                        point(
                            card.left() + card.size.width * fraction,
                            card.top() + px(110.),
                        )
                    })
                    .find(|pointer| view.carousel_hit(*pointer, false).as_deref() == Some(id))
                    .unwrap_or_else(|| panic!("{id} must remain clickable at {time}: {card:?}"));
                (pointer, view.carousel_logical_scroll())
            })
            .unwrap();
        click_card_at(&mut app, &mut visual, handle, id, pointer);
        latest_click = Some((pointer, scroll));
    }
    let (pointer, click_scroll) = latest_click.unwrap();
    inputs.borrow_mut().clear();
    let requests: Vec<_> = drain()
        .into_iter()
        .filter_map(|command| match command {
            Command::FocusSessionCard {
                session_id,
                request_id,
                ..
            } => Some((session_id, request_id)),
            _ => None,
        })
        .collect();
    assert_eq!(
        requests
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        ["a", "b", "a"]
    );
    assert!(requests[0].1 < requests[2].1);

    handle
        .update(&mut app, |view, window, cx| {
            reply_to_card_click(view, window, cx, "a", requests[0].1, ranked());
            assert_eq!(view.pending_card_focus_request(), Some(requests[2].1));
            reply_to_card_click(view, window, cx, "b", requests[1].1, ranked());
            view.apply(
                BridgeEvent::Runtime {
                    generation: 0,
                    event: Event::CardFocusFailed {
                        request_id: requests[0].1,
                        message: "stale response".into(),
                    },
                },
                window,
                cx,
            );
            assert_eq!(view.level_focus(), Some("a"));
            assert!(view.terminals["a"].read(cx).focus.is_focused(window));
        })
        .unwrap();
    app.simulate_input(window, "x");
    let painted = super::workspace_wiring::capture_wiring_bounds(|| {
        draw_wheel_browsing_frame(&mut app, handle, 1_035)
    });
    handle
        .update(&mut app, |view, window, cx| {
            let (_, left, width) = view.card_geometry[0];
            let x = f64::from(f32::from(pointer.x - view.carousel_scroll.bounds().left()));
            let closest = click_scroll.clamp(left - x + 1., left + width - x - 1.);
            assert!(
                closest < -36.,
                "this click needs leading padding: {closest}"
            );
            assert!((view.carousel_logical_scroll() - closest).abs() <= 0.1);
            assert!((view.carousel_scroll_space.leading + closest).abs() <= 0.1);
            assert_eq!(view.carousel_scroll.offset().x, px(0.));
            assert_eq!(
                view.carousel_hit(pointer, false).as_deref(),
                Some("a"),
                "point {pointer:?} must hit the pixel-rounded A at {:?}",
                drawn_bounds(view, "a")
            );
            assert_eq!(view.card_motion["a"].drawn_shift, px(0.));
            reply_to_card_click(view, window, cx, "a", requests[2].1, ranked());
            assert!(view.pending_card_focus_request().is_none());
        })
        .unwrap();
    let settled = super::workspace_wiring::capture_wiring_bounds(|| {
        draw_wheel_browsing_frame(&mut app, handle, 1_300)
    });
    assert!(
        (painted["session-header-a"].left() - settled["session-header-a"].left()).abs() <= px(1.)
    );
    handle
        .update(&mut app, |view, _, _| {
            assert_eq!(view.carousel_hit(pointer, false).as_deref(), Some("a"));
        })
        .unwrap();
    app.simulate_input(window, "y");
    assert_eq!(
        *inputs.borrow(),
        [("a", b"x".to_vec()), ("a", b"y".to_vec())]
    );

    let (blank, before) = handle
        .update(&mut app, |view, _, _| {
            let blank = point(view.carousel_scroll.bounds().left() + px(36.), pointer.y);
            assert!(view.carousel_hit(blank, false).is_none());
            (blank, view.carousel_logical_scroll())
        })
        .unwrap();
    wheel_at(&mut visual, blank, -24., 0.);
    draw_wheel_browsing_frame(&mut app, handle, 1_320);
    handle
        .update(&mut app, |view, _, _| {
            assert!((view.carousel_logical_scroll() - before - 24.).abs() <= 0.05);
        })
        .unwrap();
}

#[cfg(debug_assertions)]
#[test]
fn protected_geometry_saves_both_fields_in_the_natural_coordinates() {
    use super::CarouselScrollSpace;
    let (_events, incoming) = async_channel::unbounded();
    let (commands, _drain) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(&mut app, commands, incoming, "b", &[]);
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(1580.), px(780.)));
    install_protected_fixture(&mut app, handle, &["a", "b", "c"], Some(620.));
    draw_wheel_browsing_frame(&mut app, handle, 1_000);

    let (hierarchy, saved_layouts) = handle
        .update(&mut app, |view, window, cx| {
            let owner = view.carousel_owner.clone().unwrap();
            let split = json!({"tree": {"fixture": true}, "focusedSessionId": "b"});
            view.geometry.get_mut(&owner).unwrap().geometry["splitLayout"] = split.clone();
            // A rightward layout shift is still active while the user has consumed
            // some of its leading padding, before the next GPUI prepaint.
            view.carousel_scroll_space = CarouselScrollSpace::for_scroll(-250., 1904., 1320.);
            view.carousel_scroll.set_offset(point(px(-80.), px(0.)));
            assert_eq!(view.carousel_logical_scroll(), -170.);
            view.capture_geometry(Some("b".into()), false, window, cx);
            let saved = &view.geometry[&owner].geometry;
            assert_eq!(saved["scrollLeft"], 0.);
            assert_eq!(saved["anchorViewportOffset"], 642.);
            assert_eq!(saved["splitLayout"], split);
            let left = view.geometry[&owner].clone();

            view.carousel_scroll_space = CarouselScrollSpace::for_scroll(800., 1904., 1320.);
            view.carousel_scroll.set_offset(point(px(-800.), px(0.)));
            view.capture_geometry(Some("b".into()), false, window, cx);
            let saved = &view.geometry[&owner].geometry;
            assert_eq!(saved["scrollLeft"], 584.);
            assert_eq!(saved["anchorViewportOffset"], 58.);
            assert_eq!(saved["splitLayout"], split);
            let mut hierarchy = view.hierarchy.clone().unwrap();
            hierarchy.session.as_mut().unwrap().id = "b".into();
            (hierarchy, [left, view.geometry[&owner].clone()])
        })
        .unwrap();

    for (saved, scroll) in saved_layouts.into_iter().zip([0., 584.]) {
        let (_events, incoming) = async_channel::unbounded();
        let reopened = app.add_window(|window, cx| {
            Workspace::with_launch_options(RuntimeCommands::for_test(), incoming, window, cx, None)
        });
        app.simulate_window_resize(reopened.into(), size(px(1580.), px(780.)));
        reopened
            .update(&mut app, |view, window, cx| {
                view.apply(
                    BridgeEvent::Runtime {
                        generation: 0,
                        event: Event::Ready {
                            hierarchy: hierarchy.clone(),
                            scenes: vec![],
                            graph: protected_fixture(&["a", "b", "c"], Some(620.)),
                            geometry: vec![saved],
                        },
                    },
                    window,
                    cx,
                );
                mark_fixture_terminals_ready(view);
            })
            .unwrap();
        for elapsed in [2_000, 2_015, 2_420] {
            draw_wheel_browsing_frame(&mut app, reopened, elapsed);
            reopened
                .update(&mut app, |view, _, _| {
                    assert_eq!(
                        view.card_sort_mode,
                        super::CardSortMode::KeepInteractionPosition
                    );
                    assert_eq!(view.level_focus(), Some("b"));
                    assert_eq!(view.order, ["a", "b", "c"]);
                    assert!(!view.carousel_scroll_space.has_padding());
                    assert_eq!(view.carousel_logical_scroll(), scroll);
                })
                .unwrap();
        }
    }
}

#[cfg(debug_assertions)]
#[test]
fn protected_cold_restore_has_no_padding_but_reconnect_retains_the_drawn_anchor() {
    let (_events, incoming) = async_channel::unbounded();
    let (commands, _drain) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(2260.), px(780.)));
    let mut visual = VisualTestContext::from_window(window, &app);
    install_protected_fixture(&mut app, handle, &["b", "c", "a"], Some(620.));
    draw_wheel_browsing_frame(&mut app, handle, 1_000);
    let pointer = click_card(&mut app, &mut visual, handle, "b");
    let ranked = protected_fixture(&["a", "b", "c"], Some(620.));
    handle
        .update(&mut app, |view, window, cx| {
            view.apply(
                BridgeEvent::Runtime {
                    generation: 0,
                    event: Event::Graph(ranked.clone()),
                },
                window,
                cx,
            );
            assert_eq!(view.focused.as_deref(), Some("a"));
            assert_eq!(view.level_focus(), Some("b"));
        })
        .unwrap();
    draw_wheel_browsing_frame(&mut app, handle, 1_020);
    let (hierarchy, geometry) = handle
        .update(&mut app, |view, window, cx| {
            assert_eq!(view.carousel_hit(pointer, false).as_deref(), Some("b"));
            assert!((view.carousel_logical_scroll() - 632.).abs() <= 0.05);
            view.capture_geometry(Some("b".into()), false, window, cx);
            let geometry = view.geometry[view.carousel_owner.as_ref().unwrap()].clone();
            let mut hierarchy = view.hierarchy.clone().unwrap();
            hierarchy.session.as_mut().unwrap().id = "b".into();
            // Losing the acknowledgement does not close the current window.
            view.retire_transport(0, cx);
            // The headless test window has no native handle for the recovery overlay.
            mark_fixture_terminals_ready(view);
            (hierarchy, geometry)
        })
        .unwrap();
    draw_wheel_browsing_frame(&mut app, handle, 1_060);
    handle
        .update(&mut app, |view, window, cx| {
            assert_eq!(view.carousel_hit(pointer, false).as_deref(), Some("b"));
            assert!((view.carousel_logical_scroll() - 632.).abs() <= 0.05);
            view.apply(
                BridgeEvent::Runtime {
                    generation: 0,
                    event: Event::Ready {
                        hierarchy: hierarchy.clone(),
                        scenes: vec![],
                        graph: ranked.clone(),
                        geometry: vec![geometry.clone()],
                    },
                },
                window,
                cx,
            );
            mark_fixture_terminals_ready(view);
        })
        .unwrap();
    draw_wheel_browsing_frame(&mut app, handle, 1_300);
    handle
        .update(&mut app, |view, _, _| {
            assert!(view.card_interaction_anchor.is_some());
            assert_eq!(view.carousel_hit(pointer, false).as_deref(), Some("b"));
            assert!((view.carousel_logical_scroll() - 632.).abs() <= 0.05);
        })
        .unwrap();

    let (_reopened_events, reopened_incoming) = async_channel::unbounded();
    let reopened = app.add_window(|window, cx| {
        Workspace::with_launch_options(
            RuntimeCommands::for_test(),
            reopened_incoming,
            window,
            cx,
            None,
        )
    });
    app.simulate_window_resize(reopened.into(), size(px(2260.), px(780.)));
    reopened
        .update(&mut app, |view, window, cx| {
            view.apply(
                BridgeEvent::Runtime {
                    generation: 0,
                    event: Event::Ready {
                        hierarchy,
                        scenes: vec![],
                        graph: ranked,
                        geometry: vec![geometry],
                    },
                },
                window,
                cx,
            );
            mark_fixture_terminals_ready(view);
            assert!(view.card_geometry.is_empty());
        })
        .unwrap();
    for elapsed in [2_000, 2_050, 2_500] {
        draw_wheel_browsing_frame(&mut app, reopened, elapsed);
        reopened
            .update(&mut app, |view, _, _| {
                assert_eq!(
                    view.card_sort_mode,
                    super::CardSortMode::KeepInteractionPosition
                );
                assert!(view.card_interaction_anchor.is_none());
                assert!(!view.carousel_scroll_space.has_padding());
                assert_eq!(view.carousel_logical_scroll(), 0.);
                assert_eq!(view.level_focus(), Some("b"));
                assert_eq!(view.order, ["a", "b", "c"]);
                assert_eq!(view.carousel_hit(pointer, false).as_deref(), Some("a"));
            })
            .unwrap();
    }
}

#[cfg(debug_assertions)]
#[test]
fn protected_cold_first_frame_reveals_an_offscreen_selected_session() {
    use super::GeometryUpdate;
    let (_events, incoming) = async_channel::unbounded();
    let (_cold_events, cold_incoming) = async_channel::unbounded();
    let mut app = TestAppContext::single();
    let source =
        add_wheel_browsing_window(&mut app, RuntimeCommands::for_test(), incoming, "e", &[]);
    let (owner, mut hierarchy) = source
        .update(&mut app, |view, _, _| {
            (
                view.carousel_owner.clone().unwrap(),
                view.hierarchy.clone().unwrap(),
            )
        })
        .unwrap();
    hierarchy.session.as_mut().unwrap().id = "e".into();
    let handle = app.add_window(|window, cx| {
        Workspace::with_launch_options(RuntimeCommands::for_test(), cold_incoming, window, cx, None)
    });
    app.simulate_window_resize(handle.into(), size(px(1580.), px(780.)));
    handle
        .update(&mut app, |view, window, cx| {
            let geometry = GeometryUpdate {
                scene_id: "scene".into(),
                owner_key: owner,
                layout_revision: 0.,
                now: 0,
                geometry: json!({
                    "scrollLeft": 0., "focusedSessionId": "e",
                    "anchorSessionId": "e", "anchorViewportOffset": 2538.,
                }),
            };
            view.apply(
                BridgeEvent::Runtime {
                    generation: 0,
                    event: Event::Ready {
                        hierarchy,
                        scenes: vec![],
                        graph: protected_fixture(&["a", "b", "c", "d", "e"], Some(620.)),
                        geometry: vec![geometry],
                    },
                },
                window,
                cx,
            );
            mark_fixture_terminals_ready(view);
            assert!(view.card_geometry.is_empty());
        })
        .unwrap();
    for time in [2_000, 2_020, 2_500] {
        let frame = super::workspace_wiring::capture_wiring_bounds(|| {
            draw_wheel_browsing_frame(&mut app, handle, time)
        });
        assert!(frame.contains_key("left-card-hint-2"));
        assert!(!frame.keys().any(|id| id.starts_with("left-card-flight-")));
        handle
            .update(&mut app, |view, _, _| {
                assert!(!view.carousel_scroll_space.has_padding());
                assert!((view.carousel_logical_scroll() - 1848.).abs() <= 0.05);
                let viewport = view.carousel_scroll.bounds();
                let card = view.carousel_slot_bounds(4, "e").unwrap();
                assert!(card.left() > viewport.left() && card.right() < viewport.right());
            })
            .unwrap();
    }
    for mode in [
        super::CardSortMode::Manual,
        super::CardSortMode::RecentActivity,
    ] {
        handle
            .update(&mut app, |view, _, cx| {
                view.configure_card_sort_mode(mode, cx)
            })
            .unwrap();
        let frame = super::workspace_wiring::capture_wiring_bounds(|| {
            draw_wheel_browsing_frame(&mut app, handle, 2_510)
        });
        assert!(!frame.keys().any(|id| id.starts_with("left-card-")));
        handle
            .update(&mut app, |view, _, _| {
                let viewport = view.carousel_scroll.bounds();
                assert!(drawn_bounds(view, "b").right() <= viewport.left() + px(0.5));
            })
            .unwrap();
    }
}

#[cfg(debug_assertions)]
#[test]
fn protected_real_corner_click_survives_both_width_and_lift_changes() {
    verify_protected_corner_while_card_changes_shape(12);
}

#[cfg(debug_assertions)]
#[test]
fn review_custom_skin_keeps_an_accepted_corner_inside_the_moving_card() {
    verify_protected_corner_while_card_changes_shape(15);
}

#[cfg(debug_assertions)]
fn verify_protected_corner_while_card_changes_shape(radius: u32) {
    let (_events, incoming) = async_channel::unbounded();
    let (commands, _drain) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(2460.), px(780.)));
    if radius == 15 {
        install_test_card_radius(&mut app, handle, radius);
    }
    let mut visual = VisualTestContext::from_window(window, &app);
    install_protected_fixture(&mut app, handle, &["b", "c", "a"], Some(680.));
    draw_wheel_browsing_frame(&mut app, handle, 1_000);
    let pointer = handle
        .update(&mut app, |view, _, _| {
            let card = view.carousel_slot_bounds(0, "b").unwrap();
            point(card.right() - px(10.), card.bottom() - px(2.))
        })
        .unwrap();
    visual.simulate_mouse_move(pointer, None, Modifiers::none());
    visual.simulate_click(pointer, Modifiers::none());
    handle
        .update(&mut app, |view, window, cx| {
            let request = view.pending_card_focus_request().unwrap();
            let mut graph = protected_fixture(&["a", "b", "c"], Some(680.));
            graph["nodes"][1]["customWidth"] = json!(620.);
            reply_to_card_click(view, window, cx, "b", request, graph);
        })
        .unwrap();
    for elapsed in [1_025, 1_100, 1_220, 1_600] {
        draw_wheel_browsing_frame(&mut app, handle, elapsed);
        handle
            .update(&mut app, |view, _, _| {
                let bounds = view.carousel_slot_bounds(1, "b").unwrap();
                assert!(super::session_card_hit_with_radius(
                    &bounds,
                    pointer,
                    px(radius as f32)
                ));
                assert_eq!(view.carousel_hit(pointer, false).as_deref(), Some("b"));
                assert_eq!(bounds.size.width, px(620.));
                assert!(view.card_motion["b"].drawn_lift > px(-2.));
            })
            .unwrap();
    }
}

#[cfg(debug_assertions)]
#[test]
fn protected_edge_navigation_and_reveal_take_over_from_the_drawn_offset() {
    let (_events, incoming) = async_channel::unbounded();
    let (commands, _drain) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(2260.), px(780.)));
    let mut visual = VisualTestContext::from_window(window, &app);
    install_protected_fixture(&mut app, handle, &["b", "c", "a"], Some(620.));
    draw_wheel_browsing_frame(&mut app, handle, 1_000);
    let pointer = click_card(&mut app, &mut visual, handle, "b");
    handle
        .update(&mut app, |view, window, cx| {
            let request = view.pending_card_focus_request().unwrap();
            reply_to_card_click(
                view,
                window,
                cx,
                "b",
                request,
                protected_fixture(&["a", "b", "c"], Some(620.)),
            );
        })
        .unwrap();
    draw_wheel_browsing_frame(&mut app, handle, 1_010);
    draw_wheel_browsing_frame(&mut app, handle, 1_300);
    let edge = handle
        .update(&mut app, |view, _, _| {
            point(view.carousel_scroll.bounds().left() + px(30.), pointer.y)
        })
        .unwrap();
    visual.simulate_mouse_move(pointer, None, Modifiers::none());
    visual.simulate_mouse_move(edge, None, Modifiers::none());
    draw_wheel_browsing_frame(&mut app, handle, 1_495);
    let before_reveal = handle
        .update(&mut app, |view, window, cx| {
            assert_eq!(view.edge_scroll_card.as_deref(), Some("a"));
            let now = view.carousel_logical_scroll();
            assert!((604. ..632.).contains(&now), "first edge step: {now}");
            let graph = protected_fixture(&["a", "b", "c", "d"], Some(620.));
            view.apply(
                BridgeEvent::Runtime {
                    generation: 0,
                    event: Event::Graph(graph),
                },
                window,
                cx,
            );
            mark_fixture_terminals_ready(view);
            view.start_new_card_reveal("d".into(), view.carousel_owner.clone().unwrap(), false);
            now
        })
        .unwrap();
    handle
        .update(&mut app, |view, _, _| {
            assert!((view.carousel_logical_scroll() - before_reveal).abs() <= 1.);
        })
        .unwrap();
    draw_wheel_browsing_frame(&mut app, handle, 1_510);
    handle
        .update(&mut app, |view, _, _| {
            let scroll = view.carousel_logical_scroll();
            assert!(
                (before_reveal - 28. ..=before_reveal).contains(&scroll) && scroll > 536.,
                "reveal moved from {before_reveal} to {scroll} in the first 15 ms, animation {:?}",
                view.new_card_reveal
                    .as_ref()
                    .and_then(|reveal| reveal.animation),
            );
        })
        .unwrap();
    draw_wheel_browsing_frame(&mut app, handle, 1_980);
    handle
        .update(&mut app, |view, _, _| {
            assert!(view.new_card_reveal.is_none());
            assert!(!view.carousel_scroll_space.has_padding());
            assert!(view.card_interaction_anchor.is_none());
        })
        .unwrap();
    wheel_at(&mut visual, pointer, 186., 0.);
    draw_wheel_browsing_frame(&mut app, handle, 1_985);
    handle
        .update(&mut app, |view, _, _| {
            view.start_new_card_reveal("d".into(), view.carousel_owner.clone().unwrap(), false);
        })
        .unwrap();
    draw_wheel_browsing_frame(&mut app, handle, 1_990);
    handle
        .update(&mut app, |view, _, _| {
            assert!(view.new_card_in_order());
        })
        .unwrap();
    let pointer = click_card(&mut app, &mut visual, handle, "d");
    draw_wheel_browsing_frame(&mut app, handle, 2_010);
    handle
        .update(&mut app, |view, window, cx| {
            assert!(view.new_card_reveal.is_none());
            assert_eq!(view.carousel_hit(pointer, false).as_deref(), Some("d"));
            assert_eq!(
                view.card_interaction_anchor.as_ref().unwrap().session_id,
                "d"
            );
            let request_id = view.pending_card_focus_request().unwrap();
            view.apply(
                BridgeEvent::Runtime {
                    generation: 0,
                    event: Event::CardFocusFailed {
                        request_id,
                        message: "test focus rejection".into(),
                    },
                },
                window,
                cx,
            );
            assert!(view.card_interaction_anchor.is_none());
            assert_eq!(view.level_focus(), Some("b"));
            assert!(view.terminals["b"].read(cx).focus.is_focused(window));
        })
        .unwrap();
}

#[cfg(debug_assertions)]
#[test]
fn protected_click_space_does_not_follow_split_deleted_cards_or_another_canvas() {
    use matou_native_desktop::split_tree::{SplitDirection, SplitTree};
    let (_events, incoming) = async_channel::unbounded();
    let (commands, _drain) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(2260.), px(780.)));
    let mut visual = VisualTestContext::from_window(window, &app);
    install_protected_fixture(&mut app, handle, &["b", "c", "a"], Some(620.));
    draw_wheel_browsing_frame(&mut app, handle, 1_000);
    click_card(&mut app, &mut visual, handle, "b");
    handle
        .update(&mut app, |view, window, cx| {
            let request = view.pending_card_focus_request().unwrap();
            reply_to_card_click(
                view,
                window,
                cx,
                "b",
                request,
                protected_fixture(&["a", "b", "c"], Some(620.)),
            );
        })
        .unwrap();
    draw_wheel_browsing_frame(&mut app, handle, 1_020);
    handle
        .update(&mut app, |view, _, _| {
            assert!(view.carousel_scroll_space.has_padding());
            let mut split = SplitTree::single("scene".into(), "b");
            assert!(split.split_session("b", "c", SplitDirection::Horizontal));
            let owner = view.carousel_owner.as_ref().unwrap();
            view.geometry.get_mut(owner).unwrap().geometry["splitLayout"] = split.canvas_layout();
            view.sync_split_layout();
        })
        .unwrap();
    draw_wheel_browsing_frame(&mut app, handle, 1_045);
    handle
        .update(&mut app, |view, _, _| {
            assert!(view.active_split_tree().is_some());
            assert!(view.card_interaction_anchor.is_none());
            assert!(!view.carousel_scroll_space.has_padding());
            let owner = view.carousel_owner.as_ref().unwrap();
            view.geometry.get_mut(owner).unwrap().geometry["splitLayout"] = Value::Null;
            view.sync_split_layout();
        })
        .unwrap();
    draw_wheel_browsing_frame(&mut app, handle, 1_300);
    click_card(&mut app, &mut visual, handle, "b");
    handle
        .update(&mut app, |view, window, cx| {
            view.apply(
                BridgeEvent::Runtime {
                    generation: 0,
                    event: Event::ScenesDisposed(vec!["b".into()]),
                },
                window,
                cx,
            );
            view.apply(
                BridgeEvent::Runtime {
                    generation: 0,
                    event: Event::Graph(protected_fixture(&["a", "c"], Some(620.))),
                },
                window,
                cx,
            );
        })
        .unwrap();
    draw_wheel_browsing_frame(&mut app, handle, 1_340);
    handle
        .update(&mut app, |view, window, cx| {
            assert!(view.card_interaction_anchor.is_none());
            assert!(!view.order.iter().any(|id| id == "b"));
            let previous_owner = view.carousel_owner.clone();
            let mut hierarchy = view.hierarchy.clone().unwrap();
            hierarchy.scene.as_mut().unwrap().id = "another-scene".into();
            hierarchy.session.as_mut().unwrap().id = "a".into();
            view.apply(
                BridgeEvent::Runtime {
                    generation: 0,
                    event: Event::Navigation {
                        hierarchy,
                        scenes: vec![],
                        graph: protected_fixture(&["a", "c"], Some(620.)),
                        geometry: vec![],
                    },
                },
                window,
                cx,
            );
            assert_ne!(view.carousel_owner, previous_owner);
            assert!(view.card_interaction_anchor.is_none());
            assert!(!view.carousel_scroll_space.has_padding());
        })
        .unwrap();
}

#[test]
fn protected_width_and_lift_keep_rounded_and_exclusive_edges_under_the_click() {
    use super::{CardInteractionAnchor, session_card_hit};
    use gpui::Bounds;
    let viewport = Bounds::new(point(px(260.), px(30.)), size(px(1200.), px(700.)));
    let old = Bounds::new(point(px(270.), px(40.)), size(px(620.), px(680.)));
    for (x_from_left, y_from_top) in [
        (618., 300.),
        (290., 678.),
        (5., 3.),
        (615., 3.),
        (5., 677.),
        (615., 677.),
        (280., 310.),
    ] {
        let pointer = point(old.left() + px(x_from_left), old.top() + px(y_from_top));
        assert!(session_card_hit(&old, pointer));
        let anchor = CardInteractionAnchor {
            owner: "scene".into(),
            session_id: "a".into(),
            scroll: 0.,
            rank: 0,
            viewport_left: px(10.),
            pointer,
            rebase: false,
        };
        let (scroll, lift) = anchor
            .position(viewport, (0, 10., 612.), px(-4.), super::CARD_RADIUS)
            .unwrap();
        let frame = Bounds::new(
            point(
                viewport.left() + px((10. - scroll) as f32),
                old.top() + lift,
            ),
            size(px(612.), old.size.height),
        );
        assert!(
            session_card_hit(&frame, pointer),
            "click {pointer:?} missed {frame:?}"
        );
        if x_from_left == 280. {
            assert_eq!((scroll, lift), (0., px(-4.)));
        }
        if y_from_top == 678. {
            assert_eq!(scroll, 0.);
            assert!(lift > px(-2.));
        }
    }
}

#[test]
fn protected_scroll_moves_only_as_far_as_the_nearest_inside_edge() {
    let viewport = gpui::Bounds::new(point(px(260.), px(30.)), size(px(1200.), px(700.)));
    let anchor = super::CardInteractionAnchor {
        owner: "scene".into(),
        session_id: "b".into(),
        scroll: 120.,
        rank: 1,
        viewport_left: px(190.),
        pointer: point(viewport.left() + px(210.), viewport.center().y),
        rebase: false,
    };
    for (left, width, expected) in [(310., 365., 120.), (425., 150., 216.), (10., 150., -51.)] {
        let (scroll, _) = anchor
            .position(viewport, (1, left, width), px(0.), super::CARD_RADIUS)
            .unwrap();
        assert_eq!(scroll, expected);
    }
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

#[cfg(debug_assertions)]
#[test]
fn wheel_browsing_stays_at_the_right_edge_when_hover_width_shrinks() {
    // With a fixed-width D, moving the pointer from expanded B to D collapses B
    // without growing D. The settled right edge moves from 1028 to 888 px.
    verify_wheel_browsing_at_right_edge(
        "a",
        1180.,
        320.,
        &[("d", 432.)],
        &[(1_016, -100.), (1_500, -350.), (1_520, -560.)],
        1028.,
        888.,
    );
}

#[cfg(debug_assertions)]
#[test]
fn wheel_browsing_stays_at_the_right_edge_when_scroll_rounds_up() {
    // At viewport 901, the five fixed widths plus padding/gaps put the right
    // edge at 1282.04. Storing that in Pixels rounds up to 1282.0400390625.
    verify_wheel_browsing_at_right_edge(
        "b",
        1161.,
        100.,
        &[
            ("a", 423.),
            ("b", 423.),
            ("c", 423.),
            ("d", 423.),
            ("e", 423.04),
        ],
        &[
            (1_016, -300.),
            (1_032, -300.),
            (1_048, -300.),
            (1_064, -300.),
            (1_080, -40.),
        ],
        1282.04,
        1282.04,
    );
}

#[cfg(debug_assertions)]
fn verify_wheel_browsing_at_right_edge(
    focused: &str,
    window_width: f32,
    pointer_x: f32,
    widths: &[(&str, f64)],
    events: &[(u64, f32)],
    edge_before_draw: f32,
    settled_edge: f32,
) {
    let (_events, incoming) = async_channel::unbounded();
    let (commands, recorded_commands) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(&mut app, commands, incoming, focused, widths);
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(window_width), px(780.)));
    let mut visual = VisualTestContext::from_window(window, &app);
    let draw = |app: &mut TestAppContext, elapsed| draw_wheel_browsing_frame(app, handle, elapsed);
    draw(&mut app, 1_000);
    let pointer = handle
        .update(&mut app, |view, _, cx| {
            let viewport = view.carousel_scroll.bounds();
            let terminal = view.terminals["a"].read(cx);
            let point = point(
                viewport.left() + px(pointer_x),
                terminal.cell_center_for_link_probe(1, 18).y,
            );
            assert_eq!(view.active_level_focus(), Some(focused));
            assert!(view.carousel_mounted_terminals.contains("a"));
            assert!(terminal.contains_position(point));
            point
        })
        .unwrap();
    let scroll = |app: &mut TestAppContext| {
        handle
            .update(app, |view, _, _| -view.carousel_scroll.offset().x)
            .unwrap()
    };
    let terminal_input = Rc::new(RefCell::new(Vec::new()));
    handle
        .update(&mut app, |view, _, cx| {
            let terminal_input = Rc::clone(&terminal_input);
            cx.subscribe(
                &view.terminals["a"],
                move |_, _, event: &SurfaceEvent, _| {
                    if let SurfaceEventKind::Input(bytes) = &event.kind {
                        terminal_input.borrow_mut().extend_from_slice(bytes);
                    }
                },
            )
            .detach();
        })
        .unwrap();
    let wheel = |visual: &mut VisualTestContext, dx, dy| wheel_at(visual, pointer, dx, dy);

    wheel(&mut visual, 0., 60.);
    assert!(terminal_input.borrow().starts_with(b"\x1b[<64;"));
    assert_eq!(scroll(&mut app), px(0.));
    terminal_input.borrow_mut().clear();
    wheel(&mut visual, -60., 0.);
    draw(&mut app, 1_008);
    assert_eq!(scroll(&mut app), px(60.));
    assert!(terminal_input.borrow().is_empty());

    if focused == "a" {
        let reselect = handle
            .update(&mut app, |view, _, cx| {
                let terminal = view.terminals["a"].read(cx);
                let reselect = terminal.cell_center_for_link_probe(20, 18);
                assert!(view.carousel_scroll.bounds().contains(&reselect));
                assert!(terminal.contains_position(reselect));
                assert!(matches!(
                    view.card_focus_anchor.as_ref().map(|anchor| anchor.intent),
                    Some(super::CardFocusAnchorIntent::Browse)
                ));
                reselect
            })
            .unwrap();
        visual.simulate_click(reselect, Modifiers::none());
        draw(&mut app, 1_010);
        assert_eq!(scroll(&mut app), px(60.));
        handle
            .update(&mut app, |view, _, _| {
                assert_eq!(view.active_level_focus(), Some("a"));
                assert!(matches!(
                    view.card_focus_anchor.as_ref().map(|anchor| anchor.intent),
                    Some(super::CardFocusAnchorIntent::KeepFocusVisible)
                ));
            })
            .unwrap();
    }

    let (&(last_time, last_delta), earlier) = events.split_last().unwrap();
    for &(elapsed, delta) in earlier {
        wheel(&mut visual, delta, 0.);
        draw(&mut app, elapsed);
        // Let B's expansion settle before the next packet at 1500 ms.
        if elapsed == 1_016 && focused == "a" {
            draw(&mut app, 1_480);
        }
    }
    let before_last_wheel = scroll(&mut app);
    assert!(
        before_last_wheel < px(edge_before_draw)
            && before_last_wheel - px(last_delta) > px(edge_before_draw),
        "final wheel packet must cross the right edge from {before_last_wheel:?}"
    );
    wheel(&mut visual, last_delta, 0.);
    // Simulating a platform event can also run an immediate GPUI frame.
    let after_wheel = scroll(&mut app);
    assert!(
        after_wheel >= px(settled_edge - 1.),
        "carousel snapped back after scrolling past {edge_before_draw}px: {before_last_wheel:?} → {after_wheel:?}"
    );

    for elapsed in [
        last_time,
        last_time + 16,
        last_time + 60,
        last_time + 200,
        last_time + 450,
    ] {
        draw(&mut app, elapsed);
        let actual = scroll(&mut app);
        assert!(
            actual >= px(settled_edge - 1.) && actual <= px(edge_before_draw + 1.),
            "carousel snapped back at {elapsed} ms: {after_wheel:?} → {actual:?}"
        );
        handle
            .update(&mut app, |view, _, _| {
                assert_eq!(view.active_level_focus(), Some(focused));
            })
            .unwrap();
    }
    let final_scroll = scroll(&mut app);
    assert!(
        (final_scroll - px(settled_edge)).abs() <= px(1.),
        "{final_scroll:?}"
    );
    let rightmost = handle
        .update(&mut app, |view, _, _| {
            let viewport = view.carousel_scroll.bounds();
            let rightmost = view.carousel_slot_bounds(4, "e").unwrap();
            assert!(rightmost.left() >= viewport.left() && rightmost.right() <= viewport.right());
            rightmost
        })
        .unwrap();

    if focused == "a" {
        let select = point(rightmost.center().x, rightmost.top() + px(18.));
        visual.simulate_mouse_move(select, None, Modifiers::none());
        visual.simulate_click(select, Modifiers::none());
        assert!(recorded_commands().iter().any(|command| matches!(
            command,
            super::Command::FocusSession { session_id, .. } if session_id == "e"
        )));
        handle
            .update(&mut app, |view, _, _| {
                assert_eq!(view.active_level_focus(), Some("e"));
                assert!(matches!(
                    view.card_focus_anchor.as_ref().map(|anchor| anchor.intent),
                    Some(super::CardFocusAnchorIntent::KeepFocusVisible)
                ));
            })
            .unwrap();
    } else {
        handle
            .update(&mut app, |view, _, cx| {
                view.hierarchy.as_mut().unwrap().scene.as_mut().unwrap().id = "other-scene".into();
                view.refresh_level(cx);
                assert!(view.card_focus_anchor.is_none());
                assert_eq!(view.carousel_scroll.offset().x, px(0.));
            })
            .unwrap();
    }
}

#[cfg(debug_assertions)]
#[test]
fn resizing_after_wheel_browsing_keeps_a_visible_focus_card_in_view() {
    verify_resize_after_browsing("b", -612., 188.);
}

#[cfg(debug_assertions)]
#[test]
fn resizing_after_wheel_browsing_does_not_pull_offscreen_focus_back() {
    verify_resize_after_browsing("a", -2_000., 752.);
}

#[cfg(debug_assertions)]
fn verify_resize_after_browsing(focused: &str, wheel_delta: f32, resized_scroll: f32) {
    let (_events, incoming) = async_channel::unbounded();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(
        &mut app,
        RuntimeCommands::for_test(),
        incoming,
        focused,
        &[("a", 800.), ("b", 700.)],
    );
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(1180.), px(780.)));
    let mut visual = VisualTestContext::from_window(window, &app);
    draw_wheel_browsing_frame(&mut app, handle, 1_000);
    let pointer = handle
        .update(&mut app, |view, _, cx| {
            let terminal = view.terminals["a"].read(cx);
            let pointer = terminal.cell_center_for_link_probe(10, 18);
            assert!(terminal.contains_position(pointer));
            pointer
        })
        .unwrap();
    wheel_at(&mut visual, pointer, wheel_delta, 0.);
    draw_wheel_browsing_frame(&mut app, handle, 1_008);

    let focus_is_visible = focused == "b";
    let index = usize::from(focus_is_visible);
    handle
        .update(&mut app, |view, _, _| {
            let viewport = view.carousel_scroll.bounds();
            assert_eq!(viewport.size.width, px(920.));
            let card = view.carousel_slot_bounds(index, focused).unwrap();
            assert_eq!(view.active_level_focus(), Some(focused));
            if focus_is_visible {
                assert_eq!(-view.carousel_scroll.offset().x, px(612.));
                assert_eq!(card.left() - viewport.left(), px(210.));
                assert_eq!(card.right() - viewport.left(), px(910.));
            } else {
                assert!(card.right() <= viewport.left());
            }
        })
        .unwrap();

    app.simulate_window_resize(window, size(px(979.), px(780.)));
    for elapsed in [1_016, 1_032, 1_100, 1_250, 1_450] {
        draw_wheel_browsing_frame(&mut app, handle, elapsed);
    }
    handle
        .update(&mut app, |view, _, _| {
            let viewport = view.carousel_scroll.bounds();
            assert_eq!(viewport.size.width, px(719.));
            let card = view.carousel_slot_bounds(index, focused).unwrap();
            let scroll = -view.carousel_scroll.offset().x;
            assert_eq!(view.active_level_focus(), Some(focused));
            if focus_is_visible {
                assert!(
                    card.left() >= viewport.left() && card.right() <= viewport.right(),
                    "resize clipped the focused card: scroll {scroll:?}, card {card:?}, viewport {viewport:?}"
                );
            } else {
                let rightmost = view.carousel_slot_bounds(4, "e").unwrap();
                assert!(
                    card.right() <= viewport.left() && rightmost.right() <= viewport.right(),
                    "resize pulled the previously offscreen focus back: scroll {scroll:?}"
                );
            }
            assert!((scroll - px(resized_scroll)).abs() <= px(1.), "{scroll:?}");
        })
        .unwrap();
}

#[cfg(debug_assertions)]
#[test]
fn card_header_actions_work_with_and_without_a_terminal_surface() {
    use super::{ConversationMode, TabDialog};

    let (_events, incoming) = async_channel::unbounded();
    let (commands, drain) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let host = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let mut visual = VisualTestContext::from_window(host.into(), &app);
    visual.simulate_resize(size(px(1400.), px(780.)));
    host.update(&mut app, |workspace, window, cx| {
        let node = &mut workspace.graph["nodes"][0];
        node["currentMode"] = "claude-code".into();
        node["cwd"] = "/project".into();
        node["canFork"] = true.into();
        node["historyProviderSessionId"] = "saved".into();
        workspace.refresh_terminals(window, cx);
    })
    .unwrap();
    let selectors = [
        "session-history-open-a",
        "session-loader-open-a",
        "fork-child-a",
        "remove-session-a",
    ];
    for mode in [ConversationMode::Terminal, ConversationMode::Conversation] {
        if mode == ConversationMode::Conversation {
            host.update(&mut app, |workspace, window, cx| {
                workspace.present_conversation_mode("a", mode, window, cx);
                workspace.terminals.remove("a");
                workspace.session_frames.remove("a");
                workspace.recovery.remove("a");
                assert_eq!(
                    workspace.active_terminal_focus(cx),
                    Some(
                        workspace
                            .conversation_view("a")
                            .unwrap()
                            .read(cx)
                            .focus()
                            .clone()
                    )
                );
            })
            .unwrap();
        }
        let bounds = super::workspace_wiring::capture_wiring_bounds(|| {
            draw_wheel_browsing_frame(&mut app, host, 1000);
        });
        let centers = selectors.map(|key| bounds[key].center());
        assert!(centers.windows(2).all(|pair| pair[0].x < pair[1].x));
        assert!(!bounds.contains_key("fork-sibling-a"));
        for (index, center) in centers.into_iter().enumerate() {
            visual.simulate_click(center, Modifiers::none());
            host.update(&mut app, |workspace, window, cx| {
                match (&mut workspace.dialog, index) {
                    (Some(TabDialog::SessionLoader(state)), 0) => assert!(state.history),
                    (Some(TabDialog::SessionLoader(state)), 1) => {
                        assert!(!state.history);
                        if mode == ConversationMode::Conversation {
                            state.sessions = vec![super::LoaderSession::from_graph(&json!({
                                "providerSessionId":"new-session", "title":"Saved", "cwd":"/project",
                                "permissionMode":"default", "messageCount":1, "updatedAt":1
                            })).unwrap()];
                            state.selected = Some("new-session".into());
                            drain();
                            workspace.submit_session_loader(window, cx);
                            assert!(drain().iter().any(|cmd| matches!(cmd,
                                super::Command::Conversation { action: super::ConversationAction::SetMode { mode: ConversationMode::Terminal }, .. }
                            )));
                            assert!(workspace.pending_loader_loads.is_empty());
                            // An acknowledged handoff retains the selection. Only the next
                            // submit may replace the binding through the terminal loader.
                            workspace.present_conversation_mode("a", ConversationMode::Terminal, window, cx);
                            workspace.session_frames.insert("a".into());
                            workspace.recovery.insert("a".into(), RecoveryState::Ready);
                            workspace.submit_session_loader(window, cx);
                            workspace.confirm_loader_load(window, cx);
                            assert!(drain().iter().any(|cmd| matches!(cmd,
                                super::Command::LoadProviderSession { session_id, provider_session_id, .. }
                                    if session_id == "a" && provider_session_id == "new-session"
                            )));
                            workspace.finish_session_loader(&[json!({
                                "sessionId":"a", "providerSessionId":"new-session", "error":"fixture unavailable"
                            })], window, cx);
                            assert!(matches!(&workspace.dialog, Some(TabDialog::SessionLoader(state))
                                if state.error.is_some() && state.selected.as_deref() == Some("new-session")));
                            workspace.present_conversation_mode("a", mode, window, cx);
                            workspace.session_frames.remove("a");
                            workspace.recovery.remove("a");
                        }
                    }
                    (Some(TabDialog::Branch(state)), 2) => {
                        assert_eq!(state.session_id, "a");
                        state.input.update(cx, |input, _| input.text = "Child".into());
                        workspace.submit_fork(window, cx);
                        assert!(drain().iter().any(|cmd| matches!(cmd,
                            super::Command::ForkSession { source_session_id, .. } if source_session_id == "a"
                        )));
                    }
                    (Some(TabDialog::RemoveSession { session_id, .. }), 3) => {
                        assert_eq!(session_id, "a");
                        workspace.confirm_dialog(window, cx);
                        assert!(drain().iter().any(|cmd| matches!(cmd,
                            super::Command::RemoveSessionBranch { session_id, .. } if session_id == "a"
                        )));
                        workspace.pending_card_action = None;
                    }
                    _ => panic!("header action {} failed in {mode:?}", selectors[index]),
                }
                workspace.close_dialog(window, cx);
            }).unwrap();
            draw_wheel_browsing_frame(&mut app, host, 1016);
        }
    }
}

#[cfg(debug_assertions)]
#[test]
fn vertical_wheel_reads_the_pending_request_inside_the_carousel() {
    use matou_native_runtime::conversation::{
        ApprovalOption, ApprovalOptionKind, ConversationEvent, EventEnvelope, EventMeta, ProviderId,
    };
    let (_events, incoming) = async_channel::unbounded();
    let (commands, _) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let host = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let mut visual = VisualTestContext::from_window(host.into(), &app);
    visual.simulate_resize(size(px(952.), px(480.)));
    host.update(&mut app, |workspace, window, cx| {
        workspace.present_conversation_mode("a", super::ConversationMode::Conversation, window, cx);
        workspace
            .conversation_view("a")
            .unwrap()
            .update(cx, |view, cx| {
                view.apply(
                    EventEnvelope {
                        meta: EventMeta {
                            provider: ProviderId::Dsh,
                            card_id: "a".into(),
                            session_id: "session".into(),
                            generation: 1,
                            sequence: 1,
                        },
                        event: ConversationEvent::ApprovalRequested {
                            tool_id: None,
                            request_id: "review".into(),
                            tool: "read_file".into(),
                            input: json!({"path": "example.txt with a long folder name ".repeat(24)}),
                            options: vec![ApprovalOption {
                                id: "deny".into(),
                                kind: ApprovalOptionKind::Deny,
                                label: "拒绝".into(),
                            }],
                            supports_updated_input: false,
                        },
                    },
                    cx,
                );
            });
    })
    .unwrap();
    draw_wheel_browsing_frame(&mut app, host, 1000);
    let body = visual.debug_bounds("conversation-request-body").unwrap();
    let carousel = host
        .update(&mut app, |v, _, c| {
            let scroll = &v.conversation_view("a").unwrap().read(c).request_scroll;
            assert!(scroll.max_offset().height > px(0.));
            assert_eq!(scroll.offset().y, px(0.));
            v.carousel_scroll.offset()
        })
        .unwrap();
    visual.simulate_mouse_move(body.center(), None, Modifiers::none());
    wheel_at(&mut visual, body.center(), 0., -80.);
    host.update(&mut app, |v, _, c| {
        assert!(
            v.conversation_view("a")
                .unwrap()
                .read(c)
                .request_scroll
                .offset()
                .y
                < px(0.)
        );
        assert_eq!(v.carousel_scroll.offset(), carousel);
    })
    .unwrap();
}

#[cfg(debug_assertions)]
#[test]
fn short_pending_requests_show_the_subject_and_scroll_choices_in_the_workspace() {
    use matou_native_runtime::{
        conversation::{
            ApprovalOption, ApprovalOptionKind, ConversationEvent, EngineState, EventEnvelope,
            EventMeta, ProviderId, Question, QuestionOption, WorkerCommand,
        },
        protocol::{ConversationDraft, ConversationUpdate},
    };
    for (approval, long_path) in [(true, false), (true, true), (false, false)] {
        let (answers, submitted) = std::sync::mpsc::channel();
        let (_events, incoming) = async_channel::unbounded();
        let (commands, _) = RuntimeCommands::recording_for_test();
        let mut app = TestAppContext::single();
        let host = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[("a", 442.)]);
        let mut visual = VisualTestContext::from_window(host.into(), &app);
        visual.simulate_resize(size(px(952.), px(480.)));
        host.update(&mut app, |workspace, window, cx| {
            workspace.present_conversation_mode(
                "a",
                super::ConversationMode::Conversation,
                window,
                cx,
            );
            workspace
                .conversation_view("a")
                .unwrap()
                .update(cx, |view, cx| {
                    view.send_command = Some(std::sync::Arc::new(move |command| {
                        answers.send(command).is_ok()
                    }));
                    let event = if approval {
                        ConversationEvent::ApprovalRequested {
                            tool_id: None,
                            request_id: "review".into(),
                            tool: "read_file".into(),
                            input: json!({"path": "example.txt".repeat(if long_path { 20 } else { 1 })}),
                            options: [
                                ("allow", ApprovalOptionKind::Allow, "允许一次"),
                                ("deny", ApprovalOptionKind::Deny, "拒绝"),
                            ]
                            .into_iter()
                            .map(|(id, kind, label)| ApprovalOption {
                                id: id.into(),
                                kind,
                                label: label.into(),
                            })
                            .collect(),
                            supports_updated_input: false,
                        }
                    } else {
                        ConversationEvent::QuestionRequested {
                            tool_id: None,
                            request_id: "review".into(),
                            cancel_supported: false,
                            questions: vec![Question {
                                header: None,
                                id: "choice".into(),
                                prompt: "请选择输出格式".into(),
                                required: true,
                                multiple: false,
                                allow_free_text: false,
                                // Keep the list scrollable after the form replaces the draft.
                                options: ["C", "D", "E", "F", "G", "H", "A", "B"]
                                    .into_iter()
                                    .map(|value| QuestionOption {
                                        description: None,
                                        id: value.into(),
                                        label: value.into(),
                                    })
                                    .collect(),
                            }],
                        }
                    };
                    view.apply(
                        EventEnvelope {
                            meta: EventMeta {
                                provider: ProviderId::Dsh,
                                card_id: "a".into(),
                                session_id: "session".into(),
                                generation: 1,
                                sequence: 1,
                            },
                            event,
                        },
                        cx,
                    );
                    view.set_engine(EngineState::StopUnconfirmed, cx);
                    view.handle_runtime_update(
                        ConversationUpdate::Draft(ConversationDraft {
                            view: Default::default(),
                            text: "Draft line one\nDraft line two\nDraft line three".into(),
                            generation: "saved".into(),
                            version: 1,
                        }),
                        cx,
                    );
                });
        })
        .unwrap();
        for height in [480., 452.] {
            visual.simulate_resize(size(px(952.), px(height)));
            host.update(&mut app, |v, _, cx| {
                v.conversation_view("a").unwrap().update(cx, |view, cx| {
                    view.request_scroll.set_offset(point(px(0.), px(0.)));
                    cx.notify();
                });
            })
            .unwrap();
            draw_wheel_browsing_frame(&mut app, host, 1000);
            draw_wheel_browsing_frame(&mut app, host, 1000);
            let body = visual.debug_bounds("conversation-request-body").unwrap();
            let actions = visual.debug_bounds("conversation-request-actions").unwrap();
            let draft = visual.debug_bounds("conversation-draft-area");
            let subject = if approval {
                "approval-detail"
            } else {
                "conversation-question-header"
            };
            let end = if approval {
                "approval-detail"
            } else {
                "conversation-request-question-0-7"
            };
            let subject_bounds = visual.debug_bounds(subject).unwrap();
            eprintln!("short={height} approval={approval} body={body:?} subject={subject_bounds:?} actions={actions:?} draft={draft:?}");
            if approval {
                let draft = draft.unwrap();
                assert!(draft.top() >= actions.bottom() && draft.bottom() < px(height));
                assert!(
                    subject_bounds.top() >= body.top()
                        && (if long_path { subject_bounds.top() + px(20.) } else { subject_bounds.bottom() }) <= body.bottom(),
                    "{height} {subject_bounds:?} outside {body:?}"
                );
            } else {
                assert!(draft.is_none());
                assert!(subject_bounds.top() >= px(0.) && subject_bounds.bottom() <= body.top());
            }
            let visible_footer = if approval {
                &[
                    "conversation-request-option-0",
                    "conversation-request-option-1",
                ][..]
            } else {
                &["conversation-request-answer"][..]
            };
            for button in visible_footer {
                let bounds = visual.debug_bounds(button).unwrap();
                assert!(bounds.top() >= actions.top() && bounds.bottom() <= actions.bottom());
                assert!(bounds.bottom() < px(height));
            }
            if approval && !long_path {
                // The tool and short target now fit together without scrolling.
                host.update(&mut app, |v, _, cx| {
                    let view = v.conversation_view("a").unwrap().read(cx);
                    assert_eq!(view.request_scroll.max_offset().height, px(0.));
                })
                .unwrap();
                continue;
            }
            let carousel = host
                .update(&mut app, |v, _, _| v.carousel_scroll.offset())
                .unwrap();
            visual.simulate_mouse_move(body.center(), None, Modifiers::none());
            for _ in 0..12 {
                wheel_at(&mut visual, body.center(), 0., -24.);
                draw_wheel_browsing_frame(&mut app, host, 1000);
            }
            host.update(&mut app, |v, _, c| {
                let view = v.conversation_view("a").unwrap().read(c);
                assert!(view.request_scroll.offset().y < px(0.));
                assert_eq!(v.carousel_scroll.offset(), carousel);
            })
            .unwrap();
            let end_bounds = visual.debug_bounds(end).unwrap();
            assert!(
                (if long_path { end_bounds.bottom() - px(20.) } else { end_bounds.top() }) >= body.top()
                    && end_bounds.bottom() <= body.bottom(),
                "{height} {end_bounds:?} outside {body:?}"
            );
            assert_eq!(
                visual.debug_bounds("conversation-request-actions"),
                Some(actions)
            );
            if !approval && height == 452. {
                let other = visual
                    .debug_bounds("conversation-request-question-0-6")
                    .unwrap();
                assert!(other.top() >= body.top() && other.bottom() <= body.bottom());
                visual.simulate_click(end_bounds.center(), Modifiers::none());
                draw_wheel_browsing_frame(&mut app, host, 1000);
                let answer = visual.debug_bounds("conversation-request-answer").unwrap();
                visual.simulate_click(answer.center(), Modifiers::none());
                let WorkerCommand::AnswerQuestion { answers, .. } = submitted.try_recv().unwrap()
                else {
                    panic!("expected a question reply")
                };
                assert_eq!(answers[0].selected_option_ids, ["B"]);
            }
        }
    }
}

#[cfg(debug_assertions)]
#[test]
fn vertical_wheel_scrolls_the_conversation_inside_the_carousel() {
    use matou_native_runtime::conversation::{
        ConversationEvent, EventEnvelope, EventMeta, ProviderId,
    };

    let (_events, incoming) = async_channel::unbounded();
    let (commands, _) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let host = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let mut visual = VisualTestContext::from_window(host.into(), &app);
    visual.simulate_resize(size(px(1200.), px(780.)));
    host.update(&mut app, |workspace, window, cx| {
        workspace.present_conversation_mode("a", super::ConversationMode::Conversation, window, cx);
        workspace
            .conversation_view("a")
            .unwrap()
            .update(cx, |view, cx| {
                for sequence in 1..=80 {
                    view.apply(
                        EventEnvelope {
                            meta: EventMeta {
                                provider: ProviderId::Dsh,
                                card_id: "a".into(),
                                session_id: "session".into(),
                                generation: 1,
                                sequence,
                            },
                            event: ConversationEvent::MessageDelta {
                                turn_id: "turn".into(),
                                item_id: sequence.to_string(),
                                text: "历史消息".into(),
                            },
                        },
                        cx,
                    );
                }
            });
    })
    .unwrap();
    draw_wheel_browsing_frame(&mut app, host, 1000);
    let (position, carousel_offset) = host
        .update(&mut app, |workspace, _, cx| {
            let view = workspace.conversation_view("a").unwrap().read(cx);
            let position = view.timeline_viewport().center();
            assert_eq!(
                workspace.carousel_hit(position, false).as_deref(),
                Some("a")
            );
            (position, workspace.carousel_scroll.offset())
        })
        .unwrap();
    let distance = |app: &mut TestAppContext| {
        host.update(app, |workspace, _, cx| {
            workspace
                .conversation_view("a")
                .unwrap()
                .read(cx)
                .distance_from_tail()
        })
        .unwrap()
    };
    assert_eq!(distance(&mut app), px(0.));
    visual.simulate_mouse_move(position, None, Modifiers::none());
    wheel_at(&mut visual, position, -2., 160.);
    draw_wheel_browsing_frame(&mut app, host, 1016);
    assert!(
        distance(&mut app) >= px(160.),
        "vertical wheel left the list at the bottom"
    );
    host.update(&mut app, |workspace, _, cx| {
        assert!(
            !workspace
                .conversation_view("a")
                .unwrap()
                .read(cx)
                .follows_tail()
        );
        assert_eq!(workspace.carousel_scroll.offset(), carousel_offset);
    })
    .unwrap();
    wheel_at(&mut visual, position, 0., -1000.);
    draw_wheel_browsing_frame(&mut app, host, 1032);
    assert_eq!(distance(&mut app), px(0.));
    for frame in 1..=4 {
        wheel_at(&mut visual, position, 0., 8.);
        draw_wheel_browsing_frame(&mut app, host, 1032 + frame * 16);
        assert!(
            distance(&mut app) >= px(8. * frame as f32),
            "small wheel deltas must accumulate"
        );
    }
}

#[cfg(debug_assertions)]
fn add_wheel_browsing_window(
    app: &mut TestAppContext,
    commands: RuntimeCommands,
    incoming: async_channel::Receiver<BridgeEvent>,
    focused: &str,
    widths: &[(&str, f64)],
) -> gpui::WindowHandle<Workspace> {
    // Animation assertions must not depend on the host's accessibility setting.
    // Tests that need reduced motion opt in explicitly before creating the window.
    if super::TEST_REDUCED_MOTION.get().is_none() {
        super::TEST_REDUCED_MOTION.set(Some(false));
    }
    app.add_window(|window, cx| {
        let mut view = Workspace::with_launch_options(commands, incoming, window, cx, None);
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
        view.focused = Some(focused.into());
        view.graph = fixture_graph(&["a", "b", "c", "d", "e"]);
        view.custom_card_widths = widths
            .iter()
            .map(|(id, width)| ((*id).into(), *width))
            .collect();
        view.refresh_terminals(window, cx);
        let mut terminal = Terminal::new(TerminalOptions::new(50, 20, 9, 18)).unwrap();
        terminal.feed(b"\x1b[?1000h\x1b[?1006h$ ");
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
        view.refresh_level(cx);
        view.restore_geometry = false;
        view.focus_follow_until = None;
        view
    })
}

#[cfg(debug_assertions)]
fn draw_wheel_browsing_frame(
    app: &mut TestAppContext,
    handle: gpui::WindowHandle<Workspace>,
    elapsed: u64,
) {
    let window = AnyWindowHandle::from(handle);
    handle
        .update(app, |view, _, _| {
            view.motion_clock = Instant::now() - Duration::from_millis(elapsed);
        })
        .unwrap();
    window
        .update(app, |_, window, cx| {
            window.refresh();
            window.draw(cx).clear();
        })
        .unwrap();
}

#[cfg(debug_assertions)]
fn wheel_at(visual: &mut VisualTestContext, position: gpui::Point<gpui::Pixels>, dx: f32, dy: f32) {
    visual.simulate_event(ScrollWheelEvent {
        position,
        delta: ScrollDelta::Pixels(point(px(dx), px(dy))),
        modifiers: Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
    });
}

#[cfg(debug_assertions)]
fn drawn_bounds(view: &Workspace, id: &str) -> gpui::Bounds<gpui::Pixels> {
    let (index, _) = view
        .drawn_session_cards()
        .find(|(_, card)| *card == id)
        .unwrap();
    view.carousel_slot_bounds(index, id).unwrap()
}

#[cfg(debug_assertions)]
fn promote_a_behind_pinned_b(
    app: &mut TestAppContext,
    visual: &mut VisualTestContext,
    handle: gpui::WindowHandle<Workspace>,
) {
    install_protected_fixture(app, handle, &["b", "c", "a"], Some(620.));
    draw_wheel_browsing_frame(app, handle, 1_000);
    click_card(app, visual, handle, "b");
    handle
        .update(app, |view, window, cx| {
            let request = view.pending_card_focus_request().unwrap();
            reply_to_card_click(
                view,
                window,
                cx,
                "b",
                request,
                protected_fixture(&["a", "b", "c"], Some(620.)),
            );
        })
        .unwrap();
    draw_wheel_browsing_frame(app, handle, 1_010);
}

#[cfg(debug_assertions)]
#[test]
fn review_overlapping_terminal_input_belongs_to_the_front_card() {
    let (_events, incoming) = async_channel::unbounded();
    let (commands, _drain) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(2260.), px(780.)));
    let mut visual = VisualTestContext::from_window(window, &app);
    handle
        .update(&mut app, |_, window, _| window.activate_window())
        .unwrap();
    promote_a_behind_pinned_b(&mut app, &mut visual, handle);

    use matou_native_terminal::SelectionAction;
    let events = Rc::new(RefCell::new(Vec::new()));
    let history_requests = Rc::new(RefCell::new(Vec::new()));
    let selection_actions = Rc::new(RefCell::new(Vec::new()));
    handle
        .update(&mut app, |view, _, cx| {
            let mut terminal = Terminal::new(TerminalOptions::new(50, 20, 9, 18)).unwrap();
            terminal.feed(b"ordinary text for selection");
            view.terminals["b"].update(cx, |surface, cx| {
                surface.set_screen(
                    terminal.screen().unwrap(),
                    terminal.input_modes().unwrap(),
                    None,
                    0,
                    cx,
                );
            });
            for id in ["a", "b"] {
                let events = events.clone();
                let history_requests = history_requests.clone();
                let selection_actions = selection_actions.clone();
                cx.subscribe(
                    &view.terminals[id],
                    move |_, _, event: &SurfaceEvent, _| match &event.kind {
                        SurfaceEventKind::Input(bytes) => {
                            events.borrow_mut().push((id, Some(bytes.clone())))
                        }
                        SurfaceEventKind::Select(action) => {
                            events.borrow_mut().push((id, None));
                            selection_actions.borrow_mut().push((id, *action));
                        }
                        SurfaceEventKind::SessionHistory(page) => {
                            history_requests.borrow_mut().push((id, *page));
                        }
                        _ => {}
                    },
                )
                .detach();
            }
        })
        .unwrap();
    let position = (1040..1140)
        .step_by(8)
        .find_map(|time| {
            draw_wheel_browsing_frame(&mut app, handle, time);
            handle
                .update(&mut app, |view, _, cx| {
                    let a = drawn_bounds(view, "a");
                    let b = drawn_bounds(view, "b");
                    let left = a.left().max(b.left());
                    let right = a.right().min(b.right());
                    let point = point((left + right) / 2., b.top() + px(105.));
                    (right - left > px(180.)
                        && view.carousel_mounted_terminals.contains("a")
                        && view.carousel_mounted_terminals.contains("b")
                        && view.terminals["a"].read(cx).contains_position(point)
                        && view.terminals["b"].read(cx).contains_position(point)
                        && view.carousel_hit(point, false).as_deref() == Some("b"))
                    .then_some(point)
                })
                .unwrap()
        })
        .expect("the actual terminal regions overlap during the rank animation");
    visual.simulate_mouse_move(position, None, Modifiers::none());
    visual.simulate_mouse_down(position, MouseButton::Left, Modifiers::none());
    handle
        .update(&mut app, |view, window, _| {
            assert!(
                window.is_window_active(),
                "selection gestures require an active test window"
            );
            assert!(
                view.carousel_drag.is_none(),
                "a terminal press must not start a canvas drag"
            );
        })
        .unwrap();
    let end = point(position.x + px(15.), position.y);
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    app.simulate_input(window, "k");
    assert!(
        events.borrow().iter().all(|(id, _)| *id == "b"),
        "covered terminal received events: {:?}",
        events.borrow()
    );
    assert!(
        events.borrow().iter().any(|(_, bytes)| bytes.is_none()),
        "the top terminal starts selection"
    );
    assert!(events.borrow().contains(&("b", Some(b"k".to_vec()))));
    let actions = selection_actions.borrow();
    assert!(
        actions
            .iter()
            .any(|(id, action)| *id == "b" && matches!(action, SelectionAction::Begin { .. }))
    );
    assert!(
        actions.iter().any(|(id, action)| *id == "b"
            && matches!(
                action,
                SelectionAction::Extend { .. } | SelectionAction::ExtendOutside { .. }
            )),
        "B keeps the selection drag"
    );
    drop(actions);
    // With ordinary selection in front, a covered reporting terminal must
    // also miss vertical wheel input.
    events.borrow_mut().clear();
    wheel_at(&mut visual, position, 0., 60.);
    assert!(events.borrow().iter().all(|(id, _)| *id == "b"));
    handle
        .update(&mut app, |view, window, cx| {
            assert!(view.terminals["b"].read(cx).focus.is_focused(window));
            assert!(!view.terminals["a"].read(cx).focus.is_focused(window));
            let mut terminal = Terminal::new(TerminalOptions::new(50, 20, 9, 18)).unwrap();
            terminal.feed(b"default selection");
            view.terminals["a"].update(cx, |surface, cx| {
                surface.set_screen(
                    terminal.screen().unwrap(),
                    terminal.input_modes().unwrap(),
                    None,
                    0,
                    cx,
                );
            });
            terminal.feed(b"\x1b[?1000h\x1b[?1006h");
            view.terminals["b"].update(cx, |surface, cx| {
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
    events.borrow_mut().clear();
    visual.simulate_mouse_down(position, MouseButton::Left, Modifiers::none());
    visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::none());
    let reports = events.borrow();
    assert_eq!(reports.len(), 2);
    assert!(reports.iter().all(|(id, bytes)| {
        *id == "b"
            && bytes
                .as_ref()
                .is_some_and(|bytes| bytes.starts_with(b"\x1b[<0;"))
    }));
    assert!(reports[0].1.as_ref().unwrap().ends_with(b"M"));
    assert!(reports[1].1.as_ref().unwrap().ends_with(b"m"));
    drop(reports);

    // A scrolled-back terminal has a separate button that can focus it.
    handle
        .update(&mut app, |view, window, cx| {
            let mut terminal = Terminal::new(TerminalOptions::new(100, 60, 9, 18)).unwrap();
            terminal.feed(b"ordinary selection");
            view.terminals["b"].update(cx, |surface, cx| {
                surface.set_screen(
                    terminal.screen().unwrap(),
                    terminal.input_modes().unwrap(),
                    None,
                    0,
                    cx,
                );
            });
            for _ in 0..100 {
                terminal.feed(b"\r\nscrollback");
            }
            terminal.scroll(10).unwrap();
            view.terminals["a"].update(cx, |surface, cx| {
                surface.set_history_binding(None, Some(true), view.locale, window, cx);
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
    window
        .update(&mut app, |_, window, cx| {
            window.refresh();
            window.draw(cx).clear();
        })
        .unwrap();
    let footer = visual.debug_bounds("terminal-input-footer").unwrap();
    let covered_button = point(position.x, (footer.top() + footer.bottom()) / 2.);
    assert!(footer.contains(&covered_button));
    handle
        .update(&mut app, |view, _, cx| {
            assert_eq!(
                view.carousel_hit(covered_button, false).as_deref(),
                Some("b")
            );
            assert!(
                view.terminals["b"]
                    .read(cx)
                    .contains_position(covered_button)
            );
        })
        .unwrap();
    events.borrow_mut().clear();
    visual.simulate_mouse_down(covered_button, MouseButton::Left, Modifiers::none());
    visual.simulate_mouse_up(covered_button, MouseButton::Left, Modifiers::none());
    app.simulate_input(window, "f");
    assert!(
        events.borrow().contains(&("b", None))
            && events.borrow().contains(&("b", Some(b"f".to_vec())))
            && events.borrow().iter().all(|(id, _)| *id == "b"),
        "covered footer diverted input: {:?}",
        events.borrow()
    );

    // A hidden history banner must not retry or dismiss while B receives the click.
    handle
        .update(&mut app, |view, window, cx| {
            view.terminals["a"].update(cx, |surface, cx| {
                surface.set_history_binding(
                    Some(crate::terminal_surface::session_history_seam::Binding {
                        profile: super::LaunchProfile::ClaudeCode,
                        cwd: "/work".into(),
                        provider_session_id: Some("transcript".into()),
                    }),
                    Some(true),
                    view.locale,
                    window,
                    cx,
                );
            });
        })
        .unwrap();
    let mut outcomes = Vec::new();
    for button in ["retry-live-history", "dismiss-live-history-failure"] {
        handle
            .update(&mut app, |view, _, cx| {
                view.terminals["a"].update(cx, |surface, cx| {
                    surface.seed_live_history_failure(cx);
                });
            })
            .unwrap();
        let (time, position) = (1040..1180)
            .step_by(2)
            .find_map(|time| {
                draw_wheel_browsing_frame(&mut app, handle, time);
                let bounds = visual.debug_bounds(button)?;
                let position = bounds.center();
                handle
                    .update(&mut app, |view, _, cx| {
                        let front = drawn_bounds(view, "b");
                        (view.carousel_hit(position, false).as_deref() == Some("b")
                            && view.terminals["b"].read(cx).contains_position(position)
                            && position.x < front.right() - px(48.)
                            && position.x > front.left() + px(48.)
                            && drawn_bounds(view, "a").contains(&position))
                        .then_some((time, position))
                    })
                    .unwrap()
            })
            .expect("the drawn button in A is covered by the terminal grid in B");
        events.borrow_mut().clear();
        history_requests.borrow_mut().clear();
        visual.simulate_mouse_move(position, None, Modifiers::none());
        // Keep the narrow button at the same screen position for down and up.
        draw_wheel_browsing_frame(&mut app, handle, time);
        assert!(visual.debug_bounds(button).unwrap().contains(&position));
        visual.simulate_mouse_down(position, MouseButton::Left, Modifiers::none());
        draw_wheel_browsing_frame(&mut app, handle, time);
        assert!(visual.debug_bounds(button).unwrap().contains(&position));
        visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::none());
        app.simulate_input(window, "h");
        let seen = events.borrow().clone();
        let requests = history_requests.borrow().clone();
        let failure_remains = handle
            .update(&mut app, |view, _, cx| {
                view.terminals["a"]
                    .read(cx)
                    .idle_live_history_failure_for_test()
            })
            .unwrap();
        outcomes.push((button, failure_remains, requests, seen));
    }
    assert!(
        outcomes.iter().all(|(_, failure_remains, requests, seen)| {
            *failure_remains
                && requests.is_empty()
                && seen.contains(&("b", None))
                && seen.contains(&("b", Some(b"h".to_vec())))
                && seen.iter().all(|(id, _)| *id == "b")
        }),
        "covered history buttons changed state or received input: {outcomes:?}"
    );

    use crate::terminal_surface::session_history_seam::Page;
    for mode in [
        super::CardSortMode::Manual,
        super::CardSortMode::RecentActivity,
    ] {
        handle
            .update(&mut app, |view, _, cx| {
                view.configure_card_sort_mode(mode, cx);
                view.terminals["a"].update(cx, |surface, cx| surface.seed_live_history_failure(cx));
            })
            .unwrap();
        draw_wheel_browsing_frame(&mut app, handle, 1_350);
        let retry = visual.debug_bounds("retry-live-history").unwrap().center();
        handle
            .update(&mut app, |view, _, _| {
                assert_eq!(view.carousel_hit(retry, false).as_deref(), Some("a"));
            })
            .unwrap();
        history_requests.borrow_mut().clear();
        visual.simulate_mouse_move(retry, None, Modifiers::none());
        visual.simulate_click(retry, Modifiers::none());
        assert_eq!(
            *history_requests.borrow(),
            [("a", Page::Latest)],
            "{mode:?}"
        );
        draw_wheel_browsing_frame(&mut app, handle, 1_351);
        let dismiss = visual
            .debug_bounds("dismiss-live-history-failure")
            .unwrap()
            .center();
        visual.simulate_click(dismiss, Modifiers::none());
        handle
            .update(&mut app, |view, _, cx| {
                assert!(
                    !view.terminals["a"]
                        .read(cx)
                        .has_live_history_failure_for_test()
                );
            })
            .unwrap();
    }
}

#[cfg(debug_assertions)]
#[test]
fn review_hover_and_exit_respect_trailing_padding_after_wheel() {
    review_hover_and_exit_respect_remaining_padding_after_wheel(false);
}

#[cfg(debug_assertions)]
#[test]
fn review_hover_and_exit_respect_leading_padding_after_wheel() {
    review_hover_and_exit_respect_remaining_padding_after_wheel(true);
}

#[cfg(debug_assertions)]
fn review_hover_and_exit_respect_remaining_padding_after_wheel(leading: bool) {
    let (_events, incoming) = async_channel::unbounded();
    let (commands, _drain) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(2260.), px(780.)));
    let mut visual = VisualTestContext::from_window(window, &app);
    promote_a_behind_pinned_b(&mut app, &mut visual, handle);
    if leading {
        click_card(&mut app, &mut visual, handle, "a");
        handle
            .update(&mut app, |view, window, cx| {
                let request = view.pending_card_focus_request().unwrap();
                reply_to_card_click(
                    view,
                    window,
                    cx,
                    "a",
                    request,
                    protected_fixture(&["a", "b", "c"], Some(620.)),
                );
            })
            .unwrap();
    }
    draw_wheel_browsing_frame(&mut app, handle, 1_330);
    let (wheel, before) = handle
        .update(&mut app, |view, _, _| {
            let viewport = view.carousel_scroll.bounds();
            let blank = if leading {
                viewport.left() + px(150.)
            } else {
                viewport.right() - px(150.)
            };
            assert!(
                view.carousel_hit(point(blank, viewport.center().y), false)
                    .is_none()
            );
            (
                point(blank, viewport.center().y),
                view.carousel_logical_scroll(),
            )
        })
        .unwrap();
    if leading {
        // Make both cards fully reachable outside the edge-cruise zone.
        wheel_at(&mut visual, wheel, -340., 0.);
        draw_wheel_browsing_frame(&mut app, handle, 1_350);
    }
    let before = if leading { before + 340. } else { before };
    let dx = if leading { -24. } else { 24. };
    wheel_at(&mut visual, wheel, dx, 0.);
    draw_wheel_browsing_frame(&mut app, handle, 1_365);
    let expected = before - f64::from(dx);
    let hover_id = if leading { "b" } else { "c" };
    let (hover, exit) = handle
        .update(&mut app, |view, _, _| {
            assert!((view.carousel_logical_scroll() - expected).abs() < 0.1);
            let viewport = view.carousel_scroll.bounds();
            let card = drawn_bounds(view, hover_id);
            let hover = point(card.left() + px(55.), card.top() + px(100.));
            assert!(hover.x > viewport.left() + px(84.) && hover.x < viewport.right() - px(84.));
            assert_eq!(view.carousel_hit(hover, false).as_deref(), Some(hover_id));
            (hover, point(viewport.left() - px(8.), hover.y))
        })
        .unwrap();
    let mut samples = Vec::new();
    for (pointer, times) in [(hover, [1370, 1460, 1650]), (exit, [1670, 1900, 2200])] {
        visual.simulate_mouse_move(pointer, None, Modifiers::none());
        for time in times {
            draw_wheel_browsing_frame(&mut app, handle, time);
            samples.push(
                handle
                    .update(&mut app, |view, _, _| view.carousel_logical_scroll())
                    .unwrap(),
            );
        }
    }
    assert!(
        samples
            .iter()
            .all(|scroll| (scroll - expected).abs() <= 0.1),
        "leading={leading}, expected {expected}, got {samples:?}"
    );
}

#[cfg(debug_assertions)]
#[test]
fn review_first_press_uses_drawn_card_under_stationary_pointer() {
    use super::Command;
    let (_events, incoming) = async_channel::unbounded();
    let (commands, drain) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let window = AnyWindowHandle::from(handle);
    app.simulate_window_resize(window, size(px(2260.), px(780.)));
    let mut visual = VisualTestContext::from_window(window, &app);
    install_protected_fixture(&mut app, handle, &["b", "c", "a"], Some(620.));
    draw_wheel_browsing_frame(&mut app, handle, 1_000);
    click_card(&mut app, &mut visual, handle, "b");
    let pointer = handle
        .update(&mut app, |view, _, _| {
            let card = drawn_bounds(view, "b");
            point(card.right() + px(6.), card.top() + px(105.))
        })
        .unwrap();
    visual.simulate_mouse_move(pointer, None, Modifiers::none());
    handle
        .update(&mut app, |view, window, cx| {
            assert_eq!(view.pointer_card, None);
            let request = view.pending_card_focus_request().unwrap();
            reply_to_card_click(
                view,
                window,
                cx,
                "b",
                request,
                protected_fixture(&["a", "b", "c"], Some(620.)),
            );
        })
        .unwrap();
    let _ = drain();
    assert!(
        (1010..1180).step_by(8).any(|time| {
            draw_wheel_browsing_frame(&mut app, handle, time);
            handle
                .update(&mut app, |view, _, _| {
                    view.card_motion["a"].drawn_shift != px(0.)
                        && view.carousel_hit(pointer, false).as_deref() == Some("a")
                })
                .unwrap()
        }),
        "A moves under the parked mouse"
    );
    let inputs = Rc::new(RefCell::new(Vec::new()));
    handle
        .update(&mut app, |view, _, cx| {
            assert_eq!(view.pointer_card, None);
            for id in ["a", "b"] {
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
    visual.simulate_mouse_down(pointer, MouseButton::Left, Modifiers::none());
    visual.simulate_mouse_up(pointer, MouseButton::Left, Modifiers::none());
    app.simulate_input(window, "k");
    let requested: Vec<_> = drain()
        .into_iter()
        .filter_map(|command| match command {
            Command::FocusSessionCard { session_id, .. } => Some(session_id),
            _ => None,
        })
        .collect();
    assert_eq!(
        requested,
        ["a"],
        "first press must request the painted card"
    );
    assert!(inputs.borrow().contains(&("a", b"k".to_vec())));
    assert!(inputs.borrow().iter().all(|(id, _)| *id == "a"));
}

#[cfg(debug_assertions)]
#[test]
fn review_reconnect_retries_only_an_uncommitted_click() {
    use super::{Command, ConnectionPhase};
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum AtReady {
        BeforeCommit,
        AfterCommit,
        ChangedCanvas,
        Stopped,
        Removed,
        NewNavigation,
    }
    for case in [
        AtReady::BeforeCommit,
        AtReady::AfterCommit,
        AtReady::ChangedCanvas,
        AtReady::Stopped,
        AtReady::Removed,
        AtReady::NewNavigation,
    ] {
        let committed = case == AtReady::AfterCommit;
        let retained = matches!(case, AtReady::BeforeCommit | AtReady::AfterCommit);
        let (_events, incoming) = async_channel::unbounded();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let mut app = TestAppContext::single();
        let handle = add_wheel_browsing_window(&mut app, commands.clone(), incoming, "a", &[]);
        let window = AnyWindowHandle::from(handle);
        app.simulate_window_resize(window, size(px(2260.), px(780.)));
        let mut visual = VisualTestContext::from_window(window, &app);
        install_protected_fixture(&mut app, handle, &["b", "c", "a"], Some(620.));
        draw_wheel_browsing_frame(&mut app, handle, 1_000);
        let pointer = click_card(&mut app, &mut visual, handle, "b");
        let prior = drain()
            .into_iter()
            .find_map(|command| match command {
                Command::FocusSessionCard { request_id, .. } => Some(request_id),
                _ => None,
            })
            .unwrap();
        commands.set_test_connection(1, ConnectionPhase::Reconnecting);
        handle
            .update(&mut app, |view, window, cx| {
                view.apply(
                    BridgeEvent::Connection {
                        generation: 1,
                        phase: ConnectionPhase::Reconnecting,
                    },
                    window,
                    cx,
                );
                if case == AtReady::NewNavigation {
                    view.send(
                        Command::SelectScene {
                            scene_id: "another-scene".into(),
                        },
                        cx,
                    );
                }
                mark_fixture_terminals_ready(view);
            })
            .unwrap();
        draw_wheel_browsing_frame(&mut app, handle, 1_050);
        app.simulate_input(window, "q");
        commands.set_test_connection(1, ConnectionPhase::Ready);
        handle
            .update(&mut app, |view, window, cx| {
                let mut hierarchy = view.hierarchy.clone().unwrap();
                hierarchy.session.as_mut().unwrap().id = if committed { "b" } else { "a" }.into();
                let mut graph = match case {
                    AtReady::AfterCommit => protected_fixture(&["a", "b", "c"], Some(620.)),
                    AtReady::Removed => protected_fixture(&["c", "a"], Some(620.)),
                    _ => protected_fixture(&["b", "c", "a"], Some(620.)),
                };
                if case == AtReady::Stopped {
                    graph["nodes"][0]["archivedAt"] = json!(1);
                }
                if case == AtReady::ChangedCanvas {
                    hierarchy.scene.as_mut().unwrap().id = "another-scene".into();
                    graph["sceneId"] = json!("another-scene");
                }
                view.apply(
                    BridgeEvent::Runtime {
                        generation: 1,
                        event: Event::Ready {
                            hierarchy,
                            scenes: vec![],
                            graph,
                            geometry: vec![],
                        },
                    },
                    window,
                    cx,
                );
                mark_fixture_terminals_ready(view);
                view.sync_terminal_input(window, cx);
                view.apply(
                    BridgeEvent::Runtime {
                        generation: 0,
                        event: Event::CardFocusFailed {
                            request_id: prior,
                            message: "old connection".into(),
                        },
                    },
                    window,
                    cx,
                );
            })
            .unwrap();
        draw_wheel_browsing_frame(&mut app, handle, 1_100);
        let commands = drain();
        assert!(
            commands
                .iter()
                .all(|command| !matches!(command, Command::Input { .. })),
            "{case:?} must not replay terminal bytes"
        );
        let retry: Vec<_> = commands
            .into_iter()
            .filter_map(|command| match command {
                Command::FocusSessionCard {
                    request_id,
                    session_id,
                    ..
                } => Some((request_id, session_id)),
                _ => None,
            })
            .collect();
        assert_eq!(
            retry.len(),
            usize::from(case == AtReady::BeforeCommit),
            "{case:?}, retries {retry:?}"
        );
        if let Some((request, target)) = retry.first() {
            assert!(*request > prior);
            assert_eq!(target, "b");
        }
        handle
            .update(&mut app, |view, window, cx| {
                assert_eq!(
                    view.level_focus(),
                    Some(if retained { "b" } else { "a" }),
                    "{case:?}"
                );
                assert_eq!(view.card_interaction_anchor.is_some(), retained, "{case:?}");
                if retained {
                    assert_eq!(view.carousel_hit(pointer, false).as_deref(), Some("b"));
                    assert!(view.terminals["b"].read(cx).focus.is_focused(window));
                }
            })
            .unwrap();
        if retained {
            app.simulate_input(window, "k");
            let input: Vec<_> = drain()
                .into_iter()
                .filter_map(|command| match command {
                    Command::Input {
                        session_id, bytes, ..
                    } => Some((session_id, bytes)),
                    _ => None,
                })
                .collect();
            assert_eq!(input, [("b".into(), b"k".to_vec())], "{case:?}");
        }
    }
}

#[cfg(debug_assertions)]
#[test]
fn review_buffered_corner_click_uses_the_rendered_skin_radius() {
    use super::Command;

    for radius in [12, 15] {
        let (_events, incoming) = async_channel::unbounded();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let mut app = TestAppContext::single();
        let handle = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
        let window = AnyWindowHandle::from(handle);
        app.simulate_window_resize(window, size(px(2260.), px(780.)));
        let mut visual = VisualTestContext::from_window(window, &app);
        if radius == 15 {
            install_test_card_radius(&mut app, handle, radius);
        }
        promote_a_behind_pinned_b(&mut app, &mut visual, handle);
        draw_wheel_browsing_frame(&mut app, handle, 1_320);
        let _ = drain();
        let corner = handle
            .update(&mut app, |view, _, _| {
                assert!(view.carousel_scroll_space.trailing > 600.);
                assert_eq!(super::session_card_radius(view.skin()), px(radius as f32));
                drawn_bounds(view, "c").origin + point(px(4.), px(4.))
            })
            .unwrap();
        visual.simulate_mouse_move(corner, None, Modifiers::none());
        visual.simulate_mouse_down(corner, MouseButton::Left, Modifiers::none());
        visual.simulate_mouse_up(corner, MouseButton::Left, Modifiers::none());
        let requested: Vec<_> = drain()
            .into_iter()
            .filter_map(|command| match command {
                Command::FocusSessionCard { session_id, .. } => Some(session_id),
                _ => None,
            })
            .collect();
        assert_eq!(
            requested,
            if radius == 12 { vec!["c"] } else { vec![] },
            "radius={radius}"
        );
    }
}

#[cfg(debug_assertions)]
fn install_test_card_radius(
    app: &mut TestAppContext,
    handle: gpui::WindowHandle<Workspace>,
    radius: u32,
) {
    use super::ThemeConfig;
    use matou_native_core::skin_pack::{InstallConflictPolicy, install_skin_pack};
    let skin = crate::quick_skin_popover::test_skin(json!({"card": {"radius": radius}}));
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../target")
        .join(format!("card-radius-test-{}", uuid::Uuid::new_v4()));
    install_skin_pack(
        &root,
        "orbit",
        skin.raw_validated_zip.as_deref().unwrap(),
        InstallConflictPolicy::Reject,
    )
    .unwrap();
    let config = ThemeConfig {
        active_skin: Some("orbit".into()),
        ..ThemeConfig::default()
    };
    handle
        .update(app, |view, window, _| {
            let loaded = view
                .skins
                .request(&config, window.appearance())
                .scan(&root, 1.);
            assert!(matches!(
                view.skins.apply(loaded),
                super::SkinLoadOutcome::Ready { changed: true, .. }
            ));
            assert_eq!(super::session_card_radius(view.skin()), px(radius as f32));
        })
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn terminal_strip_tracks_each_card_and_dispatches_the_selected_command() {
    use super::{Command, HistoryGapCode, HistoryGapNotice, SwitchError, SwitchStatus};
    use matou_native_desktop::card_status_strip::{
        ConversationStateView as State, StatusAction as Action,
    };
    let (_events, incoming) = async_channel::unbounded();
    let (commands, received) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let window = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    window
        .update(&mut app, |v, w, c| {
            let state =
                |v: &Workspace, id: &str| v.host_status(id, v.graph_node(id).unwrap(), true);
            v.history_gap_notices.insert(
                "b".into(),
                HistoryGapNotice {
                    code: HistoryGapCode::MissingSegment,
                    dismissed: false,
                },
            );
            v.conversation
                .switch_status
                .insert("a".into(), SwitchStatus::InProgress);
            assert_eq!(state(v, "a").unwrap().state, State::Switching);
            v.conversation.switch_status.insert(
                "a".into(),
                SwitchStatus::Failed(SwitchError::StopUnconfirmed),
            );
            assert_eq!(
                state(v, "a").unwrap().enabled,
                vec![Action::RetryCleanup, Action::History]
            );
            v.conversation.switch_status.insert(
                "a".into(),
                SwitchStatus::Failed(SwitchError::RecoveryFailed {
                    old_engine: "terminal".into(),
                    new_engine: "conversation".into(),
                }),
            );
            assert_eq!(state(v, "a").unwrap().enabled, vec![Action::FullHistory]);
            v.conversation
                .switch_status
                .insert("a".into(), SwitchStatus::BackfillFailed);
            assert_eq!(
                state(v, "a").unwrap().enabled,
                vec![Action::BackfillHistory]
            );
            v.recovery
                .insert("a".into(), RecoveryState::Failed("test recovery".into()));
            assert_eq!(state(v, "a").unwrap().state, State::TerminalRecoveryFailed);
            v.dispatch_status_action("a", Action::RetrySurface, w, c);
            assert!(
                received()
                    .into_iter()
                    .any(|cmd| matches!(cmd,Command::RetryRecovery{session_id} if session_id=="a"))
            );
            v.read_only = Some(super::ReadOnlyState::default());
            assert!(state(v, "a").unwrap().enabled.is_empty());
            v.recovery.remove("a");
            v.conversation.switch_status.remove("a");
            assert!(state(v, "a").is_none());
            assert_eq!(state(v, "b").unwrap().state, State::MissingHistory);
            v.history_gap_notices.get_mut("b").unwrap().code = HistoryGapCode::CorruptSegment;
            assert_eq!(state(v, "b").unwrap().enabled, vec![Action::CloseNotice]);
            v.dispatch_status_action("b", Action::CloseNotice, w, c);
            assert!(state(v, "b").is_none());
        })
        .unwrap();
}

#[test]
fn terminal_more_can_inspect_and_dismiss_a_secondary_history_gap() {
    use super::{HistoryGapCode, HistoryGapNotice, SwitchStatus};
    let (_events, incoming) = async_channel::unbounded();
    let (commands, _) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let window = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let mut visual = VisualTestContext::from_window(window.into(), &app);
    window
        .update(&mut app, |v, _, c| {
            v.conversation
                .switch_status
                .insert("a".into(), SwitchStatus::InProgress);
            v.history_gap_notices.insert(
                "a".into(),
                HistoryGapNotice {
                    code: HistoryGapCode::MissingSegment,
                    dismissed: false,
                },
            );
            c.notify();
        })
        .unwrap();
    visual.update(|w, c| w.draw(c).clear());
    let more = visual.debug_bounds("card-status-more").unwrap().center();
    visual.simulate_click(more, Modifiers::none());
    visual.simulate_keystrokes("down enter");
    visual.update(|w, c| w.draw(c).clear());
    assert!(visual.debug_bounds("card-status-details").is_some());
    let more = visual.debug_bounds("card-status-more").unwrap().center();
    visual.simulate_click(more, Modifiers::none());
    visual.simulate_keystrokes("enter");
    window
        .update(&mut app, |v, _, _| {
            assert!(v.history_gap_notices["a"].dismissed);
            assert!(matches!(
                v.conversation.switch_status.get("a"),
                Some(SwitchStatus::InProgress)
            ));
        })
        .unwrap();
}

#[test]
fn terminal_status_header_menu_runs_primary_and_restores_cli_focus_after_details() {
    use super::{HistoryGapCode, HistoryGapNotice};
    let (_events, incoming) = async_channel::unbounded();
    let (commands, _received) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let window = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    let mut visual = VisualTestContext::from_window(window.into(), &app);
    visual.simulate_resize(size(px(1100.), px(780.)));
    window
        .update(&mut app, |v, w, c| {
            w.focus(&v.terminals["a"].read(c).focus);
            v.history_gap_notices.insert(
                "a".into(),
                HistoryGapNotice {
                    code: HistoryGapCode::MissingSegment,
                    dismissed: false,
                },
            );
            c.notify();
        })
        .unwrap();
    visual.update(|w, c| w.draw(c).clear());
    let bounds = visual.debug_bounds("card-status-strip").unwrap();
    assert_eq!(bounds.size.height, px(32.));
    window
        .update(&mut app, |v, w, c| {
            assert!(v.terminals["a"].read(c).focus.is_focused(w))
        })
        .unwrap();
    visual.simulate_keystrokes("shift-f10 tab enter");
    visual.update(|w, c| w.draw(c).clear());
    assert_eq!(
        visual
            .debug_bounds("card-status-strip")
            .unwrap()
            .size
            .height,
        px(44.)
    );
    let header = visual
        .debug_bounds("status-recovery-header")
        .unwrap()
        .center();
    visual.simulate_click(header, Modifiers::none());
    visual.update(|w, c| w.draw(c).clear());
    assert!(
        visual.debug_bounds("card-status-menu").is_some(),
        "header menu reopened"
    );
    visual.simulate_keystrokes("enter");
    window
        .update(&mut app, |v, _, _| {
            assert!(
                v.history_gap_notices["a"].dismissed,
                "dismiss reached the selected card"
            )
        })
        .unwrap();
    visual.update(|w, c| w.draw(c).clear());
    let painted = super::workspace_wiring::capture_wiring_bounds(|| {
        visual.update(|w, c| {
            w.refresh();
            w.draw(c).clear();
        })
    });
    assert!(!painted.contains_key("terminal-strip-a"));
    assert!(painted.contains_key("terminal-body-a"));
    window
        .update(&mut app, |v, w, c| {
            assert!(v.terminals["a"].read(c).focus.is_focused(w))
        })
        .unwrap();
}

#[test]
fn provider_status_retries_only_its_card_and_path_help_remains_readable() {
    use super::{Command, ReadOnlyState, WorkspacePathState};
    use matou_native_desktop::card_status_strip::{
        ConversationStateView as State, StatusAction as Action,
    };
    let (_events, incoming) = async_channel::unbounded();
    let (commands, read) = RuntimeCommands::recording_for_test();
    let mut app = TestAppContext::single();
    let window = add_wheel_browsing_window(&mut app, commands, incoming, "a", &[]);
    window.update(&mut app,|v,w,c|{
        for node in &mut v.graph["nodes"].as_array_mut().unwrap()[..2] {
            node["currentMode"]="codex".into();
            node["providerSpawnRevision"]=8.into();
            node["providerRestoreState"]="failed".into();
        }
        let status=|v:&Workspace,id:&str|v.host_status(id,v.graph_node(id).unwrap(),true).unwrap();
        assert_eq!(status(v,"a").state,State::ProviderFailed);
        v.dispatch_status_action("a",Action::RetryProvider,w,c);
        assert!(read().iter().any(|cmd|matches!(cmd,Command::RetryProviderRestore{session_id} if session_id=="a")));
        assert_eq!(status(v,"a").state,State::ProviderRestoring);
        assert_eq!(status(v,"b").state,State::ProviderFailed);
        v.dispatch_status_action("a",Action::FreshCli,w,c);
        assert!(read().is_empty());
        v.dispatch_status_action("b",Action::FreshCli,w,c);
        assert!(read().iter().any(|cmd|matches!(cmd,Command::StartFreshProviderSession{session_id} if session_id=="b")));
        v.hierarchy.as_mut().unwrap().workspace=Some(serde_json::from_value(json!({
            "id":"w","name":"Workshop","rootDirectory":"/original","taskOrder":[],"isDefault":false,
            "isPinned":false,"pinSortKey":"","lastOpenedAt":0,"createdAt":0,"updatedAt":0,"version":1
        })).unwrap());
        v.workspace_paths.push(WorkspacePathState{workspace_id:"w".into(),status:"invalid".into(),reason:"missing".into(),checked_at:1,validation_generation:1});
        v.read_only=Some(ReadOnlyState::default());
        let path=status(v,"a");
        assert_eq!(path.state,State::PathUnavailable);
        assert!(path.reason.contains("/original"));
        assert_eq!(path.enabled,[Action::PathHelp]);
    }).unwrap();
}
