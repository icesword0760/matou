use gpui::{prelude::*, *};
use matou_native_core::{
    sessions::InterfaceLocale,
    skin_pack::{InstalledSkinEntry, ThemeConfig, contrast_ratio},
};

use crate::{
    skin_engine::{PopoverSurfaceStyles, safety_colors},
    theme_tokens::ThemePreference,
};

#[derive(Clone)]
pub enum QuickSkinAction {
    Official(ThemePreference),
    Custom(String),
    CopyPrompt,
    Manage,
    Dismiss,
}

pub fn quick_skin_popover(
    locale: InterfaceLocale,
    config: &ThemeConfig,
    installed: &[InstalledSkinEntry],
    colors: PopoverSurfaceStyles,
    trigger: Option<Bounds<Pixels>>,
    focus: &FocusHandle,
    on_action: impl Fn(QuickSkinAction, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let on_action = std::rc::Rc::new(on_action);
    let option =
        |id: ElementId, action: QuickSkinAction, selected: bool, colors: PopoverSurfaceStyles| {
            let on_action = on_action.clone();
            div()
                .id(id)
                .focusable()
                .tab_stop(true)
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(8.))
                .py(px(5.))
                .rounded(px(6.))
                .cursor_pointer()
                .when(selected, |row| {
                    row.bg(rgba(colors.selected_bg))
                        .text_color(rgba(colors.selected_text))
                })
                .when(!selected, |row| {
                    row.hover(move |row| row.bg(rgba(colors.hover_bg)))
                })
                .on_click(move |_, window, cx| on_action(action.clone(), window, cx))
        };
    let safe = PopoverSurfaceStyles {
        background: safety_colors::BACKGROUND,
        text: safety_colors::INK,
        hover_bg: safety_colors::HOVER,
        selected_bg: safety_colors::SELECTED,
        selected_text: safety_colors::SELECTED_INK,
        ..colors
    };
    // Keep the official segmented strip styled with the active theme/skin whenever
    // its popover text is readable; only fall back to the fixed high-contrast
    // safety palette when the popover itself is severely unreadable.
    let official_colors = if contrast_ratio(colors.text, colors.background) >= 2.5 {
        colors
    } else {
        safe
    };
    let defaults = div()
        .flex()
        .gap(px(3.))
        .p(px(3.))
        .rounded(px(8.))
        .border_1()
        .border_color(rgba(official_colors.border))
        .bg(rgba(official_colors.hover_bg))
        .text_color(rgba(official_colors.text))
        .children(
            [
                (ThemePreference::System, locale.text("跟随系统", "System")),
                (ThemePreference::Light, locale.text("浅色", "Light")),
                (ThemePreference::Dark, locale.text("深色", "Dark")),
            ]
            .into_iter()
            .enumerate()
            .map(|(index, (preference, label))| {
                let selected = config.active_skin.is_none() && config.preference == preference.into();
                let item_colors = PopoverSurfaceStyles {
                    hover_bg: official_colors.background,
                    ..official_colors
                };
                option(
                    ElementId::Name(SharedString::from(format!("official-skin-{index}"))),
                    QuickSkinAction::Official(preference),
                    selected,
                    item_colors,
                )
                .flex_1()
                .justify_center()
                .child(label)
            }),
        );
    let skins = installed
        .iter()
        .filter_map(|entry| {
            let manifest = entry.manifest.as_ref().filter(|_| entry.error.is_none())?;
            let selected = config.active_skin.as_deref() == Some(entry.id.as_str());
            Some(
                option(
                    ElementId::Name(SharedString::from(format!("custom-skin-{}", entry.id))),
                    QuickSkinAction::Custom(entry.id.clone()),
                    selected,
                    colors,
                )
                .children(manifest.palette_summary.iter().take(3).map(|&swatch| {
                    div()
                        .size(px(8.))
                        .flex_none()
                        .rounded_full()
                        .border_1()
                        .border_color(rgba(if selected { 0xffffff55 } else { colors.border }))
                        .bg(rgba(swatch))
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(manifest.name.clone()),
                )
                .when(selected, |row| row.child("✓")),
            )
        })
        .chain(
            installed
                .iter()
                .filter(|entry| entry.error.is_some())
                .map(|entry| {
                    option(
                        ElementId::Name(SharedString::from(format!("broken-skin-{}", entry.id))),
                        QuickSkinAction::Manage,
                        false,
                        safe,
                    )
                    .debug_selector(|| "quick-skin-broken-package".into())
                    .bg(rgba(safe.background))
                    .text_color(rgba(safe.text))
                    .child(div().flex_1().min_w_0().truncate().child(entry.id.clone()))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.))
                            .child(locale.text("加载失败", "Load failed")),
                    )
                }),
        )
        .collect::<Vec<_>>();
    let copy = option(
        "quick-skin-copy".into(),
        QuickSkinAction::CopyPrompt,
        false,
        colors,
    )
    .child(locale.text("复制 AI 皮肤制作提示词", "Copy AI skin prompt"));
    let manage = option(
        "quick-skin-manage".into(),
        QuickSkinAction::Manage,
        false,
        colors,
    )
    .child(locale.text("管理外观与皮肤…", "Manage appearance and skins…"));
    div()
        .id("quick-skin-popover")
        .track_focus(focus)
        .tab_group()
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down_out(move |event, window, cx| {
            if !trigger.is_some_and(|bounds| bounds.contains(&event.position)) {
                on_action(QuickSkinAction::Dismiss, window, cx);
            }
        })
        .w(px(268.))
        .flex()
        .flex_col()
        .gap(px(6.))
        .p(px(8.))
        .rounded(px(10.))
        .border_1()
        .border_color(rgba(colors.border))
        .bg(rgba(colors.background))
        .text_color(rgba(colors.text))
        .text_size(px(13.))
        .shadow(vec![BoxShadow {
            color: rgba(colors.shadow).into(),
            offset: point(px(0.), px(6.)),
            blur_radius: px(20.),
            spread_radius: px(0.),
        }])
        .child(defaults)
        .when(!skins.is_empty(), |panel| {
            panel.child(
                div()
                    .id("quick-skin-installed")
                    .flex()
                    .flex_col()
                    .border_t_1()
                    .pt(px(6.))
                    .gap(px(2.))
                    .border_color(rgba(colors.border))
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .children(skins),
            )
        })
        .child(
            div()
                .flex()
                .flex_col()
                .border_t_1()
                .pt(px(6.))
                .gap(px(2.))
                .border_color(rgba(colors.border))
                .child(copy)
                .child(manage),
        )
}

#[cfg(test)]
pub(crate) fn test_skin(
    zones: serde_json::Value,
) -> std::sync::Arc<crate::skin_engine::ResolvedSkin> {
    use std::io::{Cursor, Write};

    let manifest = serde_json::json!({
        "schema": "matou-skin/v2",
        "name": "Orbit test",
        "zones": zones,
        "decorations": {
            "topbar": [{"src": "mark.svg", "height": 20, "min_free_width": 160}]
        }
    });
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("skin.json", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(manifest.to_string().as_bytes()).unwrap();
    zip.start_file("mark.svg", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="20"><path fill="red" d="M0 0H100V20H0Z"/></svg>"#).unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let pack = matou_native_core::skin_pack::parse_and_validate_skin_pack("orbit", &bytes).unwrap();
    crate::skin_engine::resolve_custom_skin(pack, 1, 2.).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skin_decorations::render_topbar_trailing_decal;

    #[::core::prelude::v1::test]
    fn quick_skin_topbar_decal_hides_when_free_width_below_min_free_width() {
        let skin = test_skin(serde_json::json!({}));
        assert!(render_topbar_trailing_decal(&skin.decorations.topbar, px(159.)).is_none());
        assert!(render_topbar_trailing_decal(&skin.decorations.topbar, px(160.)).is_some());
    }

    #[::core::prelude::v1::test]
    fn safety_zone_and_bad_package_link_work_headlessly() {
        use gpui::TestAppContext;
        use matou_native_core::skin_pack::{contrast_ratio, parse_and_validate_skin_pack};

        for (ink, bg) in [
            (safety_colors::INK, safety_colors::BACKGROUND),
            (safety_colors::INK, safety_colors::HOVER),
            (safety_colors::SELECTED_INK, safety_colors::SELECTED),
        ] {
            assert!(contrast_ratio(ink, bg) >= 4.5);
        }
        struct Preview(std::rc::Rc<std::cell::Cell<bool>>, FocusHandle);
        impl Render for Preview {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let bad = InstalledSkinEntry::from_result(
                    "broken".into(),
                    "broken.matouskin".into(),
                    parse_and_validate_skin_pack("broken", b"broken zip"),
                );
                let clicked = self.0.clone();
                quick_skin_popover(
                    InterfaceLocale::English,
                    &ThemeConfig::default(),
                    &[bad],
                    test_skin(
                        serde_json::json!({"popover":{"background":"#121212","text":"#121212"}}),
                    )
                    .popover,
                    None,
                    &self.1,
                    move |action, _, _| {
                        assert!(matches!(action, QuickSkinAction::Manage));
                        clicked.set(true);
                    },
                )
            }
        }
        let mut app = TestAppContext::single();
        let clicked = std::rc::Rc::new(std::cell::Cell::new(false));
        let (_, view) =
            app.add_window_view(|_, cx| Preview(clicked.clone(), cx.focus_handle()));
        view.run_until_parked();
        let row = view
            .debug_bounds("quick-skin-broken-package")
            .expect("bad packages stay visible");
        view.simulate_click(row.center(), Modifiers::none());
        assert!(clicked.get());

        // Built-in Light/Dark themes must never trip the safety fallback.
        for theme in [
            crate::theme_tokens::AppTheme::Light,
            crate::theme_tokens::AppTheme::Dark,
        ] {
            let builtin = crate::skin_engine::resolve_builtin_skin(theme, 1).popover;
            assert!(
                contrast_ratio(builtin.text, builtin.background) >= 2.5,
                "builtin {theme:?} popover must stay themed"
            );
        }
    }
}
