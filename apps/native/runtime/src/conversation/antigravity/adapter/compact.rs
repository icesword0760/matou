//! ACP exposes compact through session/prompt. An empty session treats
//! that same spelling as ordinary text. Check the native journal before
//! sending, then attribute the checkpoint to exactly this new request.
use super::*;
use super::super::journal::{is_step, steps, tail};
use crate::antigravity_catalog::{Catalog, user_request};
use crate::protocol::{CommandSource, Discovery, OperationOutcome};
use serde_json::Value;
use std::{fs::File, io::{Read, Seek, SeekFrom}};

struct Boundary {
    file: File,
    offset: u64,
    next: u64,
    command: String,
}

fn no_history() -> AdapterError {
    failure("no_history", "No completed messages to compact", false)
}

fn unavailable() -> AdapterError {
    AdapterError::unsupported("ACP compaction not verified for this session")
}

impl Boundary {
    fn capture(mut file: File, command: String) -> Result<Self, AdapterError> {
        let (end, bytes) = tail(&mut file).ok_or_else(unavailable)?;
        let row = steps(&bytes).next().ok_or_else(no_history)?.map_err(|_| unavailable())?;
        if is_step(&row, "CHECKPOINT", "SYSTEM") { return Err(no_history()); }
        if !is_step(&row, "PLANNER_RESPONSE", "MODEL") || row["tool_calls"].as_array().is_some_and(|a| !a.is_empty()) {
            return Err(unavailable());
        }
        let next = row["step_index"].as_u64().filter(|i| *i > 0).and_then(|i| i.checked_add(1))
            .ok_or_else(unavailable)?;
        Ok(Self { file, offset: end, next, command })
    }

    fn receipt(&mut self, finished: bool) -> Option<OperationOutcome> {
        use std::io::{BufRead, BufReader};
        use OperationOutcome::*;
        // The original file handle remains at the pre-send EOF. Do not
        // match old checkpoints, a replacement file or an unrelated user.
        self.file.seek(SeekFrom::Start(self.offset)).ok()?;
        let mut rows = BufReader::new((&mut self.file).take(1024 * 1024)).split(b'\n');
        let mut index = self.next;
        let mut next = || {
            let row: Value = serde_json::from_slice(&rows.next()?.ok()?).ok()?;
            if row["step_index"].as_u64()? != index { return None; }
            index = index.checked_add(1)?;
            Some(row)
        };
        let input = next()?;
        if !is_step(&input, "USER_INPUT", "USER_EXPLICIT")
            || user_request(input["content"].as_str()?)? != self.command {
            return None;
        }
        let mut row = next()?;
        while is_step(&row, "SYSTEM_MESSAGE", "SYSTEM") { row = next()?; }
        if !is_step(&row, "CHECKPOINT", "SYSTEM") { return None; }
        if self.command == "/compact" {
            return Some(Applied);
        }
        // A checkpoint alone also contains the task text. Only a subsequent
        // planner response proves that the second step was delivered.
        Some(if finished && next().is_some_and(|r| is_step(&r, "PLANNER_RESPONSE", "MODEL")) {
            Applied
        } else {
            CompactedTaskUnknown
        })
    }
}

pub(in crate::conversation::antigravity) struct Attempt {
    id: String,
    boundary: Option<Boundary>,
    outcome: Option<OperationOutcome>,
    inspected: bool,
    announced: bool,
}

pub(in crate::conversation::antigravity) struct Marker {
    pub(in crate::conversation::antigravity) task: Option<String>,
}

impl Attempt {
    pub(in crate::conversation::antigravity) fn pending(&self) -> bool {
        self.boundary.is_some()
    }

    pub(in crate::conversation::antigravity) fn awaiting_first_chunk(&self) -> bool {
        !self.inspected && self.boundary.as_ref().is_some_and(|b| b.command.starts_with("/compact "))
    }

    // Inspect once before the first native answer/tool, and once at the
    // final receipt. Never poll the journal for every streaming token.
    pub(in crate::conversation::antigravity) fn before_answer(&mut self) -> Option<Marker> {
        if self.inspected { return None; }
        self.inspected = true;
        let boundary = self.boundary.as_mut()?;
        let task = boundary.command.strip_prefix("/compact ")?.to_owned();
        boundary.receipt(false)?;
        self.announced = true;
        Some(Marker { task: Some(task) })
    }

    pub(in crate::conversation::antigravity) fn finish(&mut self, reply: &Result<PromptResult, AdapterError>) -> Option<Marker> {
        use OperationOutcome::*;
        let mut boundary = self.boundary.take()?;
        let completed = reply.as_ref().is_ok_and(|r| r.reason == StopReason::EndTurn);
        let cancelled = reply.as_ref().is_ok_and(|r| r.reason == StopReason::Cancelled);
        let receipt = boundary.receipt(completed);
        self.outcome = receipt.or(Some(if self.announced {
            CompactedTaskUnknown
        } else if cancelled { CompactionInterrupted } else { Unknown }));
        if self.announced { return None; }
        let delivered = receipt? == Applied;
        Some(Marker { task: boundary.command.strip_prefix("/compact ").filter(|_| delivered).map(str::to_owned) })
    }
    pub(super) fn result(&self, op: &CheckedOperation) -> Option<OperationOutcome> {
        if op.op_id() == self.id { self.outcome } else { Some(OperationOutcome::Unknown) }
    }
}

impl AntigravityAdapter {
    pub(super) fn start_compaction(&mut self, op: &CheckedOperation, revision: u64, task: Option<&str>)
        -> Result<DispatchAck, AdapterError>
    {
        let s = self.session.as_ref().ok_or_else(unavailable)?;
        op.check_connection(&s.meta)?;
        if op.source() != "acp/compact" || self.permission_fact().is_none() || !s.is_opened()
            || !matches!(&*s.discovery, Discovery::Ready(items) if items.iter().any(|i|
                i.name == "compact" && i.source == CommandSource::AntigravityCompact { revision }))
        {
            return Err(unavailable());
        }
        let root = self.catalog_root.as_ref().ok_or_else(unavailable)?;
        let file = Catalog::new(root).resume_file(&self.spec.cwd, s.id()).ok_or_else(no_history)?;
        let command = task.map_or_else(|| "/compact".into(), |text| format!("/compact {text}"));
        let command = super::quote_goal(command);
        let boundary = Boundary::capture(file, command.clone())?;
        self.publish_guarded(command, Some(revision))?;
        let session = self.session.as_mut().ok_or_else(unavailable)?;
        session.prompt_pending = true;
        session.compaction = Some(Attempt {
            id: op.op_id().into(), boundary: Some(boundary), outcome: None, inspected: false, announced: false,
        });
        Ok(op.ack(true, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use serde_json::json;
    use OperationOutcome::*;

    fn step(file: &mut tempfile::NamedTempFile, index: u64, typ: &str, source: &str, body: &str) {
        writeln!(file, "{}", json!({"step_index":index,"type":typ,"source":source,"status":"DONE","content":body})).unwrap();
    }

    #[test]
    fn empty_or_already_compacted_never_sends_a_slash_prompt() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        assert!(matches!(Boundary::capture(f.reopen().unwrap(), "/compact".into()), Err(e) if e.code=="no_history"));
        step(&mut f, 3, "CHECKPOINT", "SYSTEM", "previous turn");
        assert!(matches!(Boundary::capture(f.reopen().unwrap(), "/compact".into()), Err(e) if e.code=="no_history"));
    }

    #[test]
    fn distinguish_the_new_checkpoint_and_follow_up_from_old_or_partial_receipts() {
        for (expected, sent, checkpoint, answer, result) in [
            ("/compact", "/compact", true, false, Some(Applied)),
            ("/compact", "/compact", false, true, None),
            ("/compact next", "/compact old", true, true, None),
            ("/compact next", "/compact next", true, false, Some(CompactedTaskUnknown)),
            ("/compact next", "/compact next", true, true, Some(Applied)),
        ] {
            let mut f = tempfile::NamedTempFile::new().unwrap();
            step(&mut f, 2, "CHECKPOINT", "SYSTEM", "previous turn");
            step(&mut f, 3, "PLANNER_RESPONSE", "MODEL", "OK");
            let mut boundary = Boundary::capture(f.reopen().unwrap(), expected.into()).unwrap();
            step(&mut f, 4, "USER_INPUT", "USER_EXPLICIT", &format!("<USER_REQUEST>\n{sent}\n</USER_REQUEST>"));
            step(&mut f, 5, "SYSTEM_MESSAGE", "SYSTEM", "resumed");
            if checkpoint { step(&mut f, 6, "CHECKPOINT", "SYSTEM", sent); }
            if answer { step(&mut f, if checkpoint {7} else {6}, "PLANNER_RESPONSE", "MODEL", "OK"); }
            assert_eq!(boundary.receipt(true), result);
        }
    }
}
