// Disposable real-workspace quota recovery probe. Never contacts the runtime.
use super::*;
use serde_json::{Value, json};

fn issue() -> Value {
    let retry = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 8 * 3_600_000;
    json!({"kind":"quota","account":"ChatGPT","role":"haiku","providerId":"codex-subscription-fixture","model":"codex-haiku","retryAt":retry,"message":"fixture diagnostic"})
}
fn inject(graph: &mut Value, issue: Option<&Value>) {
    let node = graph["nodes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|n| n["sessionId"] == PEER)
        .unwrap();
    if let Some(issue) = issue {
        node["providerRestoreIssue"] = issue.clone();
    }
}
fn bounds(
    window: WindowHandle<Workspace>,
    cx: &mut AsyncApp,
) -> std::collections::HashMap<String, Bounds<Pixels>> {
    AnyWindowHandle::from(window)
        .update(cx, |_, window, cx| {
            Workspace::capture_render_bounds(window, cx)
        })
        .unwrap()
}
fn graph(f: &Fixture, issue: Option<&Value>) -> Value {
    let Event::Graph(mut graph) = f.graph_event() else {
        unreachable!()
    };
    inject(&mut graph, issue);
    graph
}
fn options(issue: &Value) -> Value {
    json!({"issue":issue,"currentProviderId":"codex-subscription-fixture","role":"haiku","roleLabel":"Haiku","applyAllowed":true,"options":[
        {"providerId":"codex-subscription-fixture","providerName":"ChatGPT","kind":"subscription","model":"codex-haiku","effort":"medium","available":false,"status":"quota","statusText":"额度用尽","retryAt":issue["retryAt"],"recommended":false,"usage":{"fiveHour":{"used":100.0,"resetsAt":issue["retryAt"]},"weekly":{"used":97.0,"resetsAt":issue["retryAt"]}}},
        {"providerId":"mini","providerName":"MiniMax","kind":"api","model":"api-primary","effort":"high","available":true,"status":"available","statusText":"无额度限制","recommended":false,"usage":null},
        {"providerId":"api","providerName":"DeepSeek","kind":"api","model":"api-primary","effort":"high","available":true,"status":"available","statusText":"无额度限制","recommended":true,"usage":null}
    ]})
}
// Keep the native window hidden: this probe must never reveal or focus it.
async fn snapshot(window: WindowHandle<Workspace>, cx: &mut AsyncApp, name: &str) {
    let Some(output) = std::env::var_os("MATOU_QUOTA_SCREENSHOTS") else {
        draw(window, cx);
        println!("hidden render {name}");
        return;
    };
    let output = PathBuf::from(output);
    std::fs::create_dir_all(&output).unwrap();
    let raw =
        PathBuf::from(std::env::var_os("MATOU_OFFSCREEN_RAW").expect("offscreen renderer output"));
    let request = PathBuf::from(format!("{}.request", raw.display()));
    std::fs::write(&request, b"capture").unwrap();
    draw(window, cx);
    std::fs::remove_file(request).unwrap();
    let data = std::fs::read(&raw).expect("offscreen renderer wrote pixels");
    let width = u64::from_le_bytes(data[0..8].try_into().unwrap()) as u32;
    let height = u64::from_le_bytes(data[8..16].try_into().unwrap()) as u32;
    if name == "panel" {
        assert_eq!(width, 1800, "wide panel image width");
    }
    if name == "panel-narrow" {
        assert_eq!(width, 1220, "narrow panel image width");
    }
    let mut pixels = data[16..].to_vec();
    for p in pixels.chunks_exact_mut(4) {
        p.swap(0, 2);
    }
    image::save_buffer(
        output.join(format!("quota-{name}.png")),
        &pixels,
        width,
        height,
        image::ColorType::Rgba8,
    )
    .unwrap();
    std::fs::remove_file(raw).unwrap();
    println!("offscreen screenshot {name} {width}x{height}");
}
fn assert_text(window: WindowHandle<Workspace>, cx: &mut AsyncApp, expected: &str) {
    let labels = crate::ui_text::capture(|| draw(window, cx));
    assert!(
        labels.iter().any(|s| s.contains(expected)),
        "missing {expected:?}: {labels:?}"
    );
}
pub(super) async fn run(cx: &mut AsyncApp) {
    let mut fixture = Fixture::new();
    fixture.set_provider_restore("failed", Some("fixture error"), 0);
    let issue = issue();
    let (window, sink) = open_hidden(cx, 900.);
    let mut ready = fixture.event(true);
    if let Event::Ready { graph, .. } = &mut ready {
        inject(graph, Some(&issue));
    }
    deliver(window, cx, ready);
    draw(window, cx);
    for (width, dark, name) in [
        (900., false, "light-wide"),
        (900., true, "dark-wide"),
        (610., false, "light-narrow"),
        (610., true, "dark-narrow"),
    ] {
        window
            .update(cx, |view, window, cx| {
                window.resize(size(px(width), px(780.)));
                view.provider_restore_probe_theme(dark, true, cx);
            })
            .unwrap();
        cx.background_executor()
            .timer(Duration::from_millis(150))
            .await;
        let b = bounds(window, cx);
        for key in [
            "provider-restore-banner",
            "quota-switch",
            "retry-provider-restore",
            "quota-countdown",
        ] {
            assert!(
                b.contains_key(&format!("{key}-{PEER}")),
                "missing {key} in {name}: {b:?}"
            );
        }
        assert!(!b.contains_key(&format!("start-fresh-provider-{PEER}")));
        println!(
            "{name} window={width}pt banner={:?}",
            b[&format!("provider-restore-banner-{PEER}")]
        );
        snapshot(window, cx, name).await;
    }
    window
        .update(cx, |view, window, cx| {
            window.resize(size(px(900.), px(780.)));
            view.provider_restore_probe_theme(false, true, cx);
        })
        .unwrap();
    cx.background_executor()
        .timer(Duration::from_millis(150))
        .await;
    let b = bounds(window, cx);
    click(window, cx, b[&format!("quota-switch-{PEER}")].center());
    let actions = fixture.process(window, cx, &sink);
    let request = actions
        .iter()
        .find_map(|c| {
            if let Command::GetClaudeQuotaRecovery {
                session_id,
                request_id,
            } = c
            {
                assert_eq!(session_id, PEER);
                Some(*request_id)
            } else {
                None
            }
        })
        .expect("opening panel requests accounts");
    let mut failure = graph(&fixture, Some(&issue));
    failure["type"] = json!("claudeQuotaRecoveryResult");
    failure["requestId"] = json!(request);
    failure["error"] = json!("夹具读取失败");
    deliver(window, cx, Event::Graph(failure));
    let b = bounds(window, cx);
    assert!(
        b.contains_key(&format!("quota-reload-{PEER}")),
        "read failure offers retry"
    );
    click(window, cx, b[&format!("quota-reload-{PEER}")].center());
    let actions = fixture.process(window, cx, &sink);
    let request = actions
        .iter()
        .find_map(|c| {
            if let Command::GetClaudeQuotaRecovery { request_id, .. } = c {
                Some(*request_id)
            } else {
                None
            }
        })
        .expect("retry reads accounts");
    let mut empty_options = options(&issue);
    empty_options["options"] = json!([]);
    let mut result = graph(&fixture, Some(&issue));
    result["type"] = json!("claudeQuotaRecoveryResult");
    result["requestId"] = json!(request);
    result["result"] = empty_options;
    deliver(window, cx, Event::Graph(result));
    let b = bounds(window, cx);
    assert!(
        b.contains_key(&format!("quota-panel-{PEER}"))
            && !b.contains_key(&format!("quota-option-{PEER}-api")),
        "empty list remains usable"
    );
    press(window, cx, "escape");
    draw(window, cx);
    press(window, cx, "enter");
    let actions = fixture.process(window, cx, &sink);
    let request = actions
        .iter()
        .find_map(|c| {
            if let Command::GetClaudeQuotaRecovery { request_id, .. } = c {
                Some(*request_id)
            } else {
                None
            }
        })
        .expect("reopen after empty options");
    let mut result = graph(&fixture, Some(&issue));
    result["type"] = json!("claudeQuotaRecoveryResult");
    result["requestId"] = json!(request);
    result["result"] = options(&issue);
    deliver(window, cx, Event::Graph(result));
    let b = bounds(window, cx);
    assert!(b.contains_key(&format!("quota-panel-{PEER}")));
    assert_eq!(
        b[&format!("provider-restore-banner-{PEER}")].size.width,
        px(421.5)
    );
    assert!(b.contains_key(&format!("quota-option-{PEER}-api")));
    assert_text(
        window,
        cx,
        "将修改档位表：Haiku 档 → DeepSeek。所有 Haiku 会话同步生效。",
    );
    snapshot(window, cx, "panel").await;
    window
        .update(cx, |_, window, cx| {
            window.resize(size(px(610.), px(780.)));
            cx.notify();
        })
        .unwrap();
    cx.background_executor()
        .timer(Duration::from_millis(150))
        .await;
    let narrow = bounds(window, cx);
    assert_eq!(
        narrow[&format!("provider-restore-banner-{PEER}")]
            .size
            .width,
        px(260.)
    );
    snapshot(window, cx, "panel-narrow").await;
    window
        .update(cx, |_, window, cx| {
            window.resize(size(px(900.), px(780.)));
            cx.notify();
        })
        .unwrap();
    cx.background_executor()
        .timer(Duration::from_millis(150))
        .await;
    bounds(window, cx);
    press(window, cx, "escape");
    assert!(
        !bounds(window, cx).contains_key(&format!("quota-panel-{PEER}")),
        "escape closes panel"
    );
    draw(window, cx);
    assert!(
        window
            .update(cx, |view, window, _| view.quota_switch_focused(window))
            .unwrap(),
        "Escape must restore switch focus"
    );
    press(window, cx, "enter");
    let actions = fixture.process(window, cx, &sink);
    let request = actions
        .iter()
        .find_map(|c| {
            if let Command::GetClaudeQuotaRecovery { request_id, .. } = c {
                Some(*request_id)
            } else {
                None
            }
        })
        .expect("restored switch focus opens panel");
    let mut result = graph(&fixture, Some(&issue));
    result["type"] = json!("claudeQuotaRecoveryResult");
    result["requestId"] = json!(request);
    result["result"] = options(&issue);
    deliver(window, cx, Event::Graph(result));
    bounds(window, cx);
    assert_text(
        window,
        cx,
        "将修改档位表：Haiku 档 → DeepSeek。所有 Haiku 会话同步生效。",
    );
    press(window, cx, "enter");
    let actions = fixture.process(window, cx, &sink);
    let request = actions
        .iter()
        .find_map(|c| {
            if let Command::ApplyClaudeQuotaRecovery {
                session_id,
                request_id,
                role,
                provider_id,
                model,
                effort,
            } = c
            {
                assert_eq!(
                    (
                        session_id.as_str(),
                        role.as_str(),
                        provider_id.as_str(),
                        model.as_str(),
                        effort.as_str()
                    ),
                    (PEER, "haiku", "api", "api-primary", "high")
                );
                Some(*request_id)
            } else {
                None
            }
        })
        .expect("selection applies account");
    let _ = dispatch_key(window, cx, "enter");
    assert!(
        fixture
            .process(window, cx, &sink)
            .iter()
            .all(|c| !matches!(c, Command::ApplyClaudeQuotaRecovery { .. })),
        "applying must prevent duplicate submission"
    );
    let mut failure = graph(&fixture, Some(&issue));
    failure["type"] = json!("applyClaudeQuotaRecoveryResult");
    failure["requestId"] = json!(request);
    failure["error"] = json!("夹具保存失败");
    deliver(window, cx, Event::Graph(failure));
    let b = bounds(window, cx);
    assert!(
        b.contains_key(&format!("quota-panel-{PEER}")),
        "apply error keeps panel"
    );
    press(window, cx, "down");
    assert_text(
        window,
        cx,
        "将修改档位表：Haiku 档 → MiniMax。所有 Haiku 会话同步生效。",
    );
    snapshot(window, cx, "panel-minimax").await;
    press(window, cx, "enter");
    let actions = fixture.process(window, cx, &sink);
    let mini_request = actions
        .iter()
        .find_map(|c| {
            if let Command::ApplyClaudeQuotaRecovery {
                request_id,
                provider_id,
                ..
            } = c
            {
                assert_eq!(provider_id, "mini", "down and Enter applies MiniMax");
                Some(*request_id)
            } else {
                None
            }
        })
        .expect("keyboard applies MiniMax");
    let mut mini_failure = graph(&fixture, Some(&issue));
    mini_failure["type"] = json!("applyClaudeQuotaRecoveryResult");
    mini_failure["requestId"] = json!(mini_request);
    mini_failure["error"] = json!("夹具保存失败");
    deliver(window, cx, Event::Graph(mini_failure));
    bounds(window, cx);
    press(window, cx, "down");
    assert_text(
        window,
        cx,
        "将修改档位表：Haiku 档 → DeepSeek。所有 Haiku 会话同步生效。",
    );
    press_native_key(window, cx, " ", 49);
    let actions = fixture.process(window, cx, &sink);
    let request = actions
        .iter()
        .find_map(|c| {
            if let Command::ApplyClaudeQuotaRecovery { request_id, .. } = c {
                Some(*request_id)
            } else {
                None
            }
        })
        .expect("retry selection after error");
    let mut changed = issue.clone();
    changed["account"] = json!("New account");
    changed["retryAt"] = json!(issue["retryAt"].as_u64().unwrap() + 3600000);
    let mut result = graph(&fixture, Some(&changed));
    result["type"] = json!("applyClaudeQuotaRecoveryResult");
    result["requestId"] = json!(request);
    result["result"] = json!({"restored":false,"issue":changed,"error":"fixture retry failed"});
    deliver(window, cx, Event::Graph(result));
    let actions = fixture.process(window, cx, &sink);
    let request = actions
        .iter()
        .find_map(|c| {
            if let Command::GetClaudeQuotaRecovery { request_id, .. } = c {
                Some(*request_id)
            } else {
                None
            }
        })
        .expect("new issue rereads accounts");
    let mut result = graph(&fixture, Some(&changed));
    result["type"] = json!("claudeQuotaRecoveryResult");
    result["requestId"] = json!(request);
    result["result"] = options(&changed);
    deliver(window, cx, Event::Graph(result));
    let b = bounds(window, cx);
    click(window, cx, b[&format!("quota-option-{PEER}-api")].center());
    let actions = fixture.process(window, cx, &sink);
    let request = actions
        .iter()
        .find_map(|c| {
            if let Command::ApplyClaudeQuotaRecovery { request_id, .. } = c {
                Some(*request_id)
            } else {
                None
            }
        })
        .expect("new issue allows selection again");
    let mut result = graph(&fixture, Some(&changed));
    result["type"] = json!("applyClaudeQuotaRecoveryResult");
    result["requestId"] = json!(request);
    result["result"] = json!({"restored":true});
    deliver(window, cx, Event::Graph(result));
    fixture.set_provider_restore("none", None, 1);
    deliver(window, cx, fixture.graph_event());
    let b = bounds(window, cx);
    assert!(!b.contains_key(&format!("provider-restore-banner-{PEER}")));
    assert!(!b.contains_key(&format!("quota-panel-{PEER}")));
    draw(window, cx);
    window
        .update(cx, |view, window, cx| {
            view.qualify_with_content(PEER, b"Restored conversation ready", window, cx)
        })
        .unwrap();
    snapshot(window, cx, "success").await;
    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    timer_scenarios(cx).await;
    concurrent_focus(cx).await;
    println!("Quota recovery real workspace probe passed");
}

async fn timer_scenarios(cx: &mut AsyncApp) {
    let mut fixture = Fixture::new();
    fixture.set_provider_restore("failed", Some("fixture"), 0);
    let mut expired = issue();
    expired["retryAt"] = json!(1);
    let (window, sink) = open_hidden(cx, 900.);
    let mut ready = fixture.event(true);
    if let Event::Ready { graph, .. } = &mut ready {
        inject(graph, Some(&expired));
    }
    deliver(window, cx, ready);
    draw(window, cx);
    cx.background_executor()
        .timer(Duration::from_millis(1300))
        .await;
    let actions = fixture.process(window, cx, &sink);
    assert_eq!(
        actions
            .iter()
            .filter(|c| matches!(c, Command::RetryProviderRestore { .. }))
            .count(),
        1,
        "expired deadline retries exactly once"
    );
    fixture.set_provider_restore("failed", Some("fixture"), 1);
    deliver(window, cx, Event::Graph(graph(&fixture, Some(&expired))));
    cx.background_executor()
        .timer(Duration::from_millis(1300))
        .await;
    assert!(
        fixture
            .process(window, cx, &sink)
            .iter()
            .all(|c| !matches!(c, Command::RetryProviderRestore { .. })),
        "same deadline does not loop"
    );
    expired["retryAt"] = json!(2);
    deliver(window, cx, Event::Graph(graph(&fixture, Some(&expired))));
    cx.background_executor()
        .timer(Duration::from_millis(1300))
        .await;
    assert_eq!(
        fixture
            .process(window, cx, &sink)
            .iter()
            .filter(|c| matches!(c, Command::RetryProviderRestore { .. }))
            .count(),
        1,
        "new deadline retries again"
    );
    fixture.set_provider_restore("failed", Some("fixture"), 2);
    let mut exact = issue();
    exact["role"] = Value::Null;
    exact["retryAt"] = Value::Null;
    deliver(window, cx, Event::Graph(graph(&fixture, Some(&exact))));
    let b = bounds(window, cx);
    assert!(
        !b.contains_key(&format!("quota-switch-{PEER}"))
            && b.contains_key(&format!("start-fresh-provider-{PEER}")),
        "exact model preserves retry and fresh only"
    );
    assert_text(
        window,
        cx,
        "这张卡不能直接换档位账号，可以立即重试或新开会话。",
    );
    window
        .update(cx, |view, _, cx| {
            view.probe_locale(matou_native_core::sessions::InterfaceLocale::English, cx)
        })
        .unwrap();
    draw(window, cx);
    assert_text(
        window,
        cx,
        "This card can't switch tier accounts directly. Retry now or start a new session.",
    );
    snapshot(window, cx, "english-exact").await;
    crate::macos::REDUCED_MOTION.set(true);
    assert!(crate::macos::reduced_motion());
    let b = bounds(window, cx);
    assert!(b.contains_key(&format!("provider-restore-banner-{PEER}")));
    snapshot(window, cx, "reduced-motion-exact").await;
    crate::macos::REDUCED_MOTION.set(false);
    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    let mut fixture = Fixture::new();
    fixture.set_provider_restore("failed", Some("fixture"), 0);
    let mut future = issue();
    future["retryAt"] = json!(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
            + 1400
    );
    let (window, sink) = open_hidden(cx, 900.);
    let mut ready = fixture.event(true);
    if let Event::Ready { graph, .. } = &mut ready {
        inject(graph, Some(&future));
    }
    deliver(window, cx, ready);
    let b = bounds(window, cx);
    click(
        window,
        cx,
        b[&format!("retry-provider-restore-{PEER}")].center(),
    );
    assert_eq!(
        fixture
            .process(window, cx, &sink)
            .iter()
            .filter(|c| matches!(c, Command::RetryProviderRestore { .. }))
            .count(),
        1,
        "manual retry sends once"
    );
    fixture.set_provider_restore("failed", Some("fixture"), 1);
    deliver(window, cx, Event::Graph(graph(&fixture, Some(&future))));
    cx.background_executor()
        .timer(Duration::from_millis(2500))
        .await;
    assert!(
        fixture
            .process(window, cx, &sink)
            .iter()
            .all(|c| !matches!(c, Command::RetryProviderRestore { .. })),
        "manual retry suppresses same deadline"
    );
    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    println!("expired/same/new deadline, manual retry and exact model passed");
}

async fn concurrent_focus(cx: &mut AsyncApp) {
    let mut fixture = Fixture::new();
    fixture.set_provider_restore("failed", Some("fixture"), 0);
    fixture.focus(SCENE, PARENT);
    let mut future = issue();
    future["retryAt"] = json!(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
            + 900
    );
    let (window, sink) = open_hidden(cx, 1200.);
    let mut ready = fixture.event(true);
    if let Event::Ready { graph, .. } = &mut ready {
        inject(graph, Some(&future));
    }
    deliver(window, cx, ready);
    draw(window, cx);
    window
        .update(cx, |view, window, cx| {
            view.qualify_with_content(PARENT, b"active terminal", window, cx);
            view.focus_provider_terminal(PARENT, window, cx);
            view.assert_terminal_focus(PARENT, true, window, cx);
        })
        .unwrap();
    while sink.try_recv().is_ok() {}
    for sequence in 2..=11 {
        window
            .update(cx, |view, window, cx| {
                view.provider_restore_frame(
                    PARENT,
                    sequence,
                    b"active terminal output",
                    0xfafafaff,
                    window,
                    cx,
                )
            })
            .unwrap();
        draw(window, cx);
        cx.background_executor()
            .timer(Duration::from_millis(150))
            .await;
    }
    window
        .update(cx, |view, window, cx| {
            view.assert_terminal_focus(PARENT, true, window, cx)
        })
        .unwrap();
    assert!(dispatch_key(window, cx, "a"));
    let commands: Vec<_> = std::iter::from_fn(|| sink.try_recv().ok()).collect();
    assert_eq!(
        commands
            .iter()
            .filter(
                |c| matches!(c, Command::RetryProviderRestore { session_id } if session_id == PEER)
            )
            .count(),
        1,
        "other card retries once"
    );
    assert!(commands.iter().any(|c| matches!(c, Command::Input { session_id, bytes, .. } if session_id == PARENT && bytes == b"a")), "input remains on active terminal");
    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    println!("concurrent focus: 10 terminal frames across 1.5s; retry on peer, input a on parent");
}
