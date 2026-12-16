//! Discovery only. The owner supplies authorized entries and a fresh generation
//! whenever the card, session, project, route, configuration or connection changes.
use super::super::events::ProviderId;
use std::collections::BTreeMap;
use crate::protocol::{CommandSource, DiscoveredCommand, Discovery};

/// Only matched provider announcements enter this projection. Never send paths or descriptions.
pub(crate) fn announced<'a>(
    items: impl Iterator<Item = (&'a str, CommandSource)>,
) -> std::sync::Arc<Discovery> {
    let mut entries = Vec::new();
    for (name, source) in items {
        if name.is_empty()
            || name.len() > 256
            || name
                .chars()
                .any(|c| !c.is_alphanumeric() && !matches!(c, '-' | '_' | ':' | '.'))
        {
            continue;
        }
        if entries.len() == 2048 {
            return std::sync::Arc::new(Discovery::Failed);
        }
        entries.push(DiscoveredCommand {
            skill_ticket: None,
            name: name.into(),
            source,
        });
    }
    std::sync::Arc::new(Discovery::Ready(entries))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Scope {
    pub(crate) provider: ProviderId,
    pub(crate) scope_id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Loading,
    Ready,
    Failed,
    Unsupported,
}

pub(crate) struct CatalogUpdate {
    pub(crate) scope: Scope,
    pub(crate) source: String,
    pub(crate) request_seq: u64,
    pub(crate) status: Status,
    pub(crate) entries: Vec<Entry>,
}

pub(crate) struct Entry {
    pub(crate) action_id: String,
    pub(crate) semantic: String,
    pub(crate) native_name: String,
    pub(crate) aliases: Vec<String>,
    /// None denotes a provider that can target only the effective native name.
    pub(crate) identity: Option<String>,
    pub(crate) version: String,
}

impl Entry {
    fn matches(&self, token: &str) -> bool {
        self.native_name == token || self.aliases.iter().any(|alias| alias == token)
    }
}

#[derive(Clone)]
pub(crate) struct Selection {
    scope: Scope,
    revision: u64,
    source: String,
    action_id: String,
    identity: Option<String>,
    version: String,
}

impl Selection {
    pub(crate) fn source(&self) -> &str {
        &self.source
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reject {
    NotReady,
    Unknown,
    Stale,
    Ambiguous,
    Unverified,
}

pub(crate) struct Catalog {
    scope: Scope,
    revision: u64,
    sources: BTreeMap<String, CatalogUpdate>,
    // Kept out of executable selections even if the spelling matches a control.
    announced: Option<std::sync::Arc<Discovery>>,
}

impl Catalog {
    pub(crate) fn new(scope: Scope) -> Self {
        Self {
            scope,
            revision: 0,
            sources: BTreeMap::new(),
            announced: None,
        }
    }

    pub(crate) fn replace_announcement(
        &mut self,
        scope: Scope,
        snapshot: Option<std::sync::Arc<Discovery>>,
    ) {
        self.replace_scope(scope);
        self.announced = snapshot;
        self.revision += 1;
    }

    pub(crate) fn announcement(&self) -> Option<&std::sync::Arc<Discovery>> {
        self.announced.as_ref()
    }

    pub(crate) fn mentions(&self, token: &str) -> bool {
        if let Some(Discovery::Ready(entries)) = self.announced.as_deref() {
            let prefix = if self.scope.provider == ProviderId::Codex {
                '$'
            } else {
                '/'
            };
            if let Some(name) = token.strip_prefix(prefix)
                && entries.iter().any(|entry| entry.name == name)
            {
                return true;
            }
        }
        !self.lookup(token).is_empty()
    }

    pub(crate) fn replace_scope(&mut self, scope: Scope) {
        if self.scope != scope {
            self.scope = scope;
            self.sources.clear();
            self.announced = None;
            self.revision += 1;
        }
    }

    pub(crate) fn status(&self, source: &str) -> Option<Status> {
        self.sources.get(source).map(|snapshot| snapshot.status)
    }

    /// Loading registers a new request and immediately revokes the old entries.
    /// Only one terminal result may complete that exact request.
    pub(crate) fn apply(&mut self, mut update: CatalogUpdate) -> bool {
        if update.scope != self.scope || update.source.trim().is_empty() {
            return false;
        }
        let current = self.sources.get(&update.source);
        if update.status == Status::Loading {
            if current.is_some_and(|s| s.request_seq >= update.request_seq) {
                return false;
            }
        } else if !current
            .is_some_and(|s| s.status == Status::Loading && s.request_seq == update.request_seq)
        {
            return false;
        }
        if update.status != Status::Ready {
            // A cached display list cannot keep a revoked source executable.
            update.entries = Vec::new();
        }
        self.sources.insert(update.source.clone(), update);
        self.revision += 1;
        true
    }

    fn has_incomplete_sources(&self) -> bool {
        self.sources
            .values()
            .any(|s| matches!(s.status, Status::Loading | Status::Failed))
    }

    /// Register all relevant sources first. Revalidate the returned selection
    /// with resolve immediately before use, since the catalog may change.
    pub(crate) fn select_typed(&self, token: &str) -> Result<Selection, Reject> {
        if self.has_incomplete_sources() {
            return Err(Reject::NotReady);
        }
        let mut hits = self.lookup(token).into_iter();
        let selected = hits.next().ok_or(Reject::Unknown)?;
        if hits.next().is_some() {
            return Err(Reject::Ambiguous);
        }
        self.resolve(&selected)?;
        Ok(selected)
    }

    /// Exact display candidates for explicit selection. Even a single visible
    /// hit may be incomplete. Use select_typed for typed tokens.
    pub(crate) fn lookup(&self, token: &str) -> Vec<Selection> {
        let mut hits = Vec::new();
        if token.trim().is_empty() {
            return hits;
        }
        for (source, snapshot) in &self.sources {
            for entry in snapshot.entries.iter().filter(|e| e.matches(token)) {
                hits.push(Selection {
                    scope: self.scope,
                    revision: self.revision,
                    source: source.clone(),
                    action_id: entry.action_id.clone(),
                    identity: entry.identity.clone(),
                    version: entry.version.clone(),
                });
            }
        }
        hits
    }

    pub(crate) fn resolve(&self, selected: &Selection) -> Result<&Entry, Reject> {
        if selected.scope != self.scope || selected.revision != self.revision {
            return Err(Reject::Stale);
        }
        let snapshot = self.sources.get(&selected.source).ok_or(Reject::Stale)?;
        let mut matches = snapshot
            .entries
            .iter()
            .filter(|e| e.action_id == selected.action_id && e.identity == selected.identity);
        let entry = matches.next().ok_or(Reject::Stale)?;
        if entry.version != selected.version {
            return Err(Reject::Stale);
        }
        if matches.next().is_some() {
            return Err(Reject::Ambiguous);
        }
        if entry.action_id.trim().is_empty()
            || entry.native_name.trim().is_empty()
            || entry.semantic.trim().is_empty()
            || entry.version.trim().is_empty()
            || entry
                .identity
                .as_ref()
                .is_some_and(|id| id.trim().is_empty())
        {
            return Err(Reject::Unverified);
        }
        if entry.identity.is_none() {
            // Even a unique alias may lead to an ambiguous native invocation.
            if self.has_incomplete_sources() {
                return Err(Reject::Unverified);
            }
            if self
                .sources
                .values()
                .flat_map(|s| &s.entries)
                .filter(|e| e.matches(&entry.native_name))
                .nth(1)
                .is_some()
            {
                return Err(Reject::Ambiguous);
            }
        }
        Ok(entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Status::*;

    const A: Scope = Scope {
        provider: ProviderId::Codex,
        scope_id: 1,
    };
    const B: Scope = Scope { scope_id: 2, ..A };

    fn skill() -> Entry {
        Entry {
            action_id: "review".into(),
            semantic: "skill".into(),
            native_name: "$review".into(),
            aliases: vec!["$check".into()],
            identity: Some("project/review".into()),
            version: "v1".into(),
        }
    }

    fn update(
        scope: Scope,
        source: &str,
        seq: u64,
        status: Status,
        entries: Vec<Entry>,
    ) -> CatalogUpdate {
        CatalogUpdate {
            scope,
            source: source.into(),
            request_seq: seq,
            status,
            entries,
        }
    }

    fn publish(c: &mut Catalog, source: &str, seq: u64, entries: Vec<Entry>) {
        assert!(c.apply(update(c.scope, source, seq, Loading, vec![])));
        assert!(c.apply(update(c.scope, source, seq, Ready, entries)));
    }

    #[test]
    fn typed_selection_waits_for_all_sources_even_with_a_stable_visible_hit() {
        let mut c = Catalog::new(A);
        publish(
            &mut c,
            "personal",
            1,
            vec![Entry {
                identity: Some("personal/review".into()),
                ..skill()
            }],
        );
        publish(&mut c, "project", 1, vec![skill()]);
        for token in ["$review", "$check"] {
            assert!(matches!(c.select_typed(token), Err(Reject::Ambiguous)));
        }

        for status in [Loading, Failed] {
            assert!(c.apply(update(A, "project", 2, status, vec![])));
            let visible = c.lookup("$review");
            assert_eq!(visible.len(), 1);
            assert_eq!(visible[0].source(), "personal");
            assert!(c.resolve(&visible[0]).is_ok());
            for token in ["$review", "$check", "$missing"] {
                assert!(matches!(c.select_typed(token), Err(Reject::NotReady)));
            }
        }

        publish(&mut c, "project", 3, vec![]);
        let chosen = c.select_typed("$check").unwrap();
        assert_eq!(chosen.source(), "personal");
        assert_eq!(c.resolve(&chosen).unwrap().native_name, "$review");
        assert!(matches!(c.select_typed("$missing"), Err(Reject::Unknown)));
        publish(&mut c, "project", 4, vec![skill()]);
        assert!(matches!(c.resolve(&chosen), Err(Reject::Stale)));
        assert!(matches!(c.select_typed("$review"), Err(Reject::Ambiguous)));
    }

    #[test]
    fn typed_selection_matches_whole_tokens_and_ignores_unsupported_sources() {
        let mut c = Catalog::new(A);
        publish(&mut c, "project", 1, vec![skill()]);
        publish(
            &mut c,
            "personal",
            1,
            vec![Entry {
                native_name: "$other".into(),
                aliases: vec!["$review".into()],
                ..skill()
            }],
        );
        assert!(matches!(c.select_typed("$review"), Err(Reject::Ambiguous)));
        assert_eq!(c.select_typed("$other").unwrap().source(), "personal");
        for status in [Loading, Unsupported] {
            assert!(c.apply(update(A, "personal", 2, status, vec![])));
        }
        let chosen = c.select_typed("$review").unwrap();
        assert_eq!(c.resolve(&chosen).unwrap().action_id, "review");
        for token in ["/review", "$rev", "$Review", "$review ", ""] {
            assert!(matches!(c.select_typed(token), Err(Reject::Unknown)));
        }
    }

    #[test]
    fn late_catalog_cannot_replace_project() {
        let mut catalog = Catalog::new(A);
        publish(&mut catalog, "project", 1, vec![skill()]);
        let old_a = catalog.lookup("$review")[0].clone();
        assert!(catalog.resolve(&old_a).is_ok());
        assert!(catalog.apply(update(A, "project", 2, Loading, vec![])));
        let late_a = update(A, "project", 2, Ready, vec![skill()]);
        catalog.replace_scope(B);
        assert!(catalog.lookup("$review").is_empty());
        assert!(catalog.apply(update(B, "project", 2, Loading, vec![])));
        assert!(!catalog.apply(late_a));
        assert!(catalog.apply(update(B, "project", 2, Ready, vec![skill()])));
        assert!(matches!(catalog.resolve(&old_a), Err(Reject::Stale)));
        assert!(catalog.resolve(&catalog.lookup("$review")[0]).is_ok());
    }

    #[test]
    fn missing_evidence_cannot_make_a_name_unique() {
        let mut c = Catalog::new(A);
        publish(
            &mut c,
            "project",
            1,
            vec![Entry {
                identity: None,
                ..skill()
            }],
        );
        assert!(c.apply(update(A, "personal", 1, Loading, vec![])));
        assert!(c.resolve(&c.lookup("$review")[0]).is_err());
        assert!(c.apply(update(A, "personal", 1, Failed, vec![])));
        assert!(c.resolve(&c.lookup("$review")[0]).is_err());
        publish(&mut c, "personal", 2, vec![]);
        assert!(c.resolve(&c.lookup("$review")[0]).is_ok());
    }

    #[test]
    fn provider_and_request_must_match_even_with_same_number() {
        let mut c = Catalog::new(A);
        let other = Scope {
            provider: ProviderId::Dsh,
            ..A
        };
        assert!(c.apply(update(A, "project", 1, Loading, vec![])));
        assert!(!c.apply(update(other, "project", 1, Ready, vec![skill()])));
        assert!(!c.apply(update(A, "project", 2, Ready, vec![skill()])));
        assert!(c.apply(update(A, "project", 1, Ready, vec![skill()])));
        let old = c.lookup("$review")[0].clone();
        let mut fresh = Catalog::new(other);
        publish(&mut fresh, "project", 1, vec![skill()]);
        assert!(matches!(fresh.resolve(&old), Err(Reject::Stale)));
    }

    #[test]
    fn refresh_revokes_only_its_source_and_distinguishes_empty_from_failure() {
        let mut c = Catalog::new(A);
        publish(&mut c, "project", 8, vec![skill()]);
        publish(&mut c, "personal", 1, vec![skill()]);
        let hits = c.lookup("$check");
        assert_eq!(hits.len(), 2);
        for hit in &hits {
            assert!(c.resolve(hit).is_ok());
        }
        assert_ne!(hits[0].source(), hits[1].source());
        assert!(c.apply(update(A, "project", 9, Loading, vec![])));
        assert_eq!(c.lookup("$review").len(), 1);
        assert!(matches!(c.resolve(&hits[0]), Err(Reject::Stale)));
        assert!(c.apply(update(A, "project", 10, Loading, vec![])));
        assert!(!c.apply(update(A, "project", 9, Ready, vec![skill()])));
        assert!(c.apply(update(A, "project", 10, Failed, vec![])));
        assert_eq!(c.status("project"), Some(Failed));
        assert!(!c.apply(update(A, "project", 10, Ready, vec![skill()])));
        assert!(!c.apply(update(A, "project", 9, Loading, vec![])));
        publish(&mut c, "project", 11, vec![]);
        assert_eq!(c.status("project"), Some(Ready));
        assert_eq!(c.lookup("$review")[0].source, "personal");
        assert!(c.apply(update(A, "personal", 2, Loading, vec![])));
        assert!(c.apply(update(A, "personal", 2, Unsupported, vec![])));
        assert!(c.lookup("$review").is_empty());
    }

    #[test]
    fn same_path_reinstall_cannot_retarget_selection() {
        let mut c = Catalog::new(A);
        publish(&mut c, "project", 1, vec![skill()]);
        let mut old = c.lookup("$review")[0].clone();
        publish(
            &mut c,
            "project",
            2,
            vec![Entry {
                version: "v2".into(),
                ..skill()
            }],
        );
        assert!(matches!(c.resolve(&old), Err(Reject::Stale)));
        old.revision = c.revision;
        assert!(matches!(c.resolve(&old), Err(Reject::Stale)));
        let mut current = c.lookup("$review")[0].clone();
        current.identity = Some("other".into());
        assert!(matches!(c.resolve(&current), Err(Reject::Stale)));
    }

    #[test]
    fn name_only_requires_unique_native_target_even_across_aliases() {
        let mut c = Catalog::new(A);
        let named = Entry {
            identity: None,
            ..skill()
        };
        publish(&mut c, "project", 1, vec![named]);
        for token in ["review", "/review", "$rev", "$Review", "$review "] {
            assert!(c.lookup(token).is_empty());
        }
        let hit = c.lookup("$check")[0].clone();
        assert_eq!(c.resolve(&hit).unwrap().semantic, "skill");
        publish(
            &mut c,
            "personal",
            1,
            vec![Entry {
                native_name: "$other".into(),
                aliases: vec!["$review".into()],
                ..skill()
            }],
        );
        assert_eq!(c.lookup("$review").len(), 2);
        assert!(matches!(
            c.resolve(&c.lookup("$check")[0]),
            Err(Reject::Ambiguous)
        ));
    }

    #[test]
    fn unsolicited_results_and_duplicate_identities_cannot_authorize_selection() {
        let mut c = Catalog::new(A);
        assert!(!c.apply(update(A, "project", 1, Ready, vec![skill()])));
        publish(&mut c, "project", 1, vec![skill(), skill()]);
        assert!(matches!(
            c.resolve(&c.lookup("$review")[0]),
            Err(Reject::Ambiguous)
        ));
    }

    #[test]
    fn cached_entries_cannot_survive_revocation() {
        let mut c = Catalog::new(A);
        publish(&mut c, "project", 1, vec![skill()]);
        for status in [Loading, Failed] {
            assert!(c.apply(update(A, "project", 2, status, vec![skill()])));
            assert_eq!(c.status("project"), Some(status));
            assert!(c.lookup("$review").is_empty());
        }
    }
}

#[test]
fn live_catalog_announcements_only_disambiguate_never_authorize() {
    let mut scope = Scope {
        provider: ProviderId::Claude,
        scope_id: 8,
    };
    let mut catalog = Catalog::new(scope);
    let snapshot = announced(
        ["plugin:review", "x/y", "a\n", "中文"]
            .into_iter()
            .map(|name| (name, CommandSource::Session)),
    );
    catalog.replace_announcement(scope, Some(snapshot.clone()));
    assert!(catalog.mentions("/plugin:review") && catalog.mentions("/中文"));
    assert!(!catalog.mentions("/x/y") && !catalog.mentions("$中文"));
    assert!(catalog.select_typed("/plugin:review").is_err());
    scope.provider = ProviderId::Codex;
    catalog.replace_scope(scope);
    assert!(!catalog.mentions("/plugin:review"));
    catalog.replace_announcement(scope, Some(snapshot));
    assert!(catalog.mentions("$中文") && !catalog.mentions("/中文"));
    assert!(catalog.select_typed("$中文").is_err());
}
