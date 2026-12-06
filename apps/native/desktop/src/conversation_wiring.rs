use std::{
    collections::HashMap,
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use gpui::{App, AppContext, Entity, Global, WeakEntity};
use matou_native_runtime::conversation::{
    ApprovalOption, ApprovalOptionKind, ConversationEvent, ConversationWorker, EngineState,
    EventEnvelope, EventMeta, MessageRole, ProviderId, Question, QuestionOption, StartSpec,
    ToolStatus, TurnEndReason, WorkerCommand, WorkerEvent, fake::FakeAdapter,
};
use serde_json::{Value, json};

use crate::{conversation_view::ConversationView, skin_engine::ResolvedSkin};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ConversationMode {
    #[default]
    Terminal,
    Conversation,
}

impl ConversationMode {
    fn read(value: &Value) -> Self {
        match value["conversation_mode"].as_str() {
            Some("conversation") => Self::Conversation,
            _ => Self::Terminal,
        }
    }

    fn record(self) -> Value {
        json!({ "conversation_mode": match self {
            Self::Terminal => "terminal",
            Self::Conversation => "conversation",
        } })
    }
}

fn mode_file(root: &Path, card: &str) -> PathBuf {
    // A card ID is data even when it contains a path separator.
    let encoded: String = card
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    root.join("conversation-modes")
        .join(format!("{encoded}.json"))
}

fn load_mode(root: &Path, card: &str) -> ConversationMode {
    std::fs::read(mode_file(root, card))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .map_or(ConversationMode::Terminal, |value| {
            ConversationMode::read(&value)
        })
}

fn save_mode(root: &Path, card: &str, mode: ConversationMode) -> io::Result<()> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let path = mode_file(root, card);
    let directory = path.parent().expect("mode file has a parent");
    std::fs::create_dir_all(directory)?;
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let staged = directory.join(format!(".mode-{}-{sequence}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staged)?;
    let result = file
        .write_all(mode.record().to_string().as_bytes())
        .and_then(|_| file.sync_all());
    drop(file);
    let result = result.and_then(|_| std::fs::rename(&staged, &path));
    if result.is_err() {
        let _ = std::fs::remove_file(staged);
    }
    result
}

#[derive(Default)]
pub(crate) struct ConversationWiring {
    modes: HashMap<String, ConversationMode>,
    views: HashMap<String, Entity<ConversationView>>,
}

#[derive(Default)]
struct MountedCards(HashMap<(PathBuf, String), WeakEntity<ConversationView>>);
impl Global for MountedCards {}

impl ConversationWiring {
    pub(crate) fn load(&mut self, root: Option<&Path>, card: &str) -> ConversationMode {
        *self.modes.entry(card.to_owned()).or_insert_with(|| {
            root.map_or(ConversationMode::Terminal, |root| load_mode(root, card))
        })
    }

    pub(crate) fn mode(&self, card: &str) -> ConversationMode {
        self.modes.get(card).copied().unwrap_or_default()
    }

    pub(crate) fn set_mode(
        &mut self,
        root: Option<&Path>,
        card: &str,
        mode: ConversationMode,
    ) -> io::Result<()> {
        if let Some(root) = root {
            save_mode(root, card, mode)?;
        }
        self.modes.insert(card.to_owned(), mode);
        Ok(())
    }

    pub(crate) fn visible_view(&self, card: &str) -> Option<&Entity<ConversationView>> {
        (self.mode(card) == ConversationMode::Conversation)
            .then(|| self.views.get(card))
            .flatten()
    }

    pub(crate) fn set_skin(&self, skin: &Arc<ResolvedSkin>, cx: &mut App) {
        for view in self.views.values() {
            view.update(cx, |view, cx| view.set_skin(skin.clone(), cx));
        }
    }

    pub(crate) fn remove(&mut self, card: &str) {
        self.views.remove(card);
        self.modes.remove(card);
    }

    pub(crate) fn mount(
        &mut self,
        root: Option<&Path>,
        card: &str,
        cwd: &Path,
        skin: Arc<ResolvedSkin>,
        cx: &mut App,
    ) -> Entity<ConversationView> {
        if let Some(view) = self.views.get(card) {
            return view.clone();
        }
        let key = (root.unwrap_or(cwd).to_path_buf(), card.to_owned());
        let shared = cx
            .try_global::<MountedCards>()
            .and_then(|cards| cards.0.get(&key))
            .and_then(WeakEntity::upgrade);
        let view = if let Some(shared) = shared {
            shared
        } else {
            let view = spawn_fake(card, cwd, skin, cx);
            let cards = cx.default_global::<MountedCards>();
            cards.0.retain(|_, view| view.upgrade().is_some());
            cards.0.insert(key, view.downgrade());
            view
        };
        self.views.insert(card.to_owned(), view.clone());
        view
    }
}

fn spawn_fake(
    card: &str,
    cwd: &Path,
    skin: Arc<ResolvedSkin>,
    cx: &mut App,
) -> Entity<ConversationView> {
    let fake = FakeAdapter::scripted(demo_events());
    let injected = fake.event_sender();
    let calls = fake.calls();
    let provider = ProviderId::Codex;
    let (worker, events) = ConversationWorker::spawn(card.to_owned(), provider, Box::new(fake));
    let worker = Arc::new(worker);
    let spec = StartSpec {
        provider,
        card_id: card.to_owned(),
        generation: 0,
        cwd: cwd.to_path_buf(),
    };
    let (send, receive) = async_channel::bounded(256);
    std::thread::spawn(move || {
        for event in events {
            if let WorkerEvent::Envelope(EventEnvelope {
                meta,
                event: ConversationEvent::TurnStarted { turn_id },
            }) = &event
            {
                let input = calls
                    .lock()
                    .unwrap()
                    .sent
                    .iter()
                    .rev()
                    .find(|input| {
                        input.intent == matou_native_runtime::conversation::SendIntent::NewTurn
                    })
                    .map(|input| input.text.clone());
                if let Some(text) = input {
                    let mut reply = demo_reply(meta, turn_id, text).into_iter();
                    for envelope in reply.by_ref().take(2) {
                        if injected.send(envelope).is_err() {
                            break;
                        }
                    }
                    let injected = injected.clone();
                    std::thread::spawn(move || {
                        // Keep a short streaming interval so that the stop button
                        // can be tried against a live fake turn in the demo.
                        std::thread::sleep(std::time::Duration::from_millis(550));
                        for envelope in reply {
                            if injected.send(envelope).is_err() {
                                break;
                            }
                        }
                    });
                }
            }
            if send.send_blocking(event).is_err() {
                break;
            }
        }
    });

    let view = cx.new(|cx| {
        let mut view = ConversationView::new(skin, cx);
        view.set_engine(EngineState::Starting, cx);
        view.send_command = Some(Arc::new({
            let worker = worker.clone();
            move |command| worker.send_command(command).is_ok()
        }));
        view.retry = Some(Arc::new({
            let worker = worker.clone();
            let spec = spec.clone();
            move || {
                let _ = worker.send_command(WorkerCommand::Start(spec.clone()));
            }
        }));
        cx.spawn(async move |view, cx| {
            while let Ok(event) = receive.recv().await {
                let applied = view.update(cx, |view, cx| {
                    view.handle_worker_event(event, cx);
                    for event in (0..127).map_while(|_| receive.try_recv().ok()) {
                        view.handle_worker_event(event, cx);
                    }
                });
                if applied.is_err() {
                    break;
                }
            }
        })
        .detach();
        view
    });
    if let Err(error) = worker.send_command(WorkerCommand::Start(spec)) {
        view.update(cx, |view, cx| {
            view.handle_worker_event(WorkerEvent::Error(error), cx)
        });
    }
    view
}

fn demo_reply(meta: &EventMeta, turn: &str, text: String) -> Vec<EventEnvelope> {
    let item_id = format!("{turn}-assistant");
    [
        ConversationEvent::MessageDone {
            turn_id: turn.into(),
            item_id: format!("{turn}-user"),
            role: MessageRole::User,
            text,
        },
        ConversationEvent::MessageDelta {
            turn_id: turn.into(),
            item_id: item_id.clone(),
            text: "已收到消息。".into(),
        },
        ConversationEvent::MessageDelta {
            turn_id: turn.into(),
            item_id: item_id.clone(),
            text: "这是本地会话演示。".into(),
        },
        ConversationEvent::MessageDone {
            turn_id: turn.into(),
            item_id,
            role: MessageRole::Assistant,
            text: "已收到消息。这是本地会话演示。".into(),
        },
        ConversationEvent::TurnEnded {
            turn_id: turn.into(),
            reason: TurnEndReason::Completed,
        },
    ]
    .into_iter()
    .enumerate()
    .map(|(index, event)| {
        let mut meta = meta.clone();
        meta.sequence += index as u64 + 1;
        EventEnvelope { meta, event }
    })
    .collect()
}

pub(crate) fn demo_events() -> Vec<ConversationEvent> {
    let turn_id = "demo".to_owned();
    let choice = |id: &str, label: &str| QuestionOption {
        id: id.into(),
        label: label.into(),
    };
    vec![
        ConversationEvent::MessageDone {
            turn_id: turn_id.clone(),
            item_id: "demo-user".into(),
            role: MessageRole::User,
            text: "整理这周的记录，保留原文件。".into(),
        },
        ConversationEvent::MessageDelta {
            turn_id: turn_id.clone(),
            item_id: "demo-assistant".into(),
            text: "我会先查看这周的记录，".into(),
        },
        ConversationEvent::ToolStarted {
            tool_id: "demo-reader".into(),
            item_id: "demo-tool".into(),
            name: "查看目录".into(),
            input: json!({ "path": "项目资料/会议记录/本周" }),
        },
        ConversationEvent::MessageDelta {
            turn_id: turn_id.clone(),
            item_id: "demo-assistant".into(),
            text: "再确认报告范围。".into(),
        },
        ConversationEvent::ToolEnded {
            tool_id: "demo-reader".into(),
            status: ToolStatus::Succeeded,
            output: Some(json!("找到 3 条记录")),
        },
        ConversationEvent::MessageDone {
            turn_id,
            item_id: "demo-assistant".into(),
            role: MessageRole::Assistant,
            text: "我会先查看这周的记录，再确认报告范围。\n\n原文件会**完整保留**。".into(),
        },
        ConversationEvent::ApprovalRequested {
            request_id: "demo-approval".into(),
            tool: "读取会议记录".into(),
            input: json!({"路径": "项目资料/会议记录/本周/第一轮评审和后续事项/完整会议记录.md"}),
            options: [
                ("once", "仅允许这一次", ApprovalOptionKind::Allow),
                ("session", "本次会话内允许", ApprovalOptionKind::Allow),
                ("resource", "允许读取这一目录", ApprovalOptionKind::Allow),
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
            supports_updated_input: true,
        },
        ConversationEvent::QuestionRequested {
            request_id: "demo-question".into(),
            questions: vec![
                Question {
                    id: "scope".into(),
                    prompt: "报告写给谁？".into(),
                    multiple: false,
                    required: true,
                    allow_free_text: true,
                    options: vec![choice("team", "项目组"), choice("owner", "项目负责人")],
                },
                Question {
                    id: "sections".into(),
                    prompt: "希望保留哪些部分？".into(),
                    multiple: true,
                    required: true,
                    allow_free_text: false,
                    options: vec![choice("decision", "关键决定"), choice("todo", "后续事项")],
                },
            ],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversation_wiring_modes_restore_and_old_records_default_to_terminal() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../target")
            .join(format!("conversation-mode-test-{}", uuid::Uuid::new_v4()));
        let card = "中文/卡片";
        assert_eq!(load_mode(&root, card), ConversationMode::Terminal);
        assert_eq!(
            ConversationMode::read(&json!({"title": "旧卡片"})),
            ConversationMode::Terminal
        );
        save_mode(&root, card, ConversationMode::Conversation).unwrap();
        assert_eq!(load_mode(&root, card), ConversationMode::Conversation);
        assert_eq!(load_mode(&root, "旁边的卡片"), ConversationMode::Terminal);
        save_mode(&root, card, ConversationMode::Terminal).unwrap();
        assert_eq!(load_mode(&root, card), ConversationMode::Terminal);
        std::fs::remove_dir_all(root).unwrap();
    }
}
