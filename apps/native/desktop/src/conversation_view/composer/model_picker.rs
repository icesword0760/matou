//! Session settings share the catalog, revision checks and operation path
//! with /model. Search is private to the popover and never edits a draft.
use super::*;
use crate::{conversation_style::ConversationStyle, rename_input::RenameInput};
use gpui_component::{Icon, IconName};

impl Menu {
    pub(super) fn search(&self) -> Option<&Entity<RenameInput>> {
        match self {
            Self::Skills(input) | Self::ModelList(Some(input)) => Some(input),
            _ => None,
        }
    }

    pub(super) fn is_model(&self) -> bool {
        matches!(
            self,
            Self::Models | Self::ModelList(_) | Self::Efforts | Self::Speeds
        )
    }

    pub(super) fn model_rows(&self, entries: &[Entry], cx: &App) -> Vec<usize> {
        let choices = |id: &'static str| entries.iter().enumerate()
            .filter_map(move |(i, entry)| (entry.id == id).then_some(i));
        match self {
            Self::Models => ["model-value", "effort-value"].into_iter()
                .filter_map(|id| choices(id).next()).collect(),
            Self::Efforts => choices("effort-value").collect(),
            Self::Speeds => choices("speed-value").collect(),
            Self::ModelList(search) => {
                let query = search.as_ref().map_or("", |s| s.read(cx).text.trim());
                if query.is_empty() { return choices("model-value").collect(); }
                let query = query.to_lowercase();
                let mut ranked = choices("model-value").filter_map(|i| {
                    rank(&entries[i].native.to_lowercase(), &query).map(|score| (score, i))
                }).collect::<Vec<_>>();
                ranked.sort_unstable();
                ranked.into_iter().map(|(_, i)| i).collect()
            }
            _ => vec![],
        }
    }
}

// Ordered subsequence. Prefer a prefix, then compact matches near the start.
// Catalog order breaks ties, even when both names contain the same words.
fn rank(name: &str, query: &str) -> Option<(bool, usize)> {
    let mut chars = name.chars().enumerate();
    let mut distance = 0;
    let mut previous = 0;
    for ch in query.chars() {
        let (at, _) = chars.find(|(_, c)| *c == ch)?;
        distance += (at - previous) * if previous == 0 { 1 } else { 2 };
        previous = at + 1;
    }
    Some((!name.starts_with(query), distance))
}

impl Composer {
    fn current_option(&self, entry: &Entry) -> Option<&str> {
        let control = &self.catalog.as_ref()?.control;
        match entry.id.as_str() {
            "model-value" => control.confirmed_model.as_deref(),
            "effort-value" => control.confirmed_effort.as_deref(),
            "speed-value" => control.confirmed_speed.as_deref(),
            _ => None,
        }
    }

    fn selected_option(&self, entry: &Entry) -> bool {
        self.current_option(entry) == Some(entry.native.as_str())
    }

    pub(super) fn visible_model_choice(&self, key: &Key, cx: &App) -> bool {
        matches!(self.menu, Some(Menu::ModelList(_) | Menu::Efforts | Menu::Speeds))
            && self.rows("", cx).into_iter().any(|i| self.key(i) == *key)
    }
}

impl ConversationView {
    pub(super) fn open_model_list(&mut self, row: usize, w: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.composer.menu, Some(Menu::Models)) || self.locked() { return; }
        let Some(&index) = self.composer.rows("", cx).get(row) else { return };
        let models = self.composer.entry(index).id == "model-value";
        let searchable = models && self.composer.catalog.as_ref().is_some_and(|c| {
            c.entries.iter().filter(|e| e.id == "model-value").nth(4).is_some()
        });
        self.composer.close();
        self.composer.menu = Some(if models {
            Menu::ModelList(searchable.then(|| {
                self.menu_search(self.strip_locale.text("搜索模型…", "Search models…"), w, cx)
            }))
        } else {
            Menu::Efforts
        });
        let index = self.composer.rows("", cx).into_iter()
            .position(|i| self.composer.selected_option(self.composer.entry(i))).unwrap_or(0);
        self.composer.activate(index);
        cx.notify();
    }

    fn back_to_models(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let effort = matches!(self.composer.menu, Some(Menu::Efforts));
        self.composer.close();
        self.composer.menu = Some(Menu::Models);
        self.composer.activate(usize::from(effort));
        w.focus(&self.input.focus);
        cx.notify();
    }

    pub(super) fn model_navigation(
        &mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let root = matches!(self.composer.menu, Some(Menu::Models));
        let searching = matches!(self.composer.menu, Some(Menu::ModelList(Some(_))));
        let mods = event.keystroke.modifiers;
        let back = key == "escape" || (key == "tab" && mods.shift)
            || (key == "left" && !root && !searching && !mods.modified());
        let drill = key == "right" && root && !mods.modified();
        if !back && !drill { return false; }
        w.prevent_default();
        cx.stop_propagation();
        if event.is_held { return true; }
        if drill {
            self.open_model_list(self.composer.active, w, cx);
        } else if root || matches!(self.composer.menu, Some(Menu::Speeds)) {
            self.composer.close();
            w.focus(&self.input.focus);
            cx.notify();
        } else {
            self.back_to_models(w, cx);
        }
        true
    }

    pub(super) fn setting_picker(
        &self, menu: &Menu, position: Placement, trailing_actions: usize,
        frame: Div, border: Div, window: &Window, cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = self.strip_locale;
        let style = ConversationStyle::resolve(&self.skin);
        let current = &self.composer;
        let entries = &current.catalog.as_ref().unwrap().entries;
        let rows = current.rows("", cx);
        let root = matches!(menu, Menu::Models);
        let permissions = matches!(menu, Menu::Permissions);
        let speeds = matches!(menu, Menu::Speeds);
        // The absolute frame starts inside the input card's half-point border.
        let width = (self.composer_width() - 1.).max(0.);
        let compact = position == Placement::Page;
        let label_for = |entry: &Entry| if entry.id == "model-value" {
            locale.text("模型", "Model")
        } else {
            locale.text("推理等级", "Effort")
        };
        let value_for = |entry: &Entry| current.current_option(entry)
            .unwrap_or_else(|| locale.text("未指定", "Not set"));
        // Measure the unfiltered options so typing in the search field does
        // not shift the back button. Keep room for the checkmark on every row.
        let measure = |s: &str| surface::control_width(window, s, FontWeight::NORMAL);
        let mut panel_width = if compact { width } else { width.min(if permissions { 286. } else { 240. }) };
        let limit = width.min(420.);
        if panel_width < limit {
            if permissions || speeds {
                for &i in &rows {
                    let entry = &entries[i];
                    let text = if entry.id == "permission" { &entry.detail } else { &entry.label };
                    panel_width = panel_width.max(46. + measure(text));
                }
            } else if root {
                for &i in &rows {
                    let e = &entries[i];
                    panel_width = panel_width.max(50. + measure(label_for(e)) + measure(value_for(e)));
                }
            } else {
                let id = if matches!(menu, Menu::Efforts) { "effort-value" } else { "model-value" };
                for e in entries.iter().filter(|e| e.id == id) {
                    panel_width = panel_width.max(46. + measure(&e.native));
                    if panel_width >= limit { break; }
                }
            }
            panel_width = panel_width.min(limit);
        }
        // Keep the right edge by the trigger when space permits. Narrow
        // cards borrow the action column before truncating option labels.
        let inset = if compact { 0. } else {
            (width - panel_width).clamp(0., 8. + trailing_actions as f32 * (34. + self.composer_control_gap()))
        };
        let frame = if permissions {
            let start = if self.shows_composer_tools() { 36. + self.composer_control_gap() } else { 8. };
            frame.items_start().pl(px((width - panel_width).clamp(0., start)))
        } else {
            frame.items_end().pr(px(inset))
        };
        let height = match position {
            Placement::Popup(h) => h.min(360.),
            _ => 360.,
        };
        let mut surface = border.p(px(4.)).rounded(px(16.)).min_w_0()
            .w(px(panel_width)).max_w_full()
            .max_h(px(height));
        if matches!(menu, Menu::ModelList(_)) || speeds || compact {
            let title = match menu {
                Menu::ModelList(_) => match current.catalog.as_ref().unwrap().provider {
                    ProviderId::Claude => "Claude",
                    ProviderId::Codex => "Codex",
                    ProviderId::Antigravity => "Antigravity",
                    ProviderId::Dsh => "DSH",
                },
                Menu::Efforts => locale.text("推理等级", "Effort"),
                Menu::Speeds => locale.text("回复速度 · 当前连接", "Speed · Current connection"),
                _ => locale.text("返回", "Back"),
            };
            let back = div().id("composer-model-back")
                .debug_selector(|| "composer-model-back".into())
                .flex_none().flex().items_center().justify_center().size(px(26.))
                .rounded(px(6.)).cursor_pointer().hover(|b| b.bg(rgba(style.hover)))
                .child(Icon::new(IconName::ChevronRight).size(px(14.)).rotate(radians(std::f32::consts::PI)))
                .on_click(cx.listener(move |v, _, w, cx| {
                    if root || permissions || speeds {
                        v.composer.close();
                        w.focus(&v.input.focus);
                        cx.notify();
                    } else {
                        v.back_to_models(w, cx);
                    }
                }));
            let mut header = div().flex_none().flex().items_center().gap(px(4.))
                .h(px(if compact { 32. } else { 30. })).pr(px(4.)).text_size(px(12.)).text_color(rgba(style.secondary))
                .when(compact, |row| row.child(back))
                .when(!compact, |row| row.pl(px(7.)));
            if let Some(input) = menu.search() {
                header = header.child(div().flex_1().min_w_0()
                    .debug_selector(|| "composer-model-search".into())
                    .child(input.clone())
                    .capture_key_down(cx.listener(|v, event, w, cx| {
                        v.composer_key(event, w, cx);
                    })));
                if !input.read(cx).text.is_empty() {
                    let editor = input.clone();
                    header = header.child(div().id("clear-model-search")
                        .debug_selector(|| "composer-model-clear".into())
                        .flex_none().flex().items_center().justify_center().size(px(24.))
                        .rounded(px(6.)).cursor_pointer().hover(|b| b.bg(rgba(style.hover)))
                        .child(svg().path("icons/x.svg").size(px(14.)).text_color(rgba(style.secondary)))
                        .on_click(cx.listener(move |_, _, w, cx| {
                            editor.update(cx, |e, cx| e.clear(cx));
                            w.focus(&editor.read(cx).focus);
                        })));
                }
                surface = surface.child(header);
                if !rows.is_empty() {
                    surface = surface.child(div().flex_none().px(px(7.)).h(px(22.)).line_height(px(22.))
                        .text_size(px(11.)).text_color(rgba(style.secondary)).child(title));
                }
            } else if !compact {
                surface = surface.child(div().flex_none().px(px(7.)).h(px(22.)).line_height(px(22.))
                    .text_size(px(11.)).text_color(rgba(style.secondary)).child(title));
            } else {
                surface = surface.child(header.child(title));
            }
        }
        let scroll = &current.scroll;
        let mut list = div().id("composer-menu").flex().flex_col().min_h_0().min_w_0()
            .overflow_y_scroll().track_scroll(scroll);
        if rows.is_empty() {
            let hint = if menu.search().is_some_and(|input| !input.read(cx).text.is_empty()) {
                locale.text("没有匹配的模型", "No matching models")
            } else {
                locale.text("当前没有可用选项", "No options available")
            };
            list = list.child(div().debug_selector(|| "composer-model-empty".into())
                .text_size(px(12.)).text_color(rgba(style.secondary)).p(px(8.)).child(hint));
        }
        let provider_profile = current
            .catalog
            .as_ref()
            .and_then(|c| match c.provider {
                ProviderId::Claude => Some(matou_native_core::pty::LaunchProfile::ClaudeCode),
                ProviderId::Codex => Some(matou_native_core::pty::LaunchProfile::Codex),
                ProviderId::Dsh => Some(matou_native_core::pty::LaunchProfile::Dsh),
                ProviderId::Antigravity => Some(matou_native_core::pty::LaunchProfile::Antigravity),
            });
        let saved_default_perm = permissions
            .then(|| {
                let root = self.data_root.as_deref()?;
                provider_profile?.default_permission(root)
            })
            .flatten();
        let mut added_danger_sep = false;
        for (n, &index) in rows.iter().enumerate() {
            let entry = &entries[index];
            let key = current.key(index);
            let is_danger = permissions
                && super::events::is_unrestricted_permission_target(&entry.version);
            if is_danger && !added_danger_sep && n > 0 {
                added_danger_sep = true;
                list = list.child(
                    div()
                        .my(px(3.))
                        .mx(px(6.))
                        .h(px(1.))
                        .bg(rgba(style.input_border)),
                );
            }
            let mut row = div().id(("composer-row", n))
                .debug_selector(move || format!("composer-row-{n}"))
                .flex_none().flex().items_center().min_w_0().gap(px(6.))
                .h(px(34.)).px(px(7.)).rounded(px(12.)).cursor_pointer()
                .line_height(px(20.)).text_size(px(13.))
                .when(n == current.active, |row| row.bg(rgba(style.hover)))
                .on_mouse_move(cx.listener(move |v, _, _, cx| v.point_at_option(n, cx)))
                .on_click(cx.listener(move |v, _, w, cx| {
                    if root { v.open_model_list(n, w, cx); }
                    else { v.choose(key.clone(), false, w, cx); }
                }));
            if root {
                row = row.child(div().flex_none().child(label_for(entry)))
                    .child(div().flex_1().min_w_0().truncate().text_right()
                        .text_color(rgba(style.secondary)).child(value_for(entry).to_owned()))
                    .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(rgba(style.secondary)));
            } else if permissions {
                let selected = entry.id == "permission";
                let text = if selected { &entry.detail } else { &entry.label };
                let title_color = if is_danger { 0xB42B1EFF } else { style.text };
                let badge = match entry.version.as_str() {
                    "bypassPermissions" => Some((locale.text("无限制", "Unrestricted"), true)),
                    "danger-full-access" | ":full-access" => Some((locale.text("完全免审批", "No prompts"), true)),
                    ":danger-full-access" => Some((locale.text("按需审批", "On request"), false)),
                    _ => None,
                };
                let mut left = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(if selected || is_danger { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                            .text_color(rgba(title_color))
                            .child(text.clone()),
                    );
                if let Some((badge_text, danger_badge)) = badge {
                    left = left.child(
                        div()
                            .flex_none()
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(5.))
                            .bg(rgba(if danger_badge { 0xFEE2E2FF } else { style.selector_bg }))
                            .text_size(px(10.5))
                            .text_color(rgba(if danger_badge { 0xB42B1EFF } else { style.secondary }))
                            .child(badge_text),
                    );
                }
                row = row.child(left).when(selected, |r| {
                    r.child(
                        Icon::new(IconName::Check)
                            .size(px(14.))
                            .text_color(rgba(title_color)),
                    )
                });
                if let (Some(profile), Some(_)) = (provider_profile, self.data_root.as_ref())
                    && profile.valid_default_permission(&entry.version)
                {
                    let is_default = saved_default_perm.as_deref() == Some(entry.version.as_str());
                    let target_mode = entry.version.clone();
                    let star_btn = div()
                        .id(("composer-perm-star", n))
                        .debug_selector(move || format!("composer-perm-star-{n}"))
                        .flex_none()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(7.))
                        .bg(rgba(if is_default { 0xFEF3C7FF } else { 0x00000000 }))
                        .text_size(px(11.5))
                        .text_color(rgba(if is_default { 0xB45309FF } else { style.caption }))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(0xFEF3C7CC)))
                        .child(if is_default {
                            locale.text("★ 默认", "★ Default")
                        } else {
                            "☆"
                        })
                        .on_mouse_down(MouseButton::Left, |_, w, cx| {
                            w.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(root) = v.data_root.as_deref() {
                                let next = if is_default { None } else { Some(target_mode.as_str()) };
                                let _ = profile.save_default_permission(root, next);
                                if let Some(cb) = v.on_default_permission_changed.clone() {
                                    cb(cx);
                                }
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }));
                    row = row.child(star_btn);
                }
            } else {
                let selected = current.selected_option(entry);
                let text = if speeds { &entry.label } else { &entry.native };
                row = row.child(div().flex_1().min_w_0().truncate().child(text.clone()))
                    .when(selected, |r| {
                        r.child(Icon::new(IconName::Check).size(px(14.)))
                    });
            }
            list = list.child(row);
        }
        if current.reveal_active.take() && current.active < rows.len() {
            if current.active + 1 == rows.len() { scroll.scroll_to_bottom(); }
            else { scroll.scroll_to_item(current.active); }
        }
        frame.child(surface.child(list)).into_any_element()
    }
}
