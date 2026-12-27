use super::*;
use crate::protocol::{ModelOptions, OperationOutcome};

pub(super) struct Menu {
    pub(super) refresh_on_idle: bool,
    pub(super) model: ModelOptions,
    pub(super) effort: Option<ModelOptions>,
}

fn valid(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('/') && !s.chars().any(|c| c.is_control() || c.is_whitespace())
}

impl ClaudeAdapter {
    pub(super) fn idle(&self) -> bool {
        self.process.is_some()
            && self.terminal_error.is_none()
            && self.turn_id.is_none()
            && self.session_busy != Some(true)
            && !self.permissions.has_pending()
            && self.background.is_empty()
    }

    pub(super) fn catalog_supported(&self) -> bool {
        self.initialization
            .as_ref()
            .and_then(|v| v["models"].as_array())
            .is_some_and(|entries| entries.iter().any(|e| e.get("resolvedModel").is_some()))
    }
    // The menu displays resolved ids. Two aliases can point at the same model.
    fn catalog(&self) -> Option<Vec<(String, String)>> {
        self.model_source()?;
        let mut aliases = HashSet::new();
        let mut entries = vec![];
        for entry in self.initialization.as_ref()?["models"].as_array()? {
            let alias = entry["value"].as_str()?;
            let resolved = entry["resolvedModel"].as_str()?;
            if !valid(alias) || !valid(resolved) || !aliases.insert(alias) {
                return None;
            }
            if !entries
                .iter()
                .any(|(_, id): &(String, String)| id == resolved)
            {
                entries.push((alias.to_owned(), resolved.to_owned()));
            }
        }
        Some(entries)
    }

    pub(super) fn query_model(&mut self) -> Result<String, AdapterError> {
        let unavailable = || AdapterError::unsupported("claude_applied_model");
        self.menu = None;
        self.outcome = None;
        if !self.idle() || !self.pump_frames(Duration::ZERO)? || !self.idle() {
            return Err(unavailable());
        }
        let entries = self.catalog().ok_or_else(unavailable)?;
        let revision = self.grant_revision;
        let id = request_id();
        self.write(&ClaudeOutbound::ControlRequest {
            request_id: id.clone(),
            request: json!({"subtype":"get_settings"}),
        })?;
        let (reply, _) = self.wait_for_control_response(&id, self.control_timeout, None)?;
        if reply["subtype"] != "success"
            || !self.pump_frames(Duration::ZERO)?
            || !self.idle()
            || self.model_source.is_none()
            || revision != self.grant_revision
        {
            return Err(unavailable());
        }
        // Discard sources and effective settings. They may contain private environment data.
        let current = reply["response"]["applied"]["model"]
            .as_str()
            .filter(|s| valid(s))
            .ok_or_else(unavailable)?
            .to_owned();
        self.applied_image_model(&current, crate::host::provider_model_discovery::direct_flash_images);
        let all_ids: Vec<&str> = entries.iter().map(|(_, id)| id.as_str()).collect();
        let values = dedup_claude_role_menu_values(&all_ids, &current);
        if values.contains(&current) {
            let effort = self.efforts(&current, &reply["response"]["applied"]["effort"], &id);
            self.menu = Some(Menu {
                refresh_on_idle: false,
                effort,
                model: ModelOptions {
                    source: format!("claude:settings:{id}"),
                    option: "model".into(),
                    current: current.clone(),
                    values,
                },
            });
        }
        Ok(current)
    }

    fn efforts(&self, current: &str, applied: &Value, id: &str) -> Option<ModelOptions> {
        let value = applied.as_str()?;
        let mut levels = None;
        for entry in self.initialization.as_ref()?["models"]
            .as_array()?
            .iter()
            .filter(|m| m["resolvedModel"] == current)
        {
            if entry["supportsEffort"] != true {
                return None;
            }
            let mut values = Vec::new();
            for item in entry["supportedEffortLevels"].as_array()? {
                let level = item.as_str()?.to_owned();
                if !valid(&level) || values.contains(&level) {
                    return None;
                }
                values.push(level);
            }
            if !values.iter().any(|v| v == value)
                || levels.as_ref().is_some_and(|old| old != &values)
            {
                return None;
            }
            levels = Some(values);
        }
        Some(ModelOptions {
            source: format!("claude:effort:{id}"),
            option: "effort".into(),
            current: value.into(),
            values: levels?,
        })
    }

    pub(super) fn setting_request(
        &self,
        op: &CheckedOperation,
    ) -> Result<(Value, String), AdapterError> {
        let unsupported = || AdapterError::unsupported("claude_setting");
        if self.menu.as_ref().is_some_and(|m| m.refresh_on_idle) {
            return Err(unsupported());
        }
        if let CheckedAction::ClaudeSetEffort { effort } = op.action() {
            let options = self.reasoning_options().ok_or_else(unsupported)?;
            if options.source != op.source()
                || options.current == *effort
                || !options.values.contains(effort)
            {
                return Err(unsupported());
            }
            let model = self.model_options().ok_or_else(unsupported)?.current;
            return Ok((
                json!({"subtype":"apply_flag_settings","settings":{"effortLevel":effort}}),
                model,
            ));
        }
        let CheckedAction::ClaudeSetModel { model } = op.action() else {
            return Err(unsupported());
        };
        let readback = self.catalog_supported();
        let selected = if readback {
            self.selected_alias(op, model).ok_or_else(unsupported)?
        } else {
            // Earlier peers only grant acceptance. No public menu is published.
            let source = self.model_source().ok_or_else(unsupported)?;
            let models = self
                .initialization
                .as_ref()
                .and_then(|init| init["models"].as_array())
                .ok_or_else(unsupported)?;
            if source != op.source()
                || models
                    .iter()
                    .filter(|entry| entry["value"] == *model)
                    .count()
                    != 1
                || model.starts_with('/')
                || model.chars().any(|c| c.is_control() || c.is_whitespace())
            {
                return Err(unsupported());
            }
            model.clone()
        };
        Ok((
            json!({"subtype":"set_model","model":selected}),
            model.clone(),
        ))
    }

    pub(super) fn selected_alias(&self, op: &CheckedOperation, model: &str) -> Option<String> {
        let menu = self.model_options()?;
        if menu.current == model || menu.source != op.source() {
            return None;
        }
        self.catalog()?
            .into_iter()
            .find(|(_, id)| id == model)
            .map(|(alias, _)| alias)
    }

    pub(super) fn record_setting(
        &mut self,
        op: &CheckedOperation,
        requested: &str,
        accepted: bool,
    ) {
        use OperationOutcome::*;
        let mut result = if !accepted {
            Rejected
        } else {
            match self.query_model() {
                Ok(current) if current == requested => match op.action() {
                    CheckedAction::ClaudeSetEffort { effort } => match self.reasoning_options() {
                        Some(menu) if menu.current == *effort => Applied,
                        Some(_) => Mismatch,
                        None => Unknown,
                    },
                    _ => Applied,
                },
                Ok(_) => Mismatch,
                Err(_) => Unknown,
            }
        };
        if result == Applied
            && let CheckedAction::ClaudeSetEffort { effort } = op.action()
            && let Some(lease) = &self._subscriptions
            && let Some(raw_role) = requested.strip_prefix("matou-role/")
            && lease
                .gateway
                .set_session_effort(
                    matou_native_core::model_windows::without_context_suffix(raw_role),
                    Some(effort.clone()),
                )
                .is_err()
        {
            result = Unknown;
        }
        self.outcome = Some((
            op.op_id().into(),
            op.source().into(),
            op.action().clone(),
            result,
        ));
    }

    pub(super) fn checked_result(&self, op: &CheckedOperation) -> OperationOutcome {
        if let Some((id, source, action, result)) = &self.outcome
            && id == op.op_id()
            && source == op.source()
            && action == op.action()
            && op.check_connection(&self.live_meta()).is_ok()
        {
            return *result;
        }
        OperationOutcome::Unknown
    }
}

fn dedup_claude_role_menu_values(all_ids: &[&str], current: &str) -> Vec<String> {
    let current_base = current
        .starts_with("matou-role/")
        .then(|| matou_native_core::model_windows::without_context_suffix(current))
        .filter(|&base| base != current);
    all_ids
        .iter()
        .filter(|&&id| {
            if id == current || !id.starts_with("matou-role/") {
                return true;
            }
            if current_base == Some(id) {
                return false;
            }
            let base = matou_native_core::model_windows::without_context_suffix(id);
            base == id || !all_ids.contains(&base)
        })
        .map(|&id| id.to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::dedup_claude_role_menu_values;

    #[test]
    fn claude_role_menu_dedups_context_suffix_even_when_suffixed_role_is_current() {
        let all = [
            "matou-role/opus[1m]",
            "matou-role/opus",
            "matou-role/fable",
            "matou-role/sonnet",
            "matou-role/haiku",
        ];
        assert_eq!(
            dedup_claude_role_menu_values(&all, "matou-role/sonnet"),
            vec![
                "matou-role/opus",
                "matou-role/fable",
                "matou-role/sonnet",
                "matou-role/haiku",
            ]
        );
        assert_eq!(
            dedup_claude_role_menu_values(&all, "matou-role/opus[1m]"),
            vec![
                "matou-role/opus[1m]",
                "matou-role/fable",
                "matou-role/sonnet",
                "matou-role/haiku",
            ]
        );
        let suffix_only = ["matou-role/opus[1m]", "matou-role/sonnet"];
        assert_eq!(
            dedup_claude_role_menu_values(&suffix_only, "matou-role/sonnet"),
            vec!["matou-role/opus[1m]", "matou-role/sonnet"]
        );
    }
}
