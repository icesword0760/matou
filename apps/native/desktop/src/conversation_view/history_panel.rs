use std::{cell::Cell, rc::Rc};

use matou_native_runtime::conversation::{
    ProviderId,
    history::{HistoryRow, ReplayCursor, ReplayPage},
};

use super::{
    history_process_group::HistoryEntry,
    process_group_view::GroupDisclosure,
    replay::{ReplayRow, ReplayRows},
    *,
};

struct PanelReplay {
    snapshot: String,
    earlier: Option<ReplayCursor>,
    later: Option<ReplayCursor>,
    oldest: Option<ReplayCursor>,
}

struct LegacyPage {
    provider: ProviderId,
    next: HistoryOffset,
    tail: HistoryOffset,
}

pub(super) struct HistoryPanel {
    pub(super) entries: ReplayRows,
    list: ListState,
    pub(super) viewport: Rc<Cell<Size<Pixels>>>,
    replay: Option<PanelReplay>,
    legacy: Option<LegacyPage>,
    pub(super) gap: bool,
    saved_groups: HashMap<String, GroupDisclosure>,
}

impl Default for HistoryPanel {
    fn default() -> Self {
        Self {
            entries: ReplayRows::default(),
            list: ListState::new(1, ListAlignment::Top, px(360.)),
            viewport: Rc::default(),
            replay: None,
            legacy: None,
            gap: false,
            saved_groups: HashMap::new(),
        }
    }
}

impl HistoryPanel {
    pub(super) fn is_replay(&self) -> bool {
        self.replay.is_some()
    }

    pub(super) fn snapshot(&self) -> Option<&str> {
        self.replay.as_ref().map(|page| page.snapshot.as_str())
    }

    fn has_page(&self) -> bool {
        self.is_replay() || self.legacy.is_some()
    }

    pub(super) fn tail(&self) -> Option<HistoryOffset> {
        self.legacy.as_ref().map(|page| page.tail)
    }

    fn replace_rows(&mut self, same_snapshot: bool) {
        let old = std::mem::take(&mut self.entries);
        if same_snapshot {
            for row in old.rows {
                if let ReplayRow::Group {
                    group, disclosure, ..
                } = row
                {
                    self.saved_groups
                        .insert(group.members[0].id.clone(), disclosure);
                }
            }
        } else {
            self.saved_groups.clear();
        }
    }

    fn prepend(
        &mut self,
        snapshot: &str,
        entries: Vec<HistoryEntry>,
        clear_existing: bool,
        cx: &mut App,
    ) {
        let inserted = entries.len();
        let saved = &mut self.saved_groups;
        self.entries.prepend(snapshot, entries, |first| {
            saved
                .remove(first)
                .unwrap_or_else(|| GroupDisclosure::new(cx))
        });
        let end = if clear_existing {
            self.list.item_count()
        } else {
            1
        };
        self.list.splice_focusable(
            1..end,
            self.entries
                .rows
                .iter()
                .take(inserted)
                .map(ReplayRow::focus_scope),
        );
    }

    fn visible_anchor(&self) -> Option<(String, Pixels)> {
        let top = self.list.logical_scroll_top();
        let (index, offset) = if let Some(index) = top.item_ix.checked_sub(1) {
            (index, top.offset_in_item)
        } else {
            let offset = self
                .list
                .bounds_for_item(1)
                .map_or(px(0.), |row| self.list.viewport_bounds().top() - row.top());
            (0, offset)
        };
        self.entries
            .rows
            .get(index)
            .map(|row| (row.first().id.clone(), offset))
    }

    fn at_bottom(&self) -> bool {
        let maximum = self.list.max_offset_for_scrollbar().height;
        maximum + self.list.scroll_px_offset_for_scrollbar().y <= px(0.5)
            && !self.entries.rows.is_empty()
            && self.list.viewport_bounds().size.height > px(0.)
    }

    fn restore_anchor(&self, anchor: Option<(String, Pixels)>) {
        let top = anchor.and_then(|(id, offset_in_item)| {
            self.entries.index(&id).map(|index| ListOffset {
                item_ix: index + 1,
                offset_in_item,
            })
        });
        self.list.scroll_to(top.unwrap_or(ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        }));
    }

    pub(super) fn receive_replay(
        &mut self,
        page: ReplayPage,
        provider: ProviderId,
        position: ReplayPosition,
        cx: &mut App,
    ) -> bool {
        let same_snapshot = self.snapshot() == Some(page.snapshot.as_str());
        if !same_snapshot
            && matches!(
                position,
                ReplayPosition::Before(_) | ReplayPosition::From(_)
            )
        {
            return false;
        }

        let anchor = self.visible_anchor();
        let prepend = matches!(position, ReplayPosition::Before(_));
        let keep_tail = prepend && self.at_bottom();
        if !prepend {
            self.replace_rows(same_snapshot);
            self.gap = false;
        }
        let entries = self.entries.project(
            provider,
            page.rows.into_iter().map(Some),
            super::replay::has_unlocated_gap(page.gap),
        );
        self.prepend(&page.snapshot, entries, !prepend, cx);
        let later = if prepend {
            self.replay.as_mut().and_then(|old| old.later.take())
        } else {
            page.later
        };
        self.replay = Some(PanelReplay {
            snapshot: page.snapshot,
            earlier: page.earlier,
            later,
            oldest: page.oldest,
        });
        self.legacy = None;
        self.gap |= page.gap.is_some();

        if keep_tail {
            self.list.scroll_to(ListOffset {
                item_ix: self.list.item_count(),
                offset_in_item: px(0.),
            });
        } else {
            self.restore_anchor(anchor);
        }
        true
    }

    pub(super) fn receive_legacy(
        &mut self,
        page: HistoryPage,
        tail: HistoryOffset,
        provider: ProviderId,
        recent: bool,
        cx: &mut App,
    ) {
        let anchor = self.visible_anchor();
        let same_snapshot = self
            .legacy
            .as_ref()
            .is_some_and(|page| page.provider == provider && page.tail == tail);
        self.replace_rows(same_snapshot);
        let snapshot = format!("{provider:?}:{}:{}", tail.byte, tail.block);
        let mut gaps = page.gaps.iter().map(|gap| gap.start).collect::<Vec<_>>();
        gaps.sort_unstable();
        let mut gaps = gaps.into_iter().peekable();
        let mut page_rows = Vec::new();
        for item in page.items {
            while gaps.next_if(|start| *start <= item.offset).is_some() {
                page_rows.push(None);
            }
            page_rows.push(Some(HistoryRow {
                timestamp_ms: None,
                id: item.id,
                kind: item.kind,
                payload: item.payload,
            }));
        }
        let mut entries = self.entries.project(provider, page_rows, false);
        if recent {
            // Keep the latest-first panel order. The tools inside each group
            // stay in transcript order so the calls precede their results.
            entries.reverse();
        }
        self.prepend(&snapshot, entries, true, cx);
        self.replay = None;
        self.legacy = Some(LegacyPage {
            provider,
            next: page.next_offset,
            tail,
        });
        self.gap = !page.gaps.is_empty();
        self.restore_anchor(anchor);
    }
}

impl ConversationView {
    pub(super) fn receive_legacy_history(
        &mut self,
        page: HistoryPage,
        tail: HistoryOffset,
        cx: &mut Context<Self>,
    ) {
        let provider = self
            .provider
            .map_or(ProviderId::Claude, |profile| profile.id());
        self.history_panel.receive_legacy(
            page,
            tail,
            provider,
            self.history_starts.last() == Some(&None),
            cx,
        );
    }

    pub(super) fn toggle_panel_group(
        &mut self,
        snapshot: &str,
        first: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((index, scope, closed)) = self
            .history_panel
            .entries
            .toggle(snapshot, first, window, cx)
        {
            let list = &self.history_panel.list;
            let index = index + 1;
            let mut top = list.logical_scroll_top();
            if closed && top.item_ix == index && top.offset_in_item > px(24.) {
                // The old viewport began inside the body that is disappearing.
                top.offset_in_item = px(0.);
            }
            list.splice_focusable(index..index + 1, [Some(scope)]);
            list.scroll_to(top);
            cx.notify();
        }
    }

    pub(super) fn render_history(
        &mut self,
        colors: SurfaceRolePalette,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.history_starts.is_empty() {
            self.history_starts.push(None);
            self.request_history(None);
        }
        let button = |id, label| {
            Button::new((id, cx.entity_id()))
                .small()
                .outline()
                .text_color(rgba(colors.text))
                .child(conversation_skin::label(label, colors.text))
        };
        let back = button(
            "conversation-history-return",
            self.strip_locale.text("返回", "Back"),
        )
        .flex_none()
        .h(px(24.))
        .debug_selector(|| "conversation-history-return".into())
        .on_click(cx.listener(|view, _, window, cx| view.close_history(window, cx)));
        let mut controls = div().flex();
        if let Some(page) = &self.history_panel.replay {
            if let Some(cursor) = page.earlier.clone() {
                controls = controls.child(
                    button("conversation-history-panel-earlier", "加载更早消息")
                        .disabled(self.history_pending)
                        .debug_selector(|| "conversation-history-panel-earlier".into())
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.request_panel(ReplayPosition::Before(cursor.clone()), None);
                            cx.notify();
                        })),
                );
            }
            if let Some(oldest) = page.oldest.clone() {
                controls = controls.child(
                    button("conversation-history-start", "从头查看")
                        .disabled(self.history_pending)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.request_panel(ReplayPosition::From(oldest.clone()), None);
                            cx.notify();
                        })),
                );
            }
            if let Some(later) = page.later.clone() {
                controls = controls.child(
                    button("conversation-history-next", "下一页")
                        .disabled(self.history_pending)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.request_panel(ReplayPosition::From(later.clone()), None);
                            cx.notify();
                        })),
                );
            }
        } else if self.history_starts.last() == Some(&None) {
            controls = controls.child(
                button("conversation-history-start", "从头查看")
                    .disabled(self.history_pending)
                    .on_click(cx.listener(|view, _, _, cx| {
                        let from = Some(HistoryOffset::default());
                        view.history_starts.push(from);
                        view.request_history(from);
                        cx.notify();
                    })),
            );
        } else {
            let next = self
                .history_panel
                .legacy
                .as_ref()
                .and_then(|page| (page.next < page.tail).then_some(page.next));
            controls = controls
                .child(
                    button("conversation-history-previous", "上一页")
                        .disabled(self.history_pending || self.history_starts.len() < 2)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.history_starts.pop();
                            view.request_history(view.history_starts.last().copied().flatten());
                            cx.notify();
                        })),
                )
                .child(
                    button("conversation-history-next", "下一页")
                        .disabled(self.history_pending || next.is_none())
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if let Some(next) = next {
                                view.history_starts.push(Some(next));
                                view.request_history(Some(next));
                                cx.notify();
                            }
                        })),
                );
        }
        let view = cx.weak_entity();
        let viewport = self.history_panel.viewport.clone();
        conversation_surface(&self.skin, colors.background)
            .text_color(rgba(colors.text))
            .text_size(px(13.))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .h(px(42.))
                    .items_center()
                    .justify_between()
                    .px(px(10.))
                    .bg(rgba(colors.background))
                    .border_b_1()
                    .border_color(rgba(colors.border))
                    .child("会话历史")
                    .child(controls.child(back)),
            )
            .child(
                div()
                    .relative()
                    .debug_selector(|| "conversation-history-content".into())
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .on_scroll_wheel(stop_vertical_scroll)
                    .child(
                        canvas(
                            move |bounds, _, _| viewport.set(bounds.size),
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .child(
                        list(self.history_panel.list.clone(), move |index, window, cx| {
                            view.update(cx, |view, cx| {
                                conversation_skin::mount(&view.skin, cx);
                                view.render_panel_row(index, window, cx).into_any_element()
                            })
                            .unwrap_or_else(|_| div().into_any_element())
                        })
                        .size_full()
                        .min_h_0(),
                    ),
            )
    }

    fn render_panel_row(&self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let style = ConversationStyle::resolve(&self.skin);
        let Some(row_index) = index.checked_sub(1) else {
            return self.render_panel_info(&style, cx);
        };
        let Some(row) = self.history_panel.entries.rows.get(row_index) else {
            return div();
        };
        let row_kind = row.first().kind.into();
        let previous = row_index
            .checked_sub(1)
            .and_then(|prior| self.history_panel.entries.rows.get(prior))
            .map(|prior| prior.first().kind.into());
        let content = self.render_replay_row(HistorySurface::Panel, row, window, cx);
        let row = if matches!(row, ReplayRow::Group { .. }) {
            content
        } else {
            message_row(&style).child(message_column(&style).child(content))
        };
        row.pt(px(flow_gap(previous, row_kind)))
            .when(index == self.history_panel.entries.rows.len(), |row| {
                row.pb(px(16.))
            })
    }

    fn render_panel_info(&self, style: &ConversationStyle, cx: &mut Context<Self>) -> Div {
        let colors = self.colors();
        let mut column = message_column(style).flex().flex_col().gap(px(4.));
        if self.show_saved_draft && !self.input.draft.read(cx).text.is_empty() {
            column = column.child(
                framed_panel(colors)
                    .child(conversation_text("未发送的草稿").text_color(rgba(colors.muted)))
                    .child(conversation_text(&self.input.draft.read(cx).text)),
            );
        }
        let live_blank =
            self.timeline.items().is_empty() && matches!(self.engine, EngineState::Ready { .. });
        if self.history_failed
            || (self.history_panel.gap && !(live_blank && !self.history_panel.is_replay()))
        {
            column = column
                .child(conversation_text("完整历史暂不可回填").text_color(rgba(colors.muted)));
        }
        if self.history_pending && !self.history_panel.has_page() {
            column = column.child(conversation_text("正在读取会话记录…"));
        } else if self.history_failed {
            column = column.child(
                Button::new(("conversation-history-retry", cx.entity_id()))
                    .small()
                    .outline()
                    .text_color(rgba(colors.text))
                    .child(conversation_skin::label("重试", colors.text))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.retry_panel();
                        cx.notify();
                    })),
            );
        } else if self.history_panel.has_page()
            && self.history_panel.entries.rows.is_empty()
            && (!self.history_panel.gap || (live_blank && !self.history_panel.is_replay()))
        {
            column = column.child(conversation_text("暂无历史记录"));
        }
        message_row(style).child(column)
    }
}

#[cfg(test)]
mod tests {
    use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
    use gpui::{TestAppContext, VisualTestContext};
    use matou_native_runtime::conversation::history::{
        HistoryGap, HistoryGapKind, HistoryItem, HistoryResult,
    };
    use serde_json::json;

    use super::*;

    fn open(cx: &mut Context<ConversationView>, provider: ProviderId) -> ConversationView {
        let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
        view.configure_provider(ProviderProfile::for_provider(provider).ok());
        view.send_action = Some(Arc::new(|_| true));
        view.history_open = true;
        view
    }

    fn draw(window: &mut VisualTestContext) {
        window.update(|window, cx| window.draw(cx).clear());
    }

    fn deliver(
        view: &mut ConversationView,
        result: HistoryResult,
        cx: &mut Context<ConversationView>,
    ) {
        view.handle_runtime_update(
            ConversationUpdate::HistoryResult {
                request: view.panel_request.clone().expect("panel read"),
                result,
            },
            cx,
        );
    }

    fn head(window: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
        window.debug_bounds(selector).unwrap()
    }

    fn disclosure<'a>(view: &'a ConversationView, id: &str) -> &'a GroupDisclosure {
        let index = view.history_panel.entries.index(id).unwrap();
        let ReplayRow::Group { disclosure, .. } = &view.history_panel.entries.rows[index] else {
            panic!("expected group for {id}");
        };
        disclosure
    }

    fn legacy_item(
        position: u64,
        id: &str,
        kind: HistoryItemKind,
        payload: serde_json::Value,
    ) -> HistoryItem {
        HistoryItem {
            id: id.to_owned(),
            offset: HistoryOffset::at_byte(position),
            kind,
            payload,
        }
    }

    fn row(id: &str, kind: HistoryItemKind, payload: serde_json::Value) -> HistoryRow {
        HistoryRow {
            timestamp_ms: None,
            id: id.to_owned(),
            kind,
            payload,
        }
    }

    fn replay_page(rows: Vec<HistoryRow>, earlier: Option<ReplayCursor>) -> HistoryResult {
        HistoryResult::Page(ReplayPage {
            final_reply: None,
            snapshot: "panel".into(),
            images: vec![],
            rows,
            earlier,
            later: None,
            oldest: None,
            gap: None,
        })
    }

    fn earlier_cursor(position: usize) -> ReplayCursor {
        serde_json::from_value(json!({
            "source":"Panel", "snapshot":"panel", "position":position, "provider":"Dsh"
        }))
        .unwrap()
    }

    fn press(visual: &mut VisualTestContext, key: &str) {
        let keystroke = Keystroke::parse(key).unwrap();
        visual.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
        });
        visual.simulate_event(KeyUpEvent { keystroke });
        draw(visual);
    }

    #[::core::prelude::v1::test]
    fn legacy_groups_open_independently_by_mouse_and_keyboard_and_restore_focus() {
        use HistoryItemKind::*;
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| open(cx, ProviderId::Claude));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(480.), px(600.)));
        draw(&mut visual);
        host.update(&mut cx, |view, _, cx| {
            deliver(view, HistoryResult::Legacy {
                page: HistoryPage {
                    items: vec![
                        legacy_item(0, "read", ToolUse, json!({"id":"call-read","name":"Read","input":{"file_path":"note.md"}})),
                        legacy_item(1, "read-result", ToolResult, json!({"tool_use_id":"call-read","content":"a note"})),
                        legacy_item(2, "reply", Assistant, json!("I read the note.")),
                        legacy_item(3, "bash", ToolUse, json!({"id":"call-bash","name":"Bash","input":{"command":"exit 1"}})),
                        legacy_item(4, "failed-result", ToolResult, json!({"tool_use_id":"call-bash","is_error":true,"content":"command failed"})),
                    ],
                    next_offset: HistoryOffset::at_byte(5),
                    gaps: vec![],
                },
                tail: HistoryOffset::at_byte(5),
            }, cx);
        }).unwrap();
        draw(&mut visual);
        assert_eq!(
            head(&mut visual, "conversation-history-process-head-bash")
                .size
                .height,
            px(24.)
        );
        assert!(visual.debug_bounds("conversation-process-icon-✕").is_some());
        assert!(visual.debug_bounds("conversation-process-icon-✓").is_some());
        assert!(
            visual
                .debug_bounds("conversation-history-tool-bash")
                .is_none()
        );
        assert!(
            visual
                .debug_bounds("conversation-history-tool-read")
                .is_none()
        );
        let collapsed_height = host
            .update(&mut cx, |view, _, _| {
                view.history_panel
                    .list
                    .bounds_for_item(1)
                    .unwrap()
                    .size
                    .height
            })
            .unwrap();

        let failed_head = head(&mut visual, "conversation-history-process-head-bash");
        visual.simulate_click(failed_head.center(), Modifiers::none());
        draw(&mut visual);
        host.update(&mut cx, |view, window, _| {
            window.focus(disclosure(view, "read").head());
        })
        .unwrap();
        draw(&mut visual);
        press(&mut visual, "enter");
        assert!(
            visual
                .debug_bounds("conversation-history-tool-bash")
                .is_some()
        );
        assert!(
            visual
                .debug_bounds("conversation-history-tool-read")
                .is_some()
        );

        host.update(&mut cx, |view, window, cx| {
            let failed_head = disclosure(view, "bash").head().clone();
            window.focus(&failed_head);
            window.focus_next();
            assert!(!failed_head.is_focused(window));
            assert!(
                disclosure(view, "bash")
                    .scope()
                    .contains_focused(window, cx)
            );
            view.toggle_panel_group("Claude:5:0", "bash", window, cx);
            assert!(failed_head.is_focused(window));
            assert!(!disclosure(view, "bash").is_open());
        })
        .unwrap();
        draw(&mut visual);
        host.update(&mut cx, |view, window, cx| {
            window.focus_next();
            assert!(
                !disclosure(view, "bash")
                    .scope()
                    .contains_focused(window, cx)
            );
            window.focus(disclosure(view, "read").head());
        })
        .unwrap();
        draw(&mut visual);
        press(&mut visual, "space");
        host.update(&mut cx, |view, _, _| {
            assert!(!disclosure(view, "bash").is_open());
            assert!(!disclosure(view, "read").is_open());
            assert_eq!(
                view.history_panel
                    .list
                    .bounds_for_item(1)
                    .unwrap()
                    .size
                    .height,
                collapsed_height
            );
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn expanded_panel_group_is_capped_and_wheels_continue_in_the_history_list() {
        use HistoryItemKind::*;
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| open(cx, ProviderId::Dsh));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(360.), px(442.)));
        draw(&mut visual);
        host.update(&mut cx, |view, _, cx| {
            let rows = (0..35)
                .map(|i| {
                    row(
                        &format!("read-{i}"),
                        ToolResult,
                        json!({"name":"read","input":{"file_path":format!("file-{i}.txt")}}),
                    )
                })
                .chain((0..20).map(|i| {
                    row(
                        &format!("reply-{i}"),
                        Assistant,
                        json!(format!("Reply {i}")),
                    )
                }));
            deliver(view, replay_page(rows.collect(), None), cx);
        })
        .unwrap();
        draw(&mut visual);
        let read_head = head(&mut visual, "conversation-history-process-head-read-0");
        visual.simulate_click(read_head.center(), Modifiers::none());
        draw(&mut visual);
        let bounds = visual.debug_bounds("conversation-history-content").unwrap();
        let body = visual.debug_bounds("conversation-process-scroll").unwrap();
        assert_eq!(body.size.height, px(200.));
        assert!(body.right() <= bounds.right());
        let first = visual
            .debug_bounds("conversation-history-tool-read-0")
            .unwrap();
        let second = visual
            .debug_bounds("conversation-history-tool-read-1")
            .unwrap();
        assert_eq!(second.top() - first.bottom(), px(4.));

        let wheel = |delta| ScrollWheelEvent {
            position: body.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        };
        let header_before = head(&mut visual, "conversation-history-process-head-read-0");
        visual.simulate_event(wheel(-4000.));
        draw(&mut visual);
        assert_eq!(
            head(&mut visual, "conversation-history-process-head-read-0"),
            header_before
        );
        assert!(
            visual
                .debug_bounds("conversation-history-tool-read-34")
                .unwrap()
                .intersects(&body)
        );
        visual.simulate_event(wheel(-110.));
        draw(&mut visual);
        host.update(&mut cx, |view, _, _| {
            assert!(view.history_panel.list.scroll_px_offset_for_scrollbar().y < px(0.));
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn prepending_a_dsh_page_preserves_pixels_and_tail_without_joining_the_seam() {
        use HistoryItemKind::*;
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| open(cx, ProviderId::Dsh));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(420.), px(370.)));
        draw(&mut visual);
        host.update(&mut cx, |view, _, cx| {
            let mut rows = vec![
                row(
                    "orphan",
                    ToolResult,
                    json!({"tool_use_id":"cross-page","name":"read","content":"a result"}),
                ),
                row("boundary", Assistant, json!("Newer page")),
                row(
                    "recent-read",
                    ToolResult,
                    json!({"name":"read","input":{"file_path":"newer.md"}}),
                ),
            ];
            rows.extend((0..24).map(|i| {
                row(
                    &format!("reply-{i}"),
                    Assistant,
                    json!(format!("Reply {i}")),
                )
            }));
            deliver(view, replay_page(rows, Some(earlier_cursor(2))), cx);
        })
        .unwrap();
        draw(&mut visual);
        assert!(
            visual
                .debug_bounds("conversation-history-tool-orphan")
                .is_some()
        );
        let load = visual
            .debug_bounds("conversation-history-panel-earlier")
            .unwrap();
        let recent = head(&mut visual, "conversation-history-process-head-recent-read");
        visual.simulate_click(recent.center(), Modifiers::none());
        draw(&mut visual);
        host.update(&mut cx, |view, _, cx| {
            let list = &view.history_panel.list;
            list.scroll_to(ListOffset {
                item_ix: 2,
                offset_in_item: px(6.),
            });
            cx.notify();
        })
        .unwrap();
        draw(&mut visual);
        let prior = head(&mut visual, "conversation-history-process-head-recent-read");
        visual.simulate_click(load.center(), Modifiers::none());
        host.update(&mut cx, |view, _, cx| {
            assert_eq!(view.panel_request.as_ref().unwrap().position, ReplayPosition::Before(earlier_cursor(2)));
            deliver(view, replay_page(vec![
                row("older-note", User, json!("Earlier user message")),
                row("older-use", ToolUse, json!({"id":"cross-page","name":"read"})),
            ], Some(earlier_cursor(1))), cx);
            let panel = &view.history_panel;
            assert!(matches!(&panel.entries.rows[1], ReplayRow::Group { group, .. } if group.members.len() == 1));
            assert!(matches!(&panel.entries.rows[2], ReplayRow::Plain(row) if row.id == "orphan"));
            assert_eq!(panel.visible_anchor(), Some(("boundary".into(), px(6.))));
        }).unwrap();
        draw(&mut visual);
        assert_eq!(
            head(&mut visual, "conversation-history-process-head-recent-read").top(),
            prior.top()
        );
        assert!(
            visual
                .debug_bounds("conversation-history-tool-recent-read")
                .is_some()
        );

        host.update(&mut cx, |view, _, cx| {
            let list = &view.history_panel.list;
            list.scroll_to(ListOffset {
                item_ix: list.item_count(),
                offset_in_item: px(0.),
            });
            cx.notify();
        })
        .unwrap();
        draw(&mut visual);
        visual.simulate_click(load.center(), Modifiers::none());
        host.update(&mut cx, |view, _, cx| {
            assert!(view.history_panel.at_bottom());
            deliver(
                view,
                replay_page(
                    vec![row("oldest", User, json!("Oldest user message"))],
                    None,
                ),
                cx,
            );
        })
        .unwrap();
        draw(&mut visual);
        host.update(&mut cx, |view, _, _| {
            assert!(view.history_panel.at_bottom())
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn legacy_pages_project_on_each_read_and_only_restore_a_matching_visible_row() {
        use HistoryItemKind::*;
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| open(cx, ProviderId::Antigravity));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(480.), px(370.)));
        draw(&mut visual);
        host.update(&mut cx, |view, _, cx| {
            view.history_starts.push(Some(HistoryOffset::default()));
            let items = (0..20)
                .map(|i| {
                    legacy_item(
                        i,
                        &format!("msg-{i}"),
                        Assistant,
                        json!(format!("Reply {i}")),
                    )
                })
                .collect();
            deliver(
                view,
                HistoryResult::Legacy {
                    page: HistoryPage {
                        items,
                        next_offset: HistoryOffset::at_byte(20),
                        gaps: vec![],
                    },
                    tail: HistoryOffset::at_byte(90),
                },
                cx,
            );
        })
        .unwrap();
        draw(&mut visual);
        host.update(&mut cx, |view, _, cx| {
            view.history_panel.list.scroll_to(ListOffset {
                item_ix: 4,
                offset_in_item: px(7.),
            });
            cx.notify();
        })
        .unwrap();
        draw(&mut visual);
        host.update(&mut cx, |view, _, cx| {
            view.request_history(Some(HistoryOffset::at_byte(3)));
            let mut items = (3..20)
                .map(|i| {
                    legacy_item(
                        i,
                        &format!("msg-{i}"),
                        Assistant,
                        json!(format!("Reply {i}")),
                    )
                })
                .collect::<Vec<_>>();
            items.extend([
                legacy_item(
                    20,
                    "call-1",
                    ToolUse,
                    json!({"name":"read","input":{"kind":"read"}}),
                ),
                legacy_item(
                    22,
                    "call-2",
                    ToolUse,
                    json!({"name":"read","input":{"kind":"read"}}),
                ),
            ]);
            deliver(
                view,
                HistoryResult::Legacy {
                    page: HistoryPage {
                        items,
                        next_offset: HistoryOffset::at_byte(23),
                        gaps: vec![HistoryGap {
                            start: HistoryOffset::at_byte(21),
                            end: HistoryOffset::at_byte(22),
                            kind: HistoryGapKind::CorruptRecord,
                        }],
                    },
                    tail: HistoryOffset::at_byte(90),
                },
                cx,
            );
            assert_eq!(
                view.history_panel.visible_anchor(),
                Some(("msg-3".into(), px(7.)))
            );
            assert_eq!(view.history_panel.entries.index("call-1"), Some(17));
            assert_eq!(view.history_panel.entries.index("call-2"), Some(18));

            view.request_history(Some(HistoryOffset::at_byte(23)));
            deliver(
                view,
                HistoryResult::Legacy {
                    page: HistoryPage {
                        items: vec![legacy_item(23, "another-page", User, json!("A new page"))],
                        next_offset: HistoryOffset::at_byte(24),
                        gaps: vec![],
                    },
                    tail: HistoryOffset::at_byte(90),
                },
                cx,
            );
            assert_eq!(view.history_panel.list.logical_scroll_top().item_ix, 0);
        })
        .unwrap();
    }
}
