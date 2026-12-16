//! Evidence from the native session. ACP reports some final errors as replies
//! and sends no retry notification during a connection failure.
use crate::antigravity_catalog::user_request;
use serde_json::Value;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    time::{Duration, Instant},
};

pub(super) fn is_step(row: &Value, kind: &str, source: &str) -> bool {
    row["type"] == kind && row["source"] == source && row["status"] == "DONE"
}

pub(super) fn tail(file: &mut File) -> Option<(u64, Vec<u8>)> {
    let end = file.seek(SeekFrom::End(0)).ok()?;
    let start = end.saturating_sub(512 * 1024);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(end - start).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 == end - start && (end == 0 || bytes.ends_with(b"\n")))
        .then_some((end, bytes))
}

pub(super) fn steps(bytes: &[u8]) -> impl Iterator<Item = serde_json::Result<Value>> + '_ {
    bytes
        .rsplit(|c| *c == b'\n')
        .filter(|row| !row.is_empty())
        .map(serde_json::from_slice)
}

// Walk backwards to this prompt, never through another reply, tool or user.
// Multiple retries may be separated by native metadata. Keep their contents
// private, including endpoint, request and account diagnostics.
fn from_prompt(
    rows: impl Iterator<Item = serde_json::Result<Value>>,
    mut step: u64,
    prompt: &str,
    started: u64,
) -> bool {
    for item in rows {
        let Ok(input) = item else { return false };
        let Some(index) = step.checked_sub(1) else {
            return false;
        };
        if input["step_index"] != index {
            return false;
        }
        step = index;
        if is_step(&input, "SYSTEM_MESSAGE", "SYSTEM")
            || is_step(&input, "CHECKPOINT", "SYSTEM")
            || is_step(&input, "ERROR_MESSAGE", "SYSTEM")
        {
            continue;
        }
        return is_step(&input, "USER_INPUT", "USER_EXPLICIT")
            && crate::conversation::history::journal_time_ms(&input["created_at"])
                .is_some_and(|ms| ms / 1000 >= started)
            && input["content"].as_str().and_then(user_request) == Some(prompt);
    }
    false
}

pub(super) fn confirms_reply(
    mut file: File,
    id: Option<&str>,
    text: &str,
    prompt: &str,
    started: u64,
) -> bool {
    let Some((_, bytes)) = tail(&mut file) else {
        return false;
    };
    let mut rows = steps(&bytes);
    let Some(Ok(row)) = rows.next() else {
        return false;
    };
    let Some(step) = row["step_index"].as_u64() else {
        return false;
    };
    if !is_step(&row, "PLANNER_RESPONSE", "MODEL") || row["content"] != text {
        return false;
    }
    // 1.5.27 omits messageId. Match the current prompt instead.
    match id {
        Some(id) => id == format!("step-{step}"),
        None => from_prompt(rows, step, prompt, started),
    }
}

fn retrying(bytes: &[u8], prompt: &str, started: u64) -> bool {
    let mut rows = steps(bytes);
    let Some(Ok(row)) = rows.next() else {
        return false;
    };
    let Some(step) = row["step_index"].as_u64() else {
        return false;
    };
    is_step(&row, "ERROR_MESSAGE", "SYSTEM")
        && row["error"]
            .as_str()
            .and_then(|s| s.strip_prefix("API error (attempt "))
            .and_then(|s| s.split_once("): "))
            .and_then(|(n, _)| n.parse::<u32>().ok())
            .is_some_and(|attempt| attempt >= 2)
        && from_prompt(rows, step, prompt, started)
}

// Only before the first response. Never scan the catalog per poll or keep
// re-reading an unchanged journal. A missing receipt is not a retry.
pub(super) struct RetryWatch {
    next: Instant,
    file: Option<File>,
    last_size: u64,
}

impl RetryWatch {
    const INTERVAL: Duration = Duration::from_secs(4);

    pub(super) fn new() -> Self {
        Self {
            next: Instant::now() + Self::INTERVAL,
            file: None,
            last_size: 0,
        }
    }

    pub(super) fn check(
        &mut self,
        now: Instant,
        journal: impl FnOnce() -> Option<File>,
        prompt: &str,
        started: u64,
    ) -> Option<bool> {
        if now < self.next {
            return Some(false);
        }
        self.next = now + Self::INTERVAL;
        if self.file.is_none() {
            self.file = Some(journal()?);
        }
        let file = self.file.as_mut()?;
        if file.metadata().ok()?.len() == self.last_size {
            return Some(false);
        }
        let Some((size, bytes)) = tail(file) else {
            return Some(false);
        };
        self.last_size = size;
        Some(retrying(&bytes, prompt, started))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    #[test]
    fn retry_requires_repeated_native_attempts_for_this_unanswered_prompt() {
        let mut file = tempfile::tempfile().unwrap();
        let input = json!({"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE",
            "step_index":7,"created_at":1780000000000_u64,"content":"<USER_REQUEST>\nhello\n</USER_REQUEST>"});
        let error = |n| {
            json!({"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE",
            "step_index":7+n,"error":format!("API error (attempt {n}): private information")})
        };
        writeln!(file, "{input}").unwrap();
        writeln!(file, "{}", error(1)).unwrap();
        let mut watch = RetryWatch::new();
        let start = 1780000000;
        let now = Instant::now();
        let idle = || panic!("should not reopen the catalog");
        assert_eq!(watch.check(now, idle, "hello", start), Some(false));
        let mut tick = now + RetryWatch::INTERVAL;
        assert_eq!(
            watch.check(tick, || file.try_clone().ok(), "hello", start),
            Some(false)
        );
        writeln!(file, "{}", error(2)).unwrap();
        tick += RetryWatch::INTERVAL;
        assert_eq!(watch.check(tick, idle, "hello", start), Some(true));
        let (_, bytes) = tail(&mut file).unwrap();
        assert!(!retrying(&bytes, "unrelated", start));
        assert!(!retrying(&bytes, "hello", start + 1));
        let reply = json!({"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE",
            "step_index":10,"content":"OK"});
        writeln!(file, "{reply}").unwrap();
        assert!(!retrying(&tail(&mut file).unwrap().1, "hello", start));
        assert!(confirms_reply(file, None, "OK", "hello", start));
    }
}
