//! Paint-only skin primitives. Canvas elements never register a hitbox.
use std::{
    cell::RefCell,
    collections::HashMap,
    fmt,
    hash::Hash,
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use gpui::{
    AnyElement, App, Bounds, ContentMask, Corners, Global, ImageId, PathBuilder, Pixels, RenderImage,
    Window, WindowId, canvas, fill as paint_quad_fill, linear_color_stop, linear_gradient, point,
    prelude::*, px, rgba, size,
};
use image::{Frame, RgbaImage, imageops};
use matou_native_core::skin_pack::{
    DecorationAnchor, DecorationFit, DecorationLayerSpec, DecorationTintSpec, DrawerDecorationKind,
    DrawerFrameStyle, ExtendedLayerSpec, ExtendedLayersSpec, FadeBottomSpec, FadeEdgesSpec,
    LayerDimension, MAX_BITMAP_DIMENSION, NotificationDrawerFrameSpec, SkinDecorations, SkinFill,
};
use resvg::usvg;
use tiny_skia::{GradientStop, LinearGradient, Pixmap, Point, SpreadMode, Transform};

const CACHE_BYTES: usize = 64 * 1024 * 1024;
const CACHE_ENTRIES: usize = 256;
const MAX_RASTER_EDGE: f32 = 4096.;
const MAX_RASTER_PIXELS: f32 = 8_388_608.;
const MAX_ADAPTIVE_PIXELS: f64 = 2_097_152.;
const RASTER_BUCKET: f64 = 32.;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkinRenderError {
    pub asset: String,
    pub message: String,
}

impl SkinRenderError {
    fn new(asset: &str, error: impl fmt::Display) -> Self {
        Self {
            asset: asset.into(),
            message: error.to_string(),
        }
    }
}

impl fmt::Display for SkinRenderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.asset, self.message)
    }
}

impl std::error::Error for SkinRenderError {}

#[derive(Debug)]
pub enum DecorationAsset {
    Bitmap(RgbaImage),
    Svg {
        bytes: Vec<u8>,
        tree: Box<usvg::Tree>,
    },
}

impl DecorationAsset {
    fn dimensions(&self) -> [f32; 2] {
        match self {
            Self::Bitmap(image) => [image.width() as f32, image.height() as f32],
            Self::Svg { tree, .. } => [tree.size().width(), tree.size().height()],
        }
    }

    fn decode(path: &str, bytes: Vec<u8>) -> Result<Option<Self>, SkinRenderError> {
        let extension = Path::new(path).extension().and_then(|value| value.to_str());
        let format = match extension.map(str::to_ascii_lowercase).as_deref() {
            Some("svg") => {
                let tree = parse_svg(&bytes).map_err(|error| SkinRenderError::new(path, error))?;
                return Ok(Some(Self::Svg {
                    bytes,
                    tree: Box::new(tree),
                }));
            }
            Some("png") => image::ImageFormat::Png,
            Some("jpg" | "jpeg") => image::ImageFormat::Jpeg,
            Some("webp") => image::ImageFormat::WebP,
            _ => return Ok(None),
        };
        let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_BITMAP_DIMENSION);
        limits.max_image_height = Some(MAX_BITMAP_DIMENSION);
        reader.limits(limits);
        reader
            .decode()
            .map(|image| Some(Self::Bitmap(image.into_rgba8())))
            .map_err(|error| SkinRenderError::new(path, error))
    }
}

#[derive(Clone, Debug)]
pub struct ResolvedDecorationLayer {
    pub spec: DecorationLayerSpec,
    pub asset: Arc<DecorationAsset>,
    pub min_free_width: Option<f32>,
    pub margin_right: f32,
    pub drawer_kind: Option<DrawerDecorationKind>,
    // Unique across skins and revisions, including equal filenames with different bytes.
    raster_id: u64,
    extended: Option<ExtendedLayerSpec>,
    asset_id: u64,
}

impl ResolvedDecorationLayer {
    pub fn extended_spec(&self) -> Option<&ExtendedLayerSpec> {
        self.extended.as_ref()
    }

    pub fn logical_size(&self) -> [f32; 2] {
        self.logical_size_in(self.asset.dimensions())
    }

    pub fn logical_size_in(&self, container: [f32; 2]) -> [f32; 2] {
        let dimension = |relative: Option<LayerDimension>, legacy, container| match relative {
            Some(LayerDimension::Px(px)) => Some(px),
            Some(LayerDimension::Percent(percent)) => Some(container * (percent / 100.)),
            None => legacy,
        };
        let [w, h] = match &self.extended {
            Some(spec) => [
                dimension(spec.width, self.spec.width, container[0]),
                dimension(spec.height, self.spec.height, container[1]),
            ],
            None => [self.spec.width, self.spec.height],
        };
        let [width, height] = self.asset.dimensions();
        let [width, height] = match (w, h) {
            (Some(w), Some(h)) => [w, h],
            (Some(w), None) => [w, w * height / width],
            (None, Some(h)) => [h * width / height, h],
            (None, None) => [width, height],
        };
        let scale = self.spec.scale.unwrap_or(1.);
        [width * scale, height * scale]
    }

    /// Render into the layer's slot. Cover crops to this rectangle before applying the fade.
    pub fn rasterize(&self, logical_size: [f32; 2], scale_factor: f32) -> Option<Arc<RenderImage>> {
        let target = RasterSize::new(logical_size, scale_factor)?;
        let key = RasterKey::Decoration(self.raster_id, target);
        cached_raster(key, || {
            if let Some(spec) = &self.extended {
                let [w, h] = target.pixels.map(|value| value as i32);
                self.render_extended(spec, target, [0, 0, w, h], [0, 0, w, h])
            } else {
                self.render(target.pixels)
            }
        })
    }

    pub(crate) fn rasterize_clipped(
        &self,
        placed: Bounds<Pixels>,
        visible: Bounds<Pixels>,
        dpi: f32,
    ) -> Option<Arc<RenderImage>> {
        let spec = self.extended_spec()?;
        if placed == visible {
            return self.rasterize(bounds_size(placed), dpi);
        }
        let target = RasterSize::new(bounds_size(visible), dpi)?;
        let slot = raster_rect(placed, visible, target);
        let clip = raster_rect(visible, visible, target);
        let key = RasterKey::AdaptiveDecoration(self.raster_id, target, slot, clip);
        cached_raster(key, || self.render_extended(spec, target, slot, clip))
    }

    fn render(&self, [width, height]: [u32; 2]) -> Option<Arc<RenderImage>> {
        let [source_w, source_h] = self.asset.dimensions();
        let sx = width as f32 / source_w;
        let sy = height as f32 / source_h;
        let [sx, sy] = match self.spec.fit.unwrap_or(DecorationFit::Contain) {
            DecorationFit::Contain => [sx.min(sy); 2],
            DecorationFit::Cover => [sx.max(sy); 2],
            DecorationFit::Fill => [sx, sy],
        };
        let x = (width as f32 - source_w * sx) / 2.;
        let y = (height as f32 - source_h * sy) / 2.;
        let mut straight = match self.asset.as_ref() {
            DecorationAsset::Bitmap(bitmap) => {
                // Filter in premultiplied space so hidden RGB cannot bleed at art edges.
                bitmap_slot(bitmap, [width, height], [sx, sy], [x, y])
            }
            DecorationAsset::Svg { tree, .. } => {
                let mut pixmap = Pixmap::new(width, height)?;
                let transform = Transform::from_scale(sx, sy).post_translate(x, y);
                resvg::render(tree, transform, &mut pixmap.as_mut());
                straight_rgba(pixmap)?
            }
        };
        apply_art_effects(
            &mut straight,
            self.spec.fade_bottom,
            self.spec.tint,
            self.spec.opacity.unwrap_or(1.),
        );
        Some(render_image(straight))
    }

    fn stable_bitmap(
        &self,
        spec: &ExtendedLayerSpec,
        fade: FadeEdgesSpec,
    ) -> Option<Arc<RenderImage>> {
        let DecorationAsset::Bitmap(bitmap) = self.asset.as_ref() else {
            return None;
        };
        let key = RasterKey::Source {
            asset: self.asset_id,
            opacity: spec.opacity.unwrap_or(1.).to_bits(),
            tint: spec.tint.map(|tint| (tint.color, tint.strength.to_bits())),
            fade: [fade.top, fade.bottom, fade.left, fade.right]
                .map(|edge| edge.map(|edge| (edge.start.to_bits(), edge.end.to_bits()))),
        };
        cached_raster(key, || {
            let mut rgba = bitmap.clone();
            // GPU interpolation uses straight alpha. Extend neighboring colors
            // into transparent texels to avoid dark or white fringes.
            extend_transparent_edges(&mut rgba);
            apply_extended_effects(
                &mut rgba,
                fade,
                [0, 0, bitmap.width() as i32, bitmap.height() as i32],
                spec,
            );
            Some(render_image(rgba))
        })
    }

    fn render_extended(
        &self,
        spec: &ExtendedLayerSpec,
        target: RasterSize,
        slot: [i32; 4],
        visible: [i32; 4],
    ) -> Option<Arc<RenderImage>> {
        let [x, y, w, h] = slot.map(|value| value as f32);
        let [sx, sy, ox, oy] = fit_art(
            self.asset.dimensions(),
            [w, h],
            spec.fit.unwrap_or(DecorationFit::Contain),
            spec.focal_point.unwrap_or([0.5; 2]),
        );
        let [x, y] = [x + ox, y + oy];
        if sx <= 0. || sy <= 0. || ![sx, sy, x, y].into_iter().all(f32::is_finite) {
            return None;
        }
        let [width, height] = target.pixels;
        let mut rgba = match self.asset.as_ref() {
            DecorationAsset::Bitmap(bitmap) => {
                sample_bitmap(bitmap, [width, height], [sx, sy, x, y])
            }
            DecorationAsset::Svg { tree, .. } => {
                let mut pixmap = Pixmap::new(width, height)?;
                let transform = Transform::from_scale(sx, sy).post_translate(x, y);
                resvg::render(tree, transform, &mut pixmap.as_mut());
                straight_rgba(pixmap)?
            }
        };
        apply_extended_effects(&mut rgba, spec.fade_edges(), visible, spec);
        extend_transparent_edges(&mut rgba);
        Some(render_image(rgba))
    }

    fn paint_extended(
        &self,
        spec: &ExtendedLayerSpec,
        placed: Bounds<Pixels>,
        container: Bounds<Pixels>,
        container_clip: bool,
        corners: Corners<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let visible = if container_clip {
            placed.intersect(&container)
        } else {
            placed
        };
        if bounds_size(visible)
            .into_iter()
            .any(|value| value <= 0. || !value.is_finite())
        {
            return;
        }
        let fit = spec.fit.unwrap_or(DecorationFit::Contain);
        let fade = spec.fade_edges();
        let art = fitted_bounds(
            self.asset.dimensions(),
            placed,
            fit,
            spec.focal_point.unwrap_or([0.5; 2]),
        );
        let can_use_source_fade = fit == DecorationFit::Fill && visible == placed;
        let rounded = corners != Corners::default();
        let native_clip = bounds_size(art).into_iter().all(|value| value.is_finite())
            && (!rounded || (art == container && visible == container));
        if native_clip
            && (fade == FadeEdgesSpec::default() || can_use_source_fade)
            && let Some(image) = self.stable_bitmap(spec, fade)
        {
            window.with_content_mask(Some(ContentMask { bounds: visible }), |window| {
                paint_image(art, corners, image, window, cx);
            });
            return;
        }

        // A rectangular GPU mask cannot clip a displaced or cropped sprite to
        // rounded corners. Render the content into the shell's own sprite so
        // GPUI clips its exact live bounds, including during a resize.
        let draw = if rounded { container } else { visible };
        if let Some(image) =
            self.adaptive_raster(spec, placed, visible, draw, window.scale_factor())
        {
            window.with_content_mask(Some(ContentMask { bounds: visible }), |window| {
                paint_image(draw, corners, image, window, cx);
            });
        }
    }

    fn adaptive_raster(
        &self,
        spec: &ExtendedLayerSpec,
        placed: Bounds<Pixels>,
        visible: Bounds<Pixels>,
        draw: Bounds<Pixels>,
        dpi: f32,
    ) -> Option<Arc<RenderImage>> {
        let target = RasterSize::adaptive(bounds_size(draw), dpi)?;
        let slot = raster_rect(placed, draw, target);
        let clip = raster_rect(visible, draw, target);
        let key = RasterKey::AdaptiveDecoration(self.raster_id, target, slot, clip);
        cached_raster(key, || self.render_extended(spec, target, slot, clip))
    }
}

#[derive(Debug, Default)]
pub struct ResolvedDecorations {
    pub sidebar: Vec<ResolvedDecorationLayer>,
    pub topbar: Vec<ResolvedDecorationLayer>,
    pub settings_header: Vec<ResolvedDecorationLayer>,
    pub notification_drawer: Vec<ResolvedDecorationLayer>,
    pub canvas: Vec<ResolvedDecorationLayer>,
    pub topbar_bg: Vec<ResolvedDecorationLayer>,
    pub settings_bg: Vec<ResolvedDecorationLayer>,
    pub settings_nav: Vec<ResolvedDecorationLayer>,
    pub settings_cards: Vec<ResolvedDecorationLayer>,
    pub card_header: Vec<ResolvedDecorationLayer>,
    pub footer: Vec<ResolvedDecorationLayer>,
    pub drawer_bg: Vec<ResolvedDecorationLayer>,
    pub terminal_bg: Vec<ResolvedDecorationLayer>,
}

impl ResolvedDecorations {
    /// Decode on the caller's background load job before publishing a skin.
    pub(crate) fn resolve(
        specs: SkinDecorations,
        extended: ExtendedLayersSpec,
        assets: HashMap<String, Vec<u8>>,
        scale_factor: f32,
    ) -> Result<Self, SkinRenderError> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let mut decoded = HashMap::new();
        for (path, bytes) in assets {
            if let Some(asset) = DecorationAsset::decode(&path, bytes)? {
                decoded.insert(
                    path,
                    (Arc::new(asset), NEXT_ID.fetch_add(1, Ordering::Relaxed)),
                );
            }
        }
        let layer = |spec: DecorationLayerSpec| {
            let (asset, asset_id) = decoded
                .get(&spec.src)
                .cloned()
                .ok_or_else(|| SkinRenderError::new(&spec.src, "missing decoration asset"))?;
            Ok(ResolvedDecorationLayer {
                spec,
                asset,
                min_free_width: None,
                margin_right: 0.,
                drawer_kind: None,
                raster_id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
                extended: None,
                asset_id,
            })
        };
        let sidebar: Vec<_> = specs
            .sidebar
            .into_iter()
            .map(layer)
            .collect::<Result<_, _>>()?;
        let canvas = specs
            .canvas
            .into_iter()
            .map(layer)
            .collect::<Result<_, _>>()?;
        let mut topbar = Vec::new();
        for decal in specs.topbar {
            let mut resolved = layer(decal_spec(
                decal.src,
                DecorationAnchor::CenterRight,
                decal.height,
                decal.opacity,
            ))?;
            resolved.min_free_width = decal.min_free_width;
            resolved.margin_right = decal.margin_right.unwrap_or(10.);
            topbar.push(resolved);
        }
        let mut settings_header = Vec::new();
        for decal in specs.settings_header {
            let mut resolved = layer(decal_spec(
                decal.src,
                decal.anchor.unwrap_or(DecorationAnchor::CenterRight),
                decal.height,
                decal.opacity,
            ))?;
            resolved.min_free_width = decal.min_free_width;
            resolved.margin_right = decal.margin_right.unwrap_or_default();
            settings_header.push(resolved);
        }
        let mut notification_drawer = Vec::new();
        for decoration in specs.notification_drawer {
            let mut spec = decoration.layer;
            spec.anchor.get_or_insert(match decoration.kind {
                DrawerDecorationKind::HeaderArt => DecorationAnchor::TopRight,
                DrawerDecorationKind::FooterDecal => DecorationAnchor::BottomRight,
            });
            let mut resolved = layer(spec)?;
            resolved.drawer_kind = Some(decoration.kind);
            notification_drawer.push(resolved);
        }

        let resolve_extended = |specs: Vec<ExtendedLayerSpec>| -> Result<Vec<_>, SkinRenderError> {
            specs
                .into_iter()
                .map(|spec| {
                    let mut resolved = layer(DecorationLayerSpec {
                        src: spec.src.clone(),
                        anchor: spec.anchor,
                        width: None,
                        height: None,
                        scale: spec.scale,
                        offset: spec.offset,
                        opacity: spec.opacity,
                        fit: spec.fit,
                        fade_bottom: spec.fade_edges().bottom,
                        tint: spec.tint,
                    })?;
                    resolved.min_free_width = spec.min_free_width;
                    resolved.margin_right = spec.margin_right.unwrap_or_default();
                    let dimensions = resolved.asset.dimensions();
                    if dimensions
                        .iter()
                        .any(|&value| value <= 0. || !value.is_finite())
                    {
                        return Err(SkinRenderError::new(
                            &spec.src,
                            "invalid decoration dimensions",
                        ));
                    }
                    // Prime stable bitmaps on the load job. Viewport-dependent
                    // variants are built only when their real dimensions are known.
                    let fade = spec.fade_edges();
                    if fade == FadeEdgesSpec::default() || spec.fit == Some(DecorationFit::Fill) {
                        resolved.stable_bitmap(&spec, fade);
                    }
                    resolved.extended = Some(spec);
                    Ok(resolved)
                })
                .collect()
        };
        let mut decorations = Self {
            sidebar,
            topbar,
            settings_header,
            notification_drawer,
            canvas,
            topbar_bg: resolve_extended(extended.topbar_bg)?,
            settings_bg: resolve_extended(extended.settings_bg)?,
            settings_nav: resolve_extended(extended.settings_nav)?,
            settings_cards: resolve_extended(extended.settings_cards)?,
            card_header: resolve_extended(extended.card_header)?,
            footer: resolve_extended(extended.footer)?,
            drawer_bg: resolve_extended(extended.drawer_bg)?,
            terminal_bg: resolve_extended(extended.terminal_bg)?,
        };
        // Warm the preferred scale off the UI thread. Later layouts can request another scale.
        for layer in decorations
            .sidebar
            .iter()
            .chain(&decorations.topbar)
            .chain(&decorations.settings_header)
            .chain(&decorations.notification_drawer)
            .chain(&decorations.canvas)
        {
            let dimensions = layer.logical_size();
            if dimensions
                .iter()
                .any(|value| !value.is_finite() || *value <= 0.)
            {
                return Err(SkinRenderError::new(
                    &layer.spec.src,
                    "invalid decoration dimensions",
                ));
            }
            if layer.rasterize(dimensions, scale_factor).is_none() {
                return Err(SkinRenderError::new(
                    &layer.spec.src,
                    "could not rasterize decoration",
                ));
            }
        }
        if extended.sidebar_replace && !extended.sidebar.is_empty() {
            decorations.sidebar.clear();
        }
        if extended.notification_drawer_replace && !decorations.drawer_bg.is_empty() {
            decorations.notification_drawer.clear();
        }
        decorations
            .sidebar
            .extend(resolve_extended(extended.sidebar)?);
        Ok(decorations)
    }
}

fn decal_spec(
    src: String,
    anchor: DecorationAnchor,
    height: Option<f32>,
    opacity: Option<f32>,
) -> DecorationLayerSpec {
    DecorationLayerSpec {
        src,
        anchor: Some(anchor),
        height: Some(height.unwrap_or(22.)),
        opacity,
        width: None,
        scale: None,
        offset: None,
        fit: None,
        fade_bottom: None,
        tint: None,
    }
}

fn parse_svg(bytes: &[u8]) -> Result<usvg::Tree, usvg::Error> {
    let mut options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            // Core accepts only local fragment references. Also disable all image
            // loading in usvg, whose default string resolver can read local files.
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    // Match local element names, including namespace-prefixed text tags.
    let uses_text = std::str::from_utf8(bytes).is_ok_and(|source| {
        source.split('<').skip(1).any(|markup| {
            let name = markup
                .split(|ch: char| ch.is_ascii_whitespace() || matches!(ch, '/' | '>'))
                .next()
                .unwrap_or_default();
            matches!(name.rsplit(':').next(), Some("text" | "tspan"))
        })
    });
    if uses_text {
        options.fontdb = Arc::clone(svg_fonts());
        options.font_family = options
            .fontdb
            .family_name(&usvg::fontdb::Family::SansSerif)
            .into();
    }
    usvg::Tree::from_data(bytes, &options)
}

fn svg_fonts() -> &'static Arc<usvg::fontdb::Database> {
    use usvg::fontdb::{Database, Family, Query};

    static FONTS: OnceLock<Arc<Database>> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut system = Database::new();
        system.load_system_fonts();
        let choose = |candidates: &[&str]| {
            candidates
                .iter()
                .find(|name| {
                    system
                        .query(&Query {
                            families: &[Family::Name(name)],
                            ..Default::default()
                        })
                        .is_some()
                })
                .map(|name| (*name).to_owned())
                .or_else(|| {
                    system
                        .faces()
                        .next()?
                        .families
                        .first()
                        .map(|family| family.0.clone())
                })
                .unwrap_or_else(|| candidates[0].to_owned())
        };
        let sans = choose(&["Arial", "Helvetica", "Segoe UI", "DejaVu Sans"]);
        let mono = choose(&["Menlo", "Consolas", "Courier New", "DejaVu Sans Mono"]);
        let serif = choose(&["Times New Roman", "Times", "Georgia", "DejaVu Serif"]);
        // usvg checks glyph coverage in database order when the chosen font
        // cannot shape a character. Prefer local Simplified Chinese families.
        const CJK: &[&str] = &[
            "PingFang SC",
            "Microsoft YaHei",
            "Noto Sans CJK SC",
            "Heiti SC",
            "SimSun",
        ];
        let mut faces: Vec<_> = system.faces().cloned().collect();
        faces.sort_by_key(|face| {
            CJK.iter()
                .position(|name| face.families.iter().any(|(family, _)| family == name))
                .unwrap_or(CJK.len())
        });
        let mut database = Database::new();
        for face in faces {
            database.push_face_info(face);
        }
        database.set_sans_serif_family(sans);
        database.set_monospace_family(mono);
        database.set_serif_family(serif);
        Arc::new(database)
    })
}

fn straight_rgba(pixmap: Pixmap) -> Option<RgbaImage> {
    let (width, height) = (pixmap.width(), pixmap.height());
    let mut rgba = pixmap.take();
    for pixel in rgba.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        if alpha != 0 && alpha != 255 {
            for channel in &mut pixel[..3] {
                *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    RgbaImage::from_raw(width, height, rgba)
}

fn render_image(mut rgba: RgbaImage) -> Arc<RenderImage> {
    // The GPUI loader swaps red and blue before constructing Frame. The atlas
    // uploads these same bytes to a BGRA texture with straight-alpha blending.
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new([Frame::new(rgba)]))
}

fn bitmap_slot(
    bitmap: &RgbaImage,
    [width, height]: [u32; 2],
    [sx, sy]: [f32; 2],
    [x, y]: [f32; 2],
) -> RgbaImage {
    if bitmap.dimensions() == (width, height) {
        return bitmap.clone();
    }
    // Crop before resampling: a very wide source in a tall cover slot must
    // never allocate a scaled bitmap many times larger than its visible slot.
    let source_x = ((-x) / sx).round().max(0.) as u32;
    let source_y = ((-y) / sy).round().max(0.) as u32;
    let source_x = source_x.min(bitmap.width() - 1);
    let source_y = source_y.min(bitmap.height() - 1);
    let crop_w = ((width as f32 / sx).round() as u32).clamp(1, bitmap.width() - source_x);
    let crop_h = ((height as f32 / sy).round() as u32).clamp(1, bitmap.height() - source_y);
    // Keep 16-bit precision while filtering premultiplied input. Low-alpha
    // edges otherwise lose color precision even before reaching the atlas.
    let premultiplied = image::ImageBuffer::from_fn(crop_w, crop_h, |x, y| {
        let [r, g, b, a] = bitmap
            .get_pixel(source_x + x, source_y + y)
            .0
            .map(u16::from);
        image::Rgba([r * a, g * a, b * a, a * 255])
    });
    let out_w = ((bitmap.width() as f32 * sx).round() as u32).clamp(1, width);
    let out_h = ((bitmap.height() as f32 * sy).round() as u32).clamp(1, height);
    let resized = imageops::resize(&premultiplied, out_w, out_h, imageops::FilterType::Triangle);
    let source = RgbaImage::from_fn(out_w, out_h, |x, y| {
        let [r, g, b, a] = resized.get_pixel(x, y).0.map(u32::from);
        let channel = |value: u32| ((value * 255 + a / 2) / a.max(1)).min(255) as u8;
        image::Rgba([channel(r), channel(g), channel(b), ((a + 127) / 255) as u8])
    });
    if (out_w, out_h) == (width, height) {
        return source;
    }
    let mut slot = RgbaImage::new(width, height);
    imageops::replace(
        &mut slot,
        &source,
        i64::from((width - out_w) / 2),
        i64::from((height - out_h) / 2),
    );
    slot
}

fn apply_art_effects(
    image: &mut RgbaImage,
    fade: Option<FadeBottomSpec>,
    tint: Option<DecorationTintSpec>,
    opacity: f32,
) {
    if fade.is_none() && tint.is_none() && opacity == 1. {
        return;
    }
    let last_row = image.height().saturating_sub(1).max(1) as f32;
    let tint = tint.map(|tint| {
        let [r, g, b, a] = tint.color.to_be_bytes();
        ([r, g, b], tint.strength * f32::from(a) / 255.)
    });
    for (y, row) in image.rows_mut().enumerate() {
        let fade_alpha = fade.map_or(1., |fade| {
            let t = ((y as f32 / last_row - fade.start) / (fade.end - fade.start)).clamp(0., 1.);
            1. - t * t * (3. - 2. * t)
        });
        for pixel in row {
            if let Some((ink, strength)) = tint {
                for (channel, ink) in pixel.0[..3].iter_mut().zip(ink) {
                    *channel = (f32::from(*channel) * (1. - strength) + f32::from(ink) * strength)
                        .round() as u8;
                }
            }
            pixel[3] = (f32::from(pixel[3]) * fade_alpha * opacity).round() as u8;
        }
    }
}

/// Scale and position art inside one slot. Focus aligns each excess axis
/// independently: 0 keeps the leading edge and 1 keeps the trailing edge.
fn fit_art(
    [source_w, source_h]: [f32; 2],
    [w, h]: [f32; 2],
    fit: DecorationFit,
    focus: [f32; 2],
) -> [f32; 4] {
    let (sx, sy) = (w / source_w, h / source_h);
    let ([sx, sy], [fx, fy]) = match fit {
        DecorationFit::Fill => return [sx, sy, 0., 0.],
        DecorationFit::Cover => ([sx.max(sy); 2], focus),
        DecorationFit::Contain => ([sx.min(sy); 2], [0.5; 2]),
    };
    [sx, sy, (w - source_w * sx) * fx, (h - source_h * sy) * fy]
}

fn bounds_size(bounds: Bounds<Pixels>) -> [f32; 2] {
    [bounds.size.width.into(), bounds.size.height.into()]
}

fn fitted_bounds(
    source: [f32; 2],
    slot: Bounds<Pixels>,
    fit: DecorationFit,
    focus: [f32; 2],
) -> Bounds<Pixels> {
    if fit == DecorationFit::Fill {
        return slot;
    }
    let [sx, sy, x, y] = fit_art(source, bounds_size(slot), fit, focus);
    Bounds::new(
        slot.origin + point(px(x), px(y)),
        size(px(source[0] * sx), px(source[1] * sy)),
    )
}

// Quantize partial/offscreen geometry too, so a fractional anchor or clip
// cannot turn an adaptive texture into a cache key per physical pixel.
fn raster_rect(bounds: Bounds<Pixels>, draw: Bounds<Pixels>, target: RasterSize) -> [i32; 4] {
    let [w, h] = target.pixels;
    let [width, height] = bounds_size(draw);
    let axis = |offset: Pixels, length: Pixels, extent: f32, samples: u32| {
        let scale = samples as f64 / f64::from(extent);
        let step = if samples > 64 { 4. } else { 1. };
        let snap = |value: Pixels| {
            let value = f32::from(value);
            if value == extent {
                samples as i32
            } else {
                ((f64::from(value) * scale / step).round() * step) as i32
            }
        };
        let start = snap(offset);
        (start, snap(offset + length).saturating_sub(start).max(1))
    };
    let (x, w) = axis(bounds.origin.x - draw.origin.x, bounds.size.width, width, w);
    let (y, h) = axis(
        bounds.origin.y - draw.origin.y,
        bounds.size.height,
        height,
        h,
    );
    [x, y, w, h]
}

fn sample_bitmap(
    source: &RgbaImage,
    [width, height]: [u32; 2],
    [sx, sy, ox, oy]: [f32; 4],
) -> RgbaImage {
    RgbaImage::from_fn(width, height, |x, y| {
        let x = (x as f32 + 0.5 - ox) / sx - 0.5;
        let y = (y as f32 + 0.5 - oy) / sy - 0.5;
        let (w, h) = (source.width(), source.height());
        if x < -0.5 || y < -0.5 || x >= w as f32 - 0.5 || y >= h as f32 - 0.5 {
            return image::Rgba([0; 4]);
        }
        let (x, y) = (x.clamp(0., (w - 1) as f32), y.clamp(0., (h - 1) as f32));
        let (x0, y0) = (x as u32, y as u32);
        let (fx, fy) = (x.fract(), y.fract());
        let xs = [(x0, 1. - fx), ((x0 + 1).min(w - 1), fx)];
        let ys = [(y0, 1. - fy), ((y0 + 1).min(h - 1), fy)];
        let (mut rgb, mut alpha) = ([0.; 3], 0.);
        for (x, wx) in xs {
            for (y, wy) in ys {
                let [r, g, b, a] = source.get_pixel(x, y).0.map(f32::from);
                let weight = wx * wy * a;
                alpha += weight;
                for (channel, value) in rgb.iter_mut().zip([r, g, b]) {
                    *channel += weight * value;
                }
            }
        }
        let [r, g, b] = rgb.map(|value| (value / alpha.max(f32::MIN_POSITIVE)).round() as u8);
        image::Rgba([r, g, b, alpha.round() as u8])
    })
}

fn apply_extended_effects(
    rgba: &mut RgbaImage,
    fade: FadeEdgesSpec,
    [left, top, width, height]: [i32; 4],
    spec: &ExtendedLayerSpec,
) {
    apply_art_effects(rgba, None, spec.tint, spec.opacity.unwrap_or(1.));
    if fade == FadeEdgesSpec::default()
        && [left, top, width, height] == [0, 0, rgba.width() as i32, rgba.height() as i32]
    {
        return;
    }
    let smooth = |edge: Option<FadeBottomSpec>, position: f32| {
        edge.map_or(1., |edge| {
            let t = ((position - edge.start) / (edge.end - edge.start)).clamp(0., 1.);
            1. - t * t * (3. - 2. * t)
        })
    };
    let edge_alpha = |pixel: i32, start: i32, length: i32, leading, trailing| {
        let offset = pixel.saturating_sub(start);
        if offset < 0 || offset >= length {
            return 0.;
        }
        let position = offset as f32 / (length - 1).max(1) as f32;
        smooth(leading, 1. - position) * smooth(trailing, position)
    };
    let columns: Vec<_> = (0..rgba.width())
        .map(|x| edge_alpha(x as i32, left, width, fade.left, fade.right))
        .collect();
    for (y, row) in rgba.rows_mut().enumerate() {
        let vertical = edge_alpha(y as i32, top, height, fade.top, fade.bottom);
        for (pixel, &horizontal) in row.zip(&columns) {
            pixel[3] = (f32::from(pixel[3]) * horizontal * vertical).round() as u8;
        }
    }
}

fn extend_transparent_edges(rgba: &mut RgbaImage) {
    let (w, h) = rgba.dimensions();
    for y in 0..h {
        for x in 0..w {
            if rgba.get_pixel(x, y)[3] != 0 {
                continue;
            }
            let neighbors = [
                (x.saturating_sub(1), y),
                ((x + 1).min(w - 1), y),
                (x, y.saturating_sub(1)),
                (x, (y + 1).min(h - 1)),
            ];
            if let Some([r, g, b, _]) = neighbors
                .into_iter()
                .map(|(x, y)| rgba.get_pixel(x, y).0)
                .max_by_key(|pixel| pixel[3])
                .filter(|pixel| pixel[3] != 0)
            {
                rgba.put_pixel(x, y, image::Rgba([r, g, b, 0]));
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct RasterSize {
    pixels: [u32; 2],
    dpi_bucket: u16,
}

impl RasterSize {
    fn adaptive(logical: [f32; 2], dpi: f32) -> Option<Self> {
        Self::from_logical(logical, dpi, true)
    }

    fn new(logical: [f32; 2], dpi: f32) -> Option<Self> {
        Self::from_logical(logical, dpi, false)
    }

    fn from_logical(logical: [f32; 2], dpi: f32, adaptive: bool) -> Option<Self> {
        if logical.iter().any(|size| !size.is_finite() || *size <= 0.) {
            return None;
        }
        let dpi = if dpi.is_finite() && dpi > 0. { dpi } else { 1. };
        let [width, height] = logical.map(|value| {
            let pixels = f64::from(value) * f64::from(dpi);
            if adaptive {
                let step = if pixels < 64. { 4. } else { RASTER_BUCKET };
                (pixels / step).ceil() * step
            } else {
                pixels
            }
        });
        let budget = if adaptive {
            MAX_ADAPTIVE_PIXELS
        } else {
            f64::from(MAX_RASTER_PIXELS)
        };
        let shrink = (f64::from(MAX_RASTER_EDGE) / width.max(height))
            .min((budget / (width * height)).sqrt())
            .min(1.);
        Some(Self {
            pixels: [width, height].map(|value| {
                let pixels = value * shrink;
                if adaptive {
                    pixels.floor().max(1.) as u32
                } else {
                    pixels.round().max(1.) as u32
                }
            }),
            dpi_bucket: (dpi * 64.).round() as u16,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum RasterKey {
    Decoration(u64, RasterSize),
    AdaptiveDecoration(u64, RasterSize, [i32; 4], [i32; 4]),
    Source {
        asset: u64,
        opacity: u32,
        tint: Option<(u32, u32)>,
        fade: [Option<(u32, u32)>; 4],
    },
    Fill {
        target: RasterSize,
        angle: u32,
        stops: Vec<(u32, u32)>,
    },
}

struct ImageLru<K> {
    entries: HashMap<K, (u64, Arc<RenderImage>)>,
    clock: u64,
    bytes: usize,
}

impl<K> Default for ImageLru<K> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            clock: 0,
            bytes: 0,
        }
    }
}

impl<K: Clone + Eq + Hash> ImageLru<K> {
    fn get(&mut self, key: &K) -> Option<Arc<RenderImage>> {
        let (age, image) = self.entries.get_mut(key)?;
        self.clock += 1;
        *age = self.clock;
        Some(Arc::clone(image))
    }

    fn insert(&mut self, key: K, image: Arc<RenderImage>) -> Vec<Arc<RenderImage>> {
        self.clock += 1;
        self.bytes += image.as_bytes(0).map_or(0, <[u8]>::len);
        self.entries.insert(key, (self.clock, image));
        let mut removed = Vec::new();
        while self.bytes > CACHE_BYTES || self.entries.len() > CACHE_ENTRIES {
            let Some(key) = self
                .entries
                .iter()
                .min_by_key(|(_, (age, _))| *age)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            let (_, image) = self.entries.remove(&key).unwrap();
            self.bytes -= image.as_bytes(0).map_or(0, <[u8]>::len);
            removed.push(image);
        }
        removed
    }
}

fn cached_raster(
    key: RasterKey,
    render: impl FnOnce() -> Option<Arc<RenderImage>>,
) -> Option<Arc<RenderImage>> {
    static RASTERS: OnceLock<Mutex<ImageLru<RasterKey>>> = OnceLock::new();
    let cache = RASTERS.get_or_init(Mutex::default);
    let lock = || {
        cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    if let Some(image) = lock().get(&key) {
        return Some(image);
    }
    let image = render()?;
    let mut cache = lock();
    if let Some(existing) = cache.get(&key) {
        return Some(existing);
    }
    cache.insert(key, Arc::clone(&image));
    Some(image)
}

#[derive(Default)]
struct AtlasImages(RefCell<HashMap<WindowId, ImageLru<ImageId>>>);
impl Global for AtlasImages {}

fn paint_image(
    bounds: Bounds<Pixels>,
    corners: Corners<Pixels>,
    image: Arc<RenderImage>,
    window: &mut Window,
    cx: &mut App,
) {
    if window
        .paint_image(bounds, corners, image.clone(), 0, false)
        .is_err()
    {
        return;
    }
    if !cx.has_global::<AtlasImages>() {
        cx.set_global(AtlasImages::default());
        cx.on_window_closed(|cx| {
            let open = cx.windows();
            cx.global::<AtlasImages>()
                .0
                .borrow_mut()
                .retain(|id, _| open.iter().any(|window| window.window_id() == *id));
        })
        .detach();
    }
    let id = window.window_handle().window_id();
    let mut windows = cx.global::<AtlasImages>().0.borrow_mut();
    let cache = windows.entry(id).or_default();
    if cache.get(&image.id).is_none() {
        let evicted = cache.insert(image.id, image);
        if !evicted.is_empty() {
            // A scene can retain its sprites until the next frame. Retire only
            // this window's tiles after presentation and invalidate reused views.
            window.on_next_frame(move |window, cx| {
                let windows = cx.global::<AtlasImages>().0.borrow();
                let Some(cache) = windows.get(&id) else {
                    return;
                };
                for image in evicted {
                    if !cache.entries.contains_key(&image.id) {
                        let _ = window.drop_image(image);
                        window.refresh();
                    }
                }
            });
        }
    }
}

/// A fill element occupying its parent's rectangle. GPUI handles the rounded
/// clip for both native gradients and cached raster sprites.
pub fn paint_skin_fill(fill: &SkinFill, radius: f32) -> AnyElement {
    paint_fill(fill, radius, false, RoundedEdges::Both)
}

pub fn paint_adaptive_skin_fill(fill: &SkinFill, radius: f32) -> AnyElement {
    paint_fill(fill, radius, true, RoundedEdges::Both)
}

pub fn paint_card_header_fill(fill: &SkinFill, radius: f32) -> AnyElement {
    paint_fill(fill, radius, false, RoundedEdges::Top)
}

pub fn paint_card_body_fill(fill: &SkinFill, radius: f32) -> AnyElement {
    paint_fill(fill, radius, false, RoundedEdges::Bottom)
}

#[derive(Clone, Copy)]
enum RoundedEdges {
    Both,
    Top,
    Bottom,
}

/// The same clip used by card body fills, decorations and solid terminal quads.
pub fn card_body_corners(bounds: Bounds<Pixels>, radius: Pixels) -> Corners<Pixels> {
    clip_corners(bounds, radius.into(), RoundedEdges::Bottom)
}

fn clip_corners(bounds: Bounds<Pixels>, radius: f32, edges: RoundedEdges) -> Corners<Pixels> {
    let radius = px(radius
        .max(0.)
        .min(f32::from(bounds.size.width.min(bounds.size.height)).max(0.) / 2.));
    let top = if matches!(edges, RoundedEdges::Bottom) {
        px(0.)
    } else {
        radius
    };
    let bottom = if matches!(edges, RoundedEdges::Top) {
        px(0.)
    } else {
        radius
    };
    Corners {
        top_left: top,
        top_right: top,
        bottom_left: bottom,
        bottom_right: bottom,
    }
}

fn paint_fill(fill: &SkinFill, radius: f32, adaptive: bool, edges: RoundedEdges) -> AnyElement {
    let skin_fill = fill.clone();
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let corners = clip_corners(bounds, radius, edges);
            let background = match &skin_fill {
                SkinFill::Solid(color) => rgba(*color).into(),
                SkinFill::LinearGradient { angle_deg, stops } => {
                    if let [(first, start), (second, end)] = stops.as_slice()
                        && start < end
                    {
                        linear_gradient(
                            *angle_deg,
                            linear_color_stop(rgba(*first), *start),
                            linear_color_stop(rgba(*second), *end),
                        )
                    } else {
                        let scale = window.scale_factor();
                        let bounds = snap_bounds(bounds, scale);
                        let logical = [bounds.size.width.into(), bounds.size.height.into()];
                        let target = RasterSize::from_logical(logical, scale, adaptive);
                        if let Some(image) =
                            target.and_then(|target| rasterize_fill(&skin_fill, target))
                        {
                            paint_image(bounds, corners, image, window, cx);
                        }
                        return;
                    }
                }
            };
            window.paint_quad(paint_quad_fill(bounds, background).corner_radii(corners));
        },
    )
    .size_full()
    .into_any_element()
}

/// Raster form for consumers that need pixels, including the poster renderer.
pub fn rasterize_skin_fill(
    fill: &SkinFill,
    logical_size: [f32; 2],
    dpi: f32,
) -> Option<Arc<RenderImage>> {
    rasterize_fill(fill, RasterSize::new(logical_size, dpi)?)
}

fn rasterize_fill(fill: &SkinFill, target: RasterSize) -> Option<Arc<RenderImage>> {
    let (angle_deg, stops) = match fill {
        SkinFill::Solid(color) => (0., vec![(*color, 0.), (*color, 1.)]),
        SkinFill::LinearGradient { angle_deg, stops } => (*angle_deg, stops.clone()),
    };
    let key = RasterKey::Fill {
        target,
        angle: angle_deg.to_bits(),
        stops: stops
            .iter()
            .map(|(color, position)| (*color, position.to_bits()))
            .collect(),
    };
    cached_raster(key, || {
        let [width, height] = target.pixels;
        let mut pixmap = Pixmap::new(width, height)?;
        let (w, h) = (width as f32, height as f32);
        // Match the projection used by the native GPUI 2-stop shader.
        let theta = (angle_deg.rem_euclid(360.) - 90.).to_radians();
        let mut dx = theta.cos() * (w / h).min(1.);
        let mut dy = theta.sin() * (h / w).min(1.);
        let length = dx.hypot(dy);
        let span = if dx.abs() > dy.abs() { w } else { h };
        dx *= span / (2. * length);
        dy *= span / (2. * length);
        let shader = LinearGradient::new(
            Point::from_xy(w / 2. - dx, h / 2. - dy),
            Point::from_xy(w / 2. + dx, h / 2. + dy),
            stops
                .into_iter()
                .map(|(color, pos)| {
                    let [r, g, b, a] = color.to_be_bytes();
                    GradientStop::new(pos, tiny_skia::Color::from_rgba8(r, g, b, a))
                })
                .collect(),
            SpreadMode::Pad,
            Transform::identity(),
        )?;
        let paint = tiny_skia::Paint {
            shader,
            ..Default::default()
        };
        let rect = tiny_skia::Rect::from_xywh(0., 0., w, h)?;
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
        Some(render_image(straight_rgba(pixmap)?))
    })
}

fn snap_bounds(bounds: Bounds<Pixels>, dpi: f32) -> Bounds<Pixels> {
    let snap = |pixel: Pixels| px((f32::from(pixel) * dpi).round() / dpi);
    let origin = point(snap(bounds.origin.x), snap(bounds.origin.y));
    let right = snap(bounds.origin.x + bounds.size.width);
    let bottom = snap(bounds.origin.y + bounds.size.height);
    Bounds::new(origin, size(right - origin.x, bottom - origin.y))
}

fn layer_bounds(layer: &ResolvedDecorationLayer, container: Bounds<Pixels>) -> Bounds<Pixels> {
    use DecorationAnchor::*;
    let [w, h] = layer.logical_size_in(bounds_size(container));
    let [ox, oy] = layer.spec.offset.unwrap_or_default();
    let (x, y) = match layer.spec.anchor.unwrap_or(TopLeft) {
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
    Bounds::new(
        point(
            container.origin.x + (container.size.width - px(w)) * x + px(ox - layer.margin_right),
            container.origin.y + (container.size.height - px(h)) * y + px(oy),
        ),
        size(px(w), px(h)),
    )
}

/// Paints decorations as a zero-hitbox overlay. Place over the skin fill and
/// below interactive content. The optional mask clips art to the container.
pub fn render_decoration_layers(
    layers: &[ResolvedDecorationLayer],
    container_clip: bool,
) -> AnyElement {
    render_layers(layers, container_clip, false, 0., RoundedEdges::Both)
}

/// A paint-only overlay clipped to the shell's exact rounded rectangle.
pub fn render_rounded_decoration_layers(
    layers: &[ResolvedDecorationLayer],
    radius: f32,
) -> AnyElement {
    render_layers(layers, true, false, radius, RoundedEdges::Both)
}

pub fn render_card_header_layers(layers: &[ResolvedDecorationLayer], radius: f32) -> AnyElement {
    render_layers(layers, true, false, radius, RoundedEdges::Top)
}

pub fn render_card_body_layers(layers: &[ResolvedDecorationLayer], radius: f32) -> AnyElement {
    render_layers(layers, true, false, radius, RoundedEdges::Bottom)
}

fn render_layers(
    layers: &[ResolvedDecorationLayer],
    container_clip: bool,
    fit_topbar: bool,
    radius: f32,
    edges: RoundedEdges,
) -> AnyElement {
    let layers = layers.to_vec();
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let corners = clip_corners(bounds, radius, edges);
            let mask = container_clip.then_some(ContentMask { bounds });
            window.with_content_mask(mask, |window| {
                let dpi = window.scale_factor();
                for layer in &layers {
                    let available = f32::from(bounds.size.width);
                    let placed = if fit_topbar {
                        let Some(placed) = topbar_decal_bounds(layer, bounds) else {
                            continue;
                        };
                        placed
                    } else {
                        if layer.min_free_width.is_some_and(|min| {
                            available < min
                                || available
                                    < layer.logical_size_in(bounds_size(bounds))[0]
                                        + layer.margin_right.max(0.)
                        }) {
                            continue;
                        }
                        layer_bounds(layer, bounds)
                    };
                    if let Some(spec) = layer.extended_spec() {
                        if bounds_size(placed)
                            .into_iter()
                            .all(|value| value > 0. && value.is_finite())
                            && f32::from(placed.origin.x).is_finite()
                            && f32::from(placed.origin.y).is_finite()
                        {
                            layer.paint_extended(
                                spec,
                                placed,
                                bounds,
                                container_clip,
                                corners,
                                window,
                                cx,
                            );
                        }
                        continue;
                    }
                    let placed = snap_bounds(placed, dpi);
                    let hits_corner = [
                        (bounds.origin, corners.top_left),
                        (
                            point(bounds.right() - corners.top_right, bounds.top()),
                            corners.top_right,
                        ),
                        (
                            point(bounds.left(), bounds.bottom() - corners.bottom_left),
                            corners.bottom_left,
                        ),
                        (
                            bounds.bottom_right()
                                - point(corners.bottom_right, corners.bottom_right),
                            corners.bottom_right,
                        ),
                    ]
                    .into_iter()
                    .any(|(origin, radius)| {
                        radius > px(0.)
                            && placed.intersects(&Bounds::new(origin, size(radius, radius)))
                    });
                    if hits_corner {
                        let spec = ExtendedLayerSpec {
                            src: layer.spec.src.clone(),
                            fit: layer.spec.fit,
                            fade_bottom: layer.spec.fade_bottom,
                            tint: layer.spec.tint,
                            opacity: layer.spec.opacity,
                            ..Default::default()
                        };
                        layer.paint_extended(&spec, placed, bounds, true, corners, window, cx);
                        continue;
                    }
                    if container_clip && !placed.intersects(&bounds) {
                        continue;
                    }
                    if let Some(image) =
                        layer.rasterize([placed.size.width.into(), placed.size.height.into()], dpi)
                    {
                        paint_image(placed, Corners::default(), image, window, cx);
                    }
                }
            });
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

fn fits_decal(layer: &ResolvedDecorationLayer, free: f32) -> bool {
    free >= layer.min_free_width.unwrap_or(100.) && free > layer.margin_right.max(0.) + 48.
}

fn topbar_decal_bounds(
    layer: &ResolvedDecorationLayer,
    container: Bounds<Pixels>,
) -> Option<Bounds<Pixels>> {
    let free = f32::from(container.size.width);
    if !fits_decal(layer, free) {
        return None;
    }
    let [width, height] = layer.logical_size();
    let margin = layer.margin_right.max(0.);
    let scale = ((free - margin) / width)
        .min(f32::from(container.size.height) / height)
        .min(1.);
    let placed = size(px(width * scale), px(height * scale));
    Some(Bounds::new(
        point(
            container.right() - px(margin) - placed.width,
            container.top() + (container.size.height - placed.height) / 2.,
        ),
        placed,
    ))
}

/// The caller supplies actual free width after tabs, buttons and window controls.
pub fn render_topbar_trailing_decal(
    layers: &[ResolvedDecorationLayer],
    available_width: Pixels,
) -> Option<AnyElement> {
    let free = f32::from(available_width);
    let visible: Vec<_> = layers
        .iter()
        .filter(|layer| fits_decal(layer, free))
        .cloned()
        .collect();
    (!visible.is_empty()).then(|| render_layers(&visible, true, true, 0., RoundedEdges::Both))
}

#[derive(Debug, Default, PartialEq)]
pub struct ChamferFrameGeometry {
    /// Clockwise outline, starting on the top edge after the top-left cut.
    pub outline: Vec<[f32; 2]>,
    pub top_left_accent: Vec<[f32; 2]>,
    pub header_divider_notch: Vec<[f32; 2]>,
    pub footer_divider: Vec<[[f32; 2]; 2]>,
}

pub fn compute_chamfer_frame_geometry(
    width: f32,
    height: f32,
    spec: &NotificationDrawerFrameSpec,
) -> ChamferFrameGeometry {
    chamfer_frame_geometry([0., 0.], width, height, spec, None)
}

pub(crate) fn chamfer_frame_in_shell(
    origin: [f32; 2],
    width: f32,
    height: f32,
    spec: &NotificationDrawerFrameSpec,
    dpi: Option<f32>,
    outer_radius: f32,
) -> ChamferFrameGeometry {
    let geometry = chamfer_frame_geometry(origin, width, height, spec, dpi);
    let radius = outer_radius.clamp(0., width.min(height).max(0.) / 2.);
    let stroke = frame_stroke_width(spec, width, height);
    let margin = stroke * std::f32::consts::FRAC_1_SQRT_2;
    let touches_corner = geometry.outline.iter()
        .chain(&geometry.top_left_accent)
        .chain(&geometry.header_divider_notch)
        .chain(geometry.footer_divider.iter().flatten())
        .any(|&[x, y]| {
            let x = x - origin[0];
            let y = y - origin[1];
            let dx = (radius - x).max(x - (width - radius)).max(0.);
            let dy = (radius - y).max(y - (height - radius)).max(0.);
            dx.hypot(dy) > (radius - margin).max(0.)
        });
    if !touches_corner {
        return geometry;
    }
    // Move the frame inward only when its stroke would cross the shell.
    let mut fitted = spec.clone();
    let inset = radius * (1. - std::f32::consts::FRAC_1_SQRT_2)
        + margin + dpi.map_or(0., |scale| 0.5 / scale);
    fitted.inset = Some(spec.inset.unwrap_or(5.).max(inset));
    chamfer_frame_geometry(origin, width, height, &fitted, dpi)
}

fn frame_stroke_width(spec: &NotificationDrawerFrameSpec, width: f32, height: f32) -> f32 {
    spec.stroke_width
        .unwrap_or(1.25)
        .clamp(0., width.min(height).max(0.) * 0.25)
}

fn frame_edges(
    origin: [f32; 2],
    width: f32,
    height: f32,
    spec: &NotificationDrawerFrameSpec,
    dpi: Option<f32>,
) -> Option<([f32; 4], f32)> {
    if !width.is_finite() || !height.is_finite() || width <= 0. || height <= 0. {
        return None;
    }
    let stroke = frame_stroke_width(spec, width, height);
    if stroke == 0. {
        return None;
    }
    let inset = spec
        .inset
        .unwrap_or(5.)
        .max(stroke / 2.)
        .min(width.min(height) * 0.2);
    let snap = |value| snap_frame_line(value, stroke, dpi);
    let (left, right) = (snap(origin[0] + inset), snap(origin[0] + width - inset));
    let (top, bottom) = (snap(origin[1] + inset), snap(origin[1] + height - inset));
    if right <= left || bottom <= top {
        return None;
    }
    Some(([left, top, right, bottom], stroke))
}

fn snap_frame_line(value: f32, stroke: f32, dpi: Option<f32>) -> f32 {
    dpi.map_or(value, |dpi| {
        // Align one edge of the stroke with a device pixel.
        ((value - stroke / 2.) * dpi).round() / dpi + stroke / 2.
    })
}

fn chamfer_frame_geometry(
    origin: [f32; 2],
    width: f32,
    height: f32,
    spec: &NotificationDrawerFrameSpec,
    dpi: Option<f32>,
) -> ChamferFrameGeometry {
    let mut geometry = ChamferFrameGeometry::default();
    if spec.effective_style() != DrawerFrameStyle::Chamfer {
        return geometry;
    }
    let Some(([left, top, right, bottom], stroke)) = frame_edges(origin, width, height, spec, dpi)
    else {
        return geometry;
    };
    let (w, h) = (right - left, bottom - top);
    let snap = |value| snap_frame_line(value, stroke, dpi);
    let cut = spec
        .cut_size
        .unwrap_or(12.)
        .max(0.)
        .min(width * 0.15)
        .min(height * 0.15)
        .min(w / 2.)
        .min(h / 2.);
    geometry.outline = vec![
        [left + cut, top],
        [right - cut, top],
        [right, top + cut],
        [right, bottom - cut],
        [right - cut, bottom],
        [left + cut, bottom],
        [left, bottom - cut],
        [left, top + cut],
    ];
    if spec.top_left_accent == Some(true) {
        let gap = 5_f32.min(w * 0.06).min(h * 0.06);
        let rise = cut.min(w * 0.18).min(h * 0.18);
        let x = snap(left + gap);
        let y = snap(top + gap);
        geometry.top_left_accent = vec![
            [x, y + rise + 14_f32.min(h * 0.08)],
            [x, y + rise],
            [x + rise, y],
            [x + rise + 24_f32.min(w * 0.12), y],
        ];
    }
    if spec.header_divider_notch == Some(true) {
        let x = snap(left + 14_f32.min(w * 0.12));
        let y = snap(top + 43_f32.min(h * 0.33));
        let notch = snap(y + 5_f32.min(w * 0.07).min(h * 0.06)) - y;
        let flat = 20_f32.min(w * 0.14);
        geometry.header_divider_notch = vec![
            [x, y],
            [x + flat, y],
            [x + flat + notch, y + notch],
            [x + 2. * flat + notch, y + notch],
        ];
    }
    if spec.footer_divider_gap == Some(true) {
        let y = snap(bottom - 12_f32.min(h * 0.12));
        let mid = left + w / 2.;
        let gap = 16_f32.min(w * 0.12);
        let pad = cut + 5_f32.min(w * 0.05);
        if left + pad < mid - gap {
            geometry.footer_divider = vec![
                [[left + pad, y], [mid - gap, y]],
                [[mid + gap, y], [right - pad, y]],
            ];
        }
    }
    geometry
}

#[derive(Debug, PartialEq)]
pub(crate) struct RoundedFrameGeometry {
    pub(crate) bounds: Bounds<Pixels>,
    pub(crate) radius: f32,
    pub(crate) stroke: f32,
    pub(crate) dividers: Vec<[[f32; 2]; 2]>,
}

pub(crate) fn rounded_frame_geometry(
    origin: [f32; 2],
    width: f32,
    height: f32,
    spec: &NotificationDrawerFrameSpec,
    dpi: Option<f32>,
    outer_radius: f32,
) -> Option<RoundedFrameGeometry> {
    let ([left, top, right, bottom], stroke) = frame_edges(origin, width, height, spec, dpi)?;
    let (w, h) = (right - left, bottom - top);
    let outer_radius = outer_radius.clamp(0., width.min(height) / 2.);
    let shell_inset = (left - origin[0])
        .min(top - origin[1])
        .min(origin[0] + width - right)
        .min(origin[1] + height - bottom)
        - stroke / 2.;
    let minimum_radius = (outer_radius - shell_inset).max(0.);
    let radius = spec
        .corner_radius
        .unwrap_or(minimum_radius)
        .max(minimum_radius)
        .min((w.min(h) + stroke) / 2.);
    let bounds = Bounds::new(
        point(px(left - stroke / 2.), px(top - stroke / 2.)),
        size(px(w + stroke), px(h + stroke)),
    );
    let pad = (radius + 5.).min(w * 0.22);
    let snap = |value| snap_frame_line(value, stroke, dpi);
    let mut dividers = Vec::new();
    if spec.header_divider_notch == Some(true) {
        let y = snap(top + 43_f32.min(h * 0.33));
        dividers.push([[left + pad, y], [right - pad, y]]);
    }
    if spec.footer_divider_gap == Some(true) {
        let y = snap(bottom - 12_f32.min(h * 0.12));
        let mid = left + w / 2.;
        let gap = 16_f32.min(w * 0.12);
        dividers.extend([
            [[left + pad, y], [mid - gap, y]],
            [[mid + gap, y], [right - pad, y]],
        ]);
    }
    Some(RoundedFrameGeometry {
        bounds,
        radius,
        stroke,
        dividers,
    })
}

pub fn render_notification_drawer_frame(
    spec: &NotificationDrawerFrameSpec,
    outer_radius: f32,
) -> AnyElement {
    let spec = spec.clone();
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let origin = [bounds.origin.x.into(), bounds.origin.y.into()];
            let [width, height] = bounds_size(bounds);
            let dpi = Some(window.scale_factor());
            let paint_path = |window: &mut Window, points: &[[f32; 2]], close, stroke, color| {
                if let Some(([x, y], rest)) = points.split_first() {
                    let mut path = PathBuilder::stroke(px(stroke));
                    path.move_to(point(px(*x), px(*y)));
                    for [x, y] in rest {
                        path.line_to(point(px(*x), px(*y)));
                    }
                    if close {
                        path.close();
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, color);
                    }
                }
            };
            match spec.effective_style() {
                DrawerFrameStyle::None => {}
                DrawerFrameStyle::Chamfer => {
                    let geometry =
                        chamfer_frame_in_shell(origin, width, height, &spec, dpi, outer_radius);
                    let stroke = frame_stroke_width(&spec, width, height);
                    let color = rgba(spec.stroke.unwrap_or(0xf26c42b8));
                    paint_path(window, &geometry.outline, true, stroke, color);
                    paint_path(window, &geometry.top_left_accent, false, stroke, color);
                    paint_path(window, &geometry.header_divider_notch, false, stroke, color);
                    for line in geometry.footer_divider {
                        paint_path(window, &line, false, stroke, color);
                    }
                }
                DrawerFrameStyle::Rounded => {
                    if let Some(frame) =
                        rounded_frame_geometry(origin, width, height, &spec, dpi, outer_radius)
                    {
                        let color = rgba(spec.stroke.unwrap_or(0x80808080));
                        window.paint_quad(
                            paint_quad_fill(frame.bounds, rgba(0))
                                .corner_radii(px(frame.radius))
                                .border_widths(px(frame.stroke))
                                .border_color(color),
                        );
                        for line in frame.dividers {
                            paint_path(window, &line, false, frame.stroke, color);
                        }
                    }
                }
            }
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_body_rounds_only_the_bottom_and_clamps_to_both_dimensions() {
        for (width, height, expected) in [(60., 30., 13.), (60., 8., 4.), (6., 40., 3.)] {
            let bounds = Bounds::new(point(px(7.), px(11.)), size(px(width), px(height)));
            let body = card_body_corners(bounds, px(13.));
            assert_eq!(
                body,
                Corners {
                    top_left: px(0.),
                    top_right: px(0.),
                    bottom_left: px(expected),
                    bottom_right: px(expected),
                }
            );
            assert_eq!(clip_corners(bounds, 13., RoundedEdges::Bottom), body);
            let header = clip_corners(bounds, 13., RoundedEdges::Top);
            assert_eq!(
                (header.top_left, header.bottom_right),
                (px(expected), px(0.))
            );
            assert_eq!(card_body_corners(bounds, px(0.)), Corners::default());
        }
    }

    const COLOR_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="30" height="20">
        <path d="M0 0H10V20H0Z" fill="#ff0000"/>
        <path d="M10 0H20V20H10Z" fill="#0000ff"/>
        <path d="M20 0H30V20H20Z" fill="#ff4400" fill-opacity="0.5"/>
    </svg>"##;

    fn svg_layer(svg: &str) -> ResolvedDecorationLayer {
        let path = "mark.svg";
        let assets = HashMap::from([(path.into(), svg.as_bytes().to_vec())]);
        let topbar = vec![matou_native_core::skin_pack::TopbarDecalSpec {
            src: path.into(),
            slot: None,
            height: Some(20.),
            opacity: None,
            margin_right: Some(10.),
            min_free_width: Some(140.),
        }];
        let mut decorations = ResolvedDecorations::resolve(
            SkinDecorations {
                topbar,
                ..Default::default()
            },
            ExtendedLayersSpec::default(),
            assets,
            1.,
        )
        .unwrap();
        decorations.topbar.remove(0)
    }

    fn pixel(image: &RenderImage, x: usize, y: usize, width: usize) -> &[u8] {
        &image.as_bytes(0).unwrap()[(y * width + x) * 4..][..4]
    }

    #[test]
    fn full_color_svg_keeps_bgra_channels_and_straight_alpha_at_each_dpi() {
        let layer = svg_layer(COLOR_SVG);
        let at_one = layer.rasterize([30., 20.], 1.).unwrap();
        let at_two = layer.rasterize([30., 20.], 2.).unwrap();
        assert_eq!(at_one.as_bytes(0).unwrap().len(), 30 * 20 * 4);
        assert_eq!(at_two.as_bytes(0).unwrap().len(), 60 * 40 * 4);
        assert_eq!(pixel(&at_two, 8, 20, 60), &[0, 0, 255, 255]);
        assert_eq!(pixel(&at_two, 27, 20, 60), &[255, 0, 0, 255]);
        assert_eq!(pixel(&at_two, 48, 20, 60), &[0, 68, 255, 128]);
        assert!(Arc::ptr_eq(
            &at_two,
            &layer.rasterize([30., 20.], 2.).unwrap()
        ));
    }

    #[test]
    fn svg_decal_renders_local_text_in_its_own_color() {
        let layer = svg_layer(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="140" height="20">
            <path d="M2 17l10 -14h5L7 17Z" fill="#df2000"/>
            <text x="30" y="16" font-family="sans-serif" font-size="16" fill="#43251c">
              <tspan>UNIT-02</tspan>
            </text>
        </svg>"##,
        );
        let image = layer.rasterize([140., 20.], 2.).unwrap();
        assert!((0..40).any(|y| (60..270).any(|x| {
            let px = pixel(&image, x, y, 280);
            px[3] > 200 && px[2].abs_diff(0x43) < 4 && px[1].abs_diff(0x25) < 4
        })));
        assert!((0..40).any(|y| (0..35).any(|x| pixel(&image, x, y, 280) == [0, 32, 223, 255])));
        assert!(render_topbar_trailing_decal(&[layer.clone()], px(139.)).is_none());
        assert!(render_topbar_trailing_decal(&[layer.clone()], px(149.)).is_some());
        assert!(render_topbar_trailing_decal(&[layer], px(150.)).is_some());
    }

    #[test]
    fn topbar_decal_scales_proportionally_inside_the_free_gap() {
        let layer = svg_layer(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="280" height="20">
              <path d="M0 0H280V20H0Z"/>
            </svg>"#,
        );
        let bounds = |width| Bounds::new(point(px(100.), px(16.)), size(px(width), px(32.)));
        assert!(topbar_decal_bounds(&layer, bounds(139.)).is_none());
        let fitted = topbar_decal_bounds(&layer, bounds(250.)).unwrap();
        assert_eq!(fitted.origin.x, px(100.));
        assert_eq!(fitted.right(), px(340.));
        assert_eq!(fitted.center().y, bounds(250.).center().y);
        assert!((f32::from(fitted.size.width / fitted.size.height) - 14.).abs() < 0.001);
        assert_eq!(
            topbar_decal_bounds(&layer, bounds(325.)).unwrap().size,
            size(px(280.), px(20.)),
        );
    }

    #[test]
    fn three_and_eight_stop_gradients_keep_order_and_translucent_midpoint() {
        let fill = SkinFill::LinearGradient {
            angle_deg: 180.,
            stops: vec![(0xff0000ff, 0.), (0x00ff0080, 0.5), (0x0000ffff, 1.)],
        };
        let image = rasterize_skin_fill(&fill, [9., 101.], 1.).unwrap();
        assert!(pixel(&image, 4, 0, 9)[2] > 250);
        assert_eq!(pixel(&image, 4, 50, 9), &[0, 255, 0, 128]);
        assert!(pixel(&image, 4, 100, 9)[0] > 250);
        let fill = SkinFill::LinearGradient {
            angle_deg: 90.,
            stops: (0..=7)
                .map(|i| (0xff | ((i * 32) << 24), i as f32 / 7.))
                .collect(),
        };
        let image = rasterize_skin_fill(&fill, [140., 4.], 1.).unwrap();
        assert!(pixel(&image, 0, 0, 140)[2] < 4);
        assert!((pixel(&image, 80, 0, 140)[2]).abs_diff(128) < 3);
        assert!(pixel(&image, 139, 0, 140)[2] > 220);
    }

    #[test]
    fn bitmap_cover_crops_before_fading_and_preserves_tinted_straight_color() {
        let source = RgbaImage::from_fn(200, 100, |x, _y| {
            image::Rgba(if (50..150).contains(&x) {
                [180, 60, 40, 200]
            } else {
                [0, 0, 255, 255]
            })
        });
        let mut cropped = bitmap_slot(&source, [100, 100], [1., 1.], [-50., 0.]);
        apply_art_effects(
            &mut cropped,
            Some(FadeBottomSpec {
                start: 0.5,
                end: 1.,
            }),
            Some(DecorationTintSpec {
                color: 0x640000ff,
                strength: 0.5,
            }),
            1.,
        );
        assert_eq!(cropped.get_pixel(0, 0).0, [140, 30, 20, 200]);
        assert_eq!(cropped.get_pixel(99, 40).0, [140, 30, 20, 200]);
        assert!(cropped.get_pixel(50, 75)[3].abs_diff(100) <= 5);
        assert_eq!(cropped.get_pixel(50, 99).0, [140, 30, 20, 0]);
        assert_eq!(
            pixel(&render_image(cropped), 0, 0, 100),
            &[20, 30, 140, 200]
        );
    }

    #[test]
    fn chamfer_frame_keeps_45_degree_corners_and_dividers_when_resized() {
        let spec = NotificationDrawerFrameSpec {
            enabled: Some(true),
            cut_size: Some(20.),
            top_left_accent: Some(true),
            header_divider_notch: Some(true),
            footer_divider_gap: Some(true),
            ..Default::default()
        };
        for (width, height, expected) in [
            (280., 400., 20.),
            (280., 950., 20.),
            (100., 120., 15.),
            (280., 70., 10.5),
        ] {
            let geometry = compute_chamfer_frame_geometry(width, height, &spec);
            let assert_leg = |actual: f32, expected: f32| {
                assert!(
                    (actual.abs() - expected).abs() < 0.0001,
                    "{actual} vs {expected}"
                );
            };
            for i in [1, 3, 5, 7] {
                let [x, y] = geometry.outline[i];
                let [next_x, next_y] = geometry.outline[(i + 1) % 8];
                assert_leg(next_x - x, expected);
                assert_leg(next_y - y, expected);
            }
            assert_eq!(geometry.top_left_accent.len(), 4);
            let notch = &geometry.header_divider_notch;
            assert_leg(notch[2][0] - notch[1][0], (notch[2][1] - notch[1][1]).abs());
            assert!(geometry.footer_divider[0][1][0] < geometry.footer_divider[1][0][0]);
        }
        let short = compute_chamfer_frame_geometry(280., 400., &spec);
        let tall = compute_chamfer_frame_geometry(280., 950., &spec);
        assert_eq!(&short.outline[..3], &tall.outline[..3]);
        assert_eq!(short.header_divider_notch, tall.header_divider_notch);
        assert_eq!(
            short.footer_divider[0][0][1] + 550.,
            tall.footer_divider[0][0][1]
        );
        assert!(
            compute_chamfer_frame_geometry(80., 80., &NotificationDrawerFrameSpec::default())
                .outline
                .is_empty()
        );
    }

    fn extended_bitmap(source: RgbaImage, spec: ExtendedLayerSpec) -> ResolvedDecorationLayer {
        use image::ImageEncoder as _;
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(
                source.as_raw(),
                source.width(),
                source.height(),
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
        let path = spec.src.clone();
        ResolvedDecorations::resolve(
            SkinDecorations::default(),
            ExtendedLayersSpec {
                drawer_bg: vec![spec],
                ..Default::default()
            },
            HashMap::from([(path, png)]),
            1.,
        )
        .unwrap()
        .drawer_bg
        .remove(0)
    }

    #[test]
    fn relative_size_and_cover_focus_keep_the_right_or_top_source_edge() {
        let source = RgbaImage::from_fn(240, 120, |x, y| image::Rgba([x as u8, y as u8, 80, 255]));
        let layer = extended_bitmap(
            source,
            ExtendedLayerSpec {
                src: "art.png".into(),
                width: Some(LayerDimension::Percent(100.)),
                height: Some(LayerDimension::Percent(50.)),
                anchor: Some(DecorationAnchor::BottomRight),
                fit: Some(DecorationFit::Cover),
                focal_point: Some([1., 0.]),
                ..Default::default()
            },
        );
        let container = Bounds::new(point(px(20.), px(10.)), size(px(100.), px(140.)));
        let slot = layer_bounds(&layer, container);
        assert_eq!(slot.origin, point(px(20.), px(80.)));
        assert_eq!(slot.size, size(px(100.), px(70.)));
        let image = layer.rasterize([100., 100.], 1.).unwrap();
        assert_eq!(pixel(&image, 99, 0, 100), &[80, 0, 239, 255]);
        assert!(pixel(&image, 0, 0, 100)[2] >= 119);
        let image = layer.rasterize([240., 60.], 1.).unwrap();
        assert_eq!(pixel(&image, 239, 0, 240), &[80, 0, 239, 255]);
        assert_eq!(pixel(&image, 0, 59, 240), &[80, 59, 0, 255]);
    }

    #[test]
    fn four_edge_fade_multiplies_alpha_in_the_clipped_viewport() {
        let source = RgbaImage::from_pixel(180, 120, image::Rgba([200, 80, 40, 255]));
        let edge = Some(FadeBottomSpec {
            start: 0.5,
            end: 1.,
        });
        let layer = extended_bitmap(
            source,
            ExtendedLayerSpec {
                src: "art.png".into(),
                fit: Some(DecorationFit::Cover),
                focal_point: Some([1., 0.]),
                fade: Some(FadeEdgesSpec {
                    top: edge,
                    bottom: edge,
                    left: edge,
                    right: edge,
                }),
                fade_bottom: Some(FadeBottomSpec {
                    start: 0.,
                    end: 0.1,
                }),
                ..Default::default()
            },
        );
        let spec = layer.extended_spec().unwrap();
        let viewport = Bounds::new(point(px(10.), px(9.)), size(px(97.), px(98.)));
        let placed = Bounds::new(point(px(-15.), px(-30.)), size(px(150.), px(190.)));
        let at_one = layer
            .adaptive_raster(spec, placed, viewport, viewport, 1.)
            .unwrap();
        let [w, h] = RasterSize::adaptive(bounds_size(viewport), 1.)
            .unwrap()
            .pixels
            .map(|v| v as usize);
        for (x, y) in [(w / 2, 0), (0, h / 2), (w - 1, h / 2), (w / 2, h - 1)] {
            assert_eq!(pixel(&at_one, x, y, w)[3], 0);
        }
        assert_eq!(pixel(&at_one, w / 2, h / 2, w), &[40, 80, 200, 255]);
        let corner = pixel(&at_one, w / 4, h / 4, w);
        assert_eq!(&corner[..3], &[40, 80, 200]);
        assert!(corner[3].abs_diff(64) <= 3, "{corner:?}");
    }

    #[test]
    fn plain_bitmap_paint_reuses_a_source_texture_and_adaptive_layout_reuses_buckets() {
        let source = RgbaImage::from_fn(24, 16, |x, _| {
            image::Rgba(if x < 12 { [180, 90, 40, 255] } else { [0; 4] })
        });
        let layer = extended_bitmap(
            source,
            ExtendedLayerSpec {
                src: "art.png".into(),
                fit: Some(DecorationFit::Cover),
                opacity: Some(0.5),
                ..Default::default()
            },
        );
        let spec = layer.extended_spec().unwrap();
        let bitmap = layer.stable_bitmap(spec, FadeEdgesSpec::default()).unwrap();
        assert_eq!(bitmap.as_bytes(0).unwrap().len(), 24 * 16 * 4);
        assert_eq!(pixel(&bitmap, 11, 8, 24), &[40, 90, 180, 128]);
        assert_eq!(pixel(&bitmap, 12, 8, 24), &[40, 90, 180, 0]);
        assert!(Arc::ptr_eq(
            &bitmap,
            &layer.stable_bitmap(spec, FadeEdgesSpec::default()).unwrap()
        ));

        let adaptive = |width, dpi| {
            let viewport = Bounds::new(point(px(0.), px(0.)), size(px(width), px(100.)));
            layer
                .adaptive_raster(spec, viewport, viewport, viewport, dpi)
                .unwrap()
        };
        let first = adaptive(97., 1.);
        for width in 98..=128 {
            assert!(Arc::ptr_eq(&first, &adaptive(width as f32, 1.)));
        }
        assert!(!Arc::ptr_eq(&first, &adaptive(129., 1.)));
        assert!(!Arc::ptr_eq(&first, &adaptive(97., 2.)));

        let [w, h] = RasterSize::adaptive([8192., 8192.], 2.).unwrap().pixels;
        assert!(f64::from(w) * f64::from(h) <= MAX_ADAPTIVE_PIXELS);
    }

    #[test]
    fn adaptive_svg_and_gradient_reuse_buckets_without_painting_outside_the_layer() {
        let src = "art.svg";
        let layer = ResolvedDecorations::resolve(
            SkinDecorations::default(),
            ExtendedLayersSpec {
                drawer_bg: vec![ExtendedLayerSpec {
                    src: src.into(),
                    fit: Some(DecorationFit::Fill),
                    ..Default::default()
                }],
                ..Default::default()
            },
            HashMap::from([(src.into(), COLOR_SVG.as_bytes().to_vec())]),
            1.,
        )
        .unwrap()
        .drawer_bg
        .remove(0);
        let spec = layer.extended_spec().unwrap();
        let shell = Bounds::new(point(px(0.), px(0.)), size(px(100.), px(100.)));
        let inner = Bounds::new(point(px(20.), px(10.)), size(px(72.), px(68.)));
        let image = layer
            .adaptive_raster(spec, inner, inner, shell, 1.)
            .unwrap();
        let target = RasterSize::adaptive(bounds_size(shell), 1.).unwrap();
        let [w, _] = target.pixels.map(|v| v as usize);
        assert_eq!(pixel(&image, 0, 0, w)[3], 0);
        assert_eq!(pixel(&image, 26, 11, w)[3], 0);
        assert_eq!(pixel(&image, 26, 30, w), &[0, 0, 255, 255]);
        assert_eq!(pixel(&image, 126, 60, w)[3], 0);
        assert!(Arc::ptr_eq(
            &image,
            &layer
                .adaptive_raster(spec, inner, inner, shell, 1.)
                .unwrap()
        ));

        let fill = SkinFill::LinearGradient {
            angle_deg: 180.,
            stops: vec![(0xf00000ff, 0.), (0x00aa00ff, 0.5), (0x0000f0ff, 1.)],
        };
        let gradient = rasterize_fill(&fill, target).unwrap();
        let resized = RasterSize::adaptive([104., 105.], 1.).unwrap();
        assert!(Arc::ptr_eq(
            &gradient,
            &rasterize_fill(&fill, resized).unwrap()
        ));
    }

    #[test]
    fn rounded_frame_keeps_its_inset_radius_and_device_aligned_strokes() {
        let spec = NotificationDrawerFrameSpec {
            style: Some(DrawerFrameStyle::Rounded),
            stroke_width: Some(1.),
            inset: Some(5.),
            corner_radius: Some(9.),
            top_left_accent: Some(true),
            header_divider_notch: Some(true),
            footer_divider_gap: Some(true),
            ..Default::default()
        };
        for height in [150., 600.] {
            let frame =
                rounded_frame_geometry([13., 15.], 220., height, &spec, Some(2.), 12.).unwrap();
            assert_eq!(frame.bounds.origin, point(px(17.5), px(19.5)));
            assert_eq!(frame.bounds.size, size(px(211.), px(height - 9.)));
            assert_eq!(frame.stroke, 1.);
            assert_eq!(frame.radius, 9.);
            assert_eq!(frame.dividers.len(), 3);
        }
        assert!(
            compute_chamfer_frame_geometry(220., 300., &spec)
                .outline
                .is_empty()
        );
        let mut narrow = spec;
        narrow.corner_radius = Some(1000.);
        assert_eq!(
            rounded_frame_geometry([0.; 2], 10., 300., &narrow, None, 12.)
                .unwrap()
                .radius,
            3.5
        );
        assert!(rounded_frame_geometry([0.; 2], 0., 300., &narrow, None, 12.).is_none());
    }

    #[test]
    fn chamfer_stays_inside_a_large_outer_corner_without_moving_an_existing_safe_frame() {
        let spec = NotificationDrawerFrameSpec {
            enabled: Some(true),
            inset: Some(2.),
            cut_size: Some(11.),
            stroke_width: Some(1.),
            top_left_accent: Some(true),
            header_divider_notch: Some(true),
            footer_divider_gap: Some(true),
            ..Default::default()
        };
        let legacy = chamfer_frame_geometry([0.; 2], 280., 540., &spec, Some(2.));
        assert_eq!(
            legacy,
            chamfer_frame_in_shell([0.; 2], 280., 540., &spec, Some(2.), 13.)
        );
        let large = chamfer_frame_in_shell([0.; 2], 280., 540., &spec, Some(2.), 72.);
        assert!(large.outline[0][1] > legacy.outline[0][1]);
        assert_eq!(large.outline[0][0] - large.outline[0][1], 11.);
    }

    #[test]
    fn raster_cache_evicts_least_recently_used_sized_variant() {
        let mut cache = ImageLru {
            entries: HashMap::new(),
            clock: 0,
            bytes: 0,
        };
        let image = render_image(RgbaImage::new(1, 1));
        for index in 0..CACHE_ENTRIES {
            cache.insert(index, Arc::clone(&image));
        }
        assert!(cache.get(&0).is_some());
        assert_eq!(cache.insert(CACHE_ENTRIES, image).len(), 1);
        assert!(cache.get(&0).is_some());
        assert!(cache.get(&1).is_none());
        assert_eq!(cache.bytes, CACHE_ENTRIES * 4);
    }
}
