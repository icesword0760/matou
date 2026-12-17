//! ACP advertises only a name and description. A skill's directory name
//! need not match its declaration and the CLI hides shadowed definitions.
use super::*;
use crate::conversation::skill_file::{self, Lease, Version};
use crate::protocol::{CommandSource, Discovery, OperationOutcome};
use serde_json::Value;
use std::{collections::{HashMap, HashSet}, fs, path::Path};
use crate::antigravity_catalog::{Catalog, transcript_path, user_request};

#[derive(Clone)]
struct Roots {
    cwd: PathBuf,
    home: PathBuf,
}

fn exists(path: &Path) -> Option<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if !m.is_symlink() => Some(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        _ => None,
    }
}

impl Roots {
    fn builtin(&self) -> PathBuf {
        self.home.join(".gemini").join("antigravity-cli").join("builtin")
    }

    fn new(cwd: &Path, catalog: &Path, launch: &AcpAgentConfig) -> Option<Self> {
        if !cfg!(any(windows, unix)) { return None; }
        let home = PathBuf::from(launch.environment().iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("HOME"))?.1.as_str());
        if !cwd.is_absolute() || !home.is_absolute() || home.join(".gemini").join("antigravity-cli") != catalog
            || launch.arguments().iter().any(|v| matches!(v.split('=').next(),
                Some("--add-dir" | "--app-data-dir" | "--settings" | "--agent"))) { return None; }
        Some(Self { cwd: cwd.to_owned(), home })
    }

    fn directories(&self) -> Option<Vec<(PathBuf, CommandSource)>> {
        let mut dirs = vec![];
        let mut project = vec![self.cwd.as_path()];
        for parent in self.cwd.ancestors().take(48) {
            if exists(&parent.join(".git"))? || exists(&parent.join(".jj"))? {
                project = self.cwd.ancestors().take_while(|p| p.starts_with(parent)).collect();
                break;
            }
        }
        for base in project {
            // Per-user repository directories and manifests can add or
            // exclude copies that aren't visible in a one-level scan.
            if exists(&base.join(".gemini").join("config.json"))? { return None; }
            for name in [".agents", ".agent", "_agents", "_agent"] {
                dirs.push((base.join(name), CommandSource::Project));
            }
        }
        // Build one component at a time. The read lease checks the exact OS
        // path, including separators on Windows.
        let gemini = self.home.join(".gemini");
        for path in [gemini.join("antigravity-cli"), gemini.join("config"), gemini, self.home.join(".agents")] {
            dirs.push((path, CommandSource::Personal));
        }
        let builtin = self.builtin();
        dirs.push((builtin.join("contrib"), CommandSource::System));
        dirs.push((builtin, CommandSource::System));
        Some(dirs)
    }

    // The first scan runs off the event loop. On submit repeat the same
    // check, retaining just the chosen file and ancestor handles.
    fn scan(&self, wanted: &HashMap<String, String>) -> Option<Scan> {
        let mut scan = Scan::default();
        let mut seen = HashSet::new();
        let mut budget = 512usize;
        for (base, source) in self.directories()? {
            if exists(&base.join("skills.json"))? { return None; }
            let dir = base.join("skills");
            if !exists(&dir)? { continue; }
            for entry in fs::read_dir(&dir).ok()? {
                budget = budget.checked_sub(1)?;
                let entry = entry.ok()?;
                let kind = entry.file_type().ok()?;
                if kind.is_symlink() {
                    // Never resolve aliases, or grant a different source for
                    // the same visible name. Unrelated declarations still work.
                    let alias = entry.file_name().to_str()?.to_ascii_lowercase();
                    if wanted.contains_key(&alias) {
                        scan.grants.remove(&alias);
                        scan.collisions.insert(alias);
                    }
                    continue;
                }
                if !kind.is_dir() { continue; }
                let file = entry.path().join("SKILL.md");
                let system = source == CommandSource::System;
                let Some((name, lease)) = skill_file::inspect(file.to_str()?) else {
                    let alias = entry.file_name().to_str()?.to_ascii_lowercase();
                    if wanted.contains_key(&alias) {
                        scan.grants.remove(&alias);
                        scan.collisions.insert(alias);
                    }
                    continue;
                };
                let key = name.to_ascii_lowercase();
                if !wanted.contains_key(&key) { continue; }
                if !seen.insert(key.clone()) || scan.collisions.contains(&key) {
                    scan.grants.remove(&key);
                    scan.collisions.insert(key);
                    continue;
                }
                let Some(lease) = lease else { continue };
                // Some CLI builds publish the winning copy only. Count every
                // declaration above, including hidden and disabled duplicates.
                let bundled = match name.as_str() {
                    "antigravity-guide" => Some("antigravity_guide"),
                    "agy-customizations" | "run-workflow" => Some(name.as_str()),
                    _ => None,
                };
                if let Some(folder) = bundled {
                    if !system || file != self.builtin().join("skills").join(folder).join("SKILL.md") {
                        continue;
                    }
                } else if system {
                    continue;
                }
                if wanted.get(&name) == Some(&lease.description) {
                    scan.grants.insert(name, Candidate { path: file, source: source.clone(), version: lease.version });
                }
            }
        }
        Some(scan)
    }
}

#[derive(Default)]
struct Scan {
    grants: HashMap<String, Candidate>,
    collisions: HashSet<String>,
}

struct Candidate {
    path: PathBuf,
    source: CommandSource,
    version: Version,
}

struct Check {
    revision: u64,
    roots: Roots,
    names: HashMap<String, String>,
}

struct Verified {
    check: Check,
    scan: Scan,
}

#[derive(Default)]
pub(in crate::conversation::antigravity) struct Skills {
    latest: Option<Check>,
    job: Option<JoinHandle<Verified>>,
    live: Option<Verified>,
    revision: Option<u64>,
    request: Option<Invocation>,
}

impl Skills {
    pub(super) fn announce(&mut self, revision: Option<u64>, update: &Value,
        cwd: &Path, catalog: Option<&Path>, launch: &AcpAgentConfig)
    {
        self.live = None;
        self.latest = None;
        self.revision = revision;
        let (Some(revision), Some(catalog), Some(entries)) = (revision, catalog,
            update["availableCommands"].as_array().filter(|e| e.len() <= 2048)) else { return };
        let Some(roots) = Roots::new(cwd, catalog, launch) else { return };
        let mut seen = HashSet::new();
        let mut duplicates = HashSet::new();
        for name in entries.iter().filter_map(|e| e["name"].as_str()) {
            let canonical = name.trim().trim_start_matches('/').to_ascii_lowercase();
            if !seen.insert(canonical.clone()) { duplicates.insert(canonical); }
        }
        let names: HashMap<_, _> = entries.iter().filter_map(|e| {
            let name = e["name"].as_str()?;
            let description = e["description"].as_str()?;
            if !skill_file::valid_name(name) || description.len() > 2048
                || matches!(name, "compact" | "plan" | "goal" | "usage" | "schedule" | "swarm" | "browser"
                    | "grill-me" | "learn")
                || duplicates.contains(name)
                || !e.as_object()?.keys().all(|k| matches!(k.as_str(), "name" | "description"))
            { return None; }
            Some((name.to_owned(), description.to_owned()))
        }).collect();
        if !names.is_empty() { self.latest = Some(Check { revision, roots, names }); }
    }

    pub(super) fn poll(&mut self, discovery: &mut Arc<Discovery>) {
        if self.job.as_ref().is_some_and(|j| j.is_finished())
            && let Some(job) = self.job.take()
            && let Ok(mut verified) = job.join()
            && Some(verified.check.revision) == self.revision
            && let Discovery::Ready(items) = Arc::make_mut(discovery)
        {
            for item in items.iter_mut().filter(|i| i.source == CommandSource::Session) {
                if verified.scan.collisions.contains(&item.name) {
                    item.source = CommandSource::AmbiguousSkill;
                    item.skill_ticket = None;
                } else if let Some(found) = verified.scan.grants.get(&item.name) {
                    item.source = found.source.clone();
                    item.skill_ticket = Some(uuid::Uuid::new_v4().to_string());
                }
            }
            verified.check.names.retain(|key,_| verified.scan.grants.contains_key(key));
            self.live = Some(verified);
        }
        if self.job.is_none() && let Some(check) = self.latest.take() {
            self.job = thread::Builder::new().name("acp-skills".into()).spawn(move || {
                let scan = check.roots.scan(&check.names).unwrap_or_default();
                Verified { check, scan }
            }).ok();
        }
    }

    pub(super) fn result(&self, id: &str) -> Option<OperationOutcome> {
        self.request.as_ref().filter(|r| r.id == id)
            .map_or(Some(OperationOutcome::Unknown), |r| r.result)
    }

    pub(super) fn check_receipt(&mut self) {
        let Some(request) = self.request.as_mut().filter(|r| r.result.is_none()) else { return };
        if Instant::now() < request.next { return; }
        request.next = Instant::now() + Duration::from_millis(100);
        if let Some(confirmed) = request.confirmed() {
            request.result = Some(if confirmed { OperationOutcome::Accepted } else { OperationOutcome::Unknown });
        } else if Instant::now() >= request.deadline {
            request.result = Some(OperationOutcome::Unknown);
        }
        if request.result.is_some() { request.lease = None; }
    }
}

struct Invocation {
    id: String,
    root: PathBuf,
    cwd: PathBuf,
    session: String,
    path: PathBuf,
    lease: Option<Lease>,
    text: String,
    offset: u64,
    next: Instant,
    deadline: Instant,
    result: Option<OperationOutcome>,
}

impl Invocation {
    // The journal records the expanded skill as a file instruction. It
    // proves which file was requested, not that the model followed it.
    fn confirmed(&self) -> Option<bool> {
        use std::io::{BufRead, Read, Seek, SeekFrom};
        let mut file = Catalog::new(&self.root).resume_file(&self.cwd, &self.session)?;
        if file.metadata().ok()?.len() <= self.offset { return None; }
        file.seek(SeekFrom::Start(self.offset)).ok()?;
        let mut rows = std::io::BufReader::new(file.take(512 * 1024));
        let mut line = String::new();
        loop {
            line.clear();
            rows.read_line(&mut line).ok()?;
            if !line.ends_with('\n') { return None; }
            let row: Value = serde_json::from_str(&line).ok()?;
            if row["source"] == "SYSTEM" { continue; }
            if row["type"] != "USER_INPUT" || row["source"] != "USER_EXPLICIT" { return Some(false); }
            if row["status"] != "DONE" { return None; }
            let content = row["content"].as_str()?;
            let Some((_, tag)) = content.split_once("<SKILL>") else { return Some(false); };
            let (instruction, rest) = tag.split_once("</SKILL>")?;
            return Some(user_request(content) == Some(self.text.as_str())
                && !rest.contains("<SKILL>") && !instruction.contains("<SKILL>")
                && instruction.lines().last().is_some_and(|p| skill_file::same_path(&self.path, p)));
        }
    }
}

impl AntigravityAdapter {
    pub(super) fn preview_skill(&self, name:&str, ticket:&str)->Option<String> {
        let session=self.session.as_ref()?;
        let verified=session.skills.live.as_ref()?;
        let grant=verified.scan.grants.get(name)?;
        if !matches!(session.discovery.as_ref(),Discovery::Ready(items) if items.iter().any(|i|
            i.name==name && i.source==grant.source && i.skill_ticket.as_deref()==Some(ticket))) {return None;}
        let check=&verified.check;
        let current=check.roots.scan(&check.names)?.grants.remove(name)?;
        if current.path!=grant.path || current.source!=grant.source || current.version!=grant.version {return None;}
        let file=skill_file::read(grant.path.to_str()?,name)?;
        (file.version==grant.version).then_some(file.body)
    }

    pub(super) fn send_skill(&mut self, op: &CheckedOperation, name: &str, version: &str, text: &str)
        -> Result<DispatchAck, AdapterError>
    {
        let unavailable = || AdapterError::unsupported("ACP skill unavailable");
        if self.permission_fact().is_none() { return Err(unavailable()); }
        let s = self.session.as_mut().ok_or_else(unavailable)?;
        let verified = s.skills.live.as_ref().ok_or_else(unavailable)?;
        let grant = verified.scan.grants.get(name).ok_or_else(unavailable)?;
        let source = match grant.source {
            CommandSource::Project => "repo",
            CommandSource::Personal => "user",
            CommandSource::System => "system",
            _ => return Err(unavailable()),
        };
        op.check_target(&s.meta, source, op.action())?;
        let text = text.trim_matches(' ');
        let suffix = text.strip_prefix(&format!("/{name}")).ok_or_else(unavailable)?;
        if !s.is_opened() || s.prompt_pending || (!suffix.is_empty() && !suffix.starts_with(' '))
            || !crate::protocol::valid_slash_skill_args(suffix)
            || !matches!(s.discovery.as_ref(), Discovery::Ready(items) if items.iter().any(|item|
                item.name == name && item.source == grant.source && item.skill_ticket.as_deref() == Some(version)))
        { return Err(unavailable()); }
        let revision = verified.check.revision;
        let root = self.catalog_root.clone().ok_or_else(unavailable)?;
        let session = s.id().to_owned();
        let journal = transcript_path(&session).ok_or_else(unavailable)?;
        let offset = if exists(&root.join(journal)).ok_or_else(unavailable)? {
            Catalog::new(&root).resume_file(&self.spec.cwd, &session)
                .and_then(|file| file.metadata().ok()).ok_or_else(unavailable)?.len()
        } else { 0 };
        let lease = skill_file::inspect(grant.path.to_str().ok_or_else(unavailable)?)
            .and_then(|(declared, lease)| lease.filter(|l| declared == name && l.version == grant.version));
        let check = &verified.check;
        if lease.is_none() || !check.roots.scan(&check.names)
            .and_then(|mut current| current.grants.remove(name))
            .is_some_and(|now| now.path == grant.path && now.source == grant.source && now.version == grant.version)
        {
            if let Discovery::Ready(items) = Arc::make_mut(&mut s.discovery) {
                for item in items.iter_mut().filter(|i| i.name == name) {
                    item.skill_ticket = None;
                    item.source = CommandSource::Session;
                }
            }
            return Err(unavailable());
        }
        let request = Invocation {
            id: op.op_id().to_owned(), root, session, cwd: self.spec.cwd.clone(), path: grant.path.clone(),
            text: super::quote_goal(text.to_owned()), offset, lease, next: Instant::now(),
            deadline: Instant::now() + Duration::from_secs(8), result: None,
        };
        self.publish_guarded(text.to_owned(), Some(revision))?;
        let s = self.session.as_mut().ok_or_else(unavailable)?;
        s.prompt_pending = true;
        s.skills.request = Some(request);
        Ok(op.ack(true, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_skills_require_their_own_folder_description_and_unique_declaration() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let roots = Roots { cwd: home.join("work"), home: home.clone() };
        let system = roots.builtin().join("skills");
        let write = |dir: PathBuf, name: &str, description: &str| {
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {description}\n---\nHelp")).unwrap();
        };
        let guide = "antigravity-guide";
        let folder = system.join("antigravity_guide");
        let wanted = [guide, "agy-customizations", "run-workflow", "unknown"]
            .into_iter().map(|name| (name.to_owned(), "Quick guide".to_owned())).collect();
        write(folder.clone(), guide, ">-\n  Quick\n  guide");
        write(system.join("agy-customizations"), "agy-customizations", "Quick guide");
        write(system.join("unknown"), "unknown", "Quick guide");
        write(system.join("other"), "run-workflow", "Quick guide");
        let verified = roots.scan(&wanted).unwrap().grants;
        assert_eq!(verified.len(), 2);
        assert_eq!(verified[guide].source, CommandSource::System);
        assert_eq!(verified["agy-customizations"].source, CommandSource::System);
        for bad in ["Stale text", ">-\n  Quick\n   guide", ">-\n  Quick\n\n  guide",
            ">-\n  Quick guide\ndisable-slash-command: true"] {
            write(folder.clone(), guide, bad);
            assert!(!roots.scan(&wanted).unwrap().grants.contains_key(guide));
        }
        write(folder.clone(), guide, "Quick guide");
        write(roots.cwd.join(".agents/skills/twin"), guide, "Quick guide");
        let conflict = roots.scan(&wanted).unwrap();
        assert!(!conflict.grants.contains_key(guide) && conflict.collisions.contains(guide));
        fs::remove_dir_all(folder).unwrap();
        assert!(!roots.scan(&wanted).unwrap().grants.contains_key(guide));
    }

    #[test]
    fn acp_skill_resolves_declarations_and_rejects_hidden_copies() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let roots = Roots { cwd: home.join("work"), home: home.clone() };
        let write = |base: &str, dir: &str, name: &str, extra: &str| {
            let folder = home.join(base).join("skills").join(dir);
            fs::create_dir_all(&folder).unwrap();
            let file = folder.join("SKILL.md");
            fs::write(&file, format!("---\nname: {name}\ndescription: Local task\n{extra}---\nA task")).unwrap();
            file
        };
        let source = write("work/.agents", "folder", "report", "");
        write("work/.agents", "disabled", "disabled", "user-invocable: false\n");
        write(".gemini/antigravity-cli", "personal", "personal", "");
        let wanted = ["report", "disabled", "personal"].into_iter()
            .map(|name| (name.to_owned(), "Local task".to_owned())).collect();
        let initial = roots.scan(&wanted).unwrap().grants;
        assert_eq!(initial["report"].path, source);
        assert_eq!(initial["personal"].source, CommandSource::Personal);
        assert!(!initial.contains_key("disabled"));
        fs::write(&source, "---\nname: report\ndescription: Local task\n---\nReplacement").unwrap();
        assert!(roots.scan(&wanted).unwrap().grants["report"].version != initial["report"].version);
        write(".gemini/config", "different-folder", "report", "");
        assert!(!roots.scan(&wanted).unwrap().grants.contains_key("report"));
        fs::write(home.join("work/.agents/skills.json"), "[]").unwrap();
        assert!(roots.scan(&wanted).is_none());
    }
}
