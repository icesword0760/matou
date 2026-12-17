//! A local import starts an independent text continuation. Native session
//! ownership and the provider's account, tools and permissions never transfer.
use super::*;
use crate::conversation::continuation::TextHistory;

const IMPORT: &str = "hierarchy.import-session-text";
impl ShellOwner {
    // Import provenance lives on the original session.created receipt, not
    // in provider_bindings. The latter would claim a writer we do not own.
    pub(in crate::owner) fn imported_cards(
        &self,
        provider: &str,
        cwd: &str,
    ) -> Result<HashMap<String, (String, String)>> {
        let mut stmt=self.connection.prepare(
            "SELECT json_extract(d.request_hash,'$.original'),s.id,s.title
             FROM command_deduplication d JOIN domain_events e ON e.command_id=d.command_id
             JOIN sessions s ON s.id=e.session_id
             JOIN tasks t ON t.id=s.task_id JOIN workspaces w ON w.id=t.workspace_id
             WHERE d.command_type=? AND e.event_type='session.created' AND s.cwd=?
               AND s.archived_at IS NULL AND t.archived_at IS NULL AND w.archived_at IS NULL
               AND json_extract(d.request_hash,'$.provider')=? AND json_extract(d.request_hash,'$.cwd')=s.cwd
               AND s.kind=?")?;
        let rows = stmt.query_map(rusqlite::params![IMPORT, cwd, provider, provider], |r| {
            Ok((r.get(0)?, (r.get(1)?, r.get(2)?)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn mark_text_imports(&self, list: &mut Value) {
        let provider = list["provider"].as_str().unwrap_or("claude-code");
        let Some(cwd) = list["cwd"].as_str() else {
            return;
        };
        let Ok(imported) = self.imported_cards(provider, cwd) else {
            return;
        };
        if imported.is_empty() {
            return;
        }
        if let Some(sessions) = list["sessions"].as_array_mut() {
            for row in sessions {
                if let Some((id, title)) = row["providerSessionId"]
                    .as_str()
                    .and_then(|k| imported.get(k))
                {
                    row["importedCard"] = json!({"sessionId":id,"title":title});
                }
            }
        }
    }

    pub(crate) fn import_conversation_text(
        &mut self,
        root: &Path,
        mut input: canvas::CreateShellSiblingInput,
        ids: &canvas::CanvasIds,
        messages: &canvas::CanvasMessages<'_>,
        history: &TextHistory,
    ) -> Result<Value> {
        let source = self
            .session(&input.source_session_id)?
            .filter(|s| s.archived_at.is_none())
            .context("原画布已变化。")?;
        let cwd = PathBuf::from(&source.cwd);
        ensure!(
            cwd.is_absolute()
                && cwd.is_dir()
                && cwd.canonicalize()? == Path::new(&history.cwd).canonicalize()?,
            "原会话目录与目标卡片不一致，请在原项目中导入。"
        );
        let provider = match history.provider.as_str() {
            "codex" => ProviderId::Codex,
            "claude-code" => ProviderId::Claude,
            "antigravity" => ProviderId::Antigravity,
            "dsh" => ProviderId::Dsh,
            _ => anyhow::bail!("不支持此会话来源。"),
        };
        let original = history.original.as_str();
        ensure!(
            !original.trim().is_empty()
                && original.len() <= 512
                && !original.chars().any(char::is_control)
                && !history.rows.is_empty()
                && history.rows.len() <= 128
                && history
                    .rows
                    .iter()
                    .all(|r| !r.text.trim().is_empty() && !r.text.contains('\0'))
                && history
                    .rows
                    .iter()
                    .map(|r| r.text.len() + 32)
                    .sum::<usize>()
                    <= 64 * 1024,
            "没有可导入的对话文字或内容超出预览范围。"
        );
        let writer =
            sessions::catalog_binding_owners(&self.connection, &history.provider, &[original])?;
        ensure!(writer.len() <= 1, "原会话被多张卡片占用。");
        let imported = self.imported_cards(&history.provider, &source.cwd)?;
        if let Some(id) = writer
            .first()
            .map(|(_, id, _)| id)
            .or_else(|| imported.get(original).map(|(id, _)| id))
        {
            let scene:String=self.connection.query_row(
                "SELECT m.scene_id FROM session_canvas_memberships m JOIN scenes sc ON sc.id=m.scene_id
                 WHERE m.session_id=? AND sc.archived_at IS NULL ORDER BY m.scene_id=? DESC LIMIT 1",
                rusqlite::params![id,input.scene_id],|r|r.get(0)).context("原卡片已离开画布。")?;
            return self.focus_session(&input.window_id, &scene, id, input.now, "无法定位原会话");
        }
        let redact = |s: &str| crate::handoff::git_context::redact(s, &[]);
        let title = history.display_title();
        if !title.is_empty() {
            input.title = Some(title.clone());
        }
        let mut record = ConversationModeRecord {
            conversation_mode: ConversationMode::Conversation,
            ..Default::default()
        };
        record.continuations.start(Cut {
            purpose: Purpose::Branch,
            provider,
            original: original.to_owned(),
            source: title,
            source_card: String::new(),
            cwd,
            rows: history
                .rows
                .iter()
                .cloned()
                .map(|mut row| {
                    row.text = redact(&row.text);
                    row
                })
                .collect(),
            checkpoint: None,
            partial: true,
            edit: String::new(),
            attachments: false,
        });
        record.save(root, &ids.session_id)?;
        let key = json!({"provider":history.provider,"original":original,"cwd":source.cwd});
        let profile = canvas::SessionSiblingProfile {
            kind: parse_handoff_profile(&history.provider)?,
            cwd: Some(&source.cwd),
            initial_options: None,
        };
        let result = canvas::create_session_sibling(
            &mut self.connection,
            &command(Uuid::new_v4().to_string(), IMPORT, key.to_string()),
            &input,
            ids,
            messages,
            input.now,
            &profile,
        );
        if result.is_err() {
            let _ = std::fs::remove_file(conversation_mode_path(root, &ids.session_id));
        }
        result
    }
}
