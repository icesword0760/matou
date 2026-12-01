use std::{cell::RefCell, collections::HashMap, ops::Range, rc::Rc, sync::Arc};

use gpui::*;

#[cfg(target_os = "macos")]
use crate::ui_text::UiFonts;

const CACHE_CAPACITY: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct HighlightKey {
    revision: u64,
    active: bool,
    color: Hsla,
}

#[derive(Clone)]
pub(super) struct EventHighlight {
    key: HighlightKey,
    ranges: Arc<[Range<usize>]>,
}

impl EventHighlight {
    pub(super) fn new(
        revision: u64,
        active: bool,
        skin: &matou_native_desktop::skin_engine::ResolvedSkin,
        official_color: Hsla,
        ranges: Arc<[Range<usize>]>,
    ) -> Self {
        Self {
            key: HighlightKey {
                revision,
                active,
                color: if skin.is_custom {
                    rgba(skin.history.selection_bg).into()
                } else {
                    official_color
                },
            },
            ranges,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct LayoutKey {
    event_index: usize,
    wrap_width: Option<u32>,
    scale: u32,
    font: Font,
    font_size: u32,
    line_height: u32,
    color: Hsla,
    highlight: Option<HighlightKey>,
}

#[derive(Default)]
pub(super) struct EventTextCache {
    layouts: HashMap<LayoutKey, (u64, Rc<ShapedEventLines>)>,
    last_access: u64,
    #[cfg(debug_assertions)]
    pub(super) probe: Option<PaintWork>,
}

#[cfg(debug_assertions)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PaintWork {
    pub(super) shapes: usize,
    pub(super) hits: usize,
    pub(super) rows: usize,
}

impl EventTextCache {
    pub(super) fn clear(&mut self) {
        self.layouts.clear();
    }

    #[cfg(debug_assertions)]
    #[allow(dead_code)] // Used by the native session probe.
    pub(super) fn last_highlight_color(&self, index: usize) -> Option<Hsla> {
        self.layouts
            .iter()
            .filter(|(key, _)| key.event_index == index)
            .max_by_key(|(_, (access, _))| *access)
            .and_then(|(key, _)| key.highlight.map(|highlight| highlight.color))
    }

    fn get_or_shape(
        &mut self,
        key: LayoutKey,
        shape: impl FnOnce() -> ShapedEventLines,
    ) -> Rc<ShapedEventLines> {
        self.last_access += 1;
        if let Some((last_access, lines)) = self.layouts.get_mut(&key) {
            *last_access = self.last_access;
            #[cfg(debug_assertions)]
            if let Some(probe) = &mut self.probe {
                probe.hits += 1;
            }
            return lines.clone();
        }
        if self.layouts.len() == CACHE_CAPACITY
            && let Some((oldest, _)) = self.layouts.iter().min_by_key(|(_, (access, _))| *access)
        {
            let oldest = oldest.clone();
            self.layouts.remove(&oldest);
        }
        #[cfg(debug_assertions)]
        if let Some(probe) = &mut self.probe {
            probe.shapes += 1;
        }
        let lines = Rc::new(shape());
        self.layouts.insert(key, (self.last_access, lines.clone()));
        lines
    }
}

pub(super) struct CachedEventText {
    pub(super) index: usize,
    pub(super) text: SharedString,
    pub(super) highlight: Option<EventHighlight>,
    pub(super) cache: Rc<RefCell<EventTextCache>>,
}

pub(super) struct TextMeasurement {
    style: TextStyle,
    font_size: Pixels,
    line_height: Pixels,
    layout: Option<Rc<ShapedEventLines>>,
}

impl CachedEventText {
    fn measure(
        &self,
        wrap_width: Option<Pixels>,
        measured: &TextMeasurement,
        window: &Window,
    ) -> Rc<ShapedEventLines> {
        let key = LayoutKey {
            event_index: self.index,
            wrap_width: wrap_width.map(pixel_bits),
            scale: window.scale_factor().to_bits(),
            font: measured.style.font(),
            font_size: pixel_bits(measured.font_size),
            line_height: pixel_bits(measured.line_height),
            color: measured.style.color,
            highlight: self.highlight.as_ref().map(|highlight| highlight.key),
        };
        self.cache.borrow_mut().get_or_shape(key, || {
            #[cfg(target_os = "macos")]
            let runs = {
                // Measurement may run outside the inherited text style stack.
                UiFonts::from_style(measured.style.clone(), window).runs(&self.text, window)
            };
            #[cfg(not(target_os = "macos"))]
            let runs = vec![measured.style.to_run(self.text.len())];
            let runs = match &self.highlight {
                Some(highlight) => highlight_runs(runs, highlight),
                None => runs,
            };
            let lines = window
                .text_system()
                .shape_text(
                    self.text.clone(),
                    measured.font_size,
                    &runs,
                    wrap_width,
                    None,
                )
                .inspect_err(|error| eprintln!("Shape session preview text: {error:#}"))
                .unwrap_or_default()
                .into_vec();
            ShapedEventLines::new(lines, measured.line_height)
        })
    }
}

fn pixel_bits(pixels: Pixels) -> u32 {
    f32::from(pixels).to_bits()
}

// The search supplies sorted, non-overlapping UTF-8 byte ranges. Intersect
// them with the font runs without slicing text or moving a font boundary.
fn highlight_runs(runs: Vec<TextRun>, highlight: &EventHighlight) -> Vec<TextRun> {
    let mut decorated = Vec::new();
    let mut ranges = highlight.ranges.iter().peekable();
    let mut start = 0;
    for run in runs {
        let end = start + run.len;
        while start < end {
            while ranges.peek().is_some_and(|range| range.end <= start) {
                ranges.next();
            }
            let (stop, background_color) = match ranges.peek() {
                Some(range) if range.start <= start => {
                    (end.min(range.end), Some(highlight.key.color))
                }
                Some(range) => (end.min(range.start), None),
                None => (end, None),
            };
            decorated.push(TextRun {
                len: stop - start,
                background_color,
                ..run.clone()
            });
            start = stop;
        }
    }
    decorated
}

impl IntoElement for CachedEventText {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for CachedEventText {
    type RequestLayoutState = Rc<RefCell<TextMeasurement>>;
    type PrepaintState = Rc<ShapedEventLines>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line_height = style
            .line_height
            .to_pixels(font_size.into(), window.rem_size());
        let measured = Rc::new(RefCell::new(TextMeasurement {
            style,
            font_size,
            line_height,
            layout: None,
        }));
        let id = window.request_measured_layout(Style::default(), {
            let measured = measured.clone();
            let text = Self {
                index: self.index,
                text: self.text.clone(),
                highlight: self.highlight.clone(),
                cache: self.cache.clone(),
            };
            move |known, available, window, _| {
                let width = known.width.or(match available.width {
                    AvailableSpace::Definite(width) => Some(width),
                    _ => None,
                });
                let mut measured = measured.borrow_mut();
                // Match StyledText's reuse of the previous width for intrinsic probes.
                if width.is_none()
                    && let Some(layout) = &measured.layout
                {
                    return layout.size;
                }
                let layout = text.measure(width, &measured, window);
                let size = layout.size;
                measured.layout = Some(layout);
                size
            }
        });
        (id, measured)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        measured: &mut Self::RequestLayoutState,
        window: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
        let mut measured = measured.borrow_mut();
        measured
            .layout
            .take()
            .unwrap_or_else(|| self.measure(Some(bounds.size.width), &measured, window))
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        measured: &mut Self::RequestLayoutState,
        lines: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let color = measured.borrow().style.color;
        let clip = window.content_mask().bounds;
        let rows = lines.visible_rows(clip.top() - bounds.top(), clip.bottom() - bounds.top());
        #[cfg(debug_assertions)]
        if let Some(probe) = &mut self.cache.borrow_mut().probe {
            probe.rows += rows.len();
        }
        if let Err(error) = lines.paint(rows, bounds, color, self.highlight.as_ref(), window, cx) {
            eprintln!("Paint session preview text: {error:#}");
        }
    }
}

pub(super) struct ShapedEventLines {
    lines: Vec<WrappedLine>,
    // A WrappedLine is a paragraph delimited by '\n', potentially thousands of
    // screen rows. Store the start of each screen row so paint can skip glyphs too.
    rows: Vec<VisualRow>,
    size: Size<Pixels>,
    line_height: Pixels,
}

struct VisualRow {
    y: Pixels,
    line: usize,
    line_start: usize,
    start: Option<WrapBoundary>,
    end: Option<WrapBoundary>,
}

impl ShapedEventLines {
    fn new(lines: Vec<WrappedLine>, line_height: Pixels) -> Self {
        let mut size = Size::<Pixels>::default();
        let mut rows = Vec::new();
        let mut line_start = 0;
        for (line_index, line) in lines.iter().enumerate() {
            let line_size = line.size(line_height);
            size.width = size.width.max(line_size.width).ceil();
            let edges = line.wrap_boundaries().iter().copied().map(Some);
            for (start, end) in std::iter::once(None)
                .chain(edges.clone())
                .zip(edges.chain(std::iter::once(None)))
            {
                rows.push(VisualRow {
                    y: size.height,
                    line: line_index,
                    line_start,
                    start,
                    end,
                });
                size.height += line_height;
            }
            line_start += line.text.len() + 1;
        }
        Self {
            lines,
            rows,
            size,
            line_height,
        }
    }

    fn visible_rows(&self, top: Pixels, bottom: Pixels) -> &[VisualRow] {
        let first = self
            .rows
            .partition_point(|row| row.y + self.line_height <= top);
        let end = self.rows.partition_point(|row| row.y < bottom);
        &self.rows[first..end.max(first)]
    }

    fn paint(
        &self,
        rows: &[VisualRow],
        bounds: Bounds<Pixels>,
        color: Hsla,
        highlight: Option<&EventHighlight>,
        window: &mut Window,
        cx: &mut App,
    ) -> anyhow::Result<()> {
        for row in rows {
            let line = &self.lines[row.line];
            let origin = point(bounds.left(), bounds.top() + row.y);
            if row.start.is_none() && row.end.is_none() {
                if highlight.is_some() {
                    line.paint_background(
                        origin,
                        self.line_height,
                        TextAlign::Left,
                        Some(bounds),
                        window,
                        cx,
                    )?;
                }
                line.paint(
                    origin,
                    self.line_height,
                    TextAlign::Left,
                    Some(bounds),
                    window,
                    cx,
                )?;
            } else {
                row.paint_wrapped(line, origin, self.line_height, color, highlight, window)?;
            }
        }
        Ok(())
    }
}

impl VisualRow {
    // WrappedLine::paint traverses every glyph in the paragraph even when the
    // content mask hides it. Paint this row from the original shaped glyphs,
    // using the paragraph ascent and the same wrap-relative positions.
    fn paint_wrapped(
        &self,
        line: &WrappedLine,
        origin: Point<Pixels>,
        height: Pixels,
        color: Hsla,
        highlight: Option<&EventHighlight>,
        window: &mut Window,
    ) -> anyhow::Result<()> {
        let layout = &line.unwrapped_layout;
        let edge_x = |edge: WrapBoundary| layout.runs[edge.run_ix].glyphs[edge.glyph_ix].position.x;
        let left = self.start.map_or(px(0.), edge_x);
        let width = self.end.map_or(layout.width, edge_x) - left;
        let baseline = origin.y + (height - layout.ascent - layout.descent) / 2. + layout.ascent;
        let first_run = self.start.map_or(0, |edge| edge.run_ix);
        let end_run = self.end.map_or(layout.runs.len(), |edge| edge.run_ix + 1);
        let glyphs =
            layout.runs[first_run..end_run]
                .iter()
                .enumerate()
                .flat_map(|(offset, run)| {
                    let run_ix = first_run + offset;
                    let first = self
                        .start
                        .filter(|edge| edge.run_ix == run_ix)
                        .map_or(0, |edge| edge.glyph_ix);
                    let end = self
                        .end
                        .filter(|edge| edge.run_ix == run_ix)
                        .map_or(run.glyphs.len(), |edge| edge.glyph_ix);
                    run.glyphs[first..end]
                        .iter()
                        .map(move |glyph| (run.font_id, glyph))
                });
        window.paint_layer(Bounds::new(origin, size(width, height)), |window| {
            if let Some(highlight) = highlight {
                let mut background_start = None;
                for (_, glyph) in glyphs.clone() {
                    let byte = self.line_start + glyph.index;
                    let range = highlight.ranges.partition_point(|range| range.end <= byte);
                    let highlighted = highlight
                        .ranges
                        .get(range)
                        .is_some_and(|range| range.start <= byte);
                    let x = glyph.position.x - left;
                    if highlighted {
                        background_start.get_or_insert(x);
                    } else if let Some(start) = background_start.take() {
                        paint_highlight(origin, height, start..x, highlight.key.color, window);
                    }
                }
                if let Some(start) = background_start {
                    paint_highlight(origin, height, start..width, highlight.key.color, window);
                }
            }
            for (font, glyph) in glyphs {
                let origin = point(origin.x + glyph.position.x - left, baseline);
                if glyph.is_emoji {
                    window.paint_emoji(origin, font, glyph.id, layout.font_size)?;
                } else {
                    window.paint_glyph(origin, font, glyph.id, layout.font_size, color)?;
                }
            }
            Ok(())
        })
    }
}

fn paint_highlight(
    origin: Point<Pixels>,
    height: Pixels,
    range: Range<Pixels>,
    color: Hsla,
    window: &mut Window,
) {
    window.paint_quad(fill(
        Bounds::new(
            point(origin.x + range.start, origin.y),
            size(range.end - range.start, height),
        ),
        color,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout_key(event_index: usize) -> LayoutKey {
        LayoutKey {
            event_index,
            wrap_width: Some(pixel_bits(px(340.))),
            scale: 2_f32.to_bits(),
            font: font("monospace"),
            font_size: pixel_bits(px(10.)),
            line_height: pixel_bits(px(16.)),
            color: white(),
            highlight: None,
        }
    }

    fn empty_layout() -> ShapedEventLines {
        ShapedEventLines::new(Vec::new(), px(16.))
    }

    #[::core::prelude::v1::test]
    fn layout_cache_keeps_recent_events_and_distinguishes_view_and_search_style() {
        let mut cache = EventTextCache::default();
        let plain = cache.get_or_shape(layout_key(0), empty_layout);
        for index in 1..CACHE_CAPACITY {
            cache.get_or_shape(layout_key(index), empty_layout);
        }
        assert!(Rc::ptr_eq(
            &plain,
            &cache.get_or_shape(layout_key(0), || panic!("cached shape")),
        ));
        cache.get_or_shape(layout_key(CACHE_CAPACITY), empty_layout);
        assert_eq!(cache.layouts.len(), CACHE_CAPACITY);
        assert!(!cache.layouts.contains_key(&layout_key(1)));

        let variants = [
            LayoutKey {
                wrap_width: Some(pixel_bits(px(350.))),
                ..layout_key(0)
            },
            LayoutKey {
                scale: 1_f32.to_bits(),
                ..layout_key(0)
            },
            LayoutKey {
                color: black(),
                ..layout_key(0)
            },
        ];
        for key in variants {
            assert!(!Rc::ptr_eq(&plain, &cache.get_or_shape(key, empty_layout)));
        }

        let key = |revision, active| LayoutKey {
            highlight: Some(HighlightKey {
                revision,
                active,
                color: rgb(0xffc262).into(),
            }),
            ..layout_key(0)
        };
        let hit = cache.get_or_shape(key(1, false), empty_layout);
        assert!(!Rc::ptr_eq(
            &hit,
            &cache.get_or_shape(key(1, true), empty_layout)
        ));
        assert!(!Rc::ptr_eq(
            &hit,
            &cache.get_or_shape(key(2, false), empty_layout)
        ));

        cache.clear();
        assert!(cache.layouts.is_empty());
    }

    #[::core::prelude::v1::test]
    fn highlighting_intersects_utf8_font_runs_including_newlines_and_combining_marks() {
        let style = TextStyle::default();
        let text = "A界\né\u{301}🙂Z";
        let mut cjk = style.to_run("界".len());
        cjk.font = font("fallback");
        let runs = vec![
            style.to_run(1),
            cjk.clone(),
            style.to_run("\né\u{301}🙂Z".len()),
        ];
        let color = rgb(0xffc262).into();
        let ranges = [1.."A界\né\u{301}".len(), text.len() - 1..text.len()];
        let skin =
            matou_native_desktop::skin_engine::resolve_builtin_skin(matou_native_desktop::theme_tokens::AppTheme::Light, 0);
        let runs = highlight_runs(
            runs,
            &EventHighlight::new(3, true, &skin, color, ranges.into()),
        );
        let mut start = 0;
        let samples: Vec<_> = runs
            .iter()
            .map(|run| {
                let result = (&text[start..start + run.len], run.background_color);
                start += run.len;
                result
            })
            .collect();
        assert_eq!(
            samples,
            [
                ("A", None),
                ("界", Some(color)),
                ("\né\u{301}", Some(color)),
                ("🙂", None),
                ("Z", Some(color)),
            ]
        );
        assert_eq!(runs[1].font, cjk.font);
        assert_eq!(start, text.len());
    }

    #[::core::prelude::v1::test]
    fn clip_culls_soft_wraps_and_newlines_independently() {
        let mut line = WrappedLine::default();
        *line = Arc::new(WrappedLineLayout {
            wrap_boundaries: (1..1000)
                .map(|glyph_ix| WrapBoundary {
                    run_ix: 0,
                    glyph_ix,
                })
                .collect(),
            ..Default::default()
        });
        let lines = ShapedEventLines::new(vec![WrappedLine::default(), line], px(16.));
        assert_eq!(lines.size.height, px(16. * 1001.));
        assert_eq!(lines.visible_rows(px(16.), px(64.)).len(), 3);
        let mid = lines.visible_rows(px(1400.), px(1450.));
        assert_eq!(mid.len(), 4);
        assert_eq!(mid[0].start.unwrap().glyph_ix, 86);
        assert!(
            lines
                .visible_rows(lines.size.height, lines.size.height + px(500.))
                .is_empty()
        );
    }
}
