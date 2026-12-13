//! One profile has a single model namespace. No endpoints, keys or account data
//! belong in the generated rows. The sidecar records only rows we wrote.
use super::*;
use anyhow::bail;
use std::io::Write;

type Windows = BTreeMap<String, u64>;

// Compare only catalog inputs. In particular an unrelated edit must still
// work if a user's native settings require manual conflict resolution.
pub(super) fn inputs(state: &Value) -> Value {
    let mut rows = vec![state["agentSettings"]["antigravity"]["default"].clone()];
    for source in CLIS {
        for row in state["providers"][source].as_array().into_iter().flatten() {
            let catalog = &row["agentCatalogs"]["antigravity"];
            if !catalog.is_null() {
                rows.push(json!([source, row["id"], catalog]));
            }
        }
    }
    Value::Array(rows)
}

fn declarations(state: &Value) -> Result<Windows> {
    let saved = &state["agentSettings"]["antigravity"]["default"];
    let target = &saved["target"];
    let mut out = Windows::new();
    let mut limits = Windows::new();
    for source in CLIS {
        for row in state["providers"][source].as_array().into_iter().flatten() {
            let cat = &row["agentCatalogs"]["antigravity"];
            if cat.is_null() {
                continue;
            }
            ensure!(cat["protocol"] == "gemini", "Invalid agy protocol");
            for model in cat["models"].as_array().context("Missing agy catalog")? {
                let id = model["id"]
                    .as_str()
                    .filter(|id| agents::valid_model(id))
                    .context("Invalid agy model")?;
                let max = model["contextWindow"]
                    .as_u64()
                    .filter(|v| *v > 0)
                    .context("Missing model capacity")?;
                ensure!(
                    limits.insert(id.into(), max).is_none_or(|v| v == max),
                    "同名型号 {id} 的目录容量不一致。"
                );
                let selected = target["source"] == source
                    && target["providerId"] == row["id"]
                    && target["model"] == id;
                let n = if selected {
                    saved["contextWindow"].as_u64().unwrap_or(max)
                } else {
                    max
                };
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
    pub fn with_agy_profile(mut self, home: &Path) -> Self {
        if cfg!(target_os = "macos") {
            self.agy_profile = Some(home.join(".gemini"));
        }
        self
    }

    pub fn agy_catalog(&self, home: &Path, write: bool) -> Result<Windows> {
        self.merge_catalog(&home.join(".gemini"), None, write)
    }

    pub(super) fn check_catalog_change(&self, before: &Value, after: &Value) -> Result<()> {
        if let Some(profile) = &self.agy_profile
            && *before != inputs(after)
        {
            self.merge_catalog(profile, Some(after), false)?;
        }
        Ok(())
    }

    fn merge_catalog(
        &self,
        profile: &Path,
        proposed: Option<&Value>,
        write: bool,
    ) -> Result<Windows> {
        ensure!(
            profile.is_absolute()
                && !profile
                    .components()
                    .any(|c| c == std::path::Component::ParentDir),
            "Invalid profile"
        );
        checked(profile.parent().context("Missing home")?, true)?;
        checked(&self.root, true)?;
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
        let _lock = if folder.exists() {
            let lock = fs::File::open(&folder)?;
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
        let mut desired = declarations(state)?;
        let default = &state["agentSettings"]["antigravity"]["default"];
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
                        *limit == n || (default["target"]["model"] != *model && n < *limit),
                        "已有会话仍使用 {model} 的原窗口，不能更改或删除。"
                    );
                    *limit = n;
                }
            }
        }
        let path = folder.join("config.json");
        let manifest = self.root.join("agy-model-ownership.json");
        let record = if checked(&manifest, false)? {
            parse_config(&fs::read(&manifest)?)?
        } else {
            json!({})
        };
        if desired.is_empty() && record == json!({}) {
            return Ok(desired);
        }
        let read = || -> Result<Vec<u8>> {
            if checked(&path, false)? {
                Ok(fs::read(&path)?)
            } else {
                Ok(b"{}".to_vec())
            }
        };
        let bytes = read()?;
        let mut config = parse_config(&bytes)?;
        ensure!(
            !contains_private(&config),
            "配置含独立网关或认证字段，拒绝重写。"
        );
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
