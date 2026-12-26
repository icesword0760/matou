//! Opt-in provider contract. The runner supplies an isolated profile, a
//! loopback-only service with deterministic replies, and a network boundary.
//! Never use a developer's daily HOME, workspace, credentials or cloud models.
//! See runtime/tests/fixtures/conversation_roundtrip.py for the macOS runner.
use super::*;

const ID: &str = "continuation-test";
fn poll(owner: &mut ShellOwner, id: &str, done: impl Fn(&ShellOwner) -> bool) -> Result<()> {
    let end = Instant::now() + Duration::from_secs(35);
    loop {
        for event in owner.poll_conversations() {
            if let OwnerEvent::Conversation { update, .. } = event {
                match update {
                    ConversationUpdate::Error { code, message } => {
                        anyhow::bail!("{code}: {message}")
                    }
                    ConversationUpdate::Composer(ComposerUpdate::Continuation(Update::Error(
                        e,
                    ))) => anyhow::bail!("{e}"),
                    ConversationUpdate::Restore(RestoreStatus::Blocked(reason)) => {
                        anyhow::bail!("blocked {reason:?}")
                    }
                    ConversationUpdate::Envelope(e)
                        if matches!(e.event, conversation::ConversationEvent::Error { .. }) =>
                    {
                        anyhow::bail!("provider turn failed: {:?}", e.event)
                    }
                    _ => {}
                }
            }
        }
        if done(owner) {
            return Ok(());
        }
        let card = &owner.conversation_cards[id];
        ensure!(
            Instant::now() < end,
            "no response: {:?} {:?} {:?}, rows {}",
            card.state,
            card.gate.status,
            card.start_error,
            owner.continuity_window(card, false).visible().len()
        );
        std::thread::sleep(Duration::from_millis(16));
    }
}

fn connect(owner: &mut ShellOwner, root: &Path, id: &str) -> Result<()> {
    let initial = owner.apply_conversation_action(root, id, ConversationAction::Inspect)?;
    for item in initial {
        if let ConversationUpdate::Error { code, message } = item {
            anyhow::bail!("inspect {code}: {message}");
        }
    }
    owner.apply_conversation_action(
        root,
        id,
        ConversationAction::Composer(crate::protocol::ComposerAction::Refresh),
    )?;
    ensure!(
        owner.conversation_cards.contains_key(id),
        "connection not established"
    );
    poll(owner, id, |o| {
        let c = &o.conversation_cards[id];
        c.binding_recorded
            && matches!(c.state, EngineState::Ready { idle: true, .. })
            && c.composer.scope != 0
            && !c.gate.locked()
    })?;
    let c = &owner.conversation_cards[id];
    eprintln!(
        "opened {}: resume={} projection={} gap={} visible={}",
        c.spec.card_id,
        c.resume_expected.is_some(),
        c.replay_source.is_some(),
        owner.continuity_window(c, false).partial,
        owner.continuity_window(c, false).visible().len()
    );
    Ok(())
}

fn send(owner: &mut ShellOwner, root: &Path, id: &str, text: &str, answer: &str) -> Result<()> {
    let c = owner.conversation_cards.get_mut(id).unwrap();
    c.set_draft(text.into());
    let version = c.draft.version;
    let generation = c.draft.generation.clone();
    let out = owner.apply_conversation_action(
        root,
        id,
        ConversationAction::SubmitDraft {
            version,
            generation,
            operation: None,
        },
    )?;
    for item in out {
        if let ConversationUpdate::Error { code, message } = item {
            anyhow::bail!("{code}: {message}")
        }
    }
    poll(owner, id, |o| {
        let c = &o.conversation_cards[id];
        c.binding_recorded
            && c.pending.is_none()
            && matches!(c.state, EngineState::Ready { idle: true, .. })
            && o.continuity_window(c, false)
                .visible()
                .last()
                .is_some_and(|l| !l.user && l.text.trim() == answer)
    })?;
    eprintln!("confirmed provider response {answer}");
    Ok(())
}

fn reopen(owner: &mut ShellOwner, root: &Path, id: &str) -> Result<()> {
    owner.save_quit_drafts(root)?;
    let card = owner.conversation_cards.remove(id).unwrap();
    card.worker.shutdown()?;
    owner.finish_conversation_run(id, &card)?;
    owner.conversation_timelines.remove(id);
    drop(card);
    connect(owner, root, id)
}

#[test]
#[ignore = "requires a disposable directory with isolated native CLIs and a deterministic loopback model"]
fn native_history_roundtrip() -> Result<()> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("isolated home required")?;
    let root = home.join("session-fixture");
    ensure!(
        home.join("isolated-continuations").is_file() && !root.exists(),
        "requires an isolated empty profile"
    );
    let kind = std::env::var("MATOU_TEST_HISTORY_PROVIDER")?;
    let mut owner =
        super::super::interrupted_switch_recovery_tests::open_owner_with_card(&root, ID)?;
    owner.composer_v1 = true;
    owner.restore_verification_v1 = true;
    owner.conversation_fixtures = false;
    owner.provider_environment = Some(std::env::vars_os().collect());
    owner.connection.execute(
        "UPDATE sessions SET kind=? WHERE id=?",
        rusqlite::params![kind, ID],
    )?;
    ConversationModeRecord {
        conversation_mode: ConversationMode::Conversation,
        ..Default::default()
    }
    .save(&root, ID)?;
    if std::env::var_os("MATOU_TEST_MCP_INVENTORY").is_some() {
        connect(&mut owner, &root, ID)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let card = &owner.conversation_cards[ID];
            let result = card
                .worker
                .mcp_inventory(card.worker_generation)
                .recv_timeout(Duration::from_secs(12))?;
            if result.as_ref().is_some_and(|list| {
                list.iter().any(|entry| {
                    entry.name == "card-local"
                        && entry.state == crate::protocol::McpState::Connected
                        && entry.tools == Some(1)
                })
            }) {
                eprintln!("confirmed one live server, one tool, no messages");
                break;
            }
            ensure!(Instant::now() < deadline, "unverified server: {result:?}");
            std::thread::sleep(Duration::from_millis(300));
            owner.poll_conversations();
        }
        owner.shutdown_conversations(true)?;
        return Ok(());
    }
    if std::env::var_os("MATOU_TEST_IMPORT").is_some() {
        return text_import(&mut owner, &root, &kind);
    }
    let isolated = std::env::var_os("MATOU_TEST_WORKTREE").is_some();
    if isolated {
        let cwd = root.join("workspace");
        let repo = git2::Repository::init(&cwd)?;
        let file = cwd.join("demo.txt");
        std::fs::write(&file, "committed-original\n")?;
        let mut index = repo.index()?;
        index.add_path(Path::new("demo.txt"))?;
        index.write()?;
        let tree = repo.find_tree(index.write_tree()?)?;
        let author = git2::Signature::now("Isolation Test", "fixture@example.invalid")?;
        repo.commit(Some("HEAD"), &author, &author, "initial", &tree, &[])?;
        std::fs::write(file, "original-with-private-changes\n")?;
    }
    if std::env::var_os("MATOU_TEST_NATIVE_GOAL").is_some() {
        connect(&mut owner, &root, ID)?;
        return native_goal(&mut owner, &root, kind == "claude-code");
    }
    if std::env::var_os("MATOU_TEST_PROJECT_SKILL").is_some() {
        let parent = if kind == "claude-code" {
            ".claude"
        } else {
            ".agents"
        };
        let folder = root
            .join("workspace")
            .join(parent)
            .join("skills")
            .join("review-example");
        std::fs::create_dir_all(&folder)?;
        let path = folder.join("SKILL.md");
        let content = "---\nname: review-example\ndescription: Project fixture\n---\nRead this without executing it.";
        if kind != "claude-code" {
            std::fs::write(&path, content)?;
        }
        connect(&mut owner, &root, ID)?;
        let scope = owner.conversation_cards[ID].composer.scope;
        let request =
            |o: &mut ShellOwner, key: Option<(String, String)>| -> Result<Option<String>> {
                let c = o.conversation_cards.get_mut(ID).unwrap();
                let r = c.worker.skill_text(c.worker_generation, key);
                Ok(r.recv_timeout(Duration::from_secs(8))?)
            };
        if kind == "claude-code" {
            std::fs::write(&path, content)?;
            let reload = request(&mut owner, None)?;
            ensure!(reload.as_deref() == Some(""), "skills not reloaded");
        }
        let mut target = None;
        let timeout = Instant::now() + Duration::from_secs(8);
        while target.is_none() && Instant::now() < timeout {
            owner.poll_conversations();
            let card = &owner.conversation_cards[ID];
            let projection = card.worker.discovery.lock().unwrap().clone();
            if let Some((_, data)) = projection
                && let crate::protocol::Discovery::Ready(items) = data.as_ref()
            {
                target = items
                    .iter()
                    .find(|item| item.name == "review-example")
                    .and_then(|i| i.skill_ticket.clone());
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        let Some(ticket) = target else {
            let card = &owner.conversation_cards[ID];
            eprintln!(
                "skill catalog={:?}",
                card.worker
                    .discovery
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|(_, items)| match items.as_ref() {
                        crate::protocol::Discovery::Ready(items) => items
                            .iter()
                            .filter(|i| i.name == "review-example")
                            .map(|i| format!("{:?}", i.source))
                            .collect::<Vec<_>>(),
                        _ => vec![],
                    })
            );
            anyhow::bail!("no verified project skill");
        };
        let skill = ("review-example".to_string(), ticket);
        let text = request(&mut owner, Some(skill.clone()))?.context("no skill body")?;
        ensure!(text.contains("Read this without executing it."));
        std::fs::write(&path, content.replace("Read", "Updated"))?;
        ensure!(
            request(&mut owner, Some(skill.clone()))?.is_none(),
            "stale preview"
        );
        std::fs::remove_file(&path)?;
        if kind == "claude-code" {
            ensure!(request(&mut owner, None)?.is_some());
        }
        ensure!(request(&mut owner, Some(skill))?.is_none());
        ensure!(owner.conversation_cards[ID].composer.scope == scope);
        owner.shutdown_conversations(true)?;
        eprintln!("confirmed body, change, removal, no new session");
        return Ok(());
    }
    if std::env::var_os("MATOU_TEST_PROJECT_HANDOFF").is_some() {
        let skill = root.join("workspace/.agents/skills/old-project-example");
        std::fs::create_dir_all(&skill)?;
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: old-project-example\ndescription: Old workspace example\n---\nDo not transfer.",
        )?;
    }
    connect(&mut owner, &root, ID)?;
    send(&mut owner, &root, ID, "quartzK91", "Ack 1")?;
    if std::env::var_os("MATOU_TEST_HANDOFF_DRAFT").is_some() {
        use crate::handoff::HandoffContentMode;
        use crate::host::{Command, HandoffSubmission, RescueStart, start_handoff_submission};
        let target = if kind == "codex" {
            "antigravity"
        } else {
            "codex"
        };
        owner
            .conversation_cards
            .get_mut(ID)
            .unwrap()
            .set_draft("private unsent draft".into());
        let supplement = "handoff-review cedarN37\n/goal only as text\n@demo $review\n~~~\n/review";
        let key = HandoffPreviewKey::new(
            ID,
            Some(target),
            Some(supplement),
            HandoffContentMode::Brief,
            &root,
        );
        let snapshot = owner
            .prepare_session_handoff(key.clone())
            .context("missing handoff snapshot")?;
        let brief = build_handoff_from_snapshot(snapshot);
        ensure!(
            brief.markdown.contains("quartzK91")
                && !brief.markdown.contains("private unsent draft"),
            "the brief should only include visible prompts"
        );
        let brief = owner.handoff_previews.insert(key, brief, Instant::now());
        let destination = if std::env::var_os("MATOU_TEST_PROJECT_HANDOFF").is_some() {
            let project = home.join("second-project");
            std::fs::create_dir_all(&project)?;
            let skill = project.join(".agents/skills/second-project-example");
            std::fs::create_dir_all(&skill)?;
            std::fs::write(
                skill.join("SKILL.md"),
                "---\nname: second-project-example\ndescription: Local workspace example\n---\nOnly in new project.",
            )?;
            let ids = crate::host::hierarchy_ids();
            let directory = project.to_string_lossy().into_owned();
            let args = workspaces::CreateWorkspaceInput {
                window_id: "window".into(),
                name: "Example B".into(),
                root_directory: directory.clone(),
                navigation: Some("preserve".into()),
                now: now(),
            };
            owner.create_workspace(
                &super::super::command(
                    "target".into(),
                    "hierarchy.create-workspace",
                    "new-project".into(),
                ),
                &args,
                &ids,
                now(),
            )?;
            ensure!(
                owner
                    .project_handoff_target(&ids.workspace_id, "not-its-path")
                    .is_err(),
                "stale path accepted"
            );
            Some((ids.workspace_id, directory))
        } else {
            None
        };
        let command = Command::SubmitHandoffPreview {
            target_workspace: destination.clone(),
            request_id: 42,
            session_id: ID.into(),
            target_kind: Some(target.into()),
            supplement: Some(supplement.into()),
            content_mode: HandoffContentMode::Brief,
            resume_native: false,
            brief_id: brief.brief_id.clone(),
            operation_id: Some(Uuid::new_v4().to_string()),
            origin_canvas_id: Some("scene".into()),
        };
        let request = HandoffSubmission::from_command(&command, &root).unwrap();
        let issue = |owner: &mut ShellOwner| -> Result<String> {
            let RescueStart::Reply(result) =
                start_handoff_submission(owner, &request, "gen", "window", Some("scene"))?
            else {
                anyhow::bail!("must not start a PTY")
            };
            ensure!(
                result["phase"] == "drafted",
                "unexpected state {:?}",
                result["phase"]
            );
            Ok(result["sessionId"].as_str().unwrap().to_owned())
        };
        let recipient = issue(&mut owner)?;
        assert_eq!(issue(&mut owner)?, recipient);
        assert!(owner.runs(&recipient)?.is_empty());
        connect(&mut owner, &root, &recipient)?;
        if let Some((project, cwd)) = &destination {
            ensure!(owner.session_workspace(&recipient)?.as_ref() == Some(project));
            ensure!(owner.conversation_cards[&recipient].spec.cwd == Path::new(cwd));
            ensure!(owner.conversation_cards[ID].spec.cwd != Path::new(cwd));
            poll(&mut owner, &recipient, |o| {
                let card = &o.conversation_cards[&recipient];
                let metadata = card.worker.discovery.lock().unwrap();
                metadata.as_ref().is_some_and(|(_,items)|matches!(items.as_ref(),crate::protocol::Discovery::Ready(commands)
                    if commands.iter().any(|i|i.name=="second-project-example" && i.skill_ticket.is_some()) && commands.iter().all(|i|i.name!="old-project-example")))
            })?;
        }
        let receiving = owner.conversation_cards.get(&recipient).unwrap();
        assert_eq!(receiving.draft.text, brief.markdown);
        assert_ne!(
            receiving.spec.provider,
            owner.conversation_cards[ID].spec.provider
        );
        ensure!(receiving.pending.is_none() && !receiving.submitted);
        // Send the exact draft, without a synthetic edit that discards its restored history.
        let request = ConversationAction::SubmitDraft {
            version: receiving.draft.version,
            generation: receiving.draft.generation.clone(),
            operation: None,
        };
        let result = owner.apply_conversation_action(&root, &recipient, request)?;
        ensure!(
            result.is_empty(),
            "unchanged handoff was rejected: {result:?}"
        );
        poll(&mut owner, &recipient, |o| {
            let c = &o.conversation_cards[&recipient];
            c.draft.text.is_empty()
                && o.continuity_window(c, false)
                    .visible()
                    .last()
                    .is_some_and(|l| !l.user && l.text.trim() == "Ack 3")
        })?;
        assert_eq!(
            owner.conversation_cards[ID].draft.text,
            "private unsent draft"
        );
        if let Some((_, cwd)) = &destination {
            reopen(&mut owner, &root, &recipient)?;
            ensure!(owner.conversation_cards[&recipient].spec.cwd == Path::new(cwd));
            send(&mut owner, &root, &recipient, "oliveR17", "Ack 4")?;
            eprintln!("confirmed target directory, refreshed skill visibility and reopen");
        }
        owner.shutdown_conversations(true)?;
        eprintln!("confirmed handoff from {kind} to {target}");
        return Ok(());
    }
    let old = owner.conversation_cards[ID].identity.clone();
    owner
        .conversation_cards
        .get_mut(ID)
        .unwrap()
        .set_draft("saved after reconnect".into());
    let scope = owner.conversation_cards[ID].composer.scope;
    owner.preview_continuation(ID, scope, Purpose::Reconnect, None)?;
    let ticket = owner.conversation_cards[ID]
        .continuation
        .offer
        .as_ref()
        .unwrap()
        .ticket
        .clone();
    let cut = owner.take_offer(ID, &ticket)?;
    owner.reconnect(&root, ID, &cut)?;
    poll(&mut owner, ID, |o| {
        let c = &o.conversation_cards[ID];
        !c.continuation.replacing()
            && c.binding_recorded
            && c.composer.scope != 0
            && c.composer.scope != scope
    })?;
    assert_eq!(owner.conversation_cards[ID].identity, old);
    assert_eq!(
        owner.conversation_cards[ID].draft.text,
        "saved after reconnect"
    );
    owner
        .conversation_cards
        .get_mut(ID)
        .unwrap()
        .set_draft(String::new());
    eprintln!("confirmed reconnect kept native identity and draft");
    // A deliberately slow second turn overlaps the side question. The
    // loopback runner verifies both the branch boundary and next-turn body.
    let card = owner.conversation_cards.get_mut(ID).unwrap();
    let scope = card.composer.scope;
    card.submit("marbleS52".into(), None, SendIntent::NewTurn, false)?;
    poll(&mut owner, ID, |o| {
        matches!(
            o.conversation_cards[ID].state,
            EngineState::Ready {
                root_running: true,
                ..
            }
        )
    })?;
    owner
        .conversation_cards
        .get_mut(ID)
        .unwrap()
        .set_draft("private unsent draft".into());
    owner.preview_continuation(ID, scope, Purpose::Aside, None)?;
    let ticket = owner.conversation_cards[ID]
        .continuation
        .offer
        .as_ref()
        .unwrap()
        .ticket
        .clone();
    let cut = owner.take_offer(ID, &ticket)?;
    ensure!(
        cut.rows.len() == 2,
        "only completed history belongs in the aside"
    );
    owner.begin_aside(&root, ID, cut)?;
    poll(&mut owner, ID, |o| !o.asides[ID].busy())?;
    owner.aside_action(
        ID,
        Action::Ask {
            text: "coralX87".into(),
        },
    )?;
    if std::env::var_os("MATOU_TEST_SIDE_QUESTION").is_some() {
        poll(&mut owner, ID, |o| {
            o.asides[ID].timeline.items().iter().any(|item| {
                matches!(
                    &item.kind,
                    conversation::TimelineKind::Question {
                        state: conversation::RequestState::Pending,
                        ..
                    }
                )
            })
        })?;
        let aside = &owner.asides[ID];
        let (request_id, request) = aside
            .timeline
            .items()
            .iter()
            .find_map(|item| {
                let conversation::TimelineKind::Question { request_id, .. } = &item.kind else {
                    return None;
                };
                Some((request_id.clone(), aside.timeline.request(&item.id)?))
            })
            .unwrap();
        let conversation::RequestKind::Question { questions } = &request.kind else {
            panic!()
        };
        ensure!(questions.len() == 1 && questions[0].options.len() >= 2);
        let answer = questions[0]
            .options
            .iter()
            .find(|opt| opt.label == "Teal")
            .context("missing option")?;
        let answers = vec![conversation::QuestionAnswer {
            question_id: questions[0].id.clone(),
            selected_option_ids: vec![answer.id.clone()],
            free_text: None,
        }];
        let meta = request.meta.clone();
        assert_ne!(meta.card_id, ID);
        owner.aside_action(
            ID,
            Action::AsideAnswer {
                meta,
                request_id,
                answers,
            },
        )?;
        eprintln!("confirmed side question accepted");
    }
    poll(&mut owner, ID, |o| {
        let a = &o.asides[ID];
        !a.busy()
            && a.timeline
                .continuation_window(0, a.card.worker_generation, &a.card.continuation.answers)
                .visible()
                .last()
                .is_some_and(|row| row.text.trim() == "Ack 7")
    })?;
    if std::env::var_os("MATOU_TEST_SIDE_QUESTION").is_some() {
        let a = &owner.asides[ID];
        let rows = a.timeline
            .continuation_window(0, a.card.worker_generation, &a.card.continuation.answers)
            .visible();
        let chosen: Vec<_> = rows.iter().filter(|row| row.user && row.text.contains("Teal")).collect();
        ensure!(chosen.len() == 1 && !chosen[0].text.contains("Coral"), "missing or ambiguous user choice");
    }
    ensure!(
        owner.asides[ID].card.identity != owner.conversation_cards[ID].identity,
        "same thread"
    );
    owner.aside_action(ID, Action::CloseAside)?;
    poll(&mut owner, ID, |o| {
        !o.asides.contains_key(ID)
            && matches!(
                o.conversation_cards[ID].state,
                EngineState::Ready { idle: true, .. }
            )
            && o.continuity_window(&o.conversation_cards[ID], false)
                .visible()
                .last()
                .is_some_and(|l| l.text.trim() == "Ack 2")
    })?;
    assert_eq!(
        owner.conversation_cards[ID].draft.text,
        "private unsent draft"
    );
    owner
        .conversation_cards
        .get_mut(ID)
        .unwrap()
        .set_draft(String::new());
    eprintln!("confirmed overlapped side chat without resubmitting main draft");
    let old = owner.conversation_cards[ID].identity.clone();
    let window = owner.continuity_window(&owner.conversation_cards[ID], false);
    let first = window
        .rows
        .iter()
        .find(|r| r.payload == "Ack 1")
        .context("no first reply")?
        .id
        .clone();
    let second = window
        .rows
        .iter()
        .find(|r| r.payload == "marbleS52")
        .context("no second question")?
        .id
        .clone();
    let scope = owner.conversation_cards[ID].composer.scope;
    let preview = owner.preview_continuation(ID, scope, Purpose::Branch, Some(first))?;
    eprintln!("first boundary {preview:?}");
    let offer = owner.conversation_cards[ID]
        .continuation
        .offer
        .as_ref()
        .unwrap();
    if matches!(kind.as_str(), "codex" | "claude-code") {
        ensure!(offer.cut.checkpoint.is_some(), "missing native checkpoint")
    }
    let (ticket, job) = if isolated {
        let workspace = offer
            .isolated
            .as_ref()
            .context("no checkout offered")?
            .clone();
        let mut queue = checkout::BranchQueue::default();
        let request = crate::host::Command::CreateAgentSibling {
            text_history: None,
            scene_id: "scene".into(),
            source_session_id: ID.into(),
            parent_session_id: None,
            branch: Some(workspace.ticket.clone()),
            resume: None,
        };
        ensure!(
            queue.dispatch(&owner, request, &root).is_none(),
            "isolation did not defer"
        );
        let deadline = Instant::now() + Duration::from_secs(25);
        let mut ready = std::collections::VecDeque::new();
        while ready.is_empty() {
            owner.poll_conversations();
            queue.poll(&mut ready);
            ensure!(Instant::now() < deadline, "timed out waiting for checkout");
            std::thread::sleep(Duration::from_millis(10));
        }
        let (_, job) = queue
            .dispatch(&owner, ready.pop_front().unwrap(), &root)
            .context("requeued twice")?;
        (
            workspace.ticket,
            Some(job?.context("no completed checkout")?),
        )
    } else {
        (offer.ticket.clone(), None)
    };
    let make = || Uuid::new_v4().to_string();
    let ids = canvas::CanvasIds {
        scene_id: make(),
        root_node_id: make(),
        secondary_node_id: make(),
        session_id: job
            .as_ref()
            .map(|j| j.binding.identity.session_id.clone())
            .unwrap_or_else(make),
        mount_id: make(),
        relation_id: make(),
    };
    let labels = canvas::CanvasMessages {
        new_canvas: "New",
        duplicate_scene_name: "Duplicate",
        workspace_path_invalid: "Invalid",
        detached_session_must_return: "Detached",
    };
    let child = ids.session_id.clone();
    let t = now();
    owner.create_agent_sibling(
        &command(
            "create-branch".into(),
            "hierarchy.create-agent-sibling",
            "branch".into(),
        ),
        &canvas::CreateShellSiblingInput {
            window_id: "window".into(),
            scene_id: "scene".into(),
            source_session_id: ID.into(),
            parent_session_id: None,
            execution_context_id: None,
            title: None,
            navigation: None,
            now: t,
        },
        &ids,
        &labels,
        None,
        Some(&ticket),
        job,
    )?;
    owner.open_promoted_agent_in_conversation(&root, &child, "default")?;
    connect(&mut owner, &root, &child)?;
    send(&mut owner, &root, &child, "cedarN37", "Ack 3")?;
    assert_ne!(owner.conversation_cards[&child].identity, old);
    assert_eq!(owner.conversation_cards[ID].identity, old);
    if isolated {
        let c = &owner.conversation_cards[&child];
        let cwd = c.spec.cwd.clone();
        let scope = c.composer.scope;
        ensure!(
            cwd.starts_with(root.join("worktrees")),
            "incorrect workspace"
        );
        ensure!(
            std::fs::read_to_string(root.join("workspace/demo.txt"))?
                == "original-with-private-changes\n"
        );
        let file = cwd.join("demo.txt");
        ensure!(
            std::fs::read_to_string(&file)? == "changed-in-turn\n",
            "fixture did not change file"
        );
        let row = owner
            .continuity_window(c, false)
            .rows
            .into_iter()
            .find(|r| r.payload == "cedarN37")
            .context("missing worktree request")?;
        let preview = owner.preview_continuation(&child, scope, Purpose::Edit, Some(row.id))?;
        eprintln!("restore preview {preview:?}");
        let offer = owner.conversation_cards[&child]
            .continuation
            .offer
            .as_ref()
            .unwrap();
        let ticket = offer.ticket.clone();
        let cut = owner.take_offer(&child, &ticket)?;
        owner.stage(&root, &child, cut, true)?;
        assert_eq!(std::fs::read_to_string(&file)?, "changed-in-turn\n");
        send(&mut owner, &root, &child, "oliveR17", "Ack 4")?;
        assert_eq!(std::fs::read_to_string(&file)?, "committed-original\n");
        assert_eq!(
            std::fs::read_to_string(root.join("workspace/demo.txt"))?,
            "original-with-private-changes\n"
        );
        owner.shutdown_conversations(true)?;
        eprintln!("confirmed registered linked worktree, isolated context and restored file");
        return Ok(());
    }
    owner.preview_continuation(ID, scope, Purpose::Edit, Some(second))?;
    let ticket = owner.conversation_cards[ID]
        .continuation
        .offer
        .as_ref()
        .unwrap()
        .ticket
        .clone();
    let cut = owner.take_offer(ID, &ticket)?;
    owner.stage(&root, ID, cut, false)?;
    assert_eq!(owner.conversation_cards[ID].draft.text, "marbleS52");
    reopen(&mut owner, &root, ID)?;
    ensure!(
        owner.conversation_cards[ID].continuation.staged(),
        "lost edit position"
    );
    send(&mut owner, &root, ID, "oliveR17", "Ack 4")?;
    assert_ne!(old, owner.conversation_cards[ID].identity);
    reopen(&mut owner, &root, ID)?;
    send(&mut owner, &root, ID, "pandaU29", "Ack 5")?;
    let active = owner.continuity_window(&owner.conversation_cards[ID], false);
    let visible = active
        .visible()
        .iter()
        .map(|l| l.text.clone())
        .collect::<Vec<_>>();
    eprintln!("after reopen: {visible:?}");
    assert!(visible.iter().any(|s| s.contains("quartzK91")));
    assert!(
        visible
            .iter()
            .all(|s| !s.contains("marbleS52") && !s.contains("cedarN37"))
    );
    let scope = owner.conversation_cards[ID].composer.scope;
    owner.preview_continuation(ID, scope, Purpose::Clear, None)?;
    let ticket = owner.conversation_cards[ID]
        .continuation
        .offer
        .as_ref()
        .unwrap()
        .ticket
        .clone();
    let cut = owner.take_offer(ID, &ticket)?;
    owner.stage(&root, ID, cut.clone(), false)?;
    owner.cancel_continuation(&root, ID)?;
    assert!(!owner.conversation_cards[ID].continuation.staged());
    owner.stage(&root, ID, cut, false)?;
    send(&mut owner, &root, ID, "violetH72", "Ack 6")?;
    reopen(&mut owner, &root, ID)?;
    let card = &owner.conversation_cards[ID];
    assert_eq!(card.continuation.book.archives.len(), 2);
    assert_eq!(
        owner
            .continuity_window(card, false)
            .visible()
            .iter()
            .filter(|l| l.user)
            .count(),
        1
    );
    // Two saved drafts are independent of a live queue. Reopening never
    // dispatches either one; withdrawal returns a normal, editable draft.
    use crate::protocol::DraftAction;
    let manage = |owner: &mut ShellOwner, action: DraftAction| -> Result<()> {
        let card = owner.conversation_cards.get_mut(ID).unwrap();
        let current_generation = card.draft.generation.clone();
        card.manage_drafts(
            card.composer.scope,
            &current_generation,
            card.draft.version,
            action,
        )?;
        Ok(())
    };
    for text in ["private-A", "private-B"] {
        owner
            .conversation_cards
            .get_mut(ID)
            .unwrap()
            .set_draft(text.into());
        manage(&mut owner, DraftAction::Save)?;
    }
    reopen(&mut owner, &root, ID)?;
    let draft_ids = |owner: &ShellOwner| -> Vec<_> {
        let ConversationUpdate::Composer(ComposerUpdate::Drafts { rows, .. }) =
            owner.conversation_cards[ID].outbox.update(None)
        else {
            panic!()
        };
        rows.into_iter().map(|row| row.id).collect()
    };
    let ids = draft_ids(&owner);
    ensure!(ids.len() == 2);
    manage(&mut owner, DraftAction::Take(ids[0].clone()))?;
    assert_eq!(owner.conversation_cards[ID].draft.text, "private-A");
    manage(&mut owner, DraftAction::Take(ids[1].clone()))?;
    assert_eq!(owner.conversation_cards[ID].draft.text, "private-B");
    owner.conversation_cards.get_mut(ID).unwrap().submit(
        "staffR53".into(),
        None,
        SendIntent::NewTurn,
        false,
    )?;
    poll(&mut owner, ID, |o| {
        matches!(
            o.conversation_cards[ID].state,
            EngineState::Ready {
                root_running: true,
                ..
            }
        )
    })?;
    for text in ["willowD85", "never resend"] {
        owner
            .conversation_cards
            .get_mut(ID)
            .unwrap()
            .set_draft(text.into());
        manage(&mut owner, DraftAction::Queue)?;
    }
    let withdrawn = draft_ids(&owner).pop().unwrap();
    manage(&mut owner, DraftAction::Withdraw(withdrawn.clone()))?;
    poll(&mut owner, ID, |o| {
        let c = &o.conversation_cards[ID];
        !c.outbox.active()
            && matches!(c.state, EngineState::Ready { idle: true, .. })
            && o.continuity_window(c, false)
                .visible()
                .last()
                .is_some_and(|l| l.text.trim() == "Ack 9")
    })?;
    reopen(&mut owner, &root, ID)?;
    manage(&mut owner, DraftAction::Take(withdrawn))?;
    assert_eq!(owner.conversation_cards[ID].draft.text, "never resend");
    ensure!(!owner.conversation_cards[ID].outbox.active());
    eprintln!("confirmed swap, next-turn delivery, withdrawal and restart");
    owner.shutdown_conversations(true)?;
    Ok(())
}

fn native_goal(owner: &mut ShellOwner, root: &Path, claude: bool) -> Result<()> {
    use crate::protocol::{
        Binding, CommandSource, ComposerAction, Discovery, GoalChoice, GoalDecision, GoalPhase,
        Key, OperationOutcome, Submit,
    };
    let command = |owner: &mut ShellOwner,
                   op_id: u64,
                   choice: GoalChoice,
                   text: &str,
                   phase: GoalPhase|
     -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(12);
        let op = loop {
            owner.poll_conversations();
            let c = owner.conversation_cards.get_mut(ID).unwrap();
            let mut catalog = None;
            let mut view = None;
            for u in c.composer_request(ComposerAction::Refresh) {
                match u {
                    ConversationUpdate::Composer(ComposerUpdate::Catalog {
                        revision,
                        scope,
                        permission: Some(_),
                        ..
                    }) => catalog = Some((revision, scope)),
                    ConversationUpdate::Composer(ComposerUpdate::Discovery {
                        sequence,
                        snapshot: Discovery::Ready(items),
                        ..
                    }) => {
                        for item in items {
                            if let CommandSource::NativeGoal(g) = item.source {
                                view = Some((sequence, g));
                            }
                        }
                    }
                    _ => {}
                }
            }
            if let (Some((revision, scope)), Some((sequence, v))) = (catalog, &view)
                && matches!(c.state, EngineState::Ready { idle: true, .. })
            {
                ensure!(v.phase == phase, "wrong goal phase {:?}", v.phase);
                c.set_draft(text.into());
                let key = Key {
                    connection: 1,
                    scope,
                    revision,
                    source: format!("native-goal:{sequence}"),
                    version: v.ticket.clone(),
                    id: "native-goal".into(),
                };
                let start = text.len() - text[5..].trim_start().len();
                break Submit {
                    selected_skill_token: false,
                    feedback: None,
                    goal: Some(GoalDecision::Confirm(choice)),
                    op_id,
                    expected_turn: None,
                    generation: c.draft.generation.clone(),
                    version: c.draft.version,
                    binding: Binding {
                        key,
                        token: Some(0..5),
                        args: start..text.len(),
                        consume: 0..text.len(),
                        follow_up: false,
                    },
                };
            }
            ensure!(
                Instant::now() < deadline,
                "goal not granted {catalog:?} {view:?} {:?}",
                c.state
            );
            std::thread::sleep(Duration::from_millis(24));
        };
        let c = owner.conversation_cards.get_mut(ID).unwrap();
        if choice == GoalChoice::StartNative {
            let mut empty = op.clone();
            empty.op_id -= 1;
            empty.binding.args = text.len()..text.len();
            ensure!(
                matches!(
                    c.composer_request(ComposerAction::Bind(empty))[0],
                    ConversationUpdate::Composer(ComposerUpdate::Bound {
                        accepted: false,
                        ..
                    })
                ),
                "empty objective accepted"
            );
        }
        ensure!(
            matches!(
                c.composer_request(ComposerAction::Bind(op.clone()))[0],
                ConversationUpdate::Composer(ComposerUpdate::Bound { accepted: true, .. })
            ),
            "goal binding rejected"
        );
        ensure!(
            c.submit_operation(op.clone(), &op.generation, op.version)
                .is_empty(),
            "goal submit rejected"
        );
        let deadline = Instant::now() + Duration::from_secs(22);
        loop {
            for e in owner.poll_conversations() {
                if let OwnerEvent::Conversation {
                    update:
                        ConversationUpdate::Composer(ComposerUpdate::Result { op_id: id, outcome, .. }),
                    ..
                } = e
                    && id == op_id
                {
                    eprintln!("confirmed {choice:?} => {outcome:?}");
                    ensure!(
                        outcome
                            == if claude {
                                OperationOutcome::Applied
                            } else {
                                OperationOutcome::Accepted
                            },
                        "goal dispatch not confirmed"
                    );
                    return Ok(());
                }
            }
            ensure!(Instant::now() < deadline, "no operation result");
            std::thread::sleep(Duration::from_millis(12));
        }
    };
    use GoalChoice::*;
    if claude {
        command(owner, 1, Read, "/goal", GoalPhase::None)?;
    }
    command(
        owner,
        3,
        StartNative,
        "/goal Say quartzK91 once then finish.",
        GoalPhase::None,
    )?;
    if claude {
        poll(owner, ID, |o| {
            o.continuity_window(&o.conversation_cards[ID], false)
                .visible()
                .iter()
                .any(|r| r.text.contains("Ack 1"))
        })?;
        command(owner, 4, Read, "/goal", GoalPhase::Active)?;
        command(owner, 5, Clear, "/goal clear", GoalPhase::Active)?;
        command(owner, 6, Read, "/goal", GoalPhase::None)?;
        poll(owner, ID, |o| {
            matches!(
                o.conversation_cards[ID].state,
                EngineState::Ready { idle: true, .. }
            )
        })?;
        let title = "新测试 会话";
        owner.set_session_title(ID, Some(title))?;
        let card = owner.conversation_cards.get_mut(ID).unwrap();
        let (scope, ticket) = card
            .composer_request(ComposerAction::Refresh)
            .into_iter()
            .find_map(|u| {
                let ConversationUpdate::Composer(ComposerUpdate::Discovery {
                    scope,
                    snapshot: Discovery::Ready(items),
                    ..
                }) = u
                else {
                    return None;
                };
                items.into_iter().find_map(|i| match i.source {
                    CommandSource::ClaudeRename { ticket } => Some((scope, ticket)),
                    _ => None,
                })
            })
            .context("no rename grant")?;
        let request = |name: &str| {
            ConversationAction::Composer(ComposerAction::SyncTitle {
                scope,
                ticket: ticket.clone(),
                title: name.into(),
            })
        };
        ensure!(
            matches!(
                owner
                    .apply_conversation_action(root, ID, request("wrong"))?
                    .as_slice(),
                [ConversationUpdate::Composer(ComposerUpdate::TitleSynced {
                    confirmed: false,
                    ..
                })]
            ),
            "renamed a stale title"
        );
        ensure!(
            owner
                .apply_conversation_action(root, ID, request(title))?
                .is_empty(),
            "native rename rejected"
        );
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            for e in owner.poll_conversations() {
                if let OwnerEvent::Conversation {
                    update:
                        ConversationUpdate::Composer(ComposerUpdate::TitleSynced { confirmed, .. }),
                    ..
                } = e
                {
                    ensure!(confirmed, "rename not confirmed by client");
                    eprintln!("confirmed Claude native title and rejected stale title");
                    return Ok(());
                }
            }
            ensure!(Instant::now() < deadline, "no rename receipt");
            std::thread::sleep(Duration::from_millis(12));
        }
    } else {
        poll(owner, ID, |o| {
            o.conversation_cards[ID].composer.turn.is_some()
        })?;
        let c = owner.conversation_cards.get_mut(ID).unwrap();
        let expected_turn = c.composer.turn.clone().unwrap();
        let (scope, revision) = c
            .composer_request(ComposerAction::Refresh)
            .into_iter()
            .find_map(|u| match u {
                ConversationUpdate::Composer(ComposerUpdate::Catalog {
                    scope, revision, ..
                }) => Some((scope, revision)),
                _ => None,
            })
            .context("no goal controls")?;
        ensure!(
            c.composer_request(ComposerAction::Stop {
                op_id: 5,
                scope,
                revision,
                expected_turn
            })
            .is_empty(),
            "stop rejected"
        );
        poll(owner, ID, |o| {
            matches!(
                o.conversation_cards[ID].state,
                EngineState::Ready { idle: true, .. }
            )
        })?;
        eprintln!("confirmed stopped running prompt");
    }
    Ok(())
}

fn text_import(owner: &mut ShellOwner, root: &Path, provider: &str) -> Result<()> {
    use crate::conversation::continuation::TextHistory;
    let cwd = owner.session(ID)?.unwrap().cwd;
    let src = Uuid::new_v4().to_string();
    let make = || Uuid::new_v4().to_string();
    let mut history = TextHistory {
        provider: provider.into(),
        original: src.clone(),
        title: "导入测试".into(),
        cwd: root.to_string_lossy().into_owned(),
        rows: vec![
            Line {
                user: true,
                text: "quartzK91".into(),
                time: None,
            },
            Line {
                user: false,
                text: "Ack 1".into(),
                time: None,
            },
        ],
    };
    let create = |o: &mut ShellOwner, h: &TextHistory| -> Result<String> {
        let ids = canvas::CanvasIds {
            scene_id: make(),
            root_node_id: make(),
            secondary_node_id: make(),
            session_id: make(),
            mount_id: make(),
            relation_id: make(),
        };
        let messages = canvas::CanvasMessages {
            new_canvas: "New",
            duplicate_scene_name: "Duplicate",
            workspace_path_invalid: "Invalid",
            detached_session_must_return: "Detached",
        };
        let input = canvas::CreateShellSiblingInput {
            window_id: "window".into(),
            scene_id: "scene".into(),
            source_session_id: ID.into(),
            parent_session_id: None,
            execution_context_id: None,
            title: None,
            navigation: None,
            now: now(),
        };
        o.import_conversation_text(root, input, &ids, &messages, h)?;
        Ok(ids.session_id)
    };
    ensure!(create(owner, &history).is_err(), "mismatched directory");
    history.cwd = cwd;
    let target = create(owner, &history)?;
    let duplicate = create(owner, &history)?;
    ensure!(
        owner.session(&duplicate)?.is_none(),
        "a second writer was created"
    );
    let mut catalog =
        json!({"provider":provider,"cwd":history.cwd,"sessions":[{"providerSessionId":src}]});
    owner.mark_text_imports(&mut catalog);
    ensure!(
        catalog["sessions"][0]["importedCard"]["sessionId"] == target,
        "import not linked"
    );
    ensure!(
        sessions::catalog_binding_owners(&owner.connection, provider, &[&src])?.is_empty(),
        "original identity was acquired"
    );
    owner.open_promoted_agent_in_conversation(root, &target, "default")?;
    connect(owner, root, &target)?;
    let c = &owner.conversation_cards[&target];
    ensure!(
        c.identity.as_deref() != Some(src.as_str()) && c.draft.text.is_empty() && !c.submitted,
        "native ownership or prior submit leaked"
    );
    send(owner, root, &target, "cedarN37", "Ack 3")?;
    reopen(owner, root, &target)?;
    send(owner, root, &target, "oliveR17", "Ack 4")?;
    owner.shutdown_conversations(true)?;
    eprintln!(
        "confirmed imported text, wrong cwd blocked, repeated import focused original, unique identity and one delivery after restart"
    );
    Ok(())
}
