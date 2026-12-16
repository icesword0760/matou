//! The CLI returns /usage as a transient, unnumbered message, not part
//! of the transcript. Only typed counters leave the adapter.
use super::{AdapterError, PromptResult, StopReason};
use crate::protocol::{OperationOutcome, SessionUsage};
use agent_client_protocol::v1::schema::ContentBlock;

pub(in crate::conversation::antigravity) struct Query {
    id: String,
    state: State,
}

#[derive(Clone, Copy)]
enum State {
    Queued,
    Started,
    Received(Option<SessionUsage>),
    Finished(OperationOutcome),
}

impl Query {
    pub(in crate::conversation::antigravity) fn new(id: &str) -> Self {
        Self { id: id.into(), state: State::Queued }
    }

    pub(in crate::conversation::antigravity) fn pending(&self) -> bool {
        !matches!(self.state, State::Finished(_))
    }

    pub(in crate::conversation::antigravity) fn begin(&mut self, text: &str) {
        self.state = if matches!(self.state, State::Queued) && text == "/usage" {
            State::Started
        } else {
            State::Received(None)
        };
    }

    pub(in crate::conversation::antigravity) fn chunk(&mut self, block: &ContentBlock) {
        self.state = State::Received(match (self.state, block) {
            (State::Started, ContentBlock::Text(t)) => counters(&t.text),
            _ => None,
        });
    }

    pub(in crate::conversation::antigravity) fn finish(&mut self, result: &Result<PromptResult, AdapterError>) {
        self.state = State::Finished(match (self.state, result) {
            (State::Received(Some(usage)), Ok(r)) if r.reason == StopReason::EndTurn && r.usage.is_none() =>
                OperationOutcome::Usage(usage),
            _ => OperationOutcome::Rejected,
        });
    }

    pub(super) fn result(&self, id: &str) -> Option<OperationOutcome> {
        if self.id != id { return Some(OperationOutcome::Unknown); }
        if let State::Finished(outcome) = self.state { Some(outcome) } else { None }
    }
}

fn counters(text: &str) -> Option<SessionUsage> {
    fn number(s: &str) -> Option<u64> {
        if !s.bytes().all(|c| c.is_ascii_digit()) { return None; }
        s.parse().ok()
    }
    if text.len() > 8192 { return None; }
    let mut lines = text.lines();
    if lines.next()? != "### Session" { return None; }
    let mut line = lines.next()?;
    let context = if let Some(row) = line.strip_prefix("- Context: ") {
        let (used, rest) = row.split_once(" / ")?;
        let (capacity, percentage) = rest.strip_suffix("%)")?.split_once(" tokens (")?;
        let (used, capacity) = (number(used)?, number(capacity)?);
        if capacity == 0 || used > capacity || number(percentage)? > 100 { return None; }
        line = lines.next()?;
        Some((used, capacity))
    } else {
        None
    };
    let tokens = number(line.strip_prefix("- Total tokens: ")?)?;
    // Quota details may refer to the account. Never retain or display them.
    (lines.next()? == "" && lines.next()? == "### Quota").then_some(SessionUsage { context, tokens })
}
