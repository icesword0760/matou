use crate::ui_text::ui_text;
use gpui::{prelude::*, *};

#[derive(Clone)]
pub struct WorkspaceDragSnapshot {
    pub name: String,
    pub active: bool,
    pub collapsed: bool,
    pub is_default: bool,
    pub unread: bool,
    pub is_pinned: bool,
    pub invalid: bool,
    pub actions_visible: bool,
    pub header_hovered: bool,
    pub tasks: Vec<WorkspaceDragTask>,
}

#[derive(Clone)]
pub struct WorkspaceDragTask {
    pub title: String,
    pub active: bool,
    pub is_pinned: bool,
    pub menu_visible: bool,
    pub hovered: bool,
    pub status: TaskStatus,
    pub relative_time: String,
}

pub fn active_marker(scale: f32, skin: &crate::skin_engine::ResolvedSkin) -> Div {
    let radius = 99. * scale;
    div()
        .absolute()
        .top(px(5. * scale))
        .bottom(px(5. * scale))
        .left_0()
        .w(px(skin.sidebar_ext.active_rail_width * scale))
        .rounded(px(radius))
        .overflow_hidden()
        .when(!skin.is_custom, |rail| {
            rail.shadow(vec![BoxShadow {
                color: rgba(0x2d86ff52).into(),
                offset: point(px(0.), px(0.)),
                blur_radius: px(10. * scale),
                spread_radius: px(0.),
            }])
        })
        .child(crate::skin_decorations::paint_skin_fill(
            &skin.fills.sidebar_active_rail,
            0.,
        ))
}

pub fn group(
    snapshot: &WorkspaceDragSnapshot,
    width: Pixels,
    scale: f32,
    skin: &crate::skin_engine::ResolvedSkin,
) -> Div {
    let s = |value: f32| px(value * scale);

    let toggle = div()
        .h(s(30.))
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .pl(s(8.))
        .pr(s(8.))
        .gap(s(7.))
        .child(icon(
            if snapshot.collapsed {
                "chevron-right"
            } else {
                "folder"
            },
            if snapshot.collapsed {
                13. * scale
            } else {
                14. * scale
            },
            if snapshot.active {
                skin.palette.sidebar.accent_icon >> 8
            } else {
                skin.palette.sidebar.icon >> 8
            },
        ))
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(s(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgba(if snapshot.active {
                    skin.palette.sidebar.task_active_text
                } else {
                    skin.palette.sidebar.workspace_name
                }))
                .child(ui_text(snapshot.name.clone()).normal_line_height()),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(s(6.))
                .when(snapshot.unread, |status| {
                    status.child(workspace_unread_dot(skin.palette.sidebar.background, scale))
                })
                .when(snapshot.is_pinned, |status| {
                    status.child(icon(
                        "pin",
                        13. * scale,
                        skin.palette.sidebar.icon_muted >> 8,
                    ))
                })
                .when(snapshot.invalid, |status| {
                    status.child(
                        div()
                            .flex_none()
                            .px(s(4.))
                            .py(s(1.))
                            .rounded(s(4.))
                            .bg(rgba(0xd99d3c1a))
                            .text_color(rgb(0xd99d3c))
                            .text_size(s(9.))
                            .line_height(s(12.5))
                            .child(ui_text("路径失效")),
                    )
                }),
        );

    let add_el = div()
        .size(s(26.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(s(6.))
        .opacity(if !snapshot.actions_visible {
            0.
        } else if snapshot.invalid {
            0.28
        } else {
            1.
        })
        .child(icon(
            "plus",
            14. * scale,
            skin.palette.sidebar.icon_muted >> 8,
        ));

    let more_el = div()
        .size(s(26.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(s(6.))
        .opacity(if snapshot.actions_visible { 1. } else { 0. })
        .child(icon(
            "ellipsis",
            14. * scale,
            skin.palette.sidebar.icon_muted >> 8,
        ));

    let header = div()
        .min_h(s(30.))
        .flex()
        .items_center()
        .rounded(s(7.))
        .when(!snapshot.active && snapshot.header_hovered, |header| {
            header.bg(rgba(skin.palette.sidebar.action_hover))
        })
        .child(toggle)
        .child(add_el)
        .when(snapshot.invalid && !snapshot.is_default, |header| {
            header.child(
                div()
                    .h(s(24.))
                    .flex_none()
                    .px(s(7.))
                    .rounded(s(6.))
                    .border(s(1.))
                    .border_color(rgba(0x9a681840))
                    .bg(rgb(0xfff8e8))
                    .text_color(rgb(0x9a6818))
                    .text_size(s(9.))
                    .line_height(s(12.5))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(ui_text("恢复目录")),
            )
        })
        .child(more_el);

    div()
        .relative()
        .w(width * scale)
        .font_family(".AppleSystemUIFont")
        .text_color(rgba(skin.palette.sidebar.task_text))
        .when(snapshot.active, |group| {
            group.child(active_marker(scale, skin))
        })
        .child(header)
        .when(!snapshot.collapsed, |group| {
            group.child(
                div().pt(s(2.)).flex().flex_col().gap(s(1.)).children(
                    snapshot
                        .tasks
                        .iter()
                        .map(|task| task_row(task, scale, skin)),
                ),
            )
        })
}

fn task_row(task: &WorkspaceDragTask, scale: f32, skin: &crate::skin_engine::ResolvedSkin) -> Div {
    let s = |value: f32| px(value * scale);
    let palette = skin.palette.sidebar;
    let color = if task.active {
        palette.task_active_text
    } else {
        palette.task_text
    };
    div()
        .h(s(30.))
        .flex_none()
        .rounded(s(7.))
        .flex()
        .items_center()
        .pl(s(22.))
        .pr(s(8.))
        .gap(s(7.))
        .text_size(s(13.))
        .line_height(s(19.5))
        .text_color(rgba(color))
        .bg(if task.hovered {
            rgba(palette.task_hover)
        } else if task.active {
            rgba(palette.task_active)
        } else {
            rgba(0x00000000)
        })
        .child(
            div()
                .flex_none()
                .size(s(8.))
                .flex()
                .items_center()
                .justify_center()
                .child(task_status_dot(
                    task.status,
                    palette.background,
                    scale,
                    false,
                    "drag-task-status".into(),
                )),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .line_height(s(19.5))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .font_weight(if task.active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .child(ui_text(task.title.clone())),
        )
        .when(task.is_pinned, |row| {
            row.child(icon("pin", 11. * scale, palette.icon_muted >> 8))
        })
        .child(
            div()
                .flex_none()
                .w(s(34.))
                .h(s(22.))
                .flex()
                .items_center()
                .justify_end()
                .when(task.menu_visible, |slot| {
                    slot.child(
                        div()
                            .size(s(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon("ellipsis", 14. * scale, palette.icon >> 8)),
                    )
                })
                .when(!task.menu_visible, |slot| {
                    slot.child(
                        div()
                            .text_size(s(11.))
                            .opacity(0.6)
                            .whitespace_nowrap()
                            .child(ui_text(task.relative_time.clone())),
                    )
                }),
        )
}

fn icon(name: &str, size: f32, color: u32) -> Svg {
    svg()
        .path(SharedString::from(format!("icons/{name}.svg")))
        .size(px(size))
        .flex_none()
        .text_color(rgb(color))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskStatus {
    NeedsInput,
    Unread,
    Running,
    Idle,
}

fn task_status_colors(status: TaskStatus, background: u32) -> (u32, Option<u32>) {
    let r = ((background >> 24) & 0xff) as f32;
    let g = ((background >> 16) & 0xff) as f32;
    let b = ((background >> 8) & 0xff) as f32;
    let dark = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255. < 0.45;
    match status {
        TaskStatus::NeedsInput => (if dark { 0xfbbf24ff } else { 0xf59e0bff }, None),
        TaskStatus::Unread if r > g + 45. && r > b + 45. => (0xff8a75ff, Some(0xffffffaa)),
        TaskStatus::Unread => (if dark { 0xf87171ff } else { 0xef4444ff }, None),
        TaskStatus::Running => (if dark { 0x60a5faff } else { 0x3b82f6ff }, None),
        TaskStatus::Idle => (0x00000000, None),
    }
}

pub fn workspace_unread_dot(background: u32, scale: f32) -> Div {
    let (color, border) = task_status_colors(TaskStatus::Unread, background);
    div()
        .flex_none()
        .size(px(8. * scale))
        .rounded_full()
        .bg(rgba(color))
        .when_some(border, |dot, border| dot.border(px(scale)).border_color(rgba(border)))
}

pub fn task_status_dot(
    status: TaskStatus,
    background: u32,
    scale: f32,
    animate: bool,
    animation_id: SharedString,
) -> AnyElement {
    let (color, border) = task_status_colors(status, background);
    let dot = div()
        .flex_none()
        .size(px(if status == TaskStatus::NeedsInput {
            8.
        } else {
            7.
        } * scale))
        .rounded_full()
        .bg(rgba(if status == TaskStatus::NeedsInput {
            (color & 0xffffff00) | 0x40
        } else {
            color
        }))
        .when(
            status == TaskStatus::NeedsInput || border.is_some(),
            |dot| {
                dot.border(px(scale))
                    .border_color(rgba(border.unwrap_or(color)))
            },
        );
    if status == TaskStatus::Running && animate {
        dot.with_animation(
            animation_id,
            Animation::new(std::time::Duration::from_millis(1200))
                .repeat()
                .with_easing(bounce(ease_in_out)),
            |dot, pulse| dot.opacity(0.68 + 0.32 * pulse),
        )
        .into_any_element()
    } else {
        dot.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn status_colors_follow_background_contrast() {
        assert_eq!(
            task_status_colors(TaskStatus::NeedsInput, 0xffffffff).0,
            0xf59e0bff
        );
        assert_eq!(
            task_status_colors(TaskStatus::NeedsInput, 0x202020ff).0,
            0xfbbf24ff
        );
        assert_eq!(
            task_status_colors(TaskStatus::Running, 0xffffffff).0,
            0x3b82f6ff
        );
        assert_eq!(
            task_status_colors(TaskStatus::Running, 0x202020ff).0,
            0x60a5faff
        );
        assert_eq!(
            task_status_colors(TaskStatus::Unread, 0xffffffff),
            (0xef4444ff, None)
        );
        assert_eq!(
            task_status_colors(TaskStatus::Unread, 0x202020ff),
            (0xf87171ff, None)
        );
        assert_eq!(
            task_status_colors(TaskStatus::Unread, 0xce2525ff),
            (0xff8a75ff, Some(0xffffffaa))
        );
        assert_eq!(task_status_colors(TaskStatus::Idle, 0xffffffff), (0, None));
    }
}
