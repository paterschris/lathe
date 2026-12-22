//! Images scenes draw, generated or decoded from bytes so they load without waiting.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use gpui::{ImageFrame, RenderImage};
use image::{ImageBuffer, Rgba, RgbaImage};

/// A monochrome icon drawn with strokes.
pub(crate) const ARROW_SVG: &[u8] = include_bytes!("../../../gpui/examples/image/arrow_circle.svg");
/// A multi-colored SVG.
pub(crate) const COLOR_SVG: &[u8] = include_bytes!("../../../gpui/examples/image/color.svg");
/// The bottom-right pair draws U+2502 by fallback and by explicit font selection.
pub(crate) const TEXT_SVG: &[u8] = r#"<svg xmlns="http://www.w3.org/2000/svg" width="344" height="40"
    font-family="IBM Plex Sans, Lilex" font-size="16" text-anchor="middle">
    <text x="40" y="13">WiMi 012</text>
    <text x="128" y="13" font-weight="600">WiMi 012</text>
    <text x="216" y="13" font-style="italic">WiMi 012</text>
    <text x="304" y="13" font-family="Lilex">WiMi 012</text>
    <text x="40" y="34" font-size="12">Wi<tspan font-family="Lilex" font-weight="700">012</tspan>Wi</text>
    <text x="128" y="34" font-size="20">Wi<tspan font-family="Lilex" font-weight="700">012</tspan>Wi</text>
    <text x="216" y="33">Å│Å</text>
    <text x="304" y="33">Å<tspan font-family="Lilex">│</tspan>Å</text>
</svg>"#.as_bytes();
/// An arrow pointing right, which looks different at every angle it is turned to.
pub(crate) const POINTER_SVG: &[u8] = br#"<svg width="16" height="16" viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M2 6.5H9V3L14 8L9 13V9.5H2Z" fill="black"/></svg>"#;
const APP_ICON_PNG: &[u8] = include_bytes!("../../../gpui/examples/image/app-icon.png");

/// Eight vertical bars of saturated colors, 8 by 8 pixels, for checking how images are
/// magnified.
pub(crate) fn color_bars() -> Arc<RenderImage> {
    const BARS: [[u8; 3]; 8] = [
        [255, 255, 255],
        [255, 255, 0],
        [0, 255, 255],
        [0, 255, 0],
        [255, 0, 255],
        [255, 0, 0],
        [0, 0, 255],
        [0, 0, 0],
    ];
    let image = ImageBuffer::from_fn(8, 8, |x, y| {
        let [red, green, blue] = BARS[x as usize];
        let alpha = if y == 7 { 128 } else { 255 };
        Rgba([red, green, blue, alpha])
    });
    render_image(image)
}

/// Concentric rings that get finer toward the edge, 256 by 256 pixels, for checking how images
/// are minified: aliasing shows as false rings.
pub(crate) fn zone_plate() -> Arc<RenderImage> {
    let image = ImageBuffer::from_fn(256, 256, |x, y| {
        let dx = x as f32 - 127.5;
        let dy = y as f32 - 127.5;
        let phase = (dx * dx + dy * dy) * std::f32::consts::PI / 512.;
        let value = (127.5 + 127.5 * phase.cos()).round() as u8;
        Rgba([value, value, value, 255])
    });
    render_image(image)
}

/// A 64 by 64 pixel field of every hue from left to right, light at the top and dark at the
/// bottom, for checking clipping, corner radii and grayscale on a colorful image.
pub(crate) fn hue_field() -> Arc<RenderImage> {
    let image = ImageBuffer::from_fn(64, 64, |x, y| {
        let hue = x as f32 / 64.;
        let lightness = 0.85 - 0.7 * y as f32 / 63.;
        let color = gpui::Rgba::from(gpui::hsla(hue, 0.9, lightness, 1.));
        let channel = |value: f32| (value * 255.).round() as u8;
        Rgba([channel(color.r), channel(color.g), channel(color.b), 255])
    });
    render_image(image)
}

/// A 64×48 target with distinct corners for cropping and a circle for spotting distortion.
pub(crate) fn fit_target() -> Arc<RenderImage> {
    let image = ImageBuffer::from_fn(64, 48, |x, y| {
        let dx = x as f32 - 31.5;
        let dy = y as f32 - 23.5;
        if dx * dx + dy * dy < 16. * 16. {
            return Rgba([255, 255, 255, 255]);
        }
        Rgba(match (x < 32, y < 24) {
            (true, true) => [225, 60, 65, 255],
            (false, true) => [245, 180, 30, 255],
            (true, false) => [40, 100, 220, 255],
            (false, false) => [20, 160, 105, 255],
        })
    });
    render_image(image)
}

/// The GPUI example app icon, a photo-like image with transparency.
pub(crate) fn app_icon() -> Result<Arc<RenderImage>> {
    let image = image::load_from_memory_with_format(APP_ICON_PNG, image::ImageFormat::Png)
        .context("decoding the app icon")?
        .into_rgba8();
    Ok(render_image(image))
}

/// A large image of random-looking noise, `side` pixels square and different for each `seed`,
/// for filling the sprite atlas.
pub(crate) fn noise(side: u32, seed: u32) -> Arc<RenderImage> {
    let image = ImageBuffer::from_fn(side, side, |x, y| {
        let mut hash = x
            .wrapping_mul(0x9e37_79b9)
            .wrapping_add(y.wrapping_mul(0x85eb_ca6b))
            .wrapping_add(seed.wrapping_mul(0xc2b2_ae35));
        hash ^= hash >> 15;
        hash = hash.wrapping_mul(0x2c1b_3c6d);
        hash ^= hash >> 12;
        let [red, green, blue, _] = hash.to_le_bytes();
        Rgba([red, green, blue, 255])
    });
    render_image(image)
}

/// Converts RGBA pixels to the BGRA order [`RenderImage`] holds.
fn render_image(image: RgbaImage) -> Arc<RenderImage> {
    let (width, height) = image.dimensions();
    let frame = ImageFrame::from_bgra(width, height, image.into_raw_bgra(), Duration::ZERO)
        .expect("scene images contain exactly four bytes per pixel");
    Arc::new(RenderImage::from_frames([frame]))
}
