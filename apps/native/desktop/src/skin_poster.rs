//! Offline share artwork. Window content is fixed; the only caller input is the skin.
use std::{
    fmt,
    sync::{Arc, Mutex, OnceLock},
};

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap};
use gpui::RenderImage;
use image::{ExtendedColorType, Frame, ImageEncoder, RgbaImage, codecs::png::PngEncoder};
use matou_native_core::skin_pack::{
    DecorationAnchor, DrawerDecorationKind, DrawerFrameStyle, relative_luminance,
};
use tiny_skia::{
    Color, FillRule, FilterQuality, GradientStop, Mask, Paint, Path, PathBuilder, Pattern, Pixmap,
    Point, RadialGradient, Rect, SpreadMode, Stroke, Transform,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    skin_decorations::{
        ResolvedDecorationLayer, chamfer_frame_in_shell, rasterize_skin_fill,
        rounded_frame_geometry,
    },
    skin_engine::{ResolvedSkin, SkinFill},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PosterLayout {
    Landscape16x9,
    Portrait3x4,
}

impl PosterLayout {
    pub const fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Landscape16x9 => (1920, 1080),
            Self::Portrait3x4 => (1200, 1600),
        }
    }
}

#[derive(Debug)]
pub enum PosterError {
    Raster,
    Fonts,
    Png(image::ImageError),
}

impl fmt::Display for PosterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Raster => f.write_str("Could not rasterize the skin poster"),
            Self::Fonts => f.write_str("The poster font cache is unavailable"),
            Self::Png(error) => write!(f, "Could not encode the skin poster: {error}"),
        }
    }
}

impl std::error::Error for PosterError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Png(error) => Some(error),
            _ => None,
        }
    }
}

/// Render and encode the full-size, opaque poster on the caller's background executor.
pub fn render_skin_poster_png(
    skin: &ResolvedSkin,
    layout: PosterLayout,
) -> Result<Vec<u8>, PosterError> {
    let pixmap = render(skin, layout, 1)?;
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(
            pixmap.data(),
            pixmap.width(),
            pixmap.height(),
            ExtendedColorType::Rgba8,
        )
        .map_err(PosterError::Png)?;
    Ok(bytes)
}

/// Render the share dialog artwork at half resolution, without a PNG round trip.
pub fn render_skin_poster_preview(
    skin: &ResolvedSkin,
    layout: PosterLayout,
) -> Result<Arc<RenderImage>, PosterError> {
    let pixmap = render(skin, layout, 2)?;
    let (width, height) = (pixmap.width(), pixmap.height());
    let mut bytes = pixmap.take();
    // The radial board is opaque, so premultiplied RGBA is already straight RGBA.
    for pixel in bytes.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let image = RgbaImage::from_raw(width, height, bytes).ok_or(PosterError::Raster)?;
    Ok(Arc::new(RenderImage::new([Frame::new(image)])))
}

fn render(skin: &ResolvedSkin, layout: PosterLayout, divisor: u32) -> Result<Pixmap, PosterError> {
    let (width, height) = layout.dimensions();
    let (width, height) = (width / divisor, height / divisor);
    let portrait = layout == PosterLayout::Portrait3x4;
    // These design units correspond to the approved 1160- and 720-wide mockups.
    let design_width = if portrait { 720. } else { 1160. };
    let mut board = Canvas::new(width, height, width as f32 / design_width)?;
    let (first, second, drawer_width, margin, rule_y) = if portrait {
        (
            rect(32., 113., 656., 414.),
            rect(32., 543., 656., 337.),
            190.,
            32.,
            899.,
        )
    } else {
        (
            rect(40., 105., 799., 449.),
            rect(594., 237., 526., 351.),
            164.,
            40.,
            606.,
        )
    };
    let mut fonts = FONTS
        .get_or_init(|| Mutex::new(PosterFonts::new()))
        .lock()
        .map_err(|_| PosterError::Fonts)?;
    let ink = PosterInk::new(skin);
    draw_board(&mut board, &ink);
    draw_header(&mut board, &mut fonts, skin, &ink, margin, portrait)?;
    draw_workspace(&mut board, &mut fonts, skin, first, portrait)?;
    draw_secondary(&mut board, &mut fonts, skin, &ink, second, drawer_width)?;
    draw_ruler(&mut board, &mut fonts, skin, &ink, margin, rule_y, portrait);
    Ok(board.pixmap)
}

const INK: u32 = 0xfbf1e8ff;

fn color(rgba: u32) -> Color {
    let [r, g, b, a] = rgba.to_be_bytes();
    Color::from_rgba8(r, g, b, a)
}

fn alpha(rgba: u32, a: u8) -> u32 {
    (rgba & !0xff) | u32::from(a)
}

fn mix(a: u32, b: u32, fraction: f32) -> u32 {
    let a = a.to_be_bytes();
    let b = b.to_be_bytes();
    u32::from_be_bytes(std::array::from_fn(|i| {
        (f32::from(a[i]) * (1. - fraction) + f32::from(b[i]) * fraction).round() as u8
    }))
}

fn rgb(rgb: u32) -> u32 {
    (rgb << 8) | 0xff
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_xywh(x, y, w, h).expect("positive poster bounds")
}

fn inset(bounds: Rect, amount: f32) -> Rect {
    rect(
        bounds.x() + amount,
        bounds.y() + amount,
        bounds.width() - 2. * amount,
        bounds.height() - 2. * amount,
    )
}

fn rounded(bounds: Rect, radius: f32) -> Path {
    let r = radius.clamp(0., bounds.width().min(bounds.height()) / 2.);
    let (l, t, rgt, btm) = (bounds.left(), bounds.top(), bounds.right(), bounds.bottom());
    let k = r * 0.552_284_8;
    let mut p = PathBuilder::new();
    p.move_to(l + r, t);
    p.line_to(rgt - r, t);
    p.cubic_to(rgt - r + k, t, rgt, t + r - k, rgt, t + r);
    p.line_to(rgt, btm - r);
    p.cubic_to(rgt, btm - r + k, rgt - r + k, btm, rgt - r, btm);
    p.line_to(l + r, btm);
    p.cubic_to(l + r - k, btm, l, btm - r + k, l, btm - r);
    p.line_to(l, t + r);
    p.cubic_to(l, t + r - k, l + r - k, t, l + r, t);
    p.close();
    p.finish().expect("rounded poster bounds are nonempty")
}

fn paint(rgba: u32) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color(color(rgba));
    paint
}

struct Canvas {
    pixmap: Pixmap,
    scale: f32,
    transform: Transform,
}

impl Canvas {
    fn new(width: u32, height: u32, scale: f32) -> Result<Self, PosterError> {
        Ok(Self {
            pixmap: Pixmap::new(width, height).ok_or(PosterError::Raster)?,
            scale,
            transform: Transform::from_scale(scale, scale),
        })
    }

    fn window(&self, bounds: Rect) -> Result<Self, PosterError> {
        Self::new(
            (bounds.width() * self.scale).ceil() as u32,
            (bounds.height() * self.scale).ceil() as u32,
            self.scale,
        )
    }

    fn bounds(&self) -> Rect {
        rect(
            0.,
            0.,
            self.pixmap.width() as f32 / self.scale,
            self.pixmap.height() as f32 / self.scale,
        )
    }

    fn quad(&mut self, bounds: Rect, rgba: u32) {
        self.pixmap
            .fill_rect(bounds, &paint(rgba), self.transform, None);
    }

    fn round(&mut self, bounds: Rect, radius: f32, rgba: u32) {
        self.pixmap.fill_path(
            &rounded(bounds, radius),
            &paint(rgba),
            FillRule::Winding,
            self.transform,
            None,
        );
    }

    fn dot(&mut self, x: f32, y: f32, radius: f32, rgba: u32) {
        self.round(
            rect(x - radius, y - radius, 2. * radius, 2. * radius),
            radius,
            rgba,
        );
    }

    fn rim(&mut self, bounds: Rect, radius: f32, rgba: u32, width: f32) {
        if width > 0. && rgba & 0xff != 0 {
            self.pixmap.stroke_path(
                &rounded(inset(bounds, width / 2.), radius - width / 2.),
                &paint(rgba),
                &Stroke {
                    width,
                    ..Stroke::default()
                },
                self.transform,
                None,
            );
        }
    }

    fn line(&mut self, points: &[[f32; 2]], close: bool, width: f32, rgba: u32) {
        let Some(([x, y], rest)) = points.split_first() else {
            return;
        };
        let mut path = PathBuilder::new();
        path.move_to(*x, *y);
        for [x, y] in rest {
            path.line_to(*x, *y);
        }
        if close {
            path.close();
        }
        if let Some(path) = path.finish() {
            self.pixmap.stroke_path(
                &path,
                &paint(rgba),
                &Stroke {
                    width,
                    ..Stroke::default()
                },
                self.transform,
                None,
            );
        }
    }

    // Sample the rendered layer at its native output resolution. Restrict the
    // destination path to the slot so artwork with offsets cannot leak into siblings.
    fn composite(&mut self, source: &Pixmap, dest: Rect, clip: Rect, radius: f32) {
        if let Some(visible) = dest.intersect(&clip) {
            self.composite_visible(source, dest, visible, clip, radius);
        }
    }

    fn composite_visible(
        &mut self,
        source: &Pixmap,
        dest: Rect,
        visible: Rect,
        clip: Rect,
        radius: f32,
    ) {
        let shader = Pattern::new(
            source.as_ref(),
            SpreadMode::Pad,
            FilterQuality::Bilinear,
            1.,
            Transform::from_scale(
                dest.width() / source.width() as f32,
                dest.height() / source.height() as f32,
            )
            .post_translate(dest.x(), dest.y()),
        );
        let paint = Paint {
            shader,
            ..Paint::default()
        };
        if radius == 0. {
            self.pixmap.fill_rect(visible, &paint, self.transform, None);
        } else if visible == clip {
            self.pixmap.fill_path(
                &rounded(clip, radius),
                &paint,
                FillRule::Winding,
                self.transform,
                None,
            );
        } else if let Some(mut mask) = Mask::new(self.pixmap.width(), self.pixmap.height()) {
            mask.fill_path(
                &rounded(clip, radius),
                FillRule::Winding,
                true,
                self.transform,
            );
            self.pixmap
                .fill_rect(visible, &paint, self.transform, Some(&mask));
        }
    }

    fn skin_fill(&mut self, bounds: Rect, radius: f32, fill: &SkinFill) -> Result<(), PosterError> {
        if let SkinFill::Solid(rgba) = fill {
            if radius == 0. {
                self.quad(bounds, *rgba);
            } else {
                self.round(bounds, radius, *rgba);
            }
        } else {
            let source = rasterize_skin_fill(fill, [bounds.width(), bounds.height()], self.scale)
                .ok_or(PosterError::Raster)?;
            self.composite(&image_pixmap(&source)?, bounds, bounds, radius);
        }
        Ok(())
    }

    fn clipped_fill(
        &mut self,
        bounds: Rect,
        clip: Rect,
        radius: f32,
        fill: &SkinFill,
    ) -> Result<(), PosterError> {
        let source = rasterize_skin_fill(fill, [bounds.width(), bounds.height()], self.scale)
            .ok_or(PosterError::Raster)?;
        self.composite(&image_pixmap(&source)?, bounds, clip, radius);
        Ok(())
    }

    fn layers(
        &mut self,
        layers: &[ResolvedDecorationLayer],
        slot: Rect,
        clip: Rect,
        radius: f32,
    ) -> Result<(), PosterError> {
        for layer in layers {
            self.place_layer(layer, slot, clip, radius)?;
        }
        Ok(())
    }

    fn layer(&mut self, layer: &ResolvedDecorationLayer, slot: Rect) -> Result<(), PosterError> {
        self.place_layer(layer, slot, slot, 0.)
    }

    fn place_layer(
        &mut self,
        layer: &ResolvedDecorationLayer,
        slot: Rect,
        clip: Rect,
        radius: f32,
    ) -> Result<(), PosterError> {
        use DecorationAnchor::*;
        let (ax, ay) = match layer.spec.anchor.unwrap_or(TopLeft) {
            TopLeft => (0., 0.),
            TopCenter => (0.5, 0.),
            TopRight => (1., 0.),
            CenterLeft => (0., 0.5),
            Center => (0.5, 0.5),
            CenterRight => (1., 0.5),
            BottomLeft => (0., 1.),
            BottomCenter => (0.5, 1.),
            BottomRight => (1., 1.),
        };
        let [w, h] = layer.logical_size_in([slot.width(), slot.height()]);
        let [dx, dy] = layer.spec.offset.unwrap_or_default();
        let fit = if layer.extended_spec().is_some() {
            if layer.min_free_width.is_some_and(|min| {
                slot.width() < min || slot.width() < w + layer.margin_right.max(0.)
            }) {
                return Ok(());
            }
            1.
        } else {
            // Legacy art has a dedicated poster slot and fits within it.
            (slot.width() / w).min(slot.height() / h).min(1.)
        };
        let (w, h) = (w * fit, h * fit);
        let Some(bounds) = Rect::from_xywh(
            slot.x() + ax * (slot.width() - w) + dx - layer.margin_right,
            slot.y() + ay * (slot.height() - h) + dy,
            w,
            h,
        ) else {
            return Ok(());
        };
        let Some(visible) = bounds
            .intersect(&slot)
            .and_then(|bounds| bounds.intersect(&self.bounds()))
        else {
            return Ok(());
        };
        if layer.extended_spec().is_some() {
            let to_bounds = |rect: Rect| {
                gpui::Bounds::new(
                    gpui::point(gpui::px(rect.x()), gpui::px(rect.y())),
                    gpui::size(gpui::px(rect.width()), gpui::px(rect.height())),
                )
            };
            let source = layer
                .rasterize_clipped(to_bounds(bounds), to_bounds(visible), self.scale)
                .ok_or(PosterError::Raster)?;
            self.composite(&image_pixmap(&source)?, visible, clip, radius);
        } else {
            let source = layer
                .rasterize([bounds.width(), bounds.height()], self.scale)
                .ok_or(PosterError::Raster)?;
            self.composite_visible(&image_pixmap(&source)?, bounds, visible, clip, radius);
        }
        Ok(())
    }

    fn decoration(
        &mut self,
        layer: &ResolvedDecorationLayer,
        bounds: Rect,
        clip: Rect,
        radius: f32,
    ) -> Result<(), PosterError> {
        let source = layer
            .rasterize([bounds.width(), bounds.height()], self.scale)
            .ok_or(PosterError::Raster)?;
        self.composite(&image_pixmap(&source)?, bounds, clip, radius);
        Ok(())
    }

    // Two offset soft shadows give the overlapping windows depth. Evaluate a
    // smooth falloff from the rounded silhouette.
    fn shadow(&mut self, bounds: Rect, radius: f32, offset: [f32; 2], blur: f32, opacity: f32) {
        let s = self.scale;
        let cx = (bounds.x() + bounds.width() / 2. + offset[0]) * s;
        let cy = (bounds.y() + bounds.height() / 2. + offset[1]) * s;
        let hw = bounds.width() * s / 2.;
        let hh = bounds.height() * s / 2.;
        let r = radius * s;
        let falloff = blur * s;
        let pixel_width = self.pixmap.width() as usize;
        let x0 = (cx - hw - falloff).floor().max(0.) as usize;
        let x1 = ((cx + hw + falloff).ceil() as usize).min(pixel_width);
        let y0 = (cy - hh - falloff).floor().max(0.) as usize;
        let y1 = ((cy + hh + falloff).ceil() as usize).min(self.pixmap.height() as usize);
        for y in y0..y1 {
            let yd = (y as f32 + 0.5 - cy).abs() - hh + r;
            for x in x0..x1 {
                let xd = (x as f32 + 0.5 - cx).abs() - hw + r;
                let distance = if xd > 0. && yd > 0. {
                    xd.hypot(yd)
                } else {
                    xd.max(yd)
                } - r;
                let t = (0.5 - distance / falloff).clamp(0., 1.);
                let shade = (255. * opacity * t * t * (3. - 2. * t)).round() as u8;
                blend(
                    self.pixmap.data_mut(),
                    (y * pixel_width + x) * 4,
                    [0, 0, 0, shade],
                );
            }
        }
    }
}

fn mul_alpha(channel: u8, a: u8) -> u8 {
    ((u16::from(channel) * u16::from(a) + 127) / 255) as u8
}

fn blend(data: &mut [u8], index: usize, [r, g, b, a]: [u8; 4]) {
    let dest = &mut data[index..index + 4];
    for (dst, src) in dest.iter_mut().zip([r, g, b, 255]) {
        *dst = mul_alpha(src, a).saturating_add(mul_alpha(*dst, 255 - a));
    }
}

fn image_pixmap(image: &RenderImage) -> Result<Pixmap, PosterError> {
    let size = image.size(0);
    let size = tiny_skia::IntSize::from_wh(u32::from(size.width), u32::from(size.height))
        .ok_or(PosterError::Raster)?;
    let mut bytes = image.as_bytes(0).ok_or(PosterError::Raster)?.to_vec();
    for pixel in bytes.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        let a = pixel[3];
        for channel in &mut pixel[..3] {
            *channel = mul_alpha(*channel, a);
        }
    }
    Pixmap::from_vec(bytes, size).ok_or(PosterError::Raster)
}

static FONTS: OnceLock<Mutex<PosterFonts>> = OnceLock::new();

#[cfg(target_os = "macos")]
const FONT_PREFERENCES: [&[&str]; 3] = [
    &[".SF NS", "SF Pro Text", "Helvetica Neue", "Arial"],
    &[".SF NS Mono", "SF Mono", "Menlo", "Monaco"],
    &[
        "PingFang SC",
        "Hiragino Sans GB",
        "Noto Sans CJK SC",
        "Arial Unicode MS",
    ],
];
#[cfg(target_os = "windows")]
const FONT_PREFERENCES: [&[&str]; 3] = [
    &["Segoe UI", "Arial"],
    &["Consolas", "Cascadia Mono", "Courier New"],
    &[
        "Microsoft YaHei UI",
        "Microsoft YaHei",
        "DengXian",
        "SimSun",
    ],
];

type FontChoice = Option<(&'static str, Weight)>;

struct PosterFonts {
    system: FontSystem,
    glyphs: SwashCache,
    // UI, terminal and CJK, each with regular, bold and display weights.
    families: [[FontChoice; 3]; 3],
}

impl PosterFonts {
    fn new() -> Self {
        let mut db = cosmic_text::fontdb::Database::new();
        db.load_system_fonts();
        let families = std::array::from_fn(|group| {
            let tolerance = if group == 2 { 200 } else { 100 };
            [Weight::NORMAL, Weight::BOLD, Weight::EXTRA_BOLD].map(|wanted| {
                // The shaper matches exact weights. Select a real font face
                // before shaping so a variable system font exposing only its
                // regular face cannot accidentally turn a UI heading monospace.
                let available = || {
                    FONT_PREFERENCES[group].iter().filter_map(|&name| {
                        let weight = db
                            .faces()
                            .filter(|face| {
                                face.style == cosmic_text::Style::Normal
                                    && face.stretch == cosmic_text::Stretch::Normal
                                    && face.families.iter().any(|(family, _)| family == name)
                            })
                            .map(|face| face.weight)
                            .min_by_key(|weight| wanted.0.abs_diff(weight.0))?;
                        Some((name, weight))
                    })
                };
                available()
                    .find(|(_, weight)| wanted.0.abs_diff(weight.0) <= tolerance)
                    .or_else(|| available().next())
            })
        });
        Self {
            system: FontSystem::new_with_locale_and_db("zh-CN".into(), db),
            glyphs: SwashCache::new(),
            families,
        }
    }

    fn shape(&mut self, value: &str, style: Text, scale: f32) -> Buffer {
        let size = style.size * scale;
        let weight_index = match style.weight {
            Weight::NORMAL => 0,
            Weight::BOLD => 1,
            _ => 2,
        };
        let latin = if style.mono {
            Family::Monospace
        } else {
            Family::SansSerif
        };
        let base = Attrs::new()
            .family(latin)
            .weight(style.weight)
            .letter_spacing(style.tracking);
        let choose = |selection: FontChoice| {
            selection.map_or_else(
                || base.clone(),
                |(family, weight)| base.clone().family(Family::Name(family)).weight(weight),
            )
        };
        let attrs = choose(self.families[usize::from(style.mono)][weight_index]);
        let cjk_attrs = self.families[2][weight_index]
            .map_or_else(|| attrs.clone(), |choice| choose(Some(choice)));
        let mut buffer = Buffer::new_empty(Metrics::new(size, size * 1.25));
        buffer.set_wrap(&mut self.system, Wrap::None);

        let mut start = 0;
        let mut wide = value.chars().next().is_some_and(is_wide);
        let mut spans = Vec::new();
        for (index, ch) in value.char_indices() {
            let next = is_wide(ch);
            if next != wide {
                let run_attrs = if wide { &cjk_attrs } else { &attrs };
                spans.push((&value[start..index], run_attrs.clone()));
                start = index;
                wide = next;
            }
        }
        let run_attrs = if wide { &cjk_attrs } else { &attrs };
        spans.push((&value[start..], run_attrs.clone()));
        buffer.set_rich_text(&mut self.system, spans, &attrs, Shaping::Advanced, None);
        buffer
    }

    fn fitted(&mut self, value: &str, style: Text, scale: f32, max_width: f32) -> Buffer {
        let full = self.shape(value, style, scale);
        if line_width(&full, style, scale) <= max_width {
            return full;
        }

        let ends: Vec<_> = value
            .grapheme_indices(true)
            .map(|(offset, _)| offset)
            .collect();
        let mut best = self.shape(ELLIPSIS, style, scale);
        let (mut low, mut high) = (0, ends.len());
        while low < high {
            let mid = (low + high) / 2;
            let candidate = self.shape(&format!("{}{ELLIPSIS}", &value[..ends[mid]]), style, scale);
            if line_width(&candidate, style, scale) <= max_width {
                best = candidate;
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        best
    }

    fn draw(&mut self, canvas: &mut Canvas, bounds: Rect, value: &str, style: Text) -> f32 {
        let scale = canvas.scale;
        let buffer = self.fitted(value, style, scale, bounds.width() * scale);
        let Some(run) = buffer.layout_runs().next() else {
            return 0.;
        };
        let width = line_width(&buffer, style, scale);
        let origin =
            (bounds.x() * scale + (bounds.width() * scale - width).max(0.) * style.align).round();
        let y = (bounds.y() * scale + (bounds.height() * scale - run.line_height) / 2.).round();
        let baseline = (y + run.line_y).round();
        let px_width = canvas.pixmap.width() as i32;
        let px_height = canvas.pixmap.height() as i32;
        let left = (bounds.left() * scale).floor().max(0.) as i32;
        let right = ((bounds.right() * scale).ceil() as i32).min(px_width);
        let [r, g, b, a] = style.color.to_be_bytes();
        let color = cosmic_text::Color::rgb(r, g, b);
        for glyph in run.glyphs {
            let mut glyph = glyph.clone();
            if style.grid {
                let cell = style.size * scale * 0.6;
                let start = grid_columns(&run.text[..glyph.start]) as f32;
                let columns = grid_columns(&run.text[glyph.start..glyph.end]) as f32;
                glyph.x = start * cell + (columns * cell - glyph.w) / 2.;
            }
            // Rare characters in a skin name can be absent from all installed
            // faces. Use a shaped replacement character instead of a .notdef box.
            let replacement;
            if glyph.glyph_id == 0 {
                replacement = self.shape(REPLACEMENT, style, scale);
                if let Some(fallback) = replacement
                    .layout_runs()
                    .next()
                    .and_then(|run| run.glyphs.first())
                {
                    glyph.font_id = fallback.font_id;
                    glyph.glyph_id = fallback.glyph_id;
                    glyph.x_offset = fallback.x_offset;
                    glyph.y_offset = fallback.y_offset;
                }
            }
            let physical = glyph.physical((origin, baseline), 1.);
            self.glyphs.with_pixels(
                &mut self.system,
                physical.cache_key,
                color,
                |x, y, pixel| {
                    let (x, y) = (x + physical.x, y + physical.y);
                    if pixel.a() != 0 && x >= left && x < right && (0..px_height).contains(&y) {
                        blend(
                            canvas.pixmap.data_mut(),
                            ((y * px_width + x) * 4) as usize,
                            [pixel.r(), pixel.g(), pixel.b(), mul_alpha(pixel.a(), a)],
                        );
                    }
                },
            );
        }
        width / scale
    }
}

fn is_wide(ch: char) -> bool {
    matches!(ch,
        '\u{2e80}'..='\u{a4cf}' | '\u{ac00}'..='\u{d7a3}' | '\u{f900}'..='\u{faff}' |
        '\u{fe30}'..='\u{fe6f}' | '\u{ff01}'..='\u{ff60}' | '\u{20000}'..='\u{323af}')
}

// Terminal fixtures are left-to-right, with one column per Latin grapheme
// and two per CJK grapheme, irrespective of the fallback font's glyph width.
fn grid_columns(value: &str) -> usize {
    value
        .graphemes(true)
        .map(|part| 1 + usize::from(part.starts_with(is_wide)))
        .sum()
}

fn line_width(buffer: &Buffer, style: Text, scale: f32) -> f32 {
    buffer.layout_runs().next().map_or(0., |run| {
        if style.grid {
            grid_columns(run.text) as f32 * style.size * scale * 0.6
        } else {
            run.line_w
        }
    })
}

#[derive(Clone, Copy)]
struct Text {
    size: f32,
    color: u32,
    weight: Weight,
    mono: bool,
    grid: bool,
    tracking: f32,
    align: f32,
}

impl Text {
    fn new(size: f32, color: u32) -> Self {
        Self {
            size,
            color,
            weight: Weight::NORMAL,
            mono: false,
            grid: false,
            tracking: 0.,
            align: 0.,
        }
    }

    fn bold(mut self) -> Self {
        self.weight = Weight::BOLD;
        self
    }

    fn tracking(mut self, tracking: f32) -> Self {
        self.tracking = tracking;
        self
    }

    fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    fn grid(mut self) -> Self {
        self.grid = true;
        self.mono()
    }

    fn centered(mut self) -> Self {
        self.align = 0.5;
        self
    }

    fn right(mut self) -> Self {
        self.align = 1.;
        self
    }
}

macro_rules! poster_copy {
    ($($name:ident = $value:literal;)+) => {
        $(const $name: &str = $value;)+
        #[cfg(test)]
        const ALL_COPY: &[&str] = &[$($name,)+];
    };
}

poster_copy! {
    ELLIPSIS = "…";
    REPLACEMENT = "�";
    KICKER = "MATOU CUSTOM SKIN";
    SUBTITLE = "7-ZONE PALETTE · BOUND TERMINAL";
    FACTORY_DEFAULT = "factory-default";
    EXTENSION = ".matouskin";
    BRAND = "码头 MATOU";
    ANSI = "ANSI";
    NEW_WORKSPACE = "新增工作空间";
    ARCHITECTURE = "架构评审";
    PROFILE = "性能剖析";
    ORBIT = "orbit-engine";
    PIPELINE = "渲染管线重构";
    ATLAS = "GPU 图集回收";
    BUILD_CACHE = "增量编译缓存";
    RELEASE_CHECKS = "发版回归清单";
    DOCS = "atlas-docs";
    CHANGELOG = "变更日志整理";
    BOARD = "看板";
    SETTINGS = "设置";
    SHELL = "Shell · ~/orbit-engine";
    MAIN_CANVAS = "主画布";
    PLUS = "+";
    CLOSE = "×";
    MORE = "+ ···";
    CHILD_COUNT = "1";
    NOTE_BADGE = "2";
    SHARED_DIR = "共享工作目录";
    PIPELINE_LINE_1 = "– 拆分阴影 RenderPass，减少无效重绘。";
    PIPELINE_LINE_2 = "– Atlas 采用 LRU 回收，峰值显存下降 38%。";
    PIPELINE_LINE_3 = "– 14 组高 DPI 缩放回归测试全部通过。";
    BENCH_PROMPT = "❯ 跑一遍全量 benchmark，对比重构前后的帧耗时";
    BENCH_COMMAND = "cargo bench --bench frame_pacing";
    BENCH_RESULT = "└ p99 frame time: 11.4ms → 4.2ms";
    BENCH_DELTA = "−63.1%";
    ATLAS_COMMAND = "Running unittests src/atlas.rs";
    ATLAS_LINE_1 = "1. 空闲纹理块在 3 帧后归还池。";
    ATLAS_LINE_2 = "2. 字体切换保留已缓存的图集。";
    ATLAS_LINE_3 = "3. 跨屏拖动时 DPI 更新一致。";
    ATLAS_RESULT = "✓ 28 passed; 0 failed (0.84s)";
    CARET = "❯";
    READY = "▸▸ ready";
    BRANCH = "feat/gpu-cache*";
    CACHE = "缓存 97.4% · ~4m";
    SESSIONS = "根会话 · 4 个会话";
    OPUS_MODEL = "Claude Opus";
    SONNET_MODEL = "GPT-5";
    CLAUDE = "Claude Code";
    CODEX = "Codex";
    NOTIFICATIONS = "通知 (4)";
    NOTICE_PIPELINE = "orbit-engine / 渲染管线重构";
    NOTICE_ATLAS = "orbit-engine / GPU 图集回收";
    NOTICE_BENCH_LINES = "基准测试已完成，p99 帧耗时从\n11.4ms 降至 4.2ms，变更待审阅。";
    NOTICE_ATLAS_LINES = "28 项图集回收单元测试全部通过，\n内存泄漏检查零告警。";
    TIME_BENCH = "21:46";
    TIME_ATLAS = "21:39";
    NOTIFICATION_SOUND = "通知声音";
    SETTINGS_SUBTITLE = "管理已接入通道、模型分配和对话压缩。";
    ADD_PROVIDER = "+ 新增供应商";
    ANTHROPIC = "Anthropic";
    OPENAI = "OpenAI";
    DEEPSEEK = "DeepSeek";
    ANTHROPIC_HOST = "api.anthropic.com";
    OPENAI_HOST = "api.openai.com";
    DEEPSEEK_HOST = "api.deepseek.com/anthropic";
    CONTEXT_WINDOW = "1M 窗口";
    USED_FOR_SONNET = "用于 Sonnet";
    USED_FOR_HAIKU = "用于 Haiku";
    EDIT = "编辑";
    MODEL_ALLOCATION = "模型分配";
    TIER = "档位";
    PROVIDER = "供应商";
    MODEL = "模型";
    EFFORT = "强度";
    OPUS = "Opus";
    SONNET = "Sonnet";
    HIGH = "高";
    MEDIUM = "中";
}

struct PosterInk {
    glow: u32,
    middle: u32,
    edge: u32,
    accent: u32,
    rule: u32,
}

impl PosterInk {
    fn new(skin: &ResolvedSkin) -> Self {
        let darkest = |fill: &SkinFill| match fill {
            SkinFill::Solid(color) => *color,
            SkinFill::LinearGradient { stops, .. } => stops
                .iter()
                .map(|(color, _)| *color)
                .min_by(|a, b| relative_luminance(*a).total_cmp(&relative_luminance(*b)))
                .unwrap_or(skin.palette.workspace.canvas),
        };
        let sidebar = darkest(&skin.fills.sidebar_bg);
        let canvas = darkest(&skin.fills.canvas_bg);
        let base = if relative_luminance(sidebar) < 0.22 {
            sidebar
        } else {
            canvas
        } | 0xff;
        let glow = if relative_luminance(base) < 0.14 {
            mix(base, skin.palette.sidebar.background | 0xff, 0.36)
        } else {
            mix(
                0x13141aff,
                mix(base, skin.palette.workspace.accent | 0xff, 0.4),
                0.19,
            )
        };
        let accent = darkest(&skin.fills.sidebar_active_rail) | 0xff;
        let accent = if relative_luminance(accent) < 0.34 {
            mix(accent, INK, 0.56)
        } else {
            accent
        };
        Self {
            glow,
            middle: mix(0x141014ff, glow, 0.34),
            edge: mix(0x100e10ff, glow, 0.13),
            accent,
            rule: alpha(accent, 0x45),
        }
    }
}

fn draw_board(board: &mut Canvas, ink: &PosterInk) {
    let bounds = board.bounds();
    board.pixmap.fill(color(ink.edge));
    let shader = RadialGradient::new(
        Point::from_xy(0., 0.),
        Point::from_xy(0., 0.),
        1.,
        vec![
            GradientStop::new(0., color(ink.glow)),
            GradientStop::new(0.52, color(ink.middle)),
            GradientStop::new(1., color(ink.edge)),
        ],
        SpreadMode::Pad,
        Transform::from_scale(bounds.width() * 1.03, bounds.height() * 0.93)
            .post_translate(bounds.width() * 0.14, bounds.height() * 0.06),
    )
    .expect("valid poster board gradient");
    board.pixmap.fill_rect(
        bounds,
        &Paint {
            shader,
            ..Paint::default()
        },
        board.transform,
        None,
    );
    board.quad(rect(0., 0., bounds.width(), 1. / board.scale), 0xffffff24);
}

fn header_decal(skin: &ResolvedSkin) -> Option<&ResolvedDecorationLayer> {
    skin.decorations
        .notification_drawer
        .iter()
        .find(|layer| layer.drawer_kind == Some(DrawerDecorationKind::FooterDecal))
        .or_else(|| {
            if skin.topbar_is_dark() {
                skin.decorations.topbar.first()
            } else {
                None
            }
        })
}

fn draw_header(
    board: &mut Canvas,
    fonts: &mut PosterFonts,
    skin: &ResolvedSkin,
    ink: &PosterInk,
    margin: f32,
    portrait: bool,
) -> Result<(), PosterError> {
    let right = board.bounds().right() - margin;
    let kicker_y = if portrait { 36. } else { 31. };
    board.quad(
        rect(margin, kicker_y + 7., 28., 0.8),
        alpha(ink.accent, 0xb6),
    );
    fonts.draw(
        board,
        rect(margin + 38., kicker_y, 240., 15.),
        KICKER,
        Text::new(10., ink.accent).bold().tracking(0.22),
    );

    let mark_width = if let Some(decal) = header_decal(skin) {
        let [w, h] = decal.logical_size();
        let height = h.min(25.);
        let width = (w * height / h).min(86.);
        let height = height.min(h * width / w);
        let bounds = rect(right - width, 64. - height / 2., width, height);
        board.decoration(decal, bounds, bounds, 0.)?;
        width + 12.
    } else {
        0.
    };

    let tag_style = Text::new(10.3, INK).mono();
    let id = skin.id.as_deref().unwrap_or(FACTORY_DEFAULT);
    let file = format!("{id}{EXTENSION}");
    let width = line_width(&fonts.shape(&file, tag_style, 1.), tag_style, 1.);
    let badge_width = width.min(179.) + 20.;
    let badge = rect(right - mark_width - badge_width, 53., badge_width, 22.);
    board.round(badge, 11., 0xffffff12);
    board.rim(badge, 11., ink.rule, 0.7);
    let file = if width > 179. {
        // Keep the extension recognizable even when a skin uses the longest valid id.
        let suffix = format!("{ELLIPSIS}{EXTENSION}");
        let suffix_width = line_width(&fonts.shape(&suffix, tag_style, 1.), tag_style, 1.);
        let id = fonts.fitted(id, tag_style, 1., 179. - suffix_width);
        let prefix = id
            .layout_runs()
            .next()
            .map_or("", |run| run.text.trim_end_matches(ELLIPSIS));
        format!("{prefix}{suffix}")
    } else {
        file
    };
    fonts.draw(board, inset(badge, 3.), &file, tag_style.centered());

    let title_top = kicker_y + 15.;
    let title_width = badge.left() - margin - 14.;
    let name: String = skin
        .display_name
        .graphemes(true)
        .take(128)
        .flat_map(str::chars)
        .filter(|ch| !ch.is_control() && !matches!(ch, '\u{2028}' | '\u{2029}'))
        .collect();
    let title_style = Text {
        weight: Weight::EXTRA_BOLD,
        ..Text::new(if portrait { 29. } else { 33. }, INK).tracking(-0.022)
    };
    let title_advance = fonts.draw(
        board,
        rect(margin, title_top, title_width, 41.),
        &name,
        title_style,
    );
    let sub_x = margin + title_advance + 14.;
    let sub_style = Text::new(10.5, alpha(INK, 0xa6)).mono().tracking(0.04);
    if !portrait && badge.left() - sub_x > 222. {
        fonts.draw(
            board,
            rect(sub_x, title_top + 17., 222., 17.),
            SUBTITLE,
            sub_style,
        );
    } else {
        fonts.draw(
            board,
            rect(margin, title_top + 39., 240., 15.),
            SUBTITLE,
            sub_style,
        );
    }
    Ok(())
}

fn draw_ruler(
    board: &mut Canvas,
    fonts: &mut PosterFonts,
    skin: &ResolvedSkin,
    ink: &PosterInk,
    margin: f32,
    y: f32,
    portrait: bool,
) {
    let right = board.bounds().right() - margin;
    board.quad(rect(margin, y, right - margin, 0.75), ink.rule);
    let text = Text::new(9.5, alpha(INK, 0xb7)).mono();
    let mut x = margin;
    for rgba in skin.palette_summary.iter().copied().take(5) {
        let swatch = rect(x, y + 14., 12., 12.);
        board.round(swatch, 2.5, rgba | 0xff);
        board.rim(swatch, 2.5, 0xffffff3d, 0.65);
        let hex = format!("#{:06X}", rgba >> 8);
        fonts.draw(board, rect(x + 17., y + 11., 46., 17.), &hex, text);
        x += 64.;
    }

    fonts.draw(board, rect(x + 7., y + 11., 29., 17.), ANSI, text);
    let x = x + 37.;
    let unit = if portrait { 9.5 } else { 10.5 };
    let strip = rect(x, y + 15., unit * 16., 9.);
    let mut colors = Pixmap::new(16, 1).expect("palette strip fits");
    for (pixel, rgba) in colors
        .pixels_mut()
        .iter_mut()
        .zip(skin.palette.terminal.ansi)
    {
        *pixel = color(rgb(rgba)).premultiply().to_color_u8();
    }
    // Nearest sampling gives each ANSI color a clean, constant-width swatch.
    let shader = Pattern::new(
        colors.as_ref(),
        SpreadMode::Pad,
        FilterQuality::Nearest,
        1.,
        Transform::from_scale(unit, strip.height()).post_translate(strip.x(), strip.y()),
    );
    board.pixmap.fill_path(
        &rounded(strip, 4.5),
        &Paint {
            shader,
            ..Paint::default()
        },
        FillRule::Winding,
        board.transform,
        None,
    );
    board.rim(strip, 4.5, 0xffffff37, 0.65);

    let stamp = rect(right - 87., y + 10., 87., 21.);
    board.round(stamp, 5., 0xffffff0b);
    board.rim(stamp, 5., ink.rule, 0.7);
    fonts.draw(
        board,
        stamp,
        BRAND,
        Text::new(10., INK).bold().tracking(0.07).centered(),
    );
}

fn draw_workspace(
    board: &mut Canvas,
    fonts: &mut PosterFonts,
    skin: &ResolvedSkin,
    dest: Rect,
    portrait: bool,
) -> Result<(), PosterError> {
    let mut window = board.window(dest)?;
    let (w, h) = (dest.width(), dest.height());
    let side = if portrait { 158. } else { 168. };
    let footer_y = h - 24.;
    let palette = &skin.palette;
    window.pixmap.fill(color(palette.workspace.canvas | 0xff));

    let canvas = rect(side, 30., w - side, footer_y - 30.);
    window.skin_fill(canvas, 0., &skin.fills.canvas_bg)?;
    for layer in &skin.decorations.canvas {
        window.layer(layer, canvas)?;
    }
    draw_sidebar(&mut window, fonts, skin, side, h)?;

    let chrome = &palette.chrome;
    let topbar = rect(side, 0., w - side, 30.);
    window.skin_fill(topbar, 0., &skin.fills.topbar_bg)?;
    window.layers(&skin.decorations.topbar_bg, topbar, topbar, 0.)?;
    window.quad(rect(side, 29., w - side, 1.), chrome.divider);
    fonts.draw(
        &mut window,
        rect(side + 11., 0., 109., 29.),
        SHELL,
        Text::new(9.5, skin.topbar_ext.path_text),
    );
    let tab = rect(side + 121., 6., 62., 18.);
    window.round(tab, 5., palette.tabs.active_background);
    fonts.draw(
        &mut window,
        rect(tab.x() + 8., tab.y(), 35., tab.height()),
        MAIN_CANVAS,
        Text::new(9.5, palette.tabs.active_text).bold(),
    );
    window.dot(tab.right() - 9., 15., 2.1, skin.topbar_ext.tab_unread_dot);
    fonts.draw(
        &mut window,
        rect(tab.right() + 7., 0., 16., 29.),
        PLUS,
        Text::new(13., skin.topbar_ext.icon).centered(),
    );
    let decal_x = side + 208.;
    for layer in &skin.decorations.topbar {
        window.layer(layer, rect(decal_x, 0., w - decal_x, 29.))?;
    }

    let card_w = (canvas.width() - 27.) * 0.60;
    let card_h = canvas.height() - 18.;
    let primary = rect(side + 9., 39., card_w, card_h);
    let secondary = rect(
        primary.right() + 9.,
        39.,
        canvas.width() - card_w - 27.,
        card_h,
    );
    window.quad(
        rect(primary.right() + 4., 39., 0.7, card_h),
        skin.canvas_ext.split_divider,
    );
    draw_terminal(&mut window, fonts, skin, primary, true)?;
    draw_terminal(&mut window, fonts, skin, secondary, false)?;

    let footer = &palette.footer;
    let ext = &skin.footer_ext;
    let footer_slot = rect(side, footer_y, w - side, 24.);
    window.skin_fill(footer_slot, 0., &skin.fills.footer_bg)?;
    window.layers(&skin.decorations.footer, footer_slot, footer_slot, 0.)?;
    window.quad(rect(side, footer_y, w - side, 0.75), footer.top_line);
    fonts.draw(
        &mut window,
        rect(side + 10., footer_y, 82., 24.),
        SESSIONS,
        Text::new(8.4, footer.breadcrumb),
    );
    window.quad(rect(side + 93., footer_y + 8., 0.8, 8.), footer.divider);
    fonts.draw(
        &mut window,
        rect(side + 102., footer_y, 66., 24.),
        OPUS_MODEL,
        Text::new(8.6, footer.model),
    );
    let cache = rect(side + 173., footer_y + 5., 98., 14.);
    window.round(cache, 7., ext.cache_pill_bg);
    window.rim(cache, 7., ext.cache_pill_border, 0.65);
    window.dot(cache.x() + 8., cache.y() + 7., 1.9, ext.cache_pill_dot);
    fonts.draw(
        &mut window,
        rect(cache.x() + 14., cache.y(), 80., cache.height()),
        CACHE,
        Text::new(8.2, ext.cache_pill_text).bold(),
    );
    fonts.draw(
        &mut window,
        rect(w - 112., footer_y, 102., 24.),
        BRANCH,
        Text::new(8.4, ext.branch_text).mono().right(),
    );

    board.shadow(dest, 13., [0., 18.], 65., 0.42);
    board.shadow(dest, 13., [0., 4.], 23., 0.34);
    board.composite(&window.pixmap, dest, dest, 13.);
    board.rim(dest, 13., 0xffffff34, 0.78);
    Ok(())
}

fn draw_sidebar(
    canvas: &mut Canvas,
    fonts: &mut PosterFonts,
    skin: &ResolvedSkin,
    width: f32,
    height: f32,
) -> Result<(), PosterError> {
    let palette = &skin.palette.sidebar;
    let ext = &skin.sidebar_ext;
    let bounds = rect(0., 0., width, height);
    canvas.quad(bounds, palette.background | 0xff);
    canvas.skin_fill(bounds, 0., &skin.fills.sidebar_bg)?;
    for layer in &skin.decorations.sidebar {
        canvas.layer(layer, bounds)?;
    }
    canvas.quad(rect(width - 0.75, 0., 0.75, height), palette.divider);

    for (i, color) in [0xff5f57ff, 0xfebc2eff, 0x28c840ff].into_iter().enumerate() {
        canvas.dot(14. + i as f32 * 12., 16., 3.65, color);
    }
    fonts.draw(
        canvas,
        rect(49., 7., 81., 18.),
        NEW_WORKSPACE,
        Text::new(9.5, palette.new_workspace).bold(),
    );

    let bell = width - 23.;
    canvas.line(
        &[
            [bell - 4., 18.],
            [bell - 2.5, 16.],
            [bell - 2.5, 12.],
            [bell, 10.],
            [bell + 2.5, 12.],
            [bell + 2.5, 16.],
            [bell + 4., 18.],
        ],
        true,
        0.85,
        palette.bell,
    );
    canvas.dot(bell, 19.8, 0.75, palette.bell);
    canvas.dot(bell + 6., 10., 5.6, palette.badge_background);
    fonts.draw(
        canvas,
        rect(bell + 1., 5., 10., 10.),
        NOTE_BADGE,
        Text::new(7., palette.badge_text).bold().centered(),
    );

    let rail = rect(9., 80., ext.active_rail_width.clamp(0.7, 5.), 98.);
    canvas.skin_fill(rail, rail.width() / 2., &skin.fills.sidebar_active_rail)?;
    canvas.round(rect(15., 100., width - 24., 20.), 4.5, palette.task_active);
    let rows = [
        (ARCHITECTURE, 36., false),
        (PROFILE, 56., false),
        (PIPELINE, 100., true),
        (ATLAS, 120., false),
        (BUILD_CACHE, 140., false),
        (RELEASE_CHECKS, 160., false),
        (CHANGELOG, 209., false),
    ];
    for (label, y, active) in rows {
        let mut fg = palette.task_text;
        if active {
            fg = palette.task_active_text;
        }
        let x = if (100. ..180.).contains(&y) { 20. } else { 15. };
        for offset in [7., 10., 13.] {
            canvas.quad(
                rect(x, y + offset, 6.5, 0.75),
                if active { fg } else { palette.icon },
            );
        }
        fonts.draw(
            canvas,
            rect(x + 12., y, width - x - 30., 20.),
            label,
            if active {
                Text::new(9.5, fg).bold()
            } else {
                Text::new(9.5, fg)
            },
        );
    }
    for (label, y) in [(ORBIT, 79.), (DOCS, 188.)] {
        canvas.line(
            &[[17., y + 8.], [20., y + 11.], [23., y + 8.]],
            false,
            0.85,
            palette.chevron,
        );
        fonts.draw(
            canvas,
            rect(28., y, width - 66., 20.),
            label,
            Text::new(10., palette.workspace_name).bold(),
        );
    }
    fonts.draw(
        canvas,
        rect(width - 41., 79., 31., 20.),
        MORE,
        Text::new(9.5, palette.icon_muted).right(),
    );
    canvas.dot(width - 21., 110., 5.6, ext.unread_dot);
    fonts.draw(
        canvas,
        rect(width - 26., 105., 10., 10.),
        CHILD_COUNT,
        Text::new(7., palette.badge_text).bold().centered(),
    );

    canvas.quad(rect(10., height - 27., width - 20., 0.75), palette.divider);
    let footer = Text::new(9.2, ext.footer_text);
    for x in [13., 17.] {
        for y in [height - 17., height - 13.] {
            canvas.round(rect(x, y, 2.8, 2.8), 0.6, ext.footer_text);
        }
    }
    fonts.draw(canvas, rect(25., height - 24., 50., 22.), BOARD, footer);
    fonts.draw(
        canvas,
        rect(width - 68., height - 24., 54., 22.),
        SETTINGS,
        footer.right(),
    );
    Ok(())
}

fn draw_terminal(
    canvas: &mut Canvas,
    fonts: &mut PosterFonts,
    skin: &ResolvedSkin,
    card: Rect,
    primary: bool,
) -> Result<(), PosterError> {
    let palette = &skin.palette.cards;
    let state = &skin.card_states;
    let terminal = &skin.palette.terminal;
    let (x, y, w) = (card.x(), card.y(), card.width());
    let radius = state.radius.clamp(2., 16.);
    let border = if primary {
        state.border_unread_focused
    } else {
        state.border_focused
    };
    let shadow = if primary {
        state.shadow_unread
    } else {
        state.shadow_normal
    };
    canvas.round(rect(x, y + 2., w, card.height()), radius, shadow);
    canvas.skin_fill(card, radius, &skin.fills.card_body_bg)?;
    let content = inset(card, 1.2);
    let terminal_slot = rect(content.x(), y + 24., content.width(), card.height() - 25.2);
    let terminal_radius = (radius - 1.2).max(0.);
    if skin.detached_uses_card_header()
        || skin.uses_terminal_background(terminal.background)
        || skin.fills.terminal_bg != SkinFill::Solid(rgb(terminal.background))
    {
        // Let the card contour clip the top of the header and the foot of the terminal.
        canvas.clipped_fill(
            terminal_slot,
            content,
            terminal_radius,
            &skin.fills.terminal_bg,
        )?;
        canvas.layers(
            &skin.decorations.terminal_bg,
            terminal_slot,
            content,
            terminal_radius,
        )?;
        let header = rect(x, y, w, 24.);
        canvas.clipped_fill(header, card, radius, &skin.fills.card_header_bg)?;
        canvas.layers(&skin.decorations.card_header, header, card, radius)?;
    } else {
        canvas.round(rect(x, y, w, 36.), radius, palette.header);
        canvas.round(terminal_slot, terminal_radius, rgb(terminal.background));
        canvas.quad(
            rect(content.x(), y + 24., content.width(), radius),
            rgb(terminal.background),
        );
    }
    canvas.quad(
        rect(x + 1., y + 24., w - 2., 0.85),
        state.header_border_bottom,
    );
    canvas.rim(card, radius, border, state.border_width.clamp(0., 3.));

    let title = if primary { PIPELINE } else { ATLAS };
    let title_color = if primary {
        state.title_unread_text
    } else {
        state.title_text
    };
    canvas.dot(x + 12., y + 12., 2.5, state.provider_mark);
    let title_w = fonts.draw(
        canvas,
        rect(x + 20., y, w - 44., 24.),
        title,
        Text::new(9.8, title_color).bold(),
    );
    if primary {
        let pill = rect(x + 26. + title_w, y + 5., 64., 14.);
        canvas.round(pill, 7., state.env_pill_bg);
        fonts.draw(
            canvas,
            pill,
            SHARED_DIR,
            Text::new(7.8, state.env_pill_text).bold().centered(),
        );
    }
    for i in 0..if primary { 3 } else { 2 } {
        let right = card.right() - 12. - i as f32 * 14.;
        canvas.rim(
            rect(right - 3.5, y + 8.5, 7., 7.),
            if i == 0 { 3.5 } else { 1.3 },
            palette.action_text,
            0.85,
        );
        canvas.quad(rect(right - 1.7, y + 11.6, 3.4, 0.8), palette.action_text);
    }

    let text_x = x + 11.;
    let text_w = w - 22.;
    let top = y + 27.;
    let fg = rgb(terminal.foreground);
    let muted = mix(fg, rgb(terminal.background), 0.38);
    let red = rgb(terminal.ansi[1]);
    let green = rgb(terminal.ansi[2]);
    let blue = rgb(terminal.ansi[4]);
    let code = Text::new(8.8, fg).grid();
    if primary {
        for (i, row) in [PIPELINE_LINE_1, PIPELINE_LINE_2, PIPELINE_LINE_3]
            .into_iter()
            .enumerate()
        {
            fonts.draw(
                canvas,
                rect(text_x, top + i as f32 * 14., text_w, 14.),
                row,
                code,
            );
        }
        let quote = rect(text_x, top + 49., text_w, 21.);
        canvas.round(quote, 3., skin.history.quote_bg);
        canvas.round(
            rect(quote.x(), quote.y(), 2., quote.height()),
            1.,
            skin.history.quote_border,
        );
        fonts.draw(
            canvas,
            rect(
                quote.x() + 7.,
                quote.y(),
                quote.width() - 12.,
                quote.height(),
            ),
            BENCH_PROMPT,
            Text::new(8.7, skin.history.text).grid().bold(),
        );
        fonts.draw(
            canvas,
            rect(text_x, top + 76., text_w, 15.),
            BENCH_COMMAND,
            Text::new(9., red).grid().bold(),
        );
        let advance = fonts.draw(
            canvas,
            rect(text_x, top + 91., text_w, 15.),
            BENCH_RESULT,
            Text::new(8.8, muted).grid(),
        );
        fonts.draw(
            canvas,
            rect(text_x + advance + 8., top + 91., text_w - advance - 8., 15.),
            BENCH_DELTA,
            Text::new(8.8, green).grid().bold(),
        );
    } else {
        fonts.draw(
            canvas,
            rect(text_x, top, text_w, 13.),
            ATLAS_COMMAND,
            Text::new(8.8, blue).grid(),
        );
        for (i, row) in [ATLAS_LINE_1, ATLAS_LINE_2, ATLAS_LINE_3]
            .into_iter()
            .enumerate()
        {
            fonts.draw(
                canvas,
                rect(text_x, top + 13. * (i + 1) as f32, text_w, 13.),
                row,
                code,
            );
        }
        fonts.draw(
            canvas,
            rect(text_x, top + 53., text_w, 13.),
            ATLAS_RESULT,
            Text::new(8.8, green).bold().grid(),
        );
    }

    let input_y = card.bottom() - 52.;
    let line = alpha(fg, 0x35);
    canvas.quad(rect(text_x, input_y, text_w, 0.65), line);
    canvas.quad(rect(text_x, input_y + 21., text_w, 0.65), line);
    fonts.draw(canvas, rect(text_x, input_y, 10., 21.), CARET, code);
    let cursor = rgb(terminal.cursor);
    let cursor_x = text_x + 13.;
    let cursor_y = input_y + 5.;
    use matou_native_terminal::CursorStyle;
    match terminal.default_cursor_style {
        CursorStyle::Bar => canvas.quad(rect(cursor_x, cursor_y, 1.6, 11.), cursor),
        CursorStyle::Block => canvas.quad(rect(cursor_x, cursor_y, 5.3, 11.), cursor),
        CursorStyle::Underline => canvas.quad(rect(cursor_x, cursor_y + 9., 5.3, 2.), cursor),
        CursorStyle::BlockHollow => canvas.rim(rect(cursor_x, cursor_y, 5.3, 11.), 0., cursor, 1.),
    }
    fonts.draw(
        canvas,
        rect(text_x, input_y + 23., text_w, 16.),
        READY,
        Text::new(8.4, red).grid(),
    );
    Ok(())
}

fn draw_secondary(
    board: &mut Canvas,
    fonts: &mut PosterFonts,
    skin: &ResolvedSkin,
    ink: &PosterInk,
    dest: Rect,
    drawer_width: f32,
) -> Result<(), PosterError> {
    let mut window = board.window(dest)?;
    let bounds = window.bounds();
    let has_settings_background = skin.has_settings_background();
    let base = if has_settings_background {
        skin.palette.workspace.canvas
    } else {
        skin.palette.workspace.panel
    };
    window.pixmap.fill(color(base | 0xff));
    if has_settings_background {
        let settings_slot = rect(drawer_width, 0., bounds.width() - drawer_width, bounds.height());
        window.skin_fill(settings_slot, 0., &skin.fills.settings_bg)?;
        window.layers(&skin.decorations.settings_bg, settings_slot, settings_slot, 0.)?;
    }
    draw_drawer(&mut window, fonts, skin, drawer_width, bounds.height())?;
    draw_settings(
        &mut window,
        fonts,
        skin,
        drawer_width,
        bounds.width() - drawer_width,
    )?;
    let radius = skin.notification_drawer.outer_radius.clamp(3., 18.);
    board.shadow(dest, radius, [-13., 16.], 66., 0.59);
    board.shadow(dest, radius, [-2., 5.], 21., 0.39);
    board.composite(&window.pixmap, dest, dest, radius);
    board.rim(dest, radius, ink.rule, 0.85);
    Ok(())
}

fn draw_drawer(
    canvas: &mut Canvas,
    fonts: &mut PosterFonts,
    skin: &ResolvedSkin,
    width: f32,
    height: f32,
) -> Result<(), PosterError> {
    let drawer = &skin.notification_drawer;
    let bounds = rect(0., 0., width, height);
    let radius = drawer.outer_radius;
    if skin.decorations.drawer_bg.is_empty() {
        canvas.quad(bounds, skin.palette.sidebar.background | 0xff);
    } else {
        canvas.round(bounds, radius, skin.palette.sidebar.background | 0xff);
    }
    let fill_radius = if skin.decorations.drawer_bg.is_empty() && drawer.frame.style.is_none() {
        0.
    } else {
        radius
    };
    canvas.skin_fill(bounds, fill_radius, &skin.fills.notification_drawer_bg)?;
    canvas.layers(&skin.decorations.drawer_bg, bounds, bounds, radius)?;

    let frame = &drawer.frame;
    match frame.effective_style() {
        DrawerFrameStyle::None => {}
        DrawerFrameStyle::Chamfer => {
            let geometry = chamfer_frame_in_shell([0.; 2], width, height, frame, None, radius);
            let stroke = frame.stroke_width.unwrap_or(1.25);
            let stroke_color = frame.stroke.unwrap_or(0xf26c42b8);
            canvas.line(&geometry.outline, true, stroke, stroke_color);
            canvas.line(&geometry.top_left_accent, false, stroke, stroke_color);
            canvas.line(&geometry.header_divider_notch, false, stroke, stroke_color);
            for segment in geometry.footer_divider {
                canvas.line(&segment, false, stroke, stroke_color);
            }
        }
        DrawerFrameStyle::Rounded => {
            if let Some(frame_geometry) =
                rounded_frame_geometry([0.; 2], width, height, frame, None, radius)
            {
                let frame_bounds = frame_geometry.bounds;
                let stroke = frame_geometry.stroke;
                let center = inset(
                    rect(
                        frame_bounds.origin.x.into(),
                        frame_bounds.origin.y.into(),
                        frame_bounds.size.width.into(),
                        frame_bounds.size.height.into(),
                    ),
                    stroke / 2.,
                );
                let color = frame.stroke.unwrap_or(0x80808080);
                canvas.rim(
                    center,
                    (frame_geometry.radius - stroke / 2.).max(0.),
                    color,
                    stroke,
                );
                for divider in frame_geometry.dividers {
                    canvas.line(&divider, false, stroke, color);
                }
            }
        }
    }
    for layer in &skin.decorations.notification_drawer {
        let slot = match layer.drawer_kind {
            Some(DrawerDecorationKind::HeaderArt) => rect(34., 0., width - 57., 59.),
            Some(DrawerDecorationKind::FooterDecal) => rect(width - 67., height - 47., 58., 36.),
            None => bounds,
        };
        // Preserve the share artwork's legacy decal placement. The shell still clips it.
        canvas.place_layer(layer, slot, bounds, radius)?;
    }

    fonts.draw(
        canvas,
        rect(14., 10., width - 43., 27.),
        NOTIFICATIONS,
        Text::new(10.6, drawer.title_text).bold(),
    );
    fonts.draw(
        canvas,
        rect(width - 27., 10., 15., 27.),
        CLOSE,
        Text::new(14., drawer.icon).centered(),
    );
    let notes = [
        (NOTICE_PIPELINE, CLAUDE, NOTICE_BENCH_LINES, TIME_BENCH),
        (NOTICE_ATLAS, CODEX, NOTICE_ATLAS_LINES, TIME_ATLAS),
    ];
    for (index, (source, title, body, time)) in notes.into_iter().enumerate() {
        let y = 58. + index as f32 * 80.;
        let card = rect(12., y, width - 24., 71.);
        canvas.round(
            rect(card.x(), y + 1.8, card.width(), card.height()),
            drawer.card_radius,
            drawer.shadow,
        );
        canvas.round(card, drawer.card_radius, drawer.card_bg);
        canvas.rim(card, drawer.card_radius, drawer.card_border, 0.65);
        let x = card.x() + 8.;
        let w = card.width() - 16.;
        fonts.draw(
            canvas,
            rect(x, y + 5., w, 12.),
            source,
            Text::new(7.4, drawer.card_source_text),
        );
        fonts.draw(
            canvas,
            rect(x, y + 17., w, 13.),
            title,
            Text::new(9.4, drawer.card_title_text).bold(),
        );
        for (line, text) in body.lines().enumerate() {
            fonts.draw(
                canvas,
                rect(x, y + 32. + line as f32 * 11., w, 11.),
                text,
                Text::new(7.8, drawer.card_body_text),
            );
        }
        fonts.draw(
            canvas,
            rect(x, y + 55., w, 12.),
            time,
            Text::new(7.2, drawer.card_time_text).mono(),
        );
    }

    let switch = rect(14., height - 33., 22., 12.);
    canvas.round(switch, 6., drawer.switch_on_bg);
    canvas.dot(
        switch.right() - 6.,
        switch.y() + 6.,
        4.4,
        drawer.switch_on_knob,
    );
    fonts.draw(
        canvas,
        rect(42., height - 36., 62., 18.),
        NOTIFICATION_SOUND,
        Text::new(8.7, drawer.footer_text).bold(),
    );
    Ok(())
}

fn draw_settings(
    canvas: &mut Canvas,
    fonts: &mut PosterFonts,
    skin: &ResolvedSkin,
    x: f32,
    width: f32,
) -> Result<(), PosterError> {
    let workspace = &skin.palette.workspace;
    let settings = &skin.palette.settings;
    let ext = &skin.settings_ext;
    let nav_width = if skin.has_settings_nav_background() {
        64.
    } else {
        0.
    };
    if nav_width > 0. {
        let nav = rect(x, 0., nav_width, canvas.bounds().height());
        canvas.skin_fill(nav, 0., &skin.fills.settings_nav_bg)?;
        canvas.layers(&skin.decorations.settings_nav, nav, nav, 0.)?;
        canvas.quad(
            rect(nav.right() - 0.65, nav.top(), 0.65, nav.height()),
            workspace.line,
        );
        canvas.round(
            rect(x + 5., 12., nav_width - 10., 18.),
            4.,
            ext.nav_active_bg,
        );
        fonts.draw(
            canvas,
            rect(x + 9., 12., nav_width - 18., 18.),
            CLAUDE,
            Text::new(7.6, ext.nav_active_text).bold(),
        );
    }
    let x = x + nav_width + 13.;
    let width = width - nav_width - 26.;
    let right = x + width;
    let button = rect(right - 80., 12., 80., 23.);
    for layer in &skin.decorations.settings_header {
        canvas.layer(layer, rect(x + 102., 0., width - 188., 40.))?;
    }
    fonts.draw(
        canvas,
        rect(x, 9., 100., 24.),
        CLAUDE,
        Text::new(15., workspace.text).bold(),
    );
    fonts.draw(
        canvas,
        rect(x, 32., width - 88., 15.),
        SETTINGS_SUBTITLE,
        Text::new(8.2, workspace.muted),
    );
    canvas.round(
        rect(button.x(), button.y() + 2., button.width(), button.height()),
        6.,
        ext.primary_shadow,
    );
    canvas.skin_fill(button, 6., &skin.fills.settings_primary)?;
    fonts.draw(
        canvas,
        button,
        ADD_PROVIDER,
        Text::new(8.8, ext.primary_text).bold().centered(),
    );

    let providers = rect(x, 54., width, 114.);
    let legacy_provider_fill = SkinFill::Solid(ext.card_bg);
    let provider_fill = if skin.has_extended_provider_card() {
        &skin.fills.settings_provider_card_bg
    } else {
        &legacy_provider_fill
    };
    canvas.skin_fill(providers, 8., provider_fill)?;
    canvas.layers(&skin.decorations.settings_cards, providers, providers, 8.)?;
    let rows = [
        (
            ANTHROPIC,
            ANTHROPIC_HOST,
            CONTEXT_WINDOW,
            ext.badge_warm_bg,
            ext.badge_warm_text,
        ),
        (
            OPENAI,
            OPENAI_HOST,
            USED_FOR_SONNET,
            ext.badge_cool_bg,
            ext.badge_cool_text,
        ),
        (
            DEEPSEEK,
            DEEPSEEK_HOST,
            USED_FOR_HAIKU,
            ext.badge_cool_bg,
            ext.badge_cool_text,
        ),
    ];
    for (index, (name, host, badge, bg, fg)) in rows.into_iter().enumerate() {
        let y = providers.y() + index as f32 * 38.;
        if index != 0 {
            canvas.quad(rect(x, y, width, 0.65), workspace.line);
        }
        let text_x = x + 9.;
        let advance = fonts.draw(
            canvas,
            rect(text_x, y + 5., 92., 15.),
            name,
            Text::new(9.8, workspace.text).bold(),
        );
        let pill = rect(
            text_x + advance + 6.,
            y + 7.,
            if index == 0 { 40. } else { 58. },
            12.,
        );
        canvas.round(pill, 6., bg);
        fonts.draw(canvas, pill, badge, Text::new(7.2, fg).bold().centered());
        fonts.draw(
            canvas,
            rect(text_x, y + 19., width - 69., 14.),
            host,
            Text::new(7.8, workspace.muted).mono(),
        );
        let edit = rect(right - 43., y + 10., 34., 18.);
        canvas.round(edit, 4.5, ext.secondary_btn_bg);
        canvas.rim(edit, 4.5, ext.secondary_btn_border, 0.7);
        fonts.draw(
            canvas,
            edit,
            EDIT,
            Text::new(7.9, ext.secondary_btn_text).centered(),
        );
    }
    canvas.rim(providers, 8., workspace.line, 0.75);

    fonts.draw(
        canvas,
        rect(x, 176., width, 19.),
        MODEL_ALLOCATION,
        Text::new(9.5, workspace.text).bold(),
    );
    let table = rect(x, 198., width, 83.);
    let radius = ext.table_header_radius.clamp(0., 11.);
    if skin.has_extended_allocation_card() {
        canvas.skin_fill(table, radius, &skin.fills.settings_allocation_card_bg)?;
        canvas.clipped_fill(
            rect(x, table.y(), width, 23.),
            table,
            radius,
            &skin.fills.settings_table_header_bg,
        )?;
    } else {
        canvas.round(table, radius, ext.card_bg);
        canvas.round(rect(x, table.y(), width, 30.), radius, ext.table_header_bg);
        canvas.quad(
            rect(x + 0.75, table.y() + 23., width - 1.5, 9.),
            ext.card_bg,
        );
    }
    let inner = width - 18.;
    let columns = [43., (inner - 83.) * 0.43, (inner - 83.) * 0.57, 40.];
    let mut column_x = x + 9.;
    for (label, column) in [TIER, PROVIDER, MODEL, EFFORT].into_iter().zip(columns) {
        fonts.draw(
            canvas,
            rect(column_x, table.y(), column, 23.),
            label,
            Text::new(8.4, ext.table_header_text).bold(),
        );
        column_x += column;
    }
    for (index, row) in [
        [OPUS, ANTHROPIC, OPUS_MODEL, HIGH],
        [SONNET, OPENAI, SONNET_MODEL, MEDIUM],
    ]
    .into_iter()
    .enumerate()
    {
        let y = table.y() + 23. + index as f32 * 30.;
        canvas.quad(rect(x, y, width, 0.65), workspace.line);
        let mut column_x = x + 9.;
        for (column_index, (label, column)) in row.into_iter().zip(columns).enumerate() {
            if column_index == 0 {
                fonts.draw(
                    canvas,
                    rect(column_x, y, column, 30.),
                    label,
                    Text::new(8.6, workspace.text).bold(),
                );
            } else {
                let field = rect(column_x, y + 6., column - 5., 18.);
                let input_background = if skin.has_extended_settings_popover_backdrop() {
                    skin.opaque_settings_color(settings.input_background)
                } else {
                    settings.input_background
                };
                canvas.round(field, 4., input_background);
                canvas.rim(field, 4., ext.input_border, 0.65);
                fonts.draw(
                    canvas,
                    rect(
                        field.x() + 5.,
                        field.y(),
                        field.width() - 16.,
                        field.height(),
                    ),
                    label,
                    Text::new(8.2, settings.input_text),
                );
                let vx = field.right() - 6.;
                canvas.line(
                    &[[vx - 2., y + 14.], [vx, y + 16.], [vx + 2., y + 14.]],
                    false,
                    0.85,
                    workspace.muted,
                );
            }
            column_x += column;
        }
    }
    canvas.rim(table, radius, workspace.line, 0.75);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{Cursor, Write},
        path::Path,
        time::Instant,
    };

    use matou_native_core::skin_pack::parse_and_validate_skin_pack;
    use serde_json::{Value, json};
    use zip::{ZipWriter, write::SimpleFileOptions};

    use super::*;
    use crate::{
        skin_engine::{resolve_builtin_skin, resolve_custom_skin},
        theme_tokens::AppTheme,
    };

    #[test]
    fn poster_header_prefers_drawer_decal_and_only_reuses_dark_topbar_art() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="16"><rect width="48" height="16" fill="#FF6A55"/></svg>"##;
        let assets = [
            ("assets/topbar.svg", svg.as_slice()),
            ("assets/header.svg", svg.as_slice()),
            ("assets/footer.svg", svg.as_slice()),
        ];
        let mut manifest = json!({
            "name": "Poster header",
            "zones": {"topbar": {"background": "#F3E9DB"}},
            "decorations": {
                "topbar": [{"src": "assets/topbar.svg"}],
                "notification_drawer": [
                    {"kind": "header-art", "src": "assets/header.svg"},
                    {"kind": "footer-decal", "src": "assets/footer.svg"}
                ]
            }
        });
        let selected = |manifest: &Value| {
            let skin = packed_skin("poster-header", manifest.clone(), &assets);
            header_decal(&skin).map(|layer| layer.spec.src.clone())
        };
        assert_eq!(selected(&manifest).as_deref(), Some("assets/footer.svg"));
        manifest["zones"]["topbar"]["background"] = json!("#312422");
        assert_eq!(selected(&manifest).as_deref(), Some("assets/footer.svg"));
        manifest["decorations"]["notification_drawer"]
            .as_array_mut()
            .unwrap()
            .pop();
        assert_eq!(selected(&manifest).as_deref(), Some("assets/topbar.svg"));
        manifest["zones"]["topbar"]["background"] = json!("#F3E9DB");
        assert_eq!(selected(&manifest), None);
    }

    #[test]
    fn renders_full_size_crimson_posters_and_distinct_skin_hues() {
        let start = Instant::now();
        let crimson = crimson_skin();
        let output_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/poster-preview");
        fs::create_dir_all(&output_dir).unwrap();

        for (layout, filename, size) in [
            (
                PosterLayout::Landscape16x9,
                "crimson-16x9.png",
                (1920, 1080),
            ),
            (PosterLayout::Portrait3x4, "crimson-3x4.png", (1200, 1600)),
        ] {
            let timing = Instant::now();
            let bytes = render_skin_poster_png(&crimson, layout).unwrap();
            println!(
                "{filename}: {:.0?}, {} bytes",
                timing.elapsed(),
                bytes.len()
            );
            let image = image::load_from_memory(&bytes).unwrap().into_rgba8();
            assert_eq!(image.dimensions(), size);
            assert!(image.pixels().all(|pixel| pixel.0[3] == 255));
            assert!(image.get_pixel(10, 20).0[0] > image.get_pixel(10, 20).0[2] + 15);
            assert_regions(&image, layout);
            fs::write(output_dir.join(filename), bytes).unwrap();
        }

        let blue = packed_skin(
            "night-orbit",
            json!({
                "name":"夜航 · NIGHT ORBIT",
                "zones":{
                    "sidebar":{"background":{"type":"linear","angle":180,"stops":[
                        ["#274D78",0.0],["#1F385B",0.58],["#10213D",1.0]
                    ]}},
                    "canvas":{"background":"#181E2B"},
                    "terminal":{"background":"#172334"}
                }
            }),
            &[],
        );
        let bytes = render_skin_poster_png(&blue, PosterLayout::Landscape16x9).unwrap();
        let image = image::load_from_memory(&bytes).unwrap().into_rgba8();
        let [red, _, blue, _] = image.get_pixel(10, 20).0;
        assert!(blue > red + 15);
        println!(
            "Fixture resolves and three PNGs render in {:.2?}",
            start.elapsed()
        );
    }

    fn assert_regions(image: &RgbaImage, layout: PosterLayout) {
        let unit = image.width() as f32
            / if layout == PosterLayout::Portrait3x4 {
                720.
            } else {
                1160.
            };
        let regions = if layout == PosterLayout::Portrait3x4 {
            [
                (32., 48., 260., 48.),
                (32., 113., 656., 414.),
                (32., 543., 656., 337.),
                (32., 899., 656., 27.),
            ]
        } else {
            [
                (40., 40., 280., 48.),
                (40., 105., 799., 449.),
                (594., 237., 526., 351.),
                (40., 606., 1080., 27.),
            ]
        };
        for (x, y, w, h) in regions {
            let first = image.get_pixel((x * unit) as u32, (y * unit) as u32);
            let varied = (0..8).any(|row| {
                (0..16).any(|col| {
                    let px = ((x + w * col as f32 / 16.) * unit) as u32;
                    let py = ((y + h * row as f32 / 8.) * unit) as u32;
                    image.get_pixel(px, py).0[..3]
                        .iter()
                        .zip(first.0)
                        .any(|(a, b)| a.abs_diff(b) > 25)
                })
            });
            assert!(varied, "empty poster region at ({x}, {y})");
        }
    }

    #[test]
    fn renders_built_in_light_and_dark_and_straight_bgra_previews() {
        for (theme, layout) in [
            (AppTheme::Light, PosterLayout::Landscape16x9),
            (AppTheme::Dark, PosterLayout::Portrait3x4),
        ] {
            let skin = resolve_builtin_skin(theme, 0);
            let preview = render_skin_poster_preview(&skin, layout).unwrap();
            let (width, height) = layout.dimensions();
            let size = preview.size(0);
            assert_eq!(
                (u32::from(size.width), u32::from(size.height)),
                (width / 2, height / 2)
            );
            let bytes = preview.as_bytes(0).unwrap();
            assert_eq!(bytes.len(), (width * height) as usize);
            assert!(bytes.chunks_exact(4).all(|px| px[3] == 255));
            assert!(bytes.chunks_exact(4).any(|px| px != &bytes[..4]));

            let png = render_skin_poster_png(&skin, layout).unwrap();
            let rgba = image::load_from_memory(&png).unwrap().into_rgba8();
            assert_regions(&rgba, layout);
            let expected = render(&skin, layout, 2).unwrap();
            assert!(
                bytes
                    .chunks_exact(4)
                    .zip(expected.data().chunks_exact(4))
                    .all(|(bgra, rgba)| bgra == [rgba[2], rgba[1], rgba[0], rgba[3]])
            );
        }
    }

    #[test]
    fn built_in_copy_has_no_placeholders_and_all_glyphs_shape() {
        let mut fonts = FONTS
            .get_or_init(|| Mutex::new(PosterFonts::new()))
            .lock()
            .unwrap();
        println!("Poster fonts (UI, terminal, CJK): {:?}", fonts.families);
        for value in ALL_COPY.iter().copied().chain([CRIMSON_TITLE]) {
            let lower = value.to_lowercase();
            for forbidden in ["demo", "示例", "脱敏", "example.com", "lorem"] {
                assert!(!lower.contains(forbidden), "{value}");
            }
            for line in value.lines() {
                for style in [Text::new(13., INK).bold(), Text::new(13., INK).grid()] {
                    let shaped = fonts.shape(line, style, 1.);
                    let run = shaped.layout_runs().next().unwrap();
                    for glyph in run.glyphs {
                        assert_ne!(
                            glyph.glyph_id,
                            0,
                            "missing glyph in {line:?}: {:?}",
                            &run.text[glyph.start..glyph.end]
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn title_truncation_is_grapheme_safe_and_terminal_columns_are_fixed() {
        let mut fonts = FONTS
            .get_or_init(|| Mutex::new(PosterFonts::new()))
            .lock()
            .unwrap();
        let title = "轨道渲染 · e\u{301}".repeat(8);
        let style = Text::new(29., INK).bold();
        let fitted = fonts.fitted(&title, style, 1.66, 340.);
        let run = fitted.layout_runs().next().unwrap();
        let prefix = run.text.strip_suffix(ELLIPSIS).unwrap();
        assert!(
            title
                .grapheme_indices(true)
                .any(|(index, _)| index == prefix.len())
        );
        assert!(run.line_w <= 340.);
        assert_eq!(grid_columns("12 渲染 A"), 9);
        let code = Text::new(10., INK).grid();
        let mixed = fonts.shape("12 渲染 A", code, 2.);
        assert!((line_width(&mixed, code, 2.) - 108.).abs() < 0.01);
        let heading = fonts.shape(CLAUDE, Text::new(15., INK).bold(), 1.);
        let glyph = &heading.layout_runs().next().unwrap().glyphs[0];
        assert!(!fonts.system.db().face(glyph.font_id).unwrap().monospaced);
        let glyph = &mixed.layout_runs().next().unwrap().glyphs[0];
        assert!(fonts.system.db().face(glyph.font_id).unwrap().monospaced);
    }

    fn packed_skin(id: &str, mut manifest: Value, assets: &[(&str, &[u8])]) -> Arc<ResolvedSkin> {
        manifest["schema"] = json!("matou-skin/v2");
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("skin.json", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&serde_json::to_vec(&manifest).unwrap())
            .unwrap();
        for &(path, bytes) in assets {
            zip.start_file(path, SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        let bytes = zip.finish().unwrap().into_inner();
        let pack = parse_and_validate_skin_pack(id, &bytes).unwrap();
        resolve_custom_skin(pack, 1, 1.).unwrap()
    }

    const CRIMSON_TITLE: &str = "赤红二号机 · UNIT-02";

    fn crimson_skin() -> Arc<ResolvedSkin> {
        let armor = fixture_art(rect(0., 0., 300., 392.));
        let peek = fixture_art(rect(66., 24., 193., 133.));
        packed_skin(
            "crimson-02",
            json!({
                "name":CRIMSON_TITLE,
                "palette_summary":["#7C1C19","#F3E9DB","#241B1A","#FAF4E8","#E8B85C"],
                "zones":{
                    "sidebar":{
                        "background":{"type":"linear","angle":180,"stops":[
                            ["#7C1C19",0.0],["#5C110F",0.62],["#470C0B",1.0]
                        ]},
                        "text":"#FDEEE9","muted":"#FDEEE9BC","task_text":"#FDEEE9D9",
                        "task_active_bg":"#1E08088F","task_active_text":"#FFF4EA",
                        "active_rail":{"type":"linear","angle":180,"stops":[
                            ["#F8D575",0.0],["#F0B94B",0.6],["#E29C3B",1.0]
                        ]},
                        "active_rail_width":2.2,"badge_bg":"#EA5040","badge_text":"#FFFFFF",
                        "unread_dot":"#EE4C38","divider":"#F0B94B3D","footer_text":"#FDEEE9CC"
                    },
                    "topbar":{
                        "background":"#F3E9DB","text":"#2B211E","muted":"#76655C",
                        "path_text":"#63534A","active_tab_bg":"#E5D7C4","active_tab_text":"#2B211E",
                        "tab_unread_dot":"#D64536","border":"#2B211E1F"
                    },
                    "canvas":{
                        "background":{"type":"linear","angle":146,"stops":[
                            ["#362424",0.0],["#241B1A",0.58],["#201716",1.0]
                        ]},
                        "split_divider":"#F0B94B26"
                    },
                    "card":{
                        "header_bg":"#312422","header_border_bottom":"#E1A45351",
                        "title_text":"#F4E8DA","title_unread_text":"#F2A15A",
                        "provider_mark":"#EC6347","header_icon":"#DBBCAB",
                        "env_pill_bg":"#E6C465","env_pill_text":"#2C1F13","radius":8.5,
                        "body_bg":"#FAF4E8","border_width":1.2,"border_focused":"#C49556",
                        "border_unread_focused":"#E6B465","shadow_unread":"#BB552E40"
                    },
                    "terminal":{
                        "background":"#FAF4E8","foreground":"#29211E","cursor":"#CF4B35",
                        "ansi":["#40342C","#C8372F","#2B7546","#A56729","#235898","#9B4E67","#23737D","#E4D4C3",
                            "#756659","#E3614D","#57A16F","#D8AA64","#6297CC","#C47F96","#69AEB0","#FAF4E8"]
                    },
                    "history":{"text":"#30241D","quote_bg":"#E7DCD0","quote_border":"#C9A47A"},
                    "settings":{
                        "background":"#F7EEE1","card_bg":"#FDF8F0","text":"#261E1B","muted":"#73645B",
                        "line":"#30231C28","primary_text":"#FFFFFF","primary_shadow":"#88201546",
                        "primary_fill":{"type":"linear","angle":106,"stops":[
                            ["#9C251F",0.0],["#CA3528",0.55],["#AD2F23",1.0]
                        ]},
                        "secondary_btn_bg":"#FFFAF2","secondary_btn_border":"#30231C2C",
                        "secondary_btn_text":"#69584C","table_header_bg":"#571D21","table_header_text":"#F8E8D8",
                        "table_header_radius":7.,"badge_warm_bg":"#EFE0A2","badge_warm_text":"#4A3A0D",
                        "badge_cool_bg":"#DCE8B8","badge_cool_text":"#2B4518",
                        "input_bg":"#FDF8F0","input_border":"#30231C28","input_text":"#45362E"
                    },
                    "notification_drawer":{
                        "background":{"type":"linear","angle":180,"stops":[
                            ["#741914",0.0],["#5F130F",0.52],["#490C0B",1.0]
                        ]},
                        "title_text":"#FFF3E9","card_bg":"#FAF3E8","card_border":"#EEA8814D",
                        "card_radius":6.5,"card_source_text":"#775E50","card_title_text":"#34241D",
                        "card_body_text":"#41302A","card_time_text":"#776351",
                        "switch_on_bg":"#E95030","footer_text":"#FDF0EA","outer_radius":13.,
                        "frame":{"enabled":true,"stroke":"#F26C42B8","stroke_width":1.05,"inset":5.0,
                            "cut_size":10.0,"top_left_accent":true,"header_divider_notch":true,"footer_divider_gap":true}
                    },
                    "footer":{
                        "background":"#271E1F","text":"#D6CAC1","top_line":"#E8B85C30","muted":"#AA9790",
                        "accent":"#F3C865","cache_pill_bg":"#58431B","cache_pill_text":"#F3C865",
                        "cache_pill_border":"#D4A54274","cache_pill_dot":"#F3C865","branch_text":"#E9B66B"
                    }
                },
                "decorations":{
                    "sidebar":[{"src":"assets/armor.png","anchor":"top-right","width":161.,"height":210.,
                        "offset":[5.0,17.0],"opacity":0.54,"fade_bottom":{"start":0.45,"end":1.0},
                        "tint":{"color":"#7F1C19","strength":0.22}}],
                    "topbar":[{"src":"assets/insignia.svg","height":22.,"margin_right":10.}],
                    "notification_drawer":[
                        {"kind":"header-art","src":"assets/sensor.png","width":72.,"height":50.,
                            "offset":[-4.,-1.],"opacity":0.66,"fade_bottom":{"start":0.58,"end":1.0}},
                        {"kind":"footer-decal","src":"assets/slash.svg","height":15.,"opacity":0.88}
                    ]
                }
            }),
            &[
                ("assets/armor.png", &armor),
                ("assets/sensor.png", &peek),
                ("assets/insignia.svg", INSIGNIA.as_bytes()),
                ("assets/slash.svg", SLASH.as_bytes()),
            ],
        )
    }

    fn fixture_art(view: Rect) -> Vec<u8> {
        let tree = resvg::usvg::Tree::from_str(ARMOR, &resvg::usvg::Options::default()).unwrap();
        let mut art = Pixmap::new(view.width() as u32, view.height() as u32).unwrap();
        resvg::render(
            &tree,
            Transform::from_translate(-view.x(), -view.y()),
            &mut art.as_mut(),
        );
        art.encode_png().unwrap()
    }

    // Original mechanical portrait and cut-metal insignia, rendered into the
    // same bitmap and SVG formats accepted by the native pack importer.
    const ARMOR: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="392" viewBox="0 0 300 392">
      <defs>
        <linearGradient id="armor" x1="0" y1="0" x2="1" y2="1">
          <stop stop-color="#FFD4A6"/><stop offset=".32" stop-color="#DE6B49"/>
          <stop offset=".7" stop-color="#9E241C"/><stop offset="1" stop-color="#461014"/>
        </linearGradient>
        <linearGradient id="black" x2="1" y2="1">
          <stop stop-color="#361F25"/><stop offset="1" stop-color="#130F16"/>
        </linearGradient>
        <linearGradient id="metal" x2="1" y2="1">
          <stop stop-color="#FDE7C6"/><stop offset=".65" stop-color="#E89764"/>
          <stop offset="1" stop-color="#965341"/>
        </linearGradient>
      </defs>
      <path d="M7 361L24 269l43-49 49-13 68-2 60 22 39 42 13 115H5Z" fill="url(#black)"/>
      <path d="M13 347l22-82 46-35 45 23-34 66L59 379H5ZM197 236l38-15 47 44 13 89-47-21-28-49Z" fill="url(#armor)" stroke="#E77C54" stroke-width="2"/>
      <path d="M30 271l50-34 26 15-47 34-31 58 17-63ZM241 236l36 36 10 52-20-22-13-36-21-17Z" fill="#FFAB75" opacity=".7"/>
      <path d="M110 219l47-14 38 17 14 41 36 39-32 83H78l-16-77 35-43Z" fill="url(#armor)" stroke="#E18157" stroke-width="2"/>
      <path d="M90 274l31-26 30 31 31-29 29 24 15 43-39-6-35 20-39-19-41 6Z" fill="#8B2521" stroke="#F99464" stroke-width="2"/>
      <path d="M126 283l26 14 28-14-4 19-24 15-23-14Z" fill="url(#metal)"/>
      <path d="M83 329l27-5 22 17-19 15H72Zm98 13 24-18 30 6 4 25h-42Z" fill="#41191C"/>
      <path d="M114 165l64-5 15 67-40 25-45-25Z" fill="url(#black)" stroke="#B45946" stroke-width="2.2"/>
      <path d="M119 202l35 17 29-17-6 22-23 16-27-15Z" fill="#B05242"/>
      <path d="M77 92l16-37 52-24 56 12 31 40-1 43-12 37-32 40-41 9-43-22-20-38Z" fill="url(#armor)" stroke="#FFD0A3" stroke-width="2.5"/>
      <path d="M90 86l23-34 37-14 39 8-12 20-35 6-23 25Z" fill="#F59E73"/>
      <path d="M95 59l17-26 17-9-4 17-21 24Z" fill="url(#metal)"/>
      <path d="M180 43l17-12 16 7 14 26-26-16Z" fill="url(#metal)"/>
      <path d="M147 73l33-9 31 12 17 31-13 49-36 36-32-7-41-31-13-36 18-25Z" fill="url(#black)" stroke="#FEB489" stroke-width="2"/>
      <path d="M112 104l25-17 39-9 37 12 9 18-15 19-38 14-42-5-20-16Z" fill="#DB6843"/>
      <path d="M111 110l29-15 34-7 39 10 5 9-15 5-30-8-33 8-20 9Z" fill="#FFDF9B"/>
      <path d="M124 114l17-8 34-8 34 8" stroke="#FFF6D6" stroke-width="2.5" fill="none"/>
      <path d="M143 143l27 8 32-11-8 23-19 18-24-7-14-18Z" fill="url(#metal)"/>
      <path d="M151 155l20 5 20-8m-36 13 16 5 12-6" stroke="#773C35" stroke-width="2" fill="none"/>
      <path d="M82 121l16 21 8 25 38 29 31 6-27 9-44-22-17-28Z" fill="#A53C31" stroke="#E98766" stroke-width="2"/>
      <path d="M214 132l16-16-8 42-33 42-18 4 26-29Z" fill="#F9A675" opacity=".7"/>
      <path d="M51 281l27-20m-34 31 27-20m160-27 29 26" stroke="#FFDFAD" stroke-width="2" opacity=".8"/>
      <path d="M102 360h88m-83 8h77" stroke="#F49154" stroke-width="2" opacity=".58"/>
      <circle cx="104" cy="173" r="3" fill="#FDDD9D"/><circle cx="215" cy="151" r="3" fill="#FDDD9D"/>
    </svg>"##;

    const INSIGNIA: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="123" height="28" viewBox="0 0 123 28">
      <path d="M10 1h24l8 8v10l-8 8H10L2 19V9Z" fill="#5B1C1C"/>
      <path d="M11 3h22l7 7v8l-7 7H11l-7-7v-8Z" fill="none" stroke="#E9B65C"/>
      <path d="M14 8h8v12h-8Zm2 2v8h4v-8Z" fill="#F8DFC0" fill-rule="evenodd"/>
      <path d="M25 8h8v7h-6v3h6v2h-8v-7h6v-3h-6Z" fill="#F8DFC0"/>
      <path d="M48 25h66l5-5H48Z" fill="#BF523B"/>
      <path d="M115 25h7v-7Z" fill="#EAB65C"/>
      <path d="M49 6v10h7V6m5 10V6l8 10V6m5 0v10m4-10h10m-5 0v10m8-5h4m4-5h7v10h-7Zm12 0h8v5h-8v5h8"
          fill="none" stroke="#954034" stroke-width="1.9"/>
    </svg>"##;

    const SLASH: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="54" height="16" viewBox="0 0 54 16">
      <path d="M0 16 16 0h9L9 16Zm22 0L38 0h7L29 16Z" fill="#D86743"/>
      <path d="M12 16 28 0h7L19 16Zm20 0L48 0h5L37 16Z" fill="#F4BD69"/>
      <path d="M42 16 54 4v10l-2 2Z" fill="#FFF0BC"/>
    </svg>"##;
}
