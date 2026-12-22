//! Managed Codex may defer SessionStart until input. Only accept settings
//! recorded by the resumed thread after this launch, before its next turn.
use super::*;

pub(super) struct Expected {
    approval: String,
    reviewer: &'static str,
    sandbox: String,
    profile: Option<&'static str>,
}

impl ShellOwner {
    pub(crate) fn expect_codex_permission(&mut self, id: &str, mode: &str) -> Result<()> {
        let Some(shell) = self.shells.get(id) else {
            return Ok(());
        };
        let Some(hook) = shell.hook.as_ref() else {
            return Ok(());
        };
        // Preserve native hook recovery for unmanaged sessions and custom titles.
        if hook.codex_model.is_none()
            || hook.codex_resume.is_none()
            || !hook.launch_metadata["providerSource"].is_string()
        {
            return Ok(());
        }
        let expected = match mode {
            "default" => {
                // Resolve CLI defaults with the same config root and parser as launch.
                let mut args = Vec::new();
                crate::codex_permissions::append_args(
                    &mut args,
                    None,
                    Path::new(&shell.cwd),
                    &self.launch_environment(),
                );
                let [_, approval, _, sandbox] = args.as_slice() else {
                    return Ok(());
                };
                Expected {
                    approval: approval.clone(),
                    sandbox: sandbox.clone(),
                    reviewer: "user",
                    profile: None,
                }
            }
            "readOnly" => Expected::explicit("read-only", Some(":read-only"), "user"),
            "askForApproval" => Expected::explicit("workspace-write", Some(":workspace"), "user"),
            "approveForMe" => Expected::explicit("workspace-write", None, "auto_review"),
            "fullAccess" => Expected {
                approval: "never".into(),
                sandbox: "danger-full-access".into(),
                reviewer: "user",
                profile: None,
            },
            _ => return Ok(()),
        };
        self.require_codex_title(id)?;
        if let Some(live) = self
            .shells
            .get_mut(id)
            .and_then(|s| s.hook.as_mut())
            .and_then(|h| h.codex_model.as_mut())
        {
            live.permission = Some(expected);
        }
        Ok(())
    }
}

impl Expected {
    fn explicit(sandbox: &str, profile: Option<&'static str>, reviewer: &'static str) -> Self {
        Self {
            approval: "on-request".into(),
            sandbox: sandbox.into(),
            profile,
            reviewer,
        }
    }

    pub(super) fn matches(&self, row: &Value, started: i64, cwd: &str, effort: &Value) -> bool {
        let s = &row["payload"]["thread_settings"];
        let Some(ts) = crate::agent_hud_projection::timestamp_ms(&row["timestamp"]) else {
            return false;
        };
        if ts <= started as f64
            || ts > now() as f64
            || s["cwd"] != cwd
            || s["runtime_workspace_roots"] != json!([cwd])
            || (effort.is_string() && &s["reasoning_effort"] != effort)
            || s["approval_policy"] != self.approval
            || s["approvals_reviewer"] != self.reviewer
            || s["active_permission_profile"]["id"] != json!(self.profile)
        {
            return false;
        }
        let p = &s["permission_profile"];
        if self.sandbox == "danger-full-access" {
            return p["type"] == "disabled";
        }
        let fs = &p["file_system"];
        let Some(entries) = fs["entries"].as_array() else {
            return false;
        };
        if p["type"] != "managed" || p["network"] != "restricted" || fs["type"] != "restricted" {
            return false;
        }
        let mut root_read = false;
        let mut workspace_write = false;
        for entry in entries {
            let path = &entry["path"];
            let special = path["type"] == "special";
            let workspace = path["type"] == "path" && path["path"] == cwd;
            match entry["access"].as_str() {
                Some("read") if special && path["value"]["kind"] == "root" => root_read = true,
                Some("read") if !workspace => (),
                Some("write") if self.sandbox == "workspace-write" && workspace => {
                    workspace_write = true
                }
                Some("write")
                    if self.sandbox == "workspace-write"
                        && special
                        && matches!(
                            path["value"]["kind"].as_str(),
                            Some("slash_tmp" | "tmpdir")
                        ) =>
                {
                    ()
                }
                _ => return false,
            }
        }
        root_read && workspace_write == (self.sandbox == "workspace-write")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_needs_fresh_matching_settings_on_the_bound_thread() {
        let expected = Expected::explicit("read-only", Some(":read-only"), "user");
        let row = json!({"timestamp": 101, "type":"event_msg","payload":{
            "type":"thread_settings_applied","thread_id":"thread","thread_settings":{
                "model":"model","model_provider_id":"provider","reasoning_effort":"high",
                "cwd":"/project","runtime_workspace_roots":["/project"],
                "approval_policy":"on-request","approvals_reviewer":"user",
                "active_permission_profile":{"id":":read-only"},
                "permission_profile":{"type":"managed","network":"restricted","file_system":{
                    "type":"restricted","entries":[{"path":{"type":"special","value":{"kind":"root"}},"access":"read"}]}
                }
            }
        }});
        let accept = |latest: &Value| {
            let log = format!(
                "{}\n{}\n{}\n{}\n",
                row,
                json!({"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":12}}}}),
                json!({"type":"event_msg","payload":{"type":"task_complete"}}),
                latest
            );
            verified_usage_with_settings(
                log.as_bytes(),
                false,
                "thread",
                "model",
                "provider",
                false,
                false,
                |r| expected.matches(r, 100, "/project", &json!("high")),
            )
            .is_some()
        };
        assert!(accept(&row));
        for (path, bad) in [
            ("/timestamp", json!(100)),
            ("/payload/thread_id", json!("another")),
            ("/payload/thread_settings/model", json!("other")),
            ("/payload/thread_settings/model_provider_id", json!("other")),
            ("/payload/thread_settings/reasoning_effort", json!("low")),
            ("/payload/thread_settings/cwd", json!("/elsewhere")),
            (
                "/payload/thread_settings/runtime_workspace_roots",
                json!(["/project", "/extra"]),
            ),
            (
                "/payload/thread_settings/approvals_reviewer",
                json!("auto_review"),
            ),
            ("/payload/thread_settings/approval_policy", json!("never")),
            (
                "/payload/thread_settings/active_permission_profile/id",
                json!(":workspace"),
            ),
            (
                "/payload/thread_settings/permission_profile/network",
                json!("enabled"),
            ),
            (
                "/payload/thread_settings/permission_profile/file_system/entries/0/access",
                json!("write"),
            ),
        ] {
            let mut wrong = row.clone();
            *wrong.pointer_mut(path).unwrap() = bad;
            assert!(!accept(&wrong), "{path}");
        }
    }
}
