//! Read Claude Code's project transcripts without modifying the provider's catalog.
use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    sync::LazyLock,
    time::SystemTime,
};

use matou_native_core::provider_launch::{explicit_claude_role_alias, is_claude_gateway_selector};
use regex::Regex;
use rusqlite::{Connection, Statement};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::history::{HistoryCursor, HistoryLine};

pub(crate) mod project_scope;
use project_scope::ProjectScope;

const MAX_LINE_BYTES: u64 = 8 * 1024 * 1024;
const DEFAULT_EVENT_PAGE_LIMIT: i64 = 200;
const MAX_EVENT_PAGE_LIMIT: i64 = 500;
const SESSION_NOT_FOUND: &str = "Provider session was not found in this working directory";
const MAX_RECENT_REPLIES: usize = 4;
const MAX_REPLY_UNITS: usize = 240;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CatalogEntry {
    pub provider_session_id: String,
    pub cwd: String,
    #[serde(skip)]
    transcript_path: PathBuf,
    pub title: String,
    pub updated_at: i64,
    pub model: Option<String>,
    #[serde(skip)]
    pub launch_model: Option<String>,
    pub permission_mode: String,
    pub message_count: usize,
    pub loaded_by: Option<Value>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionDetail {
    pub events: Vec<PreviewEvent>,
    pub page: EventPage,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PreviewEvent {
    index: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    visible_index: Option<usize>,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamp: Option<Value>,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_name: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    is_compact_summary: bool,
    matched: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentReply {
    pub kind: String,
    pub role: Option<String>,
    pub timestamp: Option<Value>,
    pub text: String,
    pub tool_name: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentReplies {
    pub title: Option<String>,
    pub cwd: String,
    pub updated_label: Option<String>,
    pub events: Vec<RecentReply>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EventPage {
    start_event_index: usize,
    end_event_index: usize,
    total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    visible_total: Option<usize>,
    has_earlier: bool,
    has_later: bool,
}

#[derive(Default)]
struct Skipped {
    outside_root: usize,
    malformed_lines: usize,
    oversized_lines: usize,
    unreadable_files: usize,
}

impl Skipped {
    fn report(&self) {
        if self.outside_root + self.malformed_lines + self.oversized_lines + self.unreadable_files
            > 0
        {
            eprintln!(
                "[provider-catalog] skipped: outside_root={}, malformed_lines={}, oversized_lines={}, unreadable_files={}",
                self.outside_root,
                self.malformed_lines,
                self.oversized_lines,
                self.unreadable_files
            );
        }
    }
}

pub(crate) fn projects_root() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".claude")))
        .map(|config| config.join("projects"))
}

pub(crate) struct ProjectCatalog {
    pub project_root: String,
    pub entries: Vec<CatalogEntry>,
}

/// Cache only transcript summaries. Message bodies stay in their original files.
#[derive(Default)]
pub(crate) struct ProjectCatalogReader {
    files: HashMap<PathBuf, CachedProjectEntry>,
}

struct CachedProjectEntry {
    stamp: TranscriptStamp,
    entry: CatalogEntry,
}

#[derive(PartialEq, Eq)]
struct TranscriptStamp {
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

impl TranscriptStamp {
    fn read(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
        })
    }
}

impl ProjectCatalogReader {
    pub(crate) fn read(
        &mut self,
        root: Option<&Path>,
        cwd: &str,
        workspace_root: Option<&str>,
        selected: Option<&str>,
    ) -> Result<ProjectCatalog, &'static str> {
        self.read_with_cache(root, cwd, workspace_root, selected, selected.is_none())
    }

    fn read_with_cache(
        &mut self,
        root: Option<&Path>,
        cwd: &str,
        workspace_root: Option<&str>,
        selected: Option<&str>,
        reuse_cache: bool,
    ) -> Result<ProjectCatalog, &'static str> {
        if selected.is_some_and(|id| !valid_id(id)) {
            return Err("Invalid provider session ID");
        }
        let scope = ProjectScope::discover(Path::new(cwd), workspace_root.map(Path::new))
            .map_err(|_| "Could not resolve the catalog project directory")?;
        let project_root = scope.project_root().to_string_lossy().into_owned();
        let root = root.ok_or("Claude Code configuration directory is unavailable")?;
        let root = match fs::canonicalize(root) {
            Ok(root) => root,
            Err(error) if missing(&error) => {
                return Ok(ProjectCatalog {
                    project_root,
                    entries: Vec::new(),
                });
            }
            Err(_) => return Err("Could not resolve the Claude Code projects directory"),
        };
        let mut skipped = Skipped::default();
        let candidates =
            project_candidates(&root, cwd, workspace_root, &scope, selected, &mut skipped)
                .map_err(|_| "Could not list a Claude Code project directory")?;
        let dates = Connection::open_in_memory()
            .map_err(|_| "Could not initialize catalog timestamp parsing")?;
        let mut timestamp = dates
            .prepare(TIMESTAMP_SQL)
            .map_err(|_| "Could not initialize catalog timestamp parsing")?;
        let mut visited = BTreeSet::new();
        let mut entries: HashMap<String, CatalogEntry> = HashMap::new();
        for candidate in candidates {
            let Some(id) = candidate.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            let indexed = (|| -> io::Result<Option<CatalogEntry>> {
                let Some((file, path)) = open_transcript(&root, &candidate, &mut skipped)? else {
                    return Ok(None);
                };
                visited.insert(path.clone());
                let stamp = TranscriptStamp::read(&file)?;
                if reuse_cache
                    && let Some(cached) = self.files.get(&path)
                    && cached.stamp == stamp
                    && cached.entry.provider_session_id == id
                {
                    return Ok(Some(cached.entry.clone()));
                }
                let Some(mut entry) =
                    index_transcript(file.try_clone()?, id, &mut timestamp, &mut skipped)?
                else {
                    self.files.remove(&path);
                    return Ok(None);
                };
                entry.transcript_path = path.clone();
                // An actively written transcript may change while we scan it. Return the
                // observed summary, but only reuse complete, unchanged scans next time.
                if reuse_cache
                    && self.files.len() < 4096
                    && TranscriptStamp::read(&file)? == stamp
                    && recheck_transcript(&root, &candidate, &path, &file, &mut skipped)?
                {
                    self.files.insert(
                        path,
                        CachedProjectEntry {
                            stamp,
                            entry: entry.clone(),
                        },
                    );
                }
                Ok(Some(entry))
            })();
            match indexed {
                Ok(Some(entry)) if scope.contains(Path::new(&entry.cwd)) => {
                    match entries.get(&entry.provider_session_id) {
                        Some(previous) if previous.updated_at >= entry.updated_at => {}
                        _ => {
                            entries.insert(entry.provider_session_id.clone(), entry);
                        }
                    }
                }
                Ok(_) => {}
                Err(error) if missing(&error) => {}
                Err(_) => skipped.unreadable_files += 1,
            }
        }
        if selected.is_none() {
            self.files.retain(|path, _| visited.contains(path));
        }
        skipped.report();
        let mut entries: Vec<_> = entries.into_values().collect();
        sort_entries(&mut entries);
        Ok(ProjectCatalog {
            project_root,
            entries,
        })
    }

    pub(crate) fn detail(
        &mut self,
        root: Option<&Path>,
        cwd: &str,
        workspace_root: Option<&str>,
        id: &str,
        start_event_index: Option<i64>,
        limit: Option<i64>,
    ) -> Result<SessionDetail, &'static str> {
        let entry = self
            .read_with_cache(root, cwd, workspace_root, Some(id), true)?
            .entries
            .into_iter()
            .next()
            .ok_or(SESSION_NOT_FOUND)?;
        let root =
            fs::canonicalize(root.ok_or(SESSION_NOT_FOUND)?).map_err(|_| SESSION_NOT_FOUND)?;
        let mut skipped = Skipped::default();
        let (file, path) = open_transcript(&root, &entry.transcript_path, &mut skipped)
            .map_err(|_| SESSION_NOT_FOUND)?
            .ok_or(SESSION_NOT_FOUND)?;
        #[cfg(windows)]
        if !matches_windows_file(&path, &file).map_err(|_| SESSION_NOT_FOUND)? {
            return Err("Provider session changed while reading its transcript");
        }
        let before = file.metadata().map_err(|_| SESSION_NOT_FOUND)?;
        let length = before.len();
        let dates = Connection::open_in_memory()
            .map_err(|_| "Could not initialize catalog timestamp parsing")?;
        let mut timestamp = dates
            .prepare(TIMESTAMP_SQL)
            .map_err(|_| "Could not initialize catalog timestamp parsing")?;
        let start =
            start_event_index.map(|start| usize::try_from(start.max(1)).unwrap_or(usize::MAX));
        let limit = limit
            .unwrap_or(DEFAULT_EVENT_PAGE_LIMIT)
            .clamp(1, MAX_EVENT_PAGE_LIMIT) as usize;
        let result = preview_page(
            BufReader::new((&file).take(length)),
            Path::new(&entry.cwd),
            start,
            limit,
            &mut timestamp,
            &mut skipped,
        )
        .map_err(|_| "Could not read the provider session transcript")?
        .ok_or(SESSION_NOT_FOUND)?;
        let after = file.metadata().map_err(|_| SESSION_NOT_FOUND)?;
        if after.len() < length
            || (after.len() == length && before.modified().ok() != after.modified().ok())
            || !recheck_transcript(&root, &entry.transcript_path, &path, &file, &mut skipped)
                .map_err(|_| SESSION_NOT_FOUND)?
        {
            return Err("Provider session changed while reading its transcript");
        }
        #[cfg(windows)]
        if !matches_windows_file(&path, &file).map_err(|_| SESSION_NOT_FOUND)? {
            return Err("Provider session changed while reading its transcript");
        }
        skipped.report();
        Ok(result)
    }
}

fn project_candidates(
    root: &Path,
    cwd: &str,
    workspace_root: Option<&str>,
    scope: &ProjectScope,
    selected: Option<&str>,
    skipped: &mut Skipped,
) -> io::Result<Vec<PathBuf>> {
    let mut prefixes: Vec<_> = scope
        .roots()
        .iter()
        .flat_map(|root| [Some(display_path(root)), system_path_alias(root)])
        .flatten()
        .map(|root| encode(&root))
        .collect();
    prefixes.push(encode(&absolute(Path::new(cwd))?));
    if let Some(root) = workspace_root
        .map(Path::new)
        .filter(|root| scope.contains(root))
    {
        prefixes.push(encode(&absolute(root)?));
    }
    let mut candidates = BTreeSet::new();
    let mut visited = BTreeSet::new();
    for bucket in fs::read_dir(root)? {
        let bucket = bucket?;
        let name = bucket.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !prefixes.iter().any(|prefix| {
            name == prefix
                || name
                    .strip_prefix(prefix)
                    .is_some_and(|suffix| suffix.starts_with('-'))
        }) {
            continue;
        }
        let Some(directory) = contained(root, &bucket.path(), skipped)? else {
            continue;
        };
        if !directory.is_dir() || !visited.insert(directory.clone()) {
            continue;
        }
        if let Some(id) = selected {
            candidates.insert(directory.join(format!("{id}.jsonl")));
            continue;
        }
        for file in fs::read_dir(directory)? {
            let file = file?;
            let path = file.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "jsonl")
                && path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .is_some_and(valid_id)
            {
                candidates.insert(path);
            }
        }
    }
    Ok(candidates.into_iter().collect())
}

fn sort_entries(entries: &mut [CatalogEntry]) {
    entries.sort_unstable_by(|left, right| {
        right
            .updated_at
            .cmp(&left.updated_at)
            .then_with(|| left.title.cmp(&right.title))
            .then_with(|| left.provider_session_id.cmp(&right.provider_session_id))
    });
}

fn catalog_paths(
    root: Option<&Path>,
    cwd: &str,
) -> Result<Option<(PathBuf, PathBuf, PathBuf)>, &'static str> {
    let Some(root) = root else {
        return Err("Claude Code configuration directory is unavailable");
    };
    let cwd =
        absolute(Path::new(cwd)).map_err(|_| "Could not resolve the catalog working directory")?;
    let workspace = match fs::canonicalize(&cwd) {
        Ok(path) if path.is_dir() => path,
        Ok(_) => return Ok(None),
        Err(error) if missing(&error) => return Ok(None),
        Err(_) => return Err("Could not resolve the catalog working directory"),
    };
    let root = match fs::canonicalize(root) {
        Ok(path) => path,
        Err(error) if missing(&error) => return Ok(None),
        Err(_) => return Err("Could not resolve the Claude Code projects directory"),
    };
    Ok(Some((root, cwd, workspace)))
}

const TIMESTAMP_SQL: &str = "SELECT ROUND(unixepoch(?1, 'subsec') * 1000)";

fn project_names(cwd: &Path, workspace: &Path) -> Vec<String> {
    let mut names: Vec<_> = system_path_alias(workspace)
        .map(|path| encode(&path))
        .into_iter()
        .collect();
    names.extend([encode(cwd), encode(&display_path(workspace))]);
    names
}

pub(crate) fn system_path_alias(path: &Path) -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        let relative = path.strip_prefix("/private").ok()?;
        if ["var", "tmp", "etc"]
            .iter()
            .any(|name| relative.starts_with(name))
        {
            return Some(Path::new("/").join(relative));
        }
    }
    None
}

/// A new Claude process can name a transcript before creating it. Require
/// absence at every known project alias, including the reported main path.
pub(crate) fn unwritten_claude_session(root: &Path, cwd: &Path, id: &str, reported: &Path) -> bool {
    reported.file_stem().is_some_and(|stem| stem == id)
        && reported.extension().is_some_and(|ext| ext == "jsonl")
        && reported.starts_with(root)
        && reported
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        && claude_session_absent(root, cwd, id)
}
pub(crate) fn claude_session_absent(root: &Path, cwd: &Path, id: &str) -> bool {
    let Ok(workspace) = cwd.canonicalize() else {
        return false;
    };
    if !valid_id(id) || !root.is_absolute() {
        return false;
    }
    let paths = project_names(cwd, &workspace)
        .into_iter()
        .map(|name| root.join(name).join(format!("{id}.jsonl")))
        .collect::<Vec<_>>();
    paths.iter().all(|p| {
        p.symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    })
}

/// Verify a failed Fork source against its actual project and conversation ID.
pub(crate) fn verify_fork_history(root: Option<&Path>, cwd: &Path, id: &str) -> anyhow::Result<()> {
    use matou_native_core::fork_source::ForkDisabledReason::{HistoryMissing, HistoryUnverified};

    if !valid_id(id) {
        return Err(HistoryUnverified.into());
    }
    let root = root.ok_or(HistoryMissing)?;
    let root = root.canonicalize().map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => HistoryMissing,
        _ => HistoryUnverified,
    })?;
    let canonical_cwd = cwd.canonicalize().map_err(|_| HistoryUnverified)?;
    for project in project_names(cwd, &canonical_cwd).into_iter().rev() {
        let candidate = root.join(project).join(format!("{id}.jsonl"));
        let mut skipped = Skipped::default();
        let Some((file, _)) =
            open_transcript(&root, &candidate, &mut skipped).map_err(|_| HistoryMissing)?
        else {
            continue;
        };
        let length = file.metadata().map_err(|_| HistoryMissing)?.len();
        let mut reader = BufReader::new(file.take(length));
        let mut line = Vec::new();
        let mut origin = None;
        let (mut user, mut assistant) = (false, false);
        let mut last_session_matches = false;
        while let Some(row) =
            read_row(&mut reader, &mut line, &mut skipped, false).map_err(|_| HistoryMissing)?
        {
            if matches!(row["type"].as_str(), Some("user" | "assistant")) {
                if let Some(observed) = row["sessionId"].as_str() {
                    // A Fork transcript can contain the copied prefix of an ancestor.
                    last_session_matches = observed == id;
                }
                if row["sessionId"] == id {
                    user |= row["type"] == "user";
                    assistant |= row["type"] == "assistant";
                }
            }
            observe_workspace_origin(&mut origin, &row);
        }
        return if user
            && assistant
            && last_session_matches
            && origin
                .as_deref()
                .is_some_and(|origin| matches_workspace(origin, &canonical_cwd).unwrap_or(false))
        {
            Ok(())
        } else {
            Err(HistoryUnverified.into())
        };
    }
    Err(HistoryMissing.into())
}

pub(crate) fn resume_transcript(root: &Path, cwd: &Path, id: &str) -> Option<PathBuf> {
    resume_file(root, cwd, id).map(|(_, path)| path)
}

pub(crate) fn resume_file(root: &Path, cwd: &Path, id: &str) -> Option<(File, PathBuf)> {
    if !valid_id(id) {
        return None;
    }
    let root = root.canonicalize().ok()?;
    let canonical_cwd = cwd.canonicalize().ok()?;
    project_names(cwd, &canonical_cwd)
        .into_iter()
        .rev()
        .find_map(|project| {
            let candidate = root.join(project).join(format!("{id}.jsonl"));
            let (file, _) = open_transcript(&root, &candidate, &mut Skipped::default())
                .ok()
                .flatten()?;
            Some((file, candidate))
        })
}

pub(crate) struct VerifiedClaudeContinuation {
    pub target_id: String,
    pub transcript_path: PathBuf,
}

const CONTINUATION_INITIAL_WINDOW: u64 = 256 * 1024;
const CONTINUATION_LIVE_WINDOW: u64 = 512 * 1024;
const CONTINUATION_RESTORE_WINDOW: u64 = 2 * 1024 * 1024;
const CONTINUATION_MAX_HOPS: usize = 8;

pub(crate) fn verify_claude_continuation(
    root: &Path,
    cwd: &Path,
    from_id: &str,
    to_id: &str,
    current_transcript: Option<&Path>,
) -> Option<VerifiedClaudeContinuation> {
    if !valid_id(to_id) || from_id == to_id {
        return None;
    }
    claude_continuation_chain(
        root,
        cwd,
        from_id,
        current_transcript,
        CONTINUATION_LIVE_WINDOW,
    )
    .filter(|verified| verified.target_id == to_id)
}

pub(crate) fn resolve_claude_continuation(
    root: &Path,
    cwd: &Path,
    from_id: &str,
) -> Option<VerifiedClaudeContinuation> {
    claude_continuation_chain(root, cwd, from_id, None, CONTINUATION_RESTORE_WINDOW)
}

fn claude_continuation_chain(
    root: &Path,
    cwd: &Path,
    from_id: &str,
    current_transcript: Option<&Path>,
    max_window: u64,
) -> Option<VerifiedClaudeContinuation> {
    if !valid_id(from_id) {
        return None;
    }
    let root = root.canonicalize().ok()?;
    let open_main = |path: &Path, id: &str| {
        let name = format!("{id}.jsonl");
        if path.file_name()? != std::ffi::OsStr::new(&name)
            || path
                .components()
                .any(|part| part.as_os_str() == "subagents")
        {
            return None;
        }
        let (file, canonical) = open_transcript(&root, path, &mut Skipped::default())
            .ok()
            .flatten()?;
        if canonical.file_name()? != std::ffi::OsStr::new(&name)
            || canonical
                .strip_prefix(&root)
                .ok()?
                .components()
                .any(|part| part.as_os_str() == "subagents")
        {
            return None;
        }
        Some((file, canonical))
    };
    let find_main = |id: &str| open_main(&resume_transcript(&root, cwd, id)?, id);
    let (mut file, mut path) = current_transcript
        .and_then(|path| open_main(path, from_id))
        .or_else(|| find_main(from_id))?;
    let mut id = from_id.to_owned();
    let mut visited = HashSet::from([id.clone()]);
    for hop in 0..=CONTINUATION_MAX_HOPS {
        let length = file.metadata().ok()?.len();
        let next =
            continuation_in_tail(&mut file, length, &id, CONTINUATION_INITIAL_WINDOW).ok()?;
        let next = if next.is_none() && length > CONTINUATION_INITIAL_WINDOW {
            continuation_in_tail(&mut file, length, &id, max_window).ok()?
        } else {
            next
        };
        let Some(next) = next else {
            return (hop > 0).then_some(VerifiedClaudeContinuation {
                target_id: id,
                transcript_path: path,
            });
        };
        if hop == CONTINUATION_MAX_HOPS || !visited.insert(next.clone()) {
            return None;
        }
        (file, path) = find_main(&next)?;
        id = next;
    }
    None
}

fn continuation_in_tail(
    file: &mut File,
    length: u64,
    id: &str,
    window: u64,
) -> Result<Option<String>, ()> {
    let offset = length.saturating_sub(window);
    // Keep the first row when the window starts at the beginning of a line.
    let starts_on_boundary = if offset > 0 {
        file.seek(SeekFrom::Start(offset - 1)).map_err(|_| ())?;
        let mut previous = [0];
        file.read_exact(&mut previous).map_err(|_| ())?;
        previous[0] == b'\n'
    } else {
        file.seek(SeekFrom::Start(0)).map_err(|_| ())?;
        true
    };
    let mut bytes = Vec::new();
    file.take(length - offset)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    let tail = if starts_on_boundary {
        &bytes[..]
    } else if let Some(first_newline) = bytes.iter().position(|&byte| byte == b'\n') {
        &bytes[first_newline + 1..]
    } else {
        return Ok(None);
    };
    let mut has_later_dialogue = false;
    for row in tail
        .rsplit(|&byte| byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
    {
        match row["type"].as_str() {
            Some("user" | "assistant") => has_later_dialogue = true,
            Some("continued-in") => {
                return row["continuedInSessionId"]
                    .as_str()
                    .filter(|next| {
                        !has_later_dialogue
                            && row["sessionId"] == id
                            && *next != id
                            && valid_id(next)
                    })
                    .map(|next| Some(next.to_owned()))
                    .ok_or(());
            }
            _ => {}
        }
    }
    Ok(None)
}

pub(crate) fn detail(
    root: Option<&Path>,
    cwd: &str,
    id: &str,
    start_event_index: Option<i64>,
    limit: Option<i64>,
) -> Result<SessionDetail, &'static str> {
    if !valid_id(id) {
        return Err("Invalid provider session ID");
    }
    let (root, cwd, workspace) = catalog_paths(root, cwd)?.ok_or(SESSION_NOT_FOUND)?;
    let mut skipped = Skipped::default();
    let start = start_event_index.map(|start| usize::try_from(start.max(1)).unwrap_or(usize::MAX));
    let limit = limit
        .unwrap_or(DEFAULT_EVENT_PAGE_LIMIT)
        .clamp(1, MAX_EVENT_PAGE_LIMIT) as usize;
    let result = transcript_in_projects(
        &root,
        &cwd,
        &workspace,
        id,
        &mut skipped,
        |reader, dates, skipped| {
            preview_page(reader, &workspace, start, limit, dates, skipped).map(|page| {
                page.map(|page| {
                    let has_events = !page.events.is_empty();
                    (page, has_events)
                })
            })
        },
    );
    skipped.report();
    result
}

fn transcript_in_projects<T>(
    root: &Path,
    cwd: &Path,
    workspace: &Path,
    id: &str,
    skipped: &mut Skipped,
    mut read: impl FnMut(
        BufReader<io::Take<&File>>,
        &mut Statement<'_>,
        &mut Skipped,
    ) -> io::Result<Option<(T, bool)>>,
) -> Result<T, &'static str> {
    const READ_ERROR: &str = "Could not read the provider session transcript";
    const CHANGED_ERROR: &str = "Provider session transcript changed while it was being read";
    let names = project_names(cwd, workspace);
    let dates = Connection::open_in_memory()
        .map_err(|_| "Could not initialize catalog timestamp parsing")?;
    let mut timestamp = dates
        .prepare(TIMESTAMP_SQL)
        .map_err(|_| "Could not initialize catalog timestamp parsing")?;
    let mut visited = BTreeSet::new();
    let mut found = None;
    // Prefer the canonical bucket, which replaces the alias in the list.
    for name in names.into_iter().rev() {
        let project = root.join(name);
        let Some(directory) = contained(root, &project, skipped).map_err(|_| READ_ERROR)? else {
            continue;
        };
        if !directory.is_dir() || !visited.insert(directory.clone()) {
            continue;
        }
        let candidate = project.join(format!("{id}.jsonl"));
        let Some((file, path)) =
            open_transcript(root, &candidate, skipped).map_err(|_| READ_ERROR)?
        else {
            continue;
        };
        #[cfg(windows)]
        if !matches_windows_file(&path, &file).map_err(|_| READ_ERROR)? {
            return Err(CHANGED_ERROR);
        }
        let before = file.metadata().map_err(|_| READ_ERROR)?;
        let reader = BufReader::new((&file).take(before.len()));
        let page = read(reader, &mut timestamp, skipped).map_err(|_| READ_ERROR)?;
        let after = file.metadata().map_err(|_| READ_ERROR)?;
        if before.len() != after.len()
            || before.modified().ok() != after.modified().ok()
            || !recheck_transcript(root, &candidate, &path, &file, skipped)
                .map_err(|_| READ_ERROR)?
        {
            return Err(CHANGED_ERROR);
        }
        #[cfg(windows)]
        if !matches_windows_file(&path, &file).map_err(|_| READ_ERROR)? {
            return Err(CHANGED_ERROR);
        }
        if let Some((detail, has_events)) = page {
            if has_events {
                return Ok(detail);
            }
            found = Some(detail);
        }
    }
    found.ok_or(SESSION_NOT_FOUND)
}

pub(crate) struct ConversationSearchLine {
    pub line: HistoryLine,
    pub event_index: Option<i64>,
}

/// Read the visible conversation from the same project-bound transcript as the catalog.
pub(crate) fn search_lines(
    root: Option<&Path>,
    cwd: &str,
    id: &str,
) -> Result<Vec<ConversationSearchLine>, &'static str> {
    if !valid_id(id) {
        return Err("Invalid provider session ID");
    }
    let (root, cwd, workspace) = catalog_paths(root, cwd)?.ok_or(SESSION_NOT_FOUND)?;
    let mut skipped = Skipped::default();
    let result = transcript_in_projects(
        &root,
        &cwd,
        &workspace,
        id,
        &mut skipped,
        |reader, _, skipped| read_search_lines(reader, &workspace, skipped),
    );
    skipped.report();
    result
}

fn read_search_lines(
    mut reader: impl BufRead,
    workspace: &Path,
    skipped: &mut Skipped,
) -> io::Result<Option<(Vec<ConversationSearchLine>, bool)>> {
    let mut origin = None;
    let mut raw = Vec::new();
    let mut lines = Vec::new();
    let mut event_index = 0;
    while let Some(row) = read_row(&mut reader, &mut raw, skipped, false)? {
        observe_workspace_origin(&mut origin, &row);
        let Some(event) = preview_event(&row) else {
            continue;
        };
        event_index += 1;
        let source = match row["type"].as_str() {
            Some("user") => HistoryTextSource::User,
            Some("assistant") => HistoryTextSource::Assistant,
            _ => continue,
        };
        if [
            "isMeta",
            "isCompactSummary",
            "isSidechain",
            "is_sidechain",
            "isApiErrorMessage",
        ]
        .into_iter()
        .any(|flag| row[flag] == true)
        {
            continue;
        }
        let content = &row["message"]["content"];
        let blocks = content.as_str().into_iter().chain(
            content
                .as_array()
                .into_iter()
                .flatten()
                .filter(|block| block["type"] == "text")
                .filter_map(|block| block["text"].as_str()),
        );
        for block in blocks {
            if matches!(source, HistoryTextSource::User)
                && trim_preview(block).starts_with("<tool_use_error>")
            {
                continue;
            }
            let HistoryText::Plain(text) = history_text(block, source) else {
                continue;
            };
            for text in text.lines().filter(|line| !trim_preview(line).is_empty()) {
                let sequence = lines.len() as u64 + 1;
                lines.push(ConversationSearchLine {
                    line: HistoryLine {
                        sequence,
                        cursor: HistoryCursor {
                            sequence,
                            line_index: 0,
                        },
                        text: text.to_owned(),
                    },
                    event_index: matches!(event.kind, "user" | "assistant").then_some(event_index),
                });
            }
        }
    }
    match origin {
        Some(origin) if matches_workspace(&origin, workspace)? => {
            let has_lines = !lines.is_empty();
            Ok(Some((lines, has_lines)))
        }
        None if lines.is_empty() => Ok(Some((lines, false))),
        _ => Ok(None),
    }
}

pub(crate) fn recent_replies(
    root: Option<&Path>,
    cwd: &str,
    id: &str,
) -> Result<RecentReplies, &'static str> {
    if !valid_id(id) {
        return Err("Invalid provider session ID");
    }
    let (root, cwd, workspace) = catalog_paths(root, cwd)?.ok_or(SESSION_NOT_FOUND)?;
    let mut skipped = Skipped::default();
    let dates = Connection::open_in_memory()
        .map_err(|_| "Could not initialize catalog timestamp parsing")?;
    let mut updated_label = dates
        .prepare(
            "SELECT printf('%d/%d %s', strftime('%m', ?1 / 1000., 'unixepoch', 'localtime'),
            strftime('%d', ?1 / 1000., 'unixepoch', 'localtime'),
            strftime('%H:%M', ?1 / 1000., 'unixepoch', 'localtime'))",
        )
        .map_err(|_| "Could not initialize catalog timestamp parsing")?;
    let result = transcript_in_projects(
        &root,
        &cwd,
        &workspace,
        id,
        &mut skipped,
        |reader, dates, skipped| {
            recent_replies_from_transcript(reader, &workspace, dates, &mut updated_label, skipped)
        },
    );
    skipped.report();
    result
}

fn recent_replies_from_transcript(
    mut reader: impl BufRead,
    workspace: &Path,
    dates: &mut Statement<'_>,
    updated_label: &mut Statement<'_>,
    skipped: &mut Skipped,
) -> io::Result<Option<(RecentReplies, bool)>> {
    let mut effective_origin = None;
    let mut updated_at = 0;
    let mut title = TranscriptTitle::default();
    let mut line = Vec::new();
    let mut total = 0;
    let mut dialogue = VecDeque::with_capacity(MAX_RECENT_REPLIES);
    let mut fallback = VecDeque::with_capacity(MAX_RECENT_REPLIES);
    while let Some(row) = read_row(&mut reader, &mut line, skipped, false)? {
        observe_workspace_origin(&mut effective_origin, &row);
        let event = preview_event(&row);
        title.observe(
            &row,
            event.as_ref().is_some_and(|event| event.kind == "user"),
        );
        updated_at = updated_at.max(update_millis(&row["timestamp"], dates).unwrap_or(0));
        let Some(event) = event else { continue };
        total += 1;
        let date = row.get("timestamp").cloned();
        if matches!(event.kind, "user" | "assistant") {
            push_recent(&mut dialogue, total, &event, date.clone(), event.kind);
        }
        push_recent(&mut fallback, total, &event, date, "other");
    }
    let Some(cwd) = effective_origin else {
        return Ok(None);
    };
    if !matches_workspace(&cwd, workspace)? {
        return Ok(None);
    }
    let first = total.saturating_sub(DEFAULT_EVENT_PAGE_LIMIT as usize);
    dialogue.retain(|(index, _)| *index > first);
    fallback.retain(|(index, _)| *index > first);
    let rows = if dialogue.is_empty() {
        fallback
    } else {
        dialogue
    };
    let events = rows
        .into_iter()
        .map(|(_, mut reply)| {
            reply.timestamp = reply
                .timestamp
                .take()
                .and_then(|date| preview_timestamp(date, dates));
            reply
        })
        .collect();
    let updated_label = (updated_at > 0)
        .then(|| {
            updated_label
                .query_row([updated_at], |row| row.get::<_, String>(0))
                .ok()
        })
        .flatten();
    let title = title
        .into_title()
        .map(|title| sanitize_reply("user", &title))
        .filter(|title| !title.is_empty());
    Ok(Some((
        RecentReplies {
            title,
            cwd,
            updated_label,
            events,
        },
        total > 0,
    )))
}

fn push_recent(
    recent: &mut VecDeque<(usize, RecentReply)>,
    index: usize,
    event: &PreviewEvent,
    timestamp: Option<Value>,
    filter_kind: &str,
) {
    let text = format_reply(&sanitize_reply(filter_kind, &event.text));
    if text.is_empty() {
        return;
    }
    if recent.len() == MAX_RECENT_REPLIES {
        recent.pop_front();
    }
    recent.push_back((
        index,
        RecentReply {
            kind: event.kind.into(),
            role: event.role.map(str::to_owned),
            timestamp,
            text,
            tool_name: event.tool_name.clone(),
        },
    ));
}

pub fn deferred_summary_text(text: &str) -> String {
    format_reply(&sanitize_reply("other", text))
}

fn preview_page(
    mut reader: impl BufRead,
    workspace: &Path,
    start: Option<usize>,
    limit: usize,
    timestamp: &mut Statement<'_>,
    skipped: &mut Skipped,
) -> io::Result<Option<SessionDetail>> {
    let mut effective_origin = None;
    let mut line = Vec::new();
    let mut total = 0;
    let mut visible_total = 0;
    let mut events = VecDeque::with_capacity(limit);
    let mut last_before_start = None;
    let mut compact_boundary = None;
    while let Some(mut row) = read_row(&mut reader, &mut line, skipped, false)? {
        observe_workspace_origin(&mut effective_origin, &row);
        if start.is_none() && row["type"] == "system" && row["subtype"] == "compact_boundary" {
            compact_boundary = row
                .get("timestamp")
                .cloned()
                .map(|timestamp| (total, timestamp));
        }
        let content = &row["message"]["content"];
        if row["type"] == "api-request-blob"
            || !preview_fragments(content).any(|fragment| fragment.has_text())
        {
            continue;
        }
        total += 1;
        let is_compact_summary = row["isCompactSummary"] == true;
        let visible_index = if is_visible_claude_history_message(&row["message"], is_compact_summary) {
            visible_total += 1;
            Some(visible_total)
        } else {
            None
        };
        // Count all eligible events, but only format tool payloads once we know
        // the final page. Serializing the discarded payloads can dominate a read.
        let mut keep = || PageEvent {
            index: total,
            visible_index,
            message: row["message"].take(),
            timestamp: row.get_mut("timestamp").map(Value::take),
            is_compact_summary,
        };
        if let Some(start) = start {
            if total < start {
                last_before_start = Some(keep());
                continue;
            }
            if events.len() == limit {
                continue;
            }
            last_before_start = None;
        } else if events.len() == limit {
            events.pop_front();
        }
        events.push_back(keep());
    }
    // A file without an origin can only return an empty page.
    match effective_origin {
        Some(origin) if matches_workspace(&origin, workspace)? => {}
        None if total == 0 => {}
        _ => return Ok(None),
    }
    if let Some(last) = last_before_start {
        events.push_back(last);
    }
    let mut events: Vec<_> = events
        .into_iter()
        .filter_map(|row| {
            let mut event = preview_message(&row.message)?;
            event.index = row.index;
            event.visible_index = row.visible_index.filter(|&v| v != row.index);
            event.timestamp = row
                .timestamp
                .and_then(|date| preview_timestamp(date, timestamp));
            event.is_compact_summary = row.is_compact_summary;
            Some(event)
        })
        .collect();
    let start_event_index = events.first().map_or(0, |event| event.index);
    let end_event_index = events.last().map_or(0, |event| event.index + 1);
    // The latest window carries its compaction marker alongside the page.
    // It does not consume a transcript index or a slot in the message window.
    if total > 0
        && let Some((index, timestamp_value)) = compact_boundary
        && let Some(time) = preview_timestamp(timestamp_value, timestamp)
    {
        events.push(PreviewEvent {
            index: index.max(1),
            visible_index: None,
            kind: "system",
            role: None,
            timestamp: Some(time),
            text: "compact_boundary".into(),
            tool_name: None,
            is_compact_summary: false,
            matched: false,
        });
    }
    Ok(Some(SessionDetail {
        events,
        page: EventPage {
            start_event_index,
            end_event_index,
            total,
            visible_total: (visible_total != total).then_some(visible_total),
            has_earlier: start_event_index > 1,
            has_later: end_event_index > 0 && end_event_index <= total,
        },
    }))
}

struct PageEvent {
    index: usize,
    visible_index: Option<usize>,
    message: Value,
    timestamp: Option<Value>,
    is_compact_summary: bool,
}

fn is_visible_claude_history_message(message: &Value, is_compact_summary: bool) -> bool {
    let role = match message["role"].as_str() {
        Some("user") => Some("user"),
        Some("assistant") => Some("assistant"),
        _ => None,
    };
    let content = &message["content"];
    let mut has_tool = false;
    let mut single_text: Option<&str> = None;
    let mut joined_text: Option<String> = None;
    for fragment in preview_fragments(content) {
        let part: &str = match fragment {
            PreviewFragment::Text(text) => text,
            PreviewFragment::ToolUse(..) => return true,
            PreviewFragment::ToolResult(Some(Value::String(text))) => {
                has_tool = true;
                text.as_str()
            }
            PreviewFragment::ToolResult(Some(_)) => return true,
            PreviewFragment::ToolResult(None) => continue,
        };
        if part.is_empty() {
            continue;
        }
        if let Some(buf) = &mut joined_text {
            buf.push('\n');
            buf.push_str(part);
        } else if let Some(first) = single_text {
            let mut buf = String::with_capacity(first.len() + 1 + part.len());
            buf.push_str(first);
            buf.push('\n');
            buf.push_str(part);
            joined_text = Some(buf);
        } else {
            single_text = Some(part);
        }
    }
    let raw = match (&joined_text, single_text) {
        (Some(buf), _) => trim_preview(buf),
        (None, Some(first)) => trim_preview(first),
        (None, None) => return false,
    };
    if raw.is_empty() {
        return false;
    }
    let kind = if has_tool {
        "tool"
    } else {
        role.unwrap_or("system")
    };
    let source = match kind {
        _ if is_compact_summary => HistoryTextSource::CompactSummary,
        "user" => HistoryTextSource::User,
        "assistant" => HistoryTextSource::Assistant,
        _ => HistoryTextSource::Envelope,
    };
    !matches!(history_text(raw, source), HistoryText::Plain(s) if s.trim().is_empty())
}

enum PreviewFragment<'a> {
    Text(&'a str),
    ToolUse(&'a str, Option<&'a Value>),
    ToolResult(Option<&'a Value>),
}

impl PreviewFragment<'_> {
    fn has_text(&self) -> bool {
        match self {
            Self::Text(text) => !trim_preview(text).is_empty(),
            Self::ToolResult(Some(value)) => value
                .as_str()
                .is_none_or(|text| !trim_preview(text).is_empty()),
            Self::ToolUse(..) => true,
            Self::ToolResult(None) => false,
        }
    }
}

fn preview_fragments(content: &Value) -> impl Iterator<Item = PreviewFragment<'_>> {
    content
        .as_str()
        .map(PreviewFragment::Text)
        .into_iter()
        .chain(
            content
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|block| match block["type"].as_str()? {
                    "text" => block["text"].as_str().map(PreviewFragment::Text),
                    "tool_use" => Some(PreviewFragment::ToolUse(
                        block["name"].as_str()?,
                        block.get("input"),
                    )),
                    "tool_result" => Some(PreviewFragment::ToolResult(block.get("content"))),
                    _ => None,
                }),
        )
}

fn preview_event(row: &Value) -> Option<PreviewEvent> {
    if row["type"] == "api-request-blob" {
        return None;
    }
    preview_message(&row["message"])
}

fn preview_message(message: &Value) -> Option<PreviewEvent> {
    let role = match message["role"].as_str() {
        Some("user") => Some("user"),
        Some("assistant") => Some("assistant"),
        _ => None,
    };
    let content = &message["content"];
    let mut text = String::new();
    let mut tool_name = None;
    for fragment in preview_fragments(content) {
        let part: Cow<'_, str> = match fragment {
            PreviewFragment::Text(text) => text.into(),
            PreviewFragment::ToolUse(name, input) => {
                tool_name.get_or_insert(name);
                let input = input.map_or_else(|| "undefined".into(), Value::to_string);
                let name = name.trim_start_matches(is_preview_space);
                if name.is_empty() {
                    input.into()
                } else {
                    format!("{name} {input}").into()
                }
            }
            PreviewFragment::ToolResult(content) => {
                tool_name.get_or_insert("tool_result");
                match content {
                    Some(Value::String(content)) => content.as_str().into(),
                    Some(content) => content.to_string().into(),
                    None => continue,
                }
            }
        };
        if !part.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&part);
        }
    }
    let trimmed = trim_preview(&text);
    if trimmed.is_empty() {
        return None;
    }
    let kind = if tool_name.is_some() {
        "tool"
    } else {
        role.unwrap_or("system")
    };
    Some(PreviewEvent {
        index: 0,
        visible_index: None,
        kind,
        role,
        timestamp: None,
        text: if trimmed.len() == text.len() {
            text
        } else {
            trimmed.into()
        },
        tool_name: tool_name.filter(|name| !name.is_empty()).map(str::to_owned),
        is_compact_summary: false,
        matched: false,
    })
}

fn trim_preview(text: &str) -> &str {
    text.trim_matches(is_preview_space)
}

fn is_preview_space(c: char) -> bool {
    // JavaScript String.trim also removes BOM and leaves NEL intact.
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

/// Read appended rows in bounded slices. Retry a partial final row after it is
/// committed, and reset the projections if the provider replaces the file.
#[derive(Default)]
pub(crate) struct LiveTranscript {
    file: Option<File>,
    offset: u64,
    partial: Vec<u8>,
    oversized: bool,
    title: TranscriptTitle,
}

impl LiveTranscript {
    pub(crate) fn title(&self) -> Option<&str> {
        self.title.title()
    }

    pub(crate) fn poll(
        &mut self,
        root: &Path,
        candidate: &Path,
        id: &str,
        mut ingest: impl FnMut(Option<&Value>),
    ) -> io::Result<bool> {
        let root = root.canonicalize()?;
        let Some((mut file, path)) = open_transcript(&root, candidate, &mut Skipped::default())?
        else {
            return Ok(false);
        };
        if path.file_name() != candidate.file_name() {
            return Ok(false);
        }
        let metadata = file.metadata()?;
        let mut replaced = metadata.len() < self.offset;
        if let Some(previous) = &self.file {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let previous = previous.metadata()?;
                replaced |= (previous.dev(), previous.ino()) != (metadata.dev(), metadata.ino());
            }
            #[cfg(windows)]
            {
                replaced |= !matches_windows_file(&path, previous)?;
            }
        }
        if replaced {
            *self = Self::default();
            ingest(None);
        }
        const READ_BUDGET: u64 = 256 * 1024;
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        (&mut file).take(READ_BUDGET).read_to_end(&mut bytes)?;
        self.offset += bytes.len() as u64;
        self.file = Some(file);
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            self.oversized |= self.partial.len() as u64 + part.len() as u64 > MAX_LINE_BYTES;
            if !self.oversized {
                self.partial.extend_from_slice(part);
            }
            if !part.ends_with(b"\n") {
                continue;
            }
            self.ingest_line(id, &mut ingest);
            self.oversized = false;
            self.partial.clear();
        }
        let backlog = self.offset < metadata.len();
        // A transcript may end in a complete JSON value without a final newline.
        // Keep an incomplete value buffered until Claude appends the rest.
        if !backlog && !self.partial.is_empty() && self.ingest_line(id, &mut ingest) {
            self.partial.clear();
        }
        Ok(backlog)
    }

    fn ingest_line(&mut self, id: &str, ingest: &mut impl FnMut(Option<&Value>)) -> bool {
        if self.oversized {
            return false;
        }
        let Ok(row) = serde_json::from_slice::<Value>(&self.partial) else {
            return false;
        };
        if row.is_object()
            && row["sessionId"]
                .as_str()
                .is_none_or(|session| session == id)
        {
            let message = &row["message"];
            let (has_text, tool) = message_content(&message["content"]);
            let user = row["type"] == "user" && message["role"] == "user" && has_text && !tool;
            self.title.observe(&row, user);
            ingest(Some(&row));
        }
        true
    }
}

fn open_transcript(
    root: &Path,
    candidate: &Path,
    skipped: &mut Skipped,
) -> io::Result<Option<(File, PathBuf)>> {
    let Some(path) = contained(root, candidate, skipped)? else {
        return Ok(None);
    };
    if !fs::metadata(&path)?.is_file() {
        return Ok(None);
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(&path)?;
    Ok(recheck_transcript(root, candidate, &path, &file, skipped)?.then_some((file, path)))
}

fn recheck_transcript(
    root: &Path,
    candidate: &Path,
    path: &Path,
    file: &File,
    skipped: &mut Skipped,
) -> io::Result<bool> {
    // Do not read after the candidate has been replaced or redirected.
    if contained(root, candidate, skipped)?.as_deref() != Some(path) || !file.metadata()?.is_file()
    {
        skipped.unreadable_files += 1;
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file.metadata()?;
        let checked = fs::metadata(path)?;
        if (opened.dev(), opened.ino()) != (checked.dev(), checked.ino()) {
            skipped.outside_root += 1;
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(windows)]
fn matches_windows_file(path: &Path, opened: &File) -> io::Result<bool> {
    use std::{ffi::c_void, mem::size_of, os::windows::io::AsRawHandle};

    #[derive(Default, PartialEq, Eq)]
    #[repr(C)]
    struct FileIdInfo {
        volume_serial_number: u64,
        file_id: [u8; 16],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            handle: *mut c_void,
            class: i32,
            info: *mut FileIdInfo,
            size: u32,
        ) -> i32;
    }

    fn file_id(file: &File) -> io::Result<FileIdInfo> {
        const FILE_ID_INFO: i32 = 18;
        let mut info = FileIdInfo::default();
        // The handle is live and info has the layout and size of FILE_ID_INFO.
        let status = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FILE_ID_INFO,
                &mut info,
                size_of::<FileIdInfo>() as u32,
            )
        };
        if status == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(info)
        }
    }

    Ok(file_id(opened)? == file_id(&File::open(path)?)?)
}

fn contained(root: &Path, path: &Path, skipped: &mut Skipped) -> io::Result<Option<PathBuf>> {
    match fs::canonicalize(path) {
        Ok(path) if path.starts_with(root) => Ok(Some(path)),
        Ok(_) => {
            skipped.outside_root += 1;
            Ok(None)
        }
        Err(error) if missing(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

fn missing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn absolute(path: &Path) -> io::Result<PathBuf> {
    let mut resolved = PathBuf::new();
    // Normalize dot components before realpath, as path.resolve does.
    for component in std::path::absolute(path)?.components() {
        if component == Component::ParentDir {
            resolved.pop();
        } else {
            resolved.push(component);
        }
    }
    Ok(resolved)
}

#[cfg(windows)]
fn display_path(path: &Path) -> PathBuf {
    // realpath emits ordinary drive and UNC paths for the project encoder.
    let path = path.to_string_lossy();
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else {
        PathBuf::from(path.strip_prefix(r"\\?\").unwrap_or(&path))
    }
}

#[cfg(not(windows))]
fn display_path(path: &Path) -> PathBuf {
    path.to_owned()
}

fn encode(absolute: &Path) -> String {
    absolute
        .to_string_lossy()
        .encode_utf16()
        .map(|unit| match unit {
            48..=57 | 65..=90 | 97..=122 => char::from(unit as u8),
            _ => '-',
        })
        .collect()
}

fn valid_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (1..=160).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(byte))
}

fn read_row(
    reader: &mut impl BufRead,
    line: &mut Vec<u8>,
    skipped: &mut Skipped,
    count_line_ending: bool,
) -> io::Result<Option<Value>> {
    loop {
        line.clear();
        if reader
            .by_ref()
            .take(MAX_LINE_BYTES + if count_line_ending { 1 } else { 3 })
            .read_until(b'\n', line)?
            == 0
        {
            return Ok(None);
        }
        let mut size = line.len();
        if !count_line_ending && line.ends_with(b"\n") {
            size -= if line.ends_with(b"\r\n") { 2 } else { 1 };
        }
        if size as u64 > MAX_LINE_BYTES {
            skipped.oversized_lines += 1;
            if !line.ends_with(b"\n") {
                reader.skip_until(b'\n')?;
            }
            continue;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<Value>(line) {
            Ok(row) if !count_line_ending && !row.is_object() => skipped.malformed_lines += 1,
            Ok(row) => return Ok(Some(row)),
            Err(_) => skipped.malformed_lines += 1,
        }
    }
}

fn observe_workspace_origin(effective_origin: &mut Option<String>, row: &Value) {
    // The first cwd establishes the origin. Only session-level migrations can update it.
    let migrated = match row["type"].as_str() {
        Some("relocated") => nonempty(&row["relocatedCwd"]),
        Some("worktree-state") => nonempty(&row["worktreeSession"]["worktreePath"]),
        _ => None,
    };
    if let Some(path) = migrated {
        *effective_origin = Some(path.to_owned());
    } else if effective_origin.is_none() {
        *effective_origin = nonempty(&row["cwd"]).map(str::to_owned);
    }
}

fn matches_workspace(origin: &str, workspace: &Path) -> io::Result<bool> {
    let origin = absolute(Path::new(origin))?;
    Ok(fs::canonicalize(&origin).unwrap_or(origin) == workspace)
}

fn parse_date(date: &Value, timestamp: &mut Statement<'_>) -> Option<i64> {
    timestamp
        .query_row([date.as_str()?], |row| row.get::<_, Option<f64>>(0))
        .ok()
        .flatten()
        .map(|millis| millis as i64)
}

fn preview_timestamp(date: Value, timestamp: &mut Statement<'_>) -> Option<Value> {
    if date.is_number() {
        Some(date)
    } else {
        parse_date(&date, timestamp).map(Value::from)
    }
}

fn index_transcript(
    file: File,
    id: &str,
    timestamp: &mut Statement<'_>,
    skipped: &mut Skipped,
) -> io::Result<Option<CatalogEntry>> {
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut effective_origin = None;
    let mut title = TranscriptTitle::default();
    let mut entry = CatalogEntry {
        provider_session_id: id.to_owned(),
        cwd: String::new(),
        transcript_path: PathBuf::new(),
        title: String::new(),
        updated_at: 0,
        model: None,
        launch_model: None,
        permission_mode: "default".into(),
        message_count: 0,
        loaded_by: None,
    };
    while let Some(row) = read_row(&mut reader, &mut line, skipped, true)? {
        observe_workspace_origin(&mut effective_origin, &row);
        if let Some(millis) = update_millis(&row["timestamp"], timestamp) {
            entry.updated_at = entry.updated_at.max(millis);
        }
        let message = &row["message"];
        for mode in [&row["permissionMode"], &message["permissionMode"]] {
            if let Some(
                mode @ ("default" | "manual" | "auto" | "acceptEdits" | "plan" | "dontAsk"
                | "bypassPermissions"),
            ) = mode.as_str()
            {
                entry.permission_mode = mode.to_owned();
            }
        }
        if let Some(model) = assistant_history_model(&row) {
            entry.launch_model = Some(model.to_owned());
        }
        let (has_text, tool) = if row["type"] == "api-request-blob" {
            (false, false)
        } else {
            message_content(&message["content"])
        };
        if has_text {
            entry.message_count += 1;
        }
        title.observe(&row, has_text && !tool && message["role"] == "user");
    }
    let Some(origin) = effective_origin else {
        return Ok(None);
    };
    if entry.message_count == 0 {
        return Ok(None);
    }
    entry.model = entry.launch_model.as_deref().map(|model| {
        model
            .strip_prefix("matou-antigravity/")
            .or_else(|| model.strip_prefix("matou-chatgpt/"))
            .unwrap_or(model)
            .to_owned()
    });
    let origin = absolute(Path::new(&origin))?;
    entry.cwd = fs::canonicalize(&origin)
        .unwrap_or(origin)
        .to_string_lossy()
        .into_owned();
    entry.title = title
        .into_title()
        .unwrap_or_else(|| "未命名 Claude 会话".into());
    Ok(Some(entry))
}

fn assistant_history_model(row: &Value) -> Option<&str> {
    let message = &row["message"];
    let assistant = message["role"]
        .as_str()
        .map_or(row["type"] == "assistant", |role| role == "assistant");
    if !assistant {
        return None;
    }
    nonempty(&row["requestedModel"])
        .filter(|model| {
            !matches!(*model, "<synthetic>" | "default" | "inherit" | "opusplan")
                && !is_claude_gateway_selector(model)
                && explicit_claude_role_alias(model).is_none()
                && !model.split_once('/').is_some_and(|(route, alias)| {
                    route.starts_with("matou-") && alias.starts_with("matou-")
                })
        })
        .or_else(|| nonempty(&message["model"]).filter(|model| *model != "<synthetic>"))
}

fn nonempty(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn update_millis(date: &Value, timestamp: &mut Statement<'_>) -> Option<i64> {
    date.as_f64()
        .map(|millis| millis as i64)
        .or_else(|| parse_date(date, timestamp))
}

fn message_content(content: &Value) -> (bool, bool) {
    let mut has_text = content
        .as_str()
        .is_some_and(|text| !trim_preview(text).is_empty());
    let mut tool = false;
    for block in content.as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => {
                has_text |= block["text"]
                    .as_str()
                    .is_some_and(|text| !trim_preview(text).is_empty());
            }
            Some("tool_use") if block["name"].is_string() => {
                tool = true;
                has_text = true;
            }
            Some("tool_result") => {
                tool = true;
                has_text |= block.get("content").is_some_and(|value| {
                    value
                        .as_str()
                        .is_none_or(|text| !trim_preview(text).is_empty())
                });
            }
            _ => {}
        }
    }
    (has_text, tool)
}

#[derive(Default)]
struct TranscriptTitle {
    custom: Option<String>,
    auto: Option<String>,
    summary: Option<String>,
    prompt: Option<String>,
}

impl TranscriptTitle {
    fn observe(&mut self, row: &Value, user_prompt: bool) {
        if let Some(custom) = nonempty(&row["customTitle"]) {
            self.custom = Some(custom.into());
        }
        if row["type"] == "ai-title"
            && let Some(auto) = nonempty(&row["aiTitle"])
        {
            self.auto = Some(auto.into());
        }
        if row["type"] == "summary"
            && let Some(summary) = nonempty(&row["summary"])
        {
            self.summary = Some(summary.into());
        }
        if self.prompt.is_none() && user_prompt {
            let title = compact_title(&row["message"]["content"]);
            if !title.is_empty() {
                self.prompt = Some(title);
            }
        }
    }

    fn into_title(self) -> Option<String> {
        self.custom.or(self.auto).or(self.prompt)
    }

    fn title(&self) -> Option<&str> {
        self.custom
            .as_deref()
            .or(self.auto.as_deref())
            .or(self.summary.as_deref())
            .or(self.prompt.as_deref())
    }
}

const SYNTHETIC_TAGS: &[&str] = &[
    "local-command-caveat",
    "local-command-stdout",
    "system-reminder",
    "task-notification",
    "teammate-message",
    "agent-message",
];

pub enum HistoryText<'a> {
    Plain(Cow<'a, str>),
    Command { line: String, output: String },
    CommandOutput(String),
}

#[derive(Clone, Copy)]
pub enum HistoryTextSource {
    Assistant,
    User,
    CompactSummary,
    Envelope,
}

static HISTORY_ANSI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:\x1b\[|\x{9b})[0-?]*[ -/]*[@-~]",
        r"|(?:\x1b\]|\x{9d})[^\x07\x1b\x{9c}]*(?:\x07|\x1b\\|\x{9c}|\z)",
        r"|(?:\x1b[PX^_]|[\x{90}\x{98}\x{9e}\x{9f}])[^\x1b\x{9c}]*(?:\x1b\\|\x{9c}|\z)",
        r"|\x1b[ -/]*[0-~]|\x1b",
    ))
    .unwrap()
});

static HISTORY_WRAPPERS: LazyLock<Regex> = LazyLock::new(|| {
    let patterns: Vec<_> = SYNTHETIC_TAGS
        .iter()
        .chain(&["command-name", "command-args", "command-message"])
        .map(|tag| {
            format!(
                r"<{tag}(?:\s+[^>]*)?>(?:.*?</{tag}\s*>|.*\z)|</{tag}\s*>|</?{tag}(?:\s+[^>]*)?\z"
            )
        })
        .collect();
    Regex::new(&format!("(?is){}", patterns.join("|"))).unwrap()
});

/// Interpret transcript envelopes for the in-card history view.
pub fn history_text(text: &str, source: HistoryTextSource) -> HistoryText<'_> {
    // Only strip a known continuation envelope from a marked summary. The
    // same words in someone's message or answer are ordinary text.
    let text = if matches!(source, HistoryTextSource::CompactSummary)
        && text.starts_with("This session is being continued from a previous conversation")
        && let Some((_, summary)) = text.split_once("\nSummary:\n")
    {
        summary.split_once("\n\nIf you need specific details from before")
            .map_or(summary, |(body, _)| body)
    } else {
        text
    };
    let text = HISTORY_ANSI.replace_all(text, "");
    let is_user = match source {
        HistoryTextSource::Assistant => return HistoryText::Plain(text),
        HistoryTextSource::User => true,
        HistoryTextSource::CompactSummary | HistoryTextSource::Envelope => false,
    };
    if is_user
        && starts_with_any(
            strip_image_markers(trim_preview(&text)),
            SYNTHETIC_USER_PREFIXES,
        )
    {
        return HistoryText::Plain(Cow::Borrowed(""));
    }
    let text = if text.contains("tool_use_error>") {
        Cow::Owned(
            text.replace("<tool_use_error>", "")
                .replace("</tool_use_error>", ""),
        )
    } else {
        text
    };
    // The provider journals the injected notification preamble separately from
    // the conversation, including when the task payload is an inner envelope.
    if text
        .trim_start()
        .starts_with("[SYSTEM NOTIFICATION - NOT USER INPUT]")
    {
        return HistoryText::Plain(Cow::Borrowed(""));
    }
    if !text.contains('<') {
        return HistoryText::Plain(text);
    }
    let mut command = String::new();
    let mut args = String::new();
    let mut output = String::new();
    let plain = HISTORY_WRAPPERS.replace_all(&text, |capture: &regex::Captures<'_>| {
        if let Some((tag, rest)) = capture[0].split_once('>')
            && let Some(name) = tag
                .strip_prefix('<')
                .and_then(|tag| tag.split_whitespace().next())
            && let Some((body, closing)) = rest.rsplit_once("</")
            && closing
                .trim_end_matches('>')
                .trim()
                .eq_ignore_ascii_case(name)
        {
            match name.to_ascii_lowercase().as_str() {
                "command-name" if command.is_empty() => command.push_str(body.trim()),
                "command-args" if args.is_empty() => args.push_str(body.trim()),
                "local-command-stdout" if !body.trim().is_empty() => {
                    if !output.is_empty() {
                        output.push('\n');
                    }
                    output.push_str(body.trim());
                }
                _ => {}
            }
        }
        ""
    });
    if matches!(plain, Cow::Borrowed(_)) {
        return HistoryText::Plain(text);
    }
    let plain = trim_preview(&plain);
    if is_user && starts_with_any(strip_image_markers(plain), SYNTHETIC_USER_PREFIXES) {
        return HistoryText::Plain(Cow::Borrowed(""));
    }
    if !plain.is_empty() {
        return HistoryText::Plain(Cow::Owned(plain.into()));
    }
    if !command.is_empty() {
        if !args.is_empty() {
            command.push(' ');
            command.push_str(&args);
        }
        return HistoryText::Command {
            line: command,
            output,
        };
    }
    if !output.is_empty() {
        return HistoryText::CommandOutput(output);
    }
    HistoryText::Plain(Cow::Borrowed(""))
}

const SYNTHETIC_USER_PREFIXES: &[&str] = &[
    "Base directory for this skill:",
    "Launching skill:",
    "Stop hook feedback:",
    "A session-scoped Stop hook",
    "Goal check-in:",
    "[Request interrupted by user]",
    "[Image: source:",
];

const SYNTHETIC_ASSISTANT_PREFIXES: &[&str] = &[
    "API Error:",
    "Prompt is too long",
    "automatic compaction failed:",
    "All credentials for model ",
    "No response requested.",
];

// Separate alternatives pair each closing tag with its own opening tag.
static SYNTHETIC_BLOCKS: LazyLock<Regex> = LazyLock::new(|| {
    let patterns: Vec<_> = SYNTHETIC_TAGS
        .iter()
        .map(|tag| format!(r"<{tag}(?-u:\b)[^>]*>.*?</{tag}>"))
        .collect();
    Regex::new(&format!("(?is){}", patterns.join("|"))).unwrap()
});
static UNCLOSED_SYNTHETIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?is)<(?:{})(?-u:\b).*",
        SYNTHETIC_TAGS.join("|")
    ))
    .unwrap()
});
static COMMAND_ARGS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<command-args>(.*?)</command-args>").unwrap());
static IMAGE_MARKER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\[Image #[0-9]+\]").unwrap());

fn starts_with_any(text: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| text.starts_with(prefix))
}

fn strip_image_markers(mut text: &str) -> &str {
    while let Some(marker) = IMAGE_MARKER.find(text) {
        text = text[marker.end()..].trim_start_matches(is_preview_space);
    }
    trim_preview(text)
}

fn user_text(text: &str, title: bool) -> String {
    // The directory title and the card deliberately handle unclosed tags differently.
    if title
        && !text.starts_with(['<', '['])
        && text.len() > 32_768
        && text.encode_utf16().count() > 32_768
    {
        return text.into();
    }
    let mut text = trim_preview(text);
    while text.contains("<command-name>") && !starts_with_any(text, SYNTHETIC_USER_PREFIXES) {
        let Some(args) = COMMAND_ARGS.captures(text).and_then(|args| args.get(1)) else {
            return String::new();
        };
        text = trim_preview(args.as_str());
        if title
            && !text.starts_with(['<', '['])
            && text.len() > 32_768
            && text.encode_utf16().count() > 32_768
        {
            return text.into();
        }
    }
    if starts_with_any(text, SYNTHETIC_USER_PREFIXES) {
        return String::new();
    }
    let cleaned = SYNTHETIC_BLOCKS.replace_all(text, " ");
    if title && starts_with_any(&cleaned, &["<local-command-", "<task-notification"]) {
        return String::new();
    }
    let cleaned = if title {
        cleaned
    } else {
        Cow::Owned(UNCLOSED_SYNTHETIC.replace(&cleaned, " ").into_owned())
    };
    let cleaned = strip_image_markers(&cleaned);
    if starts_with_any(cleaned, SYNTHETIC_USER_PREFIXES) {
        return String::new();
    }
    cleaned.into()
}

fn sanitize_reply(kind: &str, text: &str) -> String {
    let text = trim_preview(text);
    if kind == "user" {
        return user_text(text, false);
    }
    if starts_with_any(text, SYNTHETIC_ASSISTANT_PREFIXES) {
        return String::new();
    }
    if kind == "assistant" {
        return text.into();
    }
    let stripped = SYNTHETIC_BLOCKS.replace_all(text, " ");
    trim_preview(&UNCLOSED_SYNTHETIC.replace(&stripped, " ")).into()
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(is_preview_space).filter(|word| !word.is_empty())
}

fn format_reply(text: &str) -> String {
    let units: Vec<_> = words(text)
        .enumerate()
        .flat_map(|(index, word)| {
            (index != 0)
                .then_some(u16::from(b' '))
                .into_iter()
                .chain(word.encode_utf16())
        })
        .take(MAX_REPLY_UNITS + 1)
        .collect();
    if units.len() > MAX_REPLY_UNITS {
        format!("{}…", String::from_utf16_lossy(&units[..MAX_REPLY_UNITS]))
    } else {
        String::from_utf16_lossy(&units)
    }
}

fn compact_title(content: &Value) -> String {
    let blocks = content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .chain(content.as_str());
    let mut units = Vec::with_capacity(73);
    for block in blocks {
        let cleaned = user_text(block, true);
        for word in words(&cleaned) {
            if !units.is_empty() {
                units.push(u16::from(b' '));
            }
            units.extend(word.encode_utf16().take(73 - units.len()));
            if units.len() == 73 {
                return format!("{}…", String::from_utf16_lossy(&units[..71]));
            }
        }
    }
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(
        root: Option<&Path>,
        cwd: &str,
        selected: Option<&str>,
    ) -> Result<Vec<CatalogEntry>, &'static str> {
        ProjectCatalogReader::default()
            .read(root, cwd, None, selected)
            .map(|catalog| catalog.entries)
    }

    fn transcript(cwd: &Path, timestamp: Value) -> Value {
        json!({
            "cwd": cwd, "timestamp": timestamp, "permissionMode": "plan",
            "message": {"role": "user", "content": "First   question"}
        })
    }

    fn write_rows(path: &Path, rows: &[Value]) -> io::Result<()> {
        let body = rows
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(path, body)
    }

    fn continuation_row(source: &str, target: &str) -> Value {
        json!({"type": "continued-in", "sessionId": source, "continuedInSessionId": target})
    }

    fn continuation_fixture() -> anyhow::Result<(tempfile::TempDir, PathBuf, PathBuf, PathBuf)> {
        let fixture = tempfile::tempdir()?;
        let cwd = fixture.path().join("workspace");
        fs::create_dir(&cwd)?;
        let cwd = cwd.canonicalize()?;
        let root = fixture.path().join("projects");
        let bucket = root.join(encode(&cwd));
        fs::create_dir_all(&bucket)?;
        Ok((fixture, root, cwd, bucket))
    }

    #[test]
    fn claude_continuation_keeps_the_first_line_and_only_accepts_the_chain_tip()
    -> anyhow::Result<()> {
        let (_fixture, root, cwd, bucket) = continuation_fixture()?;
        let a = bucket.join("a.jsonl");
        let b = bucket.join("b.jsonl");
        let c = bucket.join("c.jsonl");
        write_rows(&a, &[continuation_row("a", "b")])?;
        fs::write(&b, "")?;
        let single = resolve_claude_continuation(&root, &cwd, "a").unwrap();
        assert_eq!(single.target_id, "b");
        assert_eq!(single.transcript_path, b.canonicalize()?);
        assert!(verify_claude_continuation(&root, &cwd, "a", "b", Some(&c)).is_some());

        write_rows(&b, &[continuation_row("b", "c")])?;
        fs::write(&c, "")?;
        let moved_bucket = root.join("previous-workspace");
        fs::create_dir(&moved_bucket)?;
        let moved = moved_bucket.join("a.jsonl");
        fs::rename(&a, &moved)?;
        let verified = verify_claude_continuation(&root, &cwd, "a", "c", Some(&moved)).unwrap();
        assert_eq!(verified.target_id, "c");
        assert_eq!(verified.transcript_path, c.canonicalize()?);
        assert!(verify_claude_continuation(&root, &cwd, "a", "b", Some(&moved)).is_none());
        assert!(verify_claude_continuation(&root, &cwd, "c", "b", Some(&c)).is_none());
        Ok(())
    }

    #[test]
    fn claude_continuation_bounds_large_tail_reads_for_live_hooks_and_restore() -> anyhow::Result<()>
    {
        use std::io::Write;

        let (_fixture, root, cwd, bucket) = continuation_fixture()?;
        let a = bucket.join("a.jsonl");
        fs::write(bucket.join("b.jsonl"), "")?;
        for (padding, live, restore) in [
            (300 * 1024, true, true),
            (800 * 1024, false, true),
            (CONTINUATION_RESTORE_WINDOW as usize, false, false),
        ] {
            let mut file = File::create(&a)?;
            file.seek(SeekFrom::Start(29 * 1024 * 1024))?;
            writeln!(file)?;
            writeln!(file, "{}", continuation_row("a", "b"))?;
            writeln!(
                file,
                "{}",
                json!({"type": "last-prompt", "text": "x".repeat(padding)})
            )?;
            write!(file, "{{incomplete")?;
            assert_eq!(
                verify_claude_continuation(&root, &cwd, "a", "b", None).is_some(),
                live
            );
            assert_eq!(
                resolve_claude_continuation(&root, &cwd, "a").is_some(),
                restore
            );
        }
        Ok(())
    }

    #[test]
    fn claude_continuation_uses_the_last_marker_and_rejects_later_dialogue() -> anyhow::Result<()> {
        let (_fixture, root, cwd, bucket) = continuation_fixture()?;
        let a = bucket.join("a.jsonl");
        fs::write(bucket.join("b.jsonl"), "")?;
        let rows = [
            continuation_row("a", "unused-target"),
            json!({"type": "assistant"}),
            continuation_row("a", "b"),
            json!({"type": "cost-state"}),
            json!({"type": "file-history-snapshot"}),
        ];
        write_rows(&a, &rows)?;
        assert_eq!(
            resolve_claude_continuation(&root, &cwd, "a")
                .unwrap()
                .target_id,
            "b"
        );
        for invalid in [
            json!({"type": "user"}),
            json!({"type": "assistant", "sessionId": "other"}),
            continuation_row("different-source", "b"),
            continuation_row("a", "a"),
            continuation_row("a", "../b"),
            continuation_row("a", "missing"),
        ] {
            let mut branched = rows.to_vec();
            branched.push(invalid);
            write_rows(&a, &branched)?;
            assert!(resolve_claude_continuation(&root, &cwd, "a").is_none());
            assert!(verify_claude_continuation(&root, &cwd, "a", "b", None).is_none());
        }
        Ok(())
    }

    #[test]
    fn claude_continuation_invalidates_the_whole_chain_for_cycles_and_excess_hops()
    -> anyhow::Result<()> {
        let (_fixture, root, cwd, bucket) = continuation_fixture()?;
        for index in 0..8 {
            let id = format!("session{index}");
            write_rows(
                &bucket.join(format!("{id}.jsonl")),
                &[continuation_row(&id, &format!("session{}", index + 1))],
            )?;
        }
        let last = bucket.join("session8.jsonl");
        fs::write(&last, "")?;
        assert_eq!(
            resolve_claude_continuation(&root, &cwd, "session0")
                .unwrap()
                .target_id,
            "session8"
        );
        fs::write(bucket.join("session9.jsonl"), "")?;
        for next in ["session0", "session9", "missing"] {
            write_rows(&last, &[continuation_row("session8", next)])?;
            assert!(resolve_claude_continuation(&root, &cwd, "session0").is_none());
            assert!(
                verify_claude_continuation(&root, &cwd, "session0", "session8", None).is_none()
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn claude_continuation_refuses_escaped_and_subagent_transcripts() -> anyhow::Result<()> {
        use std::os::unix::fs::symlink;

        let (fixture, root, cwd, bucket) = continuation_fixture()?;
        let outside_a = fixture.path().join("a.jsonl");
        write_rows(&outside_a, &[continuation_row("a", "b")])?;
        let b = bucket.join("b.jsonl");
        fs::write(&b, "")?;
        assert!(verify_claude_continuation(&root, &cwd, "a", "b", Some(&outside_a)).is_none());

        fs::remove_file(&b)?;
        let outside_b = fixture.path().join("b.jsonl");
        fs::write(&outside_b, "")?;
        write_rows(&bucket.join("a.jsonl"), &[continuation_row("a", "b")])?;
        symlink(&outside_b, &b)?;
        assert!(resolve_claude_continuation(&root, &cwd, "a").is_none());

        fs::remove_file(&b)?;
        let agents = bucket.join("a/subagents");
        fs::create_dir_all(&agents)?;
        fs::write(agents.join("b.jsonl"), "")?;
        symlink(agents.join("b.jsonl"), &b)?;
        assert!(resolve_claude_continuation(&root, &cwd, "a").is_none());
        Ok(())
    }

    #[test]
    fn project_catalog_includes_subdirectories_without_truncation_and_rejects_neighbors()
    -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let workspace = fixture.path().join("project");
        let child = workspace.join("feature");
        let neighbor = fixture.path().join("project-neighbor");
        let nested = workspace.join("independent");
        fs::create_dir_all(&child)?;
        fs::create_dir_all(&neighbor)?;
        fs::create_dir_all(nested.join(".git"))?;
        let projects = fixture.path().join("history");
        for directory in [&workspace, &child, &neighbor, &nested] {
            fs::create_dir_all(projects.join(encode(directory)))?;
        }
        for index in 0..205 {
            let directory = if index == 0 { &workspace } else { &child };
            write_rows(
                &projects
                    .join(encode(directory))
                    .join(format!("session-{index}.jsonl")),
                &[transcript(directory, json!(index))],
            )?;
        }
        for directory in [&neighbor, &nested] {
            write_rows(
                &projects.join(encode(directory)).join("excluded.jsonl"),
                &[transcript(directory, json!(999))],
            )?;
        }
        let mut reader = ProjectCatalogReader::default();
        let catalog = reader
            .read(
                Some(&projects),
                child.to_str().unwrap(),
                workspace.to_str(),
                None,
            )
            .map_err(anyhow::Error::msg)?;
        assert_eq!(
            catalog.project_root,
            fs::canonicalize(&workspace)?.to_string_lossy()
        );
        assert_eq!(catalog.entries.len(), 205);
        assert_eq!(catalog.entries[0].provider_session_id, "session-204");
        assert!(
            catalog
                .entries
                .iter()
                .all(|entry| entry.provider_session_id != "excluded")
        );
        assert!(
            catalog
                .entries
                .iter()
                .any(|entry| Path::new(&entry.cwd) == fs::canonicalize(&workspace).unwrap())
        );
        Ok(())
    }

    #[test]
    fn project_catalog_refreshes_changed_metadata_and_previews_relocated_sources()
    -> anyhow::Result<()> {
        use std::io::Write;

        let fixture = tempfile::tempdir()?;
        let workspace = fixture.path().join("project");
        let original = workspace.join("original");
        let relocated = workspace.join("relocated");
        fs::create_dir_all(&original)?;
        fs::create_dir_all(&relocated)?;
        let projects = fixture.path().join("history");
        let bucket = projects.join(encode(&original));
        fs::create_dir_all(&bucket)?;
        let path = bucket.join("moving.jsonl");
        write_rows(&path, &[transcript(&original, json!(1))])?;
        let mut reader = ProjectCatalogReader::default();
        let list = |reader: &mut ProjectCatalogReader| {
            reader
                .read(
                    Some(&projects),
                    relocated.to_str().unwrap(),
                    workspace.to_str(),
                    None,
                )
                .map_err(anyhow::Error::msg)
        };
        assert_eq!(list(&mut reader)?.entries[0].message_count, 1);
        assert_eq!(reader.files.len(), 1);
        let mut append = fs::OpenOptions::new().append(true).open(&path)?;
        writeln!(
            append,
            "\n{}",
            json!({"type": "relocated", "relocatedCwd": relocated})
        )?;
        writeln!(
            append,
            "{}",
            json!({"type": "custom-title", "customTitle": "Moved conversation"})
        )?;
        writeln!(append, "{}", transcript(&relocated, json!(2)))?;
        let catalog = list(&mut reader)?;
        assert_eq!(
            catalog.entries[0].cwd,
            fs::canonicalize(&relocated)?.to_string_lossy()
        );
        assert_eq!(catalog.entries[0].title, "Moved conversation");
        assert_eq!(catalog.entries[0].message_count, 2);
        let preview = reader
            .detail(
                Some(&projects),
                relocated.to_str().unwrap(),
                workspace.to_str(),
                "moving",
                None,
                None,
            )
            .map_err(anyhow::Error::msg)?;
        assert_eq!(preview.page.total, 2);
        let selected = reader
            .read(
                Some(&projects),
                relocated.to_str().unwrap(),
                workspace.to_str(),
                Some("moving"),
            )
            .map_err(anyhow::Error::msg)?;
        assert_eq!(
            selected.entries[0].cwd,
            fs::canonicalize(&relocated)?.to_string_lossy()
        );
        fs::remove_file(path)?;
        assert!(list(&mut reader)?.entries.is_empty());
        assert!(reader.files.is_empty());
        Ok(())
    }

    #[test]
    fn encoding_matches_utf16_path_resolve() -> io::Result<()> {
        let path = Path::new(if cfg!(windows) {
            r"C:\tmp\drop\..\中 文🚀"
        } else {
            "/tmp/drop/../中 文🚀"
        });
        assert_eq!(
            encode(&absolute(path)?),
            if cfg!(windows) {
                "C--tmp------"
            } else {
                "-tmp------"
            }
        );
        assert!(valid_id("Claude_01.a-b"));
        assert!(valid_id(&"a".repeat(160)));
        for id in [
            "",
            "../valid",
            "-leading",
            "with space",
            "历史",
            &"a".repeat(161),
        ] {
            assert!(!valid_id(id));
        }
        Ok(())
    }

    #[test]
    fn list_filters_by_origin_and_names_then_sorts_all_sessions() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let cwd = root.path().join("project");
        let other = root.path().join("other");
        fs::create_dir(&cwd)?;
        fs::create_dir(&other)?;
        let projects = root.path().join("projects");
        let bucket = projects.join(encode(&cwd));
        fs::create_dir_all(&bucket)?;
        for i in 0..202 {
            write_rows(
                &bucket.join(format!("valid-{i}.jsonl")),
                &[transcript(&cwd, json!(i + 1))],
            )?;
        }
        write_rows(
            &bucket.join("space invalid.jsonl"),
            &[transcript(&cwd, json!(1000))],
        )?;
        write_rows(
            &bucket.join("wrong-origin.jsonl"),
            &[
                transcript(&other, json!(2000)),
                transcript(&cwd, json!(3000)),
            ],
        )?;
        write_rows(
            &bucket.join("missing-origin.jsonl"),
            &[json!({"message": {"role": "user", "content": "missing cwd"}})],
        )?;
        write_rows(&bucket.join("no-events.jsonl"), &[json!({"cwd": cwd})])?;
        write_rows(
            &bucket.join("not-jsonl.txt"),
            &[transcript(&cwd, json!(4000))],
        )?;
        let entries =
            read(Some(&projects), cwd.to_str().unwrap(), None).map_err(anyhow::Error::msg)?;
        assert_eq!(entries.len(), 202);
        assert_eq!(entries[0].provider_session_id, "valid-201");
        assert_eq!(entries[201].provider_session_id, "valid-0");
        assert!(
            entries
                .windows(2)
                .all(|window| window[0].updated_at > window[1].updated_at)
        );
        assert_eq!(entries[0].title, "First question");
        assert_eq!(entries[0].permission_mode, "plan");
        let selected = |id| read(Some(&projects), cwd.to_str().unwrap(), Some(id));
        assert_eq!(
            selected("valid-0").unwrap()[0].provider_session_id,
            "valid-0"
        );
        assert!(selected("wrong-origin").unwrap().is_empty());
        assert!(selected("missing").unwrap().is_empty());
        assert!(selected("../valid-0").is_err());
        assert!(
            read(Some(&projects), other.to_str().unwrap(), None)
                .unwrap()
                .is_empty()
        );
        assert!(
            read(
                Some(&projects),
                root.path().join("missing").to_str().unwrap(),
                None
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn relocated_worktree_keeps_history_before_compaction() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let parent = root.path().join("project");
        let worktree = parent.join(".claude/worktrees/active");
        fs::create_dir_all(&worktree)?;
        let projects = root.path().join("projects");
        let bucket = projects.join(encode(&worktree));
        fs::create_dir_all(&bucket)?;
        let mut rows = vec![transcript(&parent, json!(1))];
        rows.resize(
            35_340,
            json!({"cwd": parent, "timestamp": 2, "message": {
                "role": "assistant", "content": "Inherited reply"
            }}),
        );
        rows.extend([
            json!({"type": "system", "subtype": "compact_boundary"}),
            json!({"type": "relocated", "relocatedCwd": worktree, "sessionId": "forked"}),
            json!({"cwd": worktree, "timestamp": 3, "message": {
                "role": "assistant", "content": "Worktree reply"
            }}),
        ]);
        write_rows(&bucket.join("forked.jsonl"), &rows)?;

        let cwd = worktree.to_str().unwrap();
        let entries = read(Some(&projects), cwd, None).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].provider_session_id, "forked");
        assert_eq!(entries[0].title, "First question");
        assert_eq!(entries[0].message_count, 35_341);

        let first = detail(Some(&projects), cwd, "forked", Some(1), Some(2)).unwrap();
        assert_eq!(first.page.total, 35_341);
        assert!(first.page.has_later);
        assert_eq!(first.events[0].text, "First   question");
        assert_eq!(first.events[1].text, "Inherited reply");
        let latest = detail(Some(&projects), cwd, "forked", None, Some(2)).unwrap();
        assert!(latest.page.has_earlier);
        assert_eq!(latest.events[0].text, "Inherited reply");
        assert_eq!(latest.events[1].text, "Worktree reply");

        let replies = recent_replies(Some(&projects), cwd, "forked").unwrap();
        assert_eq!(replies.cwd, cwd);
        assert!(replies.events.iter().map(|event| event.text.as_str()).eq([
            "Inherited reply",
            "Inherited reply",
            "Inherited reply",
            "Worktree reply"
        ]));
        Ok(())
    }

    #[test]
    fn final_worktree_state_moves_history_before_any_new_message() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let parent = root.path().join("project");
        let previous = parent.join(".claude/worktrees/previous");
        let worktree = parent.join(".claude/worktrees/active");
        fs::create_dir_all(&previous)?;
        fs::create_dir_all(&worktree)?;
        let projects = root.path().join("projects");
        let current_bucket = projects.join(encode(&worktree));
        let previous_bucket = projects.join(encode(&previous));
        fs::create_dir_all(&current_bucket)?;
        fs::create_dir_all(&previous_bucket)?;
        let file = "moved.jsonl";
        write_rows(
            &current_bucket.join(file),
            &[
                transcript(&parent, json!(1)),
                json!({"type": "relocated", "relocatedCwd": previous, "sessionId": "moved"}),
                json!({"cwd": previous, "timestamp": 2, "message": {
                    "role": "assistant", "content": "Previous worktree reply"
                }}),
                json!({"type": "worktree-state", "worktreeSession": {"worktreePath": worktree}}),
            ],
        )?;
        fs::copy(current_bucket.join(file), previous_bucket.join(file))?;

        let cwd = worktree.to_str().unwrap();
        let entries = read(Some(&projects), cwd, Some("moved")).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].message_count, 2);
        let history = detail(Some(&projects), cwd, "moved", None, None).unwrap();
        assert_eq!(history.page.total, 2);
        assert_eq!(history.events[0].text, "First   question");
        assert_eq!(history.events[1].text, "Previous worktree reply");
        let replies = recent_replies(Some(&projects), cwd, "moved").unwrap();
        assert_eq!(replies.cwd, cwd);
        assert_eq!(replies.events.len(), 2);
        assert_eq!(replies.events[0].text, "First question");
        assert_eq!(replies.events[1].text, "Previous worktree reply");

        let previous = previous.to_str().unwrap();
        assert!(
            read(Some(&projects), previous, Some("moved"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            detail(Some(&projects), previous, "moved", None, None).unwrap_err(),
            SESSION_NOT_FOUND
        );
        assert_eq!(
            recent_replies(Some(&projects), previous, "moved").unwrap_err(),
            SESSION_NOT_FOUND
        );
        Ok(())
    }

    #[test]
    fn history_model_uses_the_latest_concrete_assistant_evidence() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let cwd = root.path().to_str().unwrap();
        let bucket = root.path().join(encode(root.path()));
        fs::create_dir(&bucket)?;
        let transcript = bucket.join("history-model.jsonl");
        let routed = "matou-antigravity/gemini-4-neon-high";
        let mut rows = vec![
            json!({"cwd": cwd, "message": {"role": "user", "content": "Question"}}),
            json!({"requestedModel": routed, "message": {"role": "assistant",
                "model": "gemini-4-neon", "content": "Answer"}}),
            json!({"type": "assistant", "message": {"model": "<synthetic>"}}),
            json!({"type": "assistant", "message": {"model": "  "}}),
            json!({"type": "user", "requestedModel": "wrong-model",
                "message": {"role": "user", "model": "wrong-model"}}),
        ];
        let read_entry = |rows: &[Value]| -> anyhow::Result<CatalogEntry> {
            write_rows(&transcript, rows)?;
            Ok(read(Some(root.path()), cwd, Some("history-model"))
                .unwrap()
                .remove(0))
        };
        let entry = read_entry(&rows)?;
        assert_eq!(entry.model.as_deref(), Some("gemini-4-neon-high"));
        assert_eq!(entry.launch_model.as_deref(), Some(routed));
        assert!(serde_json::to_value(&entry)?.get("launchModel").is_none());

        for selector in [
            "matou-role/opus",
            "matou-api/sonnet",
            "opus-fallback",
            "matou-chatgpt/matou-opus",
            "matou-antigravity/matou-opus-fallback",
            "matou-other/matou-placeholder",
            "matou-fable",
            "default",
        ] {
            rows.push(json!({"type": "assistant", "requestedModel": selector,
                "message": {"model": "claude-opus-5-5"}}));
            assert_eq!(read_entry(&rows)?.model.as_deref(), Some("claude-opus-5-5"));
        }
        rows.push(json!({"requestedModel": "matou-chatgpt/gpt-5.5",
            "message": {"role": "assistant", "model": "<synthetic>"}}));
        assert_eq!(read_entry(&rows)?.model.as_deref(), Some("gpt-5.5"));
        Ok(())
    }

    #[test]
    fn metadata_prefers_custom_then_auto_and_skips_bad_lines() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let cwd = root.path();
        let projects = cwd.join("projects");
        let bucket = projects.join(encode(cwd));
        fs::create_dir_all(&bucket)?;
        let path = bucket.join("valid.jsonl");
        let prompt = "中".repeat(73);
        let rows = [
            json!({"cwd": cwd, "timestamp": "2026-10-30T17:01:11.012+01:00",
                "message": {"role": "user", "content": prompt}}),
            json!({"cwd": "/different/later", "timestamp": "2026-10-30T16:02:00.013Z",
                "message": {"role": "assistant", "model": "test-model", "permissionMode": "acceptEdits",
                    "content": [{"type": "tool_use", "name": "Read", "input": {}}]}}),
            json!({"message": {"role": "assistant", "content": [{"type": "thinking", "thinking": "ignored"}]}}),
        ];
        write_rows(&path, &rows)?;
        let list = || read(Some(&projects), cwd.to_str().unwrap(), None).unwrap();
        assert_eq!(list()[0].title, format!("{}…", "中".repeat(71)));
        let mut rows = rows.to_vec();
        rows.push(json!({"type": "ai-title", "aiTitle": "  Generated  "}));
        write_rows(&path, &rows)?;
        assert_eq!(list()[0].title, "Generated");
        use std::io::Write;
        let mut append = fs::OpenOptions::new().append(true).open(&path)?;
        append.write_all(b"\n{bad\n")?;
        io::copy(&mut io::repeat(b'x').take(MAX_LINE_BYTES + 9), &mut append)?;
        writeln!(
            append,
            "\n{}",
            json!({"type": "custom-title", "customTitle": "  Chosen  "})
        )?;
        let mut skipped = Skipped::default();
        let dates = Connection::open_in_memory()?;
        let mut date = dates.prepare("SELECT ROUND(unixepoch(?1, 'subsec') * 1000)")?;
        let entry =
            index_transcript(File::open(&path)?, "valid", &mut date, &mut skipped)?.unwrap();
        assert_eq!(entry.title, "Chosen");
        assert_eq!(entry.model.as_deref(), Some("test-model"));
        assert_eq!(entry.permission_mode, "acceptEdits");
        assert_eq!(entry.updated_at, 1_793_376_120_013);
        assert_eq!(entry.message_count, 2);
        assert_eq!(skipped.malformed_lines, 1);
        assert_eq!(skipped.oversized_lines, 1);
        Ok(())
    }

    #[test]
    fn deferred_card_filters_dialogue_and_keeps_full_history() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let workspace = root.path();
        let cwd = workspace.to_str().unwrap();
        let projects = workspace.join("projects");
        let bucket = projects.join(encode(workspace));
        fs::create_dir_all(&bucket)?;
        let path = bucket.join("saved.jsonl");
        let long_reply = format!("{}终", "🦀".repeat(120));
        let rows = [
            json!({"cwd": cwd, "message": {"role": "user", "content": "  Launching skill: example"}}),
            json!({"message": {"role": "user", "content": "<command-name>/clear</command-name><command-args></command-args>"}}),
            json!({"message": {"role": "user", "content": [
                {"type": "text", "text": "Goal check-in: synthetic"},
                {"type": "text", "text": "<task-notification>background</task-notification>"},
                {"type": "text", "text": "<command-name>/review</command-name><command-args>[Image #1] 核对\n  这个结果</command-args>"}
            ]}}),
            json!({"message": {"role": "assistant", "content": "No response requested."}}),
            json!({"message": {"role": "user", "content": "请继续 <system-reminder>内部数据</system-reminder> 查看"}}),
            json!({"message": {"role": "assistant", "content": "All credentials for model isolated-probe are unavailable"}}),
            json!({"message": {"role": "assistant", "content": "这是回复"}}),
            json!({"message": {"role": "user", "content": "接着看<agent-message>未闭合包装"}}),
            json!({"timestamp": 1770000000000_i64, "message": {"role": "assistant", "content": long_reply}}),
            json!({"message": {"role": "assistant", "content": [{"type": "tool_use", "name": "Read", "input": {}}]}}),
        ];
        write_rows(&path, &rows)?;
        let before = fs::read(&path)?;
        let list = read(Some(&projects), cwd, None).unwrap();
        assert_eq!(list[0].title, "核对 这个结果");
        let preview = recent_replies(Some(&projects), cwd, "saved").unwrap();
        assert_eq!(preview.title.as_deref(), Some("核对 这个结果"));
        assert_eq!(preview.cwd, cwd);
        assert!(
            preview
                .updated_label
                .as_deref()
                .is_some_and(|label| label.contains('/'))
        );
        let messages: Vec<_> = preview
            .events
            .iter()
            .map(|event| event.text.as_str())
            .collect();
        assert_eq!(&messages[..3], ["请继续 查看", "这是回复", "接着看"]);
        assert_eq!(messages[3], format!("{}…", "🦀".repeat(120)));
        assert_eq!(preview.events[3].timestamp, Some(json!(1770000000000_i64)));
        assert_eq!(preview.events[3].role.as_deref(), Some("assistant"));
        assert_eq!(preview.events[3].kind, "assistant");
        let full = detail(Some(&projects), cwd, "saved", None, None).unwrap();
        assert_eq!(full.events.len(), rows.len());
        assert!(
            full.events
                .iter()
                .any(|event| event.text == "No response requested.")
        );
        assert_eq!(fs::read(&path)?, before);
        Ok(())
    }

    #[test]
    fn recent_card_falls_back_to_readable_events_only_within_the_last_200() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let cwd = root.path().to_str().unwrap();
        let bucket = root.path().join(encode(root.path()));
        fs::create_dir_all(&bucket)?;
        let mut rows =
            vec![json!({"cwd": cwd, "message": {"role": "user", "content": "old prompt"}})];
        rows.extend(
            (1..=200)
                .map(|n| json!({"message": {"role": "system", "content": format!("event {n}")}})),
        );
        rows.push(json!({"message": {"role": "assistant", "content": "API Error: ignore"}}));
        write_rows(&bucket.join("events.jsonl"), &rows)?;
        let preview = recent_replies(Some(root.path()), cwd, "events").unwrap();
        assert_eq!(preview.title.as_deref(), Some("old prompt"));
        let messages: Vec<_> = preview
            .events
            .iter()
            .map(|event| event.text.as_str())
            .collect();
        assert_eq!(
            messages,
            ["event 197", "event 198", "event 199", "event 200"]
        );
        write_rows(&bucket.join("empty.jsonl"), &[json!({"cwd": cwd})])?;
        assert!(
            recent_replies(Some(root.path()), cwd, "empty")
                .unwrap()
                .events
                .is_empty()
        );
        assert!(recent_replies(Some(root.path()), cwd, "missing").is_err());
        assert!(recent_replies(Some(root.path()), cwd, "../events").is_err());
        assert_eq!(
            deferred_summary_text(" <task-notification>noise</task-notification> summary "),
            "summary"
        );
        assert_eq!(
            deferred_summary_text("automatic compaction failed: noise"),
            ""
        );
        Ok(())
    }

    #[test]
    fn title_cleanup_applies_to_each_user_text_block() {
        for noise in SYNTHETIC_USER_PREFIXES {
            assert!(compact_title(&json!(format!("{noise} x"))).is_empty());
        }
        for tag in SYNTHETIC_TAGS {
            assert_eq!(
                compact_title(&json!(format!(
                    "<{tag} attr=\"test\">hidden</{tag}> actual"
                ))),
                "actual"
            );
            assert_eq!(
                sanitize_reply("user", &format!("actual <{tag}>hidden")),
                "actual"
            );
        }
        assert_eq!(
            compact_title(&json!("<local-command-stdout>unterminated")),
            ""
        );
        assert_eq!(compact_title(&json!("<task-notification>unterminated")), "");
        assert_eq!(
            compact_title(&json!("<system-reminder>retained by catalog")),
            "<system-reminder>retained by catalog"
        );
        assert_eq!(
            compact_title(&json!("[image #1] [Image #14] first prompt")),
            "first prompt"
        );
        assert_eq!(
            compact_title(
                &json!([{"type":"text","text":"   one "}, {"type":"text","text":"  two"}])
            ),
            "one two"
        );
        for prefix in SYNTHETIC_ASSISTANT_PREFIXES {
            for kind in ["assistant", "other"] {
                assert!(sanitize_reply(kind, &format!("{prefix} test")).is_empty());
            }
        }
    }

    #[test]
    fn preview_uses_the_frozen_message_shapes_and_keeps_long_text() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let cwd = root.path();
        let projects = cwd.join("projects");
        let bucket = projects.join(encode(cwd));
        fs::create_dir_all(&bucket)?;
        let body = format!("{}\n  尾行 🚀", "原文".repeat(9000));
        write_rows(
            &bucket.join("detail.jsonl"),
            &[
                json!({"type": "summary", "summary": "metadata", "cwd": cwd}),
                transcript(cwd, json!("2026-10-30T17:01:11.012+01:00")),
                json!({"message": {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "ignored"},
                    {"type": "text", "text": body}
                ]}, "timestamp": 1234.5}),
                json!({"cwd": "/different/later", "message": {"role": "assistant", "content": [
                    {"type": "text", "text": "Checking"},
                    {"type": "tool_use", "name": "Read", "input": {"z": 1, "a": "中"}},
                    {"type": "tool_use", "name": "Second", "input": {}}
                ]}}),
                json!({"message": {"role": "user", "content": [
                    {"type": "tool_result", "content": [{"type": "text", "text": "file contents"}]}
                ]}}),
                json!({"type": "system", "message": {"role": "system", "content": "  Ready  "}}),
                json!({"type": "system", "content": "metadata without a message"}),
                json!({"message": {"role": "assistant", "content": [{"type": "thinking"}]}}),
                json!({"message": {"role": "user", "content": " \n "}}),
            ],
        )?;
        let actual = detail(Some(&projects), cwd.to_str().unwrap(), "detail", None, None).unwrap();
        assert_eq!(
            serde_json::to_value(actual.events)?,
            json!([
                {"index": 1, "kind": "user", "role": "user", "timestamp": 1793376071012_i64,
                    "text": "First   question", "matched": false},
                {"index": 2, "kind": "assistant", "role": "assistant", "timestamp": 1234.5,
                    "text": body, "matched": false},
                {"index": 3, "kind": "tool", "role": "assistant", "toolName": "Read",
                    "text": "Checking\nRead {\"z\":1,\"a\":\"中\"}\nSecond {}", "matched": false},
                {"index": 4, "kind": "tool", "role": "user", "toolName": "tool_result",
                    "text": "[{\"type\":\"text\",\"text\":\"file contents\"}]", "matched": false},
                {"index": 5, "kind": "system", "text": "Ready", "matched": false}
            ])
        );
        assert_eq!(actual.page.total, 5);
        assert_eq!(
            read(Some(&projects), cwd.to_str().unwrap(), None).unwrap()[0].message_count,
            5
        );
        Ok(())
    }

    #[test]
    fn preview_pages_are_bounded_stable_and_read_only() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let cwd = root.path();
        let projects = cwd.join("projects");
        let bucket = projects.join(encode(cwd));
        fs::create_dir_all(&bucket)?;
        let path = bucket.join("detail.jsonl");
        write_rows(
            &path,
            &(1..=510)
                .map(|index| transcript(cwd, json!(index)))
                .collect::<Vec<_>>(),
        )?;
        fs::write(bucket.join("empty.jsonl"), "")?;
        write_rows(&bucket.join("metadata.jsonl"), &[json!({"cwd": cwd})])?;
        let before = (fs::read(&path)?, fs::metadata(&path)?.modified()?);
        let read_page = |start, limit| {
            detail(
                Some(&projects),
                cwd.to_str().unwrap(),
                "detail",
                start,
                limit,
            )
            .unwrap()
        };
        for (start, limit, first, end) in [
            (Some(-1), Some(0), 1, 2),
            (Some(1), Some(25), 1, 26),
            (Some(250), Some(25), 250, 275),
            (Some(500), Some(25), 500, 511),
            (Some(i64::MAX), Some(25), 510, 511),
            (None, None, 311, 511),
            (None, Some(800), 11, 511),
        ] {
            let page = read_page(start, limit);
            assert_eq!(
                page.page,
                EventPage {
                    start_event_index: first,
                    end_event_index: end,
                    total: 510,
                    visible_total: None,
                    has_earlier: first > 1,
                    has_later: end <= 510,
                }
            );
            assert!(page.events.iter().map(|event| event.index).eq(first..end));
        }
        std::thread::scope(|scope| {
            let other = scope.spawn(|| read_page(Some(240), None));
            assert_eq!(read_page(Some(240), None), other.join().unwrap());
        });
        for id in ["empty", "metadata"] {
            assert_eq!(
                detail(Some(&projects), cwd.to_str().unwrap(), id, Some(900), None).unwrap(),
                SessionDetail {
                    events: Vec::new(),
                    page: EventPage {
                        start_event_index: 0,
                        end_event_index: 0,
                        total: 0,
                        visible_total: None,
                        has_earlier: false,
                        has_later: false
                    },
                }
            );
        }
        assert_eq!(before, (fs::read(&path)?, fs::metadata(&path)?.modified()?));
        Ok(())
    }

    const API_LOG_SESSION_REPLY: &str = "正文首端：这是 `<command-name>` 的示例。\n\n正文尾端。";

    fn api_log_session_rows(cwd: &str) -> Vec<Value> {
        vec![
            json!({"type": "api-request-blob", "cwd": cwd, "timestamp": 100,
                "message": {"role": "assistant", "content": "Internal head"}}),
            json!({"timestamp": 900, "message": {"role": "user", "content": "Legacy question"}}),
            json!({"type": "assistant", "timestamp": 200,
                "message": {"role": "assistant", "content": API_LOG_SESSION_REPLY}}),
            json!({"type": "api-request-blob", "timestamp": 200,
                "message": {"role": "assistant", "content": API_LOG_SESSION_REPLY}}),
            json!({"type": "user", "timestamp": 800,
                "message": {"role": "user", "content": "Repeated question"}}),
            json!({"type": "api-request-blob", "timestamp": 300,
                "message": {"role": "assistant", "content": "Internal page gap"}}),
            json!({"type": "system", "subtype": "compact_boundary", "timestamp": 400}),
            json!({"type": "assistant", "timestamp": 300,
                "message": {"role": "assistant", "content": "Repeated reply"}}),
            json!({"type": "user", "timestamp": 700,
                "message": {"role": "user", "content": "Repeated question"}}),
            json!({"type": "legacy-assistant", "timestamp": 600,
                "message": {"role": "assistant", "content": "Repeated reply"}}),
            json!({"type": "api-request-blob", "timestamp": 1_770_000_000_000_i64,
                "message": {"role": "assistant", "content": "Internal tail"}}),
        ]
    }

    #[test]
    fn preview_pages_exclude_api_request_rows_before_indexing() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let cwd = root.path().to_str().unwrap();
        let projects = root.path().join("projects");
        let bucket = projects.join(encode(root.path()));
        fs::create_dir_all(&bucket)?;
        let path = bucket.join("mixed.jsonl");
        write_rows(&path, &api_log_session_rows(cwd))?;
        let before = (fs::read(&path)?, fs::metadata(&path)?.modified()?);
        let read_page = |start| detail(Some(&projects), cwd, "mixed", start, Some(3));

        let earlier = read_page(Some(1)).map_err(anyhow::Error::msg)?;
        let latest = read_page(None).map_err(anyhow::Error::msg)?;
        for (page, first, end, expected) in [
            (
                earlier,
                1,
                4,
                [
                    "Legacy question",
                    API_LOG_SESSION_REPLY,
                    "Repeated question",
                ]
                .as_slice(),
            ),
            (
                latest,
                4,
                7,
                [
                    "Repeated reply",
                    "Repeated question",
                    "Repeated reply",
                    "compact_boundary",
                ]
                .as_slice(),
            ),
        ] {
            let texts: Vec<_> = page
                .events
                .iter()
                .map(|event| event.text.as_str())
                .collect();
            assert_eq!(texts, expected, "incorrect page beginning at event {first}");
            assert_eq!(
                page.page,
                EventPage {
                    start_event_index: first,
                    end_event_index: end,
                    total: 6,
                    visible_total: None,
                    has_earlier: first > 1,
                    has_later: end <= 6,
                }
            );
            assert!(
                page.events[..3]
                    .iter()
                    .map(|event| event.index)
                    .eq(first..end)
            );
            if let Some(boundary) = page.events.get(3) {
                assert_eq!(
                    (boundary.index, &boundary.timestamp),
                    (3, &Some(json!(400)))
                );
            }
        }
        assert_eq!(before, (fs::read(&path)?, fs::metadata(&path)?.modified()?));
        let listed = read(Some(&projects), cwd, None).map_err(anyhow::Error::msg)?;
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].message_count, 6,
            "catalog list message_count must exclude api-request-blob rows so left list matches right preview total"
        );
        Ok(())
    }

    #[test]
    fn recent_replies_exclude_api_request_rows_and_keep_file_order() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let cwd = root.path().to_str().unwrap();
        let projects = root.path().join("projects");
        let bucket = projects.join(encode(root.path()));
        fs::create_dir_all(&bucket)?;
        let rows = api_log_session_rows(cwd);
        write_rows(&bucket.join("mixed.jsonl"), &rows)?;
        write_rows(
            &bucket.join("internal.jsonl"),
            &[rows[0].clone(), rows.last().unwrap().clone()],
        )?;

        let mixed = recent_replies(Some(&projects), cwd, "mixed").map_err(anyhow::Error::msg)?;
        let replies: Vec<_> = mixed
            .events
            .iter()
            .map(|event| {
                (
                    event.kind.as_str(),
                    event.text.as_str(),
                    event.timestamp.clone(),
                )
            })
            .collect();
        assert_eq!(
            replies,
            [
                ("user", "Repeated question", Some(json!(800))),
                ("assistant", "Repeated reply", Some(json!(300))),
                ("user", "Repeated question", Some(json!(700))),
                ("assistant", "Repeated reply", Some(json!(600))),
            ]
        );

        let internal =
            recent_replies(Some(&projects), cwd, "internal").map_err(anyhow::Error::msg)?;
        assert!(internal.events.is_empty());
        assert!(internal.updated_label.is_some());
        assert_eq!(mixed.updated_label, internal.updated_label);
        assert_eq!(mixed.title.as_deref(), Some("Legacy question"));
        assert_eq!(mixed.cwd, cwd);

        let empty =
            detail(Some(&projects), cwd, "internal", None, None).map_err(anyhow::Error::msg)?;
        assert!(empty.events.is_empty());
        assert_eq!(
            empty.page,
            EventPage {
                start_event_index: 0,
                end_event_index: 0,
                total: 0,
                visible_total: None,
                has_earlier: false,
                has_later: false,
            }
        );
        Ok(())
    }

    #[test]
    fn latest_preview_carries_compaction_without_changing_the_event_window() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let cwd = root.path();
        let projects = cwd.join("projects");
        let bucket = projects.join(encode(cwd));
        fs::create_dir_all(&bucket)?;
        write_rows(
            &bucket.join("compacted.jsonl"),
            &[
                transcript(cwd, json!("older")),
                json!({"type": "system", "subtype": "compact_boundary", "timestamp": 1000}),
                json!({"cwd": cwd, "isCompactSummary": true,
                    "message": {"role": "user", "content": "Summary text"}}),
            ],
        )?;
        let read = |start| {
            detail(
                Some(&projects),
                cwd.to_str().unwrap(),
                "compacted",
                start,
                Some(1),
            )
        };
        let latest = read(None).map_err(anyhow::Error::msg)?;
        assert_eq!(latest.page.start_event_index, 2);
        assert_eq!(latest.page.total, 2);
        assert_eq!(latest.events[0].text, "Summary text");
        assert_eq!(
            serde_json::to_value(&latest.events[0])?["isCompactSummary"],
            true
        );
        assert_eq!(latest.events[1].text, "compact_boundary");
        assert!(!latest.events[1].is_compact_summary);
        assert_eq!(latest.events[1].timestamp, Some(json!(1000)));
        let earlier = read(Some(1)).map_err(anyhow::Error::msg)?;
        assert_eq!(earlier.events.len(), 1);
        assert!(earlier.page.has_later);
        Ok(())
    }

    #[test]
    fn latest_preview_reads_large_claude_transcripts_within_the_scroll_budget() -> anyhow::Result<()>
    {
        use std::{
            io::Write,
            time::{Duration, Instant},
        };

        let root = tempfile::tempdir()?;
        let cwd = root.path().canonicalize()?;
        let projects = cwd.join("projects");
        let bucket = projects.join(encode(&cwd));
        fs::create_dir_all(&bucket)?;
        let path = bucket.join("large.jsonl");
        let mut file = io::BufWriter::new(File::create(&path)?);
        let result = json!(vec![
            json!({"type": "text", "text": "tool output ".repeat(4)});
            350
        ]);
        let expected_tool_text = result.to_string();
        let older = json!({
            "cwd": cwd, "type": "user", "message": {"role": "user", "content": [
                {"type": "tool_result", "content": result}
            ]},
        });
        let older = older.to_string();
        for _ in 0..2626 {
            writeln!(file, "{older}")?;
        }
        writeln!(file, "{}", transcript(&cwd, json!(2627)))?;
        file.flush()?;
        let size = path.metadata()?.len();
        assert!(size >= 64 * 1024 * 1024);

        let begin = Instant::now();
        let latest = detail(
            Some(&projects),
            cwd.to_str().unwrap(),
            "large",
            None,
            Some(200),
        )
        .map_err(anyhow::Error::msg)?;
        let elapsed = begin.elapsed();
        eprintln!(
            "Latest page, {:.1} MiB / 2627 lines: {:.3} s",
            size as f64 / 1048576.,
            elapsed.as_secs_f64()
        );
        assert!(
            elapsed < Duration::from_secs(4),
            "latest page took {elapsed:?}"
        );
        assert_eq!(latest.page.total, 2627);
        assert_eq!(latest.page.start_event_index, 2428);
        assert_eq!(latest.page.end_event_index, 2628);
        assert_eq!(latest.events.len(), 200);
        assert_eq!(latest.events[0].kind, "tool");
        assert_eq!(latest.events[0].text, expected_tool_text);
        assert_eq!(latest.events[199].timestamp, Some(json!(2627)));
        Ok(())
    }

    #[test]
    fn preview_skips_invalid_rows_and_accepts_the_exact_line_limit() -> anyhow::Result<()> {
        use std::io::Write;

        let root = tempfile::tempdir()?;
        let path = root.path().join("detail.jsonl");
        let mut file = File::create(&path)?;
        let first = transcript(root.path(), json!(1)).to_string();
        writeln!(file, "{first}")?;
        writeln!(file, "not-json\n42")?;
        // A record exactly 8 MiB excluding CRLF remains readable.
        io::copy(
            &mut io::repeat(b' ').take(MAX_LINE_BYTES - first.len() as u64),
            &mut file,
        )?;
        write!(file, "{first}\r\n")?;
        io::copy(&mut io::repeat(b' ').take(MAX_LINE_BYTES), &mut file)?;
        writeln!(file, "{first}")?;
        write!(file, "{}", transcript(root.path(), json!(3)))?;
        let workspace = fs::canonicalize(root.path())?;
        let dates = Connection::open_in_memory()?;
        let mut timestamp = dates.prepare(TIMESTAMP_SQL)?;
        let mut skipped = Skipped::default();
        let page = preview_page(
            BufReader::new(File::open(&path)?),
            &workspace,
            None,
            2,
            &mut timestamp,
            &mut skipped,
        )?
        .unwrap();
        assert_eq!(page.page.total, 3);
        assert_eq!(page.page.start_event_index, 2);
        assert_eq!(page.page.end_event_index, 4);
        assert_eq!(page.events[1].timestamp, Some(json!(3)));
        assert_eq!(skipped.malformed_lines, 2);
        assert_eq!(skipped.oversized_lines, 1);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn scans_alias_and_canonical_buckets_without_following_escapes() -> anyhow::Result<()> {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir()?;
        let workspace = root.path().join("actual 工作");
        let alias = root.path().join("alias here");
        fs::create_dir(&workspace)?;
        symlink(&workspace, &alias)?;
        let projects = root.path().join("projects");
        let alias_bucket = projects.join(encode(&alias));
        let canonical_bucket = projects.join(encode(&fs::canonicalize(&workspace)?));
        fs::create_dir_all(&alias_bucket)?;
        fs::create_dir_all(&canonical_bucket)?;
        write_rows(
            &alias_bucket.join("via-alias.jsonl"),
            &[transcript(&workspace, json!(1))],
        )?;
        write_rows(
            &canonical_bucket.join("via-real.jsonl"),
            &[transcript(&alias, json!(2))],
        )?;
        let outside = root.path().join("outside");
        fs::create_dir(&outside)?;
        write_rows(
            &outside.join("secret.jsonl"),
            &[transcript(&alias, json!(3))],
        )?;
        symlink(
            outside.join("secret.jsonl"),
            alias_bucket.join("escaping-file.jsonl"),
        )?;
        let mut skipped = Skipped::default();
        let projects = fs::canonicalize(projects)?;
        let entries =
            read(Some(&projects), alias.to_str().unwrap(), None).map_err(anyhow::Error::msg)?;
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.provider_session_id.as_str())
                .collect::<Vec<_>>(),
            ["via-real", "via-alias"]
        );
        assert!(
            open_transcript(
                &projects,
                &alias_bucket.join("escaping-file.jsonl"),
                &mut skipped
            )?
            .is_none()
        );
        assert_eq!(skipped.outside_root, 1);
        let detail_by_alias = |id| detail(Some(&projects), alias.to_str().unwrap(), id, None, None);
        assert_eq!(detail_by_alias("via-alias").unwrap().page.total, 1);
        assert_eq!(detail_by_alias("via-real").unwrap().page.total, 1);
        assert_eq!(
            detail_by_alias("escaping-file").unwrap_err(),
            SESSION_NOT_FOUND
        );
        assert!(detail_by_alias("../secret").is_err());
        write_rows(
            &alias_bucket.join("wrong-origin.jsonl"),
            &[transcript(&outside, json!(4))],
        )?;
        assert_eq!(
            detail_by_alias("wrong-origin").unwrap_err(),
            SESSION_NOT_FOUND
        );
        let candidate = alias_bucket.join("via-alias.jsonl");
        let (opened, path) = open_transcript(&projects, &candidate, &mut skipped)?.unwrap();
        fs::rename(&candidate, alias_bucket.join("old.jsonl"))?;
        write_rows(&candidate, &[transcript(&workspace, json!(5))])?;
        assert!(!recheck_transcript(
            &projects,
            &candidate,
            &path,
            &opened,
            &mut skipped
        )?);
        assert_eq!(skipped.outside_root, 2);
        fs::rename(&alias_bucket, projects.join("hidden-alias"))?;
        symlink(&outside, &alias_bucket)?;
        let scope = ProjectScope::discover(&alias, None)?;
        let _ = project_candidates(
            &projects,
            alias.to_str().unwrap(),
            None,
            &scope,
            None,
            &mut skipped,
        )?;
        let entries =
            read(Some(&projects), alias.to_str().unwrap(), None).map_err(anyhow::Error::msg)?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].provider_session_id, "via-real");
        assert_eq!(skipped.outside_root, 3);
        Ok(())
    }

    #[test]
    fn preview_page_tracks_consistent_visible_total_and_visible_index_across_pages()
    -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let cwd = root.path();
        let projects = cwd.join("projects");
        let bucket = projects.join(encode(cwd));
        fs::create_dir_all(&bucket)?;
        let rows = vec![
            json!({"cwd": cwd, "type": "user", "timestamp": 100, "message": {"role": "user", "content": "<local-command-caveat>hidden 1</local-command-caveat>"}}),
            json!({"cwd": cwd, "type": "user", "timestamp": 101, "message": {"role": "user", "content": "msg 1"}}),
            json!({"cwd": cwd, "type": "assistant", "timestamp": 102, "message": {"role": "assistant", "content": "reply 1"}}),
            json!({"cwd": cwd, "type": "user", "timestamp": 103, "message": {"role": "user", "content": "[SYSTEM NOTIFICATION - NOT USER INPUT]\nhidden 2"}}),
            json!({"cwd": cwd, "type": "user", "timestamp": 104, "message": {"role": "user", "content": "msg 2"}}),
            json!({"cwd": cwd, "type": "assistant", "timestamp": 105, "message": {"role": "assistant", "content": "reply 2"}}),
            json!({"cwd": cwd, "type": "user", "timestamp": 106, "message": {"role": "user", "content": "<local-command-stdout></local-command-stdout>"}}),
            json!({"cwd": cwd, "type": "assistant", "timestamp": 107, "message": {"role": "assistant", "content": "reply 3"}}),
        ];
        write_rows(&bucket.join("paged.jsonl"), &rows)?;

        // Latest page (last 4 raw rows: #5..#8 -> 3 visible: visibleIndex 3, 4, 5 out of 5)
        let latest = detail(Some(&projects), cwd.to_str().unwrap(), "paged", None, Some(4))
            .map_err(anyhow::Error::msg)?;
        assert_eq!(latest.page.total, 8);
        assert_eq!(latest.page.visible_total, Some(5));
        assert!(latest.page.has_earlier);
        let latest_visible: Vec<_> = latest
            .events
            .iter()
            .filter_map(|e| e.visible_index.map(|v| (e.index, v, e.text.as_str())))
            .collect();
        assert_eq!(
            latest_visible,
            vec![(5, 3, "msg 2"), (6, 4, "reply 2"), (8, 5, "reply 3")]
        );

        // Earlier page (raw rows #1..#4 -> 2 visible: visibleIndex 1, 2 out of 5)
        let earlier = detail(Some(&projects), cwd.to_str().unwrap(), "paged", Some(1), Some(4))
            .map_err(anyhow::Error::msg)?;
        assert_eq!(earlier.page.total, 8);
        assert_eq!(earlier.page.visible_total, Some(5));
        assert!(!earlier.page.has_earlier);
        let earlier_visible: Vec<_> = earlier
            .events
            .iter()
            .filter_map(|e| e.visible_index.map(|v| (e.index, v, e.text.as_str())))
            .collect();
        assert_eq!(earlier_visible, vec![(2, 1, "msg 1"), (3, 2, "reply 1")]);
        Ok(())
    }
}
