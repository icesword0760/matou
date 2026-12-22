use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::{Duration, Instant},
};

use anyhow::Result;
use matou_native_core::{pty::LaunchProfile, sessions::ClaudeBinding};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};

pub(crate) const IDENTITY_MISMATCH: &str = "The context returned by the AI session does not match the session being restored; try restoring again";
pub(crate) const SESSION_NOT_FOUND: &str = "provider session not found";
pub(crate) const FORK_REBUILD_FAILED: &str = "provider fork rebuild failed: ";
const REBUILD_PARENT_NOT_FOUND: &str = "fork rebuild parent session not found";
const REBUILD_CHILD_IN_USE: &str = "fork rebuild child session ID already in use";

pub(crate) fn empty_fork_parent(
    db: &Connection,
    session_id: &str,
    binding: &ClaudeBinding,
    reason: &str,
) -> Result<Option<String>> {
    let child = &binding.provider_session_id;
    if reason != SESSION_NOT_FOUND
        || !transcript_id(child)
        || !binding.metadata.is_object()
        || binding.metadata["observedUserPrompt"] == true
    {
        return Ok(None);
    }
    let parent: Option<String> = db
        .query_row(
            "SELECT fork.source_provider_session_id
         FROM session_fork_intents fork
         JOIN sessions child ON child.id = fork.session_id
         JOIN provider_bindings binding ON binding.session_id = child.id
         WHERE child.id = ? AND child.kind = 'claude-code' AND child.archived_at IS NULL
           AND fork.source_provider = 'claude-code' AND fork.state = 'succeeded'
           AND binding.id = ? AND binding.provider = child.kind AND binding.provider_session_id = ?
           AND binding.validated_at IS NOT NULL AND binding.user_exited_at IS NULL
           AND ((binding.resume_state = 'available' AND binding.invalidated_at IS NULL)
             OR (binding.resume_state = 'failed' AND binding.restore_state = 'failed'
                 AND binding.restore_error = ?))",
            params![session_id, binding.id, child, reason],
            |row| row.get(0),
        )
        .optional()?;
    Ok(parent.filter(|parent| {
        transcript_id(parent)
            && !parent.eq_ignore_ascii_case(child)
            && uuid::Uuid::parse_str(parent)
                .ok()
                .is_none_or(|parent| uuid::Uuid::parse_str(child) != Ok(parent))
    }))
}

fn transcript_id(id: &str) -> bool {
    id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

fn missing_parent(parent: &str) -> String {
    format!("No conversation found with session ID: {parent}")
}

pub(crate) fn fork_rebuild_blocker(
    projects: Option<&Path>,
    parent: &str,
    child: &str,
) -> Option<String> {
    let unverified_parent =
        || format!("Could not verify the Claude parent conversation file for session ID: {parent}");
    let Some(projects) = projects else {
        return Some(unverified_parent());
    };
    let directories = match fs::read_dir(projects) {
        Ok(directories) => directories,
        Err(error) if error.kind() == ErrorKind::NotFound => return Some(missing_parent(parent)),
        Err(_) => return Some(unverified_parent()),
    };
    let parent_file = format!("{parent}.jsonl");
    let child_file = format!("{child}.jsonl");
    let mut found_parent = false;
    for directory in directories {
        let Ok(directory) = directory else {
            return Some(unverified_parent());
        };
        let directory = directory.path();
        // An unreadable child entry still blocks rebuilding.
        match fs::symlink_metadata(directory.join(&child_file)) {
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            _ => return Some(SESSION_NOT_FOUND.into()),
        }
        match fs::metadata(directory.join(&parent_file)) {
            Ok(metadata) => found_parent |= metadata.is_file(),
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(_) => return Some(unverified_parent()),
        }
    }
    (!found_parent).then(|| missing_parent(parent))
}

static ANSI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgySetupPrompt {
    Theme,
    Terms,
    Workspace,
}

// A user's approval belongs to this local OS profile, not a project or
// provider. Only compare the notice, not terminal padding, colors or wrapping.
#[derive(serde::Deserialize, Default)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub(crate) struct AgySetupApproval {
    default_theme:bool,
    terms_sha256:Option<String>,
}
impl AgySetupApproval {
    pub(crate) fn load(home:&Path)->Self {
        let path=home.join(".config/matou/antigravity-setup.json");
        if !home.is_absolute() || !path.symlink_metadata().is_ok_and(|m|m.is_file() && m.len()<=1024){return Self::default();}
        fs::read(path).ok().and_then(|bytes|serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }
    pub(crate) fn consume(&mut self,prompt:AgySetupPrompt,tail:&str)->bool {
        use sha2::{Digest,Sha256};
        match prompt {
            AgySetupPrompt::Workspace=>false,
            AgySetupPrompt::Theme=>std::mem::take(&mut self.default_theme),
            AgySetupPrompt::Terms=>{
                let Some(expected)=self.terms_sha256.take() else {return false};
                let plain=ANSI.replace_all(tail, "");
                let normalized=plain.chars().filter(|c|c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
                let Some(start)=normalized.rfind("termsofservicedatause") else{return false};
                let Some((notice,_))=normalized[start..].rsplit_once("done") else{return false};
                let notice=notice.strip_suffix("previous").unwrap_or(notice);
                format!("{:x}",Sha256::digest(notice.as_bytes()))==expected
            }
        }
    }
}

#[test]
fn agy_setup_approval_is_local_one_shot_and_notice_specific(){
    let mut approval=AgySetupApproval{default_theme:true,terms_sha256:Some("ce9b5aa385d357f207ba51e4607d3cd09c7e44fb8fbe80fc6bd8c36a338e9930".into())};
    assert!(!approval.consume(AgySetupPrompt::Workspace,""));
    assert!(approval.consume(AgySetupPrompt::Theme,""));
    assert!(!approval.consume(AgySetupPrompt::Theme,""));
    assert!(!approval.consume(AgySetupPrompt::Terms,"Terms of Service & Data Use changed Done enter Confirm"));
    assert!(!AgySetupApproval::default().consume(AgySetupPrompt::Terms,"Terms of Service & Data Use Done enter Confirm"));
}

pub(crate) fn agy_setup_prompt(tail: &str) -> Option<AgySetupPrompt> {
    let plain = ANSI.replace_all(tail, "");
    let compact = plain.split_whitespace().collect::<String>().to_ascii_lowercase();
    if ANTIGRAVITY_WORKSPACE_TRUST_PROMPT_MARKERS.iter().all(|text| compact.contains(&text.replace(' ',""))) {
        Some(AgySetupPrompt::Workspace)
    } else if compact.split_once("termsofservice&datause")
        .is_some_and(|(_, body)| body.contains("done") && body.contains("enterconfirm"))
    {
        Some(AgySetupPrompt::Terms)
    } else if ["thoughtprocess", "[next]", "navigate", "enterconfirm"]
        .iter().all(|marker| compact.contains(marker))
    {
        Some(AgySetupPrompt::Theme)
    } else {
        None
    }
}

static MISSING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"nosession.{0,96}found|session.{0,96}notfound|noconversation.{0,96}found|invalidsession|failedtoresume").unwrap()
});
static TRUST_OPTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^| )([>❯] *)?(?:[12][.)] *)?(no, exit|yes, i trust this folder)").unwrap()
});

const CLAUDE_WORKSPACE_TRUST_PROMPT_MARKERS: &[&str] = &[
    "accessing workspace:",
    "quick safety check:",
    "claude code'll be able to read, edit, and execute files here.",
    "no, exit",
    "yes, i trust this folder",
    "enter to confirm",
];
const ANTIGRAVITY_WORKSPACE_TRUST_PROMPT_MARKERS: &[&str] = &[
    "accessing workspace:",
    "do you trust the contents of this project?",
    "antigravity cli requires permission to read, edit, and execute files here.",
    "yes, i trust this folder",
    "no, exit",
    "enter confirm",
];

pub(crate) struct ResumeMonitor {
    pub binding_id: Option<String>,
    pub expected_id: Option<String>,
    pub claude_continuation_transcript: Option<PathBuf>,
    pub permission_respawn: bool,
    pub rebuild_parent: Option<String>,
    recent: String,
    has_visible_output: bool,
    watching_failure_output: bool,
    full_prompt_handled: bool,
    trust_provider: LaunchProfile,
    trust: Option<Trust>,
    bypass_consent: Option<BypassConsent>,
}

#[derive(PartialEq, Eq)]
enum BypassConsent {
    Watching,
    Waiting,
    Submitted,
}

#[derive(Clone, Copy)]
enum Trust {
    Watching,
    Select { at: Instant, move_down: bool },
    Confirm(Instant),
}

impl ResumeMonitor {
    pub(crate) fn new(binding: &ClaudeBinding) -> Self {
        let mut monitor = Self::for_id(binding.provider_session_id.clone());
        monitor.binding_id = Some(binding.id.clone());
        monitor
    }

    pub(crate) fn for_permission_respawn(
        binding: Option<&ClaudeBinding>,
        bypass_permissions: bool,
    ) -> Self {
        let mut monitor = match binding {
            Some(binding) => Self::new(binding),
            None => Self::for_fresh_trust(LaunchProfile::ClaudeCode),
        };
        monitor.permission_respawn = true;
        monitor.bypass_consent = bypass_permissions.then_some(BypassConsent::Watching);
        monitor
    }

    pub(crate) fn for_id(expected_id: String) -> Self {
        let mut monitor = Self::for_fresh_trust(LaunchProfile::ClaudeCode);
        monitor.expected_id = Some(expected_id);
        monitor.watching_failure_output = true;
        monitor
    }

    pub(crate) fn for_fresh_trust(provider: LaunchProfile) -> Self {
        Self {
            binding_id: None,
            expected_id: None,
            claude_continuation_transcript: None,
            permission_respawn: false,
            rebuild_parent: None,
            recent: String::new(),
            has_visible_output: false,
            watching_failure_output: false,
            full_prompt_handled: false,
            trust_provider: provider,
            trust: Some(Trust::Watching),
            bypass_consent: None,
        }
    }

    pub(crate) fn tracks_restore(&self) -> bool {
        self.expected_id.is_some() || self.permission_respawn
    }

    pub(crate) fn stop_trust(&mut self) {
        self.trust = None;
    }

    pub(crate) fn fresh_permission(&self) -> bool {
        self.permission_respawn && self.expected_id.is_none()
    }

    pub(crate) fn ingest(&mut self, data: &str) -> (Option<&'static str>, Option<&'static [u8]>) {
        if !self.tracks_restore() && self.trust.is_none() {
            return (None, None);
        }
        self.recent.push_str(data);
        let keep = self
            .recent
            .ceil_char_boundary(self.recent.len().saturating_sub(16_384));
        self.recent.drain(..keep);
        let plain = ANSI.replace_all(&self.recent, |captures: &regex::Captures<'_>| {
            if captures[0].ends_with(['C', 'G']) {
                " "
            } else {
                ""
            }
        });
        let output = plain
            .split(|ch: char| ch.is_control() || ch.is_whitespace())
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        self.has_visible_output |= !output.is_empty();
        if self.watching_failure_output {
            if let Some(error) = self.failure_in(&output) {
                return (Some(error), None);
            }
            self.watching_failure_output =
                self.rebuild_parent.is_some() || output.encode_utf16().count() <= 2_000;
        }
        let has = |markers: &[&str]| markers.iter().all(|marker| output.contains(marker));
        if self.bypass_consent == Some(BypassConsent::Watching)
            && has(&[
                "warning: claude code running in bypass permissions mode",
                "no, exit",
                "yes, i accept",
                "enter to confirm",
                "esc to cancel",
            ])
        {
            self.bypass_consent = Some(BypassConsent::Waiting);
        }
        let markers = match self.trust_provider {
            LaunchProfile::Antigravity => ANTIGRAVITY_WORKSPACE_TRUST_PROMPT_MARKERS,
            _ => CLAUDE_WORKSPACE_TRUST_PROMPT_MARKERS,
        };
        let prompt = output.rsplit(markers[0]).next().unwrap_or_default();
        if matches!(self.trust, Some(Trust::Watching | Trust::Select { .. }))
            && output.contains(markers[0])
            && markers[1..].iter().all(|marker| prompt.contains(marker))
        {
            let move_down = self.trust_provider == LaunchProfile::ClaudeCode && {
                let mut selected_yes = false;
                let mut selected_no = false;
                for option in TRUST_OPTION.captures_iter(prompt) {
                    if &option[2] == "no, exit" {
                        selected_no = option.get(1).is_some();
                    } else {
                        selected_yes = option.get(1).is_some();
                    }
                }
                !selected_yes || selected_no
            };
            let at = match self.trust {
                Some(Trust::Select { at, .. }) => at,
                _ => Instant::now() + Duration::from_millis(500),
            };
            self.trust = Some(Trust::Select { at, move_down });
        }
        if self.expected_id.is_some() && !self.full_prompt_handled {
            let selection: Option<&[u8]> = if has(&[
                "resume this conversation?",
                "this conversation has been inactive for",
                "tokens long.",
                "1. resume",
                "2. start a new conversation",
                "enter to confirm",
                "esc to resume",
            ]) {
                Some(b"\r")
            } else if has(&[
                "resuming the full session will consume",
                "resume from summary",
                "resume full session as-is",
                "don't ask me again",
                "enter to confirm",
            ]) {
                Some(b"\x1b[B\r")
            } else {
                None
            };
            if selection.is_some() {
                self.full_prompt_handled = true;
                return (None, selection);
            }
        }
        (None, None)
    }

    pub(crate) fn waiting_for_bypass_consent(&self) -> bool {
        self.bypass_consent == Some(BypassConsent::Waiting)
    }

    pub(crate) fn submit_bypass_consent(&mut self) {
        self.bypass_consent = Some(BypassConsent::Submitted);
    }

    pub(crate) fn release_readiness(&mut self) {
        if self.has_visible_output {
            self.watching_failure_output = false;
        }
    }

    fn failure_in(&self, output: &str) -> Option<&'static str> {
        let id = self.expected_id.as_ref()?.to_ascii_lowercase();
        // Terminal wrapping and cursor moves can split both the error text and the ID.
        let compact: String = output.split_whitespace().collect();
        if let Some(parent) = &self.rebuild_parent {
            if compact.contains(&format!(
                "noconversationfoundwithsessionid:{}",
                parent.to_ascii_lowercase(),
            )) {
                return Some(REBUILD_PARENT_NOT_FOUND);
            }
            if compact.contains(&format!("sessionid{id}isalreadyinuse")) {
                return Some(REBUILD_CHILD_IN_USE);
            }
        }
        if id.len() == 36 && uuid::Uuid::parse_str(&id).is_ok() {
            let job = &id[..8];
            let background = format!("isrunninginthebackground({job}).");
            let stop = format!("claudestop{job}firsttoresumeithere.");
            if compact.contains(&format!("thatsession{background}"))
                || compact.match_indices(&background).any(|(at, _)| {
                    // The titled warning can add a handoff hint and an attach command.
                    let tail = &compact[at + background.len()..];
                    let end = tail.floor_char_boundary(tail.len().min(256));
                    tail[..end].replace('`', "").contains(&stop)
                })
            {
                return Some("provider session running in background");
            }
        }
        let at = compact.rfind(&id)?;
        let start = compact.floor_char_boundary(at.saturating_sub(320));
        let end = compact.ceil_char_boundary((at + id.len() + 320).min(compact.len()));
        MISSING
            .is_match(&compact[start..end])
            .then_some(SESSION_NOT_FOUND)
    }

    pub(crate) fn failure_message(&self, reason: &str) -> String {
        match reason {
            REBUILD_PARENT_NOT_FOUND => {
                missing_parent(self.rebuild_parent.as_deref().expect("rebuild parent"))
            }
            REBUILD_CHILD_IN_USE => format!(
                "Error: Session ID {} is already in use.",
                self.expected_id.as_deref().expect("rebuild child"),
            ),
            _ if self.rebuild_parent.is_some() => format!("{FORK_REBUILD_FAILED}{reason}"),
            _ => reason.to_owned(),
        }
    }

    pub(crate) fn due_input(&mut self) -> Option<&'static [u8]> {
        self.due_input_at(Instant::now())
    }

    fn due_input_at(&mut self, now: Instant) -> Option<&'static [u8]> {
        match self.trust {
            Some(Trust::Select {
                at,
                move_down: true,
            }) if at <= now => {
                self.trust = Some(Trust::Confirm(now + Duration::from_millis(150)));
                Some(b"\x1b[B")
            }
            Some(
                Trust::Select {
                    at,
                    move_down: false,
                }
                | Trust::Confirm(at),
            ) if at <= now => {
                self.stop_trust();
                Some(b"\r")
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION_ID: &str = "7ec4132a-f6f8-4b49-9f6d-4b07be37f5c2";
    const PARENT_ID: &str = "f1f4132a-f6f8-4b49-9f6d-4b07be37f5c2";
    const CLAUDE_TRUST_HEADER: &str = "Accessing workspace: /tmp/project\r\n\
        Quick safety check: Is this a project you created or one you trust?\r\n\
        Claude Code'll be able to read, edit, and execute files here.\r\n";

    #[test]
    fn empty_fork_rebuild_requires_a_confirmed_empty_claude_child_and_missing_session() -> Result<()>
    {
        let mut db = Connection::open_in_memory()?;
        matou_native_core::storage::migrate(&mut db, 1)?;
        db.execute_batch(
            "INSERT INTO workspaces (id, name, root_directory, created_at, updated_at) VALUES ('w', 'W', '/tmp', 1, 1);
             INSERT INTO execution_contexts (id, workspace_id, kind, cwd, created_at) VALUES ('e', 'w', 'plain-directory', '/tmp', 1);
             INSERT INTO tasks (id, workspace_id, execution_context_id, title, status, created_at, updated_at)
                 VALUES ('t', 'w', 'e', 'T', 'planned', 1, 1);
             INSERT INTO sessions (id, task_id, execution_context_id, kind, status, created_at, updated_at, last_activity_at)
                 VALUES ('parent', 't', 'e', 'claude-code', 'created', 1, 1, 1),
                        ('child', 't', 'e', 'claude-code', 'created', 1, 1, 1);"
        )?;
        db.execute(
            "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id, resume_state,
                       metadata_json, created_at, updated_at, validated_at)
             VALUES ('binding', 'child', 'claude-code', ?, 'available', '{}', 1, 1, 1)",
            [SESSION_ID],
        )?;
        let eligible = |reason| {
            let binding = matou_native_core::sessions::claude_binding(&db, "child")?.unwrap();
            empty_fork_parent(&db, "child", &binding, reason)
        };
        assert_eq!(eligible(SESSION_NOT_FOUND)?, None);
        db.execute(
            "INSERT INTO session_fork_intents (session_id, source_session_id, source_provider,
                       source_provider_session_id, state, created_at)
             VALUES ('child', 'parent', 'claude-code', ?, 'succeeded', 1)",
            [PARENT_ID],
        )?;
        assert_eq!(eligible(SESSION_NOT_FOUND)?.as_deref(), Some(PARENT_ID));
        assert_eq!(eligible("provider resume exited with code 1")?, None);
        for (state, parent) in [
            ("failed", PARENT_ID),
            ("starting", PARENT_ID),
            ("succeeded", SESSION_ID),
            ("succeeded", " "),
        ] {
            db.execute(
                "UPDATE session_fork_intents SET state=?, source_provider_session_id=?",
                params![state, parent],
            )?;
            assert_eq!(eligible(SESSION_NOT_FOUND)?, None, "{state} {parent}");
        }
        db.execute(
            "UPDATE session_fork_intents SET source_provider_session_id=?",
            [PARENT_ID],
        )?;
        db.execute("UPDATE provider_bindings SET metadata_json = '{\"observedUserPrompt\":true,\"lastHookEvent\":\"SessionStart\"}'", [])?;
        assert_eq!(eligible(SESSION_NOT_FOUND)?, None);
        db.execute("UPDATE provider_bindings SET metadata_json = '{}', resume_state = 'failed', restore_state = 'failed', restore_error = ?", [SESSION_NOT_FOUND])?;
        assert_eq!(eligible(SESSION_NOT_FOUND)?.as_deref(), Some(PARENT_ID));
        db.execute(
            "UPDATE provider_bindings SET restore_error = 'other failure'",
            [],
        )?;
        assert_eq!(eligible(SESSION_NOT_FOUND)?, None);
        Ok(())
    }

    #[test]
    fn fork_rebuild_reports_the_parent_error_and_child_collision_separately() {
        for message in [
            format!("No conversation found with session ID: {PARENT_ID}"),
            format!("Error: Session ID {SESSION_ID} is already in use."),
        ] {
            let mut monitor = ResumeMonitor::for_id(SESSION_ID.into());
            monitor.rebuild_parent = Some(PARENT_ID.into());
            let (reason, _) = monitor.ingest(&message);
            assert_eq!(monitor.failure_message(reason.unwrap()), message);
        }
    }

    #[test]
    fn claude_trust_respects_both_highlighted_rows_and_redraws() {
        let no = format!(
            "{CLAUDE_TRUST_HEADER}❯ 1. No, exit\r\n  2. Yes, I trust this folder\r\nEnter to confirm"
        );
        let yes = format!(
            "{CLAUDE_TRUST_HEADER}  1. No, exit\r\n\x1b[32m❯\x1b[0m 2. Yes, I trust this folder\r\nEnter to confirm"
        );
        let selection_delay = Duration::from_millis(500);
        let mut fresh = ResumeMonitor::for_fresh_trust(LaunchProfile::ClaudeCode);
        assert!(!fresh.tracks_restore());
        assert!(!fresh.fresh_permission());
        let before = Instant::now();
        fresh.ingest(&no);
        assert_eq!(
            fresh.due_input_at(before + selection_delay - Duration::from_millis(1)),
            None
        );
        let due = Instant::now() + selection_delay;
        assert_eq!(fresh.due_input_at(due), Some(b"\x1b[B".as_slice()));
        assert_eq!(fresh.due_input_at(due + Duration::from_millis(149)), None);
        assert_eq!(
            fresh.due_input_at(due + Duration::from_millis(150)),
            Some(b"\r".as_slice())
        );
        fresh.ingest(&no);
        assert_eq!(fresh.due_input_at(due + Duration::from_secs(1)), None);

        let mut fresh = ResumeMonitor::for_fresh_trust(LaunchProfile::ClaudeCode);
        fresh.ingest(&yes);
        assert_eq!(
            fresh.due_input_at(Instant::now() + selection_delay),
            Some(b"\r".as_slice())
        );

        let mut restoring = ResumeMonitor::for_id("restored-conversation".into());
        assert!(restoring.tracks_restore());
        restoring.ingest(&no);
        restoring.ingest("\r\n  1. No, exit\r\n❯ 2. Yes, I trust this folder");
        assert_eq!(
            restoring.due_input_at(Instant::now() + selection_delay),
            Some(b"\r".as_slice())
        );
    }

    #[test]
    fn antigravity_trust_confirms_directly_but_dialogue_and_completed_runs_get_no_input() {
        let prompt = "Accessing workspace: /tmp/project\r\n\
            Do you trust the contents of this project?\r\n\
            Antigravity CLI requires permission to read, edit, and execute files here.\r\n\
            > Yes, I trust this folder\r\nNo, exit\r\n↑/↓ Navigate · enter Confirm";
        let mut monitor = ResumeMonitor::for_fresh_trust(LaunchProfile::Antigravity);
        monitor.ingest("The instructions say Yes, I trust this folder.");
        assert_eq!(
            monitor.due_input_at(Instant::now() + Duration::from_secs(1)),
            None
        );
        monitor.ingest(prompt);
        assert_eq!(
            monitor.due_input_at(Instant::now() + Duration::from_millis(500)),
            Some(b"\r".as_slice())
        );

        let mut monitor = ResumeMonitor::for_fresh_trust(LaunchProfile::ClaudeCode);
        monitor.ingest("The instructions say > Yes, I trust this folder. Enter to confirm.");
        assert_eq!(
            monitor.due_input_at(Instant::now() + Duration::from_secs(1)),
            None
        );
        monitor.ingest(&format!(
            "{CLAUDE_TRUST_HEADER}> No, exit\r\nYes, I trust this folder\r\nEnter to confirm"
        ));
        monitor.stop_trust();
        assert_eq!(
            monitor.due_input_at(Instant::now() + Duration::from_secs(1)),
            None
        );
    }

    #[test]
    fn startup_failures_are_scoped_to_the_requested_conversation() {
        let id = SESSION_ID;
        let binding = ClaudeBinding {
            id: "binding".into(),
            provider_session_id: id.into(),
            metadata: serde_json::Value::Null,
            resumable: true,
            restore_state: "restoring".into(),
        };
        let mut monitor = ResumeMonitor::new(&binding);
        assert_eq!(monitor.ingest("No\x1b[5Gconver").0, None);
        assert_eq!(
            monitor
                .ingest(&format!("sation\x1b[20Gfound with session ID: {id}"))
                .0,
            Some("provider session not found")
        );

        let mut monitor = ResumeMonitor::new(&binding);
        assert_eq!(
            monitor
                .ingest("That session is running in the background (01234567).")
                .0,
            None
        );
        assert_eq!(
            monitor
                .ingest("That session is running in the background (7ec4132a).")
                .0,
            Some("provider session running in background")
        );

        let mut monitor = ResumeMonitor::new(&binding);
        monitor.ingest("Interactive prompt");
        monitor.release_readiness();
        assert_eq!(
            monitor
                .ingest(&format!("No conversation found with session ID: {id}"))
                .0,
            None
        );

        let mut monitor = ResumeMonitor::new(&binding);
        monitor.ingest("\x1b[?25l");
        monitor.release_readiness();
        assert_eq!(
            monitor
                .ingest(&format!("No conversation found with session ID: {id}"))
                .0,
            Some("provider session not found")
        );
    }

    #[test]
    fn missing_session_is_recognized_with_a_wrapped_uuid() {
        for reason in [
            "No session found",
            "Session not found",
            "No conversation found",
            "Invalid session",
            "Failed to resume",
        ] {
            let mut monitor = ResumeMonitor::for_id(SESSION_ID.into());
            assert_eq!(
                monitor.ingest(&format!("{reason}: {SESSION_ID}")).0,
                Some("provider session not found"),
                "{reason}"
            );
        }
        for separator in ["\n", "\x1b[2G"] {
            for at in 1..SESSION_ID.len() {
                let (left, right) = SESSION_ID.split_at(at);
                let mut monitor = ResumeMonitor::for_id(SESSION_ID.to_ascii_uppercase());
                let output = format!(
                    "No conver{separator}sation found with session ID: {left}{separator}{right}"
                );
                assert_eq!(
                    monitor.ingest(&output).0,
                    Some("provider session not found"),
                    "ID split at {at} by {separator:?}"
                );
            }
        }

        for output in [
            "No conver\nsation found with session ID: 7ec4132a-f6f8-4b49-9\x1b[2Gf6d-4b07be37f5c3"
                .into(),
            format!("Session ID: {SESSION_ID}"),
            format!("No conversation found {} {SESSION_ID}", "界".repeat(330)),
        ] {
            let mut monitor = ResumeMonitor::for_id(SESSION_ID.into());
            assert_eq!(monitor.ingest(&output).0, None, "{output:?}");
        }
    }

    #[test]
    fn background_session_is_recognized_with_wrapped_output() {
        let background = "That session is running in the background (7ec4132a).";
        for separator in ["\n", "\x1b[2G"] {
            for at in 1..background.len() {
                let (left, right) = background.split_at(at);
                let mut monitor = ResumeMonitor::for_id(SESSION_ID.into());
                assert_eq!(
                    monitor.ingest(&format!("{left}{separator}{right}")).0,
                    Some("provider session running in background"),
                    "Background message split at {at} by {separator:?}"
                );
            }
        }

        for output in [
            "That session is running in the back\nground (7ec4\x1b[2G132b).",
            "That session is running in the back\nground (7ec4\x1b[2G132aff).",
        ] {
            let mut monitor = ResumeMonitor::for_id(SESSION_ID.into());
            assert_eq!(monitor.ingest(output).0, None, "{output:?}");
        }

        let mut monitor = ResumeMonitor::for_id("7ec4132a-not-a-uuid".into());
        assert_eq!(monitor.ingest(background).0, None);
    }

    #[test]
    fn titled_background_session_requires_the_matching_stop_instruction() {
        for output in [
            "My project is running in the background (7EC4132A). Claude stop 7ec4132a first to resume it here.",
            "\"My project\" is running in the background (7ec4132a). \
             Run claude attach 7ec4132a to open it, or claude stop 7ec4132a first to resume it here.",
            "\"My project\" is running in the background (7ec4132a). \
             Run `claude attach 7ec4132a` to open it, or `claude stop 7ec4132a` first to resume it here.",
        ] {
            assert_eq!(
                ResumeMonitor::for_id(SESSION_ID.into()).ingest(output).0,
                Some("provider session running in background"),
                "{output:?}",
            );
            for separator in ["\n", "\x1b[2G"] {
                for at in 1..output.len() {
                    let (before, after) = output.split_at(at);
                    let mut monitor = ResumeMonitor::for_id(SESSION_ID.into());
                    assert_eq!(
                        monitor.ingest(&format!("{before}{separator}{after}")).0,
                        Some("provider session running in background"),
                        "custom title split at {at} by {separator:?}: {output}",
                    );
                }
            }
        }
        let handoff = format!(
            "\"My project\" is running in the background (7ec4132a). {}. \
             Run `claude attach 7ec4132a` to open it, or `claude stop 7ec4132a` first to resume it here.",
            "x".repeat(159),
        );
        assert_eq!(
            ResumeMonitor::for_id(SESSION_ID.into()).ingest(&handoff).0,
            Some("provider session running in background"),
        );

        let distant_stop = format!(
            "My project is running in the background (7ec4132a). {}. Claude stop 7ec4132a first to resume it here.",
            "界".repeat(90),
        );
        for unrelated in [
            "My project is running in the background (7ec4132a).",
            "My project is running in the background (7ec4132b). Claude stop 7ec4132b first to resume it here.",
            "My project is running in the background (7ec4132a). Claude stop 7ec4132b first to resume it here.",
            &distant_stop,
        ] {
            assert_eq!(
                ResumeMonitor::for_id(SESSION_ID.into()).ingest(unrelated).0,
                None
            );
        }
    }

    #[test]
    fn recorded_32_column_claude_error_is_recognized_on_arrival() {
        // PTY reads from cli-fgw0b807/lost-resume-32cols.tty and its .reads.json.
        // Only the UUID bytes were replaced.
        let chunks = [
            "\x1b7\x1b[r\x1b8\x1b[?25h",
            "\x1b[38;5;211mNo\x1b[4Gconversation\x1b[17Gfound\x1b[23Gwith\x1b[39m\r\r\n\
             \x1b[38;5;211msession\x1b[9GID:\x1b[13G7ec4132a-f6f8-4b49-9\x1b[39m\r\r\n\
             \x1b[38;5;211mf6d-4b07be37f5c2\x1b[39m\r\r\n",
            "\x1b[?25h",
            "\x1b(B\x0f\x1b[?1016l\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[>4m\x1b[?1004l\
             \x1b[?2031l\x1b[?2004l\x1b[?7h\x1b[<u\x1b[?25h\x1b7\x1b[r\x1b8",
            "\x1b[?25h",
            "\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l",
            "\x1b(B\x0f\x1b[?1016l\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[>4m\x1b[?1004l\
             \x1b[?2031l\x1b[?2004l\x1b[?7h\x1b[<u\x1b[?25h\x1b7\x1b[r\x1b8\x1b]0;\x07",
            "\x1b[?25h",
        ];
        let mut monitor = ResumeMonitor::for_id(SESSION_ID.into());
        let first_error = chunks
            .iter()
            .enumerate()
            .find_map(|(index, chunk)| monitor.ingest(chunk).0.map(|error| (index + 1, error)));
        assert_eq!(first_error, Some((2, "provider session not found")));
    }
}

#[test]
fn agy_setup_requires_a_complete_workspace_confirmation() {
    let prompt=ANTIGRAVITY_WORKSPACE_TRUST_PROMPT_MARKERS.join("\n");
    assert_eq!(agy_setup_prompt(&prompt),Some(AgySetupPrompt::Workspace));
    assert_eq!(agy_setup_prompt("Yes, I trust this folder\nenter Confirm"),None);
}
