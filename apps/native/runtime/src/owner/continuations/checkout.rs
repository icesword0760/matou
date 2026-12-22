//! Prepare a linked checkout off the terminal event loop. Only the owner can
//! commit the new card. Dropping an unconfirmed preparation makes the worker
//! roll back its own, still pristine checkout using the existing fork lease.
use super::*;
use crate::{conversation::continuation::Isolated, host::Command};

pub(crate) fn offer(cut: &Cut, ticket: &str) -> Option<Isolated> {
    if cut.purpose != Purpose::Branch || cut.rows.is_empty() {
        return None;
    }
    // No Git processes or network calls for a message action. The worker
    // rechecks this exact commit and repository before creating anything.
    let repo = git2::Repository::discover(&cut.cwd).ok()?;
    let workdir = repo.workdir()?.canonicalize().ok()?;
    let canonical_cwd = cut.cwd.canonicalize().ok()?;
    let relative = canonical_cwd.strip_prefix(&workdir).ok()?;
    let commit = repo.head().ok()?.peel_to_commit().ok()?;
    let fallback_to_root = !relative.as_os_str().is_empty()
        && commit
            .tree()
            .ok()
            .and_then(|tree| tree.get_path(relative).ok())
            .is_none_or(|entry| entry.kind() != Some(git2::ObjectType::Tree));
    let head = commit.id().to_string();
    Some(Isolated {
        head,
        branch: git_repo::create_git_branch_name(&cut.source, ticket),
        ticket: Uuid::new_v4().to_string(),
        fallback_to_root,
    })
}

pub(crate) struct Prepared {
    pub(crate) binding: WorktreeBinding,
    pub(crate) relative_cwd: PathBuf,
    pub(crate) original: String,
    finish: mpsc::Sender<()>,
}
impl Prepared {
    pub(crate) fn accept(self) {
        let _ = self.finish.send(());
    }
}

type Response = Result<Prepared>;
type Pending = (Command, mpsc::Receiver<Response>);

#[derive(Default)]
pub(crate) struct BranchQueue {
    preparing: HashMap<String, Pending>,
    ready: HashMap<String, Response>,
}

impl BranchQueue {
    pub(crate) fn poll(&mut self, commands: &mut VecDeque<Command>) {
        let finished: Vec<_> = self
            .preparing
            .iter()
            .filter_map(|(ticket, (_, rx))| match rx.try_recv() {
                Ok(result) => Some((ticket.clone(), result)),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some((ticket.clone(), Err(anyhow::anyhow!("独立工作树准备中断。"))))
                }
            })
            .collect();
        for (key, result) in finished {
            if let Some((command, _)) = self.preparing.remove(&key) {
                self.ready.insert(key, result);
                commands.push_back(command);
            }
        }
    }
    /// A normal request bypasses the worker. Once complete, use the same
    /// navigation, scope checks and failure reporting as all peer cards.
    pub(crate) fn dispatch(
        &mut self,
        owner: &ShellOwner,
        command: Command,
        root: &Path,
    ) -> Option<(Command, Result<Option<Prepared>>)> {
        let Command::CreateAgentSibling {
            source_session_id,
            branch: Some(ticket),
            resume: None,
            ..
        } = &command
        else {
            return Some((command, Ok(None)));
        };
        if let Some(result) = self.ready.remove(ticket) {
            return Some((command, result.map(Some)));
        }
        if self.preparing.contains_key(ticket) {
            return None;
        }
        let Some(source) = owner.conversation_cards.get(source_session_id) else {
            return Some((command, Ok(None)));
        };
        let Some(offer) = &source.continuation.offer else {
            return Some((command, Ok(None)));
        };
        let Some(target) = offer.isolated.as_ref().filter(|t| t.ticket == *ticket) else {
            return Some((command, Ok(None)));
        };
        if !owner.unified_agent_view()
            || owner.agent_view_busy()
            || !owner.can_create_agent_sibling(source_session_id)
        {
            return Some((
                command,
                Err(anyhow::anyhow!("请先处理当前任务，再重新确认。")),
            ));
        }
        let worker = prepare(
            offer.ticket.clone(),
            offer.cut.cwd.clone(),
            target.clone(),
            root.into(),
            source_session_id.clone(),
        );
        match worker {
            Ok(rx) => {
                self.preparing.insert(ticket.clone(), (command, rx));
                None
            }
            Err(e) => Some((command, Err(e))),
        }
    }
}

fn prepare(
    original: String,
    source: PathBuf,
    target: Isolated,
    root: PathBuf,
    card: String,
) -> Result<mpsc::Receiver<Response>> {
    let (send, receive) = mpsc::channel();
    std::thread::Builder::new()
        .name("conversation-worktree".into())
        .spawn(move || {
            let operation = Uuid::new_v4().to_string();
            let identity = ForkIdentity {
                operation_id: operation.clone(),
                submission_key: target.ticket,
                source_session_id: card,
                session_id: Uuid::new_v4().to_string(),
            };
            let lease = ForkLease {
                operation_id: operation,
                token: Uuid::new_v4(),
                fence: 1,
            };
            let setup = || -> Result<()> {
                let relative_cwd = git2::Repository::discover(&source)
                    .ok()
                    .and_then(|repo| {
                        let workdir = repo.workdir()?.canonicalize().ok()?;
                        let cur = source.canonicalize().ok()?;
                        cur.strip_prefix(&workdir).ok().map(Path::to_path_buf)
                    })
                    .unwrap_or_default();
                let plan = crate::fork_worktree::ForkWorktreePlan::for_card(
                    identity,
                    &source,
                    &root,
                    target.branch,
                    &target.head,
                )?;
                plan.execute(
                    &lease,
                    |_, _| Ok(()),
                    |_, _| Ok(()),
                    |binding, _| {
                        let (finish, wait) = mpsc::channel();
                        send.send(Ok(Prepared {
                            original,
                            relative_cwd: relative_cwd.clone(),
                            binding: binding.clone(),
                            finish,
                        }))
                        .map_err(|_| anyhow::anyhow!("会话已关闭。"))?;
                        wait.recv().context("目标卡未能创建。")
                    },
                )?;
                Ok(())
            };
            if let Err(e) = setup() {
                let _ = send.send(Err(e.context("无法创建独立工作树，原会话已保留。")));
            }
        })?;
    Ok(receive)
}
