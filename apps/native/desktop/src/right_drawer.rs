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
    Aside {
        card_id: String,
    },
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

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn drawer_palette_aa_on_composited_surfaces() {
        use crate::skin_engine::{resolve_builtin_skin, resolve_custom_skin};
        use crate::theme_tokens::AppTheme;
        let unit02 = resolve_custom_skin(
            matou_native_core::skin_pack::parse_and_validate_skin_pack(
                "crimson-02",
                include_bytes!("../fixtures/skins/crimson-02.matouskin"),
            )
            .unwrap(),
            3,
            1.,
        )
        .unwrap();
        let mut gray = crate::skin_engine::test_warm_popover_skin();
        std::sync::Arc::get_mut(&mut gray)
            .unwrap()
            .fills
            .terminal_bg = crate::skin_engine::SkinFill::Solid(0x777777ff);
        for (skin, bg) in [
            (resolve_builtin_skin(AppTheme::Light, 1), 0xffffffff),
            (resolve_builtin_skin(AppTheme::Dark, 2), 0x151517ff),
            (unit02, 0xf8efe0ff),
            (gray, 0x777777ff),
        ] {
            assert_eq!(ConversationStyle::resolve(&skin).background, bg);
            let p = DrawerPalette::for_skin(&skin);
            let [red, _, blue, _] = p.connecting_dot.to_be_bytes();
            assert!(blue > red);
            assert_ne!(p.connecting_dot, p.removed_bar);
            for (fg, surface) in [
                (p.text, bg),
                (p.secondary, composite(p.added_bg, bg)),
                (p.secondary, composite(p.removed_bg, bg)),
                (p.added_text, p.muted_bg),
                (p.removed_text, p.muted_bg),
                (p.warning_text, bg),
                (p.secondary, bg),
                (p.accent, bg),
                (p.secondary, composite(p.muted_bg, bg)),
                (p.accent, composite(p.accent_soft, bg)),
                (p.added_text, composite(p.added_bg, bg)),
                (p.removed_text, composite(p.removed_bg, bg)),
                (p.warning_text, composite(p.warning_bg, bg)),
                (p.on_accent, p.accent),
                (p.on_warning, p.warning_text),
            ] {
                assert!(contrast(fg, surface) >= 4.5, "{fg:08x} on {surface:08x}");
            }
        }
    }
}

/// RGBA tokens shared by the six panels. Contrast is measured after compositing
/// the background wash, including on authored skins near middle gray.
#[derive(Clone, Copy)]
pub(crate) struct DrawerPalette {
    pub text: u32,
    pub secondary: u32,
    pub accent: u32,
    pub on_accent: u32,
    pub accent_soft: u32,
    pub muted_bg: u32,
    pub border: u32,
    pub added_bg: u32,
    pub added_bar: u32,
    pub connecting_dot: u32,
    pub added_text: u32,
    pub removed_bg: u32,
    pub removed_bar: u32,
    pub removed_text: u32,
    pub warning_bg: u32,
    pub warning_text: u32,
    pub on_warning: u32,
}

fn composite(fg: u32, bg: u32) -> u32 {
    let a = fg & 255;
    let channel = |shift: u32| {
        ((((fg >> shift) & 255) * a + ((bg >> shift) & 255) * (255 - a) + 127) / 255) << shift
    };
    channel(24) | channel(16) | channel(8) | 255
}

fn luminance(color: u32) -> f64 {
    let linear = |shift: u32| {
        let v = f64::from((color >> shift) & 255) / 255.;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(24) + 0.7152 * linear(16) + 0.0722 * linear(8)
}

fn contrast(a: u32, b: u32) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn readable(candidate: u32, bg: u32) -> u32 {
    let ink = composite(candidate, bg);
    if contrast(ink, bg) >= 4.5 {
        return ink;
    }
    let pole = if luminance(bg) < 0.179 {
        0xffffffff
    } else {
        0x000000ff
    };
    // Find the smallest change that reaches AA. The endpoint always passes.
    let (mut lo, mut hi) = (0, 255);
    while lo + 1 < hi {
        let mid = (lo + hi) / 2;
        if contrast(composite(pole & !255 | mid, ink), bg) >= 4.5 {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    composite(pole & !255 | hi, ink)
}

impl DrawerPalette {
    pub(crate) fn for_skin(skin: &crate::skin_engine::ResolvedSkin) -> Self {
        let st = ConversationStyle::resolve(skin);
        let colors = skin.surface(crate::skin_engine::SurfaceRole::Document);
        Self::derive(
            st.background,
            st.text,
            st.secondary,
            colors.accent,
            st.border_l1,
        )
    }

    fn derive(bg: u32, text: u32, secondary: u32, accent: u32, border: u32) -> Self {
        let dark = luminance(bg) < 0.45;
        let (added_bg, added_bar, added, removed_bg, removed_bar, removed, warning_bg, warning) =
            if dark {
                (
                    0x16a34a24, 0x4ade80ff, 0x86efacff, 0xdc262626, 0xf87171ff, 0xfca5a5ff,
                    0xf59e0b1c, 0xfbbf24ff,
                )
            } else {
                (
                    0x16a34a18, 0x16a34aff, 0x116329ff, 0xdc262616, 0xdc2626ff, 0xa40e26ff,
                    0xd9770618, 0x92400eff,
                )
            };
        // Neutral and accent labels also appear on the plain surface. For
        // midtones tint toward the same pole as the surface to retain AA.
        let light_ink = luminance(bg) < 0.179;
        let safe_wash = |wash| {
            if (luminance(composite(wash, bg)) < 0.179) != light_ink {
                0
            } else {
                wash
            }
        };
        let muted_bg = composite(safe_wash(if dark { 0xffffff0a } else { 0x00000008 }), bg);
        let accent_soft = composite(safe_wash(accent & !255 | 24), bg);
        let added_bg = safe_wash(added_bg);
        let removed_bg = safe_wash(removed_bg);
        let warning_bg = safe_wash(warning_bg);
        // Line numbers, totals and hover text are shared across these surfaces.
        // Choose the least favorable background for each foreground polarity.
        let worst = |a, b| {
            if (luminance(a) > luminance(b)) == light_ink {
                a
            } else {
                b
            }
        };
        let common = worst(worst(bg, muted_bg), accent_soft);
        let added_surface = worst(common, composite(added_bg, bg));
        let removed_surface = worst(common, composite(removed_bg, bg));
        let accent = readable(accent, common);
        let warning_text = readable(warning, worst(common, composite(warning_bg, bg)));
        Self {
            text: readable(text, common),
            secondary: readable(secondary, worst(added_surface, removed_surface)),
            accent,
            on_accent: readable(0xffffffff, accent),
            accent_soft,
            muted_bg,
            border,
            added_bg,
            added_bar,
            // A red brand accent must never make a pending connection resemble a failure.
            connecting_dot: if dark { 0x60a5faff } else { 0x2563ebff },
            added_text: readable(added, added_surface),
            removed_bg,
            removed_bar,
            removed_text: readable(removed, removed_surface),
            warning_bg,
            warning_text,
            on_warning: readable(0xffffffff, warning_text),
        }
    }
}
