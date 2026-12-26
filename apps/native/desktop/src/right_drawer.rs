//! One presentation slot per window. Views keep their own editors and read results.
//! Changing the slot revokes the previous lease immediately, even before the next paint.
use crate::conversation_style::ConversationStyle;
use gpui::{prelude::*, *};
use std::{cell::RefCell, rc::Rc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AsideStatus {
    Unconfirmed,
    Waiting,
    Unread,
    Running,
    Selected,
    Read,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrawerKind {
    Aside,
    GitDiff,
    SkillPreview,
    Files,
    Details,
    PreviousSegments,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DrawerAsyncToken {
    pub card_id: String,
    pub scope: u64,
    pub connection: u64,
    pub drawer_generation: u64,
    pub kind: DrawerKind,
    pub request_id: u64,
    pub source_version: String,
}

#[derive(Default)]
pub(crate) enum RightDrawer {
    #[default]
    Closed,
    Aside { card_id: String },
    GitDiff {
        card_id: String,
    },
    SkillPreview {
        card_id: String,
        token: DrawerAsyncToken,
        title: String,
        body: String,
    },
    Files {
        card_id: String,
    },
    Details {
        card_id: String,
    },
    PreviousSegments {
        card_id: String,
        reading: Option<String>,
    },
}

impl RightDrawer {
    pub fn card(&self) -> Option<&str> {
        match self {
            Self::Closed => None,
            Self::Aside { card_id }
            | Self::GitDiff { card_id }
            | Self::SkillPreview { card_id, .. }
            | Self::Files { card_id }
            | Self::Details { card_id }
            | Self::PreviousSegments { card_id, .. } => Some(card_id),
        }
    }
}

#[derive(Default)]
pub(crate) struct Slot {
    pub panel: RightDrawer,
    pub token: Option<DrawerAsyncToken>,
    pub focus: Option<FocusHandle>,
    pub focus_pending: bool,
    // A read-only panel can own Escape without blurring a recording editor.
    pub recording_focus: bool,
    pub workspace: Option<String>,
    pub owner: Option<EntityId>,
}

#[derive(Clone, Default)]
pub(crate) struct DrawerHost(pub Rc<RefCell<Slot>>, pub Option<EntityId>);

impl DrawerHost {
    pub fn notify(&self, cx: &mut App) {
        if let Some(id) = self.1 {
            cx.defer(move |cx| cx.notify(id));
        }
    }
    pub fn close(&self) {
        *self.0.borrow_mut() = Slot::default();
    }
    pub fn card(&self) -> Option<String> {
        self.0.borrow().panel.card().map(str::to_owned)
    }
    pub fn width(&self, window: f32) -> f32 {
        if self.0.borrow().token.is_some() {
            (window * 0.46).clamp(320., 410.)
        } else {
            0.
        }
    }
}

pub(crate) fn frame(width: f32, st: &ConversationStyle) -> Stateful<Div> {
    let mut shadows = st.soft_shadow();
    for shadow in &mut shadows {
        shadow.offset = point(px(-6.), px(0.));
    }
    div()
        .id("right-drawer")
        .debug_selector(|| "right-drawer".into())
        .absolute()
        .top_0()
        .right_0()
        .bottom_0()
        .w(px(width))
        .flex()
        .flex_col()
        .min_h_0()
        .overflow_hidden()
        .occlude()
        .bg(rgba(st.background))
        .text_color(rgba(st.text))
        .text_size(px(14.))
        .line_height(px(22.))
        .border_l_1()
        .border_color(rgba(st.border_l1))
        .shadow(shadows)
}
