#!/usr/bin/env python3
"""Matou 0.3.11 offline acceptance on macOS.

--hidden runs the unchanged terminal renderer at the Task 19 base, then the
conversation renderer under the same 10,000-entry/120-frame workload. It also
captures real Matou Workspace frames over the local fake runtime transport.
--provider-matrix captures the offline provider matrix at card width.
No window is ordered front or made key. --foreground is a separate, opt-in
manual system IME/focus probe and must have the user's authorization.

Exit 0 means the requested checks passed, 1 means a check failed, and 2 means an
unsupported platform or missing build prerequisites. Logs/screenshots stay in
the worktree. System IME acceptance requires observation in the foreground.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

BASE = "65f408de"
REFERENCE = {
    "input_p95_ms": 1.6900,
    "scroll_p95_ms": 1.4706,
    "switch_p95_ms": 58.2219,
    "peak_rss_mib": 103612416 / (1024**2),
    "settled_rss_mib": 94732288 / (1024**2),
}
# Set from the initial terminal measurement, before any conversation sample.
BUDGETS = {
    "input_p95_ms": (35, 5),
    "scroll_p95_ms": (16.7, 4),
    "switch_p95_ms": (100, 20),
    "peak_rss_mib": (256, 100),
    "settled_rss_mib": (160, 35),
}
FRAMES = (
    "terminal-before", "confirm-from-terminal", "conversation-before-approval",
    "conversation-approval", "conversation-multiple-requests",
    "confirm-pending-answer", "terminal-backfill-applied", "terminal-backfill-failed", "stop-unconfirmed",
    "recovery-failed", "terminal-after-ten-switches",
)

BASELINE_RS = r'''
use std::{time::{Duration, Instant}, process::Command};
use gpui::*;
use matou_native_desktop::{assets::NativeAssets, terminal_surface::TerminalSurface};
use matou_native_terminal::{Terminal, TerminalOptions};

fn p95(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values[(values.len() * 95).div_ceil(100) - 1]
}

fn ms(time: Instant) -> f64 { time.elapsed().as_secs_f64() * 1000. }

fn rss() -> u64 {
    let value = Command::new("/bin/ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().unwrap();
    String::from_utf8(value.stdout).unwrap().trim().parse::<u64>().unwrap() * 1024
}

fn main() {
    Application::headless().with_assets(NativeAssets).run(|cx| {
        cx.spawn(async move |cx| {
            let (key, scroll, card, before, heavy) = cx.update(|cx| {
                let win = cx.open_window(WindowOptions {
                    show: false, focus: false,
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(700.), px(560.)), cx))),
                    ..Default::default()
                }, |_, cx| cx.new(TerminalSurface::new)).unwrap();
                let mut terminal = Terminal::new(TerminalOptions::new(80, 24, 9, 18)).unwrap();
                let modes = terminal.input_modes().unwrap();
                let draw = |win: WindowHandle<TerminalSurface>, terminal: &mut Terminal, cx: &mut App| {
                    let screen = terminal.screen().unwrap();
                    win.update(cx, |view, window, cx| {
                        view.set_screen(screen, modes, None, 0, cx);
                        window.refresh();
                    }).unwrap();
                    AnyWindowHandle::from(win).update(cx, |_, window, cx| window.draw(cx).clear()).unwrap();
                };
                draw(win, &mut terminal, cx);
                let before = rss();
                for index in 0..10_000 {
                    let kind = ["user", "assistant", "tool use", "tool result"][index % 4];
                    terminal.feed(format!("{kind} {index:05} report evidence and follow-up\r\n").as_bytes());
                }
                for _ in 0..4096 {
                    terminal.feed(b"1234567890123456789012345678901234567890123456789012345678901234\r\n");
                }
                draw(win, &mut terminal, cx);
                let mut key = Vec::new();
                for _ in 0..120 {
                    let time = Instant::now();
                    terminal.feed(b"x");
                    for _ in 0..16 { terminal.feed(b"."); }
                    draw(win, &mut terminal, cx);
                    key.push(ms(time));
                }
                let mut scroll = Vec::new();
                for _ in 0..120 {
                    let time = Instant::now();
                    terminal.scroll(3).unwrap();
                    draw(win, &mut terminal, cx);
                    scroll.push(ms(time));
                }
                let mut cards = Vec::new();
                for _ in 0..10 {
                    let time = Instant::now();
                    let other = cx.open_window(WindowOptions { show: false, focus: false, ..Default::default() }, |_, cx| cx.new(TerminalSurface::new)).unwrap();
                    draw(other, &mut terminal, cx);
                    cards.push(ms(time));
                    other.update(cx, |_, window, _| window.remove_window()).unwrap();
                }
                let heavy = rss();
                win.update(cx, |_, window, _| window.remove_window()).unwrap();
                (p95(key), p95(scroll), p95(cards), before, heavy)
            }).unwrap();
            cx.background_executor().timer(Duration::from_secs(2)).await;
            println!("{{\"input_p95_ms\":{key:.4},\"scroll_p95_ms\":{scroll:.4},\"switch_p95_ms\":{card:.4},\"before_rss\":{before},\"loaded_rss\":{heavy},\"settled_rss\":{}}}", rss());
            cx.update(|cx| cx.quit()).unwrap();
        }).detach();
    });
}
'''

CANDIDATE_RS = r'''
use std::{ffi::{CString, c_char, c_void}, path::{Path, PathBuf}, time::Duration};
use gpui::{prelude::*, *};
use matou_native_desktop::{assets::NativeAssets, runtime_bridge::{BridgeEvent, RuntimeBridge}, workspace::Workspace};
use matou_native_runtime::{
    conversation::{ConversationEvent, EngineState, EventEnvelope, EventMeta, MessageRole, ProviderId, ToolStatus},
    host::{Command as HostCommand, Event, LaunchOptions, RecoveryState},
    owner::ConversationMode,
    protocol::{ConversationAction, ConversationUpdate},
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub use matou_native_desktop::{rename_input, skin_engine, theme_tokens};
#[path = "@SRC@/conversation_cards.rs"] mod conversation_cards;
#[path = "@SRC@/conversation_input.rs"] mod conversation_input;
#[path = "@SRC@/conversation_skin.rs"] mod conversation_skin;
#[path = "@SRC@/conversation_states.rs"] mod conversation_states;
mod conversation_view {
    include!("@SRC@/conversation_view.rs");
    impl ConversationView {
        pub(crate) fn scroll_probe(&mut self) {
            self.set_follow_tail(false);
            self.list.scroll_by(px(-40.));
        }

        pub(crate) fn painted_tail(&self) -> bool {
            let viewport = self.list.viewport_bounds();
            // Bottom-aligned lists report a sentinel after the last row.
            // Move one pixel into measured content before querying row bounds.
            let tail = self.list.logical_scroll_top();
            self.list.scroll_by(px(-1.));
            let painted = self.timeline.items().len().checked_sub(1)
                .and_then(|last| self.list.bounds_for_item(last))
                .is_some_and(|row| row.size.height > px(0.) && row.intersects(&viewport));
            self.list.scroll_to(tail);
            painted
        }
    }
}
use conversation_view::ConversationView;

unsafe extern "C" {
    fn spike_prepare_app() -> bool;
    fn spike_is_silent(view: *mut c_void) -> bool;
    fn spike_draw_hidden_frame(view: *mut c_void, path: *const c_char) -> bool;
}

fn options(width: f32, height: f32, cx: &App) -> WindowOptions {
    WindowOptions {
        show: false,
        focus: false,
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(width), px(height)), cx))),
        ..Default::default()
    }
}

fn native_view(window: &Window) -> *mut c_void {
    match HasWindowHandle::window_handle(window).unwrap().as_raw() {
        RawWindowHandle::AppKit(handle) => handle.ns_view.as_ptr(),
        _ => unreachable!(),
    }
}

fn draw(win: impl Into<AnyWindowHandle>, cx: &mut App) {
    win.into().update(cx, |_, window, cx| {
        assert!(unsafe { spike_is_silent(native_view(window)) });
        window.refresh();
        window.draw(cx).clear();
    }).unwrap();
}

async fn capture(handle: WindowHandle<Workspace>, cx: &mut AsyncApp, output: &Path, name: &str) {
    cx.background_executor().timer(Duration::from_millis(200)).await;
    let view = handle.update(cx, |_, window, _| {
        window.refresh();
        native_view(window)
    }).unwrap();
    let path = output.join(format!("{name}.png"));
    let raw = CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    assert!(unsafe { spike_draw_hidden_frame(view, raw.as_ptr()) }, "{name}");
    assert!(unsafe { spike_is_silent(view) });
    println!("hidden-window {name} {}", path.display());
}

async fn until<T>(
    events: &async_channel::Receiver<BridgeEvent>,
    forward: &async_channel::Sender<BridgeEvent>,
    mut check: impl FnMut(&Event, u64) -> Option<T>,
) -> T {
    loop {
        let event = events.recv().await.unwrap();
        let value = match &event {
            BridgeEvent::Runtime { event, generation } => check(event, *generation),
            _ => None,
        };
        forward.send(event).await.unwrap();
        if let Some(value) = value { return value; }
    }
}

async fn workspace(executable: PathBuf, output: PathBuf, cx: &mut AsyncApp) {
    let options = LaunchOptions::from_args(std::env::args_os().skip(1)).unwrap();
    let root = options.data_root.clone();
    let mut runtime = RuntimeBridge::start_with_binary(options, &executable).unwrap();
    let commands = runtime.commands.clone();
    let (forward, events) = async_channel::unbounded();
    let handle = cx.update(|cx| {
        let opts = options_for_workspace(cx);
        cx.open_window(opts, |window, cx| {
            cx.new(|cx| Workspace::new(commands.clone(), events, window, cx))
        }).unwrap()
    }).unwrap();
    let (card, generation) = until(&runtime.events, &forward, |event, generation| match event {
        Event::Ready { hierarchy, .. } => hierarchy.session.as_ref().map(|card| (card.id.clone(), generation)),
        _ => None,
    }).await;
    until(&runtime.events, &forward, |event, _| match event {
        Event::Recovery { session_id, state: RecoveryState::Ready, .. } if *session_id == card => Some(()),
        _ => None,
    }).await;
    let action = |action| commands.send_at(generation, HostCommand::Conversation { card_id: card.clone(), action }).unwrap();
    capture(handle, cx, &output, "terminal-before").await;
    commands.send_at(generation, HostCommand::Input {
        session_id: card.clone(), bytes: b"sleep 20\r".to_vec(), defer_ordering: false,
    }).unwrap();
    cx.background_executor().timer(Duration::from_millis(300)).await;
    action(ConversationAction::SetMode { mode: ConversationMode::Conversation });
    let nonce = until(&runtime.events, &forward, |event, _| match event {
        Event::Conversation { card_id, update: ConversationUpdate::SwitchConfirmation { nonce, .. } }
            if *card_id == card => Some(nonce.clone()),
        _ => None,
    }).await;
    capture(handle, cx, &output, "confirm-from-terminal").await;
    action(ConversationAction::ConfirmSwitch { nonce });
    let mut user_messages = 0;
    let mut assistant_messages = 0;
    let mut tools_started = 0;
    let mut tools_finished = 0;
    let mut approvals = Vec::new();
    let mut questions = Vec::new();
    loop {
        let event = runtime.events.recv().await.unwrap();
        if let BridgeEvent::Runtime { event: Event::Conversation { card_id, update }, .. } = &event
            && *card_id == card
        {
            match update {
                ConversationUpdate::Envelope(envelope) => match envelope.event {
                    ConversationEvent::MessageDone { role: MessageRole::User, .. } => user_messages += 1,
                    ConversationEvent::MessageDone { role: MessageRole::Assistant, .. } => assistant_messages += 1,
                    ConversationEvent::ToolStarted { .. } => tools_started += 1,
                    ConversationEvent::ToolEnded { .. } => tools_finished += 1,
                    ConversationEvent::ApprovalRequested { .. } => { approvals.push(event); continue; }
                    ConversationEvent::QuestionRequested { .. } => { questions.push(event); continue; }
                    _ => {}
                },
                ConversationUpdate::SwitchFinished(outcome) if outcome.mode == ConversationMode::Conversation => {
                    forward.send(event).await.unwrap();
                    break;
                }
                ConversationUpdate::SwitchFailed(error) => panic!("initial conversation switch: {error:?}"),
                _ => {}
            }
        }
        forward.send(event).await.unwrap();
    }
    assert!(user_messages >= 1 && assistant_messages >= 1 && tools_started >= 1 && tools_finished >= 1);
    assert_eq!(approvals.len(), 1);
    assert_eq!(questions.len(), 1);
    println!("workspace timeline input: {user_messages} user, {assistant_messages} assistant, {tools_started} tool, {tools_finished} tool results, all before approval");
    capture(handle, cx, &output, "conversation-before-approval").await;
    for event in approvals {
        forward.send(event).await.unwrap();
    }
    capture(handle, cx, &output, "conversation-approval").await;
    for event in questions {
        forward.send(event).await.unwrap();
    }
    capture(handle, cx, &output, "conversation-multiple-requests").await;

    use matou_native_runtime::conversation::switching::{BackfillStatus, SwitchError};
    action(ConversationAction::SetMode { mode: ConversationMode::Terminal });
    let nonce = until(&runtime.events, &forward, |event, _| match event {
        Event::Conversation { card_id, update: ConversationUpdate::SwitchConfirmation { nonce, reason: SwitchError::NeedsConfirmation { pending: true, .. }, .. } }
            if *card_id == card => Some(nonce.clone()),
        _ => None,
    }).await;
    capture(handle, cx, &output, "confirm-pending-answer").await;
    action(ConversationAction::ConfirmSwitch { nonce });
    until(&runtime.events, &forward, |event, _| match event {
        Event::Conversation { card_id, update: ConversationUpdate::SwitchFinished(outcome) }
            if *card_id == card && outcome.backfill == BackfillStatus::Applied => Some(()),
        _ => None,
    }).await;
    let first_terminal_text = until(&runtime.events, &forward, |event, _| match event {
        Event::Frame { session_id, screen, .. } if *session_id == card => {
            Some(screen.cells.iter().filter(|cell| cell.width > 0)
                .map(|cell| cell.text.as_str()).collect::<String>())
        }
        _ => None,
    }).await;
    assert!(first_terminal_text.contains("保留原文件"), "the first terminal frame must contain the backfill");
    println!("first terminal frame contains the saved conversation constraint");
    capture(handle, cx, &output, "terminal-backfill-applied").await;

    action(ConversationAction::SetMode { mode: ConversationMode::Conversation });
    until(&runtime.events, &forward, |event, _| match event {
        Event::Conversation { card_id, update: ConversationUpdate::SwitchFinished(outcome) }
            if *card_id == card && outcome.mode == ConversationMode::Conversation => Some(()),
        Event::Conversation { card_id, update: ConversationUpdate::SwitchFailed(error) }
            if *card_id == card => panic!("reopening conversation: {error:?}"),
        _ => None,
    }).await;
    let hex: String = card.as_bytes().iter().map(|byte| format!("{byte:02x}")).collect();
    use std::io::Write;
    std::fs::OpenOptions::new().append(true).open(root.join("conversation-modes").join(format!("{hex}.fake.jsonl")))
        .unwrap().write_all(b"{corrupt record}\n").unwrap();
    action(ConversationAction::SetMode { mode: ConversationMode::Terminal });
    until(&runtime.events, &forward, |event, _| match event {
        Event::Conversation { card_id, update: ConversationUpdate::SwitchFinished(outcome) }
            if *card_id == card && outcome.backfill == BackfillStatus::HistoryAvailable => Some(()),
        Event::Conversation { card_id, update: ConversationUpdate::SwitchFailed(error) }
            if *card_id == card => panic!("backfill fallback: {error:?}"),
        _ => None,
    }).await;
    until(&runtime.events, &forward, |event, _| match event {
        Event::Frame { session_id, .. } if *session_id == card => Some(()),
        _ => None,
    }).await;
    capture(handle, cx, &output, "terminal-backfill-failed").await;
    let before_switches = rss();
    let mut switches = Vec::new();
    let mut feedback = Vec::new();
    for step in 0..10 {
        let mode = if step % 2 == 0 { ConversationMode::Conversation } else { ConversationMode::Terminal };
        let start = std::time::Instant::now();
        let mut started_ms = None;
        action(ConversationAction::SetMode { mode });
        loop {
            let update = until(&runtime.events, &forward, |event, _| match event {
                Event::Conversation { card_id, update: ConversationUpdate::SwitchStarted } if *card_id == card => {
                    started_ms.get_or_insert_with(|| ms(start));
                    None
                }
                Event::Conversation { card_id, update: ConversationUpdate::SwitchFinished(outcome) }
                    if *card_id == card && outcome.mode == mode => Some(None),
                Event::Conversation { card_id, update: ConversationUpdate::SwitchConfirmation { nonce, .. } }
                    if *card_id == card => Some(Some(nonce.clone())),
                Event::Conversation { card_id, update: ConversationUpdate::SwitchFailed(error) }
                    if *card_id == card => panic!("workspace switch {step}: {error:?}"),
                _ => None,
            }).await;
            match update {
                None => break,
                Some(nonce) => action(ConversationAction::ConfirmSwitch { nonce }),
            }
        }
        feedback.push(started_ms.expect("switch feedback"));
        switches.push(ms(start));
    }
    cx.background_executor().timer(Duration::from_secs(2)).await;
    println!("workspace switch trace: 10 committed, feedback event P95 {:.2} ms, transaction P95 {:.2} ms, RSS before/settled {before_switches}/{}", p95(feedback), p95(switches), rss());
    capture(handle, cx, &output, "terminal-after-ten-switches").await;
    for (error, name) in [
        (SwitchError::StopUnconfirmed, "stop-unconfirmed"),
        (SwitchError::RecoveryFailed { old_engine: "offline fixture".into(), new_engine: "offline fixture".into() }, "recovery-failed"),
    ] {
        forward.send(BridgeEvent::Runtime { generation, event: Event::Conversation {
            card_id: card.clone(), update: ConversationUpdate::SwitchFailed(error),
        }}).await.unwrap();
        capture(handle, cx, &output, name).await;
    }
    runtime.shutdown().unwrap();
}

fn options_for_workspace(cx: &App) -> WindowOptions { options(1280., 850., cx) }

fn p95(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values[(values.len() * 95).div_ceil(100) - 1]
}

fn ms(time: std::time::Instant) -> f64 { time.elapsed().as_secs_f64() * 1000. }

fn rss() -> u64 {
    let value = std::process::Command::new("/bin/ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().unwrap();
    String::from_utf8(value.stdout).unwrap().trim().parse::<u64>().unwrap() * 1024
}

struct ProbeCard {
    view: Entity<ConversationView>,
    _subscription: Subscription,
}

impl Render for ProbeCard {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.view.clone()
    }
}

const READY: EngineState = EngineState::Ready {
    idle: true, root_running: false, waiting: false, background_tasks: 0,
};

fn create_card(window: WindowOptions, cx: &mut App)
    -> (WindowHandle<ProbeCard>, WeakEntity<ConversationView>, std::rc::Weak<()>)
{
    let mut view_ref = None;
    let mark = std::rc::Rc::new(());
    let weak_mark = std::rc::Rc::downgrade(&mark);
    let window = cx.open_window(window, |_, cx| cx.new(|cx| {
        let view = cx.new(|cx| {
            let mut view = ConversationView::new(skin_engine::resolve_builtin_skin(theme_tokens::AppTheme::Light, 1), cx);
            view.set_engine(READY, cx);
            view
        });
        view_ref = Some(view.downgrade());
        let subscription = cx.observe(&view, move |_, _, _| { let _ = &mark; });
        ProbeCard { view, _subscription: subscription }
    })).unwrap();
    (window, view_ref.unwrap(), weak_mark)
}

fn envelope(sequence: u64, event: ConversationEvent) -> EventEnvelope {
    EventEnvelope { meta: EventMeta {
        provider: ProviderId::Codex, card_id: "isolated-probe".into(),
        session_id: "isolated-session".into(), generation: 1, sequence,
    }, event }
}

async fn metrics(cx: &mut AsyncApp) {
    use std::time::Instant;
    let result = cx.update(|cx| {
        let (win, first, first_subscription) = create_card(options(700., 560., cx), cx);
        draw(win, cx);
        let before = rss();
        let start = Instant::now();
        win.update(cx, |card, _, cx| card.view.update(cx, |view, cx| {
            for i in 0..10_000_u64 {
                let event = match i % 3 {
                    0 | 1 => ConversationEvent::MessageDone {
                        item_id: format!("message-{i}"), turn_id: format!("turn-{}", i / 3),
                        role: if i % 3 == 0 { MessageRole::User } else { MessageRole::Assistant },
                        text: format!("Report {i:05} evidence and follow-up"),
                    },
                    _ => {
                        view.apply(envelope(i * 2 + 1, ConversationEvent::ToolStarted {
                            tool_id: format!("tool-{i}"), item_id: format!("use-{i}"),
                            name: "Read report".into(), input: serde_json::json!({"file": "fixtures/report"}),
                        }), cx);
                        ConversationEvent::ToolEnded {
                            tool_id: format!("tool-{i}"), status: ToolStatus::Succeeded,
                            output: Some(serde_json::json!(if i == 9998 { "x".repeat(256 * 1024) } else { "verified".into() })),
                        }
                    }
                };
                view.apply(envelope(i * 2 + 2, event), cx);
            }
        })).unwrap();
        assert_eq!(win.update(cx, |card, _, cx| card.view.read(cx).timeline().items().len()).unwrap(), 10_000);
        draw(win, cx);
        assert!(win.update(cx, |card, _, cx| card.view.read(cx).painted_tail()).unwrap(),
            "the loaded history must have a measured row in the viewport");
        let history_ms = ms(start);
        let mut keys = Vec::new();
        for index in 0..120_u64 {
            let time = Instant::now();
            win.update(cx, |card, window, cx| card.view.update(cx, |view, cx| {
                let end = view.input.draft.read(cx).text.len();
                view.input.draft.update(cx, |input, cx| {
                    input.replace_text_in_range(Some(0..end), "draft input", window, cx);
                });
                for delta in 0..16 {
                    view.apply(envelope(30_000 + index * 16 + delta, ConversationEvent::MessageDelta {
                        item_id: "stream".into(), turn_id: "stream".into(), text: ".".into(),
                    }), cx);
                }
            })).unwrap();
            draw(win, cx);
            keys.push(ms(time));
        }
        let mut scroll = Vec::new();
        for _ in 0..120 {
            let time = Instant::now();
            win.update(cx, |card, _, cx| card.view.update(cx, |view, cx| {
                view.scroll_probe();
                cx.notify();
            })).unwrap();
            draw(win, cx);
            scroll.push(ms(time));
        }
        let mut switches = Vec::new();
        let mut released = vec![(first, first_subscription)];
        for _ in 0..10 {
            let time = Instant::now();
            let (other, entity, subscription) = create_card(WindowOptions { show: false, focus: false, ..Default::default() }, cx);
            draw(other, cx);
            switches.push(ms(time));
            other.update(cx, |_, window, _| window.remove_window()).unwrap();
            released.push((entity, subscription));
        }
        let loaded = rss();
        win.update(cx, |_, window, _| window.remove_window()).unwrap();
        (history_ms, p95(keys), p95(scroll), p95(switches), before, loaded, released)
    }).unwrap();
    cx.background_executor().timer(Duration::from_secs(2)).await;
    let (history, key, scroll, switch, before, heavy, released) = result;
    let views = released.iter().filter(|(weak, _)| weak.upgrade().is_some()).count();
    let subscriptions = released.iter().filter(|(_, weak)| weak.upgrade().is_some()).count();
    println!("{{\"history_ms\":{history:.4},\"input_p95_ms\":{key:.4},\"scroll_p95_ms\":{scroll:.4},\"switch_p95_ms\":{switch:.4},\"before_rss\":{before},\"loaded_rss\":{heavy},\"settled_rss\":{},\"leaked_entities\":{views},\"leaked_subscriptions\":{subscriptions}}}", rss());
}

fn foreground() {
    Application::new().with_assets(NativeAssets).run(|cx| {
        let mut opts = options(540., 480., cx);
        opts.show = true;
        opts.focus = true;
        let win = cx.open_window(opts, |_, cx| cx.new(|cx| {
            let mut view = ConversationView::new(skin_engine::resolve_builtin_skin(theme_tokens::AppTheme::Light, 1), cx);
            view.set_engine(READY, cx);
            view.send_command = Some(std::sync::Arc::new(|command| {
                println!("foreground fake command: {command:?}");
                true
            }));
            view
        })).unwrap();
        win.update(cx, |view, window, _| window.focus(view.focus())).unwrap();
    });
}

fn main() {
    let mode = std::env::var("MATOU_PROBE_MODE").unwrap();
    if mode == "foreground" { foreground(); return; }
    let app = Application::headless().with_assets(NativeAssets);
    assert!(unsafe { spike_prepare_app() });
    app.run(move |cx| {
        cx.spawn(async move |cx| {
            if mode == "metrics" {
                metrics(cx).await;
            } else {
                workspace(
                    std::env::var_os("MATOU_PROBE_RUNTIME").unwrap().into(),
                    std::env::var_os("MATOU_PROBE_OUTPUT").unwrap().into(),
                    cx,
                ).await;
            }
            cx.update(|cx| cx.quit()).unwrap();
        }).detach();
    });
}
'''

CAPTURE_M = r'''
#import <AppKit/AppKit.h>
#import <ImageIO/ImageIO.h>
#import <Metal/Metal.h>
#import <QuartzCore/CAMetalLayer.h>
#import <objc/runtime.h>

@interface NSView (GPUIFrame)
- (void)displayLayer:(CALayer *)layer;
@end

// Hook the hidden GPUI window's next render pass and copy its Metal texture.
// The GPUI vendor and actual scene, atlas, shaders and renderer are untouched.
static CAMetalLayer *targetLayer;
static id<CAMetalDrawable> renderedDrawable;
static id<MTLTexture> renderedTexture;
static id<MTLCommandBuffer> renderedCommands;
static id<CAMetalDrawable> (*originalNextDrawable)(id, SEL);
static id<MTLRenderCommandEncoder> (*originalRenderEncoder)(id, SEL, MTLRenderPassDescriptor *);

static id<CAMetalDrawable> nextDrawable(id self, SEL selector) {
    id<CAMetalDrawable> drawable = originalNextDrawable(self, selector);
    if (self == targetLayer) {
        renderedDrawable = drawable;
        renderedTexture = drawable.texture;
    }
    return drawable;
}

static id<MTLRenderCommandEncoder> renderEncoder(id self, SEL selector,
                                                 MTLRenderPassDescriptor *pass) {
    if (renderedTexture && pass.colorAttachments[0].texture == renderedTexture) {
        renderedCommands = self;
    }
    return originalRenderEncoder(self, selector, pass);
}

static pid_t frontmostBefore;

bool spike_prepare_app(void) {
    frontmostBefore = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
    NSApplication *app = NSApplication.sharedApplication;
    if (app.activationPolicy != NSApplicationActivationPolicyProhibited)
        [app setActivationPolicy:NSApplicationActivationPolicyProhibited];
    fprintf(stderr, "spike activation policy=%ld active=%d frontmost_pid=%d\n",
            (long)app.activationPolicy, app.active, frontmostBefore);
    return app.activationPolicy == NSApplicationActivationPolicyProhibited && !app.active;
}

bool spike_is_silent(void *viewPointer) {
    NSView *view = (__bridge NSView *)viewPointer;
    return !view.window.visible && !view.window.keyWindow && !NSApp.active
        && NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier == frontmostBefore;
}

bool spike_draw_hidden_frame(void *viewPointer, const char *path) {
    @autoreleasepool {
        NSView *view = (__bridge NSView *)viewPointer;
        CAMetalLayer *layer = (CAMetalLayer *)view.layer;
        if (![layer isKindOfClass:CAMetalLayer.class] || !spike_is_silent(viewPointer))
            return false;
        layer.framebufferOnly = NO;
        layer.allowsNextDrawableTimeout = YES;

        id<MTLCommandQueue> queue = [layer.device newCommandQueue];
        id<MTLCommandBuffer> buffer = [queue commandBuffer];
        Method drawableMethod = class_getInstanceMethod(layer.class, @selector(nextDrawable));
        Method renderMethod = class_getInstanceMethod(object_getClass(buffer),
                                                      @selector(renderCommandEncoderWithDescriptor:));
        if (!drawableMethod || !renderMethod) return false;
        targetLayer = layer;
        originalNextDrawable = (void *)method_setImplementation(drawableMethod, (IMP)nextDrawable);
        originalRenderEncoder = (void *)method_setImplementation(renderMethod, (IMP)renderEncoder);

        // GPUI's NSView delegates displayLayer: to its normal frame callback,
        // which draws and presents even when AppKit never orders the window in.
        [view displayLayer:layer];

        method_setImplementation(drawableMethod, (IMP)originalNextDrawable);
        method_setImplementation(renderMethod, (IMP)originalRenderEncoder);
        __attribute__((objc_precise_lifetime)) id<CAMetalDrawable> drawable = renderedDrawable;
        id<MTLTexture> texture = renderedTexture;
        id<MTLCommandBuffer> commands = renderedCommands;
        renderedDrawable = nil;
        renderedTexture = nil;
        renderedCommands = nil;
        targetLayer = nil;
        if (!commands || !texture || !drawable) {
            fprintf(stderr, "hidden frame: texture=%d commands=%d drawableSize=%.0fx%.0f\n",
                    texture != nil, commands != nil, layer.drawableSize.width, layer.drawableSize.height);
            return false;
        }
        [commands waitUntilCompleted];
        if (commands.status != MTLCommandBufferStatusCompleted) return false;

        size_t width = texture.width;
        size_t height = texture.height;
        size_t stride = (width * 4 + 255) & ~255;
        id<MTLBuffer> pixels = [layer.device newBufferWithLength:stride * height
                                                        options:MTLResourceStorageModeShared];
        id<MTLBlitCommandEncoder> blit = [buffer blitCommandEncoder];
        [blit copyFromTexture:texture sourceSlice:0 sourceLevel:0
                 sourceOrigin:MTLOriginMake(0, 0, 0) sourceSize:MTLSizeMake(width, height, 1)
                     toBuffer:pixels destinationOffset:0 destinationBytesPerRow:stride
         destinationBytesPerImage:stride * height];
        [blit endEncoding];
        [buffer commit];
        [buffer waitUntilCompleted];
        if (buffer.status != MTLCommandBufferStatusCompleted) return false;

        CGColorSpaceRef colors = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        CGContextRef bitmap = CGBitmapContextCreate(pixels.contents, width, height, 8, stride,
                                                    colors, kCGBitmapByteOrder32Little |
                                                            kCGImageAlphaPremultipliedFirst);
        CGImageRef image = CGBitmapContextCreateImage(bitmap);
        NSURL *url = [NSURL fileURLWithPath:[NSString stringWithUTF8String:path]];
        CGImageDestinationRef destination =
            CGImageDestinationCreateWithURL((__bridge CFURLRef)url, CFSTR("public.png"), 1, NULL);
        bool saved = false;
        if (destination && image) {
            CGImageDestinationAddImage(destination, image, NULL);
            saved = CGImageDestinationFinalize(destination);
        }
        if (destination) CFRelease(destination);
        if (image) CGImageRelease(image);
        CGContextRelease(bitmap);
        CGColorSpaceRelease(colors);
        return saved && spike_is_silent(viewPointer);
    }
}
'''


def run_logged(command, *, cwd, env, output, timeout):
    with output.with_suffix(".stdout").open("w") as stdout, output.with_suffix(".stderr").open("w") as stderr:
        return subprocess.run(command, cwd=cwd, env=env, stdout=stdout, stderr=stderr,
                              timeout=timeout, check=True)


def build(repo, output, sources=None):
    rust_bin = Path.home() / ".cargo/bin"
    env = dict(os.environ, PATH=str(rust_bin) + os.pathsep + os.environ.get("PATH", ""),
               CARGO_NET_OFFLINE="true")
    run_logged(
        ["cargo", "build", "--offline", "--manifest-path", "apps/native/Cargo.toml",
         "-p", "matou-native-runtime", "-p", "matou-native-desktop",
         "--features", "conversation-fake", "--message-format=json"],
        cwd=repo, env=env, output=output / "build", timeout=480,
    )
    libraries, native_paths = {}, set()
    json_features = set()
    runtime = None
    for line in (output / "build.stdout").read_text().splitlines():
        event = json.loads(line)
        if event.get("reason") == "compiler-artifact":
            name = event["target"]["name"].replace("-", "_")
            if name == "async_channel" and not re.search(r"[@#]2\.", event["package_id"]):
                continue
            if name == "serde_json":
                # Cargo emits a second serde_json for host macros. The runtime
                # and GPUI use the target artifact with the full feature set.
                features = set(event["features"])
                if json_features and not features >= json_features:
                    continue
                json_features = features
            for path in event["filenames"]:
                if path.endswith(".rlib"):
                    libraries[name] = path
            if event["target"]["name"] == "matou-native-runtime" and event.get("executable"):
                runtime = Path(event["executable"])
        elif event.get("reason") == "build-script-executed":
            native_paths.update(event.get("linked_paths", ()))
    if not runtime:
        raise ValueError("Cargo did not identify the isolated runtime executable")
    dependency_path = Path(libraries["gpui"]).parent
    capture = output / "capture.m"
    capture.write_text(CAPTURE_M)
    run_logged(
        ["/usr/bin/clang", "-fobjc-arc", "-c", str(capture), "-o", str(output / "capture.o")],
        cwd=repo, env=env, output=output / "capture-build", timeout=60,
    )
    for name, source in sources or (("baseline", BASELINE_RS), ("candidate", CANDIDATE_RS)):
        path = output / f"{name}.rs"
        path.write_text(source.replace("@SRC@", str(repo / "apps/native/desktop/src")))
        command = ["rustc", "--edition", "2024", str(path), "-o", str(output / name),
                   "-L", f"dependency={dependency_path}"]
        for lib in ("gpui", "gpui_component", "matou_native_desktop", "matou_native_runtime",
                    "matou_native_core", "matou_native_terminal", "raw_window_handle",
                    "async_channel", "serde_json"):
            command += ["--extern", f"{lib}={libraries[lib]}"]
        for native in sorted(native_paths):
            command += ["-L", native]
        for framework in ("AppKit", "CoreGraphics", "ImageIO", "Metal", "QuartzCore"):
            command += ["-l", f"framework={framework}"]
        if name != "baseline":
            command += ["-C", f"link-arg={output / 'capture.o'}"]
        if name == "provider-matrix":
            command += ["--cfg", 'feature="conversation-fake"']
        run_logged(command, cwd=repo, env=env, output=output / f"{name}-build", timeout=120)
    return runtime


def metrics(output, name, repo, env):
    run_logged(["/usr/bin/time", "-l", str(output / name)], cwd=repo, env=env,
               output=output / f"{name}-metrics", timeout=60)
    content = (output / f"{name}-metrics.stdout").read_text()
    metrics = json.loads(next(line for line in reversed(content.splitlines()) if line.startswith("{")))
    stderr = (output / f"{name}-metrics.stderr").read_text()
    rss = next((line.split()[0] for line in stderr.splitlines() if "maximum resident set size" in line), None)
    if rss is None:
        raise ValueError(f"No RSS high water mark from {name}")
    metrics["peak_rss_mib"] = int(rss) / (1024**2)
    metrics["settled_rss_mib"] = metrics["settled_rss"] / (1024**2)
    return metrics


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group(required=True)
    modes.add_argument("--hidden", action="store_true")
    modes.add_argument("--provider-matrix", action="store_true")
    modes.add_argument("--foreground", action="store_true")
    args = parser.parse_args()
    if sys.platform != "darwin" or not shutil.which("git"):
        print("This probe requires macOS and Git.", file=sys.stderr)
        return 2

    repo = Path(__file__).resolve().parents[4]
    if args.provider_matrix:
        output = repo / "apps/native/target/plan-2c/hidden"
        output.mkdir(parents=True, exist_ok=True)
        source = Path(__file__).with_name("support") / "conversation_provider_probe.rs"
        expected = [
            f"{provider}-{kind}.png"
            for provider in ("claude", "codex", "antigravity")
            for kind in ("messages-tools", "permission", "question", "command", "input")
        ] + ["codex-mcp-form.png"]
        for name in expected:
            (output / name).unlink(missing_ok=True)
        try:
            build(repo, output, [("provider-matrix", source.read_text())])
            with tempfile.TemporaryDirectory(prefix=".probe-", dir=repo) as isolated:
                root = Path(isolated)
                home = root / "home"
                home.mkdir()
                env = {"HOME": str(home), "PATH": "/usr/bin:/bin", "LANG": "en_US.UTF-8",
                       "MATOU_DISABLE_LIVE_EGRESS": "1", "CLAUDE_CONFIG_DIR": str(home / "absent"),
                       "MATOU_CONVERSATION_FIXTURES": "1", "MATOU_PROBE_OUTPUT": str(output)}
                run_logged([str(output / "provider-matrix")], cwd=root, env=env,
                           output=output / "window", timeout=45)
            missing = [name for name in expected if not (output / name).is_file()
                       or (output / name).stat().st_size <= 1024]
            if missing:
                raise ValueError(f"Missing frames: {missing}")
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            print(f"Provider screenshot probe failed: {error}. Logs: {output}", file=sys.stderr)
            return 1
        print(f"{len(expected)} hidden native screenshots: {output}")
        return 0

    output = repo / "apps/native/target/plan-b2b" / ("hidden" if args.hidden else "foreground")
    output.mkdir(parents=True, exist_ok=True)
    # Avoid accepting stale screenshots or a prior verdict from this invocation.
    (output / "results.json").unlink(missing_ok=True)
    for name in FRAMES:
        (output / f"{name}.png").unlink(missing_ok=True)
    try:
        commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
        subprocess.run(["git", "diff", "--quiet", BASE, "--", "apps/native/terminal",
                        "apps/native/desktop/src/terminal_surface.rs",
                        "apps/native/desktop/src/terminal_input.rs"], cwd=repo, check=True)
        runtime = build(repo, output)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"Build prerequisites failed: {error}. Logs: {output}", file=sys.stderr)
        return 2

    with tempfile.TemporaryDirectory(prefix=".probe-", dir=repo) as isolated:
        root = Path(isolated)
        # A short root also fits the runtime's local Unix socket path limit.
        home = root / "home"
        home.mkdir()
        (root / "workspace").mkdir()
        env = {"HOME": str(home), "PATH": "/usr/bin:/bin", "LANG": "en_US.UTF-8",
               "MATOU_DISABLE_LIVE_EGRESS": "1", "CLAUDE_CONFIG_DIR": str(home / "absent"),
               "MATOU_CONVERSATION_FIXTURES": "1",
               "MATOU_LOCALE": "zh", "MATOU_PROBE_RUNTIME": str(runtime),
               "MATOU_PROBE_OUTPUT": str(output)}
        print(f"Matou native 0.3.11 {commit} (terminal baseline {BASE}); output {output}")
        if args.foreground:
            env["MATOU_PROBE_MODE"] = "foreground"
            print("Select the system Chinese input method. Verify candidate display, "
                  "Enter commits composing text before it can send, and Esc cancels "
                  "composition. Close the probe when done. The command trace is fake.")
            return subprocess.run([str(output / "candidate")], cwd=root, env=env, check=False).returncode

        try:
            env["MATOU_PROBE_MODE"] = "metrics"
            baseline = metrics(output, "baseline", root, env)
            candidate = metrics(output, "candidate", root, env)
            env["MATOU_PROBE_MODE"] = "window"
            try:
                run_logged([str(output / "candidate"), "--shell", "/bin/zsh", "--data-root",
                            str(root / "d"), "--workspace", str(root / "workspace"),
                            "--shell-home", str(home)], cwd=root, env=env, output=output / "window", timeout=45)
                window_failure = None
            except subprocess.SubprocessError as error:
                window_failure = str(error)
            missing = [name for name in FRAMES if not (output / f"{name}.png").is_file()
                       or (output / f"{name}.png").stat().st_size <= 1024]
            failures = [
                name for name, (absolute, increment) in BUDGETS.items()
                if candidate[name] > absolute or candidate[name] > REFERENCE[name] + increment
            ]
            failures.extend(name for name in ("leaked_entities", "leaked_subscriptions") if candidate[name])
            failures.extend(f"missing screenshot: {name}" for name in missing)
            if window_failure is not None:
                failures.append(window_failure)
            result = {"commit": commit, "reference": REFERENCE, "rerun_baseline": baseline,
                      "candidate": candidate, "budgets": BUDGETS, "failures": failures}
            (output / "results.json").write_text(json.dumps(result, indent=2) + "\n")
            print(json.dumps(result, indent=2))
            return 1 if failures else 0
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            print(f"Probe failed: {error}. Logs and completed frames: {output}", file=sys.stderr)
            return 1


if __name__ == "__main__":
    sys.exit(main())
