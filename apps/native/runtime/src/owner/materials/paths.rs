//! Local path disclosure only. Neither a desktop request nor a launch plan
//! can create this lease. The connection authority must drop it on revocation.
use super::*;
use crate::protocol::ReferenceCoverage;
use crate::conversation::{ProviderId, WorkspaceInput, codex::{ManagedCodex, PathDestination}};
#[cfg(unix)]
use std::{
    ffi::CStr,
    fs::File,
    os::fd::{AsRawFd, FromRawFd, IntoRawFd},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct NativeBinding {
    run: String,
    runtime: String,
    binding: String,
    validated: i64,
}
impl Workspace {
    pub(super) fn resolve_again(
        &self,
        db: &rusqlite::Connection,
        target: &Target,
        generation: u64,
    ) -> Result<Self, Error> {
        if self.binding.is_some() {
            Self::for_native(db, target, generation)
        } else {
            Self::resolve(db, target, generation)
        }
    }
    fn for_native(
        db: &rusqlite::Connection,
        target: &Target,
        generation: u64,
    ) -> Result<Self, Error> {
        let mut workspace = Self::resolve(db, target, generation)?;
        // A readable cwd alone is not authority to enumerate another user's tree.
        #[cfg(unix)]
        {
            let meta = workspace.root.symlink_metadata().map_err(|_| Error::Denied)?;
            if !meta.is_dir() || (meta.dev(), meta.ino()) != workspace.root_node
                || format!("unix:{}", meta.uid()) != target.user
            {
                return Err(Error::Denied);
            }
        }
        #[cfg(windows)]
        if Grant::windows_workspace(&workspace.root)? != (target.user.clone(), workspace.root_node) {
            return Err(Error::Denied);
        }
        use matou_native_core::sessions;
        let binding = match target.provider {
            ProviderId::Codex => sessions::codex_binding(db, &target.card),
            ProviderId::Claude => sessions::claude_binding(db, &target.card),
            ProviderId::Antigravity => sessions::antigravity_binding(db, &target.card),
            ProviderId::Dsh => sessions::dsh_binding(db, &target.card),
        }
            .map_err(|_| Error::Denied)?
            .filter(|b| b.resumable && b.provider_session_id == target.session)
            .ok_or(Error::Denied)?;
        let native=db.query_row("SELECT r.id,r.runtime_generation,b.id,b.validated_at FROM session_runs r
          JOIN sessions s ON s.id=r.session_id AND s.kind=r.profile
          JOIN provider_bindings b ON b.session_id=s.id AND b.provider=s.kind
          WHERE r.session_id=?1 AND b.id=?2 AND b.provider_session_id=?3 AND s.cwd=?4
          AND s.status='running' AND r.status='running' AND r.ended_at IS NULL AND b.restore_state='none'
          AND r.ordinal=(SELECT max(ordinal) FROM session_runs WHERE session_id=?1)",
          rusqlite::params![target.card,binding.id,target.session,workspace.cwd.to_str()],|row|Ok(NativeBinding{run:row.get(0)?,runtime:row.get(1)?,binding:row.get(2)?,validated:row.get(3)?})).map_err(|_|Error::Denied)?;
        if native.run.is_empty() || native.runtime.is_empty() || native.binding.is_empty() {
            return Err(Error::Denied);
        }
        workspace.binding = Some(native);
        Ok(workspace)
    }
}

#[must_use]
pub(in crate::owner) struct PathLease(Grants);
impl Drop for PathLease {
    fn drop(&mut self) {
        if let Ok(mut grant) = self.0.lock() {
            *grant = None;
        }
    }
}

struct Candidate {
    grant: Grant,
    directory: bool,
    proof: [u8; 32],
    id: String,
    label: String,
}
type Entries = Vec<Candidate>;
pub(super) struct Probe {
    generation: u64,
    scope: String,
    session: String,
    run: String,
    listener: std::sync::Weak<ManagedCodex>,
    // None records a finished attempt, including negative capability results.
    pending: Option<mpsc::Receiver<Option<PathDestination>>>,
}

// A production index cannot exist without a native ticket. The isolated
// stdio peer in the literal/SQLite tests has no managed listener.
pub(super) enum Authority {
    Native(Arc<PathDestination>),
    Session(WorkspaceInput),
    #[cfg(test)]
    Fixture,
}
impl Authority {
    pub(super) fn images(&self) -> bool {
        match self {
            Self::Native(dest) => dest.images,
            Self::Session(input) => input.images,
            #[cfg(test)]
            Self::Fixture => false,
        }
    }

    pub(super) fn destination(&self) -> Option<&Arc<PathDestination>> {
        match self {
            Self::Native(dest) => Some(dest),
            Self::Session(_) => None,
            #[cfg(test)]
            Self::Fixture => None,
        }
    }
}

struct Matches {
    search: Search,
    entries: Arc<Entries>,
    partial: bool,
    ids: Vec<usize>,
}

pub(super) struct Index {
    pub(super) authority: Authority,
    lease: Option<PathLease>,
    scope: String,
    pub(super) checked: bool,
    round: u64,
    requests: mpsc::SyncSender<(u64, Search)>,
    replies: mpsc::Receiver<Matches>,
    pending: Option<Search>,
    latest: Option<Search>,
    shown: Option<Matches>,
}
impl Index {
    fn flush(&mut self) {
        if let Some(search) = self.pending.take()
            && let Err(mpsc::TrySendError::Full((_, search))) =
                self.requests.try_send((self.round, search))
        {
            self.pending = Some(search)
        }
    }
}
impl Tray {
    pub(in crate::owner) fn guard_paths(&mut self, scope: Option<&str>) {
        if self.paths.as_ref().is_some_and(|index| {
            Some(index.scope.as_str()) != scope || snapshot(&self.grants).is_err()
        }) {
            self.revoke();
        }
    }
    pub(in crate::owner) fn take_path_revocation(&mut self) -> bool {
        std::mem::take(&mut self.paths_revoked)
    }
    pub(in crate::owner) fn find_paths(&mut self, search: &Search) -> bool {
        let Some(index) = self.paths.as_mut() else {
            return false;
        };
        // A closed menu has no Find event. Reopening the same token, a new @
        // or a gap in draft edits starts a new scan. Carry the round on every
        // request so coalescing keystrokes cannot lose the refresh.
        let navigating = index.latest.as_ref().is_some_and(|last| {
            last.directory != search.directory && last.scope == search.scope
                && last.revision == search.revision && last.generation == search.generation
                && last.version == search.version && last.range == search.range
                && last.word == search.word && !last.other && !search.other
        });
        if !navigating && index.latest.as_ref().is_none_or(|last| {
            last.generation != search.generation
                || last.scope != search.scope
                || last.revision != search.revision
                || last.range.start != search.range.start
                || last.version.saturating_add(1) != search.version
                || search.word == "@"
                || search.word == last.word
                || last.other != search.other
        }) {
            index.round = index.round.wrapping_add(1);
        }
        index.shown = None;
        index.latest = Some(search.clone());
        index.pending = Some(search.clone());
        index.flush();
        true
    }
    pub(in crate::owner) fn path_reply(
        &mut self,
        db: &rusqlite::Connection,
        generation: u64,
    ) -> Option<(Search, Vec<Reference>, ReferenceCoverage)> {
        let index = self.paths.as_mut()?;
        index.flush();
        let mut result = index.replies.try_recv().ok()?;
        if index.latest.as_ref() != Some(&result.search) {
            return None;
        }
        self.check_workspace(db, generation);
        let index = self.paths.as_mut()?;
        let Matches {
            search,
            entries,
            partial,
            ids,
        } = &mut result;
        let coverage = ReferenceCoverage { partial: *partial, more: ids.len() > 64 };
        ids.truncate(64);
        let rows = ids
            .iter()
            .map(|&i| {
                let c = &entries[i];
                Reference {
                    id: c.id.clone(),
                    directory: c.directory,
                    label: c.label.clone(),
                    source: "path".into(),
                }
            })
            .collect();
        let search = search.clone();
        index.shown = Some(result);
        Some((search, rows, coverage))
    }
    pub(in crate::owner) fn selected_path(
        &self,
        search: &Search,
        key: &crate::protocol::Key,
    ) -> Option<MaterialPick> {
        let index = self.paths.as_ref()?;
        let shown = index.shown.as_ref()?;
        if self.pending.is_some() || &shown.search != search || key.source != "path" {
            return None;
        }
        let row = shown
            .ids
            .iter()
            .map(|&i| &shown.entries[i])
            .find(|r| r.id == key.id)?;
        if row.grant.path_proof().ok()? != row.proof {
            return None;
        }
        self.retain_references([row.grant.clone()])?;
        Some(MaterialPick::Path(row.grant.path.clone()))
    }

    /// The picker does not confer access. Use the same path proof and existing
    /// workspace lease as @, without scanning siblings or opening file contents.
    pub(in crate::owner) fn project_references(
        &self, paths: Vec<std::path::PathBuf>,
    ) -> Option<Vec<MaterialPick>> {
        if !self.paths.as_ref()?.checked || self.pending.is_some() || paths.is_empty() {
            return None;
        }
        let root = &self.workspace.as_ref()?.root;
        let facts = snapshot(&self.grants).ok()?;
        if !facts.0.limits.literal || self.anchors.len() + paths.len() > facts.0.limits.count {
            return None;
        }
        drop(facts);
        let mut grants = Vec::new();
        for (i, path) in paths.iter().enumerate() {
            if !path.is_absolute() || path.as_os_str().len() > 2048
                || path.strip_prefix(root).ok()?.components().count() > 8
                || paths[..i].contains(path)
                || self.draft.states().any(|(id, _)| {
                    matches!(self.draft.selection(id), Some(Selection::Path(p)) if p == path)
                })
            {
                return None;
            }
            let grant = Grant {
                root: root.clone(), path: path.clone(), reference: true, attach: false, selected: None,
            };
            grant.path_proof().ok()?;
            grants.push(grant);
        }
        self.retain_references(grants)?;
        Some(paths.into_iter().map(MaterialPick::Path).collect())
    }

    fn retain_references(&self, new: impl IntoIterator<Item = Grant>) -> Option<()> {
        // Results are not grants. Never replace the facts of an existing
        // preview or queued send when a directory scan finishes.
        let mut grants = self.grants.lock().ok()?;
        let files = &mut Arc::make_mut(grants.as_mut()?).0.files;
        files.retain(|g| {
            self.draft.states().any(|(id, _)| {
            matches!(self.draft.selection(id), Some(Selection::Path(p)) if p == &g.path)
        })
        });
        for grant in new {
            if !files.iter().any(|g| g.path == grant.path) {
                files.push(grant);
            }
        }
        Some(())
    }
}

impl crate::owner::ShellOwner {
    // Only a subscribed, verified card may ask its own worker. No RPC or
    // directory walk runs here, and a failed probe is not retried every tick.
    pub(in crate::owner) fn poll_path_destination(&mut self, id: &str) {
        let Some(card) = self.conversation_cards.get_mut(id) else { return };
        let enabled = self.composer_v1 && self.restore_verification_v1
            && card.composer.subscribed() && !card.gate.locked() && !card.worker_failed
            && !self.mode_switches.contains_key(id) && !self.control_switches.contains_key(id);
        let generation = card.worker_generation;
        let session = card.identity.as_deref().unwrap_or_default();
        let listener = card.gate.managed_codex.as_ref();
        let run = card.conversation_run_id.as_deref();
        let tray = &mut card.materials;
        if let Some(index) = &tray.paths {
            let current = match &index.authority {
                Authority::Native(dest) => listener.is_some_and(|l| dest.matches(l, id, generation, session)),
                Authority::Session(input) => {
                    let live = card.worker.models.lock().unwrap();
                    live.workspace.as_ref() == Some(input)
                        && live.material_scope.as_deref() == Some(&index.scope)
                }
                #[cfg(test)]
                Authority::Fixture => return,
            };
            if !enabled || !current || tray.workspace.as_ref().is_none_or(|w| w.cwd != card.spec.cwd
                || w.generation != generation || w.binding.as_ref().map(|b| b.run.as_str()) != run)
            {
                tray.revoke();
                tray.probe = None;
            }
            return;
        }
        if card.spec.provider != ProviderId::Codex {
            if !enabled || !card.binding_recorded || run.is_none() || !card.materials_available()
                || card.materials.holds_selection() || card.composer.busy(&card.draft)
                || card.validate_delivery().is_err() || !card.ready_identity_matches(id, Some(session))
            {
                return;
            }
            let Some(baseline) = card.gate.current.as_ref().filter(|b| {
                b.facts.id == session && b.facts.provider == card.spec.provider
                    && b.cwd == card.spec.cwd && !b.fingerprint.is_empty() && b.fingerprint != "absent"
            }) else { return };
            let (scope, input) = {
                let live = card.worker.models.lock().unwrap();
                let (Some(scope), Some(input)) = (&live.material_scope, &live.workspace) else { return };
                if input.session != session || card.materials.failed_scope.as_ref() == Some(scope)
                    || card.composer.menu.material_scope.as_ref() != Some(scope)
                {
                    return;
                }
                (scope.clone(), input.clone())
            };
            let target = Target {
                user: String::new(), workspace: String::new(), card: id.into(),
                session: session.into(), provider: card.spec.provider,
                account: baseline.fingerprint.clone(), route: scope.clone(), label: input.label.clone(),
            };
            let root = card.spec.cwd.clone();
            self.open_workspace_input(target, generation, input, root);
            return;
        }
        let (Some(listener), Some(run)) = (listener, run) else { return };
        if !enabled || !card.materials_available() || card.materials.holds_selection()
            || card.validate_delivery().is_err() || !card.ready_identity_matches(id, Some(session))
        {
            return;
        }
        let Some(scope) = card.worker.models.lock().unwrap().material_scope.clone() else { return };
        let listener_id = Arc::downgrade(listener);
        let probe = &mut card.materials.probe;
        if probe.as_ref().is_none_or(|p| p.generation != generation || p.scope != scope
            || p.session != session || p.run != run || !p.listener.ptr_eq(&listener_id))
        {
            *probe = Some(Probe {
                generation, session: session.into(), run: run.into(), listener: listener_id,
                pending: Some(card.worker.probe_paths(generation, scope.clone())), scope,
            });
            return;
        }
        let Some(pending) = probe.as_mut().map(|p| &mut p.pending) else { return };
        let Some(rx) = pending else { return };
        let result = rx.try_recv();
        if matches!(result, Err(mpsc::TryRecvError::Empty)) { return; }
        *pending = None;
        let Ok(Some(dest)) = result else { return };
        if dest.scope() != scope || !dest.matches(listener, id, generation, session) { return; }
        let Some(database) = self.connection.path() else { return };
        let Ok((user, _)) = Workspace::principal(Path::new(database)) else { return };
        let Ok(workspace) = self.connection.query_row(
            "SELECT t.workspace_id FROM sessions s JOIN tasks t ON t.id=s.task_id WHERE s.id=?1",
            [id], |r| r.get::<_, String>(0),
        ) else { return };
        let Some((target, root)) = dest.target(user, workspace) else { return };
        let limits = Limits { literal: true, count: 16, bytes: 64 * 1024, mime: vec![] };
        let authority = Authority::Native(Arc::new(dest));
        if let Ok(lease) = self.refresh_paths(id, generation, &scope, target, &root, limits, authority)
            && let Some(index) = self.conversation_cards.get_mut(id).and_then(|c| c.materials.paths.as_mut())
        {
            index.lease = Some(lease);
        }
    }

    fn open_workspace_input(&mut self, mut target: Target, generation: u64, input: WorkspaceInput, root: PathBuf) {
        let id = target.card.clone();
        let scope = target.route.clone();
        let attempt = || {
            let database = self.connection.path().ok_or(Error::Denied)?;
            target.user = Workspace::principal(Path::new(database))?.0;
            target.workspace = self.connection.query_row(
                "SELECT t.workspace_id FROM sessions s JOIN tasks t ON t.id=s.task_id WHERE s.id=?1",
                [&id], |r| r.get(0),
            ).map_err(|_| Error::Denied)?;
            let limits = Limits { literal: true, count: 16, bytes: 64 * 1024, mime: vec![] };
            self.refresh_paths(&id, generation, &scope, target, &root, limits, Authority::Session(input))
        };
        let result = attempt();
        let Some(card) = self.conversation_cards.get_mut(&id) else { return };
        match result {
            Ok(lease) => {
                if let Some(index) = &mut card.materials.paths {
                    index.lease = Some(lease);
                }
                card.materials.failed_scope = None;
            }
            Err(Error::Busy) => {}
            Err(_) => card.materials.failed_scope = Some(scope),
        }
    }

    /// Only after native readback proves a local thread, its account/route,
    /// accessible root, literal semantics and permission to disclose names.
    /// Scope is the adapter's revision, never a substitute for that evidence.
    pub(super) fn refresh_paths(
        &mut self,
        card_id: &str,
        generation: u64,
        scope: &str,
        target: Target,
        local_root: &Path,
        mut limits: Limits,
        authority: Authority,
    ) -> Result<PathLease, Error> {
        let card = self
            .conversation_cards
            .get_mut(card_id)
            .ok_or(Error::Denied)?;
        if target.card != card_id
            || match &authority {
                Authority::Session(input) => target.provider == ProviderId::Codex
                    || input.session != target.session || input.label != target.label
                    || target.route != scope
                    || card.worker.models.lock().map_err(|_| Error::Denied)?.workspace.as_ref() != Some(input),
                _ => target.provider != ProviderId::Codex,
            }
            || target.provider != card.spec.provider
            || !card.ready_identity_matches(card_id, Some(&target.session))
            || generation != card.worker_generation
            || scope.is_empty()
            || card
                .worker
                .models
                .lock()
                .map_err(|_| Error::Denied)?
                .material_scope
                .as_deref()
                != Some(scope)
        {
            return Err(Error::Denied);
        }
        if !card.materials_available()
            || card.composer.busy(&card.draft)
            || card.materials.holds_selection()
        {
            return Err(Error::Busy);
        }
        card.materials.revoke();
        let workspace = Workspace::for_native(&self.connection, &target, generation)?;
        if workspace.binding.as_ref().is_none_or(|b| {
            Some(&b.run) != card.conversation_run_id.as_ref() || b.runtime != self.generation
        }) {
            return Err(Error::Denied);
        }
        #[cfg(unix)]
        let local_within_root = local_root
            .canonicalize()
            .is_ok_and(|canon| canon.starts_with(&workspace.root));
        #[cfg(windows)]
        let local_within_root = local_root.starts_with(&workspace.root);
        if !local_within_root
            || workspace.root.parent().is_none()
            || workspace.cwd != card.spec.cwd
            || !matches!(workspace.kind.as_str(), "plain-directory" | "git-worktree")
            || !limits.literal
            || limits.count == 0
            || limits.bytes == 0
            || !limits.mime.is_empty()
        {
            return Err(Error::Denied);
        }
        limits.count = limits.count.min(16);
        limits.bytes = limits.bytes.min(64 * 1024);
        if authority.images() {
            limits.mime = ["image/png", "image/jpeg", "image/webp"].map(String::from).to_vec();
            limits.bytes = crate::protocol::DesktopImage::MAX_BYTES;
        }
        let root = workspace.root.clone();
        let root_node = workspace.root_node;
        let grants = Arc::new(Mutex::new(Some(Arc::new((
            Context {
                target,
                limits,
                files: vec![],
            },
            vec![],
        )))));
        let weak = Arc::downgrade(&grants);
        let (requests, work) = mpsc::sync_channel::<(u64, Search)>(1);
        let (reply, replies) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("workspace-paths".into())
            .spawn(move || {
                let live = || weak.upgrade().is_some_and(|g| snapshot(&g).is_ok());
                let mut cached = None;
                while let Ok((round, search)) = work.recv() {
                    if !live() {
                        break;
                    }
                    if !search.other && !matches!(cached, Some((r, _, _)) if r == round) {
                        let Ok(job) = ScanSlot::reserve() else {
                            cached = None;
                            if reply
                                .send(Matches {
                                    search,
                                    entries: Arc::default(),
                                    partial: true,
                                    ids: vec![],
                                })
                                .is_err()
                            {
                                break;
                            }
                            continue;
                        };
                        let _guard = job.enter();
                        if !live() {
                            break;
                        }
                        let (entries, partial) = scan(&root, root_node, &live);
                        cached = Some((round, Arc::new(entries), partial));
                    }
                    let (entries, partial) = match &cached {
                        Some((r, entries, partial)) if *r == round => (entries.clone(), *partial),
                        _ => (Arc::default(), false),
                    };
                    if !live() {
                        break;
                    }
                    let query = search
                        .word
                        .strip_prefix('@')
                        .unwrap_or_default()
                        .to_lowercase();
                    let directory = search.directory.as_ref().and_then(|id| {
                        entries.iter().find(|row| row.directory && &row.id == id
                            && row.grant.path_proof().ok() == Some(row.proof))
                    });
                    let found = entries
                        .iter()
                        .enumerate()
                        .filter(|(_, row)| {
                            !search.other
                                && match directory {
                                    Some(parent) => row.grant.path.parent() == Some(&parent.grant.path),
                                    None => search.directory.is_none() && row.label.to_lowercase().contains(&query),
                                }
                                && row.grant.path_proof().ok() == Some(row.proof)
                        })
                        .take(65)
                        .map(|(i, _)| i)
                        .collect();
                    if reply
                        .send(Matches {
                            search,
                            entries,
                            partial,
                            ids: found,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|_| Error::Busy)?;
        card.materials.paths_revoked = false;
        card.materials.workspace = Some(workspace);
        card.materials.grants = grants.clone();
        card.materials.paths = Some(Index {
            authority,
            lease: None,
            scope: scope.into(),
            checked: false,
            round: 0,
            requests,
            replies,
            pending: None,
            latest: None,
            shown: None,
        });
        Ok(PathLease(grants))
    }
}

impl Tray {
    pub(in crate::owner) fn poll_paths(
        &mut self,
        db: Option<&rusqlite::Connection>,
        generation: u64,
        scope: Option<&str>,
    ) -> bool {
        self.guard_paths(scope);
        let Some(index) = self.paths.as_mut() else {
            return self.paths_revoked;
        };
        let Some(db) = db else { return false };
        if index.checked {
            return false;
        }
        index.checked = true;
        self.check_workspace(db, generation);
        true
    }
}

fn scan(root: &Path, root_node: (u64, u64), live: &impl Fn() -> bool) -> (Entries, bool) {
    let mut entries = vec![];
    let mut remaining = 4096;
    #[cfg(unix)]
    if let Ok(dir) = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)
        && dir
            .metadata()
            .is_ok_and(|m| (m.dev(), m.ino()) == root_node)
        && local(&dir)
    {
        walk(dir, root, root, 0, &mut remaining, &mut entries, live);
    }
    #[cfg(windows)]
    walk_windows(root, root, root_node, 0, &mut remaining, &mut entries, live);
    let partial = remaining == 0
        || entries.len() >= 1024
        || entries.iter().any(|c| {
            c.grant
                .path
                .strip_prefix(root)
                .is_ok_and(|p| p.components().count() >= 8)
        });
    entries.sort_by(|a, b| a.label.cmp(&b.label));
    (entries, partial)
}

#[cfg(unix)]
fn local(dir: &File) -> bool {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: fstatfs fills this struct on success; dir remains open.
        let info = unsafe {
            if libc::fstatfs(dir.as_raw_fd(), info.as_mut_ptr()) != 0 {
                return false;
            }
            info.assume_init()
        };
        #[cfg(target_os = "macos")]
        return info.f_flags & libc::MNT_LOCAL as u32 != 0;
        #[cfg(target_os = "linux")]
        return matches!(
            info.f_type as u64,
            0xef53 | 0x01021994 | 0x794c7630 | 0x9123683e | 0x58465342
        );
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    false
}

// Open only directories, descriptor-relative, never following a symlink. Count
// rejected names too, so a directory of hidden entries cannot defeat the cap.
#[cfg(unix)]
fn walk(
    dir: File,
    root: &Path,
    base: &Path,
    depth: usize,
    remaining: &mut usize,
    out: &mut Entries,
    live: &impl Fn() -> bool,
) {
    let Ok(meta) = dir.metadata() else { return };
    let fd = dir.into_raw_fd();
    // SAFETY: fdopendir consumes fd only on success. This thread exclusively
    // owns the stream until closedir, including each entry until next readdir.
    let stream = unsafe { libc::fdopendir(fd) };
    if stream.is_null() {
        unsafe { libc::close(fd) };
        return;
    }
    while *remaining > 0 && out.len() < 1024 && live() {
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break;
        }
        *remaining -= 1;
        let raw = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        let Ok(name) = raw.to_str() else { continue };
        if !Grant::visible_name(name) {
            continue;
        }
        let path = base.join(name);
        let Ok(child) = path.symlink_metadata() else {
            continue;
        };
        if child.dev() != meta.dev()
            || (!child.is_dir() && !child.is_file())
            || path.as_os_str().len() > 2048
        {
            continue;
        }
        let grant = Grant {
            root: root.into(),
            path: path.clone(),
            reference: true,
            attach: false,
            selected: None,
        };
        let Ok(proof) = grant.path_proof() else {
            continue;
        };
        let Some(label) = path.strip_prefix(root).ok().and_then(|p| p.to_str()) else {
            continue;
        };
        out.push(Candidate {
            grant,
            directory: child.is_dir(),
            proof,
            id: Uuid::new_v4().to_string(),
            label: label.to_owned(),
        });
        if child.is_dir() && depth < 7 {
            // SAFETY: raw is one live directory entry. openat creates a new
            // descriptor whose sole ownership transfers to File on success.
            let next = unsafe {
                libc::openat(
                    fd,
                    raw.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if next >= 0 {
                let file = unsafe { File::from_raw_fd(next) };
                if file
                    .metadata()
                    .is_ok_and(|m| m.dev() == meta.dev() && m.ino() == child.ino())
                {
                    walk(file, root, &path, depth + 1, remaining, out, live)
                }
            }
        }
    }
    unsafe { libc::closedir(stream) };
}

#[test]
fn local_path_identity_and_sqlite_revocation() -> anyhow::Result<()> {
    use matou_native_core::startup::{self, BootstrapResult};
    let tmp = tempfile::tempdir()?;
    #[cfg(unix)]
    let base = tmp.path().canonicalize()?;
    #[cfg(windows)]
    let base = tmp.path().to_owned();
    let root = base.join("工作 区");
    std::fs::create_dir(&root)?;
    let BootstrapResult::Writable {
        connection: db,
        ownership: _lock,
        ..
    } = startup::open(&base, "isolated")?
    else {
        panic!()
    };
    db.execute("INSERT INTO workspaces(id,name,root_directory,created_at,updated_at) VALUES('w','local',?,1,1)",[root.to_str()])?;
    db.execute("INSERT INTO execution_contexts(id,workspace_id,kind,cwd,created_at) VALUES('e','w','plain-directory',?,1)",[root.to_str()])?;
    db.execute_batch("INSERT INTO tasks(id,workspace_id,execution_context_id,title,status,created_at,updated_at) VALUES('t','w','e','local','active',1,1); INSERT INTO sessions(id,task_id,execution_context_id,kind,status,created_at,updated_at,last_activity_at) VALUES('c','t','e','codex','running',1,1,1);")?;
    #[cfg(unix)]
    let user = format!("unix:{}", unsafe { libc::getuid() });
    #[cfg(windows)]
    let user = Grant::windows_database(Path::new(db.path().unwrap()))
        .unwrap()
        .0;
    let target = Target {
        user,
        workspace: "w".into(),
        card: "c".into(),
        session: "native".into(),
        provider: crate::conversation::ProviderId::Codex,
        account: "isolated".into(),
        route: "isolated".into(),
        label: "offline".into(),
    };
    db.execute("UPDATE sessions SET cwd=?", [root.to_str()])?;
    db.execute_batch("INSERT INTO session_runs(id,session_id,ordinal,runtime_generation,profile,status,cols,rows,started_at) VALUES('run','c',1,'runtime','codex','running',80,24,1);
    INSERT INTO provider_bindings(id,session_id,provider,provider_session_id,resume_state,metadata_json,created_at,updated_at,validated_at) VALUES('bind','c','codex','native','available','{}',1,1,1)")?;
    let ws = Workspace::for_native(&db, &target, 7).unwrap();
    ws.check_write(&target, 7).unwrap();
    assert!(ws.check_write(&target, 8).is_err());
    for bad in [
        Target {
            user: "wrong".into(),
            ..target.clone()
        },
        Target {
            card: "other".into(),
            ..target.clone()
        },
    ] {
        assert!(ws.check_write(&bad, 7).is_err());
    }
    let grant = |name: &str| Grant {
        root: root.clone(),
        path: root.join(name),
        reference: true,
        attach: false,
        selected: None,
    };
    let g = grant("中文 文件");
    std::fs::write(&g.path, "same")?;
    let before = g.path_proof().unwrap();
    std::fs::rename(&g.path, root.join("old"))?;
    assert!(g.path_proof().is_err());
    std::fs::write(&g.path, "same")?;
    assert_ne!(before, g.path_proof().unwrap());
    db.execute("UPDATE provider_bindings SET invalidated_at=2", [])?;
    assert!(
        ws.check_write(&target, 7).is_err(),
        "native binding revoked"
    );
    db.execute("UPDATE provider_bindings SET invalidated_at=NULL", [])?;
    ws.check_write(&target, 7).unwrap();
    db.execute("UPDATE session_runs SET runtime_generation='next'", [])?;
    assert!(ws.check_write(&target, 7).is_err(), "runtime replaced");
    db.execute("UPDATE session_runs SET runtime_generation='runtime'", [])?;
    db.execute("UPDATE tasks SET archived_at=2", [])?;
    assert!(ws.check_write(&target, 7).is_err());
    let hidden = grant(".hidden");
    std::fs::write(&hidden.path, "hidden")?;
    assert!(hidden.path_proof().is_err());
    Ok(())
}

// Queue briefly instead of losing the third card. Both running and waiting
// scans are bounded. Only index threads wait, never the owner or provider.
use std::sync::Condvar;
static ADMITTED: AtomicUsize = AtomicUsize::new(0);
static RUNNING: Mutex<usize> = Mutex::new(0);
static WAKE: Condvar = Condvar::new();
struct ScanSlot(bool);
impl ScanSlot {
    fn reserve() -> Result<Self, Error> {
        ADMITTED
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < 16).then_some(n + 1)
            })
            .map_err(|_| Error::Busy)?;
        Ok(Self(false))
    }
    fn enter(mut self) -> Self {
        let mut running = WAKE
            .wait_while(RUNNING.lock().unwrap(), |n| *n >= 2)
            .unwrap();
        *running += 1;
        self.0 = true;
        self
    }
}
impl Drop for ScanSlot {
    fn drop(&mut self) {
        if self.0 {
            *RUNNING.lock().unwrap() -= 1;
            WAKE.notify_one();
        }
        ADMITTED.fetch_sub(1, Ordering::Relaxed);
    }
}
#[test]
fn third_card_waits_only_for_index_not_card_close() {
    let a = ScanSlot::reserve().unwrap().enter();
    let b = ScanSlot::reserve().unwrap().enter();
    let c = ScanSlot::reserve().unwrap();
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let _slot = c.enter();
        tx.send(()).unwrap()
    });
    assert!(
        rx.recv_timeout(std::time::Duration::from_millis(30))
            .is_err()
    );
    drop(a);
    rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    handle.join().unwrap();
    drop(b);
}
#[cfg(windows)]
fn walk_windows(
    root: &Path,
    base: &Path,
    root_node: (u64, u64),
    depth: usize,
    remaining: &mut usize,
    out: &mut Entries,
    live: &impl Fn() -> bool,
) {
    let Ok((_pins, node)) = Grant::windows_directory(base) else {
        return;
    };
    if node.0 != root_node.0 || (depth == 0 && node != root_node) {
        return;
    }
    let Ok(items) = std::fs::read_dir(base) else {
        return;
    };
    for item in items {
        if *remaining == 0 || out.len() >= 1024 || !live() {
            break;
        }
        *remaining -= 1;
        let Ok(item) = item else { continue };
        let path = item.path();
        if path.as_os_str().len() > 2048
            || !item.file_name().to_str().is_some_and(Grant::visible_name)
        {
            continue;
        }
        let grant = Grant {
            root: root.into(),
            path: path.clone(),
            reference: true,
            attach: false,
            selected: None,
        };
        let Ok(proof) = grant.path_proof() else {
            continue;
        };
        let Some(label) = path.strip_prefix(root).ok().and_then(Path::to_str) else {
            continue;
        };
        let directory = item.file_type().is_ok_and(|t| t.is_dir());
        out.push(Candidate {
            grant,
            directory,
            proof,
            id: Uuid::new_v4().to_string(),
            label: label.into(),
        });
        if depth < 7 && directory {
            walk_windows(root, &path, root_node, depth + 1, remaining, out, live);
        }
    }
}

#[cfg(windows)]
#[test]
fn windows_local_path_index_refuses_junctions_hidden_and_aliases() -> anyhow::Result<()> {
    use std::{
        fs,
        os::windows::{ffi::OsStrExt, process::CommandExt},
    };
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("work");
    fs::create_dir(&root)?;
    let outside = tmp.path().join("outside");
    fs::create_dir(&outside)?;
    fs::write(outside.join("private"), "not disclosed")?;
    let status = std::process::Command::new("cmd.exe")
        .current_dir(tmp.path())
        .creation_flags(0x08000000)
        .args(["/d", "/c", "mklink", "/J", r"work\junction", "outside"])
        .status()?;
    assert!(status.success());
    let hidden = root.join("hidden");
    fs::write(&hidden, "secret")?;
    let wide: Vec<_> = hidden.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: wide is terminated and valid until the call returns.
    assert_ne!(
        unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN) },
        0
    );
    fs::hard_link(outside.join("private"), root.join("alias"))?;
    fs::create_dir(root.join("中文 目录"))?;
    fs::write(root.join("中文 目录").join("文件"), "never read")?;
    for denied in [
        r"\\host\share",
        r"\\?\UNC\host\share",
        r"\\.\C:\work",
        r"C:relative",
    ] {
        assert!(Grant::windows_directory(Path::new(denied)).is_err());
    }
    assert!(Grant::windows_directory(&root.join("junction")).is_err());
    let mut entries = vec![];
    let node = Grant::windows_directory(&root).unwrap().1;
    walk_windows(&root, &root, node, 0, &mut 4096, &mut entries, &|| true);
    assert_eq!(
        entries.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(),
        ["中文 目录", r"中文 目录\文件"]
    );
    Ok(())
}

#[test]
fn direct_flash_workspace_rechecks_native_binding() -> anyhow::Result<()> {
    let (_dir, root, owner, _) = super::tests::isolated_workspace()?;
    let db = &owner.connection;
    db.execute("UPDATE sessions SET kind='claude-code',cwd=? WHERE id='c'", [root.to_str()])?;
    db.execute_batch("INSERT INTO session_runs(id,session_id,ordinal,runtime_generation,profile,status,cols,rows,started_at) VALUES('run','c',1,'runtime','claude-code','running',80,24,1);
    INSERT INTO provider_bindings(id,session_id,provider,provider_session_id,resume_state,metadata_json,created_at,updated_at,validated_at) VALUES('bind','c','claude-code','native','available','{}',1,1,1)")?;
    let target = Target {
        user: Workspace::principal(Path::new(db.path().unwrap())).unwrap().0,
        workspace: "w".into(), card: "c".into(), session: "native".into(),
        provider: crate::conversation::ProviderId::Claude, account: "offline".into(),
        route: "claude-flash-images:offline:1".into(), label: "deepseek-flash".into(),
    };
    let ws = Workspace::for_native(db, &target, 7).expect("current Claude run and binding");
    ws.check_write(&target, 7).unwrap();
    assert!(ws.check_write(&target, 8).is_err());
    let mut tray = Tray::default();
    let limits = Limits {
        count: crate::protocol::DesktopImage::MAX_COUNT,
        bytes: crate::protocol::DesktopImage::MAX_BYTES,
        literal: true,
        mime: vec!["image/png".into()],
    };
    let ctx = Context { target: target.clone(), limits, files: vec![] };
    tray.workspace = Some(ws.clone());
    tray.authorize_fixture(ctx, vec![]);
    let (requests, _) = mpsc::sync_channel(1);
    let (_, replies) = mpsc::sync_channel(1);
    tray.paths = Some(Index {
        authority: Authority::Session(WorkspaceInput {
            session: "native".into(), label: target.label.clone(), images: true,
        }),
        lease: None, scope: target.route.clone(), checked: true, round: 0, requests, replies,
        pending: None, latest: None, shown: None,
    });
    assert!(tray.has_references("c", "native"));
    assert!(tray.files_available("c", "native") && !tray.files_available("other", "native"));
    let file = root.join("资料 甲.txt");
    let hidden = root.join(".blocked");
    std::fs::write(&file, "must never be uploaded")?;
    std::fs::write(&hidden, "not a visible path")?;
    for bad in [hidden, file.clone(), root.join("../outside")] {
        assert!(tray.project_references(vec![file.clone(), bad]).is_none());
        assert!(snapshot(&tray.grants).unwrap().0.files.is_empty());
    }
    #[cfg(unix)]
    {
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&file, &alias)?;
        assert!(tray.project_references(vec![alias]).is_none());
    }
    let mut body = crate::protocol::ConversationDraft { view: Default::default(), text: "question".into(), version: 1, generation: "d".into() };
    let req = crate::protocol::MaterialRequest {
        scope: 1, request_id: 1, generation: body.generation.clone(), version: 1,
        edit: MaterialEdit::ReferenceFiles { revision: 3, paths: vec![file.clone()] },
    };
    assert!(tray.accepts(&req, 3) && !tray.accepts(&req, 4));
    let picks = tray.project_references(vec![file.clone()]).unwrap();
    let preview = tray.edit(MaterialEdit::Preview(picks), 1, &mut body, "c", "native");
    assert!(preview.preview && !tray.ready());
    let confirm = tray.edit(MaterialEdit::Confirm(preview.rows[0].id.clone()), 1, &mut body, "c", "native");
    assert!(!confirm.preview && tray.ready());
    assert!(tray.project_references(vec![file.clone()]).is_none());
    let mut bytes = std::io::Cursor::new(vec![]);
    image::RgbImage::new(2, 2).write_to(&mut bytes, image::ImageFormat::Png)?;
    let image = crate::protocol::DesktopImage::clipboard(bytes.into_inner()).unwrap().at_revision(3);
    let req = crate::protocol::MaterialRequest {
        scope: 1, request_id: 2, generation: body.generation.clone(), version: body.version,
        edit: MaterialEdit::Preview(vec![MaterialPick::Image(image)]),
    };
    assert!(tray.accepts(&req, 3) && !tray.accepts(&req, 4));
    let preview = tray.edit(req.edit, 1, &mut body, "c", "native");
    assert!(preview.preview && !tray.ready());
    let confirm = tray.edit(MaterialEdit::Confirm(preview.rows[0].id.clone()), 1, &mut body, "c", "native");
    assert!(!confirm.preview && tray.ready());
    let meta = EventMeta { provider: target.provider, card_id: "c".into(), session_id: "native".into(), generation: 7, sequence: 0 };
    let mut write = tray.write(&meta, body.text);
    assert!(write.blocks("unbound").is_err());
    write.scope = Some(target.route.clone());
    let blocks = write.blocks("explicit").unwrap();
    assert_eq!(blocks[0]["text"], "question\n");
    assert!(blocks.to_string().contains("资料 甲.txt"));
    assert!(!blocks.to_string().contains("must never be uploaded"));
    assert!(blocks.as_array().unwrap().iter().any(|b| b["type"] == "image" && b["source"]["media_type"] == "image/png"));
    db.execute("UPDATE provider_bindings SET provider_session_id='other'", [])?;
    assert!(write.blocks("replaced").is_err());
    tray.guard_paths(Some("8"));
    assert!(!tray.files_available("c", "native"));
    assert!(ws.check_write(&target, 7).is_err());
    Ok(())
}
