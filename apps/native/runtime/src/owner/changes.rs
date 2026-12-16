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
        let (code, mut bytes) = run(&mut git, deadline)?;
        let mut partial = bytes.len() > LIMIT;
        if !partial && code != Some(0) {
            return Err(GitChanges::Unavailable);
        }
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
        Ok(GitPatch { text, partial })
    };
    Ok((patch(false)?, patch(true)?))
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
