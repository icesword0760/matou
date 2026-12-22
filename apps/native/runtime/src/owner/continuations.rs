//! Same-card continuations. A pending choice is reversible until the user
//! submits. Never truncate a provider journal or transfer another card's grants.
use super::*;
pub(crate) mod checkout;
mod import;
#[cfg(all(test, feature = "conversation-fake"))]
mod native_tests;
use crate::conversation::checkpoints::{Lease, Plan};
use crate::{
    conversation::{
        continuation::{Action, Archive, Cut, Line, Preview, Purpose, Update, Window},
        launch::{ConversationLaunchInput, ConversationLaunchPlan},
    },
    protocol::ComposerUpdate,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
struct Pending {
    cut: Cut,
    previous: ConversationDraft,
    #[serde(default)]
    files: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Book {
    pending: Option<Pending>,
    origin: Option<Cut>,
    target: Option<String>,
    #[serde(default)]
    delivered: bool,
    #[serde(default)]
    archives: Vec<Archive>,
}

impl Book {
    pub(super) fn empty(&self) -> bool {
        self.pending.is_none() && self.origin.is_none() && self.archives.is_empty()
    }
    pub(super) fn blocks_switch(&self) -> bool {
        self.pending.is_some() || self.origin.is_some() && !self.delivered
    }
    pub(super) fn start(&mut self, cut: Cut) {
        self.pending = None;
        self.origin = Some(cut);
        self.target = None;
        self.delivered = false;
    }
    pub(super) fn configure(
        &self,
        adapter: &mut dyn conversation::Adapter,
        resume: Option<&str>,
        spec: &ConversationStartSpec,
    ) -> Result<()> {
        if let Some(cut) = self
            .origin
            .as_ref()
            .filter(|_| self.target.is_none() && !self.delivered)
        {
            ensure!(
                resume.is_none() && cut.cwd == spec.cwd && cut.provider == spec.provider,
                "历史来源已变化，请重新确认。"
            );
            if let Some(mark) = &cut.checkpoint {
                ensure!(mark.session == cut.original, "分支来源不符。");
                adapter.fork_from(&mark.session, &mark.through)?;
            }
        }
        Ok(())
    }
}

struct Offer {
    isolated: Option<crate::conversation::continuation::Isolated>,
    ticket: String,
    cut: Cut,
    generation: u64,
    version: u64,
    watermark: Option<u64>,
}

struct Replace {
    plan: Option<ConversationLaunchPlan>,
    pending_run_id: Option<String>,
    control_guard: Option<crate::host_control::RunControlGuard>,
    root: PathBuf,
    record: ConversationModeRecord,
    deadline: Instant,
}

#[derive(Default)]
pub(super) struct State {
    book: Book,
    pub(super) images: HashSet<(u64, String)>,
    pub(super) answers: conversation::continuation::Submissions,
    files: Option<Plan>,
    offer: Option<Offer>,
    replacing: Option<Replace>,
    root: Option<PathBuf>,
    pub(super) first_send: bool,
    /// Only set for the newly created native owner until its verified Ready.
    pub(super) launching: bool,
}

fn update(value: Update) -> ConversationUpdate {
    ConversationUpdate::Composer(ComposerUpdate::Continuation(value))
}

fn message(error: impl std::fmt::Display) -> ConversationUpdate {
    update(Update::Error(error.to_string()))
}

fn pending(pending: &Pending) -> ConversationUpdate {
    update(Update::Pending {
        purpose: pending.cut.purpose,
        last: pending.cut.last(),
        files: pending.files,
    })
}

impl State {
    pub(super) fn set_root(&mut self, root: &Path) {
        self.root = Some(root.into());
    }
    pub(super) fn root_for_handoff(&self)->Option<&Path> {self.root.as_deref()}
    pub(super) fn branch_root(&self) -> Result<PathBuf> {
        self.root.clone().context("无法核对分支目录。")
    }
    pub(super) fn needs_text(&self) -> bool {
        !self.book.delivered
            && self
                .book
                .origin
                .as_ref()
                .is_some_and(|cut| cut.checkpoint.is_none() && !cut.rows.is_empty())
    }
    pub(super) fn load(record: &ConversationModeRecord) -> Self {
        Self {
            book: record.continuations.clone(),
            ..Default::default()
        }
    }
    pub(super) fn blocks_switch(&self) -> bool {
        self.replacing.is_some() || self.launching || self.first_send || self.book.blocks_switch()
    }
    pub(super) fn replacing(&self) -> bool {
        self.replacing.is_some() || self.launching
    }
    pub(super) fn staged(&self) -> bool {
        self.book.pending.is_some()
    }
    fn prefix(&self) -> String {
        self.book
            .origin
            .as_ref()
            .map(Cut::handoff)
            .unwrap_or_default()
    }
    pub(super) fn prepare_text(&self, text: String) -> String {
        if self.book.delivered {
            return text;
        }
        let mut prefix = self.prefix();
        if prefix.is_empty() {
            return text;
        }
        prefix.push_str(&text);
        prefix
    }
    pub(super) fn project(&self, restoring: bool) -> Vec<ConversationUpdate> {
        let mut updates = Vec::new();
        if let Some(cut) = &self.book.origin {
            updates.push(update(Update::Opened {
                imported: cut.source_card.is_empty(),
                purpose: cut.purpose,
                text_only: cut.checkpoint.is_none() && !cut.rows.is_empty(),
                source: cut.source.clone(),
                reset: !restoring,
            }));
        }
        if !self.book.archives.is_empty() {
            updates.push(update(Update::Archives(self.book.archives.clone())));
        }
        if let Some(staged) = &self.book.pending {
            updates.push(pending(staged));
        }
        updates
    }
}

fn archive_path(root: &Path, card: &str, id: &str) -> Result<PathBuf> {
    let id = Uuid::parse_str(id)?;
    Ok(conversation_mode_path(root, card)
        .with_extension("segments")
        .join(format!("{id}.json")))
}

#[derive(Serialize, Deserialize)]
struct Previous {
    title: String,
    partial: bool,
    rows: Vec<Line>,
}

fn archive(root: &Path, card: &str, window: &Window, title: &str) -> Result<Archive> {
    let rows = window.visible();
    let id = Uuid::new_v4().to_string();
    let path = archive_path(root, card, &id)?;
    let parent = path.parent().context("记录目录不可用")?;
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    let count = rows.len();
    let data = Previous {
        title: title.to_owned(),
        partial: window.partial,
        rows,
    };
    serde_json::to_writer(&mut file, &data)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)?;
    Ok(Archive {
        id,
        title: title.to_owned(),
        count,
    })
}

impl ShellOwner {
    pub(super) fn exclusive_directory(&self, id: &str, cwd: &Path) -> Result<Lease> {
        let shared = "当前目录可能由其他卡片使用。仅可回退对话。";
        let session_dir = cwd.canonicalize()?;
        let (key, stored_cwd, worktree_raw, context_raw): (String, String, String, String) = self
            .connection
            .query_row(
                "SELECT w.id, s.cwd, w.worktree_path, c.cwd
                   FROM sessions s
                   JOIN execution_contexts c ON c.id = s.execution_context_id
                   JOIN worktrees w ON w.execution_context_id = c.id
                  WHERE s.id = ?1 AND s.archived_at IS NULL
                    AND w.state IN ('ready', 'dirty', 'retained')
                    AND c.kind = 'git-worktree'",
                rusqlite::params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .context(shared)?;
        let stored_dir = PathBuf::from(stored_cwd)
            .canonicalize()
            .map_err(|_| anyhow::anyhow!(shared))?;
        let worktree_dir = PathBuf::from(worktree_raw)
            .canonicalize()
            .map_err(|_| anyhow::anyhow!(shared))?;
        let context_dir = PathBuf::from(context_raw)
            .canonicalize()
            .map_err(|_| anyhow::anyhow!(shared))?;
        ensure!(
            stored_dir == session_dir
                && context_dir == worktree_dir
                && session_dir.starts_with(&worktree_dir),
            shared
        );
        let mut other = self.connection.prepare(
            "SELECT cwd FROM sessions WHERE id<>? AND (archived_at IS NULL OR status='running')",
        )?;
        for row in other.query_map([id], |r| r.get::<_, String>(0))? {
            let path = PathBuf::from(row?);
            // Shared, nested and aliased folders all have overlapping writes.
            let path = path.canonicalize().unwrap_or(path);
            ensure!(
                !path.starts_with(&worktree_dir) && !worktree_dir.starts_with(&path),
                shared
            );
        }
        ensure!(
            !self.asides.contains_key(id),
            "请先结束临时旁聊，再选择恢复文件。"
        );
        Ok(Lease {
            id: key,
            directory: worktree_dir,
        })
    }

    pub(super) fn continuity_window(&self, card: &ConversationCard, busy: bool) -> Window {
        let mut frozen = card
            .replay_source
            .as_ref()
            .map(|s| s.continuation_window())
            .unwrap_or_default();
        if let Some(timeline) = self.conversation_timelines.get(&card.spec.card_id) {
            let mut live = timeline.continuation_window(
                card.replay_first_generation
                    .unwrap_or(card.worker_generation),
                card.worker_generation,
                &card.continuation.answers,
            );
            // The unfinished turn may have streamed text. A side question
            // starts from the last *completed* answer, never from that text.
            if busy {
                let count = live
                    .rows
                    .iter()
                    .rposition(|row| live.checkpoints.contains_key(&row.id))
                    .map_or(0, |index| index + 1);
                live.rows.truncate(count);
            }
            for item in timeline.items().iter().rev().take(500) {
                if card
                    .continuation
                    .images
                    .contains(&(item.id.generation, item.id.native_id.clone()))
                {
                    live.attachments
                        .insert(format!("live:{}:{}", item.id.generation, item.sequence));
                }
            }
            frozen.rows.extend(live.rows);
            frozen.checkpoints.extend(live.checkpoints);
            frozen.attachments.extend(live.attachments);
            frozen.partial |= live.partial;
        }
        frozen
    }

    fn validate_continuation(
        &self,
        id: &str,
        scope: u64,
        aside: bool,
    ) -> Result<&ConversationCard> {
        let card = self
            .conversation_cards
            .get(id)
            .context("会话未连接，请稍后重试。")?;
        ensure!(
            self.composer_v1
                && self.restore_verification_v1
                && scope != 0
                && card.composer.scope == scope
                && card.composer.subscribed()
                && card.hud_ready()
                && card.binding_recorded
                && !card.continuation.replacing()
                && !self.agent_view_busy()
                && !self.mode_switches.contains_key(id)
                && !self.control_switches.contains_key(id)
                && !self.conversation_handoff_blocks(id)
                && !card.composer.permission_locked()
                && !card.composing,
            "当前会话或权限已变化，请重新选择。"
        );
        if !aside {
            ensure!(
                matches!(
                    card.state,
                    EngineState::Ready {
                        idle: true,
                        waiting: false,
                        ..
                    }
                ) && !card.has_unresolved_submit()
                    && !card.outbox.active()
                    && card.pending.is_none()
                    && !card.composer.busy(&card.draft),
                "请先处理当前任务、提问或审批。"
            );
        }
        Ok(card)
    }

    fn watermark(&self, id: &str) -> Option<u64> {
        self.conversation_timelines
            .get(id)?
            .items()
            .last()
            .map(|v| v.sequence)
    }

    fn preview_continuation(
        &mut self,
        id: &str,
        scope: u64,
        purpose: Purpose,
        row: Option<String>,
    ) -> Result<Vec<ConversationUpdate>> {
        let card = self.validate_continuation(id, scope, purpose == Purpose::Aside)?;
        ensure!(
            !matches!(purpose, Purpose::Edit | Purpose::Clear | Purpose::Reconnect)
                || !self.asides.contains_key(id),
            "请先结束临时旁聊，再更改主会话的历史。"
        );
        ensure!(!card.continuation.staged(), "请先发送或取消上一次的编辑。");
        let stored = self.session(id)?.context("会话已移除。")?;
        let native = card.identity.as_deref().context("会话正在连接。")?;
        let window = self.continuity_window(
            card,
            purpose == Purpose::Aside
                && !matches!(card.state, EngineState::Ready { idle: true, .. }),
        );
        let mut cut = window.cut(
            purpose,
            row.as_deref(),
            card.spec.provider,
            id,
            native,
            &stored.title,
            &card.spec.cwd,
        )?;
        if cut.provider == ProviderId::Claude
            && let Some(anchor) = &mut cut.checkpoint
            && Uuid::parse_str(&anchor.through).is_err()
        {
            let root = card.hud.as_ref().and_then(|h| h.projects.as_deref());
            if let Some(uuid) =
                ReplaySource::claude_checkpoint(root, &cut.cwd, native, &anchor.through)
            {
                anchor.through = uuid;
            } else {
                cut.checkpoint = None;
            }
        }
        let mut restore = None;
        let mut unavailable = None;
        if purpose == Purpose::Edit {
            let plan = (|| -> Result<Plan> {
                let lease = self.exclusive_directory(id, &card.spec.cwd)?;
                let item = self
                    .conversation_timelines
                    .get(id)
                    .and_then(|t| {
                        t.items().iter().find(|item| {
                            row.as_deref()
                                == Some(&format!("live:{}:{}", item.id.generation, item.sequence))
                        })
                    })
                    .context("旧会话没有本次运行的文件快照。")?;
                let conversation::TimelineKind::UserText { turn_id, .. } = &item.kind else {
                    anyhow::bail!("原消息没有快照。")
                };
                card.worker.checkpoints.preview(lease, turn_id)
            })();
            match plan {
                Ok(plan) => restore = Some(plan),
                Err(err) => unavailable = Some(err.to_string()),
            }
        }
        let ticket = Uuid::new_v4().to_string();
        let isolated = checkout::offer(&cut, &ticket);
        let preview = Preview {
            worktree: isolated.clone(),
            ticket: ticket.clone(),
            purpose,
            source: stored.title,
            count: cut.rows.len(),
            last: cut.last(),
            edit: cut.edit.clone(),
            native: cut.checkpoint.is_some(),
            partial: cut.partial,
            attachments: cut.attachments,
            files: restore.as_ref().map(Plan::labels).unwrap_or_default(),
            files_unavailable: unavailable,
        };
        let offer = Offer {
            isolated,
            ticket,
            cut,
            generation: card.worker_generation,
            version: card.draft.version,
            watermark: self.watermark(id),
        };
        let state = &mut self.conversation_cards.get_mut(id).unwrap().continuation;
        state.offer = Some(offer);
        state.files = restore;
        Ok(vec![update(Update::Preview(preview))])
    }

    pub(super) fn take_offer(&mut self, id: &str, ticket: &str) -> Result<Cut> {
        let card = self
            .conversation_cards
            .get_mut(id)
            .context("会话已关闭。")?;
        let offer = card
            .continuation
            .offer
            .take()
            .filter(|o| o.ticket == ticket)
            .context("本次确认已过期，请重新选择。")?;
        let is_aside = offer.cut.purpose == Purpose::Aside;
        let scope = card.composer.scope;
        let card = self.validate_continuation(id, scope, is_aside)?;
        ensure!(
            offer.generation == card.worker_generation
                && card.identity.as_deref() == Some(&offer.cut.original)
                && (is_aside
                    || (self.watermark(id) == offer.watermark
                        && card.draft.version == offer.version)),
            "对话或草稿已更新，请重新选择。"
        );
        Ok(offer.cut)
    }

    fn stage(
        &mut self,
        root: &Path,
        id: &str,
        cut: Cut,
        files: bool,
    ) -> Result<Vec<ConversationUpdate>> {
        ensure!(
            matches!(cut.purpose, Purpose::Edit | Purpose::Clear)
                && (!files
                    || cut.purpose == Purpose::Edit
                        && self.conversation_cards[id].continuation.files.is_some()),
            "文件快照已失效。"
        );
        let card = self.conversation_cards.get_mut(id).context("会话已关闭")?;
        ensure!(!card.materials.occupied(), "请先暂存或移除原草稿的附件。");
        let mut record = ConversationModeRecord::load(root, id)?;
        let mut book = card.continuation.book.clone();
        let staged = Pending {
            cut,
            previous: card.draft.clone(),
            files,
        };
        let text = if staged.cut.purpose == Purpose::Edit {
            staged.cut.edit.clone()
        } else {
            card.draft.text.clone()
        };
        let notice = pending(&staged);
        book.pending = Some(staged);
        record.continuations = book.clone();
        record.draft = Some(ConversationDraft {
            text: text.clone(),
            ..Default::default()
        });
        record.save(root, id)?;
        card.set_draft(text);
        card.continuation.book = book;
        Ok(vec![notice, ConversationUpdate::Draft(card.draft.clone())])
    }

    fn cancel_continuation(&mut self, root: &Path, id: &str) -> Result<Vec<ConversationUpdate>> {
        let card = self.conversation_cards.get_mut(id).context("会话已关闭")?;
        card.continuation.offer = None;
        card.continuation.files = None;
        let Some(pending) = card.continuation.book.pending.as_ref() else {
            return Ok(vec![update(Update::Cancelled)]);
        };
        let restore = pending.cut.purpose == Purpose::Edit;
        let mut record = ConversationModeRecord::load(root, id)?;
        record.continuations.pending = None;
        record.draft = Some(if restore {
            pending.previous.clone()
        } else {
            card.draft.clone()
        });
        record.save(root, id)?;
        if let Some(old) = card.continuation.book.pending.take()
            && restore
        {
            card.set_draft(old.previous.text);
            card.draft.view = old.previous.view;
        }
        Ok(vec![
            update(Update::Cancelled),
            ConversationUpdate::Draft(card.draft.clone()),
        ])
    }

    pub(super) fn continue_action(
        &mut self,
        root: &Path,
        id: &str,
        scope: u64,
        action: Action,
    ) -> Vec<ConversationUpdate> {
        let result = (|| -> Result<Vec<ConversationUpdate>> {
            self.validate_continuation(id, scope, true)?;
            self.conversation_cards
                .get_mut(id)
                .unwrap()
                .continuation
                .set_root(root);
            match action {
                Action::Preview { purpose, row } => {
                    self.preview_continuation(id, scope, purpose, row)
                }
                Action::Confirm { ticket, files } => {
                    let cut = self.take_offer(id, &ticket)?;
                    if cut.purpose == Purpose::Aside {
                        self.begin_aside(root, id, cut)
                    } else if cut.purpose == Purpose::Reconnect {
                        self.reconnect(root, id, &cut)
                    } else {
                        self.stage(root, id, cut, files)
                    }
                }
                Action::Cancel => self.cancel_continuation(root, id),
                Action::OpenArchive { id: key } => {
                    let book = &self.conversation_cards[id].continuation.book;
                    ensure!(
                        book.archives.iter().any(|a| a.id == key),
                        "旧段不属于本卡。"
                    );
                    let previous: Previous = serde_json::from_reader(std::fs::File::open(
                        archive_path(root, id, &key)?,
                    )?)?;
                    Ok(vec![update(Update::Read {
                        title: previous.title,
                        rows: previous.rows,
                        partial: previous.partial,
                    })])
                }
                other => self.aside_action(id, other),
            }
        })();
        result.unwrap_or_else(|err| vec![message(err)])
    }
}

impl ShellOwner {
    /// Build a new provider session in the original directory. A new logical
    /// thread must not inherit a stale resume token or a pending approval.
    fn prepare_continuation(
        &self,
        root: &Path,
        id: &str,
        allocated_run_id: Option<String>,
    ) -> Result<(
        ConversationLaunchPlan,
        Option<String>,
        Option<crate::host_control::RunControlGuard>,
    )> {
        let card = self.conversation_cards.get(id).context("原会话已关闭")?;
        let include_control = allocated_run_id.is_some();
        let (pending_run_id, control_guard, launch_env, control_identity_file, foreman_roles) =
            if let Some(allocated_run_id) = allocated_run_id {
                let (env, guard, identity_file, roles) = self.conversation_control_setup(
                    root,
                    id,
                    &allocated_run_id,
                    card.spec.provider,
                );
                (Some(allocated_run_id), guard, env, identity_file, roles)
            } else {
                (None, None, self.launch_environment(), None, None)
            };
        let mut input = ConversationLaunchInput::new(root, &card.spec.cwd, card.spec.provider);
        input.environment = launch_env;
        input.subscriptions = self.subscriptions.clone();
        input.blocked_gateway_families = self.blocked_gateway_families.clone();
        input.antigravity_home = self.antigravity_home.clone();
        input.dsh_session_root = self.dsh_session_root.clone();
        if include_control {
            input.card_id = Some(id.to_owned());
            input.run_id = pending_run_id.clone();
            input.foreman_roles_markdown = foreman_roles;
            input.control_identity_file = control_identity_file;
        }
        let previous = card
            .gate
            .current
            .as_ref()
            .context("原会话的模型和权限尚未确认，请稍后重试。")?;
        ensure!(
            previous.cwd == card.spec.cwd && Some(&previous.facts.id) == card.identity.as_ref(),
            "原会话已变化，请刷新重试。"
        );
        let mut metadata = card.launch_metadata.clone();
        if !metadata.is_object() {
            metadata = json!({});
        }
        if let Some(obj) = metadata.as_object_mut() {
            for transient in [
                "restore_baseline",
                "dshPermissionPending",
                "codexPermissionPending",
                "acpPermissionPending",
                "claudePermissionPending",
                "catalogRollback",
            ] {
                obj.remove(transient);
            }
            if let Some(permission) = previous.facts.permission {
                let mode = match permission {
                    crate::protocol::PermissionFact::Claude(mode) => Some(mode.as_cli_str()),
                    crate::protocol::PermissionFact::Antigravity(mode) => Some(mode.as_id()),
                    _ => None,
                };
                if let Some(mode) = mode {
                    obj.insert("permissionMode".into(), mode.into());
                }
            }
            if let Some(model) = previous.facts.model.as_deref() {
                obj.insert("model".into(), model.into());
            }
            if let Some(effort) = previous.facts.effort.as_deref() {
                if card.spec.provider == ProviderId::Claude {
                    obj.insert("effort".into(), effort.into());
                } else if obj.get("providerSource").is_some()
                    || obj.get("agentEffort").is_some()
                {
                    obj.insert("agentEffort".into(), effort.into());
                }
                if card.spec.provider == ProviderId::Codex
                    && obj.get("reasoningEffort").is_some()
                {
                    obj.insert("reasoningEffort".into(), effort.into());
                }
            }
        }
        let has_binding_context = metadata.as_object().is_some_and(|obj| {
            obj.keys().any(|k| k != "cwd" && k != "provider")
        });
        if has_binding_context {
            input.binding = Some(ProviderBinding {
                id: format!("pending:{id}"),
                provider_session_id: format!("pending-{id}"),
                metadata,
                resumable: false,
                restore_state: "none".into(),
            });
        }
        let mut plan = conversation::launch::prepare(input)?;
        match &mut plan {
            ConversationLaunchPlan::Codex { reservation, .. } => {
                let seed = composer::sibling_settings(card)?;
                *reservation = Some(composer::read_sibling_settings(&seed["codexStart"])?);
            }
            ConversationLaunchPlan::Dsh { launch, .. } => {
                if let Some(model) = previous.facts.model.clone() {
                    launch.model = model;
                }
            }
            _ => {}
        }
        let calculated = restore::Launch::capture(&plan, &card.spec.cwd)
            .snapshot(&card.spec.cwd, previous.facts.clone());
        ensure!(
            calculated.fingerprint == previous.fingerprint,
            "当前账号或项目配置已变化，请重新核实后再继续。"
        );
        Ok((plan, pending_run_id, control_guard))
    }

    fn reconnect(&mut self, root: &Path, id: &str, cut: &Cut) -> Result<Vec<ConversationUpdate>> {
        let card = &self.conversation_cards[id];
        ensure!(
            !self.asides.contains_key(id)
                && !card.materials.occupied()
                && !card.continuation.blocks_switch()
                && !card.outbox.active()
                && card.submitted
                && !card.quit_draft.unknown,
            "请先完成首轮对话、待处理的消息或附件，再重连。"
        );
        let mut record = ConversationModeRecord::load(root, id)?;
        let stored = self.session(id)?.context("会话已关闭。")?;
        let saved = self.environment_provider_binding(id, &stored.kind)?;
        ensure!(
            saved.as_ref().is_some_and(
                |binding| binding.resumable && binding.provider_session_id == cut.original
            ) && self.pending_session_permission(id)?.is_none(),
            "原会话的身份或权限未确认。"
        );
        self.restore_baseline(&stored, cut.provider, saved.as_ref(), &record, false)?;
        record.identity = Some(cut.original.clone());
        record.unused = None;
        record.draft = Some(card.draft.clone());
        record.save(root, id)?;
        let card = self.conversation_cards.get_mut(id).unwrap();
        card.continuation.replacing = Some(Replace {
            plan: None,
            pending_run_id: None,
            control_guard: None,
            root: root.into(),
            record,
            deadline: Instant::now() + Duration::from_secs(15),
        });
        card.worker.request_shutdown();
        Ok(vec![update(Update::Opening)])
    }

    pub(super) fn replace_on_submit(
        &mut self,
        root: &Path,
        id: &str,
        generation: &str,
        version: u64,
    ) -> Result<Vec<ConversationUpdate>> {
        let allocated_run_id = (!self.conversation_fixtures).then(|| (self.next_id)());
        let card = self.conversation_cards.get(id).context("会话已关闭。")?;
        ensure!(!self.asides.contains_key(id), "请先结束旁聊。");
        self.validate_continuation(id, card.composer.scope, false)?;
        card.validate_draft(Some(generation), Some(version), true)?;
        card.validate_draft_send()?;
        card.check_text(
            &card.draft.text,
            false,
            &card.append_offsets,
            &card.history.uncertain,
        )?;
        let staged = card
            .continuation
            .book
            .pending
            .as_ref()
            .context("历史编辑已过期。")?;
        ensure!(
            card.identity.as_ref() == Some(&staged.cut.original)
                && staged.cut.cwd == card.spec.cwd
                && staged.cut.source_card == id
                && card.spec.provider == staged.cut.provider,
            "原会话已经变化，请取消并重新选择。"
        );
        let (plan, pending_run_id, control_guard) =
            self.prepare_continuation(root, id, allocated_run_id)?;
        let mut saved = ConversationModeRecord::load(root, id)?;
        ensure!(
            saved.switch_error().is_none()
                && saved.conversation_mode == ConversationMode::Conversation,
            "界面切换中，请稍后重试。"
        );
        // A crash or failed startup must leave the same pending action with
        // the user's latest edit, never automatically send it on a restart.
        saved.draft = Some(card.draft.clone());
        saved.save(root, id)?;
        let mut book = card.continuation.book.clone();
        let window = self.continuity_window(card, false);
        if !window.rows.is_empty() {
            let title = if staged.cut.purpose == Purpose::Clear {
                "清空之前"
            } else {
                "编辑之前"
            };
            book.archives.push(archive(root, id, &window, title)?);
        }
        if staged.cut.purpose == Purpose::Edit && !staged.previous.text.trim().is_empty() {
            card.outbox.preserve(&staged.previous)?;
        }
        if staged.files {
            let lease = self.exclusive_directory(id, &card.spec.cwd)?;
            card.continuation
                .files
                .as_ref()
                .context("重开后文件快照已失效，请取消并重新选择。")?
                .restore(&lease)?;
        }
        book.start(staged.cut.clone());
        let record = ConversationModeRecord {
            conversation_mode: ConversationMode::Conversation,
            draft: saved.draft,
            continuations: book,
            ..Default::default()
        };
        let card = self.conversation_cards.get_mut(id).unwrap();
        card.continuation.replacing = Some(Replace {
            plan: Some(plan),
            pending_run_id,
            control_guard,
            root: root.into(),
            record,
            deadline: Instant::now() + Duration::from_secs(15),
        });
        card.worker.request_shutdown();
        Ok(vec![update(Update::Opening)])
    }

    pub(super) fn poll_replacement(
        &mut self,
        id: &str,
        card: &mut ConversationCard,
        events: &mut Vec<OwnerEvent>,
    ) -> bool {
        let Some(replace) = card.continuation.replacing.as_ref() else {
            return false;
        };
        let result = card.worker.shutdown_result();
        if result.is_none() && Instant::now() < replace.deadline {
            return true;
        }
        let replace = card.continuation.replacing.take().unwrap();
        let next = (|| -> Result<ConversationCard> {
            result.context("原会话仍在关闭，未发送。")??;
            self.finish_conversation_run(id, card)?;
            let stored = self
                .session(id)?
                .filter(|s| s.archived_at.is_none() && Path::new(&s.cwd) == card.spec.cwd)
                .context("原会话目录已变化。")?;
            let Some(plan) = replace.plan else {
                // Resolve the live provider configuration through the normal
                // cold-restore path, including its account and permission gate.
                self.open_conversation_card(&replace.root, id, None, false)?;
                let mut next = self.conversation_cards.remove(id).context("重连未完成。")?;
                next.subscribe();
                self.conversation_timelines.remove(id);
                self.conversation_replay.remove(id);
                events.push(conversation_update(id, update(Update::Reconnected)));
                return Ok(next);
            };
            let mut next =
                ConversationCard::real(stored, &replace.record, plan, None, Some(&replace.root))?;
            next.pending_run_id = replace.pending_run_id;
            next._control_guard = replace.control_guard;
            next.outbox = outbox::Outbox::load(&replace.root, id);
            next.continuation.root = Some(replace.root);
            next.continuation.first_send = true;
            next.continuation.launching = true;
            next.quit_draft.changed(false);
            // Subscribe to the next worker, never reuse a bound operation.
            next.subscribe();
            Ok(next)
        })();
        match next {
            Ok(next) => *card = next,
            Err(error) => {
                card.worker_failed = true;
                card.state = EngineState::RecoveryFailed;
                events.push(conversation_update(id, message(error)));
                events.push(conversation_update(
                    id,
                    ConversationUpdate::State(card.state),
                ));
            }
        }
        true
    }
}

impl ConversationCard {
    /// Called only after a new identity and its provider binding have been
    /// committed. An ordinary resume never receives an automatic first send.
    pub(super) fn continuation_ready(&mut self) -> Result<Vec<ConversationUpdate>> {
        let Some(cut) = &self.continuation.book.origin else {
            return Ok(vec![]);
        };
        let native = self.identity.clone().context("无法核对新会话。")?;
        ensure!(native != cut.original, "分支错误地返回了原会话，未发送。");
        if let Some(target) = &self.continuation.book.target {
            ensure!(&native == target, "历史会话已更换，无法接续。");
            return Ok(self.continuation.project(true));
        }
        let root = self
            .continuation
            .root
            .as_deref()
            .context("缺少分段保存目录。")?;
        let mut record = ConversationModeRecord::load(root, &self.spec.card_id)?;
        ensure!(record.switch_error().is_none(), "界面正在切换。");
        self.continuation.book.target = Some(native);
        record.continuations = self.continuation.book.clone();
        record.identity = None;
        record.unused = None;
        record.backfill = None;
        record.draft = Some(self.draft.clone());
        record.conversation_mode = ConversationMode::Conversation;
        record.save(root, &self.spec.card_id)?;
        self.continuation.launching = false;
        let mut result = self.continuation.project(false);
        if self.outbox.has_saved() {
            result.push(self.outbox.update(None));
        }
        Ok(result)
    }

    pub(super) fn add_context_rows(&mut self, native: &str) {
        if let Some(cut) = self.continuation.book.origin.as_ref()
            && !cut.rows.is_empty()
            && self
                .continuation
                .book
                .target
                .as_deref()
                .is_none_or(|id| id == native)
            && (cut.checkpoint.is_none() || self.resume_expected.is_none())
        {
            self.replay_expected = Some(native.to_owned());
            self.replay_source = Some(ReplaySource::continued(self.replay_source.as_ref(), cut));
        }
    }

    pub(super) fn advance_continuation(&mut self, updates: &mut Vec<ConversationUpdate>) {
        if self.continuation.book.origin.is_none() {
            return;
        }
        if self.continuation.launching
            && (self.start_error.is_some()
                || self.worker_failed
                || matches!(self.state, EngineState::RecoveryFailed))
        {
            self.continuation.launching = false;
            self.continuation.first_send = false;
            self.worker_failed = true;
            updates.push(message(
                "未能打开新会话，消息未发送。重连可找回原卡和草稿。",
            ));
            return;
        }
        let mut accepted = false;
        for item in &mut *updates {
            if let ConversationUpdate::Envelope(envelope) = item
                && let conversation::ConversationEvent::MessageDone {
                    role: conversation::MessageRole::User,
                    text,
                    ..
                } = &mut envelope.event
            {
                let prefix = self.continuation.prefix();
                if let Some(clean) = text.strip_prefix(&prefix)
                    && !prefix.is_empty()
                {
                    *text = clean.to_owned();
                }
            }
            if matches!(item,ConversationUpdate::Receipt(r) if r.accepted) {
                accepted = true;
            }
        }
        if accepted && !self.continuation.book.delivered {
            self.continuation.book.delivered = true;
            if let Some(root) = self.continuation.root.as_deref() {
                let result = (|| -> Result<()> {
                    let mut record = ConversationModeRecord::load(root, &self.spec.card_id)?;
                    record.continuations = self.continuation.book.clone();
                    record.draft = (!self.draft.text.is_empty()).then(|| self.draft.clone());
                    record.save(root, &self.spec.card_id)
                })();
                if result.is_err() {
                    updates.push(message(
                        "消息已发送，但本机未能更新分段记录，请勿重复发送。",
                    ));
                }
            }
        }
        if self.continuation.first_send
            && self.binding_recorded
            && !self.continuation.launching
            && matches!(
                self.state,
                EngineState::Ready {
                    idle: true,
                    waiting: false,
                    ..
                }
            )
        {
            self.continuation.first_send = false;
            if let Err(fault) =
                self.submit(self.draft.text.clone(), None, SendIntent::NewTurn, true)
            {
                updates.push(fault.update());
            }
        }
    }
}

pub(super) struct Aside {
    card: ConversationCard,
    cut: Cut,
    timeline: Timeline,
    ready: bool,
    closing: bool,
    error: Option<String>,
}

impl Aside {
    pub(super) fn shutdown(&self) -> Result<()> {
        self.card.worker.shutdown()?;
        Ok(())
    }

    fn busy(&self) -> bool {
        !self.ready
            || self.card.pending.is_some()
            || !matches!(self.card.state, EngineState::Ready { idle: true, .. })
    }

    fn snapshot(&self) -> Update {
        let window = self
            .timeline
            .continuation_window(0, self.card.worker_generation, &self.card.continuation.answers);
        Update::Aside {
            rows: window.visible(),
            busy: self.busy() && self.error.is_none(),
            error: self.error.clone(),
        }
    }
}

impl ShellOwner {
    fn begin_aside(&mut self, root: &Path, id: &str, cut: Cut) -> Result<Vec<ConversationUpdate>> {
        ensure!(!self.asides.contains_key(id), "这张卡片已有旁聊。");
        let (plan, _, _) = self.prepare_continuation(root, id, None)?;
        let mut stored = self.session(id)?.context("会话已移除。")?;
        stored.id = format!("aside-{}", Uuid::new_v4());
        let mut record = ConversationModeRecord::default();
        record.continuations.start(cut.clone());
        let card = ConversationCard::real(stored, &record, plan, None, Some(root))?;
        let aside = Aside {
            card,
            cut,
            timeline: Default::default(),
            ready: false,
            closing: false,
            error: None,
        };
        let state = aside.snapshot();
        self.asides.insert(id.to_owned(), aside);
        Ok(vec![update(state)])
    }

    fn aside_action(&mut self, id: &str, action: Action) -> Result<Vec<ConversationUpdate>> {
        let aside = self.asides.get_mut(id).context("旁聊已结束。")?;
        ensure!(!aside.closing, "正在关闭旁聊。");
        match action {
            Action::Ask { text } => {
                ensure!(
                    !aside.busy()
                        && aside.error.is_none()
                        && !text.trim().is_empty()
                        && text.len() <= 32 * 1024,
                    "旁聊未就绪或内容过长，请重试。"
                );
                aside.card.check_text(&text, false, &[], &[])?;
                aside.card.submit(text, None, SendIntent::NewTurn, false)?;
            }
            Action::AsideApprove {
                meta,
                request_id,
                decision,
            } => {
                aside
                    .card
                    .worker
                    .send_command(ConversationWorkerCommand::AnswerApproval {
                        meta,
                        request_id,
                        decision,
                    })?;
            }
            Action::AsideAnswer {
                meta,
                request_id,
                answers,
            } => {
                aside
                    .card
                    .worker
                    .send_command(ConversationWorkerCommand::AnswerQuestion {
                        meta,
                        request_id,
                        answers,
                    })?;
            }
            Action::AsideCancel { meta, request_id } => {
                aside
                    .card
                    .worker
                    .send_command(ConversationWorkerCommand::CancelQuestion { meta, request_id })?;
            }
            Action::StopAside => {
                ensure!(aside.busy(), "没有正在进行的旁聊任务。");
                aside
                    .card
                    .worker
                    .send_command(ConversationWorkerCommand::Stop)?;
            }
            Action::CloseAside => {
                aside.closing = true;
                aside.card.worker.request_shutdown();
            }
            Action::KeepAside => {
                ensure!(!aside.busy() && aside.error.is_none(), "请先等旁聊完成。");
                let mut cut = aside.cut.clone();
                cut.purpose = Purpose::Branch;
                cut.checkpoint = None;
                let rows = aside
                    .timeline
                    .continuation_window(0, aside.card.worker_generation, &aside.card.continuation.answers)
                    .visible();
                ensure!(
                    rows.last().is_some_and(|line| !line.user),
                    "旁聊还没有完成的回复。"
                );
                cut.rows.extend(rows);
                ensure!(
                    cut.rows.len() <= 128
                        && cut.rows.iter().map(|l| l.text.len() + 32).sum::<usize>() <= 64 * 1024,
                    "旁聊过长，请只带回需要的回答。"
                );
                let ticket = Uuid::new_v4().to_string();
                let isolated = checkout::offer(&cut, &ticket);
                let preview = Preview {
                    worktree: isolated.clone(),
                    ticket: ticket.clone(),
                    purpose: cut.purpose,
                    source: cut.source.clone(),
                    count: cut.rows.len(),
                    last: cut.last(),
                    edit: String::new(),
                    native: false,
                    partial: cut.partial,
                    attachments: false,
                    files: vec![],
                    files_unavailable: None,
                };
                let watermark = self.watermark(id);
                let card = self
                    .conversation_cards
                    .get_mut(id)
                    .context("原会话已关闭。")?;
                card.continuation.offer = Some(Offer {
                    isolated,
                    ticket,
                    cut,
                    generation: card.worker_generation,
                    version: card.draft.version,
                    watermark,
                });
                return Ok(vec![update(Update::Preview(preview))]);
            }
            _ => anyhow::bail!("未知的旁聊操作。"),
        }
        Ok(vec![update(aside.snapshot())])
    }

    pub(super) fn poll_asides(&mut self) -> Vec<OwnerEvent> {
        use conversation::ConversationEvent as Event;
        let mut events = Vec::new();
        self.asides.retain(|id, aside| {
            if !self.conversation_cards.contains_key(id) && !aside.closing {
                aside.closing = true;
                aside.card.worker.request_shutdown();
            }
            if aside.closing {
                if let Some(result) = aside.card.worker.shutdown_result() {
                    if result.is_err() {
                        events.push(conversation_update(
                            id,
                            message("旁聊未确认退出，请检查任务。"),
                        ));
                    }
                    events.push(conversation_update(id, update(Update::Closed)));
                    return false;
                }
                return true;
            }
            let mut updates = aside.card.poll_events(false, 128);
            if updates.is_empty() {
                return true;
            }
            aside.card.advance_continuation(&mut updates);
            let mut redraw = false;
            for item in updates {
                match item {
                    ConversationUpdate::Envelope(envelope) => {
                        match &envelope.event {
                            Event::Ready => {
                                if envelope.meta.session_id == aside.cut.original {
                                    aside.card.worker.request_shutdown();
                                    aside.error = Some("未能建立独立会话。".into());
                                } else {
                                    aside.ready = true;
                                }
                                redraw = true;
                            }
                            Event::ApprovalRequested { .. }
                            | Event::QuestionRequested { .. }
                            | Event::RequestResolved { .. } => {
                                // The side worker rechecks its own card, native id,
                                // generation and request id before accepting an answer.
                                events.push(conversation_update(
                                    id,
                                    update(Update::AsideRequest(envelope.clone())),
                                ));
                                redraw = true;
                            }
                            Event::MessageDone { .. }
                            | Event::TurnEnded { .. }
                            | Event::Error { .. } => redraw = true,
                            _ => {}
                        }
                        aside.timeline.apply(envelope);
                    }
                    ConversationUpdate::State(_) | ConversationUpdate::Receipt(_) => redraw = true,
                    ConversationUpdate::Error { message, .. } => {
                        aside.error = Some(message);
                        redraw = true;
                    }
                    _ => {}
                }
            }
            if redraw {
                events.push(conversation_update(id, update(aside.snapshot())));
            }
            true
        });
        events
    }
}
