use matou_native_core::sessions::InterfaceLocale;
use matou_native_runtime::conversation::{
    ProcessGroup, ProcessGroupStatus, ProviderId, Timeline, TimelineKind, ToolActivityMetadata,
    ToolDetail, one_line,
};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Category {
    Read,
    ReadImage,
    Search,
    Write,
    Edit,
    Commands,
    Code,
    WebSearch,
    WebFetch,
    Subagents,
    Plan,
    Tools,
    Analysis,
}

impl Category {
    fn label(self, running: bool, locale: InterfaceLocale) -> &'static str {
        use Category::*;
        let (zh_running, zh_done, en_running, en_done) = match self {
            Read => ("正在读取文件", "已读取文件", "Reading files", "Read files"),
            ReadImage => (
                "正在读取图片",
                "已读取图片",
                "Reading images",
                "Read images",
            ),
            Search => (
                "正在搜索代码",
                "已搜索代码",
                "Searching code",
                "Searched code",
            ),
            Write => ("正在写入文件", "已写入文件", "Writing files", "Wrote files"),
            Edit => (
                "正在编辑文件",
                "修改了文件",
                "Editing files",
                "Edited files",
            ),
            Commands => (
                "正在运行命令",
                "执行了命令",
                "Running commands",
                "Ran commands",
            ),
            Code => ("正在运行代码", "运行了代码", "Running code", "Ran code"),
            WebSearch => (
                "正在搜索网页",
                "已搜索网页",
                "Searching the web",
                "Searched the web",
            ),
            WebFetch => (
                "正在访问网页",
                "已访问网页",
                "Visiting web pages",
                "Visited web pages",
            ),
            Subagents => (
                "正在协调子智能体",
                "已协调子智能体",
                "Coordinating subagents",
                "Coordinated subagents",
            ),
            Plan => (
                "正在更新计划",
                "更新了计划",
                "Updating the plan",
                "Updated the plan",
            ),
            Tools => (
                "正在调用工具",
                "已调用工具",
                "Calling tools",
                "Called tools",
            ),
            Analysis => (
                "正在分析请求",
                "已完成分析",
                "Analyzing the request",
                "Analysis completed",
            ),
        };
        if running {
            locale.text(zh_running, en_running)
        } else {
            locale.text(zh_done, en_done)
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Activity {
    category: Category,
    detail: Option<String>,
}

pub(super) fn classify<'a>(name: &str, detail: &'a ToolDetail) -> (Category, Option<&'a str>) {
    let input = &detail.input;
    classify_tool(
        detail.provider,
        name,
        input,
        detail.activity_input.as_ref().unwrap_or(input),
        detail.activity.as_ref(),
    )
}

pub(super) fn historical_category(provider: ProviderId, name: &str, input: &Value) -> Category {
    classify_tool(provider, name, input, input, None).0
}

fn classify_tool<'a>(
    provider: ProviderId,
    name: &str,
    input: &'a Value,
    activity_input: &'a Value,
    metadata: Option<&'a ToolActivityMetadata>,
) -> (Category, Option<&'a str>) {
    let (category, specific) = match provider {
        ProviderId::Claude => (claude_category(name), None),
        ProviderId::Dsh => (dsh_category(name), None),
        ProviderId::Codex => codex_activity(name, input, activity_input),
        ProviderId::Antigravity => acp_activity(input, metadata),
    };
    (
        category,
        specific.or_else(|| category_parameter(category, input)),
    )
}

fn claude_category(name: &str) -> Category {
    use Category::*;
    match name {
        "Read" => Read,
        "Grep" | "Glob" => Search,
        "Write" => Write,
        "Edit" | "MultiEdit" => Edit,
        "Bash" => Commands,
        "WebSearch" => WebSearch,
        "WebFetch" => WebFetch,
        "TodoWrite" => Plan,
        "Agent" | "Task" => Subagents,
        _ => Tools,
    }
}

fn dsh_category(name: &str) -> Category {
    use Category::*;
    match name {
        "read" => Read,
        "read_image" => ReadImage,
        "grep" | "glob" | "cordis_package_inspect" | "cordis_runtime_inspect" => Search,
        "write" => Write,
        "edit" | "apply_patch" => Edit,
        "bash" | "pwsh" | "exec_command" | "write_stdin" => Commands,
        "run_code" => Code,
        "web_search" => WebSearch,
        "web_fetch" => WebFetch,
        "todo_write" | "create_goal" | "update_goal" | "get_goal" => Plan,
        "subagent" => Subagents,
        _ if native_tool_family(name, "terminal_") => Commands,
        _ if native_tool_family(name, "subagent_") => Subagents,
        _ => Tools,
    }
}

fn native_tool_family(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|suffix| {
        let mut parts = suffix.split('_');
        parts.all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
    })
}

fn codex_activity<'a>(
    name: &str,
    original: &Value,
    input: &'a Value,
) -> (Category, Option<&'a str>) {
    use Category::*;
    let command_category = |action: &Value| match action["type"].as_str() {
        Some("read") => Read,
        Some("search" | "listFiles") => Search,
        _ => Commands,
    };
    match original["type"].as_str().unwrap_or(name) {
        "commandExecution" => {
            if let Some(actions) = input["commandActions"].as_array()
                && let Some(first) = actions.first()
            {
                let category = command_category(first);
                if category != Commands
                    && actions
                        .iter()
                        .all(|action| command_category(action) == category)
                {
                    let detail = actions.iter().find_map(|action| {
                        first_text(
                            action,
                            if category == Read {
                                &["path"]
                            } else {
                                &["query", "path"]
                            },
                        )
                    });
                    return (category, detail);
                }
            }
            (Commands, first_text(input, &["command"]))
        }
        "fileChange" => {
            let Some(changes) = input["changes"].as_array() else {
                return (Edit, None);
            };
            let adding = !changes.is_empty()
                && changes.iter().all(|change| {
                    let kind = &change["kind"];
                    kind.as_str().or_else(|| kind["type"].as_str()) == Some("add")
                });
            let path = changes
                .iter()
                .find_map(|change| first_text(change, &["path"]));
            (if adding { Write } else { Edit }, path)
        }
        "webSearch" => {
            let action = &input["action"];
            match action["type"].as_str() {
                Some("openPage" | "findInPage") => (WebFetch, first_text(action, &["url"])),
                _ => (
                    WebSearch,
                    first_text(action, &["query"]).or_else(|| first_text(input, &["query"])),
                ),
            }
        }
        "imageView" => (ReadImage, first_text(input, &["path"])),
        "reasoning" => (Analysis, None),
        "plan" => (Plan, None),
        "collabAgentToolCall" => (Subagents, None),
        _ => (Tools, None),
    }
}

fn acp_activity<'a>(
    input: &'a Value,
    metadata: Option<&'a ToolActivityMetadata>,
) -> (Category, Option<&'a str>) {
    use Category::*;
    let name = metadata.and_then(|metadata| metadata.name.as_deref());
    let kind = metadata.and_then(|metadata| metadata.kind.as_deref());
    let path = metadata
        .and_then(|metadata| {
            metadata
                .locations
                .iter()
                .map(String::as_str)
                .find(|path| !path.trim().is_empty())
        })
        .or_else(|| {
            first_text(
                input,
                &["file_path", "path", "Path", "AbsolutePath", "TargetFile"],
            )
        });
    let command = first_text(input, &["command", "CommandLine"]);
    let query = first_text(input, &["pattern", "query", "Pattern", "Query"]);
    let url = first_text(input, &["url", "Url", "URL"]);
    match kind {
        Some("read")
            if first_text(input, &["mimeType", "mime_type"])
                .is_some_and(|mime| mime.starts_with("image/")) =>
        {
            (ReadImage, path)
        }
        Some("read") => (Read, path),
        Some("search") => (Search, query.or(path)),
        Some("edit") if matches!(name, Some("write_to_file" | "write_file")) => (Write, path),
        Some("edit" | "delete" | "move") => (Edit, path),
        Some("execute") => (Commands, command),
        Some("think") => (Analysis, None),
        Some("fetch") if url.is_some() => (WebFetch, url),
        Some("other") | None => match name {
            Some("read_file" | "view_file") => (Read, path),
            Some("grep_search" | "find_by_name") => (Search, query.or(path)),
            Some("write_to_file" | "write_file") => (Write, path),
            Some("edit_file" | "replace_file_content" | "multi_replace_file_content") => {
                (Edit, path)
            }
            Some("run_command") => (Commands, command),
            _ => (Tools, None),
        },
        _ => (Tools, None),
    }
}

fn category_parameter(category: Category, input: &Value) -> Option<&str> {
    use Category::*;
    let keys: &[&str] = match category {
        Commands => &["command"],
        Read | ReadImage | Write | Edit => &["file_path", "path"],
        Search => &["pattern", "query", "path"],
        WebSearch => &["query"],
        WebFetch => &["url"],
        _ => return None,
    };
    first_text(input, keys)
}

fn first_text<'a>(input: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|&key| input[key].as_str().filter(|text| !text.trim().is_empty()))
}

pub(super) struct GroupActivity {
    // Categories are ordered by distinct member count and first appearance.
    // The header can choose how many fit without parsing a localized string.
    ranked: Vec<Category>,
    running: Option<Activity>,
}

pub(super) fn group_activity(timeline: &Timeline, group: &ProcessGroup<'_>) -> GroupActivity {
    let mut counts = Vec::<(Category, usize)>::new();
    let mut running = None;
    for member in group.members {
        let Some(TimelineKind::Tool {
            name,
            status,
            detail,
            ..
        }) = timeline.item(&member.item_id).map(|item| &item.kind)
        else {
            continue;
        };
        let (category, parameter) = classify(name, detail);
        count_category(&mut counts, category);
        if group.status == ProcessGroupStatus::Running
            && status.is_none()
            && !detail
                .activity
                .as_ref()
                .is_some_and(|metadata| metadata.pending)
        {
            running = Some((category, parameter));
        }
    }
    GroupActivity {
        ranked: ranked_categories(counts),
        running: running.map(|(category, parameter)| Activity {
            category,
            detail: parameter.and_then(|text| one_line(text, 160)),
        }),
    }
}

fn count_category(counts: &mut Vec<(Category, usize)>, category: Category) {
    if category != Category::Analysis {
        if let Some((_, count)) = counts.iter_mut().find(|(current, _)| *current == category) {
            *count += 1;
        } else {
            counts.push((category, 1));
        }
    }
}

fn ranked_categories(mut counts: Vec<(Category, usize)>) -> Vec<Category> {
    counts.sort_by(|left, right| right.1.cmp(&left.1));
    counts.into_iter().map(|(category, _)| category).collect()
}

impl GroupActivity {
    pub(super) fn completed(categories: impl IntoIterator<Item = Category>) -> Self {
        let mut counts = Vec::new();
        for category in categories {
            count_category(&mut counts, category);
        }
        Self {
            ranked: ranked_categories(counts),
            running: None,
        }
    }

    pub(super) fn running_label(&self, locale: InterfaceLocale) -> (&'static str, Option<&str>) {
        self.running
            .as_ref()
            .map_or((Category::Analysis.label(true, locale), None), |activity| {
                (
                    activity.category.label(true, locale),
                    activity.detail.as_deref(),
                )
            })
    }

    pub(super) fn completed_label(&self, locale: InterfaceLocale, max_categories: usize) -> String {
        let limit = max_categories.clamp(1, 3);
        if self.ranked.is_empty() {
            return Category::Analysis.label(false, locale).into();
        }
        let mut names = self
            .ranked
            .iter()
            .take(limit)
            .map(|category| category.label(false, locale));
        let first = names.next().expect("there is at least one category");
        let mut label = first.to_owned();
        let visible = self.ranked.len().min(limit);
        for name in names {
            if visible == 2 {
                label.push_str(locale.text("并", " and "));
            } else {
                label.push_str(locale.text("，", ", "));
            }
            match locale {
                InterfaceLocale::Chinese if visible == 2 && first.starts_with('已') => {
                    label.push_str(name.strip_prefix('已').unwrap_or(name));
                }
                InterfaceLocale::English => {
                    let mut chars = name.chars();
                    if let Some(initial) = chars.next() {
                        label.extend(initial.to_lowercase());
                        label.push_str(chars.as_str());
                    }
                }
                _ => label.push_str(name),
            }
        }
        if self.ranked.len() > 3 && limit == 3 {
            label.push_str(locale.text("等", ", etc."));
        }
        label
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Category::*;
    use InterfaceLocale::{Chinese, English};
    use matou_native_runtime::conversation::{
        ConversationEvent as Event, EventEnvelope, EventMeta, ToolStatus,
    };
    use serde_json::json;

    fn tool_activity(
        provider: ProviderId,
        name: &str,
        input: Value,
        activity: Option<ToolActivityMetadata>,
    ) -> Activity {
        let tool = ToolDetail {
            provider,
            input,
            activity,
            activity_input: None,
            stream: "stream content must never be used".into(),
            output: Some(json!("result content must never be used")),
        };
        let (category, parameter) = classify(name, &tool);
        Activity {
            category,
            detail: parameter.and_then(|text| one_line(text, 160)),
        }
    }

    #[test]
    fn claude_classifies_native_names_and_reads_only_parameters() {
        for (name, category) in [
            ("Read", Read),
            ("Grep", Search),
            ("Glob", Search),
            ("Write", Write),
            ("Edit", Edit),
            ("MultiEdit", Edit),
            ("Bash", Commands),
            ("WebSearch", WebSearch),
            ("WebFetch", WebFetch),
            ("TodoWrite", Plan),
            ("Agent", Subagents),
            ("Task", Subagents),
            ("mcp__files__Read", Tools),
            ("custom:Read", Tools),
        ] {
            let actual = tool_activity(ProviderId::Claude, name, Value::Null, None);
            assert_eq!(
                actual,
                Activity {
                    category,
                    detail: None
                },
                "{name}"
            );
        }
        assert_eq!(
            tool_activity(
                ProviderId::Claude,
                "Bash",
                json!({"command":"  pnpm\n\t test  ", "output":"secret"}),
                None
            )
            .detail
            .as_deref(),
            Some("pnpm test")
        );
        assert_eq!(
            tool_activity(
                ProviderId::Claude,
                "Read",
                json!({"file_path":"资料/合同.txt"}),
                None
            )
            .detail
            .as_deref(),
            Some("资料/合同.txt")
        );
    }

    #[test]
    fn dsh_classifies_native_tool_families_without_counting_job_output_as_a_command() {
        for (name, category) in [
            ("read", Read),
            ("read_image", ReadImage),
            ("grep", Search),
            ("glob", Search),
            ("cordis_package_inspect", Search),
            ("write", Write),
            ("edit", Edit),
            ("apply_patch", Edit),
            ("bash", Commands),
            ("pwsh", Commands),
            ("exec_command", Commands),
            ("write_stdin", Commands),
            ("terminal_open", Commands),
            ("run_code", Code),
            ("web_search", WebSearch),
            ("web_fetch", WebFetch),
            ("todo_write", Plan),
            ("create_goal", Plan),
            ("update_goal", Plan),
            ("get_goal", Plan),
            ("subagent", Subagents),
            ("subagent_wait", Subagents),
            ("job_output", Tools),
            ("mcp__files__read", Tools),
            ("custom_inspect", Tools),
            ("terminal_mcp__bash", Tools),
        ] {
            let actual = tool_activity(ProviderId::Dsh, name, Value::Null, None);
            assert_eq!(
                actual,
                Activity {
                    category,
                    detail: None
                },
                "{name}"
            );
        }
        assert_eq!(
            tool_activity(
                ProviderId::Dsh,
                "grep",
                json!({"pattern":"foo\n bar", "query":"backup"}),
                None
            )
            .detail
            .as_deref(),
            Some("foo bar")
        );
    }

    #[test]
    fn codex_uses_structured_actions_and_counts_each_command_as_one_category() {
        for (input, category, detail) in [
            (
                json!({"type":"commandExecution","command":"cat a","commandActions":[{"type":"read","path":"a"}]}),
                Read,
                Some("a"),
            ),
            (
                json!({"type":"commandExecution","commandActions":[{"type":"listFiles","path":"src"},{"type":"search","query":"fn"}]}),
                Search,
                Some("src"),
            ),
            (
                json!({"type":"commandExecution","commandActions":[{"type":"search","query":"fn"}]}),
                Search,
                Some("fn"),
            ),
            (
                json!({"type":"commandExecution","command":"cat a && rg b","commandActions":[{"type":"read"},{"type":"search"}]}),
                Commands,
                Some("cat a && rg b"),
            ),
            (
                json!({"type":"commandExecution","command":"cargo test","commandActions":[{"type":"unknown"}]}),
                Commands,
                Some("cargo test"),
            ),
            (
                json!({"type":"fileChange","changes":[{"kind":{"type":"add"},"path":"new.rs"}]}),
                Write,
                Some("new.rs"),
            ),
            (
                json!({"type":"fileChange","changes":[{"kind":{"type":"add"},"path":"new.rs"},{"kind":{"type":"delete"},"path":"old.rs"}]}),
                Edit,
                Some("new.rs"),
            ),
            (
                json!({"type":"fileChange","changes":[{"kind":{"type":"delete"},"path":"old.rs"}]}),
                Edit,
                Some("old.rs"),
            ),
            (
                json!({"type":"webSearch","query":"fallback","action":{"type":"search","query":"Rust book"}}),
                WebSearch,
                Some("Rust book"),
            ),
            (
                json!({"type":"webSearch","action":{"type":"openPage","url":"https://example.test"}}),
                WebFetch,
                Some("https://example.test"),
            ),
            (
                json!({"type":"webSearch","action":{"type":"findInPage","url":"https://example.test","pattern":"needle"}}),
                WebFetch,
                Some("https://example.test"),
            ),
            (
                json!({"type":"reasoning","summary":["must not display"]}),
                Analysis,
                None,
            ),
            (json!({"type":"plan"}), Plan, None),
            (
                json!({"type":"imageView", "path":"photo.png"}),
                ReadImage,
                Some("photo.png"),
            ),
            (json!({"type":"collabAgentToolCall"}), Subagents, None),
            (
                json!({"type":"mcpToolCall","tool":"Read","arguments":{"path":"a"}}),
                Tools,
                None,
            ),
            (
                json!({"type":"dynamicToolCall","tool":"Bash","arguments":{"command":"echo hi"}}),
                Tools,
                None,
            ),
        ] {
            let actual = tool_activity(ProviderId::Codex, "name", input.clone(), None);
            assert_eq!(actual.category, category, "{input}");
            assert_eq!(actual.detail.as_deref(), detail, "{input}");
        }
    }

    #[test]
    fn acp_never_guesses_a_command_or_search_query_from_the_title() {
        let metadata = |kind: &str, name: Option<&str>, locations: &[&str]| ToolActivityMetadata {
            kind: Some(kind.into()),
            name: name.map(str::to_owned),
            locations: locations.iter().map(|path| (*path).into()).collect(),
            ..ToolActivityMetadata::default()
        };
        for (kind, name, locations, input, category, detail) in [
            (
                "read",
                None,
                &["/repo/model.rs"][..],
                json!({}),
                Read,
                Some("/repo/model.rs"),
            ),
            (
                "search",
                None,
                &[][..],
                json!({"Query":" render  state "}),
                Search,
                Some("render state"),
            ),
            ("search", None, &[][..], json!({}), Search, None),
            (
                "edit",
                Some("write_to_file"),
                &[][..],
                json!({"Path":"/repo/new.rs"}),
                Write,
                Some("/repo/new.rs"),
            ),
            (
                "delete",
                None,
                &["/repo/old.rs"][..],
                json!({}),
                Edit,
                Some("/repo/old.rs"),
            ),
            ("move", None, &[][..], json!({}), Edit, None),
            (
                "execute",
                None,
                &[][..],
                json!({"CommandLine":"pnpm\n test"}),
                Commands,
                Some("pnpm test"),
            ),
            ("execute", None, &[][..], json!({}), Commands, None),
            ("think", None, &[][..], json!({}), Analysis, None),
            (
                "fetch",
                None,
                &[][..],
                json!({"url":"https://example.test"}),
                WebFetch,
                Some("https://example.test"),
            ),
            (
                "other",
                Some("read_file"),
                &[][..],
                json!({"AbsolutePath":"/repo/a"}),
                Read,
                Some("/repo/a"),
            ),
            (
                "other",
                Some("mcp__filesystem__read_file"),
                &[][..],
                json!({"path":"fake"}),
                Tools,
                None,
            ),
            ("other", None, &[][..], json!({}), Tools, None),
        ] {
            let actual = tool_activity(
                ProviderId::Antigravity,
                "Run cargo test or search for app foo",
                input,
                Some(metadata(kind, name, locations)),
            );
            assert_eq!(
                (actual.category, actual.detail.as_deref()),
                (category, detail),
                "{kind} {name:?}"
            );
        }
    }

    #[test]
    fn completed_summary_matches_both_locales_for_zero_through_four_categories() {
        for (ranked, zh, en) in [
            (vec![], "已完成分析", "Analysis completed"),
            (vec![Read], "已读取文件", "Read files"),
            (
                vec![Read, Search],
                "已读取文件并搜索代码",
                "Read files and searched code",
            ),
            (
                vec![Commands, Read],
                "执行了命令并已读取文件",
                "Ran commands and read files",
            ),
            (
                vec![Read, Commands],
                "已读取文件并执行了命令",
                "Read files and ran commands",
            ),
            (
                vec![Read, Search, Write],
                "已读取文件，已搜索代码，已写入文件",
                "Read files, searched code, wrote files",
            ),
            (
                vec![Read, Search, Write, Commands],
                "已读取文件，已搜索代码，已写入文件等",
                "Read files, searched code, wrote files, etc.",
            ),
        ] {
            let activity = GroupActivity {
                ranked,
                running: None,
            };
            assert_eq!(activity.completed_label(Chinese, 3), zh);
            assert_eq!(activity.completed_label(English, 3), en);
        }
    }

    #[test]
    fn ranks_distinct_calls_with_first_seen_ties_and_shows_only_the_latest_running_member() {
        let mut timeline = Timeline::default();
        let mut sequence = 0;
        let mut emit = |event| {
            sequence += 1;
            timeline.apply(EventEnvelope {
                meta: EventMeta {
                    provider: ProviderId::Dsh,
                    card_id: "card".into(),
                    session_id: "session".into(),
                    generation: 1,
                    sequence,
                },
                event,
            });
        };
        for (id, name, input) in [
            ("read", "read", json!({"path":"guide.txt"})),
            ("grep", "grep", json!({"pattern":"view"})),
            ("run-1", "bash", json!({"command":"pnpm check"})),
            ("run-1", "bash", json!({"command":"duplicate ignored"})),
            ("run-2", "bash", json!({"command":"pnpm\n test"})),
            ("write", "write", json!({"path":"out.txt"})),
        ] {
            emit(Event::ToolStarted {
                tool_id: id.into(),
                item_id: id.into(),
                name: name.into(),
                input,
                activity: None,
            });
        }
        emit(Event::ToolEnded {
            tool_id: "write".into(),
            status: ToolStatus::Succeeded,
            output: Some(json!("never show")),
        });
        let group = timeline.process_group_for(&timeline.items()[0].id).unwrap();
        let activity = group_activity(&timeline, &group);
        assert_eq!(group.members.len(), 5);
        assert_eq!(
            activity.running_label(Chinese),
            ("正在运行命令", Some("pnpm test"))
        );
        assert_eq!(
            activity.running_label(English),
            ("Running commands", Some("pnpm test"))
        );
        assert_eq!(
            activity.completed_label(Chinese, 3),
            "执行了命令，已读取文件，已搜索代码等"
        );
        assert_eq!(activity.completed_label(English, 1), "Ran commands");
    }

    #[test]
    fn running_group_without_an_in_progress_tool_has_no_detail() {
        let mut timeline = Timeline::default();
        for (sequence, event) in [
            (
                1,
                Event::ToolStarted {
                    tool_id: "reasoning".into(),
                    item_id: "reasoning".into(),
                    name: "reasoning".into(),
                    input: json!({"type":"reasoning"}),
                    activity: None,
                },
            ),
            (
                2,
                Event::ToolEnded {
                    tool_id: "reasoning".into(),
                    status: ToolStatus::Succeeded,
                    output: None,
                },
            ),
        ] {
            timeline.apply(EventEnvelope {
                meta: EventMeta {
                    provider: ProviderId::Codex,
                    card_id: "c".into(),
                    session_id: "s".into(),
                    generation: 1,
                    sequence,
                },
                event,
            });
        }
        let group = timeline.process_group_for(&timeline.items()[0].id).unwrap();
        let activity = group_activity(&timeline, &group);
        assert_eq!(activity.running_label(Chinese), ("正在分析请求", None));
        assert_eq!(activity.completed_label(English, 3), "Analysis completed");
    }
}
