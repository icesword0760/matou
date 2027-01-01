use super::*;
use crate::session::InputMode::{self, Append, Replace};
use matou_native_core::startup::{self, BootstrapResult};
use std::time::{Duration, Instant};

use conversation::ProviderId::{self, Antigravity, Claude, Codex, Dsh};

fn poll(card: &mut ConversationCard) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(card.state, EngineState::Ready { .. }) || card.pending.is_some() {
        assert!(Instant::now() < deadline, "worker did not settle");
        card.poll_events(false, 64);
        std::thread::sleep(Duration::from_millis(2));
    }
}

// Dropping the owner can leave its worker winding down while the next case starts.
fn fixture_id(label: &str) -> String {
    format!("{label}-{}", Uuid::new_v4())
}

pub(super) fn fixture(root: &Path, id: &str, provider: ProviderId) -> Result<ShellOwner> {
    let BootstrapResult::Writable {
        connection,
        ownership,
        ..
    } = startup::open(root, &Uuid::new_v4().to_string())?
    else {
        anyhow::bail!("expected writable test store");
    };
    let mut owner = ShellOwner::new(connection, ownership, || Uuid::new_v4().to_string())?;
    owner.conversation_fixtures = true;
    let record = ConversationModeRecord {
        conversation_mode: ConversationMode::Conversation,
        ..Default::default()
    };
    record.save(root, id)?;
    let mut card = ConversationCard::local_fixture(
        StoredSession {
            id: id.into(),
            task_id: "task".into(),
            execution_context_id: "context".into(),
            kind: "shell".into(),
            status: "running".into(),
            title: "Submit".into(),
            title_source: None,
            provider_title: None,
            cwd: root.to_string_lossy().into_owned(),
            created_at: 1,
            updated_at: 1,
            last_activity_at: 1,
            archived_at: None,
            version: 1,
        },
        root.join("history"),
        &record,
        Some(conversation::fake::FakeAdapter::scripted(vec![])),
    )?;
    // The shell fixture starts a Codex worker. Use a matching scripted
    // worker for each other profile without introducing demo approvals.
    if provider != Codex {
        card.worker.shutdown()?;
        card.spec.provider = provider;
        let fake = conversation::fake::FakeAdapter::scripted(vec![]);
        card.demo_calls = fake.calls();
        (card.worker, card.events) =
            conversation::ConversationWorker::spawn(id.into(), provider, Box::new(fake));
        card.worker
            .send_command(ConversationWorkerCommand::Start(card.spec.clone()))?;
    }
    poll(&mut card);
    assert!(card.ready_identity_matches(id, None));
    owner.conversation_cards.insert(id.into(), card);
    Ok(owner)
}

fn cross(text: &str, mode: InputMode, submit: bool) -> CrossCardSend {
    CrossCardSend {
        text: text.into(),
        mode,
        submit,
        generation: None,
        draft_version: None,
    }
}

fn desktop(owner: &mut ShellOwner, root: &Path, id: &str) -> Result<Vec<ConversationUpdate>> {
    let draft = &owner.conversation_cards[id].draft;
    owner.apply_conversation_action(
        root,
        id,
        ConversationAction::SubmitDraft {
            operation: None,
            generation: draft.generation.clone(),
            version: draft.version,
        },
    )
}

#[test]
fn rejected_draft_can_be_corrected_and_sent_once() -> Result<()> {
    for provider in [Codex, Claude, Dsh, Antigravity] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let id: &str = &fixture_id("submit-desktop");
        let mut owner = fixture(root, id, provider)?;
        for text in [
            "/compact",
            "/unknown",
            "/unknown/",
            "说明\r/compact/permission",
            "@file",
            "$review",
        ] {
            if text == "$review" && provider != Codex {
                continue;
            }
            edit(&mut owner, root, id, text)?;
            let updates = desktop(&mut owner, root, id)?;
            let card = &owner.conversation_cards[id];
            let expected = match text {
                "/compact" | "/unknown" | "$review" => "COMPOSER_COMMAND_UNAVAILABLE",
                _ => "COMPOSER_INPUT_REJECTED",
            };
            assert!(
                matches!(updates.as_slice(), [ConversationUpdate::Error { code, .. }]
                if code == expected),
                "{text}"
            );
            assert!(card.pending.is_none() && !card.submitted);
            assert_eq!(card.draft.text, text);
        }
        let body = "/project/src\n/usr/bin\na@b.test\n```\n/compact\n```";
        let card = owner.conversation_cards.get_mut(id).unwrap();
        assert!(card.demo_calls.lock().unwrap().sent.is_empty());
        card.set_draft(body.into());
        assert!(desktop(&mut owner, root, id)?.is_empty());
        let card = owner.conversation_cards.get_mut(id).unwrap();
        card.set_draft("new".into());
        poll(card);
        assert_eq!(card.draft.text, "new");
        let calls = card.demo_calls.lock().unwrap();
        assert_eq!(calls.sent.len(), 1);
        assert_eq!(calls.sent[0].text, body);
    }
    Ok(())
}

#[test]
fn append_cannot_disguise_a_command_even_after_staging() -> Result<()> {
    for provider in [Codex, Claude, Dsh, Antigravity] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let id: &str = &fixture_id("submit-cross");
        let mut owner = fixture(root, id, provider)?;
        for (original, tail) in [
            ("/com", "pact"),
            ("说明\n/compact", "/permission"),
            ("说明\r/alias", "/other"),
        ] {
            edit(&mut owner, root, id, original)?;
            let err = owner
                .conversation_cross_send(root, id, "try".into(), cross(tail, Append, true))
                .unwrap_err();
            let expected = if original == "/com" {
                "COMPOSER_COMMAND_UNAVAILABLE"
            } else {
                "COMPOSER_INPUT_REJECTED"
            };
            assert_eq!(err.0, expected);
            let card = &owner.conversation_cards[id];
            assert_eq!(card.draft.text, original);
            assert!(card.pending.is_none());
            let staged = owner.conversation_cross_send(
                root,
                id,
                original.into(),
                cross(tail, Append, false),
            )?;
            assert_eq!(staged.unwrap().status, DeliveryStatus::Staged);
            assert!(matches!(desktop(&mut owner, root, id)?.as_slice(),
                [ConversationUpdate::Error { code, .. }] if code == expected));
            assert_eq!(
                owner.conversation_cards[id].draft.text,
                format!("{original}{tail}")
            );
        }
        let before = owner.conversation_cards[id].draft.clone();
        let fault = owner
            .conversation_cross_send(
                root,
                id,
                "replace".into(),
                cross("/permission", Replace, true),
            )
            .unwrap_err();
        assert_eq!(fault.0, "COMPOSER_COMMAND_UNAVAILABLE");
        assert_eq!(owner.conversation_cards[id].draft.text, before.text);
        assert_eq!(owner.conversation_cards[id].draft.version, before.version);
        assert!(
            owner.conversation_cards[id]
                .demo_calls
                .lock()
                .unwrap()
                .sent
                .is_empty()
        );
        let send = |owner: &mut ShellOwner| {
            owner.conversation_cross_send(
                root,
                id,
                "replace".into(),
                cross("ordinary", Replace, true),
            )
        };
        assert!(send(&mut owner)?.is_none());
        assert!(send(&mut owner)?.is_none());
        poll(owner.conversation_cards.get_mut(id).unwrap());
        assert_eq!(send(&mut owner)?.unwrap().status, DeliveryStatus::Delivered);
        let card = &owner.conversation_cards[id];
        assert!(card.draft.text.is_empty());
        let calls = card.demo_calls.lock().unwrap();
        assert_eq!(calls.sent.len(), 1);
        assert_eq!(calls.sent[0].text, "ordinary");
    }
    Ok(())
}

use crate::protocol::DraftEdit;

fn edit(owner: &mut ShellOwner, root: &Path, id: &str, text: &str) -> Result<()> {
    let end = owner.conversation_cards[id].draft.text.len();
    replace_ranges(owner, root, id, &[(0..end, text)])
}

fn replace_ranges(
    owner: &mut ShellOwner,
    root: &Path,
    id: &str,
    steps: &[(std::ops::Range<usize>, &str)],
) -> Result<()> {
    let draft = &owner.conversation_cards[id].draft;
    let mut text = draft.text.clone();
    let mut edits = Vec::new();
    for (range, value) in steps {
        text.replace_range(range.clone(), value);
        edits.push(DraftEdit::Replace {
            start: range.start,
            end: range.end,
            insert: value.len(),
            group: draft.version + 1,
            grouped: false,
        });
    }
    let updates = owner.apply_conversation_action(
        root,
        id,
        ConversationAction::EditDraft {
            view: Default::default(),
            request_id: None,
            generation: draft.generation.clone(),
            version: draft.version,
            text: text.clone(),
            composing: false,
            edits: Some(edits),
        },
    )?;
    assert!(
        matches!(updates.as_slice(), [ConversationUpdate::DraftEdited {
        accepted: true, draft, ..
    }] if draft.text == text)
    );
    Ok(())
}

// Explicitly select everything after and before a known untouched range.
fn around(
    owner: &mut ShellOwner,
    root: &Path,
    id: &str,
    keep: std::ops::Range<usize>,
    before: &str,
    after: &str,
) -> Result<()> {
    let end = owner.conversation_cards[id].draft.text.len();
    let mut steps = vec![];
    if keep.end != end || !after.is_empty() {
        steps.push((keep.end..end, after));
    }
    if keep.start != 0 || !before.is_empty() {
        steps.push((0..keep.start, before));
    }
    replace_ranges(owner, root, id, &steps)
}

fn legacy_edit(owner: &mut ShellOwner, root: &Path, id: &str, text: &str) -> Result<()> {
    let draft = &owner.conversation_cards[id].draft;
    let updates = owner.apply_conversation_action(
        root,
        id,
        ConversationAction::EditDraft {
            view: Default::default(),
            request_id: None,
            edits: None,
            generation: draft.generation.clone(),
            version: draft.version,
            text: text.into(),
            composing: false,
        },
    )?;
    assert!(
        matches!(updates.as_slice(), [ConversationUpdate::DraftEdited {
        accepted: true, draft, ..
    }] if draft.text == text)
    );
    Ok(())
}

fn assert_unsent(owner: &ShellOwner, id: &str, before: &ConversationDraft) {
    let card = &owner.conversation_cards[id];
    assert_eq!(card.draft.text, before.text);
    assert_eq!(card.draft.version, before.version);
    assert_eq!(card.draft.generation, before.generation);
    assert!(card.pending.is_none() && !card.submitted);
    assert!(card.demo_calls.lock().unwrap().sent.is_empty());
}

fn reject_both(
    owner: &mut ShellOwner,
    root: &Path,
    id: &str,
    request: CrossCardSend,
) -> Result<()> {
    let before = owner.conversation_cards[id].draft.clone();
    let updates = desktop(owner, root, id)?;
    assert!(
        matches!(updates.as_slice(), [ConversationUpdate::Error { code, .. }]
        if code == "COMPOSER_INPUT_REJECTED"),
        "desktop: {}",
        before.text
    );
    assert_unsent(owner, id, &before);
    let fault = owner
        .conversation_cross_send(root, id, "blocked".into(), request)
        .unwrap_err();
    assert_eq!(fault.0, "COMPOSER_INPUT_REJECTED");
    assert_unsent(owner, id, &before);
    Ok(())
}

fn assert_sent(owner: &mut ShellOwner, id: &str, expected: &str) {
    let card = owner.conversation_cards.get_mut(id).unwrap();
    poll(card);
    assert!(card.draft.text.is_empty());
    let calls = card.demo_calls.lock().unwrap();
    assert_eq!(calls.sent.len(), 1);
    assert_eq!(calls.sent[0].text, expected);
}

#[test]
fn edit_preserves_unchanged_spliced_words_until_rewritten() -> Result<()> {
    for provider in [Codex, Claude, Dsh, Antigravity] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let id: &str = &fixture_id("edit-splice");
        let mut owner = fixture(root, id, provider)?;
        edit(&mut owner, root, id, "原稿\n/alias")?;
        for tail in ["/other", " 下文"] {
            let staged =
                owner.conversation_cross_send(root, id, tail.into(), cross(tail, Append, false))?;
            assert_eq!(staged.unwrap().status, DeliveryStatus::Staged);
        }
        for (prior, before, after) in [
            ("原稿\n", "原稿\n", " 下文 请看"),
            ("原稿\n", "改过的前文\n", " 下文 请看"),
            ("改过的前文\n", "标题\r\n", "\n新的尾文"),
        ] {
            let start = prior.len();
            around(
                &mut owner,
                root,
                id,
                start..start + "/alias/other".len(),
                before,
                after,
            )?;
            reject_both(&mut owner, root, id, cross(" 更多", Append, true))?;
        }
        let corrected = "标题\r\n/project/src\n新的尾文";
        edit(&mut owner, root, id, corrected)?;
        assert!(desktop(&mut owner, root, id)?.is_empty());
        assert_sent(&mut owner, id, corrected);
    }
    Ok(())
}

#[test]
fn codex_stop_prefix_is_not_a_custom_path() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let id = "stop-prefix";
    let mut owner = fixture(root, id, Codex)?;
    for text in ["/stop/permission", "说明\r\n/stop/permission"] {
        edit(&mut owner, root, id, text)?;
        reject_both(&mut owner, root, id, cross(text, Replace, true))?;
    }
    let path = "/stopwatch/src";
    owner.conversation_cross_send(root, id, "correct".into(), cross(path, Replace, true))?;
    assert_sent(&mut owner, id, path);
    Ok(())
}

#[test]
fn closed_comments_preserve_code_but_not_external_commands_or_references() -> Result<()> {
    for provider in [Codex, Claude, Dsh, Antigravity] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let id: &str = &fixture_id("code-comments");
        let mut owner = fixture(root, id, provider)?;
        let code = "/* comment */\nlet n = 1;\n/* comment */\r\n/* a\n * b\n */";
        edit(&mut owner, root, id, code)?;
        assert!(desktop(&mut owner, root, id)?.is_empty());
        assert_sent(&mut owner, id, code);
        drop(owner);

        // A second card needs a fresh store and history, not a resume.
        let cross_dir = tempfile::tempdir()?;
        let root = cross_dir.path();
        let id: &str = &fixture_id("cross-comments");
        let mut owner = fixture(root, id, provider)?;
        for text in [
            "/* comment */ /compact",
            "/* text */@file",
            "/* x */\n/unknown",
            "@file /* x */",
            "/* x\n */ /* y *//permission",
            "/* unfinished",
        ] {
            edit(&mut owner, root, id, text)?;
            reject_both(&mut owner, root, id, cross(text, Replace, true))?;
        }
        owner.conversation_cross_send(root, id, "code".into(), cross(code, Replace, true))?;
        assert_sent(&mut owner, id, code);
    }
    Ok(())
}

#[test]
fn removing_the_spliced_word_releases_its_source() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let id = "removed-splice";
    let mut owner = fixture(root, id, Codex)?;
    edit(&mut owner, root, id, "/alias")?;
    owner.conversation_cross_send(root, id, "stage".into(), cross("/other", Append, false))?;
    replace_ranges(&mut owner, root, id, &[(12..12, " 请看")])?;
    reject_both(&mut owner, root, id, cross(" 更多", Append, true))?;
    edit(&mut owner, root, id, "请看")?;
    edit(&mut owner, root, id, "/alias/other")?;
    owner.conversation_cross_send(root, id, "ok".into(), cross(" 请看", Append, true))?;
    assert_sent(&mut owner, id, "/alias/other 请看");
    Ok(())
}

fn stage_parts(owner: &mut ShellOwner, root: &Path, id: &str, parts: &[&str]) -> Result<()> {
    edit(owner, root, id, parts[0])?;
    for (i, tail) in parts[1..].iter().enumerate() {
        let receipt = owner.conversation_cross_send(
            root,
            id,
            format!("part-{i}"),
            cross(tail, Append, false),
        )?;
        assert_eq!(receipt.unwrap().status, DeliveryStatus::Staged);
    }
    Ok(())
}

#[test]
fn editing_tail_keeps_internal_splits_after_a_comment() -> Result<()> {
    for provider in [Codex, Claude, Dsh, Antigravity] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let id: &str = &fixture_id("tail-splits");
        let mut owner = fixture(root, id, provider)?;
        stage_parts(&mut owner, root, id, &["/*x*/", "/alias", "/other"])?;
        reject_both(&mut owner, root, id, cross(" more", Append, true))?;
        replace_ranges(&mut owner, root, id, &[(17..17, " 请看")])?;
        reject_both(&mut owner, root, id, cross(" more", Append, true))?;

        let mut full = "/*x*//alias/other 请看 ".to_owned();
        full.push_str(&"a".repeat(MAX_CONVERSATION_DRAFT - full.len()));
        let start = "/*x*//alias/other 请看".len();
        replace_ranges(&mut owner, root, id, &[(start..start, &full[start..])])?;
        reject_both(&mut owner, root, id, cross("", Append, true))?;
        let err =
            owner.conversation_cross_send(root, id, "overflow".into(), cross("x", Append, true));
        assert_eq!(err.unwrap_err().0, "INVALID_REQUEST");
        assert_eq!(owner.conversation_cards[id].draft.text, full);
    }
    Ok(())
}

#[test]
fn editing_comment_preserves_following_splice() -> Result<()> {
    for provider in [Codex, Claude, Dsh, Antigravity] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let id: &str = &fixture_id("comment-splits");
        let mut owner = fixture(root, id, provider)?;
        stage_parts(&mut owner, root, id, &["/*x*//alias", "/other"])?;
        reject_both(&mut owner, root, id, cross(" more", Append, true))?;
        for (prior, before, after) in [
            ("/*x*/", "/*y*/", ""),
            ("/*y*/", "/*字*/", ""),
            ("/*字*/", "前文\r\n/*学*/", "\n尾文"),
            ("前文\r\n/*学*/", "新增前文\r\n/*改过了*/", "\n新的尾文"),
        ] {
            let start = prior.len();
            around(
                &mut owner,
                root,
                id,
                start..start + "/alias/other".len(),
                before,
                after,
            )?;
            reject_both(&mut owner, root, id, cross(" more", Append, true))?;
        }
        let corrected = "新增前文\r\n/*改过了*//project/src\n新的尾文";
        edit(&mut owner, root, id, corrected)?;
        assert!(desktop(&mut owner, root, id)?.is_empty());
        assert_sent(&mut owner, id, corrected);
    }
    Ok(())
}

#[test]
fn deleting_spliced_line_does_not_taint_an_identical_path() -> Result<()> {
    for provider in [Codex, Claude, Dsh, Antigravity] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let id: &str = &fixture_id("duplicate-path");
        let mut owner = fixture(root, id, provider)?;
        stage_parts(
            &mut owner,
            root,
            id,
            &["/project/src\n说明\n/project", "/src"],
        )?;
        reject_both(&mut owner, root, id, cross(" more", Append, true))?;
        let kept = "/project/src\n说明";
        around(&mut owner, root, id, 0..kept.len(), "", "")?;
        assert!(desktop(&mut owner, root, id)?.is_empty());
        assert_sent(&mut owner, id, kept);
    }
    Ok(())
}

#[test]
fn plain_append_releases_tracking_before_long_edits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let id = "plain-append";
    let mut owner = fixture(root, id, Codex)?;
    stage_parts(&mut owner, root, id, &["hel", "lo"])?;
    assert!(owner.conversation_cards[id].append_offsets.is_empty());
    let mut body = "hello ".to_owned();
    body.push_str(&"字 ".repeat((MAX_CONVERSATION_DRAFT - body.len()) / 4));
    while body.len() < MAX_CONVERSATION_DRAFT {
        body.push('a');
        edit(&mut owner, root, id, &body)?;
        assert!(owner.conversation_cards[id].append_offsets.is_empty());
    }
    assert_eq!(body.len(), MAX_CONVERSATION_DRAFT);
    assert!(desktop(&mut owner, root, id)?.is_empty());
    assert_sent(&mut owner, id, &body);
    Ok(())
}

#[test]
fn line_deletion_keeps_splices_on_the_surviving_line() -> Result<()> {
    for provider in [Codex, Claude, Dsh, Antigravity] {
        for (parts, kept, keep_first) in [
            (
                ["/*x*//alias/first\n/*x*/", "/alias", "/other"],
                "/*x*//alias/other",
                false,
            ),
            (
                ["/project", "/src A", "\n/project/src B"],
                "/project/src A",
                true,
            ),
            (
                ["/项目/目录 甲\r\n/项目", "/目", "录 乙"],
                "/项目/目录 乙",
                false,
            ),
            (
                ["/项目", "/目录 甲", "\r/项目/目录 乙"],
                "/项目/目录 甲",
                true,
            ),
        ] {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let id: &str = &fixture_id("keep-spliced-line");
            let mut owner = fixture(root, id, provider)?;
            stage_parts(&mut owner, root, id, &parts)?;
            reject_both(&mut owner, root, id, cross(" more", Append, true))?;
            let end = owner.conversation_cards[id].draft.text.len();
            let start = if keep_first { 0 } else { end - kept.len() };
            around(&mut owner, root, id, start..start + kept.len(), "", "")?;
            assert_eq!(owner.conversation_cards[id].draft.text, kept);
            reject_both(&mut owner, root, id, cross(" more", Append, true))?;
        }
    }
    Ok(())
}

#[test]
fn line_deletion_releases_only_the_removed_line() -> Result<()> {
    for provider in [Codex, Claude, Dsh, Antigravity] {
        for (parts, kept, keep_first) in [
            (
                ["/project/", "*/src A", "\n/project/*/src B"],
                "/project/*/src B",
                false,
            ),
            (
                ["/project", "/src A", "\n/project/src B"],
                "/project/src B",
                false,
            ),
            (
                ["/*x*//alias/first\n/*x*/", "/alias", "/other"],
                "/*x*//alias/first",
                true,
            ),
            (
                ["/项目", "/目录 甲", "\r\n/项目/目录 乙"],
                "/项目/目录 乙",
                false,
            ),
            (
                ["/项目/目录 甲\r/项目", "/目", "录 乙"],
                "/项目/目录 甲",
                true,
            ),
        ] {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let id: &str = &fixture_id("keep-plain-line");
            let mut owner = fixture(root, id, provider)?;
            stage_parts(&mut owner, root, id, &parts)?;
            reject_both(&mut owner, root, id, cross(" more", Append, true))?;
            let end = owner.conversation_cards[id].draft.text.len();
            let start = if keep_first { 0 } else { end - kept.len() };
            around(&mut owner, root, id, start..start + kept.len(), "", "")?;
            assert_eq!(owner.conversation_cards[id].draft.text, kept);
            assert!(desktop(&mut owner, root, id)?.is_empty(), "{kept}");
            assert_sent(&mut owner, id, kept);
        }
    }
    Ok(())
}

#[test]
fn line_deletion_with_indistinguishable_copies_keeps_evidence() -> Result<()> {
    for parts in [
        ["/project/src\n/project", "/src"],
        ["/project", "/src\n/project/src"],
    ] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let id: &str = &fixture_id("identical-lines");
        let mut owner = fixture(root, id, Codex)?;
        stage_parts(&mut owner, root, id, &parts)?;
        legacy_edit(&mut owner, root, id, "/project/src")?;
        reject_both(&mut owner, root, id, cross(" more", Append, true))?;
    }
    Ok(())
}

#[test]
fn glob_path_keeps_either_splice_when_identical_lines_collapse() -> Result<()> {
    for provider in [Codex, Claude, Dsh, Antigravity] {
        for parts in [
            ["/project/", "*/src\n/project/*/src"],
            ["/project/*/src\n/project/", "*/src"],
        ] {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let id: &str = &fixture_id("glob-splice");
            let mut owner = fixture(root, id, provider)?;
            stage_parts(&mut owner, root, id, &parts)?;
            reject_both(&mut owner, root, id, cross(" more", Append, true))?;
            legacy_edit(&mut owner, root, id, "/project/*/src")?;
            reject_both(&mut owner, root, id, cross(" more", Append, true))?;
        }
    }
    Ok(())
}

#[test]
fn glob_path_without_splice_sends_once() -> Result<()> {
    for provider in [Codex, Claude, Dsh, Antigravity] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let id: &str = &fixture_id("plain-glob");
        let mut owner = fixture(root, id, provider)?;
        let path = "/project/*/src";
        edit(&mut owner, root, id, path)?;
        assert!(desktop(&mut owner, root, id)?.is_empty());
        assert_sent(&mut owner, id, path);
    }
    Ok(())
}

#[test]
fn fencing_a_splice_only_hides_it_until_unwrapped_or_deleted() -> Result<()> {
    let fenced = "```\n/alias/other\n```";
    for provider in [Codex, Claude, Dsh, Antigravity] {
        for kept in [true, false] {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let id: &str = &fixture_id("fenced-splice");
            let mut owner = fixture(root, id, provider)?;
            stage_parts(&mut owner, root, id, &["说明\n/alias", "/other\n尾"])?;
            around(&mut owner, root, id, 7..19, "```\n", "\n```")?;
            if kept {
                assert!(desktop(&mut owner, root, id)?.is_empty());
                assert_sent(&mut owner, id, fenced);
                continue;
            }
            let exposed = "说明\n/alias/other\n尾";
            around(&mut owner, root, id, 4..16, "说明\n", "\n尾")?;
            reject_both(&mut owner, root, id, cross(" more", Append, true))?;
            edit(&mut owner, root, id, "说明\n尾")?;
            edit(&mut owner, root, id, exposed)?;
            assert!(desktop(&mut owner, root, id)?.is_empty());
            assert_sent(&mut owner, id, exposed);
        }
    }
    Ok(())
}

#[test]
fn fenced_comment_prefix_preserves_the_spliced_word() -> Result<()> {
    let exposed = "/*x*//alias/other";
    let fenced = "~~~\n/*x*//alias/other\n~~~";
    for provider in [Codex, Claude, Dsh, Antigravity] {
        for kept in [true, false] {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let id: &str = &fixture_id("comment-fence");
            let mut owner = fixture(root, id, provider)?;
            stage_parts(&mut owner, root, id, &["/*x*//alias", "/other"])?;
            reject_both(&mut owner, root, id, cross(" more", Append, true))?;
            around(&mut owner, root, id, 0..17, "~~~\n", "\n~~~")?;
            if kept {
                assert!(desktop(&mut owner, root, id)?.is_empty());
                assert_sent(&mut owner, id, fenced);
                continue;
            }
            around(&mut owner, root, id, 4..21, "", "")?;
            reject_both(&mut owner, root, id, cross(" more", Append, true))?;
            edit(&mut owner, root, id, "/*x*/")?;
            edit(&mut owner, root, id, exposed)?;
            assert!(desktop(&mut owner, root, id)?.is_empty());
            assert_sent(&mut owner, id, exposed);
        }
    }
    Ok(())
}

#[test]
fn fenced_unclosed_comment_cannot_hide_the_next_splice() -> Result<()> {
    for provider in [Codex, Claude, Dsh, Antigravity] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let id: &str = &fixture_id("comment-end");
        let mut owner = fixture(root, id, provider)?;
        stage_parts(&mut owner, root, id, &["/project/", "*/src"])?;
        around(&mut owner, root, id, 0..14, "~~~\n/*\n~~~\n", "\n尾")?;
        reject_both(&mut owner, root, id, cross(" more", Append, true))?;
        around(&mut owner, root, id, 0..29, "```\n", "\n```")?;
        around(&mut owner, root, id, 4..33, "", "")?;
        reject_both(&mut owner, root, id, cross(" more", Append, true))?;
    }
    Ok(())
}

#[test]
fn identical_lines_real_ranges() -> Result<()> {
    for first in [true, false] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let id = &*Uuid::new_v4().to_string();
        let mut owner = fixture(root, id, Codex)?;
        stage_parts(&mut owner, root, id, &["/project", "/src\n/project/src"])?;
        let draft = &owner.conversation_cards[id].draft;
        let (start, end) = if first { (0, 13) } else { (12, 25) };
        let action = serde_json::from_value(serde_json::json!({"EditDraft":{
            "generation":draft.generation, "version":draft.version,
            "text":"/project/src", "composing":false,
            "edits":[{"Replace":{"start":start,"end":end,"insert":0,"group":1}}]
        }}))?;
        owner.apply_conversation_action(root, id, action)?;
        if first {
            assert!(desktop(&mut owner, root, id)?.is_empty());
            assert_sent(&mut owner, id, "/project/src");
        } else {
            reject_both(&mut owner, root, id, cross(" more", Append, true))?;
        }
    }
    Ok(())
}

#[test]
#[ignore = "Run native_draft_frames first with the same MATOU_TEST_EDIT_FRAMES path"]
fn replay_native_draft_frames() -> Result<()> {
    let samples: std::collections::BTreeMap<String, Vec<ConversationAction>> =
        serde_json::from_slice(&std::fs::read(std::env::var("MATOU_TEST_EDIT_FRAMES")?)?)?;
    assert_eq!(samples.len(), 8);
    for provider in [Codex, Claude, Dsh, Antigravity] {
        for ((case, frames), via_cross) in samples.iter().flat_map(|entry| {
            [false, true]
                .into_iter()
                .map(move |via_cross| (entry, via_cross))
        }) {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let id = &*Uuid::new_v4().to_string();
            let mut owner = fixture(root, id, provider)?;
            let parts = match case.as_str() {
                "first" | "last" => ["/project", "/src\n/project/src"],
                _ => ["/project/", "*/src"],
            };
            stage_parts(&mut owner, root, id, &parts)?;
            for frame in frames {
                let mut action = serde_json::from_slice(&serde_json::to_vec(frame)?)?;
                let ConversationAction::EditDraft {
                    generation,
                    request_id,
                    ..
                } = &mut action
                else {
                    panic!()
                };
                let expected_id = request_id.unwrap();
                assert_eq!(generation, "test");
                *generation = owner.conversation_cards[id].draft.generation.clone();
                let updates = owner.apply_conversation_action(root, id, action)?;
                assert!(
                    matches!(&updates[..], [ConversationUpdate::DraftEdited {
                    accepted: true, request_id: Some(id), ..
                }] if *id == expected_id),
                    "{case}"
                );
            }
            let card = owner.conversation_cards.get_mut(id).unwrap();
            assert!(!card.composing && card.demo_calls.lock().unwrap().sent.is_empty());
            match case.as_str() {
                "last" | "unwrapped" | "undo" | "ime" => {
                    reject_both(&mut owner, root, id, cross(" more", Append, true))?;
                }
                "first" | "wrapped" | "retyped" | "redo" => {
                    let expected = card.draft.text.clone();
                    if via_cross {
                        owner.conversation_cross_send(
                            root,
                            id,
                            "send".into(),
                            cross("", Append, true),
                        )?;
                    } else {
                        assert!(desktop(&mut owner, root, id)?.is_empty(), "{case}");
                    }
                    assert_sent(&mut owner, id, &expected);
                }
                _ => panic!(),
            }
        }
    }
    Ok(())
}

#[test]
fn malformed_edits_are_atomic_and_recoverable() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let id = "bad-ranges";
    let mut owner = fixture(root, id, Codex)?;
    stage_parts(&mut owner, root, id, &["🙂\n/project", "/src"])?;
    let original = owner.conversation_cards[id].draft.clone();
    let op = |start, end, insert| DraftEdit::Replace {
        start,
        end,
        insert,
        group: 1,
        grouped: false,
    };
    for (generation, version, ops, text) in [
        ("stale", 2, vec![op(0, 4, 0)], "\n/project/src".into()),
        (
            &*original.generation,
            1,
            vec![op(0, 4, 0)],
            "\n/project/src".into(),
        ),
        (&*original.generation, 2, vec![op(1, 4, 0)], "bad".into()),
        (
            &*original.generation,
            2,
            vec![op(0, 4, 0), op(99, 100, 0)],
            "bad".into(),
        ),
        (&*original.generation, 2, vec![op(4, 0, 0)], "bad".into()),
        (
            &*original.generation,
            2,
            vec![op(0, 4, usize::MAX)],
            "bad".into(),
        ),
        (&*original.generation, 2, vec![op(0, 4, 0)], "wrong".into()),
        (
            &*original.generation,
            2,
            vec![op(0, 0, 1); 129],
            "bad".into(),
        ),
        (&*original.generation, 2, vec![], "x".repeat(65537)),
    ] {
        let updates = owner.apply_conversation_action(
            root,
            id,
            ConversationAction::EditDraft {
                view: Default::default(),
                request_id: Some(73),
                generation: generation.into(),
                version,
                edits: Some(ops),
                composing: true,
                text,
            },
        )?;
        assert!(matches!(
            updates.last(),
            Some(ConversationUpdate::DraftEdited {
                accepted: false,
                request_id: Some(73),
                ..
            })
        ));
        assert_unsent(&owner, id, &original);
        assert!(!owner.conversation_cards[id].composing);
    }
    reject_both(&mut owner, root, id, cross(" more", Append, true))?;
    Ok(())
}

#[test]
fn restored_evidence_only_follows_original_slashes() -> Result<()> {
    for text in ["普通正文", "/project/src", "```\n/project/src\n```"] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let id = &*Uuid::new_v4().to_string();
        let mut owner = fixture(root, id, Codex)?;
        let card = owner.conversation_cards.get_mut(id).unwrap();
        card.set_draft(text.into());
        card.history = draft_edits::History::restored(text);
        if text.starts_with('/') {
            reject_both(&mut owner, root, id, cross(" more", Append, true))?;
            replace_ranges(&mut owner, root, id, &[(0..text.len(), text)])?;
        }
        replace_ranges(
            &mut owner,
            root,
            id,
            &[(text.len()..text.len(), "\n/new/path")],
        )?;
        assert!(desktop(&mut owner, root, id)?.is_empty());
        assert_sent(&mut owner, id, &format!("{text}\n/new/path"));
    }
    Ok(())
}

#[test]
fn ordinary_typing_retains_no_origin_history_at_limit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let id = "typing-limit";
    let root = dir.path();
    let mut owner = fixture(root, id, Codex)?;
    edit(
        &mut owner,
        root,
        id,
        &"a".repeat(MAX_CONVERSATION_DRAFT - 128),
    )?;
    for at in MAX_CONVERSATION_DRAFT - 128..MAX_CONVERSATION_DRAFT {
        replace_ranges(&mut owner, root, id, &[(at..at, "z")])?;
        let card = &owner.conversation_cards[id];
        assert_eq!(card.history.retained() + card.append_offsets.len(), 0);
    }
    assert_eq!(
        owner.conversation_cards[id].draft.text.len(),
        MAX_CONVERSATION_DRAFT
    );
    Ok(())
}

#[test]
fn repair_expired_history_survives_plain_intermediate_text() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let id = &fixture_id("expired");
    let mut owner = fixture(root, id, Codex)?;
    stage_parts(&mut owner, root, id, &["/project", "/src"])?;
    let card = owner.conversation_cards.get_mut(id.as_str()).unwrap();
    for group in 1..=34 {
        let end = card.draft.text.len();
        card.edit_draft(
            "a".repeat(group),
            Some(&[DraftEdit::Replace {
                start: 0,
                end,
                insert: group,
                group: group as u64,
                grouped: false,
            }]),
        )?;
    }
    for group in (1..=34).rev() {
        let value = if group == 1 {
            "/project/src".into()
        } else {
            "a".repeat(group - 1)
        };
        card.edit_draft(
            value,
            Some(&[DraftEdit::Undo {
                group: group as u64,
            }]),
        )?;
    }
    reject_both(&mut owner, root, id, cross(" more", Append, true))
}

#[test]
fn repair_legacy_undo_and_impossible_redo() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let id = &fixture_id("legacy-undo");
    let mut owner = fixture(root, id, Codex)?;
    let card = owner.conversation_cards.get_mut(id.as_str()).unwrap();
    assert!(
        card.edit_draft("abc".into(), Some(&[DraftEdit::Redo { group: 999 }]))
            .is_err()
    );
    assert_eq!(card.draft.version, 0);
    stage_parts(&mut owner, root, id, &["/project", "/src"])?;
    legacy_edit(&mut owner, root, id, "a")?;
    legacy_edit(&mut owner, root, id, "/project/src")?;
    reject_both(&mut owner, root, id, cross(" more", Append, true))
}

#[test]
#[ignore = "Run repair_native_frames with the same MATOU_TEST_EDIT_FRAMES path"]
fn replay_repair_frames() -> Result<()> {
    let path = PathBuf::from(std::env::var_os("MATOU_TEST_EDIT_FRAMES").unwrap());
    let samples: std::collections::BTreeMap<String, Vec<ConversationAction>> =
        serde_json::from_slice(&std::fs::read(path.with_extension("repair.json"))?)?;
    assert_eq!(samples.len(), 12);
    for (case, frames) in samples {
        let conflict = matches!(
            case.as_str(),
            "replace" | "append" | "undo-replace" | "undo-append" | "retype" | "marked"
        );
        for via_cross in [false, true] {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let id = &*fixture_id("repair");
            let mut owner = fixture(root, id, Codex)?;
            match case.as_str() {
                "plain" | "cancel" | "oversize" => {
                    let initial = if case == "oversize" {
                        "a".repeat(65535)
                    } else {
                        "/project/src".into()
                    };
                    owner.conversation_cross_send(
                        root,
                        id,
                        "initial".into(),
                        cross(&initial, Replace, false),
                    )?;
                }
                _ => stage_parts(&mut owner, root, id, &["/project", "/src"])?,
            }
            if conflict {
                let request = if case.ends_with("append") {
                    cross(" more", Append, false)
                } else {
                    cross("远端", Replace, false)
                };
                owner.conversation_cross_send(root, id, "remote".into(), request)?;
            }
            for (i, frame) in frames.iter().enumerate() {
                let mut action = serde_json::from_slice(&serde_json::to_vec(frame)?)?;
                let ConversationAction::EditDraft {
                    generation,
                    request_id,
                    ..
                } = &mut action
                else {
                    panic!()
                };
                let key = request_id.unwrap();
                *generation = owner.conversation_cards[id].draft.generation.clone();
                let updates = owner.apply_conversation_action(root, id, action)?;
                let expected = !(conflict && i == 0 || case == "oversize" && i == 1);
                assert!(
                    matches!(updates.last(), Some(ConversationUpdate::DraftEdited {
                    accepted, request_id: Some(receipt), ..
                }) if *receipt == key && *accepted == expected),
                    "{case} frame {i}"
                );
                let card = &owner.conversation_cards[id];
                if case == "oversize" {
                    assert_eq!(card.composing, i < 2);
                    assert_eq!(card.draft.text.len(), 65535);
                }
                assert!(card.demo_calls.lock().unwrap().sent.is_empty());
                if (matches!(case.as_str(), "32" | "33" | "34") && i + 1 == frames.len() - 2)
                    || (case == "retype" && i == 1)
                {
                    reject_both(&mut owner, root, id, cross(" more", Append, true))?;
                }
            }
            let card = &owner.conversation_cards[id];
            assert!(!card.composing);
            if matches!(case.as_str(), "plain" | "oversize" | "retype" | "cancel") {
                let expected = card.draft.text.clone();
                if via_cross {
                    owner.conversation_cross_send(
                        root,
                        id,
                        "submit".into(),
                        cross("", Append, true),
                    )?;
                } else {
                    assert!(desktop(&mut owner, root, id)?.is_empty(), "{case}");
                }
                assert_sent(&mut owner, id, &expected);
            } else {
                reject_both(&mut owner, root, id, cross(" more", Append, true))?;
            }
        }
    }
    Ok(())
}

#[test]
fn repair_fresh_path_after_unverified_restore_survives_undo() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let id = &*fixture_id("fresh-after-restore");
    let mut owner = fixture(root, id, Codex)?;
    stage_parts(&mut owner, root, id, &["/project", "/src"])?;
    let card = owner.conversation_cards.get_mut(id).unwrap();
    card.edit_draft("a".into(), Some(&[DraftEdit::Restore]))?;
    let path = "/new/path";
    card.edit_draft(
        path.into(),
        Some(&[DraftEdit::Replace {
            start: 0,
            end: 1,
            insert: path.len(),
            group: 10,
            grouped: false,
        }]),
    )?;
    card.edit_draft(
        format!("{path}!"),
        Some(&[DraftEdit::Replace {
            start: path.len(),
            end: path.len(),
            insert: 1,
            group: 11,
            grouped: false,
        }]),
    )?;
    card.edit_draft(path.into(), Some(&[DraftEdit::Undo { group: 11 }]))?;
    assert!(desktop(&mut owner, root, id)?.is_empty());
    assert_sent(&mut owner, id, path);
    Ok(())
}

#[test]
fn undo_redo_and_restore_preserve_newly_confirmed_image_anchors() -> Result<()> {
    use crate::conversation::composer::materials::{Context, Grant, Limits, Target};
    use crate::protocol::{MaterialEdit, MaterialPick};

    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let id = &*fixture_id("undo-after-image");
    let mut owner = fixture(root, id, Codex)?;
    let card = owner.conversation_cards.get_mut(id).unwrap();
    // 1. User types "第一段" before attaching any image.
    card.edit_draft(
        "第一段".into(),
        Some(&[DraftEdit::Replace {
            start: 0,
            end: 0,
            insert: "第一段".len(),
            group: 1,
            grouped: false,
        }]),
    )?;
    // 2. User attaches and confirms a PNG screenshot (text stays "第一段").
    let mut png_bytes = Vec::new();
    {
        use ::image::ImageEncoder;
        let img = ::image::RgbaImage::from_pixel(4, 4, ::image::Rgba([40, 120, 200, 255]));
        ::image::codecs::png::PngEncoder::new(&mut png_bytes).write_image(
            img.as_raw(),
            4,
            4,
            ::image::ExtendedColorType::Rgba8,
        )?;
    }
    let img_path = root.join("clip.png");
    std::fs::write(&img_path, png_bytes)?;
    card.materials.authorize_fixture(
        Context {
            target: Target {
                user: "u".into(),
                workspace: "w".into(),
                card: id.into(),
                session: "s".into(),
                provider: Codex,
                account: "a".into(),
                route: "r".into(),
                label: "Codex".into(),
            },
            limits: Limits {
                mime: vec!["image/png".into()],
                count: 4,
                bytes: 65536,
                literal: true,
            },
            files: vec![Grant {
                selected: None,
                root: root.into(),
                path: img_path.clone(),
                reference: false,
                attach: true,
            }],
        },
        vec![],
    );
    let preview = card.materials.edit(
        MaterialEdit::Preview(vec![MaterialPick::Original(img_path)]),
        1,
        &mut card.draft,
        id,
        "s",
    );
    let ticket = preview.rows[0].id.clone();
    card.materials
        .edit(MaterialEdit::Confirm(ticket), 1, &mut card.draft, id, "s");
    assert!(card.materials.occupied() && card.materials.ready());

    // 3. Cmd+Z Undo back to "" must preserve the confirmed image at anchor 0!
    card.edit_draft(String::new(), Some(&[DraftEdit::Undo { group: 1 }]))?;
    assert!(card.materials.occupied() && card.materials.ready());
    assert_eq!(card.materials.anchors, vec![0]);

    // 4. Cmd+Shift+Z Redo back to "第一段" must restore text and keep image ready!
    card.edit_draft("第一段".into(), Some(&[DraftEdit::Redo { group: 1 }]))?;
    assert!(card.materials.occupied() && card.materials.ready());

    // 5. Conflict recovery "保留我的输入" (DraftEdit::Restore) must succeed even with attachments!
    card.edit_draft("恢复后的中文输入".into(), Some(&[DraftEdit::Restore]))?;
    assert!(card.materials.occupied() && card.materials.ready());
    assert!(card.draft.text.is_char_boundary(card.materials.anchors[0]));
    Ok(())
}

#[test]
#[ignore = "Generate cross_batch_typing_frames and cross_restore_frames first"]
fn replay_cross_batch_and_restore_frames() -> Result<()> {
    let path = PathBuf::from(std::env::var_os("MATOU_TEST_EDIT_FRAMES").unwrap());
    for (kind, count) in [("typing", 6), ("restore", 4), ("same", 5)] {
        let samples: std::collections::BTreeMap<String, Vec<ConversationAction>> =
            serde_json::from_slice(&std::fs::read(path.with_extension(format!("{kind}.json")))?)?;
        assert_eq!(samples.len(), count);
        for (case, frames) in samples {
            let conflict = kind == "restore" || (kind == "same" && case != "queued");
            let spliced = matches!(case.as_str(), "protected" | "append" | "keep-path" | "path");
            // Submit the retyped path on a separate card before the last Undo.
            let endpoints = 0..=usize::from(case == "path");
            for (skip_last, via_cross) in endpoints.flat_map(|n| [(n, false), (n, true)]) {
                let dir = tempfile::tempdir()?;
                let root = dir.path();
                let id = &*fixture_id("history-roundtrip");
                let mut owner = fixture(root, id, Codex)?;
                if spliced {
                    stage_parts(&mut owner, root, id, &["/project", "/src"])?;
                } else if kind == "same" && case == "queued" {
                    owner.conversation_cross_send(
                        root,
                        id,
                        "initial".into(),
                        cross("AB", Replace, false),
                    )?;
                } else if conflict {
                    owner.conversation_cross_send(
                        root,
                        id,
                        "initial".into(),
                        cross("A", Replace, false),
                    )?;
                }
                if conflict {
                    let request = if spliced {
                        cross(" more", Append, false)
                    } else {
                        cross("remote", Replace, false)
                    };
                    owner.conversation_cross_send(root, id, "remote".into(), request)?;
                }
                for (i, frame) in frames.iter().take(frames.len() - skip_last).enumerate() {
                    let mut action = serde_json::from_slice(&serde_json::to_vec(frame)?)?;
                    let ConversationAction::EditDraft {
                        generation,
                        request_id,
                        text,
                        ..
                    } = &mut action
                    else {
                        panic!()
                    };
                    let expected_id = request_id.unwrap();
                    let expected = text.clone();
                    *generation = owner.conversation_cards[id].draft.generation.clone();
                    let updates = owner.apply_conversation_action(root, id, action)?;
                    let accepted = !conflict || i != 0;
                    assert!(
                        matches!(updates.last(), Some(ConversationUpdate::DraftEdited {
                        accepted: ok, request_id: Some(k), draft,
                    }) if *ok == accepted && *k == expected_id && (!accepted || draft.text == expected)),
                        "{case} frame {i}"
                    );
                    let card = &owner.conversation_cards[id];
                    assert!(card.demo_calls.lock().unwrap().sent.is_empty());
                    if spliced
                        && accepted
                        && expected == "/project/src"
                        && (case != "path" || i + 4 == frames.len())
                    {
                        reject_both(&mut owner, root, id, cross(" more", Append, true))?;
                    }
                }
                let expected = match case.as_str() {
                    "path" => "/project/src!",
                    "retype" | "merged" => "AB",
                    "queued" if kind == "same" => "AB",
                    "offline" | "unicode" => "字",
                    "protected" => "/project/srcA",
                    "append" | "replace" => "BC",
                    "new-path" => "/new/path",
                    "keep-path" => "/project/src\nBC",
                    _ => "A",
                };
                assert_eq!(owner.conversation_cards[id].draft.text, expected);
                if matches!(case.as_str(), "protected" | "keep-path")
                    || (case == "path" && skip_last == 0)
                {
                    reject_both(&mut owner, root, id, cross(" more", Append, true))?;
                } else {
                    if via_cross {
                        owner.conversation_cross_send(
                            root,
                            id,
                            "submit".into(),
                            cross("", Append, true),
                        )?;
                    } else {
                        assert!(desktop(&mut owner, root, id)?.is_empty(), "{case}");
                    }
                    assert_sent(&mut owner, id, expected);
                }
            }
        }
    }
    Ok(())
}

#[test]
fn material_owner_checks_revoke_before_native_write() -> Result<()> {
    material_delivery(false)
}

#[test]
fn material_owner_orders_edited_text_around_image() -> Result<()> {
    material_delivery(true)
}

include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/codex/peer.rs"));

fn start_codex_peer(card: &mut ConversationCard, root: &Path, id: &str) -> Result<std::path::PathBuf> {
    start_codex_scenario(card, root, id, "normal")
}

fn start_codex_scenario(card: &mut ConversationCard, root: &Path, id: &str, scenario: &str) -> Result<std::path::PathBuf> {
    use crate::conversation::codex::{CodexAdapter, CodexLaunch};
    card.worker.shutdown()?;
    let log = root.join("received");
    let launch = CodexLaunch {
        executable: std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|p| p.join(if cfg!(windows) { "node.exe" } else { "node" }))
            .find(|p| p.is_absolute() && p.is_file())
            .unwrap(),
        args: vec![write_codex_peer(root)?],
        env: [
            #[cfg(windows)]
            ("SystemRoot".into(), std::env::var_os("SystemRoot").unwrap()),
            ("MATOU_CODEX_LOG".into(), log.clone().into_os_string()),
            ("MATOU_CODEX_SCENARIO".into(), scenario.into()),
        ]
        .into(),
        inherit_env: false,
        ..Default::default()
    };
    (card.worker, card.events) = conversation::ConversationWorker::spawn(
        id.to_owned(),
        Codex,
        Box::new(CodexAdapter::new(launch, card.spec.clone())),
    );
    card.state = EngineState::Starting;
    card.worker
        .send_command(ConversationWorkerCommand::Start(card.spec.clone()))?;
    poll(card);
    Ok(log)
}

#[test]
fn permission_fact_from_peer_reaches_only_the_live_card_generation() -> Result<()> {
    use crate::protocol::{ComposerUpdate, PermissionFact, SandboxScope};
    let root = tempfile::tempdir()?;
    let id = fixture_id("permission");
    let mut owner = fixture(root.path(), &id, Codex)?;
    let card = owner.conversation_cards.get_mut(&id).unwrap();
    let log = start_codex_peer(card, root.path(), &id)?;
    let read = |card: &mut ConversationCard| {
        let updates = card.subscribe();
        let ConversationUpdate::Composer(ComposerUpdate::Catalog { permission, .. }) = updates[0] else {
            panic!("expected catalog");
        };
        permission
    };
    let fact = read(card).unwrap();
    assert!(matches!(fact, PermissionFact::Codex {
        sandbox: SandboxScope::Workspace { extra_roots: false, temp: true }, ..
    }));
    card.worker_generation += 1;
    card.ready_generation = Some(card.worker_generation);
    assert_eq!(read(card), None);
    card.worker_generation -= 1;
    card.ready_generation = Some(card.worker_generation);
    assert_eq!(read(card), Some(fact));
    card.worker_failed = true;
    let mut updates = vec![];
    card.poll_composer(&mut updates);
    assert!(updates.iter().any(|u| matches!(u, ConversationUpdate::Composer(
        ComposerUpdate::Catalog { permission: None, .. }
    ))));
    card.worker.shutdown()?;
    let wire = std::fs::read_to_string(log)?;
    assert!(!wire.contains("thread/settings/update") && !wire.contains("turn/start"));
    Ok(())
}

fn material_delivery(mixed: bool) -> Result<()> {
    use crate::conversation::composer::materials::*;
    use crate::protocol::{Binding, ComposerAction, ComposerUpdate, Key, OperationOutcome, Submit};
    use base64::{Engine, engine::general_purpose::STANDARD};
    let root = tempfile::tempdir()?;
    let id = fixture_id("rich");
    let mut owner = fixture(root.path(), &id, Codex)?;
    let card = owner.conversation_cards.get_mut(&id).unwrap();
    let log = start_codex_peer(card, root.path(), &id)?;
    let path = root.path().join("sample.png");
    std::fs::write(&path,STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")?)?;
    let grant = || Grant {
        selected: None,
        root: root.path().into(),
        path: path.clone(),
        attach: true,
        reference: false,
    };
    let access = Context {
        target: Target {
            user: "test".into(),
            workspace: "room".into(),
            card: id.clone(),
            provider: Codex,
            session: card.identity.clone().unwrap(),
            account: "offline".into(),
            label: "synthetic".into(),
            route: "one".into(),
        },
        limits: Limits {
            mime: vec!["image/png".into()],
            bytes: 4096,
            count: 2,
            literal: true,
        },
        files: vec![grant()],
    };
    use crate::protocol::{MaterialEdit, MaterialPick, MaterialRequest, MaterialView};
    if mixed {
        card.worker.supports_compact = false;
    }
    let updates = card.subscribe();
    let ConversationUpdate::Composer(ComposerUpdate::Catalog { scope, .. }) = updates[0] else {
        panic!()
    };
    let change = |card: &mut ConversationCard, edit| -> MaterialView {
        let request = ComposerAction::Material(MaterialRequest {
            request_id: 1,
            scope,
            generation: card.draft.generation.clone(),
            version: card.draft.version,
            edit,
        });
        let bytes = serde_json::to_vec(&request).unwrap();
        let mut result = card.composer_request(serde_json::from_slice(&bytes).unwrap());
        let Some(ConversationUpdate::Composer(ComposerUpdate::Materials(view))) = result.pop()
        else {
            panic!("missing preview")
        };
        view
    };
    let pick = || MaterialEdit::Preview(vec![MaterialPick::Original(path.clone())]);
    assert!(change(card, pick()).blocked);
    assert!(card.validate_draft_send().is_err());
    assert!(!change(card, MaterialEdit::Remove("discard".into())).blocked);
    let question = |sid: &str, workspace: &str, account: &str, share: bool| Source {
        id: sid.into(),
        card: sid.into(),
        title: "topic".into(),
        provider: Codex,
        user: "test".into(),
        workspace: workspace.into(),
        account: account.into(),
        read: true,
        share,
        messages: vec![Message {
            id: "one".into(),
            version: 1,
            role: Role::User,
            text: "excerpt".into(),
        }],
    };
    card.materials.authorize_fixture(
        access,
        vec![
            Source { provider: ProviderId::Claude, ..question("cross", "room", "offline", true) },
            question("visible", "room", "offline", true),
            question("foreign", "room", "other", true),
            question("other-project", "another", "offline", true),
            question("private", "room", "offline", false),
        ],
    );
    if mixed {
        card.worker.supports_compact = true;
        card.worker.supports_materials = false;
        card.worker.supports_steer = false;
        card.worker.supports_interrupt = false;
        assert!(matches!(
            card.subscribe()[0],
            ConversationUpdate::Composer(ComposerUpdate::Catalog {
                compact: true,
                files: false,
                references: false,
                steer: false,
                interrupt: false,
                ..
            })
        ));
        let action = ComposerAction::Material(MaterialRequest {
            request_id: 1,
            scope,
            generation: card.draft.generation.clone(),
            version: card.draft.version,
            edit: pick(),
        });
        assert!(matches!(
            card.composer_request(action)[0],
            ConversationUpdate::Composer(ComposerUpdate::MaterialRejected { .. })
        ));
        card.worker.supports_compact = false;
        card.worker.supports_materials = true;
    }
    let ConversationUpdate::Composer(ComposerUpdate::Catalog {
        revision,
        files: true,
        references: false,
        compact,
        ..
    }) = card.subscribe()[0]
    else {
        panic!("independent material permissions")
    };
    assert_eq!(compact, !mixed);
    card.set_draft("@top".into());
    let search = crate::protocol::Search {
        directory: None,
        other: false,
        scope,
        revision,
        seq: 4,
        range: 0..4,
        word: "@top".into(),
        generation: card.draft.generation.clone(),
        version: card.draft.version,
    };
    assert!(matches!(
        card.composer_request(ComposerAction::Find(search.clone())).as_slice(),
        [ConversationUpdate::Composer(ComposerUpdate::References(_, rows, _))] if rows.is_empty()
    ));
    let mut other = search.clone();
    other.other = true;
    assert!(matches!(
        card.composer_request(ComposerAction::Find(other)).as_slice(),
        [ConversationUpdate::Error { .. }]
    ));
    for source in ["quote", "other-group"] {
        let key = Key {
            connection: 1,
            scope,
            revision,
            source: source.into(),
            id: "other".into(),
            version: "4".into(),
        };
        assert!(matches!(
            card.composer_request(ComposerAction::Select(search.clone(), key)).as_slice(),
            [ConversationUpdate::Composer(ComposerUpdate::MaterialRejected { request_id: 4, .. })]
        ));
    }
    let quote = MaterialPick::Quote {
        source: "visible".into(),
        other: false,
        ids: vec!["one".into()],
    };
    let old = "old-preview".to_owned();
    for edit in [
        MaterialEdit::Preview(vec![quote.clone()]),
        MaterialEdit::Preview(vec![MaterialPick::Original(path.clone()), quote]),
        MaterialEdit::Toggle { preview: old.clone(), message: "one".into() },
        MaterialEdit::Page { preview: old.clone(), older: true },
        MaterialEdit::Cancel(old.clone()),
        MaterialEdit::Confirm(old),
    ] {
        let req = MaterialRequest {
            scope,
            request_id: 23,
            generation: card.draft.generation.clone(),
            version: card.draft.version,
            edit,
        };
        assert!(matches!(
            card.composer_request(ComposerAction::Material(req))[..],
            [ConversationUpdate::Composer(
                ComposerUpdate::MaterialRejected { request_id: 23, .. }
            )]
        ));
    }
    let material_op = |card: &ConversationCard, op_id| {
        Submit {
            selected_skill_token: false,
            feedback: None,
            goal: None,
            op_id,
            expected_turn: None,
            generation: card.draft.generation.clone(),
            version: card.draft.version,
            binding: Binding {
                token: None,
                args: 0..0,
                consume: 0..card.draft.text.len(),
                follow_up: false,
                key: Key {
                    connection: 1,
                    scope,
                    revision,
                    source: "owner".into(),
                    id: "materials".into(),
                    version: "1".into(),
                },
            },
        }
    };
    let stale = material_op(card, 1);
    assert!(matches!(
        card.composer_request(ComposerAction::Bind(stale.clone())).as_slice(),
        [ConversationUpdate::Composer(ComposerUpdate::Bound { accepted: false, .. })]
    ));
    assert!(matches!(
        card.submit_operation(stale.clone(), &stale.generation, stale.version).as_slice(),
        [ConversationUpdate::Composer(ComposerUpdate::Result {
            outcome: OperationOutcome::Rejected, ..
        })]
    ));
    assert_eq!(card.draft.text, "@top");
    assert_eq!(card.draft.version, search.version);
    assert!(!std::fs::read_to_string(&log)?.contains("turn/start"));
    card.set_draft(String::new());
    assert!(!card.materials.occupied());
    if mixed {
        card.set_draft("first".into());
    }
    // Interlaced PNG with valid CRC, zlib and dimensions, but PNG filter 5 has no pixel interpretation.
    let original = std::fs::read(&path)?;
    if !mixed {
        std::fs::write(&path,STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAAHncGNIAAAADElEQVR4nGNlZGIGAAAiAAw7fcc7AAAAAElFTkSuQmCC")?)?;
        assert!(change(card, pick()).blocked, "invalid pixel stream passed");
        assert!(!std::fs::read_to_string(&log)?.contains("turn/start"));
        change(card, MaterialEdit::Remove("discard".into()));
        std::fs::write(&path, &original)?;
    }
    let preview = change(card, pick());
    assert!(preview.preview);
    assert_eq!(preview.rows[0].kind, "image/png");
    assert!(!change(card, MaterialEdit::Confirm(preview.rows[0].id.clone())).blocked);
    assert!(card.validate_draft_send().is_err());
    if mixed {
        use crate::protocol::DraftEdit::Replace;
        card.edit_draft(
            "firstafter".into(),
            Some(&[Replace {
                start: 5,
                end: 5,
                insert: 5,
                group: 1,
                grouped: false,
            }]),
        )
        .unwrap();
        card.edit_draft(
            "beforeafter".into(),
            Some(&[Replace {
                start: 0,
                end: 5,
                insert: 6,
                group: 2,
                grouped: false,
            }]),
        )
        .unwrap();
    }
    if mixed {
        use crate::protocol::DraftEdit;
        card.edit_draft("firstafter".into(), Some(&[DraftEdit::Undo { group: 2 }]))
            .unwrap();
        card.edit_draft("beforeafter".into(), Some(&[DraftEdit::Redo { group: 2 }]))
            .unwrap();
    }
    let submit = |card: &mut ConversationCard, op_id| {
        let op = material_op(card, op_id);
        assert!(matches!(
            card.composer_request(ComposerAction::Bind(op.clone()))[..],
            [ConversationUpdate::Composer(ComposerUpdate::Bound {
                accepted: true,
                ..
            })]
        ));
        op
    };
    let first = submit(card, 1);
    card.materials.change_fixture(|ctx| ctx.files.clear());
    assert!(matches!(
        card.submit_operation(first.clone(), &first.generation, first.version)[..],
        [
            ConversationUpdate::Composer(ComposerUpdate::Materials(MaterialView {
                blocked: true,
                ..
            })),
            ConversationUpdate::Composer(ComposerUpdate::Result {
                outcome: OperationOutcome::Rejected,
                ..
            })
        ]
    ));
    assert!(!std::fs::read_to_string(&log)?.contains("turn/start"));
    card.materials.change_fixture(|ctx| {
        ctx.files.push(grant());
        ctx.target.route = "two".into()
    });
    let batch = change(card, MaterialEdit::Recheck);
    assert!(batch.preview);
    assert!(!change(card, MaterialEdit::Confirm(batch.rows[0].id.clone())).blocked);
    if !mixed {
        let swapped = submit(card, 2);
        std::fs::write(&path,STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgZGIGAAAOAAfXb+R4AAAAAElFTkSuQmCC")?)?;
        let responses =
            card.submit_operation(swapped.clone(), &swapped.generation, swapped.version);
        assert!(responses.iter().any(|u| matches!(
            u,
            ConversationUpdate::Composer(ComposerUpdate::Result {
                outcome: OperationOutcome::Rejected,
                ..
            })
        )));
        assert!(!std::fs::read_to_string(&log)?.contains("turn/start"));
        std::fs::write(&path, &original)?;
        let next = change(card, MaterialEdit::Recheck);
        assert!(!change(card, MaterialEdit::Confirm(next.rows[0].id.clone())).blocked);
    }
    let op = submit(card, 3);
    assert!(
        card.submit_operation(op.clone(), &op.generation, op.version)
            .is_empty()
    );
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        if card.poll_events(false, 64).iter().any(|u| {
            matches!(
                u,
                ConversationUpdate::Composer(ComposerUpdate::Result {
                    outcome: OperationOutcome::Accepted,
                    ..
                })
            )
        }) {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let frames = std::fs::read_to_string(&log)?;
    assert_eq!(frames.matches("turn/start").count(), 1);
    assert!(frames.contains(&format!(
        "data:image/png;base64,{}",
        STANDARD.encode(original)
    )));
    if mixed {
        let frame = frames
            .lines()
            .find(|line| line.contains("turn/start"))
            .unwrap();
        let image = frame.find("data:image/png;base64,").unwrap();
        assert!(frame[..image].contains("before") && frame[image..].contains("after"));
    }
    card.worker.shutdown()?;
    Ok(())
}

#[test]
fn material_owner_wire_receipts() -> Result<()> {
    use crate::protocol::{
        Binding, ComposerAction, ComposerUpdate, Key, MaterialEdit, MaterialPick, MaterialRequest,
        OperationOutcome, Submit,
    };
    use base64::{Engine, engine::general_purpose::STANDARD};
    use conversation::{
        antigravity::AntigravityAdapter,
        claude::{ClaudeAdapter, ClaudeLaunch},
        composer::materials::*,
    };
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    for mode in [
        "claude",
        "image-off",
        "image-on",
        "image-change",
        "image-approval",
        "image-hold",
        "image-out-of-order",
    ] {
        let provider = if mode == "claude" {
            Claude
        } else {
            Antigravity
        };
        let root = tempfile::tempdir()?;
        let id = fixture_id("wire");
        let mut owner = fixture(root.path(), &id, provider)?;
        let log = root.path().join("wire");
        std::fs::write(&log, [])?;
        let card = owner.conversation_cards.get_mut(&id).unwrap();
        card.worker.shutdown()?;
        let adapter: Box<dyn conversation::Adapter> = if provider == Claude {
            Box::new(ClaudeAdapter::new(
                ClaudeLaunch {
                    executable: "node".into(),
                    args: vec![
                        concat!(
                            env!("CARGO_MANIFEST_DIR"),
                            "/tests/fixtures/claude/fake-claude.cjs"
                        )
                        .into(),
                    ],
                    inherit_env: false,
                    env: [
                        ("MATOU_FIXTURE_LOG".into(), log.clone().into_os_string()),
                        ("MATOU_FIXTURE_SCENARIO".into(), "checked-wire-image".into()),
                        ("CLAUDE_CONFIG_DIR".into(), root.path().into()),
                        ("MATOU_FIXTURE_SETTING".into(), "fixture-setting".into()),
                        (
                            "ANTHROPIC_BASE_URL".into(),
                            "https://fixture.invalid".into(),
                        ),
                        ("ANTHROPIC_AUTH_TOKEN".into(), "fixture-token".into()),
                        ("ANTHROPIC_API_KEY".into(), "fixture-key".into()),
                        ("PATH".into(), std::env::var_os("PATH").unwrap()),
                    ]
                    .into(),
                },
                card.spec.clone(),
            ))
        } else {
            let peer = include_str!("../../tests/fixtures/composer-acp.cjs");
            let launch = agent_client_protocol::AcpAgent::from_args([
                "node",
                "-e",
                peer,
                log.to_str().unwrap(),
                mode,
            ])?;
            Box::new(AntigravityAdapter::new(launch, card.spec.clone()))
        };
        (card.worker, card.events) =
            conversation::ConversationWorker::spawn(id.clone(), provider, adapter);
        card.state = EngineState::Starting;
        card.worker
            .send_command(ConversationWorkerCommand::Start(card.spec.clone()))?;
        poll(card);
        let path = root.path().join("one.png");
        std::fs::write(&path, STANDARD.decode(PNG)?)?;
        let catalog = card.subscribe();
        let ConversationUpdate::Composer(ComposerUpdate::Catalog {
            scope,
            revision,
            files: false,
            ref models,
            ..
        }) = catalog[0]
        else {
            panic!()
        };
        let change = |card: &mut ConversationCard, edit| {
            card.composer_request(ComposerAction::Material(MaterialRequest {
                request_id: 1,
                scope,
                generation: card.draft.generation.clone(),
                version: card.draft.version,
                edit,
            }))
            .pop()
            .unwrap()
        };
        let pick = || MaterialEdit::Preview(vec![MaterialPick::Original(path.clone())]);
        let denied = change(card, pick());
        if mode == "image-off" {
            assert!(matches!(
                denied,
                ConversationUpdate::Composer(ComposerUpdate::MaterialRejected { .. })
            ));
            assert_eq!(std::fs::metadata(&log)?.len(), 0);
            card.worker.shutdown()?;
            continue;
        }
        assert!(
            matches!(denied,ConversationUpdate::Composer(ComposerUpdate::Materials(v)) if v.blocked)
        );
        change(card, MaterialEdit::Remove("discard".into()));
        card.materials.authorize_fixture(
            Context {
                target: Target {
                    user: "u".into(),
                    workspace: "w".into(),
                    account: "fixture".into(),
                    route: "isolated".into(),
                    label: "local".into(),
                    provider,
                    card: id.clone(),
                    session: card.identity.clone().unwrap(),
                },
                limits: Limits {
                    mime: vec!["image/png".into()],
                    bytes: 4096,
                    count: 1,
                    literal: true,
                },
                files: vec![Grant {
                    selected: None,
                    root: root.path().into(),
                    path: path.clone(),
                    reference: false,
                    attach: true,
                }],
            },
            vec![],
        );
        let ConversationUpdate::Composer(ComposerUpdate::Materials(v)) = change(card, pick())
        else {
            panic!()
        };
        assert!(v.preview);
        let confirmed = change(card, MaterialEdit::Confirm(v.rows[0].id.clone()));
        assert!(
            matches!(confirmed,ConversationUpdate::Composer(ComposerUpdate::Materials(v)) if !v.blocked)
        );
        let op = Submit {
            selected_skill_token: false,
            feedback: None,
            goal: None,
            op_id: 1,
            expected_turn: None,
            generation: card.draft.generation.clone(),
            version: card.draft.version,
            binding: Binding {
                token: None,
                args: 0..0,
                consume: 0..0,
                follow_up: false,
                key: Key {
                    connection: 1,
                    scope,
                    revision,
                    source: "owner".into(),
                    id: "materials".into(),
                    version: "1".into(),
                },
            },
        };
        if mode == "image-change" {
            let mut setting = op.clone();
            setting.binding.key.id = "model-value".into();
            setting.binding.key.source = models.as_ref().unwrap().source.clone();
            setting.binding.key.version = "b".into();
            assert!(matches!(
                card.composer_request(ComposerAction::Bind(setting.clone()))[0],
                ConversationUpdate::Composer(ComposerUpdate::Bound { accepted: true, .. })
            ));
            assert!(
                card.submit_operation(setting.clone(), &setting.generation, setting.version)
                    .is_empty()
            );
            assert!(card.composer.busy(&card.draft));
            assert!(
                owner
                    .conversation_cross_send(
                        root.path(),
                        &id,
                        "old".into(),
                        cross("old", Append, true)
                    )
                    .is_err()
            );
            let card = owner.conversation_cards.get_mut(&id).unwrap();
            let until = Instant::now() + Duration::from_secs(4);
            let mut redacted = false;
            let mut applied = false;
            let mut new_revision = None;
            while !applied || new_revision.is_none() {
                assert!(Instant::now() < until);
                for update in card.poll_events(false, 64) {
                    match update {
                        ConversationUpdate::Composer(ComposerUpdate::Materials(v)) => {
                            redacted = v.blocked && v.destination.is_empty()
                        }
                        ConversationUpdate::Composer(ComposerUpdate::Result {
                            outcome, ..
                        }) => {
                            assert_eq!(outcome, OperationOutcome::Applied);
                            applied = true;
                        }
                        ConversationUpdate::Composer(ComposerUpdate::Catalog {
                            models: Some(m),
                            revision,
                            ..
                        }) if m.current == "b" => new_revision = Some(revision),
                        _ => {}
                    }
                }
                std::thread::sleep(Duration::from_millis(3));
            }
            assert!(redacted && !card.materials.ready());
            let mut stale = op;
            stale.binding.key.revision = new_revision.unwrap();
            stale.op_id = 2;
            assert!(matches!(
                card.composer_request(ComposerAction::Bind(stale)).last(),
                Some(ConversationUpdate::Composer(ComposerUpdate::Bound {
                    accepted: false,
                    ..
                }))
            ));
            assert!(card.validate_draft_send().is_err());
            card.worker.shutdown()?;
            let frames = std::fs::read_to_string(&log)?;
            assert_eq!(frames.matches("session/set_config_option").count(), 1);
            assert!(!frames.contains("session/prompt"));
            continue;
        }
        assert!(matches!(
            card.composer_request(ComposerAction::Bind(op.clone()))[0],
            ConversationUpdate::Composer(ComposerUpdate::Bound { accepted: true, .. })
        ));
        assert!(
            card.submit_operation(op.clone(), &op.generation, op.version)
                .is_empty()
        );
        assert!(card.composer.busy(&card.draft));
        card.edit_draft(
            "new".into(),
            Some(&[crate::protocol::DraftEdit::Replace {
                start: 0,
                end: 0,
                insert: 3,
                group: 1,
                grouped: false,
            }]),
        )
        .unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        let mut result = None;
        let mut approval = None;
        let mut stop_target = None;
        let mut stopped = false;
        while result.is_none() || (mode == "image-out-of-order" && !stopped) {
            assert!(Instant::now() < until, "{mode}");
            for update in card.poll_events(false, 64) {
                match update {
                    ConversationUpdate::Composer(ComposerUpdate::Catalog {
                        revision,
                        turn: Some(turn),
                        interrupt: true,
                        ..
                    }) if mode == "image-hold" => stop_target = Some((revision, turn)),
                    ConversationUpdate::Envelope(e) => {
                        if let conversation::ConversationEvent::ApprovalRequested {
                            request_id,
                            ..
                        } = e.event
                        {
                            approval = Some((e.meta, request_id));
                        }
                    }
                    ConversationUpdate::Composer(ComposerUpdate::Catalog {
                        revision,
                        turn: Some(turn),
                        interrupt: true,
                        ..
                    }) if mode == "image-out-of-order" => {
                        assert!(
                            card.composer_request(ComposerAction::Stop {
                                scope,
                                revision,
                                expected_turn: turn,
                                op_id: 2
                            })
                            .is_empty()
                        );
                    }
                    ConversationUpdate::Composer(ComposerUpdate::Stopped { outcome, .. }) => {
                        assert_eq!(outcome, OperationOutcome::Accepted);
                        stopped = true;
                    }
                    ConversationUpdate::Composer(ComposerUpdate::Result { outcome, .. }) => {
                        result = Some(outcome)
                    }
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(3));
        }
        let unknown = matches!(mode, "image-hold" | "image-approval");
        assert_eq!(
            result,
            Some(if unknown {
                OperationOutcome::Unknown
            } else {
                OperationOutcome::Accepted
            })
        );
        assert_eq!(card.draft.text, "new");
        assert_eq!(card.materials.occupied(), unknown);
        assert!(!card.materials.ready());
        assert!(
            !card
                .submit_operation(op.clone(), &op.generation, op.version)
                .is_empty()
        );
        if unknown {
            if let Some((meta, request_id)) = approval {
                card.worker
                    .send_command(ConversationWorkerCommand::AnswerApproval {
                        meta,
                        request_id,
                        decision: conversation::ApprovalDecision::Allow {
                            option_id: "yes".into(),
                            updated_input: None,
                        },
                    })?;
            } else {
                let (revision, expected_turn) = stop_target.unwrap();
                assert!(
                    card.composer_request(ComposerAction::Stop {
                        scope,
                        revision,
                        op_id: 2,
                        expected_turn
                    })
                    .is_empty()
                );
            }
            let mut delivered = 0;
            let mut ended = false;
            let until = Instant::now() + Duration::from_secs(2);
            while !ended || delivered == 0 || (mode == "image-hold" && !stopped) {
                assert!(
                    Instant::now() < until,
                    "missing correlated receipt after {mode}"
                );
                for update in card.poll_events(false, 64) {
                    match update {
                        ConversationUpdate::Composer(ComposerUpdate::Result {
                            op_id: 1,
                            outcome, .. }) => {
                            assert_eq!(outcome, OperationOutcome::Accepted);
                            delivered += 1;
                        }
                        ConversationUpdate::Composer(ComposerUpdate::Stopped { op_id: 2, outcome }) => {
                            assert_eq!(outcome, OperationOutcome::Accepted);
                            stopped = true;
                        }
                        ConversationUpdate::Envelope(e) => {
                            if let conversation::ConversationEvent::TurnEnded { reason, .. } =
                                e.event
                            {
                                assert_eq!(
                                    reason == conversation::TurnEndReason::Interrupted,
                                    mode == "image-hold"
                                );
                                ended = true;
                            }
                        }
                        _ => {}
                    }
                }
                std::thread::sleep(Duration::from_millis(3));
            }
            assert_eq!(delivered, 1);
            assert_eq!(card.draft.text, "new");
            assert!(!card.materials.occupied());
            assert!(!card.materials.check(&id, card.identity.as_deref().unwrap()));
            assert!(!card.composer.busy(&card.draft));
            assert!(matches!(
                card.submit_operation(op.clone(), &op.generation, op.version)[0],
                ConversationUpdate::Composer(ComposerUpdate::Result {
                    outcome: OperationOutcome::Accepted,
                    ..
                })
            ));
        }
        card.worker.shutdown()?;
        let frames = std::fs::read_to_string(&log)?;
        assert_eq!(frames.matches(PNG).count(), 1);
        assert!(!frames.contains("\"text\":\"new\""));
    }
    Ok(())
}

#[test]
fn restored_slash_skill_requires_live_selection_and_the_same_token() -> Result<()> {
    use crate::protocol::{Binding, CommandSource, ComposerAction, ComposerUpdate, DiscoveredCommand,
        Discovery, DraftChoice, Key, Submit};
    let root = tempfile::tempdir()?;
    let id = fixture_id("restored-slash-skill");
    let mut owner = fixture(root.path(), &id, Antigravity)?;
    let card = owner.conversation_cards.get_mut(&id).unwrap();
    card.subscribe();
    // Wait until the fake worker has handled its initial discovery request.
    card.worker.refresh_models(card.worker_generation).recv_timeout(Duration::from_secs(5))?;
    let live = Discovery::Ready(vec![DiscoveredCommand {
        name: "inspect".into(), source: CommandSource::Project, skill_ticket: Some("fresh".into()),
    }]);
    *card.worker.discovery.lock().unwrap() = Some((card.worker_generation, Arc::new(live)));
    let updates = card.subscribe();
    let ConversationUpdate::Composer(ComposerUpdate::Catalog { scope, revision, .. }) = updates[0]
        else { panic!("catalog missing") };
    let sequence = updates.iter().find_map(|u| match u {
        ConversationUpdate::Composer(ComposerUpdate::Discovery { sequence, .. }) => Some(sequence),
        _ => None,
    }).unwrap();
    card.set_draft("/inspect text".into());
    card.draft.view.choice = Some(Box::new(DraftChoice {
        name: "inspect".into(), source: "repo".into(), token: Some(0..8), use_body: false,
    }));
    card.history = draft_edits::History::restored(&card.draft.text);
    let op = Submit {
        selected_skill_token: true, feedback: None, goal: None, op_id: 1, expected_turn: None,
        generation: card.draft.generation.clone(), version: card.draft.version,
        binding: Binding {
            token: Some(0..8), args: 9..13, consume: 0..13, follow_up: false,
            key: Key { connection: 1, scope, revision, source: "repo".into(), id: "acp-skill".into(),
                version: format!("{sequence}:fresh") },
        },
    };
    let bind = |card: &mut ConversationCard, op| matches!(
        card.composer_request(ComposerAction::Bind(op))[0],
        ConversationUpdate::Composer(ComposerUpdate::Bound { accepted: true, .. })
    );
    assert!(!bind(card, Submit { selected_skill_token: false, ..op.clone() }));
    let mut stale = op.clone();
    stale.binding.key.version.push('0');
    assert!(!bind(card, stale));
    let saved = card.draft.view.choice.take().unwrap();
    assert!(!bind(card, op.clone()));
    card.draft.view.choice = Some(Box::new(DraftChoice { source: "user".into(), ..*saved.clone() }));
    assert!(!bind(card, op.clone()));
    card.draft.view.choice = Some(saved);
    card.draft.text = "/inspect te/t".into();
    card.history = draft_edits::History::restored(&card.draft.text);
    assert!(!bind(card, op.clone()));
    card.draft.text = "/inspect text".into();
    card.history = draft_edits::History::restored(&card.draft.text);
    assert!(bind(card, op.clone()));
    assert_eq!(card.history.uncertain, [0]);
    card.draft.view.choice = None;
    assert!(!card.submit_operation(op.clone(), &op.generation, op.version).is_empty());
    assert_eq!(card.draft.text, "/inspect text");
    owner.shutdown()?;
    Ok(())
}

#[test]
fn local_skill_owner_verified_announcement_binds_once() -> Result<()> {
    use crate::protocol::{
        Binding, ComposerAction, ComposerUpdate, Discovery, Key, OperationOutcome, Submit,
    };
    let root = tempfile::tempdir()?;
    #[cfg(windows)]
    let dir = std::path::absolute(root.path())?;
    #[cfg(not(windows))]
    let dir = root.path().canonicalize()?;
    let id = fixture_id("settings-verified-local");
    let mut owner = fixture(&dir, &id, Codex)?;
    let card = owner.conversation_cards.get_mut(&id).unwrap();
    let skill_dir = dir.join(".agents").join("skills").join("fixture-skill");
    std::fs::create_dir_all(&skill_dir)?;
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: fixture-skill\ndescription: Fixture skill\n---\nexample",
    )?;
    let log = start_codex_scenario(card, &dir, &id, "settings-verified-local")?;
    let mut updates = card.subscribe();
    let deadline = Instant::now() + Duration::from_secs(5);
    let (sequence, ticket) = loop {
        card.poll_composer(&mut updates);
        if let Some(hit) = updates.iter().find_map(|update| match update {
            ConversationUpdate::Composer(ComposerUpdate::Discovery {
                sequence,
                snapshot: Discovery::Ready(items),
                ..
            }) => {
                assert!(!serde_json::to_string(items).unwrap().contains("SKILL.md"));
                Some((*sequence, items[0].skill_ticket.clone().unwrap()))
            }
            _ => None,
        }) {
            break hit;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    };
    let (scope, revision) = updates
        .iter()
        .rev()
        .find_map(|update| match update {
            ConversationUpdate::Composer(ComposerUpdate::Catalog {
                scope, revision, ..
            }) => Some((*scope, *revision)),
            _ => None,
        })
        .unwrap();
    card.set_draft("$fixture-skill body".into());
    let op = Submit {
        selected_skill_token: false,
        feedback: None,
        goal: None,
        op_id: 4,
        expected_turn: None,
        generation: card.draft.generation.clone(),
        version: card.draft.version,
        binding: Binding {
            token: Some(0..14),
            args: 15..19,
            consume: 0..19,
            follow_up: false,
            key: Key {
                connection: 1,
                scope,
                revision,
                source: "repo".into(),
                id: "codex-skill".into(),
                version: format!("{sequence}:{ticket}"),
            },
        },
    };
    for case in 0..5 {
        let mut bad = op.clone();
        match case {
            0 => bad.binding.key.scope += 1,
            1 => bad.binding.key.source = "user".into(),
            2 => bad.binding.token = Some(1..14),
            3 => bad.binding.consume = 0..0,
            _ => bad.binding.key.version.push('0'),
        }
        assert!(matches!(
            card.composer_request(ComposerAction::Bind(bad))[0],
            ConversationUpdate::Composer(ComposerUpdate::Bound {
                accepted: false,
                ..
            })
        ));
    }
    assert!(matches!(
        card.composer_request(ComposerAction::Bind(op.clone()))[0],
        ConversationUpdate::Composer(ComposerUpdate::Bound { accepted: true, .. })
    ));
    for _ in 0..2 {
        assert!(
            card.submit_operation(op.clone(), &op.generation, op.version)
                .is_empty()
        );
    }
    loop {
        card.poll_composer(&mut updates);
        if let Some(outcome) = updates.iter().find_map(|u| match u {
            ConversationUpdate::Composer(ComposerUpdate::Result { op_id: 4, outcome, .. }) => {
                Some(*outcome)
            }
            _ => None,
        }) {
            assert_eq!(outcome, OperationOutcome::Accepted);
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(card.draft.text.is_empty());
    card.worker.shutdown()?;
    let wire = std::fs::read_to_string(log)?;
    assert_eq!(wire.matches("turn/start").count(), 1);
    assert!(wire.contains("$fixture-skill body"));
    Ok(())
}

#[test]
fn permission_change_checks_live_grant_and_requires_correlated_readback() -> Result<()> {
    permission_cases(&["late", "empty", "reject"])
}

#[test]
fn claude_permission_sqlite_commits_before_success() -> Result<()> {
    permission_cases(&["early"])
}

#[test]
fn claude_permission_sqlite_unknown_blocks_after_edit() -> Result<()> {
    permission_cases(&["missing"])
}

#[test]
fn claude_permission_sqlite_failed_writes_and_stale_run() -> Result<()> {
    permission_cases(&["failed-start", "failed-finish", "stale-run"])
}

#[test]
fn claude_permission_sqlite_restart_verifies_plan_and_blocks_pending() -> Result<()> {
    permission_cases(&["restart", "crash"])
}

#[test]
fn permission_edit_survives_interrupted_switch() -> Result<()> {
    permission_cases(&["interrupted-edit"])
}

fn pending_edit(d: &ConversationDraft, text: &str, composing: bool) -> ConversationAction {
    ConversationAction::EditDraft {
        view: d.view.clone(),
        generation: d.generation.clone(), version: d.version, request_id: Some(d.version+10),
        edits: None, text: text.into(), composing,
    }
}

fn permission_cases(cases: &[&str]) -> Result<()> {
    use crate::conversation::claude::ClaudeLaunch;
    use crate::protocol::{
        Binding, ClaudeMode, ComposerAction, ComposerUpdate, Key, OperationOutcome::*,
        PermissionFact, Submit,
    };
    for (case, expected) in [
        ("early", Applied),
        ("late", Applied),
        ("empty", Unknown),
        ("reject", Unknown),
        ("missing", Unknown),
        ("failed-start", Unknown),
        ("failed-finish", Unknown),
        ("stale-run", Unknown),
        ("restart", Applied),
        ("crash", Unknown),
        ("interrupted-edit", Unknown),
    ] {
        if !cases.contains(&case) { continue; }
        let root = tempfile::tempdir()?;
        let id = fixture_id("permission");
        let mut owner = super::interrupted_switch_recovery_tests::open_owner_with_card(root.path(), &id)?;
        owner.composer_v1 = true;
        owner.restore_verification_v1 = true;
        owner.conversation_fixtures = false;
        owner.connection.execute("UPDATE sessions SET kind='claude-code' WHERE id=?", [&id])?;
        let record = ConversationModeRecord { conversation_mode: ConversationMode::Conversation, ..Default::default() };
        record.save(root.path(), &id)?;
        let cwd = PathBuf::from(owner.session(&id)?.unwrap().cwd);
        let log = root.path().join("wire");
        let scenario = match case {
            "restart" | "crash" | "interrupted-edit" | "failed-start" | "failed-finish" | "stale-run" => "early",
            other => other,
        };
        let launch = ClaudeLaunch {
                executable: "node".into(),
                args: vec![
                    concat!(
                        env!("CARGO_MANIFEST_DIR"),
                        "/tests/fixtures/claude/fake-claude.cjs"
                    )
                    .into(), "--model".into(), "fixture-model".into(),
                ],
                inherit_env: false,
                env: [
                    ("MATOU_FIXTURE_LOG".into(), log.clone().into_os_string()),
                    (
                        "MATOU_FIXTURE_SCENARIO".into(),
                        format!("checked-permission-{scenario}").into(),
                    ),
                    ("CLAUDE_CONFIG_DIR".into(), cwd.clone().into_os_string()),
                    ("MATOU_FIXTURE_SETTING".into(), "fixture-setting".into()),
                    (
                        "ANTHROPIC_BASE_URL".into(),
                        "https://fixture.invalid".into(),
                    ),
                    ("ANTHROPIC_AUTH_TOKEN".into(), "fixture-token".into()),
                    ("ANTHROPIC_API_KEY".into(), "fixture-key".into()),
                    ("PATH".into(), std::env::var_os("PATH").unwrap()),
                ]
                .into(),
        };
        let plan = |launch, resume_id| conversation::launch::ConversationLaunchPlan::Claude {
            launch,
            resume_id,
            subscriptions: None,
            reserved_id: None,
            settings: Value::Null,
        };
        owner.restore_test_plan = Some(plan(launch.clone(), None));
        owner.apply_conversation_action(root.path(), &id, ConversationAction::Inspect)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !owner.conversation_cards[&id].binding_recorded {
            owner.poll_conversations();
            ensure!(Instant::now() < deadline, "no binding");
            std::thread::sleep(Duration::from_millis(2));
        }
        let card = owner.conversation_cards.get_mut(&id).unwrap();
        card.set_draft("keep me".into());
        for (i, (source, target, mode)) in [
            ("default", "plan", ClaudeMode::Default),
            ("plan", "default", ClaudeMode::Plan),
        ]
        .into_iter()
        .enumerate()
        {
            let card = owner.conversation_cards.get_mut(&id).unwrap();
            let ConversationUpdate::Composer(ComposerUpdate::Catalog {
                scope,
                revision,
                permission,
                ..
            }) = card.subscribe()[0]
            else {
                panic!()
            };
            assert_eq!(permission, Some(PermissionFact::Claude(mode)));
            let op = Submit {
                selected_skill_token: false,
                feedback: None,
                goal: None,
                op_id: i as u64 + 2,
                expected_turn: None,
                generation: card.draft.generation.clone(),
                version: card.draft.version,
                binding: Binding {
                    token: None,
                    args: 0..0,
                    consume: 0..0,
                    follow_up: false,
                    key: Key {
                        connection: 1,
                        scope,
                        revision,
                        source: source.into(),
                        id: "permission-value".into(),
                        version: target.into(),
                    },
                },
            };
            let bind = |card: &mut ConversationCard, op| {
                matches!(
                    card.composer_request(ComposerAction::Bind(op))[0],
                    ConversationUpdate::Composer(ComposerUpdate::Bound { accepted: true, .. })
                )
            };
            if source == "default" {
                let mut dangerous = op.clone();
                dangerous.binding.key.version = "bypassPermissions".into();
                assert!(!card.validates(&dangerous), "the owner rejects a direct high-risk bind");
                dangerous.confirm_policy();
                assert!(card.validates(&dangerous), "an explicit confirmation keeps all other gates");
                dangerous.binding.key.revision -= 1;
                assert!(!card.validates(&dangerous), "confirmation never refreshes a stale ticket");
            }
            let mut bad = op.clone();
            bad.binding.key.version = "unknownMode".into();
            assert!(!bind(card, bad));
            let state = card.state;
            card.state = EngineState::Ready {
                idle: false,
                waiting: true,
                root_running: false,
                background_tasks: 0,
            };
            assert!(!bind(card, op.clone()));
            card.state = state;
            let mut stale = op.clone();
            stale.binding.key.revision -= 1;
            assert!(!bind(card, stale));
            if case == "early" && i == 0 {
                let mut expired = op.clone();
                expired.op_id = 1;
                assert!(bind(card, expired.clone()));
                for waiting in [true, false] {
                    card.state = EngineState::Ready {
                        idle: !waiting, waiting, root_running: false, background_tasks: 0,
                    };
                    let result = card.submit_operation(expired.clone(), &expired.generation, expired.version);
                    assert!(matches!(result.as_slice(), [ConversationUpdate::Composer(
                        ComposerUpdate::Result { outcome: Rejected, .. }
                    )]), "an expired confirmation cannot be replayed");
                }
                card.state = state;
            }
            assert!(bind(card, op.clone()), "{case}: {target}");
            if case == "failed-start" {
                owner.connection.execute_batch("CREATE TRIGGER fail_start BEFORE UPDATE ON provider_bindings BEGIN SELECT RAISE(ABORT, 'blocked'); END;")?;
            }
            let immediate = owner.apply_conversation_action(root.path(), &id, ConversationAction::SubmitDraft {
                    generation: op.generation.clone(), version: op.version, operation: Some(op.clone()),
                })?;
            if case == "failed-start" {
                assert!(matches!(immediate.as_slice(), [ConversationUpdate::Composer(ComposerUpdate::Result {outcome: Unknown, ..}), ConversationUpdate::Restore(RestoreStatus::Blocked(_))]));
                assert!(owner.conversation_cards[&id].validate_draft_send().is_err());
                break;
            }
            assert!(immediate.is_empty());
            assert!(sessions::claude_binding(&owner.connection, &id)?.unwrap().metadata["claudePermissionPending"].is_string());
            if case == "interrupted-edit" {
                let d = owner.conversation_cards[&id].draft.clone();
                let updates = owner.apply_conversation_action(root.path(), &id, pending_edit(&d, "latest", false))?;
                assert!(matches!(updates.as_slice(), [ConversationUpdate::DraftEdited { accepted:true, .. }]));
                let saved = ConversationModeRecord::load(root.path(), &id)?.draft.unwrap();
                assert_eq!(saved.text, "latest");
                // Simulate a disk refusing the atomic replacement after load.
                let broken = root.path().join("not-a-directory");
                std::fs::write(&broken, "blocked")?;
                let failure = draft_edits::edit_pending_permission(
                    &broken, &id, ConversationModeRecord::load(root.path(), &id)?,
                    owner.conversation_cards.get_mut(&id), pending_edit(&saved, "not saved", false),
                );
                assert!(matches!(failure.as_slice(), [ConversationUpdate::Error { .. },
                    ConversationUpdate::DraftEdited { accepted: false, draft, .. }]
                    if draft.version == saved.version && draft.text == saved.text));
                assert_eq!(owner.conversation_cards[&id].draft.version, saved.version);
                let _ = owner.apply_conversation_action(root.path(), &id, pending_edit(&saved, "preedit", true))?;
                assert_eq!(ConversationModeRecord::load(root.path(), &id)?.draft.unwrap().text, "latest");
                break;
            }
            if case == "crash" { break; }
            if case == "failed-finish" {
                owner.connection.execute_batch("CREATE TRIGGER fail_finish BEFORE UPDATE ON provider_bindings BEGIN SELECT RAISE(ABORT, 'blocked'); END;")?;
            }
            if case == "stale-run" {
                owner.connection.execute("UPDATE session_runs SET runtime_generation='stale' WHERE session_id=?", [&id])?;
            }
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                let updates = owner.poll_conversations();
                if let Some(result) = updates.iter().find_map(|u| match u {
                    OwnerEvent::Conversation { update: ConversationUpdate::Composer(ComposerUpdate::Result { outcome, .. }), .. } => {
                        Some(*outcome)
                    }
                    _ => None,
                }) {
                    assert_eq!(result, expected, "{case}");
                    break;
                }
                assert!(Instant::now() < deadline, "{case}");
                std::thread::sleep(Duration::from_millis(2));
            }
            let card = owner.conversation_cards.get_mut(&id).unwrap();
            assert_eq!(card.draft.text, "keep me");
            assert!(!bind(card, op));
            let observed = match expected {
                Applied if target == "plan" => Some(ClaudeMode::Plan),
                Applied | Rejected => Some(ClaudeMode::Default),
                _ => None,
            }
            .map(PermissionFact::Claude);
            assert_eq!(
                card.gate.current.as_ref().unwrap().facts.permission,
                observed,
                "{case}"
            );
            if expected == Unknown {
                let edit = pending_edit(&card.draft, "edited", false);
                let ack = owner.apply_conversation_action(root.path(), &id, edit)?;
                assert!(matches!(ack.as_slice(), [ConversationUpdate::DraftEdited { accepted: true, .. }]));
                assert_eq!(ConversationModeRecord::load(root.path(), &id)?.draft.unwrap().text, "edited");
                let card = owner.conversation_cards.get_mut(&id).unwrap();
                assert!(card.validate_draft_send().is_err());
                assert!(card.submit("edited".into(), None, SendIntent::NewTurn, true).is_err());
                let switch = owner.apply_conversation_action(root.path(), &id,
                    ConversationAction::SetMode { mode: ConversationMode::Terminal })?;
                assert!(matches!(switch.as_slice(), [ConversationUpdate::SwitchFailed(_)]));
                assert_eq!(owner.conversation_cards[&id].draft.text, "edited");
            } else {
                let metadata = sessions::claude_binding(&owner.connection, &id)?.unwrap().metadata;
                assert_eq!(metadata["restore_baseline"]["facts"]["permission"], json!(observed));
                assert_eq!(metadata["permissionMode"], if expected == Applied {target} else {source});
            }
            if expected != Applied || case == "restart" {
                break;
            }
        }
        if case == "restart" { owner.save_quit_drafts(root.path())?; }
        let native = owner.conversation_cards[&id].identity.clone().unwrap();
        let card = owner.conversation_cards.remove(&id).unwrap();
        card.worker.shutdown()?;
        if matches!(case, "restart" | "crash") {
            owner.finish_conversation_run(&id, &card)?;
            owner.shutdown()?;
            drop(owner);
            let BootstrapResult::Writable {connection, ownership, ..} = startup::open(root.path(), &Uuid::new_v4().to_string())?
                else { anyhow::bail!("restart") };
            let mut reopened = ShellOwner::new(connection, ownership, || Uuid::new_v4().to_string())?;
            reopened.composer_v1 = true;
            reopened.restore_verification_v1 = true;
            reopened.conversation_fixtures = false;
            let project: String = cwd.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() {c} else {'-'}).collect();
            let folder = cwd.join("projects").join(project);
            std::fs::create_dir_all(&folder)?;
            std::fs::write(folder.join(format!("{native}.jsonl")), "{}\n")?;
            for ignore in [true, false] {
                let mut peer = launch.clone();

                if ignore { peer.env.insert("MATOU_FIXTURE_SCENARIO".into(), "checked-permission-ignore".into()); }
                reopened.restore_test_plan = Some(plan(peer, Some(native.clone())));
                let action = if ignore { ConversationAction::Inspect } else { ConversationAction::Retry };
                let updates = reopened.apply_conversation_action(root.path(), &id, action)?;
                let expected_text = if case == "crash" && !ignore { "offline" } else { "keep me" };
                assert!(updates.iter().any(|u| matches!(u, ConversationUpdate::Draft(d) if d.text == expected_text)));
                let deadline = Instant::now() + Duration::from_secs(6);
                while let Some(card) = reopened.conversation_cards.get(&id) {
                    if card.binding_recorded || matches!(card.gate.status, Some(RestoreStatus::Blocked(_))) { break; }
                    ensure!(Instant::now() < deadline, "restart failed: {:?}", card.gate.status);
                    reopened.poll_conversations();
                    std::thread::sleep(Duration::from_millis(2));
                }
                if case == "crash" {
                    let d = reopened.conversation_cards.get(&id).map(|c| c.draft.clone())
                        .unwrap_or(ConversationModeRecord::load(root.path(), &id)?.draft.unwrap());
                    let text = if ignore { "offline" } else { "" };
                    let edits = reopened.apply_conversation_action(root.path(), &id, pending_edit(&d, text, false))?;
                    assert!(matches!(edits.as_slice(), [ConversationUpdate::DraftEdited { accepted:true, .. }]), "{edits:?}");
                    let saved = ConversationModeRecord::load(root.path(), &id)?.draft.unwrap();
                    assert_eq!(saved.text, text);
                    assert!(saved.version > d.version);
                    let stale = reopened.apply_conversation_action(root.path(), &id, pending_edit(&d, "stale", false))?;
                    assert!(stale.iter().any(|u|matches!(u, ConversationUpdate::DraftEdited {accepted:false,..})));
                    assert!(reopened.claude_binding(&id)?.unwrap().metadata["claudePermissionPending"].is_string());
                    let submit = reopened.apply_conversation_action(root.path(), &id, ConversationAction::SubmitDraft {
                        generation: saved.generation, version: saved.version, operation: None,
                    });
                    assert!(submit.is_err() || matches!(submit.unwrap().as_slice(), [ConversationUpdate::Error { .. }]));
                }
                if case == "crash" || ignore {
                    assert!(!reopened.conversation_cards.get(&id).is_some_and(|c| c.binding_recorded));
                } else {
                    let active = &reopened.conversation_cards[&id];
                    assert!(active.binding_recorded && active.validate_draft_send().is_ok());
                    assert_eq!(active.identity.as_ref(), Some(&native));
                    assert_eq!(active.worker.models.lock().unwrap().permission,
                        Some((active.worker_generation, PermissionFact::Claude(ClaudeMode::Plan))));
                    assert_eq!(active.gate.current.as_ref().unwrap().facts.permission, Some(PermissionFact::Claude(ClaudeMode::Plan)));
                }
            }
            if case == "crash" {
                let mut peer = launch.clone();
                peer.env.insert("MATOU_FIXTURE_SCENARIO".into(), "checked-permission-repaired".into());
                reopened.restore_test_plan = Some(plan(peer, Some(native.clone())));
                reopened.apply_conversation_action(root.path(), &id, ConversationAction::Retry)?;
                let deadline = Instant::now() + Duration::from_secs(5);
                while !reopened.conversation_cards[&id].binding_recorded {
                    ensure!(Instant::now() < deadline, "repair failed");
                    reopened.poll_conversations();
                    if let Some(RestoreStatus::Confirm { nonce, .. }) = reopened.conversation_cards[&id].gate.status.clone() {
                        reopened.apply_conversation_action(root.path(), &id, ConversationAction::DecideRestore { nonce, accept:true })?;
                    }
                    std::thread::sleep(Duration::from_millis(3));
                }
                assert!(reopened.conversation_cards[&id].draft.text.is_empty(), "explicit clear survived repair");
                let metadata = reopened.claude_binding(&id)?.unwrap().metadata;
                assert!(metadata["claudePermissionPending"].is_null());
                assert_eq!(metadata["permissionMode"], "plan");
            }
            reopened.shutdown_conversations(true)?;
        }
        let wire = std::fs::read_to_string(log)?;
        assert_eq!(
            wire.matches("set_permission_mode").count(),
            if case == "failed-start" { 0 } else if expected == Applied && case != "restart" { 2 } else { 1 }
        );
        assert!(!wire.contains("keep me"));
        assert!(!wire.contains("offline") && !wire.contains("latest") && !wire.contains("edited"));
    }
    Ok(())
}

#[test]
#[ignore = "requires MATOU_TEST_AGY, empty test home and network isolation"]
fn isolated_native_acp_cold_settings() -> Result<()> {
    use conversation::launch::ConversationLaunchPlan;
    let cli = std::path::PathBuf::from(std::env::var_os("MATOU_TEST_AGY").unwrap());
    let root = tempfile::tempdir()?;
    let id = fixture_id("cold");
    let mut owner = super::interrupted_switch_recovery_tests::open_owner_with_card(root.path(), &id)?;
    owner.composer_v1 = true;
    owner.restore_verification_v1 = true;
    owner.conversation_fixtures = false;
    owner.connection.execute("UPDATE sessions SET kind='antigravity' WHERE id=?", [&id])?;
    ConversationModeRecord {
        conversation_mode: ConversationMode::Conversation, ..Default::default()
    }.save(root.path(), &id)?;
    let mut resume_id = None;
    for pass in 0..=2 {
        owner.restore_test_plan = Some(ConversationLaunchPlan::Antigravity {
            agent: agent_client_protocol::AcpAgentConfig::new(cli.clone()).args(["acp".to_owned()]),
            executable: cli.clone(), args: vec!["acp".into()], environment: Default::default(),
            limitations: vec![], resume_id: resume_id.clone(),
            preferences: Value::Null, initial_model: None, initial_effort: None, initial_mode: None,
            hot_sync: None, transports: None,
        });
        owner.apply_conversation_action(root.path(), &id, ConversationAction::Inspect)?;
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            owner.poll_conversations();
            let card = &owner.conversation_cards[&id];
            if card.binding_recorded { break; }
            ensure!(Instant::now() < deadline && card.gate.stopping.is_none()
                && !matches!(card.gate.status, Some(RestoreStatus::Blocked(_) | RestoreStatus::Confirm{..})),
                "pass {pass} {:?} {:?} live {:?}", card.gate.status, card.gate.stopping,
                card.worker.models.lock().unwrap().permission);
            std::thread::sleep(Duration::from_millis(2));
        }
        let mut card = owner.conversation_cards.remove(&id).unwrap();
        card.set_draft("keep me".to_owned());
        card.worker.shutdown()?;
        owner.finish_conversation_run(&id, &card)?;
        let binding = sessions::antigravity_binding(&owner.connection, &id)?.unwrap();
        let mut metadata = binding.metadata;
        let facts = &mut metadata["restore_baseline"]["facts"];
        if pass == 0 {
            // Seed a prior session choice without ever issuing a prompt.
            resume_id = Some(binding.provider_session_id);
            facts["model"] = json!("gemini-3.8-flash");
            facts["effort"] = json!("medium");
            facts["permission"]["Antigravity"] = json!("Plan");
            owner.connection.execute("UPDATE provider_bindings SET metadata_json=? WHERE session_id=?",
                (metadata.to_string(), &id))?;
        } else {
            assert_eq!(resume_id.as_ref(), Some(&binding.provider_session_id));
            assert_eq!(facts["model"], "gemini-3.8-flash");
            assert_eq!(facts["effort"], "medium");
            assert_eq!(facts["permission"]["Antigravity"], "Plan");
        }
    }
    owner.shutdown()?;
    Ok(())
}

#[test]
fn acp_permission_owner_roundtrip_and_interrupted_restore() -> Result<()> {
    use crate::protocol::{
        AgMode, Binding, ComposerAction, ComposerUpdate, Key, OperationOutcome::*, PermissionFact,
        Submit,
    };
    for case in [
        "commands", "ok", "missing", "restart", "restart-approval", "restart-effort",
        "restart-single", "restart-before", "restart-model", "restart-route", "restart-missing",
        "restart-load-model", "restart-load-effort", "restart-load-both", "restart-load-retired",
        "restart-load-drift", "restart-wrong-session",
    ] {
        let root = tempfile::tempdir()?;
        let id = fixture_id("permission");
        let mut owner =
            super::interrupted_switch_recovery_tests::open_owner_with_card(root.path(), &id)?;
        owner.composer_v1 = true;
        owner.restore_verification_v1 = true;
        owner.conversation_fixtures = false;
        owner
            .connection
            .execute("UPDATE sessions SET kind='antigravity' WHERE id=?", [&id])?;
        let record = ConversationModeRecord {
            conversation_mode: ConversationMode::Conversation,
            ..Default::default()
        };
        record.save(root.path(), &id)?;
        let log = root.path().join("wire");
        let plan =
            |scenario: &str, resume_id| conversation::launch::ConversationLaunchPlan::Antigravity {
                agent: agent_client_protocol::AcpAgent::from_args([
                    "node",
                    "-e",
                    include_str!("../../tests/fixtures/composer-acp.cjs"),
                    log.to_str().unwrap(),
                    &format!("permission-{scenario}"),
                ])
                .unwrap()
                .into_config(),
                executable: "node".into(),
                args: vec![],
                environment: Default::default(),
                limitations: vec![],
                resume_id,
                preferences: Value::Null,
                initial_model: None,
                initial_effort: None,
                initial_mode: None,
                hot_sync: None,
                transports: None,
            };
        owner.restore_test_plan = Some(plan(case, None));
        owner.apply_conversation_action(root.path(), &id, ConversationAction::Inspect)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !owner.conversation_cards[&id].binding_recorded {
            owner.poll_conversations();
            ensure!(Instant::now() < deadline, "no binding");
            std::thread::sleep(Duration::from_millis(2));
        }
        if case == "commands" {
            let card = &owner.conversation_cards[&id];
            card.worker.discover(card.worker_generation, false);
            loop {
                owner.poll_conversations();
                let card = &owner.conversation_cards[&id];
                let menu = card.worker.models.lock().unwrap().clone();
                if card.worker.discovery.lock().unwrap().as_ref().is_some_and(|(_, commands)| {
                    matches!(commands.as_ref(), crate::protocol::Discovery::Ready(rows)
                        if rows.iter().any(|row| row.name == "help"))
                }) {
                    // Slash announcements cannot alter the model or grant images.
                    assert!(menu.model.is_some() && menu.permission.is_some());
                    assert!(menu.workspace.as_ref().is_some_and(|w| !w.images && w.session == "s"));
                    assert!(menu.material_scope.is_some() && menu.permission_source == menu.material_scope);
                    break;
                }
                assert!(Instant::now() < deadline, "no command announcement");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let terminal_permission = sessions::antigravity_binding(&owner.connection, &id)?
            .unwrap()
            .metadata["permissionMode"]
            .clone();
        let card = owner.conversation_cards.get_mut(&id).unwrap();
        card.set_draft("keep me".into());
        for (i, (source, target, mode)) in [
            ("default", "plan", AgMode::Default),
            ("plan", "default", AgMode::Plan),
        ]
        .into_iter()
        .enumerate()
        {
            let card = owner.conversation_cards.get_mut(&id).unwrap();
            let ConversationUpdate::Composer(ComposerUpdate::Catalog {
                scope,
                revision,
                permission,
                ..
            }) = card.subscribe()[0]
            else {
                panic!()
            };
            assert_eq!(permission, Some(PermissionFact::Antigravity(mode)));
            let op = Submit {
                selected_skill_token: false,
                feedback: None,
                goal: None,
                op_id: i as u64 + 2,
                expected_turn: None,
                generation: card.draft.generation.clone(),
                version: card.draft.version,
                binding: Binding {
                    token: None,
                    args: 0..0,
                    consume: 0..0,
                    follow_up: false,
                    key: Key {
                        connection: 1,
                        scope,
                        revision,
                        source: source.into(),
                        id: "permission-value".into(),
                        version: target.into(),
                    },
                },
            };
            let bind = |card: &mut ConversationCard, op| {
                matches!(
                    card.composer_request(ComposerAction::Bind(op))[0],
                    ConversationUpdate::Composer(ComposerUpdate::Bound { accepted: true, .. })
                )
            };
            let mut bad = op.clone();
            bad.binding.key.version = "bypassPermissions".into();
            assert!(!bind(card, bad));
            let state = card.state;
            card.state = EngineState::Ready {
                idle: false,
                waiting: true,
                root_running: false,
                background_tasks: 0,
            };
            assert!(!bind(card, op.clone()));
            card.state = state;
            let mut stale = op.clone();
            stale.binding.key.revision -= 1;
            assert!(!bind(card, stale));
            assert!(bind(card, op.clone()));
            let immediate = owner.apply_conversation_action(
                root.path(),
                &id,
                ConversationAction::SubmitDraft {
                    generation: op.generation.clone(),
                    version: op.version,
                    operation: Some(op.clone()),
                },
            )?;
            assert!(immediate.is_empty());
            let metadata = |owner: &ShellOwner| {
                sessions::antigravity_binding(&owner.connection, &id)
                    .unwrap()
                    .unwrap()
                    .metadata
            };
            assert!(metadata(&owner)["acpPermissionPending"].is_string());
            let expected = if case == "missing" { Unknown } else { Applied };
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                let updates = owner.poll_conversations();
                if let Some(result) = updates.iter().find_map(|u| match u {
                    OwnerEvent::Conversation { update: ConversationUpdate::Composer(ComposerUpdate::Result { outcome, .. }), .. } => {
                        Some(*outcome)
                    }
                    _ => None,
                }) {
                    assert_eq!(result, expected, "{case}");
                    break;
                }
                assert!(Instant::now() < deadline, "{case}");
                std::thread::sleep(Duration::from_millis(2));
            }
            let card = owner.conversation_cards.get_mut(&id).unwrap();
            assert_eq!(card.draft.text, "keep me");
            assert!(!bind(card, op));
            let metadata = metadata(&owner);
            assert_eq!(metadata["permissionMode"], terminal_permission);
            if expected == Unknown {
                assert!(owner.conversation_cards[&id].validate_draft_send().is_err());
                assert!(metadata["acpPermissionPending"].is_string());
                let card = owner.conversation_cards.remove(&id).unwrap();
                card.worker.shutdown()?;
                owner.finish_conversation_run(&id, &card)?;
                let edit = pending_edit(&card.draft, "offline", false);
                let updates = owner.apply_conversation_action(root.path(), &id, edit)?;
                assert!(matches!(
                    updates.as_slice(),
                    [ConversationUpdate::DraftEdited { accepted: true, .. }]
                ));
                assert_eq!(
                    ConversationModeRecord::load(root.path(), &id)?
                        .draft
                        .unwrap()
                        .text,
                    "offline"
                );
                assert!(!owner.conversation_cards.contains_key(&id));
                owner.restore_test_plan = Some(plan("ok", Some("s".into())));
                owner.apply_conversation_action(root.path(), &id, ConversationAction::Retry)?;
                let deadline = Instant::now() + Duration::from_secs(5);
                while !matches!(
                    owner.conversation_cards[&id].gate.status,
                    Some(RestoreStatus::Blocked(_))
                ) {
                    assert!(!owner.conversation_cards[&id].binding_recorded);
                    owner.poll_conversations();
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(5));
                }
                owner.restore_test_plan = Some(plan("plan", Some("s".into())));
                owner.apply_conversation_action(root.path(), &id, ConversationAction::Retry)?;
                let deadline = Instant::now() + Duration::from_secs(5);
                let nonce = loop {
                    owner.poll_conversations();
                    let card = &owner.conversation_cards[&id];
                    assert!(card.validate_draft_send().is_err());
                    if let Some(RestoreStatus::Confirm { nonce, .. }) = &card.gate.status {
                        break nonce.clone();
                    }
                    ensure!(
                        Instant::now() < deadline,
                        "expected plan confirmation: {:?}",
                        card.gate.status
                    );
                    std::thread::sleep(Duration::from_millis(5));
                };
                owner.apply_conversation_action(
                    root.path(),
                    &id,
                    ConversationAction::DecideRestore {
                        nonce,
                        accept: true,
                    },
                )?;
                while !owner.conversation_cards[&id].binding_recorded {
                    owner.poll_conversations();
                    ensure!(Instant::now() < deadline, "recovery failed");
                    std::thread::sleep(Duration::from_millis(5));
                }
                let recovered = sessions::antigravity_binding(&owner.connection, &id)?
                    .unwrap()
                    .metadata;
                assert!(recovered["acpPermissionPending"].is_null());
                assert_eq!(
                    recovered["restore_baseline"]["facts"]["permission"]["Antigravity"],
                    "Plan"
                );
                assert_eq!(owner.conversation_cards[&id].draft.text, "offline");
                break;
            }
            if case.starts_with("restart") {
                owner.save_quit_drafts(root.path())?;
                let card = owner.conversation_cards.remove(&id).unwrap();
                card.worker.shutdown()?;
                owner.finish_conversation_run(&id, &card)?;
                owner.composer_v1 = false;
                owner.restore_verification_v1 = false;
                let mut resume = plan(case.strip_prefix("restart-").unwrap_or("ok"), Some("s".into()));
                if let conversation::launch::ConversationLaunchPlan::Antigravity { environment, .. } = &mut resume
                    && case == "restart-route"
                {
                    environment.insert("HOME".into(), root.path().into());
                }
                owner.restore_test_plan = Some(resume);
                owner.apply_conversation_action(root.path(), &id, ConversationAction::Inspect)?;
                assert!(
                    !owner.conversation_cards.contains_key(&id),
                    "legacy client bypassed plan"
                );
                owner.composer_v1 = true;
                owner.restore_verification_v1 = true;
                owner.apply_conversation_action(root.path(), &id, ConversationAction::Inspect)?;
                let deadline = Instant::now() + Duration::from_secs(5);
                let exact = matches!(case, "restart" | "restart-load-model"
                    | "restart-load-effort" | "restart-load-both");
                loop {
                    let card = &owner.conversation_cards[&id];
                    if matches!(card.gate.status, Some(RestoreStatus::Blocked(_))) {
                        assert!(!exact && case != "restart-load-retired", "{case}: {:?}", card.gate.status);
                        break;
                    }
                    if let Some(RestoreStatus::Confirm { model, permission, .. }) = &card.gate.status {
                        assert_eq!(case, "restart-load-retired");
                        assert_eq!(*model, Some(["a".into(), "b".into()]));
                        assert!(permission.is_none() && !card.binding_recorded);
                        assert!(card.validate_draft_send().is_err());
                        break;
                    }
                    if card.binding_recorded {
                        assert!(exact, "{case}");
                        assert_eq!(card.gate.status, Some(RestoreStatus::Restored));
                        let now = &card.gate.current.as_ref().unwrap().facts;
                        assert_eq!(now.model.as_deref(), Some("a"));
                        assert_eq!(now.effort.as_deref(), Some("a"));
                        assert_eq!(card.worker.models.lock().unwrap().permission.map(|p| p.1),
                            Some(PermissionFact::Antigravity(AgMode::Plan)));
                        assert!(card.validate_draft_send().is_ok());
                        break;
                    }
                    assert!(card.validate_draft_send().is_err());
                    owner.poll_conversations();
                    ensure!(Instant::now() < deadline, "restore did not settle: {case}");
                    std::thread::sleep(Duration::from_millis(5));
                }
                let wire = std::fs::read_to_string(&log)?;
                let expected: &[&str] = match case {
                    "restart-single" | "restart-before" | "restart-route" => &["mode"],
                    "restart-load-model" | "restart-load-drift" => &["mode", "mode", "model"],
                    "restart-load-effort" => &["mode", "mode", "thought_level"],
                    "restart-load-both" => &["mode", "mode", "model", "thought_level"],
                    _ => &["mode", "mode"],
                };
                assert_eq!(wire.lines().count(), expected.len(), "{case}");
                for (line, &key) in wire.lines().zip(expected) {
                    let frame: Value = serde_json::from_str(line)?;
                    assert_eq!(frame["method"], "session/set_config_option");
                    let value = if key == "mode" { "plan" } else { "a" };
                    assert_eq!(frame["params"], json!({"sessionId":"s","configId":key,"value":value}));
                }
                assert_eq!(owner.conversation_cards[&id].draft.text, "keep me");
                break;
            }
            assert!(metadata["acpPermissionPending"].is_null());
            assert_eq!(
                metadata["restore_baseline"]["facts"]["permission"]["Antigravity"],
                if i == 0 { "Plan" } else { "Default" }
            );
        }
        owner.shutdown()?;
    }
    Ok(())
}
