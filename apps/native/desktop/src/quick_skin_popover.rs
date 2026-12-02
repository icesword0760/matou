use gpui::{prelude::*, *};
use matou_native_core::{
    sessions::InterfaceLocale,
    skin_pack::{InstalledSkinEntry, ThemeConfig},
};

use crate::{skin_engine::PopoverSurfaceStyles, theme_tokens::ThemePreference};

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
    let option = |id: ElementId, action: QuickSkinAction, selected: bool| {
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
    let defaults = div().flex().gap(px(4.)).children(
        [
            (ThemePreference::System, locale.text("跟随系统", "System")),
            (ThemePreference::Light, locale.text("浅色", "Light")),
            (ThemePreference::Dark, locale.text("深色", "Dark")),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (preference, label))| {
            option(
                ElementId::Name(SharedString::from(format!("official-skin-{index}"))),
                QuickSkinAction::Official(preference),
                config.active_skin.is_none() && config.preference == preference.into(),
            )
            .flex_1()
            .justify_center()
            .child(label)
        }),
    );
    let skins = installed
        .iter()
        .filter_map(|entry| {
            let manifest = entry.manifest.as_ref()?;
            let selected = config.active_skin.as_deref() == Some(entry.id.as_str());
            Some(
                option(
                    ElementId::Name(SharedString::from(format!("custom-skin-{}", entry.id))),
                    QuickSkinAction::Custom(entry.id.clone()),
                    selected,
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
        .collect::<Vec<_>>();
    let copy = option("quick-skin-copy".into(), QuickSkinAction::CopyPrompt, false)
        .child(locale.text("复制 AI 皮肤制作提示词", "Copy AI skin prompt"));
    let manage = option("quick-skin-manage".into(), QuickSkinAction::Manage, false)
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
}
