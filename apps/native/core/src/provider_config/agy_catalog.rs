//! One profile has a single model namespace. No endpoints, keys or account data
//! belong in the generated rows. The sidecar records only rows we wrote.
use super::*;
use anyhow::bail;
use std::io::Write;

type Windows = BTreeMap<String, u64>;

// Compare only catalog inputs. In particular an unrelated edit must still
// work if a user's native settings require manual conflict resolution.
pub(super) fn inputs(state: &Value) -> Value {
    let settings = &state["agentSettings"]["antigravity"];
    let mut rows = vec![
        settings["default"].clone(),
        settings["allocation"]["rows"].clone(),
    ];
    for source in CLIS {
        for row in state["providers"][source].as_array().into_iter().flatten() {
            let managed = managed_subscription_catalog(row,"antigravity");
            let source = managed.as_ref().and_then(|r|r["cli"].as_str()).unwrap_or(source);
            let row = managed.as_ref().unwrap_or(row);
            let effective = agents::effective_provider(row);
            let row = effective.as_ref();
            let catalog =
                chat_fallback(row, "antigravity").or_else(|| upstream_fallback(row,"antigravity")).unwrap_or(&row["agentCatalogs"]["antigravity"]);
            if !catalog.is_null() {
                rows.push(json!([source, row["id"], catalog]));
            }
        }
    }
    Value::Array(rows)
}

fn assignments(state: &Value) -> &[Value] {
    let settings = &state["agentSettings"]["antigravity"];
    settings["allocation"]["rows"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(&settings["default"]))
}

pub(super) fn declarations(state: &Value) -> Result<Windows> {
    declarations_for(state, None, &Windows::new())
}

fn declarations_for(
    state: &Value,
    requested: Option<&AgentTarget>,
    owned: &Windows,
) -> Result<Windows> {
    let selected = assignments(state);
    let mut out = Windows::new();
    let mut limits = Windows::new();
    for source in CLIS {
        for row in state["providers"][source].as_array().into_iter().flatten() {
            let managed = managed_subscription_catalog(row,"antigravity");
            let source = managed.as_ref().and_then(|r|r["cli"].as_str()).unwrap_or(source);
            let row = managed.as_ref().unwrap_or(row);
            let effective = agents::effective_provider(row);
            let row = effective.as_ref();
            let chat = chat_fallback(row, "antigravity").or_else(|| upstream_fallback(row,"antigravity"));
            let cat = chat.unwrap_or(&row["agentCatalogs"]["antigravity"]);
            if cat.is_null() {
                continue;
            }
            ensure!(
                chat.is_some() || cat["protocol"] == "gemini",
                "Invalid agy protocol"
            );
            for model in cat["models"].as_array().context("Missing agy catalog")?.iter().filter(|m| is_chat_model(m)) {
                let id = model["id"]
                    .as_str()
                    .filter(|id| agents::valid_model(id))
                    .context("Invalid agy model")?;
                // Fresh cards have no binding yet. Keep previously published Chat
                // rows while still declared, so another launch cannot evict them.
                if (chat.is_some() || managed.is_some())
                    && !requested.is_some_and(|t| {
                        t.source == source && t.provider_id == row["id"] && t.model == id
                    })
                    && !owned.get(id).is_some_and(|n| model["contextWindow"] == *n)
                    && !selected
                        .iter()
                        .map(|r| &r["target"])
                        .chain([&state["agentSettings"]["antigravity"]["default"]["compaction"]])
                        .any(|t| {
                            t["providerId"] == row["id"]
                                && t["source"] == source
                                && t["model"] == id
                        })
                {
                    continue;
                }
                let max = model["contextWindow"]
                    .as_u64()
                    .filter(|v| *v > 0)
                    .context("Missing model capacity")?;
                ensure!(
                    limits.insert(id.into(), max).is_none_or(|v| v == max),
                    "同名型号 {id} 的目录容量不一致。"
                );
                let n = selected
                    .iter()
                    .find(|saved| {
                        let target = &saved["target"];
                        target["source"] == source
                            && target["providerId"] == row["id"]
                            && target["model"] == id
                    })
                    .and_then(|saved| saved["contextWindow"].as_u64())
                    .unwrap_or(max);
                ensure!(n > 0 && n <= max, "Invalid model window");
                ensure!(
                    out.insert(id.to_owned(), n).is_none_or(|old| old == n),
                    "同名型号 {id} 的上下文窗口冲突，请统一容量或改用不同型号 ID。"
                );
            }
        }
    }
    Ok(out)
}

// serde_json::Value silently drops earlier duplicate keys. Check all
// objects, including fields outside models, before allowing a rewrite.
fn parse_config(bytes: &[u8]) -> Result<Value> {
    use serde::de::{MapAccess, SeqAccess, Visitor};
    struct Keys;
    impl<'de> serde::Deserialize<'de> for Keys {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
            d.deserialize_any(Keys)
        }
    }
    impl<'de> Visitor<'de> for Keys {
        type Value = Self;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("configuration")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<Self, M::Error> {
            let mut seen = std::collections::HashSet::new();
            while let Some(key) = map.next_key::<String>()? {
                if !seen.insert(key) {
                    return Err(serde::de::Error::custom("duplicate key"));
                }
                map.next_value::<Keys>()?;
            }
            Ok(self)
        }
        fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> std::result::Result<Self, S::Error> {
            while seq.next_element::<Keys>()?.is_some() {}
            Ok(self)
        }
        fn visit_unit<E>(self) -> Result<Self, E> {
            Ok(self)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
            Ok(self)
        }
        fn visit_str<E>(self, _: &str) -> Result<Self, E> {
            Ok(self)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
            Ok(self)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
            Ok(self)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
            Ok(self)
        }
    }
    serde_json::from_slice::<Keys>(bytes)
        .ok()
        .context("Invalid or ambiguous Antigravity configuration")?;
    Ok(serde_json::from_slice(bytes)?)
}

fn checked(path: &Path, dir: bool) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            ensure!(
                if dir { m.is_dir() } else { m.is_file() },
                "Unsafe Antigravity config path"
            );
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                ensure!(
                    m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                    "Redirected Antigravity configuration"
                );
            }
            #[cfg(unix)]
            if !dir {
                use std::os::unix::fs::MetadataExt;
                ensure!(m.nlink() == 1, "Linked Antigravity configuration");
            }
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn check_tree(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute()
            && !path
                .components()
                .any(|c| c == std::path::Component::ParentDir),
        "Invalid configuration directory"
    );
    for ancestor in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        #[cfg(windows)]
        if !ancestor.is_absolute() {
            continue; // A drive prefix alone would inspect its current directory.
        }
        #[cfg(target_os = "macos")]
        if matches!(ancestor.to_str(), Some("/var" | "/tmp")) {
            continue; // macOS system aliases into /private.
        }
        if !checked(ancestor, true)? {
            break;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn open_regular(path: &Path, lock: bool) -> Result<fs::File> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::*;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(lock)
        .create(lock)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file owns a live handle, info is a writable output buffer.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    ensure!(
        info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) == 0
            && info.nNumberOfLinks == 1,
        "Unsafe Antigravity file"
    );
    Ok(file)
}

fn read_regular(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read;
    #[cfg(windows)]
    let file = open_regular(path, false)?;
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let info = file.metadata()?;
        ensure!(
            info.is_file() && info.nlink() == 1,
            "Unsafe Antigravity file"
        );
        file
    };
    let mut bytes = Vec::new();
    file.take(8 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 8 * 1024 * 1024,
        "Antigravity configuration too large"
    );
    Ok(bytes)
}

fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

fn atomic(path: &Path, value: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    file.write_all(value)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn declaration(id: &str, n: u64) -> Value {
    json!({"modelId":id,"displayName":id,"maxTokens":n,"maxOutputTokens":8192})
}

fn contains_private(v: &Value) -> bool {
    match v {
        Value::Object(obj) => obj.iter().any(|(key, v)| {
            let key = key.to_ascii_lowercase().replace(['-', '_'], "");
            [
                "gateway",
                "apikey",
                "credential",
                "password",
                "secret",
                "authorization",
                "cookie",
                "accesstoken",
                "refreshtoken",
                "oauth",
                "headers",
            ]
            .iter()
            .any(|k| key.contains(k))
                || key.ends_with("token")
                || matches!(key.as_str(), "auth" | "key" | "baseurl" | "endpoint")
                || contains_private(v)
        }),
        Value::Array(a) => a.iter().any(contains_private),
        _ => false,
    }
}

impl ProviderConfigStore {
    // Enable only after a native CLI has proven model limits, resume identity
    // and independent compression on this platform. Never infer from version alone.
    // macOS and Windows 11 x64 both passed the 1.5.30 CLI verification.
    pub const AGY_MANAGED: bool = cfg!(any(target_os = "macos", target_os = "windows"));

    pub fn with_agy_profile(mut self, home: &Path) -> Self {
        if Self::AGY_MANAGED {
            self.agy_profile = Some(home.join(".gemini"));
        }
        self
    }

    pub fn agy_catalog(&self, home: &Path, write: bool) -> Result<Windows> {
        ensure!(
            !write || Self::AGY_MANAGED,
            "Unverified Antigravity platform"
        );
        self.merge_catalog(&home.join(".gemini"), None, None, write)
    }

    pub fn agy_catalog_for(
        &self,
        home: &Path,
        target: &AgentTarget,
        write: bool,
    ) -> Result<Windows> {
        ensure!(
            !write || Self::AGY_MANAGED,
            "Unverified Antigravity platform"
        );
        self.merge_catalog(&home.join(".gemini"), None, Some(target), write)
    }

    pub(super) fn check_catalog_change(&self, before: &Value, after: &Value) -> Result<()> {
        if let Some(profile) = &self.agy_profile
            && *before != inputs(after)
        {
            self.merge_catalog(profile, Some(after), None, false)?;
        }
        Ok(())
    }

    fn merge_catalog(
        &self,
        profile: &Path,
        proposed: Option<&Value>,
        requested: Option<&AgentTarget>,
        write: bool,
    ) -> Result<Windows> {
        check_tree(profile)?;
        check_tree(&self.root)?;
        let folder = profile.join("config");
        for dir in [profile, &folder] {
            if !checked(dir, true)? && write {
                match fs::create_dir(dir) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e.into()),
                }
                checked(dir, true)?;
            }
        }
        let _lock = if folder.try_exists()? && (write || cfg!(unix)) {
            #[cfg(unix)]
            let lock = fs::File::open(&folder)?;
            // Windows LockFileEx needs a regular file, not a directory. Keep
            // the lock stable across config replacement and all Matou roots.
            #[cfg(windows)]
            let lock = open_regular(&folder.join(".matou-catalog.lock"), true)?;
            let start = std::time::Instant::now();
            loop {
                match lock.try_lock() {
                    Ok(()) => break,
                    Err(std::fs::TryLockError::WouldBlock)
                        if start.elapsed() < std::time::Duration::from_secs(1) =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(5))
                    }
                    Err(_) => bail!("Antigravity configuration is busy"),
                }
            }
            Some(lock)
        } else {
            None
        };
        let loaded;
        let state = match proposed {
            Some(state) => state,
            None => {
                loaded = self.read()?;
                &loaded
            }
        };
        let path = folder.join("config.json");
        let manifest = self.root.join("agy-model-ownership.json");
        let record = if checked(&manifest, false)? {
            parse_config(&read_regular(&manifest)?)?
        } else {
            json!({})
        };
        let read = || -> Result<Vec<u8>> {
            if checked(&path, false)? {
                read_regular(&path)
            } else {
                Ok(b"{}".to_vec())
            }
        };
        let bytes = read()?;
        // The files may be on different volumes. Never infer ownership just
        // because an external row happens to match. An interrupted publication
        // is recoverable only if the whole file matches one recorded state.
        let interrupted = record["pending"].is_object();
        let owned: Windows = if interrupted {
            let pending = &record["pending"];
            let actual = digest(&bytes);
            if pending["after"] == actual {
                serde_json::from_value(pending["next"].clone())?
            } else {
                ensure!(
                    pending["before"] == actual,
                    "共享目录写入中断后又被修改，请先核对配置。"
                );
                serde_json::from_value(pending["previous"].clone())?
            }
        } else {
            serde_json::from_value(record)?
        };
        let mut desired = declarations_for(state, requested, &owned)?;
        let selected = assignments(state);
        let mut pinned = Windows::new();
        let db = self.root.join("matou.sqlite");
        if db.try_exists()? {
            let db = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let mut q=db.prepare("SELECT metadata_json FROM provider_bindings WHERE provider='antigravity' AND resume_state<>'expired'")?;
            for text in q.query_map([], |r| r.get::<_, String>(0))? {
                let meta: Value = serde_json::from_str(&text?)?;
                if let Some(official) = meta["agentOfficial"]["model"].as_str() {
                    ensure!(!desired.contains_key(official), "官方和网关型号 ID 冲突。");
                }
                for (model, n) in meta["agentWindows"].as_object().into_iter().flatten() {
                    let n = n
                        .as_u64()
                        .filter(|v| *v > 0)
                        .context("Invalid bound window")?;
                    ensure!(
                        pinned.insert(model.clone(), n).is_none_or(|old| old == n),
                        "已有会话窗口不一致。"
                    );
                    let limit = desired.get_mut(model).context("已绑定的型号不能删除。")?;
                    ensure!(
                        *limit == n
                            || (!selected.iter().any(|row| row["target"]["model"] == *model)
                                && n < *limit),
                        "已有会话仍使用 {model} 的原窗口，不能更改或删除。"
                    );
                    *limit = n;
                }
            }
        }
        if desired.is_empty() && owned.is_empty() && !interrupted {
            return Ok(desired);
        }
        let mut config = parse_config(&bytes)?;
        ensure!(
            !contains_private(&config),
            "配置含独立网关或认证字段，拒绝重写。"
        );
        let list = config
            .as_object_mut()
            .context("Invalid config")?
            .entry("models")
            .or_insert(json!({}))
            .as_object_mut()
            .context("Invalid models")?
            .entry("list")
            .or_insert(json!([]))
            .as_array_mut()
            .context("Invalid model list")?;
        let mut rows = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for row in list.iter() {
            let id = row["modelId"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .context("Missing modelId")?;
            ensure!(seen.insert(id), "Duplicate unmanaged model ID");
            if let Some(old) = owned.get(id) {
                ensure!(
                    row == &declaration(id, *old),
                    "受管型号 {id} 已被外部修改，拒绝覆盖。"
                );
            } else if desired.contains_key(id) {
                bail!("型号 {id} 已由外部配置管理，拒绝覆盖。")
            } else {
                rows.push(row.clone());
            }
        }
        ensure!(
            owned.keys().all(|id| seen.contains(id.as_str())),
            "受管型号在外部被删除，拒绝重建。"
        );
        rows.extend(desired.iter().map(|(id, n)| declaration(id, *n)));
        // The CLI may reorder models while populating plugin defaults.
        // A matching catalog needs no rewrite, even if the order differs.
        if write && owned != desired {
            *list = rows;
            ensure!(
                read()? == bytes,
                "Antigravity configuration changed concurrently"
            );
            let next = serde_json::to_vec(&config)?;
            let intent = json!({"pending":{"previous":owned,"next":desired,"before":digest(&bytes),"after":digest(&next)}});
            atomic(&manifest, &serde_json::to_vec(&intent)?)?;
            ensure!(
                read()? == bytes,
                "Shared configuration changed before publication"
            );
            atomic(&path, &next)?;
        }
        if write && (interrupted || owned != desired) {
            atomic(&manifest, &serde_json::to_vec(&desired)?)?;
        }
        Ok(desired)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_catalog_rejects_redirected_ancestor_before_creating_profile() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        fs::create_dir_all(root.join("outside/home"))?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("outside"), root.join("alias"))?;
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let shell = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                .join("System32/WindowsPowerShell/v1.0/powershell.exe");
            let created = std::process::Command::new(shell)
                .current_dir(temp.path())
                .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
                .args(["-NoProfile", "-NonInteractive", "-Command",
                    "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path 'alias' -Target (Resolve-Path 'outside').Path | Out-Null"])
                .output()?;
            assert!(
                created.status.success(),
                "Junction fixture failed: {}",
                String::from_utf8_lossy(&created.stderr)
            );
            assert_eq!(fs::canonicalize(root.join("alias"))?, root.join("outside"));
        }
        let store = ProviderConfigStore::new(&root, ProviderConfigLocale::En);
        assert!(
            store
                .merge_catalog(
                    &root.join("alias/home/.gemini"),
                    Some(&json!({})),
                    None,
                    true
                )
                .is_err()
        );
        assert!(!root.join("outside/home/.gemini").exists());
        Ok(())
    }

    #[test]
    fn agy_catalog_retains_only_selected_chat_rows_across_launches() -> Result<()> {
        let root = tempfile::tempdir()?;
        let root_path = root.path().canonicalize()?;
        let profile = root_path.join(".gemini");
        let store = ProviderConfigStore::new(&root_path, ProviderConfigLocale::En);
        let path = profile.join("config/config.json");
        fs::create_dir_all(path.parent().unwrap())?;
        let external = json!({"modelId":"external","custom":true});
        fs::write(
            &path,
            serde_json::to_vec(&json!({"models":{"list":[external]}}))?,
        )?;
        let state = json!({"providers":{"codex":[
            {"id":"chat","agentCatalogs":{"dsh":{"protocol":"openai-completions","models":[
                {"id":"a","contextWindow":30000},{"id":"b","contextWindow":60000},
                {"id":"unused","contextWindow":10000},{"id":"external","contextWindow":20000}
            ]}}},
            {"id":"other","agentCatalogs":{"dsh":{"protocol":"openai-completions","models":[{"id":"a","contextWindow":90000}]}}}
        ]}});
        let select = |provider: &str, model: &str| AgentTarget {
            source: "codex".into(),
            provider_id: provider.into(),
            model: model.into(),
        };
        let publish = |target| store.merge_catalog(&profile, Some(&state), target, true);
        assert!(publish(None)?.is_empty());
        let a = select("chat", "a");
        let b = select("chat", "b");
        assert_eq!(publish(Some(&a))?.len(), 1);
        assert_eq!(publish(Some(&b))?.len(), 2);
        assert_eq!(publish(None)?.len(), 2);
        let before = fs::read(&path)?;
        assert_eq!(
            parse_config(&before)?["models"]["list"],
            json!([external, declaration("a", 30000), declaration("b", 60000)])
        );
        let other = select("other", "a");
        assert!(publish(Some(&other)).is_err());
        assert!(publish(Some(&select("chat", "external"))).is_err());
        assert_eq!(fs::read(&path)?, before);
        Ok(())
    }

    #[test]
    fn agy_catalog_isolated_publication_and_link_refusal() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let store = ProviderConfigStore::new(&root, ProviderConfigLocale::En);
        let profile = root.join(".gemini");
        let config = profile.join("config/config.json");
        let state = json!({"providers":{"codex":[{"id":"fixture","agentCatalogs":{"antigravity":{"protocol":"gemini","models":[{"id":"fixture","contextWindow":128000}]}}}]}});
        if !ProviderConfigStore::AGY_MANAGED {
            assert!(store.agy_catalog(&root, true).is_err());
            assert!(!profile.exists());
        }
        assert_eq!(
            store.merge_catalog(&profile, Some(&state), None, false)?["fixture"],
            128000
        );
        assert!(!profile.exists());
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    store
                        .merge_catalog(&profile, Some(&state), None, true)
                        .unwrap()
                });
            }
        });
        let bytes = fs::read(&config)?;
        assert_eq!(
            parse_config(&bytes)?["models"]["list"],
            json!([declaration("fixture", 128000)])
        );
        fs::hard_link(&config, root.join("outside"))?;
        assert!(
            store
                .merge_catalog(&profile, Some(&json!({})), None, true)
                .is_err()
        );
        assert_eq!(fs::read(&config)?, bytes);
        Ok(())
    }
}
