//! Opt-in provider contract. The runner supplies an isolated profile, a
//! loopback-only service with deterministic replies, and a network boundary.
//! Never use a developer's daily HOME, workspace, credentials or cloud models.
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
    connect(&mut owner, &root, ID)?;
    send(&mut owner, &root, ID, "quartzK91", "Ack 1")?;
    if std::env::var_os("MATOU_TEST_HANDOFF_DRAFT").is_some() {
        use crate::host::{Command, HandoffSubmission, RescueStart,start_handoff_submission};
        use crate::handoff::HandoffContentMode;
        let target=if kind=="codex" {"antigravity"}else{"codex"};
        owner.conversation_cards.get_mut(ID).unwrap().set_draft("private unsent draft".into());
        let key=HandoffPreviewKey::new(ID,Some(target),Some("handoff-review"),HandoffContentMode::Brief,&root);
        let snapshot=owner.prepare_session_handoff(key.clone()).context("missing handoff snapshot")?;
        let brief=build_handoff_from_snapshot(snapshot);
        ensure!(brief.markdown.contains("quartzK91") && !brief.markdown.contains("private unsent draft"),
            "the brief should only include visible prompts");
        let brief=owner.handoff_previews.insert(key,brief,Instant::now());
        let command=Command::SubmitHandoffPreview{request_id:42,session_id:ID.into(),target_kind:Some(target.into()),
            supplement:Some("handoff-review".into()),content_mode:HandoffContentMode::Brief,resume_native:false,
            brief_id:brief.brief_id.clone(),operation_id:Some(Uuid::new_v4().to_string()),origin_canvas_id:Some("scene".into())};
        let request=HandoffSubmission::from_command(&command,&root).unwrap();
        let issue=|owner:&mut ShellOwner|->Result<String>{
            let RescueStart::Reply(result)=start_handoff_submission(owner,&request,"gen","window",Some("scene"))? else{
                anyhow::bail!("must not start a PTY")
            };
            ensure!(result["phase"]=="drafted","unexpected state {:?}",result["phase"]);
            Ok(result["sessionId"].as_str().unwrap().to_owned())
        };
        let recipient=issue(&mut owner)?;
        assert_eq!(issue(&mut owner)?,recipient);
        assert!(owner.runs(&recipient)?.is_empty());
        connect(&mut owner,&root,&recipient)?;
        let receiving=owner.conversation_cards.get(&recipient).unwrap();
        assert_eq!(receiving.draft.text,brief.markdown);
        assert_ne!(receiving.spec.provider,owner.conversation_cards[ID].spec.provider);
        ensure!(receiving.pending.is_none()&&!receiving.submitted);
        let text=format!("{}\ncedarN37",receiving.draft.text);
        send(&mut owner,&root,&recipient,&text,"Ack 3")?;
        assert_eq!(owner.conversation_cards[ID].draft.text,"private unsent draft");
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
                .continuation_window(0, a.card.worker_generation)
                .visible()
                .last()
                .is_some_and(|row| row.text.trim() == "Ack 7")
    })?;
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
    let ticket = offer.ticket.clone();
    let make = || Uuid::new_v4().to_string();
    let ids = canvas::CanvasIds {
        scene_id: make(),
        root_node_id: make(),
        secondary_node_id: make(),
        session_id: make(),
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
    )?;
    owner.open_promoted_agent_in_conversation(&root, &child, "default")?;
    connect(&mut owner, &root, &child)?;
    send(&mut owner, &root, &child, "cedarN37", "Ack 3")?;
    assert_ne!(owner.conversation_cards[&child].identity, old);
    assert_eq!(owner.conversation_cards[ID].identity, old);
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
