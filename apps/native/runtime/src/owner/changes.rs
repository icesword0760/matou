//! Read-only Git preview. The caller supplies the card's own directory, never
//! a path, revision, argument or executable from the text the user typed.
use crate::protocol::{GitChanges, GitPatch};
use matou_native_core::git_repo::git_command;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const LIMIT: usize = 128 * 1024;
const TIMEOUT: Duration = Duration::from_secs(8);

pub(super) fn start(cwd: PathBuf) -> Option<mpsc::Receiver<GitChanges>> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("card-git-diff".into())
        .spawn(move || {
            let _ = tx.send(match preview(&cwd) {
                Ok((unstaged, staged)) => GitChanges::Patch { unstaged, staged },
                Err(reason) => reason,
            });
        })
        .ok()?;
    Some(rx)
}

fn command(cwd: &Path) -> Result<Command, GitChanges> {
    let mut git = git_command(cwd).map_err(|_| GitChanges::MissingGit)?;
    git.args([
        "--no-pager",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.quotePath=false",
    ])
    .env_remove("GIT_EXTERNAL_DIFF")
    .env_remove("GIT_DIFF_OPTS")
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    Ok(git)
}

// Drain at most one extra byte. Neither an enormous generated file nor a
// stalled filesystem may tie up the owner loop or fill an unbounded buffer.
fn run(cmd: &mut Command, deadline: Instant) -> Result<(Option<i32>, Vec<u8>), GitChanges> {
    let mut child = cmd.spawn().map_err(|_| GitChanges::Unavailable)?;
    let stream = child.stdout.take().expect("piped git output");
    let reader = thread::Builder::new()
        .name("read-git-diff".into())
        .spawn(move || {
            let mut bytes = Vec::new();
            stream.take((LIMIT + 1) as u64).read_to_end(&mut bytes)?;
            Ok::<_, std::io::Error>(bytes)
        });
    let result = (|| {
        let reader = reader.map_err(|_| GitChanges::Unavailable)?;
        while !reader.is_finished() {
            if Instant::now() >= deadline {
                return Err(GitChanges::TimedOut);
            }
            thread::sleep(Duration::from_millis(5));
        }
        let bytes = reader
            .join()
            .ok()
            .and_then(Result::ok)
            .ok_or(GitChanges::Unavailable)?;
        if bytes.len() > LIMIT {
            return Ok((None, bytes));
        }
        loop {
            if let Some(status) = child.try_wait().map_err(|_| GitChanges::Unavailable)? {
                return Ok((status.code(), bytes));
            }
            if Instant::now() >= deadline {
                return Err(GitChanges::TimedOut);
            }
            thread::sleep(Duration::from_millis(5));
        }
    })();
    if !matches!(result, Ok((Some(_), _))) {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn preview(cwd: &Path) -> Result<(GitPatch, GitPatch), GitChanges> {
    let deadline = Instant::now() + TIMEOUT;
    let (code, inside) = run(
        command(cwd)?.args(["rev-parse", "--is-inside-work-tree"]),
        deadline,
    )?;
    if code != Some(0) || inside != b"true\n" {
        return Err(GitChanges::NotRepository);
    }

    // --no-ext-diff and --no-textconv do not switch off clean/process filters.
    // Obtain only their names. If one is needed for a file, fail rather than
    // run a program from local config or silently compare unfiltered bytes.
    let (code, keys) = run(
        command(cwd)?.args([
            "config",
            "--null",
            "--name-only",
            "--get-regexp",
            r"^filter\..*\.(clean|process)$",
        ]),
        deadline,
    )?;
    if !matches!(code, Some(0 | 1)) {
        return Err(GitChanges::Unavailable);
    }
    let keys = std::str::from_utf8(&keys).map_err(|_| GitChanges::Unavailable)?;
    let filters: std::collections::BTreeSet<_> = keys
        .split_terminator('\0')
        .filter_map(|key| key.rsplit_once('.').map(|(name, _)| name))
        .collect();
    let patch = |staged: bool| {
        let mut git = command(cwd)?;
        for name in &filters {
            if name.contains(['=', '\n', '\r']) {
                return Err(GitChanges::Unavailable);
            }
            for setting in ["clean=", "process=", "required=true"] {
                git.arg("-c").arg(format!("{name}.{setting}"));
            }
        }
        git.arg("diff");
        if staged {
            git.arg("--cached");
        }
        git.args([
            "--patch",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--ignore-submodules=all",
            "--relative",
            "--unified=3",
            "--",
            ".",
        ]);
        let (code, bytes) = run(&mut git, deadline)?;
        let partial = bytes.len() > LIMIT;
        if !partial && code != Some(0) {
            return Err(GitChanges::Unavailable);
        }
        Ok(display_patch(bytes))
    };
    Ok((patch(false)?, patch(true)?))
}

fn display_patch(mut bytes: Vec<u8>) -> GitPatch {
    let mut partial = bytes.len() > LIMIT;
    bytes.truncate(LIMIT);
    let mut text = String::new();
    for (index, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
        if index >= 2000 {
            partial = true;
            break;
        }
        for (i, c) in line.chars().enumerate() {
            if i >= 1024 {
                text.push('…');
                partial = true;
                break;
            }
            match c {
                '\t' => text.push_str("    "),
                '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => text.push('�'),
                _ if c.is_control() => text.push('�'),
                _ => text.push(c),
            }
        }
        text.push('\n');
    }
    GitPatch { text, partial }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_tracked_paths_in_this_card_including_staged_and_unstaged_versions() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let git = |args: &[&str]| {
            assert!(
                git_command(root)
                    .unwrap()
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        };
        let cwd = root.join("card");
        fs::create_dir(&cwd).unwrap();
        assert!(matches!(preview(&cwd), Err(GitChanges::NotRepository)));
        git(&["init", "-q"]);
        let path = cwd.join("文 本.txt");
        fs::write(&path, "staged\n").unwrap();
        fs::write(root.join("unrelated"), "other card\n").unwrap();
        git(&["add", "."]);
        let index = fs::read(root.join(".git/index")).unwrap();
        fs::write(&path, "new version\n").unwrap();
        fs::write(cwd.join("untracked"), "private").unwrap();
        let (work, staged) = preview(&cwd).unwrap();
        assert!(work.text.contains("-staged\n+new version"));
        assert!(staged.text.contains("文 本.txt") && staged.text.contains("+staged"));
        assert!(!staged.text.contains("other card") && !work.text.contains("private"));
        assert!(!work.partial && !staged.partial);
        fs::write(&path, "more\n".repeat(LIMIT)).unwrap();
        let (work, _) = preview(&cwd).unwrap();
        assert!(work.partial && work.text.lines().count() <= 2000);
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    }

    #[test]
    fn reading_changes_does_not_invoke_a_configured_file_filter() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let git = |args: &[&str]| {
            assert!(
                git_command(root)
                    .unwrap()
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        };
        git(&["init", "-q"]);
        fs::write(root.join("tracked.txt"), "before").unwrap();
        git(&["add", "."]);
        fs::write(root.join("tracked.txt"), "after\n").unwrap();
        fs::write(root.join(".gitattributes"), "*.txt filter=local\n").unwrap();
        git(&["config", "filter.local.clean", "echo ran > invoked"]);
        let result = preview(root);
        assert!(!root.join("invoked").exists());
        assert_eq!(result, Err(GitChanges::Unavailable));
    }
}

use crate::protocol::{ChangeRange, ChangeReport};

pub(super) fn start_report(
    cwd: PathBuf,
    range: ChangeRange,
    tracker: crate::conversation::checkpoints::Tracker,
) -> Option<mpsc::Receiver<Option<ChangeReport>>> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("card-change-range".into())
        .spawn(move || {
            let _ = tx.send(report(&cwd, range, &tracker));
        })
        .ok()?;
    Some(rx)
}

fn report(
    cwd: &Path,
    range: ChangeRange,
    tracker: &crate::conversation::checkpoints::Tracker,
) -> Option<ChangeReport> {
    use sha2::{Digest, Sha256};
    let mut commits = Vec::new();
    let mut base = None;
    let mut version = String::new();
    let mut stale = false;
    let turns = tracker.turns();
    let patch = match &range {
        ChangeRange::Unstaged | ChangeRange::Staged => {
            let (working, index) = preview(cwd).ok()?;
            Some(if range == ChangeRange::Staged {
                index
            } else {
                working
            })
        }
        ChangeRange::Turn(id) => {
            let (bytes, changed) = tracker.patch(id).ok()?;
            stale = changed;
            Some(display_patch(bytes))
        }
        ChangeRange::Workspace | ChangeRange::Commit(_) | ChangeRange::Branch => {
            let mut revisions = None;
            let repo = git2::Repository::discover(cwd).ok()?;
            if let Ok(head) = repo.head().and_then(|r| r.peel_to_commit()) {
                let main = [
                    "refs/remotes/origin/HEAD",
                    "refs/heads/main",
                    "refs/heads/master",
                ]
                .into_iter()
                .find_map(|name| {
                    let reference = repo.find_reference(name).ok()?.resolve().ok()?;
                    let commit = reference.peel_to_commit().ok()?;
                    if commit.id() == head.id() {
                        return None;
                    }
                    let fork = repo.merge_base(commit.id(), head.id()).ok()?;
                    if fork == head.id() {
                        return None;
                    }
                    Some((reference.shorthand()?.to_string(), fork))
                });
                if let Some((name, from)) = main {
                    base = Some(name);
                    if range == ChangeRange::Branch {
                        revisions = Some((from, head.id()));
                    }
                }
                let mut cursor = Some(head);
                while let Some(commit) = cursor.take() {
                    if let Ok(parent) = commit.parent(0) {
                        if matches!(&range,ChangeRange::Commit(id) if *id==commit.id().to_string())
                        {
                            revisions = Some((parent.id(), commit.id()));
                        }
                        let label = commit
                            .summary()
                            .unwrap_or_default()
                            .chars()
                            .filter(|c| !c.is_control())
                            .take(96)
                            .collect();
                        commits.push((commit.id().to_string(), label));
                        if commits.len() >= 24 {
                            break;
                        }
                        cursor = Some(parent);
                    }
                }
            }
            if range == ChangeRange::Workspace {
                None
            } else {
                // Only locally resolved object IDs may reach git. Never accept
                // arbitrary revision expressions, paths or external diff drivers.
                let (left, right) = revisions?;
                version = format!("{}..{}", &left.to_string()[..10], &right.to_string()[..10]);
                let mut git = command(cwd).ok()?;
                git.args([
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--ignore-submodules=all",
                    "--relative",
                    "--unified=3",
                    &left.to_string(),
                    &right.to_string(),
                    "--",
                    ".",
                ]);
                let (code, bytes) = run(&mut git, Instant::now() + TIMEOUT).ok()?;
                if code != Some(0) && bytes.len() <= LIMIT {
                    return None;
                }
                Some(display_patch(bytes))
            }
        }
    };
    if version.is_empty()
        && let Some(patch) = &patch
    {
        version = format!("{:x}", Sha256::digest(patch.text.as_bytes()))[..12].to_string();
    }
    Some(ChangeReport {
        range,
        patch,
        version,
        base,
        commits,
        turns,
        stale,
    })
}
