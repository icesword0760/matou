//! Small, volatile checkpoints for a card with a verified exclusive Git
//! worktree. Never edit the index, create refs, or run checkout/reset/clean.
//! Outside this scope an edit only changes the conversation.
use anyhow::{Context, Result, ensure};
use matou_native_core::git_repo::{Repository, git_command};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const LIMIT: usize = 8 * 1024 * 1024;
const FILE_LIMIT: usize = 2 * 1024 * 1024;
const MAX_PATHS: usize = 1_500;
const STALE: &str = "目录或文件已有其他改动，已停止恢复。请取消编辑后只回退对话。";
const MISSING: &str = "这条消息没有可用的文件快照。";
const INELIGIBLE: &str = "仅支持本卡独占的小型工作树，不包含已暂存、忽略或敏感文件。";

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Lease {
    pub id: String,
    pub directory: PathBuf,
}

#[derive(Clone)]
struct File {
    data: Vec<u8>,
    permissions: fs::Permissions,
}

impl PartialEq for File {
    fn eq(&self, other: &Self) -> bool {
        self.permissions == other.permissions && self.data == other.data
    }
}

struct Image {
    head: Vec<u8>,
    files: BTreeMap<PathBuf, File>,
    bytes: usize,
}

fn path_allowed(path: &Path) -> bool {
    use std::path::Component;
    !path.as_os_str().is_empty()
        && path.components().all(|part| {
            let Component::Normal(part) = part else {
                return false;
            };
            let Some(name) = part.to_str() else {
                return false;
            };
            let lower = name.to_ascii_lowercase();
            !name.chars().any(char::is_control)
                && !name.contains(['\\', ':'])
                && !matches!(
                    lower.as_str(),
                    ".git"
                        | ".ssh"
                        | ".gnupg"
                        | ".npmrc"
                        | ".pypirc"
                        | "credentials"
                        | "credentials.json"
                        | "auth.json"
                        | "id_rsa"
                        | "id_ed25519"
                )
                && !lower.starts_with(".env")
                && !lower.ends_with(".key")
                && !lower.ends_with(".pem")
                && !lower.ends_with(".p12")
        })
}

fn read_path(root: &Path, path: &Path) -> Result<Option<File>> {
    ensure!(path_allowed(path), INELIGIBLE);
    let mut current = root.to_path_buf();
    for segment in path.parent().context(INELIGIBLE)?.components() {
        current.push(segment);
        ensure!(current.symlink_metadata()?.file_type().is_dir(), STALE);
    }
    let absolute = root.join(path);
    let metadata = match fs::symlink_metadata(&absolute) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.file_type().is_file() && metadata.len() <= FILE_LIMIT as u64,
        INELIGIBLE
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(metadata.nlink() == 1, INELIGIBLE);
    }
    ensure!(absolute.canonicalize()? == absolute, STALE);
    let mut data = Vec::new();
    fs::File::open(&absolute)?
        .take(FILE_LIMIT as u64 + 1)
        .read_to_end(&mut data)?;
    ensure!(data.len() == metadata.len() as usize, STALE);
    Ok(Some(File {
        data,
        permissions: metadata.permissions(),
    }))
}

impl Image {
    fn capture(lease: &Lease) -> Result<Self> {
        let started = Instant::now();
        let root = &lease.directory;
        let repo = Repository::discover(root)?.context(INELIGIBLE)?;
        ensure!(repo.root() == root && repo.is_linked_worktree(), INELIGIBLE);
        let tracked = git_command(root)?
            .args([
                "-c",
                "core.fsmonitor=false",
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ])
            .output()?;
        ensure!(
            tracked.status.success() && tracked.stdout.len() <= 512 * 1024,
            INELIGIBLE
        );
        let index = git_command(root)?
            .args([
                "-c",
                "core.fsmonitor=false",
                "diff-index",
                "--cached",
                "--quiet",
                "HEAD",
                "--",
            ])
            .status()?;
        ensure!(index.success(), INELIGIBLE);
        let head = git_command(root)?
            .args(["rev-parse", "--verify", "HEAD"])
            .output()?;
        ensure!(head.status.success(), INELIGIBLE);
        let mut image = Image {
            head: head.stdout,
            files: BTreeMap::new(),
            bytes: 0,
        };
        let mut unique = BTreeSet::new();
        for name in std::str::from_utf8(&tracked.stdout)?
            .split('\0')
            .filter(|s| !s.is_empty())
        {
            let path = Path::new(name);
            ensure!(
                unique.len() < MAX_PATHS
                    && unique.insert(name.to_lowercase())
                    && started.elapsed() < Duration::from_millis(420),
                INELIGIBLE
            );
            if let Some(file) = read_path(root, path)? {
                image.bytes += file.data.len();
                ensure!(image.bytes <= LIMIT, INELIGIBLE);
                image.files.insert(path.to_owned(), file);
            }
        }
        Ok(image)
    }

    fn delta(&self, next: &Image) -> Result<Vec<PathBuf>> {
        ensure!(self.head == next.head, STALE);
        let paths = self
            .files
            .keys()
            .chain(next.files.keys())
            .filter(|p| self.files.get(*p) != next.files.get(*p))
            .cloned()
            .collect::<BTreeSet<_>>();
        ensure!(paths.len() <= 96, "涉及的文件过多，请只回退对话。");
        Ok(paths.into_iter().collect())
    }
}

#[derive(Clone)]
pub(crate) struct Plan {
    lease: Lease,
    before: Arc<Image>,
    after: Arc<Image>,
    paths: Vec<PathBuf>,
}
impl Plan {
    pub(crate) fn labels(&self) -> Vec<String> {
        self.paths
            .iter()
            .map(|path| {
                let verb = if !self.before.files.contains_key(path) {
                    "移除新文件"
                } else if !self.after.files.contains_key(path) {
                    "找回已删文件"
                } else {
                    "恢复"
                };
                format!("{verb} · {}", path.display())
            })
            .collect()
    }
    pub(crate) fn restore(&self, current: &Lease) -> Result<()> {
        ensure!(current == &self.lease, STALE);
        let now = Image::capture(current).context(STALE)?;
        ensure!(now.delta(&self.after)?.is_empty(), STALE);
        self.apply(&current.directory)
    }
    fn apply(&self, root: &Path) -> Result<()> {
        for path in &self.paths {
            ensure!(
                read_path(root, path)?.as_ref() == self.after.files.get(path),
                STALE
            );
        }
        let mut changed = Vec::<&Path>::new();
        for path in &self.paths {
            let attempt = replace(
                root,
                path,
                self.after.files.get(path),
                self.before.files.get(path),
            );
            if let Err(err) = attempt {
                let mut left = Vec::new();
                for reverted in changed.into_iter().rev() {
                    if replace(
                        root,
                        reverted,
                        self.before.files.get(reverted),
                        self.after.files.get(reverted),
                    )
                    .is_err()
                    {
                        left.push(reverted.display().to_string());
                    }
                }
                ensure!(
                    left.is_empty(),
                    "部分文件已恢复，未发送消息。请核对这些文件：{}",
                    left.join("、")
                );
                anyhow::bail!("文件未恢复，消息没有发送。{err}");
            }
            changed.push(path);
        }
        Ok(())
    }
}

fn replace(root: &Path, path: &Path, expected: Option<&File>, next: Option<&File>) -> Result<()> {
    let dest = root.join(path);
    ensure!(read_path(root, path)?.as_ref() == expected, STALE);
    if let Some(file) = next {
        let mut tmp = tempfile::NamedTempFile::new_in(dest.parent().context(STALE)?)?;
        tmp.write_all(&file.data)?;
        tmp.as_file().set_permissions(file.permissions.clone())?;
        tmp.as_file().sync_all()?;
        ensure!(read_path(root, path)?.as_ref() == expected, STALE);
        if expected.is_none() {
            tmp.persist_noclobber(dest)?;
        } else {
            tmp.persist(dest)?;
        }
    } else {
        fs::remove_file(dest)?;
    }
    Ok(())
}

struct Turn {
    id: String,
    before: Arc<Image>,
    after: Arc<Image>,
}

#[derive(Default)]
struct Journal {
    lease: Option<Lease>,
    next: Option<Arc<Image>>,
    history: VecDeque<Turn>,
}

/// The owner checks exclusive use. Only the provider worker performs the
/// bounded file reads before dispatch and after completion. A missing or slow
/// checkpoint never prevents a normal message from being sent.
#[derive(Default, Clone)]
pub(crate) struct Tracker(Arc<Mutex<Journal>>);
impl Tracker {
    pub(crate) fn enable(&self, lease: Option<Lease>) {
        let mut j = self.0.lock().unwrap();
        if j.lease != lease {
            *j = Journal {
                lease,
                ..Default::default()
            };
        }
    }
    pub(crate) fn before(&self) {
        let Some(lease) = self.0.lock().unwrap().lease.clone() else {
            return;
        };
        let next = Image::capture(&lease).ok().map(Arc::new);
        let mut j = self.0.lock().unwrap();
        if j.lease.as_ref() != Some(&lease) {
            return;
        }
        if next
            .as_ref()
            .zip(j.history.back())
            .is_none_or(|(a, b)| !a.delta(&b.after).is_ok_and(|v| v.is_empty()))
        {
            j.history.clear();
        }
        j.next = next;
    }
    pub(crate) fn after(&self, id: &str, success: bool) {
        let Some((lease, before)) = ({
            let mut j = self.0.lock().unwrap();
            j.lease.clone().zip(j.next.take())
        }) else {
            return;
        };
        let after = success.then(|| Image::capture(&lease).ok()).flatten();
        let mut j = self.0.lock().unwrap();
        if j.lease.as_ref() != Some(&lease) {
            return;
        }
        if let Some(after) = after {
            j.history.push_back(Turn {
                id: id.into(),
                before,
                after: Arc::new(after),
            });
            while j.history.len() > 12
                || j.history
                    .iter()
                    .map(|t| t.before.bytes + t.after.bytes)
                    .sum::<usize>()
                    > 32 * 1024 * 1024
            {
                j.history.pop_front();
            }
        } else {
            j.history.clear();
        }
    }
    pub(crate) fn turns(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .history
            .iter()
            .rev()
            .map(|t| t.id.clone())
            .collect()
    }

    /// Diff the exact images of one turn; never substitute today's working
    /// directory. Re-read the directory separately to mark a changed result.
    pub(crate) fn patch(&self, turn: &str) -> Result<(Vec<u8>, bool)> {
        let (lease, before, after) = {
            let j = self.0.lock().unwrap();
            let entry = j.history.iter().find(|t| t.id == turn).context(MISSING)?;
            (
                j.lease.clone().context(MISSING)?,
                entry.before.clone(),
                entry.after.clone(),
            )
        };
        let mut bytes = Vec::new();
        for path in before.delta(&after)? {
            let left = before
                .files
                .get(&path)
                .map_or(&[][..], |f| f.data.as_slice());
            let right = after
                .files
                .get(&path)
                .map_or(&[][..], |f| f.data.as_slice());
            let mut patch = git2::Patch::from_buffers(left, Some(&path), right, Some(&path), None)?;
            let patch = patch.to_buf()?;
            bytes.extend_from_slice(&patch);
            if bytes.len() > 128 * 1024 {
                break;
            }
        }
        let stale = !Image::capture(&lease)
            .and_then(|image| image.delta(&after))
            .is_ok_and(|v| v.is_empty());
        Ok((bytes, stale))
    }

    pub(crate) fn preview(&self, lease: Lease, turn: &str) -> Result<Plan> {
        let j = self.0.lock().unwrap();
        ensure!(j.lease.as_ref() == Some(&lease), STALE);
        let before = j
            .history
            .iter()
            .find(|t| t.id == turn)
            .context(MISSING)?
            .before
            .clone();
        let after = j.history.back().context(MISSING)?.after.clone();
        let paths = before.delta(&after)?;
        ensure!(!paths.is_empty(), "这段对话没有可恢复的文件变化。");
        Ok(Plan {
            lease,
            before,
            after,
            paths,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_is_read_only_and_a_later_edit_blocks_the_entire_restore() -> Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path().canonicalize()?;
        let load = |names: &[&str]| -> Result<Arc<Image>> {
            let mut files = BTreeMap::new();
            for name in names {
                files.insert(
                    PathBuf::from(name),
                    read_path(&root, Path::new(name))?.unwrap(),
                );
            }
            Ok(Arc::new(Image {
                head: b"single".to_vec(),
                bytes: 0,
                files,
            }))
        };
        fs::write(root.join("a"), "1")?;
        fs::write(root.join("b"), "2")?;
        let before = load(&["a", "b"])?;
        fs::write(root.join("a"), "edited")?;
        fs::remove_file(root.join("b"))?;
        fs::write(root.join("c"), "added")?;
        let after = load(&["a", "c"])?;
        let plan = Plan {
            lease: Lease {
                id: "w".into(),
                directory: root.clone(),
            },
            paths: before.delta(&after)?,
            before,
            after,
        };
        assert_eq!(plan.labels().len(), 3);
        assert_eq!(fs::read_to_string(root.join("a"))?, "edited");
        fs::write(root.join("c"), "external")?;
        assert!(plan.apply(&root).is_err());
        assert_eq!(fs::read_to_string(root.join("a"))?, "edited");
        assert!(!root.join("b").exists());
        fs::write(root.join("c"), "added")?;
        plan.apply(&root)?;
        assert_eq!(fs::read_to_string(root.join("a"))?, "1");
        assert_eq!(fs::read_to_string(root.join("b"))?, "2");
        assert!(!root.join("c").exists());
        for path in [
            "../a",
            ".git/config",
            "a/.env.production",
            "auth.json",
            "a/secret.pem",
            "/etc/hosts",
        ] {
            assert!(!path_allowed(Path::new(path)));
        }
        Ok(())
    }
}
