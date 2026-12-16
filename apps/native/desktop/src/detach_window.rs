use std::collections::BTreeMap;

use matou_native_core::sessions::InterfaceLocale;

/// The card stays in this mount while the detached window presents its session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetachedMount {
    pub main_window_id: String,
    pub scene_id: String,
    pub mount_id: String,
    pub session_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetachedSession {
    pub mount: DetachedMount,
    pub window_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetachOutcome {
    Open(DetachedSession),
    FocusExisting(DetachedSession),
    WindowIdInUse,
}

/// Tracks the presentation of a session for the lifetime of the desktop process.
#[derive(Default)]
pub struct DetachedWindows {
    by_window: BTreeMap<String, DetachedSession>,
}

impl DetachedWindows {
    /// Reserve the presentation before opening a child. Use a fresh window ID
    /// for each attempt so a late close cannot affect a subsequent detach.
    /// If opening fails, pass its ID to `window_closed` to restore the mount.
    pub fn detach(&mut self, mount: DetachedMount, window_id: String) -> DetachOutcome {
        if let Some(existing) = self.for_session(&mount.session_id) {
            return DetachOutcome::FocusExisting(existing.clone());
        }
        if self.by_window.contains_key(&window_id) {
            return DetachOutcome::WindowIdInUse;
        }
        let detached = DetachedSession { mount, window_id };
        self.by_window
            .insert(detached.window_id.clone(), detached.clone());
        DetachOutcome::Open(detached)
    }

    pub fn for_session(&self, session_id: &str) -> Option<&DetachedSession> {
        self.by_window
            .values()
            .find(|detached| detached.mount.session_id == session_id)
    }

    /// Route focus through the owning main window to the requested session.
    pub fn focus_target(&self, main_window_id: &str, session_id: &str) -> Option<&str> {
        let detached = self.for_session(session_id)?;
        (detached.mount.main_window_id == main_window_id).then_some(detached.window_id.as_str())
    }

    /// The terminal and the recovery-water overlay share this presentation owner.
    pub fn presentation_window<'a>(
        &'a self,
        session_id: &str,
        attached_window_id: &'a str,
    ) -> &'a str {
        self.for_session(session_id)
            .map_or(attached_window_id, |detached| detached.window_id.as_str())
    }

    /// Restore the captured mount and close the child identified by the result.
    pub fn return_to_main(&mut self, window_id: &str) -> Option<DetachedSession> {
        self.by_window.remove(window_id)
    }

    /// Restore the captured mount when the OS closes the child. A duplicate
    /// close following an explicit return or discard is a no-op.
    pub fn window_closed(&mut self, window_id: &str) -> Option<DetachedSession> {
        self.return_to_main(window_id)
    }

    /// Call on archive or removal. The result identifies the child to close.
    /// The caller leaves the card archived or removed.
    pub fn discard_session(&mut self, session_id: &str) -> Option<DetachedSession> {
        let window_id = self.for_session(session_id)?.window_id.clone();
        self.by_window.remove(&window_id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetachedWindowAction {
    Focus,
    ReturnToMain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DetachedPlaceholderCopy {
    pub badge: &'static str,
    pub body: &'static str,
    pub return_to_tab: &'static str,
}

pub fn detached_placeholder_copy(locale: InterfaceLocale) -> DetachedPlaceholderCopy {
    DetachedPlaceholderCopy {
        badge: locale.text("已脱出", "Detached"),
        body: locale.text(
            "终端正在独立窗口中运行，进程与会话保持不变。",
            "The terminal is running in a separate window. Its process and session are unchanged.",
        ),
        return_to_tab: locale.text("归还到当前页签", "Return to this tab"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetachedHeaderStatus {
    Running,
    ReadOnly,
    TeamMember,
}

pub fn detached_header_status(
    locale: InterfaceLocale,
    status: DetachedHeaderStatus,
) -> &'static str {
    match status {
        DetachedHeaderStatus::Running => locale.text(
            "独立窗口 · 会话保持运行",
            "Detached window · Session keeps running",
        ),
        DetachedHeaderStatus::ReadOnly => {
            locale.text("独立窗口 · 只读历史", "Detached window · Read-only history")
        }
        DetachedHeaderStatus::TeamMember => {
            locale.text("独立窗口 · 队友摘要", "Detached window · Teammate summary")
        }
    }
}

/// Header insets shared with probes and the parent wiring. On macOS the title
/// must clear the red/yellow/green traffic lights; the right edge keeps the
/// frozen 12pt inset.
pub const DETACHED_HEADER_LEFT_INSET_MACOS: f32 = 80.;
pub const DETACHED_HEADER_LEFT_INSET_OTHER: f32 = 12.;
pub const DETACHED_HEADER_RIGHT_INSET: f32 = 12.;

/// Actual left inset used by the detached header in this build.
pub const fn detached_header_left_inset() -> f32 {
    if cfg!(target_os = "macos") {
        DETACHED_HEADER_LEFT_INSET_MACOS
    } else {
        DETACHED_HEADER_LEFT_INSET_OTHER
    }
}

mod view {
    use std::rc::Rc;

    use gpui::{prelude::*, *};
    use matou_native_desktop::skin_decorations::{paint_skin_fill, render_decoration_layers};

    #[cfg(debug_assertions)]
    thread_local! {
        static HEADER_PROBE: std::cell::Cell<Option<Option<(Pixels, Rgba)>>> =
            const { std::cell::Cell::new(None) };
    }

    #[cfg(debug_assertions)]
    pub fn probe_detached_header(draw: impl FnOnce()) -> Option<(Pixels, Rgba)> {
        HEADER_PROBE.set(Some(None));
        draw();
        HEADER_PROBE.take().flatten()
    }

    use super::*;
    use crate::ui_text::ui_text;

    type DetachedActionHandler = Rc<dyn Fn(DetachedWindowAction, &mut Window, &mut App)>;

    /// `.detached-placeholder`: centered title/badge, one body paragraph and the
    /// return button. The body focuses the child window; the return button
    /// stops the click so ReturnToMain cannot also emit Focus.
    pub fn detached_placeholder(
        title: impl Into<SharedString>,
        locale: InterfaceLocale,
        light: bool,
        conversation: bool,
        on_action: impl Fn(DetachedWindowAction, &mut Window, &mut App) + 'static,
    ) -> gpui::AnyElement {
        let title: SharedString = title.into();
        let mut copy = detached_placeholder_copy(locale);
        if conversation {
            copy.body = locale.text(
                "会话已移到独立窗口。点击这里继续。",
                "This conversation is in a separate window. Click here to continue.",
            );
        }
        let handler: DetachedActionHandler = Rc::new(on_action);
        let focus_handler = handler.clone();
        let return_handler = handler;

        div()
            .id("detached-placeholder")
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .bg(rgb(if light { 0xf1f4f9 } else { 0x10141b }))
            .text_color(rgb(if light { 0x526078 } else { 0x8792a6 }))
            .text_size(px(16.))
            .text_center()
            .cursor_pointer()
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                focus_handler(DetachedWindowAction::Focus, window, cx);
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .child(div().font_weight(FontWeight::BOLD).child(ui_text(title)))
                    .child(
                        div()
                            .px(px(6.))
                            .py(px(3.))
                            .rounded(px(999.))
                            .bg(rgb(if light { 0xdbe7fb } else { 0x202b42 }))
                            .text_color(rgb(if light { 0x375482 } else { 0xaac0ed }))
                            .text_size(px(10.))
                            .child(ui_text(copy.badge)),
                    ),
            )
            .child(
                div()
                    .mt(px(10.))
                    .mb(px(14.))
                    .text_size(px(11.))
                    .child(ui_text(copy.body)),
            )
            .child(
                div()
                    .id("detached-placeholder-return")
                    .tab_index(0)
                    .px(px(10.))
                    .py(px(6.))
                    .border_1()
                    .border_color(rgb(if light { 0xbfccdf } else { 0x35415a }))
                    .rounded(px(6.))
                    .bg(rgb(if light { 0xe8eef8 } else { 0x1a2333 }))
                    .text_color(rgb(if light { 0x354b70 } else { 0xcbd8f1 }))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        return_handler(DetachedWindowAction::ReturnToMain, window, cx);
                    })
                    .child(ui_text(copy.return_to_tab)),
            )
            .into_any_element()
    }

    /// `.detached-terminal-app > header`: the frozen 42px title bar with a
    /// dark/light palette. The title/status drag region and the return control
    /// are separate elements so dragging never starts on the button.
    pub fn detached_window_header(
        title: impl Into<SharedString>,
        locale: InterfaceLocale,
        status: DetachedHeaderStatus,
        light: bool,
        on_action: impl Fn(DetachedWindowAction, &mut Window, &mut App) + 'static,
    ) -> gpui::AnyElement {
        detached_window_header_with_notification(
            title, locale, status, light, None, None, None, None, false, on_action,
        )
    }

    /// Append the native caption controls at the right edge on Windows.
    #[cfg(target_os = "windows")]
    pub fn detached_window_header_with_caption(
        title: impl Into<SharedString>,
        locale: InterfaceLocale,
        status: DetachedHeaderStatus,
        light: bool,
        maximized: bool,
        on_action: impl Fn(DetachedWindowAction, &mut Window, &mut App) + 'static,
    ) -> gpui::AnyElement {
        detached_window_header_with_notification(
            title,
            locale,
            status,
            light,
            Some(maximized),
            None,
            None,
            None,
            false,
            on_action,
        )
    }

    pub fn detached_window_header_with_notification(
        title: impl Into<SharedString>,
        locale: InterfaceLocale,
        status: DetachedHeaderStatus,
        light: bool,
        maximized: Option<bool>,
        skin: Option<&crate::skin_engine::ResolvedSkin>,
        notification_badge: Option<gpui::AnyElement>,
        status_menu: Option<gpui::AnyElement>,
        compact: bool,
        on_action: impl Fn(DetachedWindowAction, &mut Window, &mut App) + 'static,
    ) -> gpui::AnyElement {
        let title: SharedString = title.into();
        let copy = detached_placeholder_copy(locale);
        let status = match (compact, status) {
            (true, DetachedHeaderStatus::Running) => None,
            (true, DetachedHeaderStatus::ReadOnly) => Some(locale.text("只读", "Read-only")),
            (true, DetachedHeaderStatus::TeamMember) => Some(locale.text("队友", "Teammate")),
            (false, status) => Some(detached_header_status(locale, status)),
        };
        // Caption controls only replace the right inset on Windows. Keeping the
        // old function signature means its existing callers and probes still
        // measure the original 12pt edge.
        let captioned = maximized.is_some() && cfg!(target_os = "windows");
        let right_inset = if captioned {
            0.
        } else {
            DETACHED_HEADER_RIGHT_INSET
        };
        let custom = skin.filter(|skin| skin.is_custom);
        let border = custom.map_or_else(
            || if light { rgb(0xe8e8e8) } else { rgb(0x252a33) },
            |skin| rgba(skin.palette.chrome.divider),
        );
        let background = custom.map_or_else(
            || if light { rgb(0xffffff) } else { rgb(0x11151c) },
            |skin| rgba(skin.palette.chrome.background),
        );
        let foreground = custom.map_or_else(
            || if light { rgb(0x2f3547) } else { rgb(0xdce3ef) },
            |skin| {
                rgba(if skin.detached_uses_card_header() {
                    skin.card_states.title_text
                } else {
                    skin.palette.chrome.text
                })
            },
        );
        let status_color = custom.map_or_else(
            || if light { rgb(0x606572) } else { rgb(0x748096) },
            |skin| {
                rgba(if skin.detached_uses_card_header() {
                    skin.palette.cards.action_text
                } else {
                    skin.topbar_ext.path_text
                })
            },
        );
        let button_border = custom.map_or_else(
            || if light { rgb(0xe8e8e8) } else { rgb(0x35415a) },
            |skin| rgba(skin.popover.border),
        );
        let button_background = custom.map_or_else(
            || if light { rgb(0xf7f8fa) } else { rgb(0x1a2333) },
            |skin| rgba(skin.settings_ext.secondary_btn_bg),
        );
        let button_text = custom.map_or_else(
            || if light { rgb(0x2f3547) } else { rgb(0xcbd8f1) },
            |skin| rgba(skin.settings_ext.secondary_btn_text),
        );
        let button_hover = custom.map_or_else(
            || if light { rgb(0xf0f2f5) } else { rgb(0x202b42) },
            |skin| rgba(skin.topbar_ext.icon_hover_bg),
        );

        let header = div();
        #[cfg(debug_assertions)]
        let header = header.when(HEADER_PROBE.with(|probe| probe.get().is_some()), |header| {
            header.on_children_prepainted(move |children, _, _| {
                HEADER_PROBE.set(Some(
                    children.first().map(|bounds| (bounds.left(), background)),
                ));
            })
        });
        let header = header
            .id("detached-window-header")
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .h(px(42.))
            .pl(px(detached_header_left_inset()))
            .pr(px(right_inset))
            .gap(px(8.))
            .border_b_1()
            .border_color(border)
            .relative()
            .when(
                custom.is_none_or(|skin| {
                    !skin.detached_uses_card_header() && !skin.has_topbar_background()
                }),
                |header| header.bg(background),
            )
            .text_color(foreground)
            .when_some(
                custom.filter(|skin| {
                    skin.detached_uses_card_header() || skin.has_topbar_background()
                }),
                |header, skin| {
                    let (fill, layers) = if skin.detached_uses_card_header() {
                        (&skin.fills.card_header_bg, &skin.decorations.card_header)
                    } else {
                        (&skin.fills.topbar_bg, &skin.decorations.topbar_bg)
                    };
                    header
                        .child(div().absolute().inset_0().child(paint_skin_fill(fill, 0.)))
                        .child(render_decoration_layers(layers, true))
                },
            )
            .child(
                div()
                    .id("detached-window-drag")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .items_center()
                    .gap(px(8.))
                    .window_control_area(WindowControlArea::Drag)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(16.))
                            .font_weight(FontWeight::BOLD)
                            .child(ui_text(title)),
                    )
                    .children(notification_badge)
                    .children(status.map(|status|
                        div()
                            .min_w_0()
                            .max_w(relative(0.65))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(10.))
                            .text_color(status_color)
                            .child(ui_text(status))
                    )),
            )
            .children(status_menu)
            .child(
                div()
                    .id("detached-window-return")
                    .tab_index(0)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(24.))
                    .px(px(10.))
                    .when(captioned, |button| button.mr(px(4.)))
                    .border_1()
                    .border_color(button_border)
                    .rounded(px(6.))
                    .bg(button_background)
                    .text_color(button_text)
                    .text_size(px(11.))
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .hover(move |style| style.bg(button_hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_action(DetachedWindowAction::ReturnToMain, window, cx);
                    })
                    .child(ui_text(if compact { locale.text("归还", "Return") } else { copy.return_to_tab })),
            );
        #[cfg(target_os = "windows")]
        let header = if let Some(maximized) = maximized {
            let official;
            let skin = if let Some(skin) = skin {
                skin
            } else {
                official = crate::skin_engine::resolve_builtin_skin(
                    if light {
                        crate::theme_tokens::AppTheme::Light
                    } else {
                        crate::theme_tokens::AppTheme::Dark
                    },
                    0,
                );
                &official
            };
            header.child(crate::windows_titlebar::windows_caption_controls(
                42., skin, maximized,
            ))
        } else {
            header
        };
        #[cfg(not(target_os = "windows"))]
        let header = {
            let _ = maximized;
            header
        };
        header.into_any_element()
    }
}

#[cfg(target_os = "windows")]
pub use view::detached_window_header_with_caption;
pub use view::{
    detached_placeholder, detached_window_header, detached_window_header_with_notification,
};

#[cfg(debug_assertions)]
pub use view::probe_detached_header;

#[cfg(test)]
mod tests {
    use super::*;

    fn mount(session_id: &str) -> DetachedMount {
        DetachedMount {
            main_window_id: "main".into(),
            scene_id: "scene".into(),
            mount_id: format!("mount-{session_id}"),
            session_id: session_id.into(),
        }
    }

    #[test]
    fn detaches_multiple_cards_and_resolves_their_presentation_and_focus() {
        let mut windows = DetachedWindows::default();
        let first = DetachedSession {
            mount: mount("a"),
            window_id: "a-child".into(),
        };
        assert_eq!(
            windows.detach(first.mount.clone(), first.window_id.clone()),
            DetachOutcome::Open(first.clone()),
        );
        assert!(matches!(
            windows.detach(mount("b"), "b-child".into()),
            DetachOutcome::Open(_)
        ));
        assert_eq!(windows.for_session("a"), Some(&first));
        assert_eq!(windows.focus_target("main", "a"), Some("a-child"));
        assert_eq!(windows.focus_target("other-main", "a"), None);
        assert_eq!(windows.presentation_window("a", "main"), "a-child");
        assert_eq!(windows.presentation_window("b", "main"), "b-child");
        assert_eq!(windows.presentation_window("c", "main"), "main");
    }

    #[test]
    fn repeated_detach_focuses_the_existing_window_without_replacing_its_origin() {
        let mut windows = DetachedWindows::default();
        let DetachOutcome::Open(original) = windows.detach(mount("a"), "a-child".into()) else {
            panic!("expected a new child");
        };
        let mut duplicate = mount("a");
        duplicate.main_window_id = "other-main".into();
        duplicate.mount_id = "other-mount".into();
        assert_eq!(
            windows.detach(duplicate, "unused-child".into()),
            DetachOutcome::FocusExisting(original.clone()),
        );
        assert_eq!(windows.window_closed("unused-child"), None);
        assert_eq!(
            windows.detach(mount("b"), "a-child".into()),
            DetachOutcome::WindowIdInUse
        );
        assert_eq!(windows.for_session("a"), Some(&original));
    }

    #[test]
    fn close_and_explicit_return_restore_the_original_mount_once() {
        let mut windows = DetachedWindows::default();
        windows.detach(mount("a"), "a-child".into());
        windows.detach(mount("b"), "b-child".into());

        assert_eq!(windows.window_closed("a-child").unwrap().mount, mount("a"));
        assert_eq!(windows.return_to_main("b-child").unwrap().mount, mount("b"));
        windows.detach(mount("b"), "b-new-child".into());
        assert_eq!(windows.window_closed("b-child"), None);
        assert_eq!(windows.return_to_main("a-child"), None);
        assert_eq!(windows.presentation_window("a", "main"), "main");
        assert_eq!(windows.presentation_window("b", "main"), "b-new-child");
    }

    #[test]
    fn failed_window_creation_releases_the_reservation_for_a_retry() {
        let mut windows = DetachedWindows::default();
        windows.detach(mount("a"), "failed-child".into());
        assert_eq!(
            windows.window_closed("failed-child").unwrap().mount,
            mount("a"),
        );
        assert!(matches!(
            windows.detach(mount("a"), "retry-child".into()),
            DetachOutcome::Open(_)
        ));
    }

    #[test]
    fn archive_and_removal_discard_their_child_without_a_late_restore() {
        let mut windows = DetachedWindows::default();
        for session in ["archived", "removed", "retained"] {
            windows.detach(mount(session), format!("{session}-child"));
        }
        for session in ["archived", "removed"] {
            let detached = windows.discard_session(session).unwrap();
            assert_eq!(detached.mount.session_id, session);
            assert_eq!(windows.for_session(session), None);
            assert_eq!(windows.window_closed(&detached.window_id), None);
        }
        assert_eq!(
            windows.focus_target("main", "retained"),
            Some("retained-child")
        );
    }

    #[test]
    fn placeholder_and_header_use_the_frozen_copy_in_both_locales() {
        let zh = detached_placeholder_copy(InterfaceLocale::Chinese);
        assert_eq!(zh.badge, "已脱出");
        assert_eq!(zh.body, "终端正在独立窗口中运行，进程与会话保持不变。");
        assert_eq!(zh.return_to_tab, "归还到当前页签");

        let en = detached_placeholder_copy(InterfaceLocale::English);
        assert_eq!(en.badge, "Detached");
        assert_eq!(
            en.body,
            "The terminal is running in a separate window. Its process and session are unchanged."
        );
        assert_eq!(en.return_to_tab, "Return to this tab");
        assert_eq!(
            detached_header_status(InterfaceLocale::Chinese, DetachedHeaderStatus::Running),
            "独立窗口 · 会话保持运行",
        );
        assert_eq!(
            detached_header_status(InterfaceLocale::English, DetachedHeaderStatus::ReadOnly),
            "Detached window · Read-only history",
        );
        assert_eq!(
            detached_header_status(InterfaceLocale::English, DetachedHeaderStatus::TeamMember),
            "Detached window · Teammate summary",
        );
    }
}
