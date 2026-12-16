//! A card-local image preview. Never re-open a path from a message or draft.
use super::*;
use crate::conversation_materials::{PreviewImage, render_pixels};

pub(super) struct Viewer {
    focus: FocusHandle,
    _blur: Subscription,
    pixels: Arc<RenderImage>,
    zoomed: bool,
    scroll: ScrollHandle,
    drag_origin: Option<Point<Pixels>>,
}

impl Viewer {
    fn zoom_size(&self) -> Size<Pixels> {
        let area = self.scroll.bounds().size;
        let bitmap = self.pixels.size(0);
        let (w, h) = (
            u32::from(bitmap.width) as f32,
            u32::from(bitmap.height) as f32,
        );
        let scale = 2. * (f32::from(area.width) / w).min(f32::from(area.height) / h);
        size(px(w * scale), px(h * scale))
    }

    fn pan(&self, offset: Point<Pixels>) {
        let max = self.scroll.max_offset();
        self.scroll.set_offset(point(
            offset.x.clamp(-max.width, px(0.)),
            offset.y.clamp(-max.height, px(0.)),
        ));
    }
}

impl ConversationView {
    pub(in crate::conversation_view) fn inspect_image(
        &mut self,
        image: PreviewImage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.composer.viewer.is_some() || self.composer.catalog.is_none() {
            return;
        }
        self.composer.close();
        let focus = cx.focus_handle();
        let blur = cx.on_blur(&focus, window, |view, _, cx| {
            view.composer.viewer = None;
            cx.notify();
        });
        self.composer.viewer = Some(Viewer {
            focus: focus.clone(),
            _blur: blur,
            pixels: image.thumb,
            zoomed: false,
            scroll: ScrollHandle::new(),
            drag_origin: None,
        });
        window.focus(&focus);
        cx.notify();
        let decoded = cx
            .background_executor()
            .spawn(async move { image.original.pixels().map(render_pixels) });
        cx.spawn(async move |this, cx| {
            let Some(pixels) = decoded.await else { return };
            let _ = this.update(cx, |view, cx| {
                if let Some(viewer) = view.composer.viewer.as_mut()
                    && viewer.focus == focus
                {
                    viewer.pixels = pixels;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn close_image(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self
            .composer
            .viewer
            .take()
            .is_some_and(|v| v.focus.is_focused(w))
        {
            w.focus(&self.input.focus);
        }
        cx.notify();
    }

    fn zoom_image(&mut self, cx: &mut Context<Self>) {
        if let Some(viewer) = &mut self.composer.viewer {
            viewer.zoomed = !viewer.zoomed;
            viewer.drag_origin = None;
            let area = viewer.scroll.bounds().size;
            let scaled = viewer.zoom_size();
            let offset = if viewer.zoomed {
                point(
                    (area.width - scaled.width).min(px(0.)) / 2.,
                    (area.height - scaled.height).min(px(0.)) / 2.,
                )
            } else {
                Point::default()
            };
            viewer.scroll.set_offset(offset);
            cx.notify();
        }
    }

    pub(in crate::conversation_view) fn image_viewer(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let v = self.composer.viewer.as_ref()?;
        let scaled = v.zoom_size();
        let label = if v.zoomed {
            self.strip_locale.text("适应窗口", "Fit")
        } else {
            self.strip_locale.text("放大", "Zoom")
        };
        let button = |id, text| {
            div()
                .id(id)
                .cursor_pointer()
                .rounded_full()
                .px_3()
                .py_1()
                .bg(rgba(0xffffff22))
                .hover(|s| s.bg(rgba(0xffffff44)))
                .child(text)
        };
        Some(
            div()
                .id(("image-viewer", cx.entity_id()))
                .debug_selector(|| "conversation-image-viewer".into())
                .absolute()
                .inset_0()
                .occlude()
                .track_focus(&v.focus)
                .bg(rgba(0x13161bf2))
                .text_color(rgb(0xffffff))
                .text_size(px(13.))
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .on_key_down(cx.listener(|view, e: &KeyDownEvent, w, cx| {
                    cx.stop_propagation();
                    match e.keystroke.key.as_str() {
                        "escape" => view.close_image(w, cx),
                        "enter" | "space" => view.zoom_image(cx),
                        key @ ("left" | "right" | "up" | "down") => {
                            if let Some(v) = view.composer.viewer.as_ref().filter(|v| v.zoomed) {
                                let (x, y) = match key {
                                    "left" => (72., 0.),
                                    "right" => (-72., 0.),
                                    "up" => (0., 72.),
                                    _ => (0., -72.),
                                };
                                v.pan(v.scroll.offset() + point(px(x), px(y)));
                                cx.notify();
                            }
                        }
                        _ => {}
                    }
                }))
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .items_center()
                        .gap_2()
                        .child(button("zoom-image", label).on_click(cx.listener(
                            |view, _, _, cx| {
                                cx.stop_propagation();
                                view.zoom_image(cx);
                            },
                        )))
                        .child(
                            button("close-image", self.strip_locale.text("关闭", "Close"))
                                .on_click(cx.listener(|view, _, w, cx| {
                                    cx.stop_propagation();
                                    view.close_image(w, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .id("image-viewport")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .track_scroll(&v.scroll)
                        .overflow_scroll()
                        .when(!v.zoomed, |area| {
                            area.on_click(cx.listener(|view, _, w, cx| {
                                cx.stop_propagation();
                                view.close_image(w, cx);
                            }))
                        })
                        .when(v.zoomed, |area| {
                            area.cursor(CursorStyle::OpenHand)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|view, e: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        if let Some(v) = &mut view.composer.viewer {
                                            v.drag_origin = Some(e.position - v.scroll.offset());
                                        }
                                    }),
                                )
                                .on_mouse_move(cx.listener(|view, e: &MouseMoveEvent, _, cx| {
                                    if let Some(v) = &mut view.composer.viewer {
                                        if !e.dragging() {
                                            v.drag_origin = None;
                                        } else if let Some(origin) = v.drag_origin {
                                            v.pan(e.position - origin);
                                            cx.notify();
                                        }
                                    }
                                }))
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size_full()
                                .when(v.zoomed, |area| {
                                    area.min_w(scaled.width).min_h(scaled.height)
                                })
                                .child(
                                    img(v.pixels.clone())
                                        .size_full()
                                        .object_fit(ObjectFit::Contain),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}
