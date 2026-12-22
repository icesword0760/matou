//! Claude Code 2.1.x. Advance only on fresh, recognizable picker frames.
//! Never send Enter, approve a separate prompt, or persist a default.
use super::*;

pub(super) struct Picker {
    pub request: u64,
    pub run: String,
    pub binding: String,
    pub model: String,
    pub effort: Option<String>,
    pub role: Option<String>,
    effort_only: bool,
    pub deadline: Instant,
    pub submitted: bool,
    pub clean_frame: bool,
    pub interrupted: bool,
    pub cancelled: bool,
    last_menu: Option<u64>,
    last_sequence: u64,
    previous: Option<(usize, String)>,
    moves: usize,
}

fn write(owner: &ShellOwner, id: &str, bytes: &[u8]) -> Result<()> {
    owner.send(
        id,
        WorkerCommand::Write {
            bytes: bytes.to_vec(),
            origin: InputOrigin::PickerControl,
            reply: mpsc::channel().0,
        },
    )
}

impl Picker {
    pub fn start(
        owner: &ShellOwner,
        id: &str,
        menu: &Value,
        request: u64,
        run: String,
        binding: String,
        model: String,
        effort: Option<String>,
        sequence: u64,
    ) -> Result<Self> {
        ensure!(
            menu["nativePicker"] == true
                && menu["runId"] == run
                && menu["bindingId"] == binding
                && menu["workStatus"] == "idle",
            "会话已变化，请重新选择"
        );
        if let Some(level) = &effort {
            ensure!(
                menu["current"]["model"] == model
                    && menu["currentEffort"] != *level
                    && matches!(level.as_str(), "low" | "medium" | "high" | "max")
                    && menu["effortOptions"]
                        .as_array()
                        .is_some_and(|items| items.contains(&json!(level))),
                "当前强度不可用"
            );
        } else {
            ensure!(
                menu["current"]["model"] != model
                    && menu["nativeModels"]
                        .as_array()
                        .is_some_and(|items| items.contains(&json!(model))),
                "当前模型不可用"
            );
        }
        let effort_only = effort.is_some();
        let destination = menu["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|g| {
                g["source"] == menu["current"]["source"]
                    && g["providerId"] == menu["current"]["providerId"]
            })
            .flat_map(|g| g["models"].as_array().into_iter().flatten())
            .find(|m| {
                m["id"] == model
                    && (menu["liveModel"] == true
                        || (if effort_only {
                            m["role"] == menu["currentRole"]
                        } else {
                            m["nativeRole"] == true
                        }))
            })
            .context("未找到可用的目标模型")?;
        let role = destination["role"].as_str().map(str::to_owned);
        let effort = if effort_only {
            effort
        } else {
            let mut current: AgentTarget = serde_json::from_value(menu["current"].clone())?;
            if let Some(role) = menu["currentRole"].as_str() {
                current.source = format!("claude-role/{role}/claude-code");
            }
            owner.remember_effort(
                id,
                "claude-code",
                &current,
                menu["currentEffort"]
                    .as_str()
                    .or_else(|| menu["nativeEffort"].as_str()),
            )?;
            destination["effort"]
                .as_str()
                .filter(|v| matches!(*v, "low" | "medium" | "high" | "max"))
                .map(str::to_owned)
        };
        write(owner, id, b"\x1bp")?;
        Ok(Self {
            request,
            run,
            binding,
            model,
            effort,
            effort_only,
            role,
            deadline: Instant::now() + Duration::from_millis(1800),
            submitted: false,
            clean_frame: false,
            interrupted: false,
            cancelled: false,
            last_menu: None,
            last_sequence: sequence,
            previous: None,
            moves: 0,
        })
    }

    pub fn interrupt(&mut self) {
        self.interrupted = true;
        self.deadline = self
            .deadline
            .min(Instant::now() + Duration::from_millis(300));
    }

    // Input or a resize can beat the first picker frame. Stop navigation at
    // once, but allow the frame to arrive before attempting a safe dismissal.
    pub fn cancel_if_visible(&mut self, owner: &ShellOwner, id: &str, sequence: u64) {
        if self.interrupted
            && !self.cancelled
            && !self.submitted
            && self.last_menu == Some(sequence)
        {
            self.abort(owner, id, sequence);
            self.cancelled = true;
        }
    }

    pub fn abort(&self, owner: &ShellOwner, id: &str, sequence: u64) {
        // Never send Escape to an unrecognized modal, stale run or user prompt.
        if !self.submitted
            && !self.cancelled
            && self.last_menu == Some(sequence)
            && owner.claude_picker_ready(id, &self.run)
        {
            let _ = write(owner, id, b"\x1b");
        }
    }

    pub fn frame(&mut self, owner: &ShellOwner, id: &str, screen: &Screen, sequence: u64) {
        if screen.cols == 0
            || sequence <= self.last_sequence
            || Instant::now() >= self.deadline
            || !owner.claude_picker_ready(id, &self.run)
        {
            return;
        }
        self.last_sequence = sequence;
        self.last_menu = None;
        let rows: Vec<String> = screen
            .cells
            .chunks(screen.cols)
            .map(|cells| {
                cells
                    .iter()
                    .map(|c| c.text.as_str())
                    .collect::<String>()
                    .trim()
                    .to_owned()
            })
            .collect();
        if self.submitted || self.cancelled {
            self.clean_frame = returned_to_prompt(&rows);
        }
        let surface = &rows[rows
            .iter()
            .rposition(|r| r.starts_with("────"))
            .unwrap_or(0)..];
        if surface.iter().any(|r| {
            matches!(
                r.as_str(),
                "Switch model?" | "Change effort level?" | "Do you trust the files in this folder?"
            ) || r.contains("enter to confirm")
                || r.contains("Enter to confirm")
        }) {
            self.interrupt();
            self.deadline = Instant::now();
            return;
        }
        if self.submitted || self.cancelled {
            return;
        }
        let Some((current, target, level)) =
            selection_for(&rows, &self.model, self.role.as_deref())
        else {
            return;
        };
        self.last_menu = Some(sequence);
        if self.interrupted
            || !owner
                .model_card_status(id)
                .is_ok_and(|(run, status)| run == self.run && status == "idle")
        {
            self.interrupt();
            return;
        }
        let state = (current, level.clone());
        if self.previous.as_ref() == Some(&state) {
            return;
        }
        self.previous = Some(state);
        self.moves += 1;
        if self.moves > 40 {
            self.interrupt();
            return;
        }
        let bytes: &[u8] = if current < target {
            b"\x1b[B"
        } else if current > target {
            b"\x1b[A"
        } else if let Some(goal) = &self.effort
            && goal != &level
        {
            let levels = ["low", "medium", "high", "xhigh", "max"];
            let Some(from) = levels.iter().position(|v| *v == level) else {
                return;
            };
            let Some(to) = levels.iter().position(|v| *v == goal) else {
                return;
            };
            if from < to { b"\x1b[C" } else { b"\x1b[D" }
        } else {
            self.submitted = true;
            // A hook and a new non-picker frame may arrive in either order.
            self.deadline = self
                .deadline
                .max(Instant::now() + Duration::from_millis(450));
            b"s"
        };
        if write(owner, id, bytes).is_err() {
            self.interrupt()
        }
    }

    pub fn result(&self, id: &str, success: bool) -> Value {
        json!({"requestId":self.request,"sessionId":id,
            "state":if !success {"blocked"} else if self.effort_only {"effort-set"} else {"model-set"},
            "reason":if success { None } else if self.submitted {
                Some("claude-selection-unconfirmed")
            } else {
                Some("claude-picker-unavailable")
            }})
    }
}

fn returned_to_prompt(rows: &[String]) -> bool {
    let Some(prompt) = rows.iter().rposition(|line| line.starts_with('❯')) else {
        return false;
    };
    // A missing picker title alone can be a partial repaint. Require the CLI
    // input box with both horizontal borders, and no active picker footer.
    let border = |line: &String| line.starts_with("────");
    rows[..prompt].iter().any(border)
        && rows[prompt + 1..].iter().any(border)
        && !rows[prompt..]
            .iter()
            .any(|r| r == "Select model" || r.contains("s to use this session only"))
}

#[cfg(test)]
fn selection(rows: &[String], model: &str) -> Option<(usize, usize, String)> {
    selection_for(rows, model, None)
}

fn selection_for(
    rows: &[String],
    model: &str,
    role: Option<&str>,
) -> Option<(usize, usize, String)> {
    let start = rows.iter().rposition(|s| s == "Select model")?;
    let list = &rows[start + 1..];
    let text = list.join(" ");
    if !text.contains("s to use this session only")
        || !text.trim_end().ends_with("esc to cancel")
        || list.iter().any(|row| row.starts_with("────"))
    {
        return None;
    }
    let mut current = None;
    let mut target = None;
    let mut effort = String::new();
    for line in list {
        if let Some((prefix, _)) = line.split_once(" effort") {
            effort = prefix.split_whitespace().last()?.to_ascii_lowercase();
        }
        let selected = line.starts_with('❯');
        let mut parts = line.trim_start_matches('❯').split_whitespace();
        let Some(index) = parts
            .next()
            .and_then(|v| v.strip_suffix('.'))
            .and_then(|s| s.parse::<usize>().ok())
        else {
            continue;
        };
        if selected && current.replace(index).is_some() {
            return None;
        }
        let name = parts.next();
        let matches = if let Some(role) = role {
            name.is_some_and(|label| label.eq_ignore_ascii_case(role)) && parts.next() == Some("·")
        } else {
            name == Some(model) && parts.last() == Some("Matou")
        };
        if matches && target.replace(index).is_some() {
            return None;
        }
    }
    Some((current?, target?, effort))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_picker_is_not_a_returned_prompt() {
        let lines = |s: &str| s.lines().map(str::to_owned).collect::<Vec<_>>();
        assert!(!returned_to_prompt(&lines(
            "──────
❯ old
──────
Select model"
        )));
        assert!(!returned_to_prompt(&lines(
            "──────
❯ 1. model"
        )));
        assert!(returned_to_prompt(&lines(
            "──────
❯ 中文草稿
──────
manual"
        )));
    }
    #[test]
    fn role_picker_handles_wrapped_labels_and_empty_rows() {
        let rows = [
            "Select model",
            "2. Opus · UX Local",
            "deepseek-flash (启动时)",
            "❯ 4. Sonnet · UX Local",
            "deepseek-v4-pro (启动时)",
            "Low effort",
            "s to use this session only · esc to",
            "cancel",
            "",
            "",
        ]
        .map(String::from);
        assert_eq!(
            selection_for(&rows, "deepseek-flash", Some("opus")),
            Some((4, 2, "low".into()))
        );
    }

    #[test]
    fn ambiguous_menu_never_selects() {
        let mut rows = [
            "Select model",
            "❯ 1. flash Matou",
            "2. pro Matou",
            "High effort",
            "s to use this session only · esc to cancel",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(selection(&rows, "pro"), Some((1, 2, "high".into())));
        rows.insert(2, "3. pro Matou".into());
        assert_eq!(selection(&rows, "pro"), None);
    }
}
