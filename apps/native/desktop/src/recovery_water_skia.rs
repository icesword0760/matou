//! Offscreen rasterizer for the recovery canvas. Frame timing belongs to the view.
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use gpui::RenderImage;
use matou_native_terminal::Theme;
use serde_json::Value;
use tiny_skia::{
    Color, FillRule, GradientStop, LinearGradient, Mask, Paint, Path, PathBuilder, Pixmap,
    PixmapPaint, Point, RadialGradient, Rect, Shader, SpreadMode, Stroke, Transform,
};

use crate::theme_tokens::{self, RecoveryWaterPalette};

fn number(value: &Value) -> f64 {
    value.as_f64().expect("numeric Fluid operand")
}

fn rgb(packed: u32) -> [f64; 3] {
    [(packed >> 16) & 255, (packed >> 8) & 255, packed & 255].map(|c| f64::from(c) / 255.)
}

fn fluid_color(value: &Value, tint: Option<[f64; 3]>, opacity: f64) -> Color {
    let mut channels = value
        .as_str()
        .expect("Fluid RGBA style")
        .trim_start_matches("rgba(")
        .trim_end_matches(')')
        .split(',')
        .map(|channel| channel.parse::<f64>().expect("Fluid RGBA channel"));
    let [r, g, b, alpha] = std::array::from_fn(|_| channels.next().unwrap());
    let [r, g, b] = [r, g, b].map(|c| c / 255.);
    // Match the CoreGraphics tint: shift the skin's hue by the source luminance.
    let luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let [r, g, b] = tint.map_or([r, g, b], |tint| {
        tint.map(|channel| (channel + (luminance - 0.5) * 0.8).clamp(0., 1.))
    });
    Color::from_rgba(r as f32, g as f32, b as f32, (alpha * opacity) as f32).unwrap()
}

fn path(commands: &Value) -> Option<Path> {
    let mut path = PathBuilder::new();
    for command in commands.as_array().expect("Fluid path") {
        let n = |index: usize| number(&command[index]) as f32;
        match command[0].as_str().unwrap() {
            "M" => path.move_to(n(1), n(2)),
            "L" => path.line_to(n(1), n(2)),
            "C" => path.cubic_to(n(1), n(2), n(3), n(4), n(5), n(6)),
            // Fluid's bubbles are full circles, including when partly outside the canvas.
            "A" => path.push_circle(n(1), n(2), n(3)),
            "Z" => path.close(),
            _ => unreachable!("unknown Fluid path command"),
        }
    }
    path.finish()
}

#[derive(Clone, Copy)]
enum GradientAxis {
    Horizontal,
    Vertical,
}

fn paint(
    style: &Value,
    tint: Option<[f64; 3]>,
    opacity: f64,
) -> (Paint<'static>, Option<GradientAxis>) {
    let (shader, axis) = if let Some(points) = style["points"].as_array() {
        let point =
            |i: usize| Point::from_xy(number(&points[i]) as f32, number(&points[i + 1]) as f32);
        let (start, end) = (point(0), point(2));
        let axis = if start.y == end.y {
            Some(GradientAxis::Horizontal)
        } else if start.x == end.x {
            Some(GradientAxis::Vertical)
        } else {
            None
        };
        let stops = style["stops"]
            .as_array()
            .expect("Fluid gradient stops")
            .iter()
            .map(|stop| {
                GradientStop::new(
                    number(&stop[0]) as f32,
                    fluid_color(&stop[1], tint, opacity),
                )
            })
            .collect::<Vec<_>>();
        let shader = LinearGradient::new(start, end, stops, SpreadMode::Pad, Transform::identity())
            .expect("Fluid linear gradient");
        (shader, axis)
    } else {
        (Shader::SolidColor(fluid_color(style, tint, opacity)), None)
    };
    (
        Paint {
            shader,
            ..Paint::default()
        },
        axis,
    )
}

pub fn draw_fluid_with_tint(frame: &Value, tint_rgb: Option<u32>) -> Result<Arc<RenderImage>> {
    let (width, height, dpr) = (
        number(&frame["width"]),
        number(&frame["height"]),
        number(&frame["dpr"]),
    );
    ensure!(
        width > 0. && height > 0. && dpr > 0.,
        "nonzero recovery canvas"
    );
    let mut pixmap = canvas(width, height, dpr).context("Allocate recovery canvas")?;
    let scale = Transform::from_scale(dpr as f32, dpr as f32);
    let tint = tint_rgb.map(rgb);
    let mut clip = None::<Mask>;
    for op in frame["ops"].as_array().expect("Fluid operations") {
        let kind = op["op"].as_str().unwrap();
        if kind == "clip" {
            if let Some(path) = path(&op["path"]) {
                if let Some(mask) = clip.as_mut() {
                    mask.intersect_path(&path, FillRule::Winding, true, scale);
                } else {
                    let mut mask = Mask::new(pixmap.width(), pixmap.height())
                        .context("Allocate recovery clip")?;
                    mask.fill_path(&path, FillRule::Winding, true, scale);
                    clip = Some(mask);
                }
            }
            continue;
        }
        let blur = op["blur"].as_f64().unwrap_or_default() as f32;
        if blur > 0. {
            // The surface rim and subsequent highlights are outside the underwater clip.
            clip = None;
        }
        let opacity = number(&op["alpha"]);
        if opacity == 0. {
            continue;
        }
        let (paint, axis) = paint(&op["style"], tint, opacity);
        match kind {
            "fill" | "rect" => {
                let path = if kind == "rect" {
                    let r = |i: usize| number(&op["rect"][i]) as f32;
                    Rect::from_xywh(r(0), r(1), r(2), r(3)).map(PathBuilder::from_rect)
                } else {
                    path(&op["path"])
                };
                if let Some(path) = path {
                    if let Some(axis) = axis {
                        fill_axis_gradient(&mut pixmap, &path, &paint, axis, scale, clip.as_ref())?;
                    } else {
                        pixmap.fill_path(&path, &paint, FillRule::Winding, scale, clip.as_ref());
                    }
                }
            }
            "stroke" => {
                if let Some(path) = path(&op["path"]) {
                    let stroke = Stroke {
                        width: number(&op["width"]) as f32,
                        miter_limit: 10.,
                        ..Stroke::default()
                    };
                    if blur > 0. && !op["shadow"].is_null() {
                        draw_shadow(
                            &mut pixmap,
                            &path,
                            &stroke,
                            dpr as f32,
                            blur,
                            fluid_color(&op["shadow"], tint, opacity),
                        );
                    }
                    pixmap.stroke_path(&path, &paint, &stroke, scale, clip.as_ref());
                }
            }
            _ => unreachable!("unknown Fluid operation"),
        }
    }
    Ok(render_image(pixmap))
}

/// The water fill and sheen repeat their gradient horizontally or vertically.
/// Shade one device-pixel-wide strip and reuse it with tiny-skia's path coverage.
fn fill_axis_gradient(
    pixmap: &mut Pixmap,
    path: &Path,
    paint: &Paint<'_>,
    axis: GradientAxis,
    scale: Transform,
    clip: Option<&Mask>,
) -> Result<()> {
    let (width, height) = (pixmap.width(), pixmap.height());
    let (ramp_width, ramp_height, x_step, y_step) = match axis {
        GradientAxis::Horizontal => (width, 1, 1, 0),
        GradientAxis::Vertical => (1, height, 0, 1),
    };
    let mut ramp = Pixmap::new(ramp_width, ramp_height).context("Allocate recovery gradient")?;
    let ramp_rect = Rect::from_xywh(
        0.,
        0.,
        ramp_width as f32 / scale.sx,
        ramp_height as f32 / scale.sy,
    )
    .expect("nonzero recovery gradient");
    // The ramp is sampled at device-pixel centers with full edge coverage.
    let mut ramp_paint = paint.clone();
    ramp_paint.anti_alias = false;
    ramp.fill_rect(ramp_rect, &ramp_paint, scale, None);

    let mut shape = Mask::new(width, height).context("Allocate recovery gradient coverage")?;
    shape.fill_path(path, FillRule::Winding, true, scale);
    if let Some(clip) = clip {
        for (coverage, clip) in shape.data_mut().iter_mut().zip(clip.data()) {
            *coverage = mul_alpha(*coverage, *clip);
        }
    }
    let ramp = ramp.data().as_chunks::<4>().0;
    let width = width as usize;
    let rows = pixmap
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .chunks_exact_mut(width);
    for (y, (row, shape)) in rows.zip(shape.data().chunks_exact(width)).enumerate() {
        let ramp = &ramp[y * y_step..];
        for (x, (pixel, &coverage)) in row.iter_mut().zip(shape).enumerate() {
            if coverage == 0 {
                continue;
            }
            let color = ramp[x * x_step];
            if color[3] == 0 {
                continue;
            }
            if pixel[3] == 0 {
                *pixel = if coverage == 255 {
                    color
                } else {
                    color.map(|byte| mul_alpha(byte, coverage))
                };
            } else {
                let remaining = 255 - mul_alpha(color[3], coverage);
                for (dst, src) in pixel.iter_mut().zip(color) {
                    *dst = mul_alpha(src, coverage) + mul_alpha(*dst, remaining);
                }
            }
        }
    }
    Ok(())
}

#[inline]
fn mul_alpha(color: u8, alpha: u8) -> u8 {
    let product = u16::from(color) * u16::from(alpha) + 128;
    ((product + (product >> 8)) >> 8) as u8
}

/// Two separable boxes approximate the source Gaussian (sigma = blur / 2 in
/// device pixels). Restrict the work to the stroke bounds plus kernel support.
fn draw_shadow(
    pixmap: &mut Pixmap,
    path: &Path,
    stroke: &Stroke,
    dpr: f32,
    blur: f32,
    color: Color,
) {
    if color.alpha() == 0. {
        return;
    }
    let radius = (blur * 0.5).floor() as usize;
    let radii = [radius, radius + 1];
    let pad = radii.iter().sum::<usize>() as f32;
    let margin = stroke.width * dpr * stroke.miter_limit * 0.5 + pad + 1.;
    let bounds = path.bounds();
    // Keep the kernel support outside the canvas so offscreen strokes still glow inward.
    let left = (bounds.left() * dpr - margin).floor().max(-pad) as i32;
    let top = (bounds.top() * dpr - margin).floor().max(-pad) as i32;
    let right = (bounds.right() * dpr + margin)
        .ceil()
        .min(pixmap.width() as f32 + pad) as i32;
    let bottom = (bounds.bottom() * dpr + margin)
        .ceil()
        .min(pixmap.height() as f32 + pad) as i32;
    if right <= left || bottom <= top {
        return;
    }
    let (width, height) = ((right - left) as u32, (bottom - top) as u32);
    let Some(mut layer) = Pixmap::new(width, height) else {
        return;
    };
    let transform = Transform::from_row(dpr, 0., 0., dpr, -left as f32, -top as f32);
    let white = Paint {
        shader: Shader::SolidColor(Color::WHITE),
        ..Paint::default()
    };
    layer.stroke_path(path, &white, stroke, transform, None);
    let mut mask = Mask::from_pixmap(layer.as_ref(), tiny_skia::MaskType::Alpha);
    let mut scratch = vec![0; mask.data().len()];
    let (width, height) = (width as usize, height as usize);
    for radius in radii {
        let data = mask.data_mut();
        for y in 0..height {
            box_blur_line(data, &mut scratch, y * width, 1, width, radius);
        }
        for x in 0..width {
            box_blur_line(&scratch, data, x, width, height, radius);
        }
    }
    layer.fill(Color::TRANSPARENT);
    layer.fill_rect(
        Rect::from_xywh(0., 0., width as f32, height as f32).unwrap(),
        &Paint {
            shader: Shader::SolidColor(color),
            ..Paint::default()
        },
        Transform::identity(),
        Some(&mask),
    );
    pixmap.draw_pixmap(
        left,
        top,
        layer.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        None,
    );
}

fn box_blur_line(
    source: &[u8],
    dest: &mut [u8],
    start: usize,
    stride: usize,
    len: usize,
    radius: usize,
) {
    let read = |i| u32::from(source[start + i * stride]);
    let mut sum: u32 = (0..radius.min(len)).map(read).sum();
    let divisor = (radius * 2 + 1) as u32;
    for i in 0..len {
        if i + radius < len {
            sum += read(i + radius);
        }
        dest[start + i * stride] = ((sum + divisor / 2) / divisor) as u8;
        if i >= radius {
            sum -= read(i - radius);
        }
    }
}

fn canvas(width: f64, height: f64, dpr: f64) -> Option<Pixmap> {
    Pixmap::new((width * dpr).round() as u32, (height * dpr).round() as u32)
}

fn render_image(pixmap: Pixmap) -> Arc<RenderImage> {
    let (width, height) = (pixmap.width(), pixmap.height());
    frame_image(width, height, pixmap.take())
}

fn frame_image(width: u32, height: u32, mut data: Vec<u8>) -> Arc<RenderImage> {
    // tiny-skia stores premultiplied RGBA. GPUI uploads straight-alpha BGRA.
    for pixel in data.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        if alpha != 0 && alpha != 255 {
            for channel in &mut pixel[..3] {
                *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new([image::Frame::new(
        image::RgbaImage::from_raw(width, height, data).expect("recovery BGRA dimensions"),
    )]))
}

pub fn water_base_color(theme: Theme) -> u32 {
    if theme == Theme::LIGHT {
        theme_tokens::LIGHT.recovery_water.native_base >> 8
    } else {
        theme.background
    }
}

pub fn draw_static_layers(
    width: f64,
    height: f64,
    dpr: f64,
    theme: Theme,
    skin: Option<RecoveryWaterPalette>,
) -> Result<(Arc<RenderImage>, Arc<RenderImage>)> {
    let background = skin.unwrap_or_else(|| {
        let mut colors = if theme == Theme::LIGHT {
            theme_tokens::LIGHT.recovery_water
        } else {
            theme_tokens::DARK.recovery_water
        };
        colors.native_base = water_base_color(theme) << 8 | 0xff;
        colors
    });
    let mut pixmap = canvas(width, height, dpr).context("Allocate recovery background")?;
    let base = (background.native_base >> 8).to_be_bytes();
    let tint = background.tint_rgb.to_be_bytes();
    pixmap.fill(Color::from_rgba8(base[1], base[2], base[3], 255));
    let cx = width * background.center[0] * dpr;
    let cy = height * background.center[1] * dpr;
    let center = Point::from_xy(cx as f32, cy as f32);
    let radius = background.fade_end * cx.hypot(height * dpr - cy);
    let tint_color = |alpha| {
        Color::from_rgba(
            f32::from(tint[1]) / 255.,
            f32::from(tint[2]) / 255.,
            f32::from(tint[3]) / 255.,
            alpha,
        )
        .unwrap()
    };
    if let Some(shader) = RadialGradient::new(
        center,
        center,
        radius as f32,
        vec![
            GradientStop::new(0., tint_color(background.tint_alpha as f32)),
            GradientStop::new(1., tint_color(0.)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    ) {
        pixmap.fill_rect(
            Rect::from_xywh(0., 0., pixmap.width() as f32, pixmap.height() as f32).unwrap(),
            &Paint {
                shader,
                ..Paint::default()
            },
            Transform::identity(),
            None,
        );
    }

    // The frozen unskinned inset uses 0.055 for both opacities.
    let (line, shade, line_alpha, shade_alpha) =
        skin.map_or((rgb(0xb5d8ff), rgb(0x135c9f), 0.055, 0.055), |colors| {
            (
                rgb(colors.inner_border >> 8),
                rgb(colors.inner_shadow >> 8),
                f64::from(colors.inner_border as u8) / 255.,
                f64::from(colors.inner_shadow as u8) / 255.,
            )
        });
    let (w, h) = (pixmap.width(), pixmap.height());
    let x_inside = inset_coverage(w, 0., 24. * dpr);
    let y_inside = inset_coverage(h, -28. * dpr, 24. * dpr);
    let mut edges = Vec::with_capacity(pixmap.data().len());
    for (y, &inside_y) in y_inside.iter().enumerate() {
        for (x, &inside_x) in x_inside.iter().enumerate() {
            let distance = x.min(w as usize - x - 1).min(y.min(h as usize - y - 1));
            let stroke = line_alpha * (dpr - distance as f64).clamp(0., 1.);
            let shadow = shade_alpha * (1. - inside_x * inside_y) * (1. - stroke);
            for (line, shade) in line.into_iter().zip(shade) {
                edges.push(((line * stroke + shade * shadow) * 255.).round() as u8);
            }
            edges.push(((stroke + shadow) * 255.).round() as u8);
        }
    }
    Ok((render_image(pixmap), frame_image(w, h, edges)))
}

// Cumulative coverage of the two edges of a Gaussian-blurred interval.
fn inset_coverage(size: u32, shift: f64, sigma: f64) -> Vec<f64> {
    fn cdf(distance: f64) -> f64 {
        let x = distance.abs();
        let t = 1. / (1. + 0.2316419 * x);
        let tail = (-x * x / 2.).exp()
            * 0.3989422804
            * t
            * (0.319381530
                + t * (-0.356563782 + t * (1.781477937 + t * (-1.821255978 + t * 1.330274429))));
        if distance < 0. { tail } else { 1. - tail }
    }
    (0..size)
        .map(|i| {
            let center = f64::from(i) + 0.5 - shift;
            cdf(center / sigma) - cdf((center - f64::from(size)) / sigma)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery_water::Fluid;
    use serde_json::json;

    #[test]
    fn recovery_water_renders_light_dark_and_crimson_frames_at_hidpi() -> Result<()> {
        let mut fluid = Fluid::default();
        for (theme, dpr, tint) in [
            (Theme::LIGHT, 1., None),
            (Theme::DARK, 1.25, None),
            (Theme::LIGHT, 2., Some(0xc9372a)),
        ] {
            let mut colors = theme_tokens::LIGHT.recovery_water;
            let skin = tint.map(|tint| {
                colors.tint_rgb = tint;
                colors
            });
            let frame = fluid.sample(1600., 240., 180., dpr, false);
            let image = draw_fluid_with_tint(&frame, tint)?;
            let (background, edges) = draw_static_layers(240., 180., dpr, theme, skin)?;
            let size = gpui::size(((240. * dpr) as u32).into(), ((180. * dpr) as u32).into());
            for layer in [&image, &background, &edges] {
                assert_eq!(layer.size(0), size);
            }
            let base = water_base_color(theme).to_le_bytes();
            let background = background.as_bytes(0).unwrap();
            assert_eq!(&background[..4], &[base[0], base[1], base[2], 255]);
            let edges = edges.as_bytes(0).unwrap();
            assert!(edges[3] > 0);
            assert!(background.chunks_exact(4).all(|pixel| pixel[3] == 255));

            let pixels = image.as_bytes(0).unwrap();
            assert_eq!(&pixels[..4], &[0, 0, 0, 0]);
            let water = pixels.chunks_exact(4).filter(|pixel| {
                let (blue, red, alpha) = (i16::from(pixel[0]), i16::from(pixel[2]), pixel[3]);
                let hue = if tint.is_some() {
                    red - blue
                } else {
                    blue - red
                };
                alpha > 70 && hue > 40
            });
            assert!(water.count() > pixels.len() / 40);
        }

        let earlier = draw_fluid_with_tint(&fluid.sample(500., 240., 180., 1., false), None)?;
        let later = draw_fluid_with_tint(&fluid.sample(3300., 240., 180., 1., false), None)?;
        assert_ne!(earlier.as_bytes(0), later.as_bytes(0));
        Ok(())
    }

    #[test]
    fn recovery_water_clips_underwater_ops_and_blurs_the_surface_shadow() -> Result<()> {
        let frame = json!({
            "width": 32, "height": 32, "dpr": 1,
            "ops": [
                {"op": "clip", "path": [["M", 0, 16], ["L", 32, 16], ["L", 32, 32], ["L", 0, 32], ["Z"]]},
                {"op": "rect", "rect": [0, 0, 32, 32], "style": "rgba(255,0,0,1)", "alpha": 0.5},
                {"op": "stroke", "path": [["M", 4, 10], ["L", 28, 10]],
                 "style": "rgba(0,0,255,1)", "width": 2, "blur": 5,
                 "shadow": "rgba(0,255,0,1)", "alpha": 1}
            ],
        });
        let image = draw_fluid_with_tint(&frame, None)?;
        let data = image.as_bytes(0).unwrap();
        let pixel = |x: usize, y: usize| &data[(y * 32 + x) * 4..(y * 32 + x + 1) * 4];
        assert_eq!(pixel(16, 2), [0, 0, 0, 0]);
        assert_eq!(pixel(16, 25), [0, 0, 255, 128]);
        assert_eq!(pixel(16, 10), [255, 0, 0, 255]);
        assert_eq!(pixel(16, 7)[1], 255);
        assert!((1..128).contains(&pixel(16, 7)[3]));
        Ok(())
    }
}
