//! Material grants are domain facts, never editable fields in a desktop request.
use crate::conversation::{EventMeta, ProviderId, composer::materials::*};
use serde_json::Value;
use std::sync::{Arc, Mutex};

use std::path::PathBuf;
mod paths;

#[derive(Clone, PartialEq, Eq)]
struct Workspace {
    database: PathBuf,
    binding: Option<paths::NativeBinding>,
    device: u64,
    inode: u64,
    root: PathBuf,
    root_node: (u64, u64),
    cwd: PathBuf,
    context: String,
    kind: String,
    task: String,
    task_context: Option<String>,
    generation: u64,
}

impl Workspace {
    fn resolve(db: &rusqlite::Connection, target: &Target, generation: u64) -> Result<Self, Error> {
        let database = PathBuf::from(db.path().ok_or(Error::Denied)?);
        let (user, (device, inode)) = Self::principal(&database)?;
        if !target.valid() || user != target.user {
            return Err(Error::Denied);
        }
        let (workspace_root, context_cwd, session_cwd, context, kind, task, task_context): (
            String,
            String,
            Option<String>,
            String,
            String,
            String,
            Option<String>,
        ) = db
            .query_row(
                "SELECT w.root_directory,e.cwd,s.cwd,e.id,e.kind,t.id,t.execution_context_id FROM sessions s
             JOIN tasks t ON t.id=s.task_id
             JOIN workspaces w ON w.id=t.workspace_id
             JOIN execution_contexts e ON e.id=s.execution_context_id AND e.workspace_id=w.id
             WHERE s.id=?1 AND s.kind=?2 AND w.id=?3
             AND s.archived_at IS NULL AND t.archived_at IS NULL
             AND e.archived_at IS NULL AND w.archived_at IS NULL
             AND s.status!='archived' AND t.status!='archived'",
                rusqlite::params![
                    target.card,
                    super::provider_kind(target.provider),
                    target.workspace
                ],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                },
            )
            .map_err(|_| Error::Denied)?;
        if !matches!(kind.as_str(), "plain-directory" | "git-worktree")
            || (kind == "plain-directory" && context_cwd != workspace_root)
        {
            return Err(Error::Denied);
        }
        let root = PathBuf::from(if kind == "git-worktree" {
            &context_cwd
        } else {
            &workspace_root
        });
        let cwd = PathBuf::from(
            session_cwd
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| context_cwd.clone()),
        );
        if !cwd.starts_with(&context_cwd) {
            return Err(Error::Denied);
        }
        #[cfg(unix)]
        let (root, root_node) = {
            use std::os::unix::fs::MetadataExt;
            if !root.is_absolute() || !root.is_dir() {
                return Err(Error::Denied);
            }
            let meta = root.metadata().map_err(|_| Error::Denied)?;
            (
                root.canonicalize().map_err(|_| Error::Denied)?,
                (meta.dev(), meta.ino()),
            )
        };
        #[cfg(windows)]
        let root_node = Grant::windows_directory(&root)?.1;
        Ok(Self {
            database,
            binding: None,
            root_node,
            cwd,
            context,
            kind,
            task,
            task_context,
            device,
            inode,
            root,
            generation,
        })
    }

    fn principal(database: &std::path::Path) -> Result<(String, (u64, u64)), Error> {
        #[cfg(windows)]
        return Grant::windows_database(database);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let m = database.symlink_metadata().map_err(|_| Error::Denied)?;
            // SAFETY: process identity queries have no preconditions.
            let (uid, effective) = unsafe { (libc::getuid(), libc::geteuid()) };
            if !m.is_file() || uid != effective || m.uid() != uid {
                return Err(Error::Denied);
            }
            Ok((format!("unix:{uid}"), (m.dev(), m.ino())))
        }
    }

    // The worker cannot borrow the owner's SQLite connection. Never create a DB
    // or wait behind a writer while checking a queued operation.
    fn check_write(&self, target: &Target, generation: u64) -> Result<(), Error> {
        use rusqlite::{Connection, OpenFlags};
        if Self::principal(&self.database)? != (target.user.clone(), (self.device, self.inode)) {
            return Err(Error::Changed);
        }
        let db = Connection::open_with_flags(
            &self.database,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| Error::Changed)?;
        db.busy_timeout(std::time::Duration::ZERO)
            .map_err(|_| Error::Changed)?;
        if self.resolve_again(&db, target, generation)? != *self {
            return Err(Error::Changed);
        }
        Ok(())
    }
}

#[cfg(unix)]
impl super::ShellOwner {
    /// Only for the connection authority and native picker. Never deserialize
    /// these inputs from a desktop command. The picker supplies only new handles.
    /// A different destination needs fresh grants and explicit reconfirmation.
    #[allow(dead_code)]
    pub(super) fn refresh_originals(
        &mut self,
        card_id: &str,
        generation: u64,
        target: Target,
        limits: Limits,
        selected: Vec<(PathBuf, std::fs::File)>,
    ) -> Result<(), Error> {
        let card = self
            .conversation_cards
            .get_mut(card_id)
            .ok_or(Error::Denied)?;
        // A callback for an older card/session must not disturb a newer preview.
        if target.card != card_id
            || card.spec.provider != target.provider
            || !card.ready_identity_matches(card_id, Some(&target.session))
            || generation != card.worker_generation
        {
            return Err(Error::Denied);
        }
        let available = card.materials_available() && !card.composer.busy(&card.draft);
        let tray = &mut card.materials;
        let workspace = Workspace::resolve(&self.connection, &target, generation)
            .inspect_err(|_| tray.revoke())?;
        let previous = snapshot(&tray.grants).ok().filter(|facts| {
            tray.paths.is_none()
                && tray.workspace.as_ref() == Some(&workspace)
                && facts.0.target == target
                && facts.0.limits == limits
        });
        if previous.is_none() {
            tray.revoke();
        }
        if !available || tray.pending.is_some() {
            return Err(Error::Busy);
        }
        if selected.is_empty()
            || selected.len() > limits.count
            || limits.bytes == 0
            || limits.mime.is_empty()
        {
            return Err(Error::Denied);
        }
        // Build off to the side. An invalid selection cannot consume existing rights.
        let mut files = Vec::new();
        let mut remaining = limits.bytes;
        if let Some(facts) = previous
            && !tray.anchors.is_empty()
        {
            let summaries = tray.draft.review(&facts.0, &facts.1)?;
            if summaries.len() > limits.count - selected.len() {
                return Err(Error::Limit);
            }
            for summary in summaries {
                remaining = remaining.checked_sub(summary.bytes).ok_or(Error::Limit)?;
            }
            files.extend(
                facts
                    .0
                    .files
                    .iter()
                    .filter(|g| tray.confirmed(&g.path))
                    .cloned(),
            );
        }
        for (path, handle) in selected {
            if files.iter().any(|g| g.path == path) {
                return Err(Error::Changed);
            }
            let size = handle.metadata().map_err(|_| Error::Denied)?.len();
            remaining = remaining
                .checked_sub(usize::try_from(size).map_err(|_| Error::Limit)?)
                .ok_or(Error::Limit)?;
            files.push(Grant::original(workspace.root.clone(), path, handle)?);
        }
        let ctx = Context {
            target,
            limits,
            files,
        };
        // Writes already queued retain the old, now empty slot, never the new handles.
        *tray.grants.lock().map_err(|_| Error::Denied)? = None;
        tray.grants = Arc::new(Mutex::new(Some(Arc::new((ctx, vec![])))));
        tray.workspace = Some(workspace);
        Ok(())
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // A queued Write may still own the shared grants after card teardown.
        self.revoke();
    }
}

impl Tray {
    pub(super) fn check_workspace(&mut self, db: &rusqlite::Connection, generation: u64) {
        if let Some(workspace) = &self.workspace
            && snapshot(&self.grants)
                .and_then(|f| workspace.resolve_again(db, &f.0.target, generation))
                .as_ref()
                != Ok(workspace)
        {
            self.revoke();
        }
    }
}

// Snapshot by identity. File I/O and decoding must never hold the grant lock.
type Facts = Arc<(Context, Vec<Source>)>;
type Grants = Arc<Mutex<Option<Facts>>>;
fn snapshot(grants: &Grants) -> Result<Facts, Error> {
    grants
        .lock()
        .map_err(|_| Error::Denied)?
        .clone()
        .ok_or(Error::Denied)
}
fn current(grants: &Grants, facts: &Facts) -> bool {
    snapshot(grants).is_ok_and(|actual| Arc::ptr_eq(facts, &actual))
}
#[derive(Default)]
pub(super) struct Tray {
    probe: Option<paths::Probe>,
    paths: Option<paths::Index>,
    paths_revoked: bool,
    failed_scope: Option<String>,
    workspace: Option<Workspace>,
    grants: Grants,
    pending: Option<Pending>,
    blocked: bool,
    missing: bool,
    draft: MaterialDraft,
    pub(super) anchors: Vec<usize>,
}

impl Tray {
    pub(super) fn restored(missing: bool) -> Self {
        let mut tray = Self::default();
        tray.missing = missing;
        tray.blocked = missing;
        tray
    }

    pub(super) fn needs_reattachment(&self) -> bool {
        self.missing || self.pending.is_some() || self.draft.states().next().is_some()
    }

    pub(super) fn missing(&self) -> bool {
        self.missing && self.pending.is_none()
    }

    #[cfg(test)]
    pub(super) fn authorize_fixture(&self, ctx: Context, sources: Vec<Source>) {
        *self.grants.lock().unwrap() = Some(Arc::new((ctx, sources)));
    }
    #[cfg(test)]
    pub(super) fn change_fixture(&self, change: impl FnOnce(&mut Context)) {
        change(&mut Arc::make_mut(self.grants.lock().unwrap().as_mut().unwrap()).0)
    }
    fn confirmed(&self, path: &std::path::Path) -> bool {
        self.draft.states().any(
            |(id, _)| matches!(self.draft.selection(id), Some(Selection::File(p)) if p == path),
        )
    }

    pub(super) fn revoke(&mut self) {
        self.draft.invalidate_confirmation();
        if self.pending.take().is_some() {
            self.blocked = true;
        }
        if let Ok(mut grants) = self.grants.lock() {
            *grants = None;
        }
        {
            self.workspace = None;
            self.paths_revoked |= self.paths.take().is_some();
        }
    }
    pub(super) fn occupied(&self) -> bool {
        self.missing || self.holds_selection()
    }
    // A missing-item notice blocks a text-only send, but has no grant or
    // selection that could be lost when re-opening the workspace picker.
    pub(super) fn holds_selection(&self) -> bool {
        (self.blocked && !self.missing) || self.pending.is_some() || !self.anchors.is_empty()
    }
    pub(super) fn check(&self, card: &str, session: &str) -> bool {
        let Ok(facts) = snapshot(&self.grants) else {
            return false;
        };
        let (ctx, sources) = facts.as_ref();

        ctx.target.card == card
            && ctx.target.session == session
            && self.draft.review(ctx, sources).is_ok()
            && current(&self.grants, &facts)
    }
    pub(super) fn write(&self, meta: &EventMeta, text: String) -> Write {
        Write {
            destination: self.paths.as_ref().and_then(|index| index.authority.destination()).cloned(),
            grants: self.grants.clone(),
            workspace: self.workspace.clone(),
            draft: self.draft.clone(),
            anchors: self.anchors.clone(),
            text,
            meta: meta.clone(),
            scope: None,
        }
    }
    pub(super) fn is_redacted_batch(&self, ids: &[Uuid]) -> bool {
        self.blocked
            && self.pending.is_none()
            && !ids.is_empty()
            && self
                .draft
                .states()
                .map(|(id, _)| id)
                .eq(ids.iter().copied())
    }

    pub(super) fn consumed(&mut self) {
        self.missing = false;
        if self.workspace.is_some() && !self.has_paths() {
            self.revoke();
        }
        self.blocked = false;
        self.draft = MaterialDraft::default();
        self.anchors.clear();
    }
}

pub(crate) struct Write {
    pub(crate) destination: Option<Arc<crate::conversation::codex::PathDestination>>,
    workspace: Option<Workspace>,
    grants: Grants,
    draft: MaterialDraft,
    anchors: Vec<usize>,
    text: String,
    meta: EventMeta,
    pub(crate) scope: Option<String>,
}
impl Write {
    /// Called on the worker after draining native events, before the first RPC.
    pub(crate) fn blocks(&self, op: &str) -> Result<Value, Error> {
        let facts = snapshot(&self.grants)?;
        let (ctx, sources) = facts.as_ref();
        if ctx.target.card != self.meta.card_id
            || ctx.target.session != self.meta.session_id
            || ctx.target.provider != self.meta.provider
        {
            return Err(Error::Changed);
        }
        if ctx.target.provider != crate::conversation::ProviderId::Codex && self.workspace.as_ref().is_some_and(|w| w.binding.is_some())
            && (self.scope.as_ref() != Some(&ctx.target.route) || self.draft.states().any(|(id, _)|
                !matches!(self.draft.selection(id), Some(Selection::Path(_) | Selection::Picked(..) | Selection::Clipboard(_)))))
        {
            return Err(Error::Changed);
        }
        let prepared = self.draft.clone().prepare(ctx, sources, op)?;
        if prepared.blocks().len() != self.anchors.len() {
            return Err(Error::Changed);
        }
        let mut blocks = vec![];
        let mut start = 0;
        // Some clients concatenate neighboring text blocks verbatim for their
        // prompt or transcript. Separate references without changing the
        // approved path literal, the user's spacing, or image positions.
        let mut previous_path = false;
        let mut selections = self.draft.states();
        for (&end, block) in self.anchors.iter().zip(prepared.blocks()) {
            let (id, _) = selections.next().ok_or(Error::Changed)?;
            let path = matches!(self.draft.selection(id), Some(Selection::Path(_)));
            let part = self.text.get(start..end).ok_or(Error::Changed)?;
            let mut text = part.to_owned();
            if previous_path && !text.is_empty() && !text.starts_with(char::is_whitespace) {
                text.insert(0, '\n');
            }
            if path && (!text.is_empty() || previous_path) && !text.ends_with(char::is_whitespace) {
                text.push('\n');
            }
            if !text.is_empty() { blocks.push(literal(ctx, text)?); }
            blocks.push(block.clone());
            previous_path = path;
            start = end;
        }
        if start < self.text.len() {
            let mut tail = self.text[start..].to_owned();
            if previous_path && !tail.starts_with(char::is_whitespace) {
                tail.insert(0, '\n');
            }
            blocks.push(literal(ctx, tail)?);
        }
        if let Some(workspace) = &self.workspace {
            workspace.check_write(&ctx.target, self.meta.generation)?;
        }
        if !current(&self.grants, &facts) {
            return Err(Error::Changed);
        }
        Ok(Value::Array(blocks))
    }
}
use crate::protocol::{MaterialEdit, MaterialPick, MaterialRow, MaterialView};
use uuid::Uuid;

struct Pending {
    facts: std::sync::Weak<(Context, Vec<Source>)>,
    token: Option<std::ops::Range<usize>>,
    id: String,
    draft: MaterialDraft,
    anchors: Vec<usize>,
    generation: String,
    created_version: u64,
    version: u64,
}

impl Tray {
    pub(super) fn has_paths(&self) -> bool {
        self.paths.is_some()
    }
    pub(super) fn has_references(&self, card: &str, session: &str) -> bool {
        if let Some(index) = &self.paths {
            return index.checked
                && snapshot(&self.grants).is_ok_and(|f| {
                    f.0.target.card == card && f.0.target.session == session && f.0.limits.literal
                });
        }
        !self.references(card, session, "").is_empty()
    }
    fn images_available(&self) -> bool {
        self.paths.as_ref().is_some_and(|index| index.checked && index.authority.images())
    }
    pub(super) fn files_available(&self, card: &str, session: &str) -> bool {
        self.grants.lock().ok().is_some_and(|facts| {
            facts.as_deref().is_some_and(|(ctx, _)| {
                ctx.target.card == card
                    && ctx.target.session == session
                    && (ctx.files.iter().any(|f| f.attach) || self.images_available())
            })
        })
    }
    // Only replay deltas after draft_edits has validated the entire batch.
    // Text inserted at the material's exact position follows that material.
    pub(super) fn anchored(&self) -> Vec<(Uuid, usize)> {
        self.draft
            .states()
            .map(|(id, _)| id)
            .zip(self.anchors.iter().copied())
            .collect()
    }
    pub(super) fn edited(anchors: &mut [(Uuid, usize)], edits: &[crate::protocol::DraftEdit]) {
        for edit in edits {
            let crate::protocol::DraftEdit::Replace {
                start, end, insert, ..
            } = *edit
            else {
                continue;
            };
            for (_, anchor) in anchors.iter_mut() {
                if *anchor > start {
                    *anchor = start + insert + anchor.saturating_sub(end);
                }
            }
        }
    }

    pub(super) fn apply_draft_edits(
        &mut self,
        ops: &[crate::protocol::DraftEdit],
        next_version: u64,
    ) {
        let Some(mut p) = self.pending.take() else {
            return;
        };
        let mut anchored: Vec<(Uuid, usize)> =
            p.anchors.iter().copied().map(|pos| (Uuid::nil(), pos)).collect();
        for op in ops {
            let crate::protocol::DraftEdit::Replace {
                start, end, insert, ..
            } = *op
            else {
                return;
            };
            Self::edited(&mut anchored, std::slice::from_ref(op));
            if let Some(ref mut range) = p.token {
                if end <= range.start {
                    let removed = end - start;
                    range.start = range.start - removed + insert;
                    range.end = range.end - removed + insert;
                } else if start < range.end {
                    // User modified or deleted the referenced @token itself.
                    return;
                }
            }
        }
        p.anchors = anchored.into_iter().map(|(_, pos)| pos).collect();
        p.version = next_version;
        self.pending = Some(p);
    }

    pub(super) fn clear_stale_pending(&mut self, current_version: u64) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.version != current_version)
        {
            self.pending = None;
        }
    }

    pub(super) fn clear_pending_id(&mut self, id: &str) {
        if self.pending.as_ref().is_some_and(|p| p.id == id) {
            self.pending = None;
        }
    }
    pub(super) fn ready(&self) -> bool {
        !self.missing && !self.blocked && self.pending.is_none() && !self.anchors.is_empty()
    }
    pub(super) fn redacted(
        &mut self,
        scope: u64,
        body: &crate::protocol::ConversationDraft,
    ) -> MaterialView {
        self.blocked = true;
        self.pending = None;
        MaterialView {
            scope,
            generation: body.generation.clone(),
            version: body.version,
            destination: String::new(),
            preview: false,
            blocked: true,
            choices: vec![],
            request_id: 0,
            older: false,
            newer: false,
            rows: self
                .draft
                .states()
                .map(|(id, _)| MaterialRow {
                    id: id.to_string(),
                    image_id: None,
                    name: String::new(),
                    kind: String::new(),
                    count: 0,
                    bytes: 0,
                    text: None,
                })
                .chain(self.missing.then(|| MaterialRow {
                    id: "discard".into(),
                    image_id: None,
                    name: String::new(),
                    kind: "reattach".into(),
                    count: 0,
                    bytes: 0,
                    text: None,
                }))
                .collect(),
        }
    }
    pub(super) fn accepts(&self, r: &crate::protocol::MaterialRequest, revision: u64) -> bool {
        // Only Select may convert an opaque search row into an absolute path.
        if self.has_paths() {
            match &r.edit {
                MaterialEdit::ReferenceFiles { revision: selected, paths } => {
                    return *selected == revision && self.pending.is_none()
                        && !paths.is_empty() && paths.len() <= 16;
                }
                MaterialEdit::Preview(items) => {
                    use crate::protocol::DesktopImage;
                    let confirmed = self.draft.states().filter(|(id, _)| matches!(
                        self.draft.selection(*id), Some(Selection::Picked(..) | Selection::Clipboard(_))
                    )).count();
                    let mut left = DesktopImage::MAX_BYTES;
                    return self.images_available() && self.pending.is_none()
                        && !items.is_empty() && items.len() + confirmed <= DesktopImage::MAX_COUNT
                        && items.iter().all(|pick| {
                            let MaterialPick::Image(image) = pick else { return false };
                            let Some(next) = left.checked_sub(image.len_bytes()) else { return false };
                            left = next;
                            image.revision == revision
                        });
                }
                MaterialEdit::Recheck => return false,
                _ => {}
            }
        }
        match &r.edit {
            MaterialEdit::Inspect => true,
            MaterialEdit::Cancel(id) => self.pending.as_ref().is_some_and(|p| p.id == *id),
            MaterialEdit::Confirm(id) => self.pending.as_ref().is_some_and(|p| {
                p.id == *id
                    && p.generation == r.generation
                    && r.version >= p.created_version
                    && r.version <= p.version
            }),
            // Decode legacy requests, but never turn a conversation selection into a send.
            MaterialEdit::ReferenceFiles { .. } | MaterialEdit::Page { .. } | MaterialEdit::Toggle { .. } => false,
            MaterialEdit::Preview(items) => self.pending.is_none()
                && !items.iter().any(|item| matches!(item, MaterialPick::Quote { .. })),
            _ => self.pending.is_none(),
        }
    }
    pub(super) fn edit(
        &mut self,
        edit: MaterialEdit,
        scope: u64,
        body: &mut crate::protocol::ConversationDraft,
        card: &str,
        session: &str,
    ) -> MaterialView {
        let mut view = MaterialView {
            scope,
            generation: body.generation.clone(),
            version: body.version,
            destination: String::new(),
            rows: vec![],
            choices: vec![],
            request_id: 0,
            older: false,
            newer: false,
            preview: false,
            blocked: true,
        };
        let appending = self.workspace.is_some()
            && !self.anchors.is_empty()
            && (matches!(edit, MaterialEdit::Preview(_))
                || matches!(edit, MaterialEdit::Confirm(_) | MaterialEdit::Inspect)
                    && self
                        .pending
                        .as_ref()
                        .is_some_and(|p| p.anchors.len() > self.anchors.len()));
        let release = matches!(
            edit,
            MaterialEdit::Cancel(_) | MaterialEdit::Remove(_) | MaterialEdit::Confirm(_)
        );
        let failure = self.try_edit(edit, &mut view, body, card, session).is_err();
        // make_mut detaches Weak pointers. Never prune the backing facts of a live preview.
        if failure {
            self.pending = None;
        }
        if self.workspace.is_some()
            && !self.has_paths()
            && self.pending.is_none()
            && (release || failure)
        {
            if self.anchors.is_empty() {
                self.revoke();
            } else if let Ok(mut grants) = self.grants.lock()
                && let Some(facts) = grants.as_mut()
            {
                Arc::make_mut(facts)
                    .0
                    .files
                    .retain(|grant| self.confirmed(&grant.path));
            }
        }
        if failure && appending && self.check(card, session) {
            return self.edit(MaterialEdit::Inspect, scope, body, card, session);
        }
        if failure {
            return self.redacted(scope, body);
        }
        view
    }
    fn try_edit(
        &mut self,
        edit: MaterialEdit,
        view: &mut MaterialView,
        body: &mut crate::protocol::ConversationDraft,
        card: &str,
        session: &str,
    ) -> Result<(), Error> {
        if matches!(edit, MaterialEdit::Inspect) && (self.blocked || !self.occupied()) {
            return Err(Error::Changed);
        }
        // A changed draft invalidates the insertion range. Only return a cancellation handle.
        if matches!(edit, MaterialEdit::Inspect)
            && let Some(p) = &self.pending
            && (p.generation != body.generation || p.version != body.version)
        {
            view.preview = true;
            view.rows.push(MaterialRow {
                id: p.id.clone(),
                image_id: None,
                name: String::new(),
                kind: String::new(),
                count: 0,
                bytes: 0,
                text: None,
            });
            return Ok(());
        }
        if let MaterialEdit::Cancel(id) = &edit {
            if !self.pending.as_ref().is_some_and(|p| &p.id == id) {
                return Err(Error::Changed);
            }
            self.pending = None;
            if self.missing {
                return Err(Error::Changed);
            }
            if self.anchors.is_empty() {
                self.blocked = false;
                view.blocked = false;
                return Ok(());
            }
        }
        if let MaterialEdit::Remove(id) = &edit {
            if id == "discard" && self.blocked {
                if std::mem::take(&mut self.missing) {
                    body.version += 1;
                    view.version = body.version;
                }
                self.pending = None;
                self.blocked = false;
            } else {
                let id = Uuid::parse_str(id).map_err(|_| Error::Changed)?;
                let pos = self
                    .draft
                    .states()
                    .position(|(i, _)| i == id)
                    .ok_or(Error::Changed)?;
                if !self.draft.remove(id) {
                    return Err(Error::Busy);
                }
                self.anchors.remove(pos);
                self.pending = None;
                body.version += 1;
                view.version = body.version;
            }
            if self.anchors.is_empty() {
                self.blocked = false;
                view.blocked = false;
                return Ok(());
            }
        }
        let facts = snapshot(&self.grants)?;
        let (ctx, sources) = facts.as_ref();
        if ctx.target.card != card || ctx.target.session != session {
            return Err(Error::Changed);
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| !p.facts.ptr_eq(&Arc::downgrade(&facts)))
        {
            return Err(Error::Changed);
        }
        match edit {
            MaterialEdit::Preview(items) => {
                if items.is_empty() || items.len() > ctx.limits.count || self.pending.is_some() {
                    return Err(Error::Limit);
                }
                if self.workspace.is_some() && !self.has_paths() {
                    if !self.anchors.is_empty() {
                        self.draft.review(ctx, sources)?;
                    }
                    let mut new_files = ctx.files.iter().filter(|g| !self.confirmed(&g.path));
                    for item in &items {
                        if !matches!(item,MaterialPick::Original(p) if new_files.next().is_some_and(|g| &g.path == p))
                        {
                            return Err(Error::Denied);
                        }
                    }
                    if new_files.next().is_some() {
                        return Err(Error::Denied);
                    }
                }
                let mut draft = self.draft.clone();
                let mut anchors = self.anchors.clone();
                for item in items {
                    let selection = match item {
                        MaterialPick::Image(image) => {
                            if !self.images_available() { return Err(Error::Denied); }
                            image.selection(&self.workspace.as_ref().ok_or(Error::Denied)?.root)?
                        }
                        MaterialPick::Original(p) => Selection::File(p),
                        MaterialPick::Path(p) => Selection::Path(p),
                        MaterialPick::Text { path, range } => Selection::Text { path, range },
                        MaterialPick::Quote { .. } => return Err(Error::Denied),
                    };
                    draft.add(preview(ctx, &selection, sources)?)?;
                    anchors.push(body.text.len());
                }
                draft.review(ctx, sources)?;
                self.pending = Some(Pending {
                    facts: Arc::downgrade(&facts),
                    id: Uuid::new_v4().to_string(),
                    draft,
                    token: None,
                    anchors,
                    generation: body.generation.clone(),
                    created_version: body.version,
                    version: body.version,
                });
            }
            MaterialEdit::Recheck => {
                let mut draft = self.draft.clone();
                let batch = draft.repreview(ctx, sources)?;
                draft.reconfirm(batch, ctx, sources)?;
                self.pending = Some(Pending {
                    facts: Arc::downgrade(&facts),
                    id: Uuid::new_v4().to_string(),
                    draft,
                    token: None,
                    anchors: self.anchors.clone(),
                    generation: body.generation.clone(),
                    created_version: body.version,
                    version: body.version,
                });
            }
            MaterialEdit::Confirm(id) => {
                let p = self.pending.take().ok_or(Error::Changed)?;
                if p.id != id || p.generation != body.generation || p.version != body.version {
                    return Err(Error::Changed);
                }
                p.draft.review(ctx, sources)?;
                if !current(&self.grants, &facts) {
                    return Err(Error::Changed);
                }
                let mut p = p;
                if p.anchors
                    .iter()
                    .any(|&a| a > body.text.len() || !body.text.is_char_boundary(a))
                {
                    return Err(Error::Changed);
                }
                if let Some(range) = p.token {
                    if body.text.get(range.clone()).is_none() {
                        return Err(Error::Changed);
                    }
                    p.anchors.pop();
                    for a in &mut p.anchors {
                        if *a > range.start {
                            *a = range.start + a.saturating_sub(range.end)
                        }
                    }
                    let index = p.anchors.partition_point(|a| *a <= range.start);
                    p.anchors.insert(index, range.start);
                    p.draft.place_last(index);
                    body.text.replace_range(range, "");
                }
                self.draft = p.draft;
                self.anchors = p.anchors;
                self.missing = false;
                body.version += 1;
                view.version = body.version;
            }
            MaterialEdit::Inspect => {}
            MaterialEdit::ReferenceFiles { .. } | MaterialEdit::Page { .. } | MaterialEdit::Toggle { .. } => return Err(Error::Denied),
            MaterialEdit::Cancel(_) | MaterialEdit::Remove(_) => {}
        }
        // A workspace path preview belongs to the card that opened it. The
        // opaque card ID is for the grant check, not a user-recognizable name.
        view.destination = if self.has_paths() {
            let name = match ctx.target.provider {
                ProviderId::Claude => "Claude",
                ProviderId::Codex => "Codex",
                ProviderId::Antigravity => "Antigravity",
                ProviderId::Dsh => "DSH",
            };
            format!("{name} · {}", ctx.target.label)
        } else {
            format!("{:?} · {} · {}", ctx.target.provider, ctx.target.label, ctx.target.card)
        };
        view.preview = self.pending.is_some();
        let draft = self.pending.as_ref().map_or(&self.draft, |p| &p.draft);
        let summaries = draft.review(ctx, sources)?;
        let mut skip = 0;
        if self.workspace.is_some()
            && self
                .pending
                .as_ref()
                .is_some_and(|p| p.anchors.len() > self.anchors.len())
        {
            skip = self.anchors.len();
        }
        for ((id, _), s) in draft.states().zip(summaries).skip(skip) {
            view.rows.push(MaterialRow {
                image_id: matches!(draft.selection(id), Some(Selection::Picked(..) | Selection::Clipboard(_)))
                    .then(|| id.to_string()),
                id: self
                    .pending
                    .as_ref()
                    .map_or_else(|| id.to_string(), |p| p.id.clone()),
                name: s.name,
                kind: s.kind.into(),
                count: s.count,
                bytes: s.bytes,
                text: s.text,
            });
        }
        if !current(&self.grants, &facts) {
            return Err(Error::Changed);
        }
        self.blocked = false;
        view.blocked = false;
        Ok(())
    }
}
use crate::protocol::{Reference, Search};
use sha2::{Digest, Sha256};
impl Tray {
    pub(super) fn references(
        &self,
        card: &str,
        session: &str,
        query: &str,
    ) -> Vec<(Reference, MaterialPick)> {
        let Ok(facts) = snapshot(&self.grants) else {
            return vec![];
        };
        let (ctx, sources) = facts.as_ref();

        if ctx.target.card != card || ctx.target.session != session || !ctx.limits.literal {
            return vec![];
        }
        if self.has_paths() {
            return vec![];
        }
        let mut matches = vec![];
        for grant in ctx.files.iter().filter(|g| g.reference) {
            let Some(name) = grant
                .path
                .strip_prefix(&grant.root)
                .ok()
                .and_then(|p| p.to_str())
            else {
                continue;
            };
            if !name.to_lowercase().contains(&query.to_lowercase()) {
                continue;
            }
            let selection = Selection::Path(grant.path.clone());
            if preview(ctx, &selection, sources).is_err() {
                continue;
            }
            let id = format!(
                "{:x}",
                Sha256::digest(grant.path.as_os_str().as_encoded_bytes())
            );
            matches.push((
                Reference {
                    id,
                    directory: false,
                    label: name.into(),
                    source: "path".into(),
                },
                MaterialPick::Path(grant.path.clone()),
            ));
            if matches.len() >= 64 {
                return matches;
            }
        }
        matches
    }
    pub(super) fn select(
        &mut self,
        s: &Search,
        pick: MaterialPick,
        body: &mut crate::protocol::ConversationDraft,
        card: &str,
        session: &str,
    ) -> MaterialView {
        let v = self.edit(
            MaterialEdit::Preview(vec![pick]),
            s.scope,
            body,
            card,
            session,
        );
        if !v.blocked
            && let Some(p) = self.pending.as_mut()
        {
            p.token = Some(s.range.clone());
            if let Some(anchor) = p.anchors.last_mut() {
                *anchor = s.range.start;
            }
        }
        v
    }
}

#[cfg(test)]
#[path = "materials_tests.rs"]
mod tests;

#[cfg(test)]
pub(crate) fn fixture_write(
    meta: &EventMeta,
    ctx: Context,
    sources: Vec<Source>,
    draft: MaterialDraft,
    anchors: Vec<usize>,
    text: String,
) -> (Write, impl FnOnce() + use<>) {
    let grants = Arc::new(Mutex::new(Some(Arc::new((ctx, sources)))));
    let write = Write {
        destination: None,
        workspace: None,
        grants: grants.clone(),
        draft,
        anchors,
        text,
        meta: meta.clone(),
        scope: None,
    };
    (write, move || *grants.lock().unwrap() = None)
}

impl Write {
    /// Only originals for which the sending desktop created a preview can
    /// populate a sent bubble. Never look up a path from model output.
    pub(crate) fn preview_ids(&self) -> impl Iterator<Item = String> + '_ {
        self.draft.states().filter_map(|(id, _)| {
            matches!(self.draft.selection(id), Some(Selection::Picked(..) | Selection::Clipboard(_)))
                .then(|| id.to_string())
        })
    }

    pub(crate) fn has_image(&self) -> bool {
        self.draft.states().any(|(id, _)| matches!(self.draft.selection(id),
            Some(Selection::File(_) | Selection::Picked(..) | Selection::Clipboard(_))))
    }
    pub(crate) fn matches_connection(&self, live: &EventMeta) -> bool {
        self.meta.provider == live.provider
            && self.meta.card_id == live.card_id
            && self.meta.session_id == live.session_id
            && self.meta.generation == live.generation
            && !live.card_id.trim().is_empty()
            && !live.session_id.trim().is_empty()
    }
}

impl Write {
    /// Bind a queued write to the exact grant allocation, without keeping
    /// source messages or files alive. Arc::make_mut invalidates this weak
    /// identity even when a later edit restores identical permissions.
    pub(crate) fn grant_is_current(&self) -> Result<impl Fn() -> bool + Send + use<>, Error> {
        let expected = Arc::downgrade(&snapshot(&self.grants)?);
        let grants = Arc::downgrade(&self.grants);
        Ok(move || {
            let Some(grants) = grants.upgrade() else {
                return false;
            };
            // The connection thread must never wait for a grant edit.
            grants.try_lock().is_ok_and(|guard| {
                guard
                    .as_ref()
                    .is_some_and(|facts| expected.ptr_eq(&Arc::downgrade(facts)))
            })
        })
    }
}
