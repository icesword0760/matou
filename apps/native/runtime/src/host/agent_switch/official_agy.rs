//! Official Antigravity OAuth catalog discovery, family/effort mapping, and
//! non-blocking background caching.
//!
//! Why this module exists:
//! - `agy models` takes ~4s on cold network, so menu inspection must never block on it.
//! - `agy 1.5.32` accepts CLI slugs (`gemini-4-carbon-high`) for `--model` while its
//!   statusLine emits display labels (`Gemini 4 Carbon (High)`). Keeping one canonical
//!   catalog table eliminates ad-hoc string mismatches across launch, HUD, and confirmation.
//! - Under multi-card cold boot, an initial `agy login --status` check can time out.
//!   Cards stay recoverable via on-demand identity checks instead of locking permanently.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, OnceLock, atomic::{AtomicU64, Ordering}},
    time::{Duration, Instant, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::{
    antigravity_catalog,
    antigravity_launch::{self, LaunchInput, LaunchMode, LaunchPlan, OFFICIAL, OAUTH, PermissionMode as AntigravityPermission},
    host::LaunchOptions,
    owner::ShellOwner,
};
use matou_native_core::provider_config::{AgentRoute, AgentTarget};

const READY_TTL: Duration = Duration::from_secs(10 * 60);
const RETRY_TTL: Duration = Duration::from_secs(30);
const OAUTH_REFRESH_AFTER: Duration = Duration::from_secs(30);
const OAUTH_UNAVAILABLE_TTL: Duration = Duration::from_secs(15);
const DISK_CATALOG_FILE: &str = "agy-official-models-cache.json";
const EFFORT_ORDER: [&str; 6] = ["none", "low", "medium", "high", "xhigh", "max"];
const GEMINI_DEFAULT_WINDOW: u64 = 1_048_576;
const CLAUDE_55_DEFAULT_WINDOW: u64 = 1_000_000;
const FALLBACK_UNKNOWN_WINDOW: u64 = 200_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OfficialModel {
    pub slug: String,
    pub display_name: String,
    pub family_id: String,
    pub family_name: String,
    pub effort: Option<String>,
    pub context_window: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OfficialFamily {
    pub id: String,
    pub display_name: String,
    /// Ordered effort levels -> exact CLI slug (empty for fixed-effort models).
    pub efforts: Vec<(String, String)>,
    /// Default CLI slug used when switching to this family without a remembered effort.
    pub default_slug: String,
    pub context_window: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OfficialCatalog {
    pub models: Vec<OfficialModel>,
    pub families: Vec<OfficialFamily>,
}

impl OfficialCatalog {
    pub(crate) fn is_empty(&self) -> bool {
        self.models.is_empty()
    }

    pub(crate) fn parse(output: &str) -> Option<Self> {
        let pairs: Vec<(&str, &str)> = output.lines().filter_map(parse_model_line).collect();
        Self::from_pairs(pairs)
    }

    fn from_pairs<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Option<Self> {
        let mut models = Vec::new();
        let mut seen = HashSet::new();
        for (slug, raw_label) in pairs {
            if !seen.insert(slug.to_owned()) {
                continue;
            }
            let display_name = if raw_label.is_empty() {
                slug.to_owned()
            } else {
                raw_label.to_owned()
            };
            let effort = extract_effort(slug);
            let family_id = match effort {
                Some(level) => slug[..slug.len() - level.len() - 1].to_owned(),
                None => slug.to_owned(),
            };
            let family_name = strip_effort_suffix(&display_name, effort);
            let context_window = known_official_window(slug);
            models.push(OfficialModel {
                slug: slug.to_owned(),
                display_name,
                family_id,
                family_name,
                effort: effort.map(str::to_owned),
                context_window,
            });
        }
        if models.is_empty() {
            return None;
        }
        let families = build_families(&models);
        Some(Self { models, families })
    }

    /// Resolve by either CLI slug (`gemini-4-neon-high`) or statusLine display label
    /// (`Gemini 4 Neon (High)`).
    pub(crate) fn find(&self, id_or_display: &str) -> Option<&OfficialModel> {
        self.models
            .iter()
            .find(|m| m.slug == id_or_display || m.display_name == id_or_display)
    }

    pub(crate) fn family_for(&self, id_or_display: &str) -> Option<&OfficialFamily> {
        let entry = self.find(id_or_display)?;
        self.families.iter().find(|f| f.id == entry.family_id)
    }

    pub(crate) fn family_by_id(&self, family_id: &str) -> Option<&OfficialFamily> {
        self.families.iter().find(|f| f.id == family_id)
    }

    pub(crate) fn canonical_slug<'a>(&'a self, id_or_display: &'a str) -> &'a str {
        self.find(id_or_display)
            .map(|m| m.slug.as_str())
            .unwrap_or(id_or_display)
    }

    pub(crate) fn display_for<'a>(&'a self, id_or_display: &'a str) -> &'a str {
        self.find(id_or_display)
            .map(|m| m.display_name.as_str())
            .unwrap_or(id_or_display)
    }

    pub(crate) fn effort_slug(&self, current_id: &str, level: &str) -> Option<&OfficialModel> {
        let family = self.family_for(current_id)?;
        let slug = family
            .efforts
            .iter()
            .find(|(effort, _)| effort == level)
            .map(|(_, slug)| slug.as_str())?;
        self.find(slug)
    }

    pub(crate) fn family_target_for_effort(
        &self,
        family: &OfficialFamily,
        remembered: Option<&str>,
    ) -> Option<&OfficialModel> {
        if let Some(level) = remembered
            && let Some((_, slug)) = family.efforts.iter().find(|(effort, _)| effort == level)
            && let Some(model) = self.find(slug)
        {
            return Some(model);
        }
        self.find(&family.default_slug)
    }

    pub(crate) fn route_for(&self, id_or_display: &str, fallback_window: Option<u64>) -> Option<AgentRoute> {
        let entry = self.find(id_or_display)?;
        let capacity = fallback_window
            .filter(|w| *w > 0 && entry.context_window == FALLBACK_UNKNOWN_WINDOW)
            .unwrap_or(entry.context_window);
        Some(AgentRoute {
            thinking_switch: false,
            upstream_protocol: None,
            via_chat: false,
            target: antigravity_launch::official_target(&entry.slug),
            endpoint: OFFICIAL.into(),
            capacity,
            api_key: String::new(),
            effort: None,
            compaction: None,
            context_window: None,
        })
    }
}

fn parse_model_line(line: &str) -> Option<(&str, &str)> {
    let line = line.trim().trim_start_matches(['-', '*', '•']).trim_start();
    let (slug, label) = line
        .split_once('\t')
        .or_else(|| line.split_once("  "))
        .or_else(|| line.split_once(" - "))
        .unwrap_or((line, ""));
    let slug = slug.trim_end();
    (slug.contains('-')
        && slug.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')))
    .then_some((slug, label.trim()))
}

fn extract_effort(slug: &str) -> Option<&'static str> {
    if slug.starts_with("gemini-pro-orchestrator") {
        return None;
    }
    EFFORT_ORDER
        .into_iter()
        .find(|level| slug.strip_suffix(level).is_some_and(|prefix| prefix.ends_with('-')))
}

fn strip_effort_suffix(display_name: &str, effort: Option<&str>) -> String {
    let Some(level) = effort else {
        return display_name.to_owned();
    };
    let trimmed = display_name.trim_end();
    if let Some(open) = trimmed.rfind('(')
        && trimmed.ends_with(')')
    {
        let inside = trimmed[open + 1..trimmed.len() - 1].trim();
        if inside.eq_ignore_ascii_case(level) {
            return trimmed[..open].trim_end().to_owned();
        }
    }
    display_name.to_owned()
}

fn known_official_window(slug: &str) -> u64 {
    if slug.starts_with("gemini-4-")
        || slug.starts_with("gemini-helium-")
        || slug.starts_with("gemini-3.")
        || slug.starts_with("gemini-2.5-")
        || slug.starts_with("gemini-pro-orchestrator")
    {
        GEMINI_DEFAULT_WINDOW
    } else if slug.starts_with("claude-opus-5-5") || slug.starts_with("claude-sonnet-5-5") {
        CLAUDE_55_DEFAULT_WINDOW
    } else {
        FALLBACK_UNKNOWN_WINDOW
    }
}

fn build_families(models: &[OfficialModel]) -> Vec<OfficialFamily> {
    let mut order: Vec<String> = Vec::new();
    let mut grouped: BTreeMap<String, Vec<&OfficialModel>> = BTreeMap::new();
    for m in models {
        if !grouped.contains_key(&m.family_id) {
            order.push(m.family_id.clone());
        }
        grouped.entry(m.family_id.clone()).or_default().push(m);
    }
    let mut families = Vec::with_capacity(order.len());
    for family_id in order {
        let Some(entries) = grouped.get(&family_id) else {
            continue;
        };
        let first = entries[0];
        let mut efforts: Vec<(String, String)> = entries
            .iter()
            .filter_map(|m| m.effort.as_ref().map(|e| (e.clone(), m.slug.clone())))
            .collect();
        efforts.sort_by_key(|(effort, _)| {
            EFFORT_ORDER
                .iter()
                .position(|known| known == effort)
                .unwrap_or(EFFORT_ORDER.len())
        });
        let default_slug = efforts
            .iter()
            .find(|(e, _)| e == "high")
            .or_else(|| efforts.iter().find(|(e, _)| e == "medium"))
            .or_else(|| efforts.first())
            .map(|(_, slug)| slug.clone())
            .unwrap_or_else(|| first.slug.clone());
        let context_window = entries
            .iter()
            .map(|m| m.context_window)
            .min()
            .unwrap_or(FALLBACK_UNKNOWN_WINDOW);
        families.push(OfficialFamily {
            id: family_id,
            display_name: first.family_name.clone(),
            efforts,
            default_slug,
            context_window,
        });
    }
    families
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct FileStamp {
    exists: bool,
    len: u64,
    modified_nanos: u128,
}

impl FileStamp {
    fn of(path: &Path) -> Self {
        match fs::metadata(path) {
            Ok(meta) => Self {
                exists: true,
                len: meta.len(),
                modified_nanos: meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos()),
            },
            Err(_) => Self::default(),
        }
    }
}

fn next_disk_tmp_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

/// Process-wide non-blocking cache for `agy login --status` / `--version`,
/// keyed by executable stamp and local auth file stamps so CLI upgrades or
/// `agy login`/`agy logout` invalidate immediately.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct OAuthKey {
    executable: PathBuf,
    exe_stamp: FileStamp,
    profile_dir: PathBuf,
    auth_stamps: (FileStamp, FileStamp, FileStamp),
}

impl OAuthKey {
    fn from_paths(executable: &Path, shell_home: &Path) -> Self {
        let profile_dir = shell_home.join(".gemini");
        Self {
            executable: executable.to_path_buf(),
            exe_stamp: FileStamp::of(executable),
            auth_stamps: (
                FileStamp::of(&profile_dir.join("oauth_creds.json")),
                FileStamp::of(&profile_dir.join("google_accounts.json")),
                FileStamp::of(&profile_dir.join("antigravity-unified-session")),
            ),
            profile_dir,
        }
    }
}

enum OAuthEntry {
    Probing,
    Ready {
        digest: String,
        checked_at: Instant,
        refreshing: bool,
    },
    Unavailable {
        checked_at: Instant,
    },
}

struct SharedOAuthCache {
    entries: Mutex<HashMap<OAuthKey, OAuthEntry>>,
    ready: Condvar,
}

fn oauth_cache() -> &'static SharedOAuthCache {
    static CACHE: OnceLock<SharedOAuthCache> = OnceLock::new();
    CACHE.get_or_init(|| SharedOAuthCache {
        entries: Mutex::new(HashMap::new()),
        ready: Condvar::new(),
    })
}

/// Record an already-verified live OAuth probe result into the process-wide cache.
pub(crate) fn record_oauth_identity(executable: &Path, shell_home: &Path, digest: Option<&str>) {
    let key = OAuthKey::from_paths(executable, shell_home);
    let cache = oauth_cache();
    let entry = match digest {
        Some(d) => OAuthEntry::Ready {
            digest: d.to_owned(),
            checked_at: Instant::now(),
            refreshing: false,
        },
        None => OAuthEntry::Unavailable {
            checked_at: Instant::now(),
        },
    };
    cache
        .entries
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, entry);
    cache.ready.notify_all();
}

/// Always run a live `agy --version` + `agy login --status` probe and refresh the cache.
/// Required for restart-based cross-provider switches and cold-boot self-healing.
pub(crate) fn live_oauth_identity(plan: &LaunchPlan, shell_home: &Path) -> Option<String> {
    let digest = plan.oauth_identity_with_budget(Duration::from_secs(3));
    record_oauth_identity(&plan.executable, shell_home, digest.as_deref());
    digest
}

fn spawn_oauth_refresh(
    key: OAuthKey,
    probe_plan: LaunchPlan,
    shell_home: PathBuf,
    data_root: Option<PathBuf>,
) {
    let _ = std::thread::Builder::new()
        .name("agy-oauth-probe".into())
        .spawn(move || {
            let digest = probe_plan.oauth_identity_with_budget(Duration::from_secs(3));
            let cache = oauth_cache();
            let entry = match &digest {
                Some(d) => OAuthEntry::Ready {
                    digest: d.clone(),
                    checked_at: Instant::now(),
                    refreshing: false,
                },
                None => OAuthEntry::Unavailable {
                    checked_at: Instant::now(),
                },
            };
            cache
                .entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, entry);
            cache.ready.notify_all();
            if let (Some(d), Some(root)) = (digest.as_deref(), data_root.as_deref()) {
                let _ = lookup_or_refresh_catalog(&probe_plan, &shell_home, root, d);
            }
        });
}

/// Warm OAuth identity and official model catalog off the main host event loop.
pub(crate) fn warm_oauth_and_catalog(plan: &LaunchPlan, shell_home: &Path, data_root: &Path) {
    let key = OAuthKey::from_paths(&plan.executable, shell_home);
    let cache = oauth_cache();
    let mut guard = cache.entries.lock().unwrap_or_else(|e| e.into_inner());
    match guard.get(&key) {
        Some(OAuthEntry::Ready { digest, .. }) => {
            let digest = digest.clone();
            drop(guard);
            let _ = lookup_or_refresh_catalog(plan, shell_home, data_root, &digest);
            return;
        }
        Some(OAuthEntry::Probing) => return,
        Some(OAuthEntry::Unavailable { checked_at })
            if checked_at.elapsed() < OAUTH_UNAVAILABLE_TTL =>
        {
            return;
        }
        _ => {}
    }
    guard.insert(key.clone(), OAuthEntry::Probing);
    drop(guard);
    spawn_oauth_refresh(
        key,
        plan.clone_for_status_probe(),
        shell_home.to_path_buf(),
        Some(data_root.to_path_buf()),
    );
}

/// Fast non-blocking OAuth identity lookup for menu inspection and in-place switches.
/// Uses stale-while-revalidate caching so repeated UI clicks never block on `agy login --status`.
pub(crate) fn lookup_oauth_identity(
    plan: &LaunchPlan,
    shell_home: &Path,
    data_root: &Path,
    known_digest: Option<&str>,
) -> Option<String> {
    let key = OAuthKey::from_paths(&plan.executable, shell_home);
    let cache = oauth_cache();
    let mut guard = cache.entries.lock().unwrap_or_else(|e| e.into_inner());
    match guard.get_mut(&key) {
        Some(OAuthEntry::Ready {
            digest,
            checked_at,
            refreshing,
        }) => {
            let digest = digest.clone();
            let needs_refresh = checked_at.elapsed() >= OAUTH_REFRESH_AFTER && !*refreshing;
            if needs_refresh {
                *refreshing = true;
            }
            drop(guard);
            if needs_refresh {
                spawn_oauth_refresh(
                    key,
                    plan.clone_for_status_probe(),
                    shell_home.to_path_buf(),
                    Some(data_root.to_path_buf()),
                );
            }
            return Some(digest);
        }
        Some(OAuthEntry::Unavailable { checked_at })
            if checked_at.elapsed() < OAUTH_UNAVAILABLE_TTL =>
        {
            return None;
        }
        Some(OAuthEntry::Probing) => {
            if let Some(known) = known_digest {
                return Some(known.to_owned());
            }
            // Wait for the already in-flight probe instead of spawning a duplicate subprocess.
            let deadline = Instant::now() + Duration::from_secs(4);
            while matches!(guard.get(&key), Some(OAuthEntry::Probing)) {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    return None;
                };
                let (next_guard, wait_res) = cache
                    .ready
                    .wait_timeout(guard, rem)
                    .unwrap_or_else(|e| e.into_inner());
                guard = next_guard;
                if wait_res.timed_out() {
                    break;
                }
            }
            return match guard.get(&key) {
                Some(OAuthEntry::Ready { digest, .. }) => Some(digest.clone()),
                _ => None,
            };
        }
        _ => {}
    }
    guard.insert(key.clone(), OAuthEntry::Probing);
    drop(guard);

    if let Some(known) = known_digest {
        spawn_oauth_refresh(
            key,
            plan.clone_for_status_probe(),
            shell_home.to_path_buf(),
            Some(data_root.to_path_buf()),
        );
        return Some(known.to_owned());
    }

    // Cold gateway-only card with no prior identity yet: probe once and cache the result.
    let digest = plan.oauth_identity_with_budget(Duration::from_secs(3));
    let entry = match &digest {
        Some(d) => OAuthEntry::Ready {
            digest: d.clone(),
            checked_at: Instant::now(),
            refreshing: false,
        },
        None => OAuthEntry::Unavailable {
            checked_at: Instant::now(),
        },
    };
    cache
        .entries
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, entry);
    cache.ready.notify_all();
    digest
}

/// Process-wide non-blocking cache for `agy models`, keyed by `(executable, profile_dir, oauth_digest)`.
/// Never blocks the host event loop; spawns at most one background worker per key.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    executable: PathBuf,
    exe_stamp: FileStamp,
    profile_dir: PathBuf,
    oauth_digest: String,
}

enum CacheEntry {
    Loading,
    Ready {
        catalog: Arc<OfficialCatalog>,
        fetched_at: Instant,
        refreshing: bool,
    },
    Unavailable {
        failed_at: Instant,
    },
}

pub(crate) enum CatalogLookup {
    Ready(Arc<OfficialCatalog>),
    Loading,
    Unavailable,
}

struct SharedCache {
    entries: Mutex<HashMap<CacheKey, CacheEntry>>,
    revision: Mutex<u64>,
}

fn global_cache() -> &'static SharedCache {
    static CACHE: OnceLock<SharedCache> = OnceLock::new();
    CACHE.get_or_init(|| SharedCache {
        entries: Mutex::new(HashMap::new()),
        revision: Mutex::new(0),
    })
}

pub(crate) fn catalog_revision() -> u64 {
    *global_cache().revision.lock().unwrap_or_else(|e| e.into_inner())
}

fn load_disk_catalog(data_root: &Path, key: &CacheKey) -> Option<OfficialCatalog> {
    let raw = fs::read_to_string(data_root.join(DISK_CATALOG_FILE)).ok()?;
    let doc: Value = serde_json::from_str(&raw).ok()?;
    if doc["version"] != 1
        || doc["oauthDigest"].as_str() != Some(key.oauth_digest.as_str())
        || doc["executable"].as_str() != Some(key.executable.to_string_lossy().as_ref())
        || doc["exeLen"].as_u64() != Some(key.exe_stamp.len)
        || doc["exeModifiedNanos"].as_str() != Some(key.exe_stamp.modified_nanos.to_string().as_str())
    {
        return None;
    }
    let pairs: Vec<(&str, &str)> = doc["models"]
        .as_array()?
        .iter()
        .filter_map(|row| {
            let pair = row.as_array()?;
            Some((pair.first()?.as_str()?, pair.get(1)?.as_str()?))
        })
        .collect();
    OfficialCatalog::from_pairs(pairs)
}

fn save_disk_catalog(data_root: &Path, key: &CacheKey, catalog: &OfficialCatalog) {
    let models: Vec<Value> = catalog
        .models
        .iter()
        .map(|m| json!([m.slug, m.display_name]))
        .collect();
    let payload = json!({
        "version": 1,
        "oauthDigest": key.oauth_digest,
        "executable": key.executable.to_string_lossy(),
        "exeLen": key.exe_stamp.len,
        "exeModifiedNanos": key.exe_stamp.modified_nanos.to_string(),
        "models": models,
    });
    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return;
    };
    let target = data_root.join(DISK_CATALOG_FILE);
    let tmp = data_root.join(format!(
        ".{DISK_CATALOG_FILE}.{}-{}.tmp",
        std::process::id(),
        next_disk_tmp_seq()
    ));
    if fs::write(&tmp, bytes).is_ok() && fs::rename(&tmp, &target).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

/// Look up the cached official catalog, or trigger a background `agy models` fetch.
/// Uses a sanitized disk cache under `data_root` (stale-while-revalidate) so cold
/// restarts display the full model list immediately instead of blocking 4-5 seconds.
pub(crate) fn lookup_or_refresh_catalog(
    plan: &LaunchPlan,
    shell_home: &Path,
    data_root: &Path,
    oauth_digest: &str,
) -> CatalogLookup {
    let key = CacheKey {
        executable: plan.executable.clone(),
        exe_stamp: FileStamp::of(&plan.executable),
        profile_dir: shell_home.join(".gemini"),
        oauth_digest: oauth_digest.to_owned(),
    };
    let cache = global_cache();
    let mut guard = cache.entries.lock().unwrap_or_else(|e| e.into_inner());
    match guard.get_mut(&key) {
        Some(CacheEntry::Ready {
            catalog,
            fetched_at,
            refreshing,
        }) => {
            if fetched_at.elapsed() < READY_TTL || *refreshing {
                return CatalogLookup::Ready(Arc::clone(catalog));
            }
            let stale = Arc::clone(catalog);
            *refreshing = true;
            drop(guard);
            spawn_catalog_refresh(key, plan.clone_for_status_probe(), data_root.to_path_buf());
            return CatalogLookup::Ready(stale);
        }
        Some(CacheEntry::Loading) => return CatalogLookup::Loading,
        Some(CacheEntry::Unavailable { failed_at }) if failed_at.elapsed() < RETRY_TTL => {
            return CatalogLookup::Unavailable;
        }
        _ => {}
    }

    // Cold RAM cache: seed immediately from disk cache if available, then still
    // refresh in the background so added/removed models sync cleanly.
    if let Some(disk_catalog) = load_disk_catalog(data_root, &key) {
        let arc = Arc::new(disk_catalog);
        guard.insert(
            key.clone(),
            CacheEntry::Ready {
                catalog: Arc::clone(&arc),
                fetched_at: Instant::now()
                    .checked_sub(READY_TTL)
                    .unwrap_or_else(Instant::now),
                refreshing: true,
            },
        );
        drop(guard);
        spawn_catalog_refresh(key, plan.clone_for_status_probe(), data_root.to_path_buf());
        return CatalogLookup::Ready(arc);
    }

    guard.insert(key.clone(), CacheEntry::Loading);
    drop(guard);
    spawn_catalog_refresh(key, plan.clone_for_status_probe(), data_root.to_path_buf());
    CatalogLookup::Loading
}

fn spawn_catalog_refresh(key: CacheKey, probe_plan: LaunchPlan, data_root: PathBuf) {
    let _ = std::thread::Builder::new()
        .name("agy-official-models".into())
        .spawn(move || {
            let fetched = probe_plan
                .official_models_output()
                .ok()
                .and_then(|out| OfficialCatalog::parse(&out));
            let cache = global_cache();
            let mut entries = cache.entries.lock().unwrap_or_else(|e| e.into_inner());
            let mut changed = true;
            match fetched {
                Some(catalog) => {
                    save_disk_catalog(&data_root, &key, &catalog);
                    if let Some(CacheEntry::Ready { catalog: prev, .. }) = entries.get(&key)
                        && prev.as_ref() == &catalog
                    {
                        changed = false;
                    }
                    entries.insert(
                        key,
                        CacheEntry::Ready {
                            catalog: Arc::new(catalog),
                            fetched_at: Instant::now(),
                            refreshing: false,
                        },
                    );
                }
                None => {
                    if let Some(CacheEntry::Ready {
                        fetched_at,
                        refreshing,
                        ..
                    }) = entries.get_mut(&key)
                    {
                        // Keep serving the last known catalog when temporarily offline,
                        // retrying again after RETRY_TTL.
                        *refreshing = false;
                        *fetched_at = Instant::now()
                            .checked_sub(READY_TTL.saturating_sub(RETRY_TTL))
                            .unwrap_or_else(Instant::now);
                        changed = false;
                    } else {
                        entries.insert(
                            key,
                            CacheEntry::Unavailable {
                                failed_at: Instant::now(),
                            },
                        );
                    }
                }
            }
            drop(entries);
            if changed {
                *cache.revision.lock().unwrap_or_else(|e| e.into_inner()) += 1;
            }
        });
}

/// Build a status-only LaunchPlan for the card's native Google OAuth profile.
pub(crate) fn status_plan(
    owner: &ShellOwner,
    options: &LaunchOptions,
    cwd: &Path,
) -> Result<LaunchPlan> {
    let mut environment: BTreeMap<OsString, OsString> = owner.launch_environment();
    anyhow::ensure!(
        antigravity_catalog::catalog_root(&options.shell_home, &environment)
            == options.shell_home.join(".gemini/antigravity-cli"),
        "Unknown profile"
    );
    environment.insert("HOME".into(), options.shell_home.clone().into_os_string());
    antigravity_launch::prepare(LaunchInput {
        cwd,
        settings_path: None,
        model: None,
        permission: AntigravityPermission::Default,
        mode: LaunchMode::Fresh,
        inherited_environment: environment,
        run_environment: Default::default(),
    })
}

/// Self-heal a card whose initial cold-boot OAuth probe timed out.
/// Uses the existing live OAuth check and persists the confirmed digest onto the
/// running card so subsequent menu opens and first-turn bindings succeed immediately.
pub(crate) fn ensure_live_oauth_identity(
    owner: &mut ShellOwner,
    options: &LaunchOptions,
    cwd: &Path,
    session_id: &str,
) -> Option<(String, LaunchPlan)> {
    let plan = status_plan(owner, options, cwd).ok()?;
    if let Some(existing) = owner.agy_oauth_identity(session_id) {
        return Some((existing, plan));
    }
    let digest = live_oauth_identity(&plan, &options.shell_home)?;
    owner.confirm_agy_oauth(session_id, &digest);
    Some((digest, plan))
}

/// Build the `Google OAuth` (`官方订阅`) group entries for the model menu.
///
/// - When `OfficialCatalog` is ready: emits one clean row per model family (plus
///   populates `effortOptions`, `currentEffort`, and `officialEffortTargets` when
///   currently on an official model).
/// - When offline / catalog unavailable: gracefully falls back to the single observed
///   official model so sandboxed/offline tests and offline desktops still work.
pub(crate) fn populate_official_group(
    owner: &ShellOwner,
    session_id: &str,
    menu: &mut Value,
    catalog: Option<&OfficialCatalog>,
    catalog_loading: bool,
    current_official_model: Option<&str>,
    fallback_pair: Option<(&str, Option<u64>)>,
    fresh: bool,
    emit_empty_group: bool,
    used: u64,
    gateway_windows: &BTreeMap<String, u64>,
) {
    let mut rows = Vec::new();
    let mut current_family_id: Option<String> = None;
    let mut current_effort: Option<String> = None;
    let mut effort_options: Vec<String> = Vec::new();
    let mut effort_targets = serde_json::Map::new();
    let in_place = current_official_model.is_some()
        && matches!(menu["workStatus"].as_str(), Some("idle" | "error"))
        && menu["runId"]
            .as_str()
            .is_some_and(|run| owner.official_tui_ready(session_id, run));

    if let Some(catalog) = catalog
        && !catalog.is_empty()
    {
        let active_entry = current_official_model.and_then(|id| catalog.find(id));
        if let Some(active) = active_entry {
            current_family_id = Some(active.family_id.clone());
            current_effort = active.effort.clone();
            if let Some(family) = catalog.family_by_id(&active.family_id)
                && !family.efforts.is_empty()
            {
                for (level, slug) in &family.efforts {
                    if !gateway_windows.contains_key(slug) {
                        effort_options.push(level.clone());
                        effort_targets.insert(level.clone(), json!(slug));
                    }
                }
            }
        }
        for family in &catalog.families {
            let is_active_family = current_family_id.as_deref() == Some(family.id.as_str());
            let target_model = if is_active_family {
                active_entry
            } else {
                let remembered = owner
                    .card_effort(
                        session_id,
                        "antigravity",
                        &AgentTarget {
                            source: OAUTH.into(),
                            provider_id: String::new(),
                            model: family.id.clone(),
                        },
                    )
                    .ok()
                    .flatten()
                    .flatten();
                catalog.family_target_for_effort(family, remembered.as_deref())
            };
            let Some(chosen) = target_model else {
                continue;
            };
            if gateway_windows.contains_key(&chosen.slug) {
                continue;
            }
            let capacity = if is_active_family {
                fallback_pair
                    .and_then(|(_, w)| w)
                    .unwrap_or(chosen.context_window)
            } else {
                chosen.context_window
            };
            let fits = used < capacity;
            let mut row = json!({
                "id": chosen.slug,
                "displayName": family.display_name,
                "officialDisplay": chosen.display_name,
                "officialFamily": family.id,
                "effort": chosen.effort,
                "contextWindow": capacity,
                "fits": fits,
            });
            if in_place && fits {
                row["officialInPlace"] = json!(true);
            }
            rows.push(row);
        }
        // Keep the active official model visible even if it was absent from `agy models`.
        if let Some(active_id) = current_official_model
            && active_entry.is_none()
        {
            let cap = fallback_pair.and_then(|(_, w)| w);
            rows.insert(
                0,
                json!({
                    "id": active_id,
                    "displayName": active_id,
                    "contextWindow": cap,
                    "fits": cap.is_some_and(|w| used < w),
                }),
            );
        }
    } else if let Some((model, cap)) = fallback_pair {
        let mut entry = json!({
            "id": model,
            "contextWindow": cap,
        });
        if fresh {
            entry["fits"] = json!(cap.is_some_and(|w| used < w));
        }
        rows.push(entry);
    }

    if catalog_loading {
        menu["officialCatalogLoading"] = json!(true);
    }

    if !rows.is_empty() || fallback_pair.is_some() || emit_empty_group {
        let group = json!({
            "source": OAUTH,
            "providerId": "",
            "name": OFFICIAL,
            "endpoint": OFFICIAL,
            "models": rows,
        });
        if let Some(groups) = menu["groups"].as_array_mut() {
            groups.push(group);
        }
    }

    if current_official_model.is_some() && !effort_options.is_empty() {
        menu["effortOptions"] = json!(effort_options);
        menu["currentEffort"] = json!(current_effort);
        menu["officialEffortTargets"] = Value::Object(effort_targets);
        menu["officialEffortOnly"] = json!(true);
        if in_place {
            menu["hotEffort"] = json!(true);
        }
    }
}

/// Resolve an official target model for switching (either from live catalog or card's saved pair).
pub(crate) fn resolve_official_target(
    catalog: Option<&OfficialCatalog>,
    metadata: &Value,
    target: &AgentTarget,
    live_window: Option<u64>,
) -> Result<(AgentRoute, Option<String>)> {
    anyhow::ensure!(
        target.source == OAUTH && target.provider_id.is_empty() && !target.model.trim().is_empty(),
        "Invalid official target"
    );
    if let Some(catalog) = catalog
        && let Some(entry) = catalog.find(&target.model)
        && let Some(route) = catalog.route_for(&entry.slug, live_window)
    {
        return Ok((route, Some(entry.display_name.clone())));
    }
    let (model, capacity) =
        antigravity_launch::official_binding(metadata).context("Unknown official model or window")?;
    anyhow::ensure!(
        target.model == model
            || antigravity_launch::official_display_name(metadata) == Some(target.model.as_str()),
        "Subscription model changed"
    );
    let display = antigravity_launch::official_display_name(metadata).map(str::to_owned);
    Ok((
        AgentRoute {
            thinking_switch: false,
            upstream_protocol: None,
            via_chat: false,
            target: antigravity_launch::official_target(model),
            endpoint: OFFICIAL.into(),
            capacity,
            api_key: String::new(),
            effort: None,
            compaction: None,
            context_window: None,
        },
        display,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_AGY_MODELS: &str = "\
Fetching available models...
gemini-4-neon-high\tGemini 4 Neon (High)
gemini-4-neon-xhigh\tGemini 4 Neon (XHigh)
gemini-4-neon-medium\tGemini 4 Neon (Medium)
gemini-4-neon-low\tGemini 4 Neon (Low)
gemini-4-carbon-medium\tGemini 4 Carbon (Medium)
gemini-4-carbon-high\tGemini 4 Carbon (High)
gemini-4-carbon-low\tGemini 4 Carbon (Low)
gemini-4-hydrogen-high\tGemini 4 Hydrogen (High)
gemini-4-hydrogen-xhigh\tGemini 4 Hydrogen (XHigh)
gemini-4-hydrogen-medium\tGemini 4 Hydrogen (Medium)
gemini-4-hydrogen-low\tGemini 4 Hydrogen (Low)
gemini-pro-orchestrator-neon\tOrchestrator (Neon)
gemini-pro-orchestrator\tOrchestrator (Carbon)
gemini-pro-orchestrator-argon\tOrchestrator (Argon)
claude-opus-5-5-low\tClaude Opus 5.5 (Low)
claude-opus-5-5-medium\tClaude Opus 5.5 (Medium)
claude-opus-5-5-high\tClaude Opus 5.5 (High)
claude-sonnet-5-5-low\tClaude Sonnet 5.5 (Low)
claude-sonnet-5-5-medium\tClaude Sonnet 5.5 (Medium)
claude-sonnet-5-5-high\tClaude Sonnet 5.5 (High)
";

    #[test]
    fn parses_real_agy_models_into_ordered_families_and_efforts() {
        let catalog = OfficialCatalog::parse(SAMPLE_AGY_MODELS).unwrap();
        assert_eq!(catalog.models.len(), 20);
        assert_eq!(catalog.families.len(), 8);

        let neon = catalog.family_by_id("gemini-4-neon").unwrap();
        assert_eq!(neon.display_name, "Gemini 4 Neon");
        assert_eq!(neon.default_slug, "gemini-4-neon-high");
        assert_eq!(
            neon.efforts
                .iter()
                .map(|(e, _)| e.as_str())
                .collect::<Vec<_>>(),
            vec!["low", "medium", "high", "xhigh"]
        );

        let opus = catalog.family_by_id("claude-opus-5-5").unwrap();
        assert_eq!(opus.display_name, "Claude Opus 5.5");
        assert_eq!(opus.context_window, 1_000_000);
        assert_eq!(
            opus.efforts
                .iter()
                .map(|(e, _)| e.as_str())
                .collect::<Vec<_>>(),
            vec!["low", "medium", "high"]
        );

        let orch = catalog.family_by_id("gemini-pro-orchestrator-neon").unwrap();
        assert_eq!(orch.display_name, "Orchestrator (Neon)");
        assert!(orch.efforts.is_empty());
    }

    #[test]
    fn resolves_both_cli_slugs_and_statusline_display_labels() {
        let catalog = OfficialCatalog::parse(SAMPLE_AGY_MODELS).unwrap();
        assert_eq!(
            catalog.canonical_slug("Gemini 4 Carbon (High)"),
            "gemini-4-carbon-high"
        );
        assert_eq!(
            catalog.display_for("gemini-4-carbon-high"),
            "Gemini 4 Carbon (High)"
        );
        assert_eq!(
            catalog
                .effort_slug("Gemini 4 Neon (High)", "low")
                .unwrap()
                .slug,
            "gemini-4-neon-low"
        );
        assert_eq!(
            catalog
                .effort_slug("gemini-4-neon-high", "xhigh")
                .unwrap()
                .display_name,
            "Gemini 4 Neon (XHigh)"
        );
    }

    #[test]
    fn rejects_error_output_without_valid_models() {
        assert!(OfficialCatalog::parse("Fetching available models...\nNot signed in.").is_none());
    }

    #[test]
    fn disk_catalog_cache_roundtrips_and_invalidates_on_executable_change() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("agy");
        fs::write(&exe, "#!/bin/sh\necho 1.6.1\n").unwrap();
        let catalog = OfficialCatalog::parse(SAMPLE_AGY_MODELS).unwrap();
        let key = CacheKey {
            executable: exe.clone(),
            exe_stamp: FileStamp::of(&exe),
            profile_dir: dir.path().join(".gemini"),
            oauth_digest: "digest-a".into(),
        };
        save_disk_catalog(dir.path(), &key, &catalog);
        let loaded = load_disk_catalog(dir.path(), &key).expect("disk cache hit");
        assert_eq!(loaded, catalog);

        let wrong_digest = CacheKey {
            oauth_digest: "digest-b".into(),
            ..key.clone()
        };
        assert!(load_disk_catalog(dir.path(), &wrong_digest).is_none());

        // Changing the binary/script length invalidates the disk cache immediately.
        fs::write(&exe, "#!/bin/sh\necho 1.6.2-upgraded\n").unwrap();
        let upgraded = CacheKey {
            exe_stamp: FileStamp::of(&exe),
            ..key
        };
        assert!(load_disk_catalog(dir.path(), &upgraded).is_none());
    }

    #[test]
    fn oauth_identity_cache_invalidates_when_auth_files_change() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("agy");
        let gemini = dir.path().join(".gemini");
        fs::create_dir_all(&gemini).unwrap();
        fs::write(&exe, "#!/bin/sh\necho 1.6.1\n").unwrap();
        fs::write(gemini.join("oauth_creds.json"), r#"{"token":"first"}"#).unwrap();

        record_oauth_identity(&exe, dir.path(), Some("digest-one"));
        let key1 = OAuthKey::from_paths(&exe, dir.path());
        assert!(matches!(
            oauth_cache().entries.lock().unwrap().get(&key1),
            Some(OAuthEntry::Ready { digest, .. }) if digest == "digest-one"
        ));

        // Mutating oauth_creds.json produces a distinct cache key so stale identity is never reused.
        fs::write(
            gemini.join("oauth_creds.json"),
            r#"{"token":"second-account-longer"}"#,
        )
        .unwrap();
        let key2 = OAuthKey::from_paths(&exe, dir.path());
        assert_ne!(key1, key2);
        assert!(oauth_cache().entries.lock().unwrap().get(&key2).is_none());
    }
}
