use std::{
    f32::consts::{PI, TAU},
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    Context, Corners, Point, Render, RenderImage, Task, Window, canvas, point, prelude::*, px,
};

use crate::theme_tokens::AppTheme;

pub const LOGO_STAGE_PX: f32 = 248.0;
pub const ANIMATION_SPEED: f32 = 1.35;
const PERIOD: f32 = 2.8;
const BLINK_PERIOD: f32 = 1.06;
const VIEW_SPAN: f32 = 860.0;
const VIEW_CENTER: Point<f32> = point(506.0, 522.0);
const CENTER: Point<f32> = point(600.0, 548.0);

type Rgb = [f32; 3];
const ORANGE: Rgb = [0.8431, 0.4588, 0.3255];
const GREEN: Rgb = [0.0275, 0.7569, 0.3765];
const BLUE: Rgb = [0.0275, 0.4078, 0.9569];
const CHEVRON: [Point<f32>; 3] = [
    point(241.21, 357.44),
    point(429.0, 473.0),
    point(241.19, 589.61),
];
const CHEVRON_HALF_WIDTH: f32 = 24.0;
const BAR_CENTER: Point<f32> = point(567.0, 596.0);
const BAR_HALF_SIZE: Point<f32> = point(132.0, 14.0);
const OUTSIDE: f32 = 1e5;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Ball {
    center: Point<f32>,
    radius: f32,
}

const ORIGINAL: [Ball; 3] = [
    Ball {
        center: point(542.65, 402.86),
        radius: 59.13,
    },
    Ball {
        center: point(738.59, 553.58),
        radius: 25.51,
    },
    Ball {
        center: point(496.28, 699.67),
        radius: 41.74,
    },
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LogoPose {
    balls: [Ball; 3],
    merge: f32,
    swirl: f32,
    bar_alpha: f32,
}

pub fn sample_pose(elapsed_secs: f32, reduced_motion: bool) -> LogoPose {
    if reduced_motion || elapsed_secs == 0.0 {
        return LogoPose {
            balls: ORIGINAL,
            merge: 0.0,
            swirl: 0.0,
            bar_alpha: 1.0,
        };
    }

    let t = elapsed_secs * ANIMATION_SPEED;
    let raw = (t / PERIOD * TAU).cos();
    let travel = raw.signum() * raw.abs().powf(0.78);
    let near = 1.0 - travel.abs();
    let boost = near.powf(1.4);
    let balls = std::array::from_fn(|i| {
        let ball = ORIGINAL[i];
        let scale = travel
            * if travel < 0.0 {
                [0.84, 0.70, 0.84][i]
            } else {
                1.0
            };
        Ball {
            center: CENTER + (ball.center - CENTER) * scale,
            radius: ball.radius * (1.0 + boost * [0.24, 0.45, 0.28][i]),
        }
    });
    let blink = t.rem_euclid(BLINK_PERIOD) / BLINK_PERIOD;
    let cursor_on = if blink < 0.46 {
        1.0
    } else if blink < 0.54 {
        1.0 - smoothstep(0.46, 0.54, blink)
    } else if blink < 0.92 {
        0.0
    } else {
        smoothstep(0.92, 1.0, blink)
    };
    LogoPose {
        balls,
        merge: 68.0 * smoothstep(0.12, 0.85, near)
            + 22.0 * (near * PI).sin().max(0.0) * smoothstep(0.05, 0.35, near),
        swirl: (1.0 - travel) * 1.15,
        bar_alpha: 0.06 + 0.94 * cursor_on,
    }
}

#[inline]
fn dot(a: Point<f32>, b: Point<f32>) -> f32 {
    a.x * b.x + a.y * b.y
}

#[inline]
fn length(p: Point<f32>) -> f32 {
    dot(p, p).sqrt()
}

#[inline]
fn mix(a: f32, b: f32, t: f32) -> f32 {
    a * (1.0 - t) + b * t
}

#[inline]
fn mix_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    std::array::from_fn(|i| mix(a[i], b[i], t))
}

#[inline]
fn over(pm: &mut Rgb, alpha: &mut f32, src_rgb: Rgb, src_a: f32) {
    if src_a > 0.0 {
        let inv = 1.0 - src_a;
        for (dst, src) in pm.iter_mut().zip(src_rgb) {
            *dst = src * src_a + *dst * inv;
        }
        *alpha = src_a + *alpha * inv;
    }
}

#[inline]
fn smoothstep(start: f32, end: f32, x: f32) -> f32 {
    let u = ((x - start) / (end - start)).clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

// Polynomial smooth union, with the exact union in separated poses.
#[inline]
fn smooth_min(a: f32, b: f32, k: f32) -> f32 {
    if k == 0.0 {
        return a.min(b);
    }
    let h = (0.5 + 0.5 * (b - a) / k).clamp(0.0, 1.0);
    mix(b, a, h) - k * h * (1.0 - h)
}

#[derive(Clone, Copy)]
struct Rect {
    min: Point<f32>,
    max: Point<f32>,
}

impl Rect {
    fn between(a: Point<f32>, b: Point<f32>) -> Self {
        Self {
            min: point(a.x.min(b.x), a.y.min(b.y)),
            max: point(a.x.max(b.x), a.y.max(b.y)),
        }
    }

    fn expand(self, amount: f32) -> Self {
        let pad = point(amount, amount);
        Self {
            min: self.min - pad,
            max: self.max + pad,
        }
    }

    fn contains(self, p: Point<f32>) -> bool {
        self.min.x <= p.x && p.x <= self.max.x && self.min.y <= p.y && p.y <= self.max.y
    }
}

#[derive(Clone, Copy)]
struct Segment {
    start: Point<f32>,
    direction: Point<f32>,
    normal: Point<f32>,
    length: f32,
}

impl Segment {
    fn new(start: Point<f32>, end: Point<f32>) -> Self {
        let delta = end - start;
        let length = length(delta);
        let direction = if length > 0.0 {
            delta / length
        } else {
            point(0.0, 0.0)
        };
        Self {
            start,
            direction,
            normal: point(-direction.y, direction.x),
            length,
        }
    }

    #[inline]
    fn chevron_distance(self, p: Point<f32>) -> f32 {
        let delta = p - self.start;
        let along = dot(delta, self.direction);
        let across = dot(delta, self.normal);
        if along < 0.0 {
            length(point(along, (across.abs() - CHEVRON_HALF_WIDTH).max(0.0)))
        } else {
            let side = length(point((along - self.length).max(0.0), across)) - CHEVRON_HALF_WIDTH;
            side.max(-along)
        }
    }
}

struct BridgeProfile {
    balls: (usize, usize),
    start: f32,
    end: f32,
    half_width: [f32; 17],
    colors: [Rgb; 3],
    stops: [f32; 3],
    gradient_start: Option<Point<f32>>,
}

// Transverse half-widths sampled from the three paths in assets/logo.svg.
// Each table spans its own visible interval between the circle shoulders.
const BRIDGE_PROFILES: [BridgeProfile; 3] = [
    BridgeProfile {
        balls: (0, 1),
        start: 0.2019,
        end: 0.9274,
        half_width: [
            31.16, 22.70, 18.12, 14.78, 12.23, 10.06, 8.58, 7.77, 8.01, 8.51, 9.12, 9.80, 10.71,
            11.64, 12.95, 14.58, 17.97,
        ],
        colors: [ORANGE, [163.0 / 255.0, 154.0 / 255.0, 114.0 / 255.0], GREEN],
        stops: [0.30, 0.51, 0.82],
        gradient_start: None,
    },
    BridgeProfile {
        balls: (1, 2),
        start: 0.0633,
        end: 0.8743,
        half_width: [
            17.92, 14.47, 12.80, 11.58, 10.50, 9.67, 8.88, 8.32, 7.79, 7.54, 7.99, 8.86, 10.02,
            11.50, 13.28, 15.94, 21.38,
        ],
        colors: [GREEN, [17.0 / 255.0, 142.0 / 255.0, 173.0 / 255.0], BLUE],
        stops: [0.18, 0.52, 0.79],
        gradient_start: None,
    },
    BridgeProfile {
        balls: (0, 2),
        start: 0.1660,
        end: 0.8815,
        half_width: [
            31.23, 24.42, 21.24, 18.70, 16.91, 15.25, 13.96, 12.93, 12.50, 12.77, 13.25, 13.81,
            14.60, 15.45, 16.54, 18.03, 21.41,
        ],
        colors: [ORANGE, [162.0 / 255.0, 109.0 / 255.0, 158.0 / 255.0], BLUE],
        stops: [0.745, 0.79, 0.835],
        gradient_start: Some(point(542.65, 423.72)),
    },
];

#[derive(Clone, Copy)]
struct Bridge {
    profile: &'static BridgeProfile,
    segment: Segment,
    width_scale: f32,
    gradient_offset: f32,
    gradient_along: f32,
    gradient_across: f32,
    bounds: Rect,
}

impl Bridge {
    fn new(balls: &[Ball; 3], profile: &'static BridgeProfile) -> Option<Self> {
        let (a, b) = profile.balls;
        let segment = Segment::new(balls[a].center, balls[b].center);
        let from = ORIGINAL[a].center;
        let to = ORIGINAL[b].center;
        let original = Segment::new(from, to);
        let ratio = segment.length / original.length;
        if ratio <= 0.38 {
            return None;
        }

        let width_scale = ratio.clamp(0.45, 1.0).powf(-0.35);
        let max_width = profile.half_width.into_iter().fold(0.0, f32::max) * width_scale;
        let spine = balls[b].center - balls[a].center;
        let bounds = Rect::between(
            segment.start + spine * profile.start,
            segment.start + spine * profile.end,
        )
        .expand(max_width);
        let (gradient_offset, gradient_along, gradient_across) =
            if let Some(start) = profile.gradient_start {
                // The SVG's orange-blue gradient begins below the orange center.
                let axis = to - start;
                let length_squared = dot(axis, axis);
                (
                    dot(from - start, axis) / length_squared,
                    dot(to - from, axis) / length_squared,
                    dot(original.normal, axis) / (length_squared * width_scale),
                )
            } else {
                (0.0, 1.0, 0.0)
            };
        Some(Self {
            profile,
            segment,
            width_scale,
            gradient_offset,
            gradient_along,
            gradient_across,
            bounds,
        })
    }

    #[inline]
    fn distance(self, p: Point<f32>) -> (f32, f32) {
        let delta = p - self.segment.start;
        let h = dot(delta, self.segment.direction) / self.segment.length;
        let profile = self.profile;
        if h < profile.start || h > profile.end {
            return (OUTSIDE, 0.0);
        }
        let sample = (h - profile.start) / (profile.end - profile.start) * 16.0;
        let index = (sample as usize).min(15);
        let width = mix(
            profile.half_width[index],
            profile.half_width[index + 1],
            sample - index as f32,
        ) * self.width_scale;
        let across = dot(delta, self.segment.normal);
        let gradient =
            self.gradient_offset + self.gradient_along * h + self.gradient_across * across;
        (across.abs() - width, gradient)
    }

    #[inline]
    fn color(self, t: f32) -> Rgb {
        let [start, middle, end] = self.profile.stops;
        let [first, center, last] = self.profile.colors;
        if t < middle {
            mix_rgb(
                first,
                center,
                ((t - start) / (middle - start)).clamp(0.0, 1.0),
            )
        } else {
            mix_rgb(
                center,
                last,
                ((t - middle) / (end - middle)).clamp(0.0, 1.0),
            )
        }
    }
}

struct Raster<'a> {
    pose: &'a LogoPose,
    bridges: [Option<Bridge>; 3],
    bridge_bounds: [Option<Rect>; 3],
    ball_bounds: [Rect; 3],
    chevron_bounds: Rect,
    bar_bounds: Rect,
    chevron: [Segment; 2],
    ink: Rgb,
    antialias: f32,
    mergedness: f32,
    color_centers: [Point<f32>; 3],
    gaussian_scale: f32,
}

impl<'a> Raster<'a> {
    fn new(pose: &'a LogoPose, pixel: f32, dark: bool) -> Self {
        let [o, g, b] = pose.balls;
        let bridges = std::array::from_fn(|i| Bridge::new(&pose.balls, &BRIDGE_PROFILES[i]));
        let antialias = pixel * 0.9;
        let ball_pad = antialias + pose.merge * 0.5;
        // Each smooth minimum can extend the union by at most k/4.
        let ball_bounds = pose
            .balls
            .map(|ball| Rect::between(ball.center, ball.center).expand(ball.radius + ball_pad));
        let bridge_bounds =
            bridges.map(|bridge| bridge.map(|bridge| bridge.bounds.expand(antialias)));
        let [top, tip, bottom] = CHEVRON;
        let chevron_bounds =
            Rect::between(top, point(tip.x, bottom.y)).expand(CHEVRON_HALF_WIDTH + antialias);
        let bar_bounds =
            Rect::between(BAR_CENTER - BAR_HALF_SIZE, BAR_CENTER + BAR_HALF_SIZE).expand(antialias);

        let mean_distance = (length(o.center - g.center)
            + length(g.center - b.center)
            + length(b.center - o.center))
            / 3.0;
        let mergedness = smoothstep(210.0, 48.0, mean_distance);
        let center = (o.center + g.center + b.center) / 3.0;
        let (sin, cos) = pose.swirl.sin_cos();
        let offsets = [point(-42.0, -56.0), point(66.0, 4.0), point(-32.0, 58.0)];
        let color_centers = std::array::from_fn(|i| {
            let p = offsets[i];
            // GLSL mat2 is column-major.
            let color_center = center + point(cos * p.x + sin * p.y, -sin * p.x + cos * p.y);
            pose.balls[i].center * (1.0 - mergedness) + color_center * mergedness
        });
        let sigma = mix(52.0, 62.0, mergedness);
        let ink = if dark {
            [0.8627, 0.9020, 0.9569]
        } else {
            [0.0863, 0.1725, 0.2980]
        };
        Self {
            pose,
            bridges,
            bridge_bounds,
            ball_bounds,
            chevron_bounds,
            bar_bounds,
            chevron: [Segment::new(top, tip), Segment::new(bottom, tip)],
            ink,
            antialias,
            mergedness,
            color_centers,
            gaussian_scale: -1.0 / (2.0 * sigma * sigma),
        }
    }

    #[inline]
    fn mask(&self, distance: f32) -> f32 {
        1.0 - smoothstep(-self.antialias, self.antialias, distance)
    }

    #[inline]
    fn bridge_pixel(&self, index: usize, p: Point<f32>) -> Option<(Rgb, f32)> {
        if !self.bridge_bounds[index].is_some_and(|bounds| bounds.contains(p)) {
            return None;
        }
        let bridge = self.bridges[index]?;
        let (distance, along) = bridge.distance(p);
        let coverage = self.mask(distance);
        (coverage > 0.0).then(|| (bridge.color(along), coverage))
    }

    fn pixel(&self, p: Point<f32>) -> [u8; 4] {
        let mask_chevron = if self.chevron_bounds.contains(p) {
            self.mask(
                self.chevron[0]
                    .chevron_distance(p)
                    .min(self.chevron[1].chevron_distance(p)),
            )
        } else {
            0.0
        };
        let mask_bar = if self.bar_bounds.contains(p) {
            let d = point((p.x - BAR_CENTER.x).abs(), (p.y - BAR_CENTER.y).abs()) - BAR_HALF_SIZE;
            self.mask(length(point(d.x.max(0.0), d.y.max(0.0))) + d.x.max(d.y).min(0.0))
        } else {
            0.0
        };
        let mut pm = [0.0; 3];
        let mut alpha = 0.0;
        // Orange–green and green–blue are below the ink.
        for index in 0..2 {
            if let Some((rgb, coverage)) = self.bridge_pixel(index, p) {
                over(&mut pm, &mut alpha, rgb, coverage);
            }
        }
        over(&mut pm, &mut alpha, self.ink, mask_chevron);
        over(
            &mut pm,
            &mut alpha,
            self.ink,
            mask_bar * self.pose.bar_alpha,
        );
        // Orange–blue passes over the ink, with the balls on top.
        if let Some((rgb, coverage)) = self.bridge_pixel(2, p) {
            over(&mut pm, &mut alpha, rgb, coverage);
        }
        if self.ball_bounds.iter().any(|bounds| bounds.contains(p)) {
            let distances = self
                .pose
                .balls
                .map(|ball| length(p - ball.center) - ball.radius);
            let [o, g, b] = distances;
            let og = smooth_min(o, g, self.pose.merge);
            let coverage = self.mask(smooth_min(og, b, self.pose.merge));
            if coverage > 0.0 {
                over(&mut pm, &mut alpha, self.ball_color(p, distances), coverage);
            }
        }
        if alpha <= 0.0 {
            return [0; 4];
        }
        // GPUI expects straight BGRA bytes.
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        [
            byte(pm[2] / alpha),
            byte(pm[1] / alpha),
            byte(pm[0] / alpha),
            byte(alpha),
        ]
    }

    #[inline]
    fn ball_color(&self, p: Point<f32>, distance: [f32; 3]) -> Rgb {
        let [o, g, b] = distance;
        let iso = 1.0 - self.mergedness;
        if iso == 1.0 {
            if b <= -2.0 {
                return BLUE;
            }
            if g <= -2.0 && b >= 8.0 {
                return GREEN;
            }
            if o <= -2.0 && g >= 6.0 && b >= 8.0 {
                return ORANGE;
            }
        }
        let [wo, wg, wb] = std::array::from_fn(|i| {
            let d = p - self.color_centers[i];
            (dot(d, d) * self.gaussian_scale).exp() * [1.15, 0.96, 1.08][i]
        });
        let weight = wo + wg + wb + 1e-5;
        let color: Rgb =
            std::array::from_fn(|i| (ORANGE[i] * wo + GREEN[i] * wg + BLUE[i] * wb) / weight);
        let luma = color[0] * 0.299 + color[1] * 0.587 + color[2] * 0.114;
        let color = mix_rgb([luma; 3], color, 1.0 + self.mergedness * 0.24);
        let color = mix_rgb(color, ORANGE, iso * (1.0 - smoothstep(-2.0, 8.0, o)));
        let color = mix_rgb(color, GREEN, iso * (1.0 - smoothstep(-2.0, 6.0, g)));
        mix_rgb(color, BLUE, iso * (1.0 - smoothstep(-2.0, 8.0, b)))
    }
}

pub fn rasterize_pose_bgra(pose: &LogoPose, width: u32, height: u32, dark: bool) -> Vec<u8> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let pixel = VIEW_SPAN / width.min(height) as f32;
    let origin = VIEW_CENTER - point(width as f32, height as f32) * (pixel * 0.5);
    let raster = Raster::new(pose, pixel, dark);
    let bounds = raster
        .bridge_bounds
        .into_iter()
        .flatten()
        .chain(raster.ball_bounds)
        .chain([raster.chevron_bounds, raster.bar_bounds])
        .collect::<Vec<_>>();
    let mut image = vec![0; width as usize * height as usize * 4];
    for (y, row) in image.chunks_exact_mut(width as usize * 4).enumerate() {
        let py = origin.y + (y as f32 + 0.5) * pixel;
        let mut left = width;
        let mut right = 0;
        for rect in &bounds {
            if py >= rect.min.y && py <= rect.max.y {
                left = left.min(((rect.min.x - origin.x) / pixel).floor() as u32);
                right = right.max(((rect.max.x - origin.x) / pixel).ceil() as u32);
            }
        }
        for x in left..right.min(width) {
            let p = point(origin.x + (x as f32 + 0.5) * pixel, py);
            row[x as usize * 4..][..4].copy_from_slice(&raster.pixel(p));
        }
    }
    image
}

pub fn render_image_for_pose(
    pose: &LogoPose,
    width: u32,
    height: u32,
    dark: bool,
) -> Arc<RenderImage> {
    let bgra = rasterize_pose_bgra(pose, width, height, dark);
    let image = image::RgbaImage::from_raw(width, height, bgra).expect("BGRA frame dimensions");
    Arc::new(RenderImage::new(vec![image::Frame::new(image)]))
}

fn recolor_logo(pixels: &mut [u8], [accent, glyph]: [u32; 2]) {
    let [ar, ag, ab, _] = accent.to_be_bytes();
    let [gr, gg, gb, _] = glyph.to_be_bytes();
    for pixel in pixels.chunks_exact_mut(4).filter(|pixel| pixel[3] > 0) {
        let chroma = pixel[..3].iter().max().unwrap() - pixel[..3].iter().min().unwrap();
        let luma = (u16::from(pixel[0]) + u16::from(pixel[1]) + u16::from(pixel[2])) / 3;
        for (channel, (accent, ink)) in pixel.iter_mut().zip([(ab, gb), (ag, gg), (ar, gr)]) {
            let color = if chroma > 52 { accent } else { ink };
            *channel = (i16::from(color) + (luma as i16 - 128) / 4).clamp(0, 255) as u8;
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct FrameSpec {
    width: u32,
    height: u32,
    theme: AppTheme,
    colors: Option<[u32; 2]>,
}

pub struct StartupLogoLoader {
    theme: AppTheme,
    colors: Option<[u32; 2]>,
    reduced_motion: bool,
    origin: Instant,
    next_frame: Instant,
    requested: Option<FrameSpec>,
    image: Option<(FrameSpec, Arc<RenderImage>)>,
    inflight: Option<Task<()>>,
    active: bool,
}

impl StartupLogoLoader {
    pub fn new(theme: AppTheme, reduced_motion: bool) -> Self {
        let now = Instant::now();
        Self {
            theme,
            colors: None,
            reduced_motion,
            origin: now,
            next_frame: now,
            requested: None,
            image: None,
            inflight: None,
            active: true,
        }
    }

    pub fn with_skin(mut self, skin: &crate::skin_engine::ResolvedSkin) -> Self {
        self.theme = if skin.topbar_is_dark() {
            AppTheme::Dark
        } else {
            AppTheme::Light
        };
        self.colors = skin
            .is_custom
            .then_some([skin.card_states.provider_mark, skin.palette.workspace.text]);
        self
    }

    pub fn set_skin(&mut self, skin: &crate::skin_engine::ResolvedSkin, cx: &mut Context<Self>) {
        let theme = if skin.topbar_is_dark() {
            AppTheme::Dark
        } else {
            AppTheme::Light
        };
        let colors = skin
            .is_custom
            .then_some([skin.card_states.provider_mark, skin.palette.workspace.text]);
        if (self.theme, self.colors) != (theme, colors) {
            self.theme = theme;
            self.colors = colors;
            cx.notify();
        }
    }

    pub fn release_images(&mut self, window: &mut Window, _: &mut Context<Self>) {
        self.active = false;
        self.inflight = None;
        if let Some((_, image)) = self.image.take() {
            let _ = window.drop_image(image);
        }
    }

    fn release_on_drop(cx: &mut Context<Self>) {
        cx.on_release(|this, cx| {
            this.inflight = None;
            if let Some((_, image)) = this.image.take() {
                // The view can be released while its window is borrowed.
                cx.defer(move |cx| cx.drop_image(image, None));
            }
        })
        .detach();
    }

    fn paint(
        &mut self,
        bounds: gpui::Bounds<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scale = window.scale_factor().min(2.0);
        let spec = FrameSpec {
            width: (f32::from(bounds.size.width).min(LOGO_STAGE_PX) * scale).round() as u32,
            height: (f32::from(bounds.size.height).min(LOGO_STAGE_PX) * scale).round() as u32,
            theme: self.theme,
            colors: self.colors,
        };
        if !self.active || spec.width == 0 || spec.height == 0 {
            self.requested = None;
            return;
        }
        self.requested = Some(spec);
        if let Some((_, image)) = &self.image {
            let _ = window.paint_image(bounds, Corners::default(), image.clone(), 0, false);
        }
        if self.inflight.is_some()
            || (self.reduced_motion
                && self
                    .image
                    .as_ref()
                    .is_some_and(|(rendered, _)| *rendered == spec))
        {
            return;
        }

        let executor = cx.background_executor().clone();
        let deadline = self.next_frame;
        let origin = self.origin;
        let reduced_motion = self.reduced_motion;
        let job = executor.spawn({
            let executor = executor.clone();
            async move {
                let wait = deadline.saturating_duration_since(Instant::now());
                if !wait.is_zero() {
                    executor.timer(wait).await;
                }
                let started = Instant::now();
                let pose =
                    sample_pose(started.duration_since(origin).as_secs_f32(), reduced_motion);
                let image = if let Some(colors) = spec.colors {
                    let mut pixels = rasterize_pose_bgra(
                        &pose,
                        spec.width,
                        spec.height,
                        spec.theme == AppTheme::Dark,
                    );
                    recolor_logo(&mut pixels, colors);
                    let image = image::RgbaImage::from_raw(spec.width, spec.height, pixels)
                        .expect("BGRA frame dimensions");
                    Arc::new(RenderImage::new(vec![image::Frame::new(image)]))
                } else {
                    render_image_for_pose(
                        &pose,
                        spec.width,
                        spec.height,
                        spec.theme == AppTheme::Dark,
                    )
                };
                (started, image)
            }
        });
        self.inflight = Some(cx.spawn_in(window, async move |weak, cx| {
            let (started, image) = job.await;
            let _ = cx.update(|window, cx| {
                weak.update(cx, |this, cx| {
                    if let Some(task) = this.inflight.take() {
                        task.detach();
                    }
                    this.next_frame = started + Duration::from_millis(16);
                    if this.requested == Some(spec)
                        && (this.theme, this.colors) == (spec.theme, spec.colors)
                    {
                        if this.image.is_none() {
                            Self::release_on_drop(cx);
                        }
                        if let Some((_, old)) = this.image.replace((spec, image)) {
                            let _ = window.drop_image(old);
                        }
                    }
                    cx.notify();
                })
            });
        }));
    }
}

impl Render for StartupLogoLoader {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let loader = cx.weak_entity();
        canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                let _ = loader.update(cx, |this, cx| this.paint(bounds, window, cx));
            },
        )
        .size(px(LOGO_STAGE_PX))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(t: f32) -> LogoPose {
        sample_pose(t / ANIMATION_SPEED, false)
    }

    fn near(actual: f32, expected: f32) {
        assert!((actual - expected).abs() < 0.002, "{actual} != {expected}");
    }

    fn pixel_at(frame: &[u8], p: Point<f32>) -> [u8; 4] {
        let x = ((p.x - VIEW_CENTER.x) * 496.0 / VIEW_SPAN + 248.0) as usize;
        let y = ((p.y - VIEW_CENTER.y) * 496.0 / VIEW_SPAN + 248.0) as usize;
        frame[(y * 496 + x) * 4..][..4].try_into().unwrap()
    }

    #[test]
    fn pose_matches_original_core_and_opposite_at_approved_speed() {
        assert_eq!(ANIMATION_SPEED, 1.35);
        assert_eq!(sample_pose(0.0, false).balls, ORIGINAL);
        assert_eq!(at(PERIOD).balls, ORIGINAL);
        let core = sample_pose(0.5185185, false);
        for (i, ball) in core.balls.iter().enumerate() {
            near(ball.center.x, CENTER.x);
            near(ball.center.y, CENTER.y);
            near(ball.radius, ORIGINAL[i].radius * [1.24, 1.45, 1.28][i]);
        }
        near(core.merge, 68.0);
        assert!(
            Raster::new(&core, 1.0, false)
                .bridges
                .iter()
                .all(Option::is_none)
        );
        assert_eq!(at(PERIOD * 0.5).merge, 0.0);

        let opposite = at(PERIOD * 0.5);
        for (i, ball) in opposite.balls.iter().enumerate() {
            let expected = CENTER - (ORIGINAL[i].center - CENTER) * [0.84, 0.70, 0.84][i];
            near(ball.center.x, expected.x);
            near(ball.center.y, expected.y);
            near(ball.radius, ORIGINAL[i].radius);
        }
        let [a, tip, b] = CHEVRON;
        let arms = [Segment::new(a, tip), Segment::new(b, tip)];
        for i in 0..=128 {
            for ball in at(PERIOD * i as f32 / 128.0).balls {
                let clearance = arms[0]
                    .chevron_distance(ball.center)
                    .min(arms[1].chevron_distance(ball.center))
                    - ball.radius;
                assert!(
                    clearance > 35.0,
                    "chevron clearance {clearance} at step {i}"
                );
            }
        }
    }

    #[test]
    fn cursor_stays_lit_and_dark_across_the_exact_blink_intervals() {
        let opacity = |phase| at(phase * BLINK_PERIOD).bar_alpha;
        for (phase, expected) in [
            (0.0, 1.0),
            (0.459, 1.0),
            (0.46, 1.0),
            (0.50, 0.53),
            (0.54, 0.06),
            (0.919, 0.06),
            (0.92, 0.06),
            (0.96, 0.53),
            (1.0, 1.0),
        ] {
            near(opacity(phase), expected);
        }
        assert_eq!(sample_pose(17.0, true), sample_pose(0.0, false));
    }

    #[test]
    fn raster_is_straight_bgra_with_theme_ink_and_transparent_background() {
        let pose = sample_pose(0.0, false);
        let light = rasterize_pose_bgra(&pose, 496, 496, false);
        let dark = rasterize_pose_bgra(&pose, 496, 496, true);
        assert_eq!(&light[..4], &[0, 0, 0, 0]);
        assert_eq!(
            pixel_at(&light, ORIGINAL[0].center),
            [0x53, 0x75, 0xd7, 255]
        );
        assert_eq!(
            pixel_at(&light, ORIGINAL[1].center),
            [0x60, 0xc1, 0x07, 255]
        );
        assert_eq!(
            pixel_at(&light, ORIGINAL[2].center),
            [0xf4, 0x68, 0x07, 255]
        );
        assert_eq!(pixel_at(&light, CHEVRON[1]), [0x4c, 0x2c, 0x16, 255]);
        assert_eq!(pixel_at(&dark, CHEVRON[1]), [0xf4, 0xe6, 0xdc, 255]);

        assert!(rasterize_pose_bgra(&pose, 0, 496, false).is_empty());
        assert!(rasterize_pose_bgra(&pose, 496, 0, false).is_empty());
        assert_eq!(
            render_image_for_pose(&pose, 0, 0, false).as_bytes(0),
            Some(&[][..])
        );
    }

    #[test]
    fn bridge_midpoints_remain_opaque_during_pass_through() {
        // On the outward transition, the three midpoints are clear of the
        // balls and any overlapping underline is still fading in.
        let pose = sample_pose(0.75, false);
        let frame = rasterize_pose_bgra(&pose, 496, 496, false);
        let alphas = BRIDGE_PROFILES
            .iter()
            .map(|profile| {
                let (a, b) = profile.balls;
                let midpoint = (pose.balls[a].center + pose.balls[b].center) * 0.5;
                pixel_at(&frame, midpoint)[3]
            })
            .collect::<Vec<_>>();
        assert_eq!(alphas, [255; 3], "orange–green, green–blue, orange–blue");
    }

    #[test]
    fn dimmed_underline_keeps_its_theme_ink() {
        let pose = at(BLINK_PERIOD * 0.69);
        let bare_underline = point(695.0, 595.0);
        for (dark, expected) in [
            (false, [0x4c, 0x2c, 0x16, 15]),
            (true, [0xf4, 0xe6, 0xdc, 15]),
        ] {
            let frame = rasterize_pose_bgra(&pose, 496, 496, dark);
            assert_eq!(pixel_at(&frame, bare_underline), expected, "dark={dark}");
        }
    }

    #[test]
    fn orange_ball_antialiasing_keeps_its_warm_edge() {
        let pose = sample_pose(0.0, false);
        let frame = rasterize_pose_bgra(&pose, 496, 496, false);
        let orange = ORIGINAL[0];
        let edge = orange.center - point(0.0, orange.radius + 1.0);
        let [_, green, red, alpha] = pixel_at(&frame, edge);
        assert!(
            (1..255).contains(&alpha),
            "sample must be on the antialiased edge"
        );
        assert!(
            red > green,
            "orange edge red={red}, green={green}, alpha={alpha}"
        );
    }

    #[test]
    fn bridge_profiles_have_straight_spines_and_finite_shoulders() {
        for profile in &BRIDGE_PROFILES {
            let bridge = Bridge::new(&ORIGINAL, profile).unwrap();
            let segment = bridge.segment;
            let on_spine = |h: f32| segment.start + segment.direction * (h * segment.length);
            for sample in 1..16 {
                let h = mix(profile.start, profile.end, sample as f32 / 16.0);
                let width = profile.half_width[sample];
                near(bridge.distance(on_spine(h)).0, -width);
                for side in [-1.0, 1.0] {
                    let edge = on_spine(h) + segment.normal * (side * width);
                    near(bridge.distance(edge).0, 0.0);
                }
            }
            assert_eq!(bridge.distance(on_spine(0.0)).0, OUTSIDE);
            assert_eq!(bridge.distance(on_spine(1.0)).0, OUTSIDE);
        }
        let core = rasterize_pose_bgra(&at(PERIOD * 0.25), 248, 248, true);
        let offset = (131 * 248 + 151) * 4;
        assert_eq!(core[offset + 3], 255);
        assert!(core[offset..offset + 3].iter().all(|c| *c > 0));
    }

    #[test]
    fn test_window_mounts_paints_and_releases_reduced_motion_image() -> anyhow::Result<()> {
        use gpui::TestAppContext;

        let mut cx = TestAppContext::single();
        let window = cx.add_window(|_, _| StartupLogoLoader::new(AppTheme::Light, true));
        cx.run_until_parked();
        let id = window.update(&mut cx, |loader, window, _| {
            let id = loader.image.as_ref().expect("first static frame").1.id;
            assert!(loader.inflight.is_none());
            window.refresh();
            id
        })?;
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, window, cx| {
            window.draw(cx).clear();
        })?;
        cx.run_until_parked();
        window.update(&mut cx, |loader, window, cx| {
            assert_eq!(loader.image.as_ref().unwrap().1.id, id);
            assert!(loader.inflight.is_none());
            loader.release_images(window, cx);
            assert!(loader.image.is_none());
            assert!(loader.inflight.is_none());
        })?;
        Ok(())
    }

    #[test]
    #[ignore = "exports PNGs and measures rasterization at 2x DPR"]
    fn export_visual_frames() -> anyhow::Result<()> {
        use image::{Rgb, RgbImage};
        let output = std::path::Path::new("/tmp/matou-startup-logo-verify");
        std::fs::create_dir_all(output)?;
        let render_frame = |t, dark| {
            let bg: [u8; 3] = if dark {
                [0x18, 0x1a, 0x1e]
            } else {
                [0xf7, 0xf8, 0xfa]
            };
            let bgra = rasterize_pose_bgra(&at(t), 496, 496, dark);
            let mut png = RgbImage::new(496, 496);
            for (pixel, src) in png.pixels_mut().zip(bgra.chunks_exact(4)) {
                *pixel = Rgb(std::array::from_fn(|i| {
                    let alpha = u32::from(src[3]);
                    let color = u32::from(src[2 - i]);
                    ((color * alpha + u32::from(bg[i]) * (255 - alpha) + 127) / 255) as u8
                }));
            }
            png
        };
        for (name, t, dark) in [
            ("01-static-light", 0.0, false),
            ("02-core-light", PERIOD * 0.25, false),
            ("03-opposite-dark", PERIOD * 0.5, true),
            ("04-blink-off-dark", BLINK_PERIOD * 0.75, true),
        ] {
            let path = output.join(format!("{name}.png"));
            render_frame(t, dark).save(&path)?;
            println!("Wrote {}", path.display());
        }
        let mut sequence = RgbImage::new(496 * 3, 496 * 2);
        for (i, t) in [0.0, 0.35, 0.70, 0.795, 0.75 * ANIMATION_SPEED, 1.4]
            .into_iter()
            .enumerate()
        {
            let frame = render_frame(t, false);
            image::imageops::replace(
                &mut sequence,
                &frame,
                (i % 3) as i64 * 496,
                (i / 3) as i64 * 496,
            );
        }
        let path = output.join("light-sequence.png");
        sequence.save(&path)?;
        println!("Wrote {}", path.display());
        let mut samples = Vec::new();
        for i in 0..240 {
            let pose = sample_pose(i as f32 / 60.0, false);
            let start = Instant::now();
            std::hint::black_box(rasterize_pose_bgra(&pose, 496, 496, i % 2 == 0));
            samples.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        samples.sort_by(f64::total_cmp);
        println!(
            "496 × 496, {} frames: median {:.3} ms, p95 {:.3} ms, max {:.3} ms",
            samples.len(),
            samples[samples.len() / 2],
            samples[samples.len() * 95 / 100],
            samples[samples.len() - 1]
        );
        Ok(())
    }
}
