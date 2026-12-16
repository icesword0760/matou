//! Offline four-card fixture. Only the preset control seeds mode records.
use super::*;

pub(super) fn enabled(root: &Path) -> bool {
    #[cfg(all(unix, debug_assertions))]
    if let (Ok(home), Ok(run)) = (std::env::var("HOME"), std::env::var("MATOU_FOURCARDS_RUN"))
        && let Ok(run) = Uuid::parse_str(&run)
    {
        let owner = format!("{}-{run}", unsafe { libc::getppid() });
        return conversation::provider::fixtures_enabled()
            && matches!(
                std::env::var("MATOU_FOURCARDS").as_deref(),
                Ok("1" | "unseeded")
            )
            && [
                "MATOU_DISABLE_LIVE_EGRESS",
                "MATOU_TEST_COMPOSER_CLI",
                "MATOU_COMPOSER_V1",
            ]
            .iter()
            .all(|key| std::env::var(key).as_deref() == Ok("1"))
            && root == Path::new(&home).join("data")
            && std::fs::read_to_string(Path::new(&home).join(".fourcards"))
                .ok()
                .as_ref()
                == Some(&owner);
    }
    false
}

impl ShellOwner {
    // Shell siblings are inserted in creation order. Navigation and card
    // reordering must never reassign the provider.
    pub(super) fn fourcard_slot(&self, root: &Path, id: &str) -> Result<Option<usize>> {
        if std::env::var_os("MATOU_FOURCARDS").is_none() {
            return Ok(None);
        }
        ensure!(enabled(root), "private runtime required");
        let mut stmt = self
            .connection
            .prepare("SELECT id FROM sessions ORDER BY rowid")?;
        let ids = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ensure!(ids.len() == 4, "expected four siblings");
        Ok(Some(
            ids.iter().position(|v| v == id).context("unknown card")?,
        ))
    }

    pub(super) fn seed_fourcard_control(&self) -> Result<()> {
        // The shell demo normally resumes a made-up "session-a". Real adapters
        // need their own returned IDs. Seed the next private child with the
        // existing mode record only, never a production session binding.
        #[cfg(all(unix, debug_assertions, feature = "conversation-fake"))]
        if !self.closing
            && self.conversation_fixtures
            && std::env::var("MATOU_FOURCARDS").as_deref() == Ok("1")
        {
            let root = PathBuf::from(std::env::var("HOME")?).join("data");
            ensure!(enabled(&root));
            for (id, card) in &self.conversation_cards {
                ConversationModeRecord {
                    conversation_mode: ConversationMode::Conversation,
                    identity: card.identity.clone(),
                    fixture_kind: Some("shell".into()),
                    draft: Some(card.draft.clone()),
                    ..Default::default()
                }
                .save(&root, id)?;
            }
        }
        Ok(())
    }
}
pub(super) fn adapter(slot: usize) -> Result<(Option<String>, Option<String>)> {
    Ok(match slot {
        0 => (Some("claude".to_owned()), None),
        1 => (Some("codex".to_owned()), None),
        2 => (Some("dsh".to_owned()), None),
        3 => (None, Some("replace".to_owned())),
        _ => anyhow::bail!("unknown fixture card"),
    })
}
