//! One offer per completed interactive turn. Never infer idle from elapsed time,
//! terminal text, rounded HUD percentages or a resumed conversation's first frame.
use super::*;
use antigravity_events::{Source, WorkStatus};
use std::cell::Cell;

#[derive(Clone, Copy, Default)]
enum Phase {
    #[default]
    Waiting,
    Submitted,
    Running,
    Stopped,
    Ready {
        used: u64,
        offered: bool,
    },
}

#[derive(Default)]
pub(super) struct Turn {
    phase: Cell<Phase>,
    since: Cell<Option<Instant>>,
    serial: u64,
}

impl Turn {
    pub(super) fn input(&self, command: &WorkerCommand) {
        let phase = match command {
            WorkerCommand::Write {
                bytes,
                origin: crate::session::InputOrigin::User,
                ..
            } if matches!(bytes.last(), Some(b'\r' | b'\n')) => Phase::Submitted,
            _ => Phase::Waiting,
        };
        self.since.set(Some(Instant::now()));
        self.phase.set(phase);
    }

    pub(super) fn observe(
        &mut self,
        update: &antigravity_events::Update<'_>,
        run: &antigravity_events::Run,
        live: bool,
        summary_capacity: Option<u64>,
        at: Instant,
    ) {
        if matches!(self.phase.get(), Phase::Waiting) {
            return;
        }
        let body = update.payload;
        let id = run.conversation_id();
        let mut ids = [
            "rootConversationId",
            "conversation_id",
            "conversationId",
            "session_id",
            "sessionId",
        ]
        .into_iter()
        .filter_map(|key| body.get(key));
        if self.since.get().is_none_or(|sent| at < sent)
            || id.is_none()
            || ids.clone().next().is_none()
            || !ids.all(|v| v.as_str() == id)
            || matches!(
                run.work_status(),
                WorkStatus::NeedsInput | WorkStatus::Error
            )
        {
            self.phase.set(Phase::Waiting);
            return;
        }
        let phase = match (self.phase.get(), update.source, update.event_name) {
            (Phase::Submitted, Source::Hook, Some("PreInvocation")) => Phase::Running,
            (Phase::Running, Source::Hook, Some("Stop"))
                if update.work_status == Some(WorkStatus::Idle)
                    && body.get("fullyIdle") == Some(&Value::Bool(true))
                    && body.get("continuationActive") == Some(&Value::Bool(false))
                    && body.get("terminationReason").and_then(Value::as_str)
                        == Some("NO_TOOL_CALL") =>
            {
                self.serial += 1;
                self.since.set(Some(at));
                Phase::Stopped
            }
            (Phase::Stopped | Phase::Ready { .. }, Source::Statusline, _)
                if live
                    && run.work_status() == WorkStatus::Idle
                    && body.get("agent_state").and_then(Value::as_str) == Some("idle") =>
            {
                let window = &body["context_window"];
                let tokens = window["current_usage"]["input_tokens"].as_u64();
                match (tokens, window["context_window_size"].as_u64()) {
                    (Some(used), Some(size))
                        if high_water(
                            used,
                            size.min(summary_capacity.unwrap_or(size)),
                            active_ceiling(window, size),
                        ) =>
                    {
                        match self.phase.get() {
                            Phase::Stopped => Phase::Ready {
                                used,
                                offered: false,
                            },
                            Phase::Ready { used: last, .. } if last == used => self.phase.get(),
                            _ => Phase::Waiting,
                        }
                    }
                    _ => Phase::Waiting,
                }
            }
            (phase @ (Phase::Submitted | Phase::Running), Source::Statusline, _) => phase,
            (
                Phase::Running,
                Source::Hook,
                Some("PreToolUse" | "PostToolUse" | "PostInvocation"),
            ) => Phase::Running,
            _ => Phase::Waiting,
        };
        self.phase.set(phase);
    }

    fn take(&self, ack: Option<u64>) -> Option<u64> {
        let Phase::Ready { used, offered } = self.phase.get() else {
            return None;
        };
        if offered != ack.is_some()
            || ack.is_some_and(|id| id != self.serial)
            || self.since.get()?.elapsed() > Duration::from_secs(10)
        {
            return None;
        }
        self.phase.set(if offered {
            Phase::Waiting
        } else {
            Phase::Ready {
                used,
                offered: true,
            }
        });
        Some(self.serial)
    }
}

// In agy 1.5.30 the HUD divides its own estimate by the compaction ceiling,
// not the raw model window. The previous request's usage remains authoritative.
fn active_ceiling(window: &Value, size: u64) -> u64 {
    let Some(total) = window["total_input_tokens"].as_u64().filter(|n| *n > 0) else {
        return size;
    };
    let Some(percent) = window["used_percentage"]
        .as_f64()
        .filter(|p| *p > 0. && *p < 100.)
    else {
        return size;
    };
    let ceiling = total as f64 * 100. / percent;
    if (ceiling - ceiling.round()).abs() < 0.001 && ceiling >= 16384. {
        size.min(ceiling.round() as u64)
    } else {
        size
    }
}

fn high_water(used: u64, capacity: u64, ceiling: u64) -> bool {
    used < capacity && u128::from(used) * 10 >= u128::from(capacity.min(ceiling)) * 9
}

impl ShellOwner {
    pub(crate) fn agy_auto_turn(&self, session: &str, ack: Option<u64>) -> Option<u64> {
        let shell = self.shells.get(session)?;
        let hook = shell.hook.as_ref()?;
        let agy = hook.antigravity.as_ref()?;
        if shell.retiring
            || shell.ended
            || shell.provider_startup_pending
            || agy.fork_pending
            || hook.launch_metadata["agentAutoCompaction"] != true
            || agy.run.work_status() != WorkStatus::Idle
            || agy.live_route.is_none()
        {
            return None;
        }
        let serial = agy.auto.take(ack)?;
        // FIFO barrier behind prior PTY writes. An uncertain or partial input
        // is a draft too. No replay, no clearing, no inspection of its text.
        let (reply, read) = mpsc::channel();
        self.send(session, WorkerCommand::ReadCurrentScreen { reply })
            .ok()?;
        let (_, draft) = read.recv_timeout(Duration::from_millis(80)).ok()?.ok()?;
        draft.is_none().then_some(serial)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_requires_explicit_stop_and_fresh_idle_usage() {
        let high = json!({"conversation_id":"fixture", "agent_state":"idle", "context_window":{
            "context_window_size":64000, "used_percentage":1, "current_usage":{"input_tokens":61000}
        }});
        let stop = json!({"hookEventName":"Stop","conversationId":"fixture","fullyIdle":true,
            "continuationActive":false,"terminationReason":"NO_TOOL_CALL"});
        let attempt = |stop: Value, status: Value, pending: bool| {
            let mut run = antigravity_events::Run::new(
                "run",
                AntigravityMode::Fresh,
                AntigravityPermission::Default,
            );
            let mut turn = Turn::default();
            let mut observe = |turn: &mut Turn, source, body: &Value| {
                let AntigravityOutcome::Observed(update) = run.ingest("run", source, body, 0)
                else {
                    panic!("ignored fixture")
                };
                turn.observe(&update, &run, true, None, Instant::now());
            };
            observe(&mut turn, Source::Statusline, &high);
            assert_eq!(turn.take(None), None, "startup cannot trigger");
            turn.phase.set(Phase::Submitted);
            turn.since.set(Some(Instant::now()));
            observe(
                &mut turn,
                Source::Hook,
                &json!({"hookEventName":"PreInvocation","conversationId":"fixture"}),
            );
            if pending {
                observe(
                    &mut turn,
                    Source::Statusline,
                    &json!({"conversation_id":"fixture","agent_state":"tool_use"}),
                );
            }
            observe(&mut turn, Source::Hook, &stop);
            observe(&mut turn, Source::Statusline, &status);
            turn.take(None)
        };
        assert_eq!(attempt(stop.clone(), high.clone(), false), Some(1));
        assert_eq!(attempt(stop.clone(), high.clone(), true), None);
        for (key, value) in [
            ("fullyIdle", json!(false)),
            ("continuationActive", json!(true)),
            ("terminationReason", json!("ERROR")),
            ("rootConversationId", json!("foreign")),
        ] {
            let mut invalid = stop.clone();
            invalid[key] = value;
            assert_eq!(attempt(invalid, high.clone(), false), None);
        }
        let mut large = high.clone();
        let usage = &mut large["context_window"];
        usage["context_window_size"] = json!(512000);
        usage["total_input_tokens"] = json!(14080);
        usage["used_percentage"] = json!(5.5);
        usage["current_usage"]["input_tokens"] = json!(232000);
        assert_eq!(attempt(stop.clone(), large.clone(), false), Some(1));
        large["context_window"]["current_usage"]["input_tokens"] = json!(260000);
        assert_eq!(attempt(stop.clone(), large.clone(), false), Some(1));
        large["context_window"]["current_usage"]["input_tokens"] = json!(220000);
        assert_eq!(attempt(stop.clone(), large, false), None);
        let mut percentage_only = high.clone();
        percentage_only["context_window"]["used_percentage"] = json!(99);
        percentage_only["context_window"]["current_usage"] = Value::Null;
        assert_eq!(attempt(stop, percentage_only, false), None);
    }

    #[test]
    fn agy_watermark_only_offers_once_and_expires() {
        assert!(!high_water(57599, 64000, 64000));
        assert!(high_water(57600, 64000, 64000));
        assert!(!high_water(64000, 64000, 64000));
        assert!(!high_water(0, 0, 0));
        let turn = Turn::default();
        turn.since.set(Some(Instant::now()));
        turn.phase.set(Phase::Ready {
            used: 57600,
            offered: false,
        });
        assert_eq!(turn.take(Some(0)), None);
        assert_eq!(turn.take(None), Some(0));
        assert_eq!(turn.take(None), None);
        assert_eq!(turn.take(Some(1)), None);
        assert_eq!(turn.take(Some(0)), Some(0));
        assert_eq!(turn.take(Some(0)), None);
        turn.phase.set(Phase::Ready {
            used: 57600,
            offered: true,
        });
        turn.since
            .set(Some(Instant::now() - Duration::from_secs(11)));
        assert_eq!(turn.take(Some(0)), None);
    }
}
