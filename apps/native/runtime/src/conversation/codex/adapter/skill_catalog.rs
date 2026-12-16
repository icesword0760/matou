//! A single flight and a replaceable pending batch per adapter. No file I/O on
//! the conversation worker, no thread per entry, and no join on shutdown.
use super::{CodexAdapter, Skill, local_skill};
use crate::protocol::{CommandSource, Discovery};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

pub(super) struct Batch {
    pub skills: Vec<Skill>,
    pub candidates: Vec<usize>,
    pub cwd: PathBuf,
    pub personal: Option<PathBuf>,
    #[cfg(test)]
    pub before_return: Option<std::sync::mpsc::Receiver<()>>,
}

impl Batch {
    pub(super) fn verify(mut self, cancelled: &AtomicBool) -> Vec<Skill> {
        for index in self.candidates {
            if cancelled.load(Ordering::Relaxed) {
                break;
            }
            let skill = &mut self.skills[index];
            if let Some(lease) = local_skill::verify(
                self.personal.as_deref(),
                &self.cwd,
                &skill.scope,
                &skill.command.name,
                &skill.path,
            ) {
                skill.fingerprint = Some(lease.version);
                skill.locked_version = Some(uuid::Uuid::new_v4().to_string());
            }
        }
        #[cfg(test)]
        if let Some(gate) = self.before_return {
            let _ = gate.recv_timeout(std::time::Duration::from_secs(10));
        }
        self.skills
    }
}

struct Flight {
    cancelled: Arc<AtomicBool>,
    task: JoinHandle<Vec<Skill>>,
}

#[derive(Default)]
pub(super) struct Verifier {
    active: Option<Flight>,
    pending: Option<Batch>,
    pub account: Option<uuid::Uuid>,
}

impl Verifier {
    // Never reset or reuse the flag: it also fences results that finished
    // before the invalidation but haven't yet been polled by the owner.
    pub(super) fn cancel(&mut self) {
        self.pending = None;
        self.account = None;
        if let Some(active) = &self.active {
            active.cancelled.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for Verifier {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl CodexAdapter {
    pub(super) fn revoke_skills(&mut self) {
        self.verifier.cancel();
        self.skills.clear();
        self.skills_changed = true;
        self.dirty_skills = true;
        self.discovery = None;
    }

    pub(super) fn queue_skills(&mut self, batch: Batch) {
        self.verifier.cancel();
        self.verifier.account = Some(self.settings.account_revision);
        self.skills.clear();
        self.discovery = Some(Arc::new(Discovery::Loading));
        self.verifier.pending = Some(batch);
        self.poll_skills();
    }

    pub(super) fn poll_skills(&mut self) {
        if self
            .verifier
            .account
            .is_some_and(|revision| revision != self.settings.account_revision)
        {
            self.revoke_skills();
        }
        if let Some(active) = &self.verifier.active {
            if !active.task.is_finished() {
                return;
            }
            let flight = self.verifier.active.take().unwrap();
            if !flight.cancelled.load(Ordering::Relaxed) {
                match flight.task.join() {
                    Ok(skills) => self.publish_skills(skills),
                    Err(_) => self.discovery = Some(Arc::new(Discovery::Failed)),
                }
            }
        }
        let Some(batch) = self.verifier.pending.take() else {
            return;
        };
        if batch.candidates.is_empty() {
            self.publish_skills(batch.skills);
            return;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        match thread::Builder::new()
            .name("codex-skills".into())
            .spawn(move || batch.verify(&stop))
        {
            Ok(task) => self.verifier.active = Some(Flight { cancelled, task }),
            Err(_) => self.discovery = Some(Arc::new(Discovery::Failed)),
        }
    }

    fn publish_skills(&mut self, skills: Vec<Skill>) {
        let mut snapshot =
            crate::conversation::composer::catalog::announced(skills.iter().map(|s| {
                (
                    s.command.name.as_str(),
                    match s.scope.as_str() {
                        "repo" => CommandSource::Project,
                        "user" => CommandSource::Personal,
                        "system" => CommandSource::System,
                        "admin" => CommandSource::Admin,
                        _ => CommandSource::Skill,
                    },
                )
            }));
        if let Discovery::Ready(items) = Arc::make_mut(&mut snapshot) {
            // Projection can skip invalid names. Match by source and name, not position.
            let mut tickets = HashMap::new();
            for s in &skills {
                if let Some(ticket) = &s.locked_version {
                    tickets.insert((s.scope.as_str(), s.command.name.as_str()), ticket);
                }
            }
            for item in items {
                let scope = match item.source {
                    CommandSource::Project => "repo",
                    CommandSource::Personal => "user",
                    _ => continue,
                };
                item.skill_ticket = tickets.remove(&(scope, item.name.as_str())).cloned();
            }
            self.skills = skills;
            self.skills_changed = false;
        }
        self.discovery = Some(snapshot);
    }
}
