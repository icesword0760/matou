//! Visible GPUI probe for cache heat, warming, and handoff using isolated fixtures.
#[cfg(all(target_os = "macos", debug_assertions))]
pub use matou_native_desktop::{
    assets, macos, recovery_water_view, skin_engine, tab_dialog_style, workspace_drag,
};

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
#[path = "../src/rename_input.rs"]
mod rename_input;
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
#[path = "../src/terminal_surface.rs"]
mod terminal_surface;
#[cfg(all(target_os = "macos", debug_assertions))]
#[path = "../src/ui_text.rs"]
mod ui_text;

#[cfg(all(target_os = "macos", debug_assertions))]
#[path = "support/window_capture.rs"]
mod window_capture;

#[cfg(all(target_os = "macos", debug_assertions))]
#[allow(dead_code)]
mod workspace {
    include!("../src/workspace.rs");

    use crate::assets::NativeAssets;
    use matou_native_terminal::{Terminal, TerminalOptions};
    use serde_json::json;

    const A: &str = "release-work";
    const B: &str = "build-review";
    const C: &str = "interface-polish";
    const SMALL: &str = "small-query";
    const RELAY: &str = "handoff-card";

    fn title(id: &str) -> &'static str {
        match id {
            A => "整理发布流程",
            B => "排查构建问题",
            C => "调整设置界面",
            SMALL => "小型查询",
            RELAY => "构建问题 · 接力",
            _ => unreachable!(),
        }
    }

    #[derive(Default)]
    struct Fixture {
        relay: bool,
        relay_source: bool,
        codex_handoff: bool,
        warm_used: u64,
        warm_hit: bool,
        warm_attempts: u64,
    }

    impl Fixture {
        fn cache(&self, id: &str) -> Value {
            let (used, read, remaining, cold, reason) = match id {
                A if self.warm_hit => (21_000, 20_900, 242, None, "none"),
                A => (21_000, 20_000, 42, None, "none"),
                B => (453_000, 452_000, 0, Some(10_000), "expired"),
                C => (180_000, 32_400, 184, None, "prefix_anomaly"),
                SMALL => (8_000, 7_000, 0, Some(10_000), "expired"),
                _ => return Value::Null,
            };
            json!({
                "usedTokens": used, "cacheReadTokens": read, "newInputTokens": used - read,
                "timing": "estimate", "remainingSec": remaining,
                "warm": remaining > 0, "expiringSoon": remaining > 0 && remaining <= 60,
                "hitRatioPercent": (read as f64 / used as f64) * 100.,
                "savedReadPercent": (read as f64 / used as f64) * 100.,
                "coldSinceMs": cold, "dropReason": reason, "expiredAgoSec": 372,
                "manualWarmSupported": id == A, "manualWarmEnabled": id == A,
                "manualWarmUsedThisTurn": if id == A { self.warm_used } else { 0 },
                "manualWarmMaxPerTurn": 1,
            })
        }

        fn source(&self) -> Value {
            json!({
                "sourceSessionId":B, "sourceTitle":title(B),
                "sourceUsedTokens":453_000, "sourceContextPercent":67.0,
            })
        }

        fn graph(&self, focused: &str) -> Value {
            let nodes = [A, B, C, SMALL, RELAY]
                .into_iter()
                .filter(|id| *id != RELAY || self.relay)
                .map(|id| {
                    let mut node = json!({
                        "sessionId":id, "currentMode":if self.codex_handoff && matches!(id, B | RELAY) {
                            "codex"
                        } else { "claude-code" },
                        "title":if self.codex_handoff && id == RELAY { "排查构建问题 · 续" } else { title(id) },
                        "workStatus":"idle", "permissionMode":"default", "terminalActive":true,
                    });
                    if id != RELAY {
                        node["cacheHeat"] = self.cache(id);
                    }
                    if id == C {
                        node["contextCardAlert"] = "critical".into();
                    }
                    if id == RELAY && self.relay_source {
                        node["handoffSource"] = self.source();
                    }
                    node
                })
                .collect::<Vec<_>>();
            json!({
                "sceneId":"main", "focusedSessionId":focused,
                "workspaceSessionCount":nodes.len(), "nodes":nodes,
            })
        }

        fn navigation(&self, focused: &str) -> Event {
            let task = json!({
                "id":"task", "workspaceId":"workspace", "title":"发布准备", "status":"open",
                "executionContextId":"local", "sortKey":"a", "isPinned":false, "pinSortKey":"",
                "lastOpenedAt":0, "createdAt":0, "updatedAt":0, "version":1
            });
            let workspace = json!({
                "id":"workspace", "name":"Matou 验收", "rootDirectory":".", "taskOrder":["task"],
                "isDefault":true, "isPinned":false, "pinSortKey":"", "lastOpenedAt":0,
                "createdAt":0, "updatedAt":0, "version":1
            });
            let scene = json!({
                "id":"main", "taskId":"task", "name":"发布与构建", "mode":"terminal", "titlePinned":false,
                "sortKey":"a", "layoutRevision":0, "createdAt":0, "updatedAt":0
            });
            Event::Navigation {
                hierarchy: serde_json::from_value(json!({
                    "workspace":workspace, "task":task, "scene":scene,
                    "session":{"id":focused,"taskId":"task","executionContextId":"local",
                        "kind":if self.codex_handoff && matches!(focused, B | RELAY) { "codex" } else { "claude-code" },
                        "status":"active","title":title(focused),"cwd":".","createdAt":0,"updatedAt":0,
                        "lastActivityAt":0,"version":1},
                    "navigation":{"windowId":"context-rescue-probe","activeWorkspaceId":"workspace",
                        "taskByWorkspace":{},"sceneByTask":{},"sessionByScene":{"main":focused}}
                })).unwrap(),
                scenes: vec![serde_json::from_value(scene).unwrap()],
                graph: self.graph(focused),
                geometry: vec![],
            }
        }
    }

    fn draw(handle: WindowHandle<Workspace>, cx: &mut AsyncApp) -> HashMap<String, Bounds<Pixels>> {
        let window_handle: AnyWindowHandle = handle.into();
        FOOTER_READINGS.with_borrow_mut(|slot| *slot = Some(FooterReadings::default()));
        let mut bounds = workspace_wiring::capture_wiring_bounds(|| {
            window_handle
                .update(cx, |_, window, cx| {
                    window.refresh();
                    window.draw(cx).clear();
                })
                .unwrap();
        });
        FOOTER_READINGS.with_borrow_mut(|slot| {
            let readings = slot.take().unwrap();
            bounds.extend(
                readings
                    .bounds
                    .borrow()
                    .iter()
                    .map(|(id, bounds)| (id.to_string(), *bounds)),
            );
        });
        bounds
    }

    fn click(handle: WindowHandle<Workspace>, cx: &mut AsyncApp, target: &str) {
        use cocoa::{
            appkit::{NSEvent, NSEventModifierFlags, NSEventType},
            base::{id, nil},
            foundation::{NSInteger, NSPoint},
        };
        use objc::{msg_send, sel, sel_impl};
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let bounds = draw(handle, cx);
        let position = bounds.get(target)
            .unwrap_or_else(|| panic!("missing {target}, visible: {:?}", bounds.keys()))
            .center();
        let (view, height) = handle.update(cx, |_, window, _| {
            let RawWindowHandle::AppKit(handle) =
                HasWindowHandle::window_handle(window).unwrap().as_raw() else { unreachable!() };
            (handle.ns_view.as_ptr() as id, window.viewport_size().height)
        }).unwrap();
        let location = NSPoint::new(f64::from(position.x), f64::from(height - position.y));
        unsafe {
            let native: id = msg_send![view, window];
            let number: NSInteger = msg_send![native, windowNumber];
            let event = |kind| {
                NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure_(
                    nil, kind, location, NSEventModifierFlags::empty(), 0., number, nil, 0, 1, 1.,
                )
            };
            let _: () = msg_send![view, mouseMoved: event(NSEventType::NSMouseMoved)];
            let _: () = msg_send![view, mouseDown: event(NSEventType::NSLeftMouseDown)];
            let _: () = msg_send![view, mouseUp: event(NSEventType::NSLeftMouseUp)];
        }
    }

    async fn wait_for(
        handle: WindowHandle<Workspace>,
        cx: &mut AsyncApp,
        target: &str,
        visible: bool,
    ) {
        for _ in 0..120 {
            if draw(handle, cx).contains_key(target) == visible {
                return;
            }
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
        }
        panic!(
            "expected {target} visible={visible}: {:?}",
            draw(handle, cx).keys()
        );
    }

    async fn capture(
        handle: WindowHandle<Workspace>,
        cx: &mut AsyncApp,
        output: Option<&std::path::Path>,
        name: &str,
    ) {
        use cocoa::base::id;
        use objc::{msg_send, sel, sel_impl};
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Some(output) = output else {
            return;
        };
        let number: isize = handle
            .update(cx, |_, window, _| {
                let RawWindowHandle::AppKit(handle) =
                    HasWindowHandle::window_handle(window).unwrap().as_raw()
                else {
                    unreachable!()
                };
                unsafe {
                    let native: id = msg_send![handle.ns_view.as_ptr() as id, window];
                    msg_send![native, windowNumber]
                }
            })
            .unwrap();
        cx.background_executor()
            .timer(Duration::from_millis(220))
            .await;
        let file = output.join(format!("{name}.png"));
        crate::window_capture::capture_png(number, &file).unwrap();
        println!("Saved {}", file.display());
    }

    fn send_input_for_probe(handle: WindowHandle<Workspace>, cx: &mut AsyncApp, target: &str) {
        handle
            .update(cx, |view, _, cx| {
                view.send(
                    Command::Input {
                        session_id: target.to_owned(),
                        bytes: b"continue\r".to_vec(),
                        defer_ordering: false,
                    },
                    cx,
                );
            })
            .unwrap();
    }

    async fn verify_claude_permissions(handle: WindowHandle<Workspace>, cx: &mut AsyncApp, output: Option<&std::path::Path>) {
        wait_for(handle, cx, "permission", true).await;
        for _ in 0..100 {
            if handle.update(cx, |view, _, _| !view.recovery_blocked(B)).unwrap() {
                break;
            }
            cx.background_executor().timer(Duration::from_millis(30)).await;
        }
        handle.update(cx, |view, _, _| {
            let chip = view.permission_chip_for(B).unwrap();
            assert!(!chip.disabled, "{}", chip.title);
        }).unwrap();
        click(handle, cx, "permission");
        wait_for(handle, cx, "permission-menu", true).await;
        let modes = draw(handle, cx);
        for mode in ["manual", "acceptEdits", "plan", "dontAsk", "bypassPermissions"] {
            assert!(modes.contains_key(mode), "missing {mode}");
        }
        assert!(!modes.contains_key("auto"));
        capture(handle, cx, output, "claude-permissions").await;
        click(handle, cx, "manual");
        wait_for(handle, cx, "permission-menu", false).await;
    }

    async fn verify(handle: WindowHandle<Workspace>, cx: &mut AsyncApp, output: Option<&std::path::Path>) {
        wait_for(handle, cx, "cache", true).await;
        let bounds = draw(handle, cx);
        assert!(!bounds.keys().any(|key| key.starts_with("card-cache-heat-")));
        assert!(!bounds.contains_key(&format!("card-cache-decision-{B}")));
        assert!(bounds["context"].right() <= bounds["cache"].left());
        assert!(bounds["cache"].right() <= bounds["egress"].left());
        click(handle, cx, "cache");
        wait_for(handle, cx, "footer-cache-menu", true).await;
        wait_for(handle, cx, &format!("footer-cache-warm-{A}"), true).await;
        let popover = draw(handle, cx);
        assert!(!popover.keys().any(|key| key.starts_with("cache-radar-")));
        capture(handle, cx, output, "cache-radar-warm").await;

        click(handle, cx, &format!("footer-cache-warm-{A}"));
        wait_for(handle, cx, "footer-cache-warm-status", true).await;
        wait_for(handle, cx, &format!("footer-cache-warm-{A}"), false).await;
        for _ in 0..40 {
            let missed = handle
                .update(cx, |view, _, _| {
                    matches!(
                        view.cache_warm_feedback.get(A),
                        Some(CacheWarmFeedback::Finished {
                            refreshed: false,
                            used: true,
                            ..
                        })
                    )
                })
                .unwrap();
            if missed {
                break;
            }
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
        }
        assert!(
            handle
                .update(cx, |view, _, _| matches!(
                    view.cache_warm_feedback.get(A),
                    Some(CacheWarmFeedback::Finished {
                        refreshed: false,
                        used: true,
                        ..
                    })
                ))
                .unwrap()
        );
        capture(handle, cx, output, "cache-warm-missed").await;
        send_input_for_probe(handle, cx, A);
        wait_for(handle, cx, &format!("footer-cache-warm-{A}"), true).await;
        click(handle, cx, &format!("footer-cache-warm-{A}"));
        for _ in 0..40 {
            let hit = handle
                .update(cx, |view, _, _| {
                    matches!(
                        view.cache_warm_feedback.get(A),
                        Some(CacheWarmFeedback::Finished {
                            refreshed: true,
                            ..
                        })
                    )
                })
                .unwrap();
            if hit {
                break;
            }
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
        }
        assert!(
            handle
                .update(cx, |view, _, _| matches!(
                    view.cache_warm_feedback.get(A),
                    Some(CacheWarmFeedback::Finished {
                        refreshed: true,
                        used: true,
                        ..
                    })
                ))
                .unwrap()
        );
        capture(handle, cx, output, "cache-warm-confirmed").await;

        handle
            .update(cx, |view, window, cx| {
                view.dismiss_footer_popover(window, cx);
                view.activate_session_card(SMALL, window, cx);
            })
            .unwrap();
        wait_for(handle, cx, "footer-cache-menu", false).await;
        wait_for(handle, cx, "cache", true).await;
        wait_for(handle, cx, &format!("card-cache-decision-{SMALL}"), false).await;
        click(handle, cx, "cache");
        wait_for(handle, cx, "footer-cache-menu", true).await;
        let small_cache = draw(handle, cx);
        assert!(!small_cache.contains_key("footer-cache-compare"));
        assert!(!small_cache.keys().any(|key| key.starts_with("footer-rescue-")));
        assert!(!draw(handle, cx).keys().any(|key| key.starts_with("cache-radar-")));
        capture(handle, cx, output, "cache-small-cold").await;

        handle
            .update(cx, |view, window, cx| {
                view.dismiss_footer_popover(window, cx);
                view.activate_session_card(C, window, cx);
            })
            .unwrap();
        wait_for(handle, cx, "footer-cache-menu", false).await;
        wait_for(handle, cx, &format!("session-header-{C}"), true).await;
        wait_for(handle, cx, "context", true).await;
        wait_for(handle, cx, "handoff", true).await;
        wait_for(handle, cx, &format!("card-cache-decision-{C}"), false).await;
        capture(handle, cx, output, "context-critical").await;

        handle
            .update(cx, |view, window, cx| {
                view.dismiss_footer_popover(window, cx);
                view.activate_session_card(B, window, cx);
            })
            .unwrap();
        wait_for(handle, cx, "footer-cache-menu", false).await;
        cx.background_executor()
            .timer(Duration::from_millis(430))
            .await;
        assert!(
            handle
                .update(cx, |view, _, _| view.level_focus() == Some(B))
                .unwrap()
        );
        wait_for(handle, cx, &format!("session-header-{B}"), true).await;
        let cold_card = draw(handle, cx);
        assert!(
            !cold_card
                .keys()
                .any(|key| key.starts_with("card-cache-heat-"))
        );
        assert!(!cold_card.contains_key(&format!("card-cache-decision-{B}")));
        capture(handle, cx, output, "cache-cold-card").await;

        click(handle, cx, "cache");
        wait_for(handle, cx, "footer-cache-menu", true).await;
        let popup = draw(handle, cx);
        assert!(!popup.contains_key(&format!("footer-cache-warm-{B}")));
        assert!(!popup.contains_key(&format!("footer-rescue-{B}")));
        assert!(!popup.contains_key("footer-cache-compare"));
        assert!(!popup.contains_key(&format!("footer-cache-pack-{B}")));
        capture(handle, cx, output, "cache-cold-diagnosis").await;
        handle.update(cx, |view, window, cx| view.dismiss_footer_popover(window, cx)).unwrap();
        wait_for(handle, cx, "footer-cache-menu", false).await;
        click(handle, cx, "handoff");
        wait_for(handle, cx, "footer-handoff-menu", true).await;
        wait_for(handle, cx, "footer-handoff-target", true).await;
        wait_for(handle, cx, "footer-handoff-submit", true).await;
        capture(handle, cx, output, "cache-cold-handoff").await;
        click(handle, cx, "footer-handoff-target");
        wait_for(handle, cx, "footer-handoff-target-antigravity", true).await;
        capture(handle, cx, output, "handoff-agents").await;
        click(handle, cx, "footer-handoff-target-antigravity");
        wait_for(handle, cx, "footer-handoff-target-antigravity", false).await;
        for _ in 0..100 {
            let ready = handle.update(cx, |view, window, _| {
                view.handoff_menu(window).is_some_and(|handoff| {
                    handoff.target_kind == "antigravity" && handoff.brief_snapshot.is_some()
                })
            }).unwrap();
            if ready { break; }
            cx.background_executor().timer(Duration::from_millis(30)).await;
        }
        wait_for(handle, cx, "footer-handoff-submit", true).await;
        click(handle, cx, "footer-handoff-submit");
        wait_for(handle, cx, &format!("card-handoff-source-{RELAY}"), true).await;
        cx.background_executor()
            .timer(Duration::from_millis(430))
            .await;
        capture(handle, cx, output, "cache-handoff-relay").await;
        click(handle, cx, &format!("card-handoff-dismiss-{RELAY}"));
        wait_for(handle, cx, &format!("card-handoff-source-{RELAY}"), false).await;
        handle.update(cx, |view, _, cx| {
            view.dismissed_handoff_source.remove(RELAY);
            cx.notify();
        }).unwrap();
        wait_for(handle, cx, &format!("card-handoff-source-{RELAY}"), true).await;
        send_input_for_probe(handle, cx, RELAY);
        wait_for(handle, cx, &format!("card-handoff-source-{RELAY}"), false).await;
        assert!(!draw(handle, cx).contains_key("cache"));

        handle.update(cx, |view, window, cx| view.activate_session_card(A, window, cx)).unwrap();
        wait_for(handle, cx, "cache", true).await;
        let wide = draw(handle, cx)["cache"].size.width;
        let mut saw_icon = false;
        let mut saw_hidden = false;
        // At the normal minimum width, this fixture still fits the full capsule.
        // Keep narrowing the probe window to exercise the remaining-space limits.
        let widths = [970., 900., 820., 760., 720.]
            .into_iter()
            .chain((440..=700).rev().step_by(10).map(|width| width as f32));
        for width in widths {
            handle.update(cx, |_, window, _| window.resize(size(px(width), px(700.)))).unwrap();
            cx.background_executor().timer(Duration::from_millis(170)).await;
            let narrow = draw(handle, cx);
            assert!(!narrow.keys().any(|key| key.starts_with("card-cache-heat-")));
            let viewport = handle.update(cx, |_, window, _| window.viewport_size().width).unwrap();
            println!("Footer at {viewport:?}: status={:?}, capsule={:?}",
                narrow["status"].size.width, narrow.get("cache").map(|bounds| bounds.size.width));
            assert!(narrow["egress"].size.width > px(0.));
            assert!(narrow["egress"].right() <= viewport);
            if let Some(cache) = narrow.get("cache") {
                assert!(narrow["context"].right() <= cache.left());
                assert!(cache.right() <= narrow["egress"].left());
                if cache.size.width < wide / 2. && !saw_icon {
                    saw_icon = true;
                    capture(handle, cx, output, "cache-narrow").await;
                }
            } else {
                saw_hidden = true;
                break;
            }
        }
        assert!(
            saw_icon && saw_hidden,
            "narrow footer did not compact then hide its capsule"
        );
        println!(
            "Cache HUD verified: single-card cache popover, manual warming below 80K, quiet cold cards, footer comparison and packing list, critical card without a banner, relay, narrow footer"
        );
    }

    async fn verify_codex_handoff(
        handle: WindowHandle<Workspace>,
        cx: &mut AsyncApp,
        output: Option<&std::path::Path>,
    ) {
        wait_for(handle, cx, "handoff", true).await;
        click(handle, cx, "handoff");
        wait_for(handle, cx, "footer-handoff-target", true).await;
        click(handle, cx, "footer-handoff-target");
        wait_for(handle, cx, "footer-handoff-target-codex", true).await;
        click(handle, cx, "footer-handoff-target-codex");
        wait_for(handle, cx, "footer-handoff-mode-brief", false).await;
        handle
            .update(cx, |view, window, cx| {
                let handoff = view.handoff_menu(window).unwrap();
                assert!(handoff.native_resume());
                handoff.supplement.update(cx, |editor, cx| {
                    editor.replace_text_in_range(None, "请继续检查刚才的构建结果。", window, cx);
                });
            })
            .unwrap();
        let bounds = draw(handle, cx);
        assert!(
            !bounds
                .keys()
                .any(|key| key.starts_with("footer-handoff-mode-"))
        );
        assert!(bounds.contains_key("footer-handoff-copy"));
        capture(handle, cx, output, "codex-handoff-native").await;
        click(handle, cx, "footer-handoff-submit");
        wait_for(handle, cx, "footer-handoff-open-target", true).await;
        capture(handle, cx, output, "codex-handoff-waiting").await;
        println!("Codex native handoff opened and submitted through the desktop footer");
    }

    pub(super) fn run() {
        let output = std::env::var_os("MATOU_CONTEXT_CACHE_OUTPUT").map(PathBuf::from);
        let codex_handoff = std::env::var_os("MATOU_CODEX_HANDOFF_VERIFY").is_some();
        let permissions = std::env::var_os("MATOU_CLAUDE_PERMISSIONS_VERIFY").is_some();
        let verify_mode =
            permissions || codex_handoff || output.is_some() || std::env::var_os("MATOU_CONTEXT_CACHE_VERIFY").is_some();
        let theme = match std::env::var("MATOU_CONTEXT_CACHE_THEME").as_deref() {
            Ok("dark") => ThemePreference::Dark,
            _ => ThemePreference::Light,
        };
        let data_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../target")
            .join(format!("context-cache-fixture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&data_root).unwrap();
        if let Some(output) = &output {
            std::fs::create_dir_all(output).unwrap();
        }
        Application::new().with_assets(NativeAssets).run(move |cx| {
            let (commands, sink) = crate::runtime_bridge::probe_channel();
            let (send, events) = async_channel::unbounded();
            let mut fixture = Fixture { codex_handoff, ..Fixture::default() };
            let initial = if codex_handoff || permissions { B } else { A };
            let bounds = Bounds::centered(None, size(px(1420.), px(820.)), cx);
            let handle = cx.open_window(
                WindowOptions {
                    show: true, focus: true,
                    titlebar: Some(TitlebarOptions {
                        title: Some("Matou · 缓存状态验收".into()), ..Default::default()
                    }),
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| Workspace::with_launch_options(commands, events, window, cx, None)),
            ).unwrap();
            handle.update(cx, |view, window, cx| {
                view.locale = InterfaceLocale::Chinese;
                view.data_root = Some(data_root);
                view.theme = ThemeState::new(theme, window.appearance());
                view.theme_config.preference = theme.into();
                view.skins = SkinManager::new(view.theme.effective());
                view.apply_theme_palette(cx);
                view.runtime_generation = 1;
                view.transport_connected = true;
                view.domain_ready = true;
                let event = fixture.navigation(initial);
                if let Event::Navigation { hierarchy, .. } = &event {
                    view.apply_workspaces(hierarchy.workspace.clone().into_iter().collect(), cx);
                    view.apply_tasks(hierarchy.task.clone().into_iter().collect(), cx);
                }
                view.apply(BridgeEvent::Runtime { generation: 1, event }, window, cx);
            }).unwrap();
            let terminal_theme = if theme == ThemePreference::Dark {
                AppTheme::Dark.palette().terminal
            } else {
                AppTheme::Light.palette().terminal
            };
            cx.activate(true);
            println!("context-rescue-probe: visible");
            cx.spawn(async move |cx| {
                let mut focused = initial.to_owned();
                let mut sequence = 0;
                loop {
                    while let Ok(command) = sink.try_recv() {
                        let event = match command {
                            Command::GetAgentHud { request_id, session_id, .. } => Event::Graph(json!({
                                "type":"agentHudResult", "requestId":request_id,
                                "result":{"hud":{
                                    "model":if fixture.codex_handoff && matches!(session_id.as_str(), B | RELAY) {
                                        "gpt-5.4"
                                    } else { "Claude Opus" },
                                    "contextPercent": match session_id.as_str() { RELAY => 1, C => 90, _ => 67 },
                                    "contextWindowSize":872000, "contextUsedTokens":fixture.cache(&session_id)["usedTokens"],
                                    "taskStatus":"idle", "contextGuard":{
                                        "cache":fixture.cache(&session_id),
                                        "contextPressure": if session_id == C { "critical" } else { "normal" },
                                    }
                                }}
                            })),
                            Command::WarmSessionCache { request_id, session_id } => {
                                assert_eq!(session_id, A);
                                assert_eq!(fixture.warm_used, 0);
                                fixture.warm_attempts += 1;
                                fixture.warm_used = 1;
                                fixture.warm_hit = fixture.warm_attempts > 1;
                                cx.background_executor().timer(Duration::from_millis(380)).await;
                                let _ = send.send(BridgeEvent::Runtime {
                                    generation: 1, event: Event::Graph(fixture.graph(&focused)),
                                }).await;
                                Event::Graph(json!({
                                    "type":"warmSessionCacheResult", "requestId":request_id,
                                    "result":{"refreshed":fixture.warm_hit, "usedThisTurn":1,
                                        "cacheReadTokens":if fixture.warm_hit { 20900 } else { 0 },
                                        "reason":if fixture.warm_hit { "" } else { "cache-missed" }}
                                }))
                            }
                            Command::GetHandoffCapabilities { request_id, .. } => Event::Graph(json!({
                                "type":"handoffCapabilitiesResult", "requestId":request_id,
                                "result":{"nativeResume":fixture.codex_handoff,"fullTranscript":true}
                            })),
                            Command::GetSessionHandoffPreview { request_id, session_id, target_kind, supplement, .. } => {
                                assert_eq!(session_id, B);
                                let target = target_kind.unwrap_or_else(|| "codex".to_owned());
                                let supplement = supplement.unwrap_or_default();
                                Event::Graph(json!({
                                    "type":"sessionHandoffBriefResult", "requestId":request_id,
                                    "result":{
                                        "sessionId":B, "sourceKind":if fixture.codex_handoff { "codex" } else { "claude-code" }, "targetKind":target,
                                        "sourceSessionId":B, "turnCount":8, "includedTurns":3,
                                        "modifiedFileCount":2, "recentToolCount":10, "estimatedChars":2300,
                                        "contextPercent":43, "sourceBusy":true,
                                        "coverageNotes":["长对话仅读取了首尾，完整记录保留在原卡。"],
                                        "gitSnapshotTimedOut":false, "transcriptUnavailable":false,
                                        "redactionCount":0, "warnings":[], "contentMode":"brief", "briefId":"probe-brief",
                                        "markdown":format!("# 交接当前现场\n\n目标 Agent：{target}\n\n{}", supplement)
                                    }
                                }))
                            }
                            Command::SubmitHandoffPreview {
                                request_id, session_id, target_kind, supplement, brief_id,
                                operation_id, resume_native, ..
                            } if fixture.codex_handoff => {
                                assert_eq!(session_id, B);
                                assert_eq!(target_kind.as_deref(), Some("codex"));
                                assert_eq!(supplement.as_deref(), Some("请继续检查刚才的构建结果。"));
                                assert!(resume_native && brief_id.is_none());
                                fixture.relay = true;
                                let _ = send.send(BridgeEvent::Runtime {
                                    generation: 1, event: Event::Graph(fixture.graph(&focused)),
                                }).await;
                                Event::Graph(json!({
                                    "type":"rescueSessionCreated", "requestId":request_id,
                                    "result":{"sceneId":"main","sessionId":RELAY,"phase":"cardCreated",
                                        "operationId":operation_id, "nativeResume":true}
                                }))
                            }
                            Command::SubmitHandoffPreview { request_id, session_id, operation_id, target_kind, .. } => {
                                assert_eq!(target_kind.as_deref(), Some("antigravity"));
                                assert_eq!(session_id, B);
                                fixture.relay = true;
                                fixture.relay_source = true;
                                let _ = send.send(BridgeEvent::Runtime {
                                    generation: 1, event: Event::Graph(fixture.graph(&focused)),
                                }).await;
                                Event::Graph(json!({
                                    "type":"rescueSessionWithHandoffResult", "requestId":request_id,
                                    "result":{"sceneId":"main","sessionId":RELAY,"phase":"delivered","operationId":operation_id,"handoffSource":fixture.source()}
                                }))
                            }
                            Command::FocusSession { session_id, .. } => {
                                focused = session_id;
                                fixture.navigation(&focused)
                            }
                            Command::Input { session_id, .. } if session_id == RELAY => {
                                fixture.relay_source = false;
                                Event::Graph(fixture.graph(&focused))
                            }
                            Command::Input { session_id, .. } if session_id == A => {
                                fixture.warm_used = 0;
                                Event::Graph(fixture.graph(&focused))
                            }
                            Command::Resize { session_id, cols, rows, cell_width_px, cell_height_px } if cols > 0 && rows > 0 => {
                                let mut terminal = Terminal::new(TerminalOptions::new(cols, rows, cell_width_px, cell_height_px)).unwrap();
                                terminal.set_theme(terminal_theme).unwrap();
                                terminal.feed(match session_id.as_str() {
                                    A => b"$ pnpm build\r\n  Build finished\r\n\r\n> Review release notes before publishing.\r\n",
                                    B => b"$ cargo test --workspace\r\n    Finished test profile\r\n\r\n> Check the configuration used by the build.\r\n",
                                    C => b"> Review the settings layout and labels.\r\n",
                                    RELAY => b"> Handoff received. Ready to continue.\r\n",
                                    _ => b"> Ready.\r\n",
                                });
                                sequence += 1;
                                if permissions && session_id == B {
                                    let _ = send.send(BridgeEvent::Runtime {
                                        generation: 1,
                                        event: Event::Recovery {
                                            session_id: session_id.clone(),
                                            state: RecoveryState::Ready,
                                            history_gap: None,
                                        },
                                    }).await;
                                }
                                Event::Frame {
                                    session_id, screen: terminal.screen().unwrap(),
                                    selection: None, modes: terminal.input_modes().unwrap(),
                                    sequence, scroll_request_id: 0,
                                }
                            }
                            _ => continue,
                        };
                        if send.send(BridgeEvent::Runtime { generation: 1, event }).await.is_err() { return; }
                    }
                    cx.background_executor().timer(Duration::from_millis(18)).await;
                }
            }).detach();
            if verify_mode {
                cx.spawn(async move |cx| {
                    if permissions {
                        verify_claude_permissions(handle, cx, output.as_deref()).await;
                    } else if codex_handoff {
                        verify_codex_handoff(handle, cx, output.as_deref()).await;
                    } else {
                        verify(handle, cx, output.as_deref()).await;
                    }
                    cx.update(|cx| cx.quit()).unwrap();
                }).detach();
            }
        });
    }
}

#[cfg(all(target_os = "macos", debug_assertions))]
fn main() {
    workspace::run();
}

#[cfg(not(all(target_os = "macos", debug_assertions)))]
fn main() {}
