use super::*;
use anyhow::Context as _;
use gpui::{ImageFormat, RenderImage, SMOOTH_SVG_SCALE_FACTOR, Size, SvgRenderer, SvgSize, img};

pub(super) struct ImageState {
    /// `None` while the image is decoding.
    pub(super) decoded: Option<Result<DecodedImage, SharedString>>,
    _decode: Task<()>,
}

#[derive(Clone)]
pub(super) struct DecodedImage {
    pub(super) image: Arc<RenderImage>,
    /// The image's own size, in logical pixels.
    pub(super) size: Size<gpui::Pixels>,
}

/// The most pixels an image may decode to: 16,384 on a side and 32 million
/// in all, 128 MB as RGBA. A view's image bytes are capped at 8 MB, but a few
/// KB of PNG or SVG can declare a far bigger picture.
pub(super) const MAX_IMAGE_SIDE: u32 = 16_384;
pub(super) const MAX_IMAGE_PIXELS: u64 = 32 * 1024 * 1024;

/// The fewest device pixels per logical pixel an SVG is drawn at before it
/// counts as too big. Below this it would be too blurry to read.
const MIN_SVG_SCALE: f32 = 0.5;

pub(super) fn decode(image: &ViewImage, svg_renderer: SvgRenderer) -> anyhow::Result<DecodedImage> {
    let format = image.format();
    if format == ImageFormat::SVG {
        decode_svg(image.bytes(), &svg_renderer)
    } else {
        decode_raster(image, format, svg_renderer)
    }
}

/// Checks the size in the image's header before decoding, so an image too
/// big to draw is refused without allocating for it.
fn decode_raster(
    image: &ViewImage,
    format: ImageFormat,
    svg_renderer: SvgRenderer,
) -> anyhow::Result<DecodedImage> {
    let header_format = if format == ImageFormat::PNG {
        image::ImageFormat::Png
    } else if format == ImageFormat::JPEG {
        image::ImageFormat::Jpeg
    } else if format == ImageFormat::WEBP {
        image::ImageFormat::WebP
    } else {
        anyhow::bail!("{format:?} images aren't supported")
    };
    let (width, height) =
        image::ImageReader::with_format(std::io::Cursor::new(image.bytes()), header_format)
            .into_dimensions()
            .context("reading the image's size")?;
    check_pixels(width, height)?;
    let decoded = image.image().to_image_data(svg_renderer)?;
    let pixels = decoded.size(0);
    if pixels.width.0 <= 0 || pixels.height.0 <= 0 {
        anyhow::bail!("the image has no pixels");
    }
    Ok(DecodedImage {
        size: gpui::size(px(pixels.width.0 as f32), px(pixels.height.0 as f32)),
        image: decoded,
    })
}

fn check_pixels(width: u32, height: u32) -> anyhow::Result<()> {
    if width > MAX_IMAGE_SIDE
        || height > MAX_IMAGE_SIDE
        || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS
    {
        anyhow::bail!(
            "the image is {width}×{height} pixels; images can be at most {MAX_IMAGE_SIDE} pixels \
             on a side and {} million pixels in all",
            MAX_IMAGE_PIXELS / (1024 * 1024)
        );
    }
    Ok(())
}

/// Draws an SVG as sharp as fits the pixel budget: gpui's usual
/// `SMOOTH_SVG_SCALE_FACTOR` pixels per point, or fewer for a big diagram,
/// which then stays at its own size, just softer.
fn decode_svg(bytes: &[u8], svg_renderer: &SvgRenderer) -> anyhow::Result<DecodedImage> {
    let parsed = svg_renderer.parse_svg(bytes)?;
    let size = parsed.size();
    if !(size.width > 0.0 && size.height > 0.0) {
        anyhow::bail!("the image has no pixels");
    }
    let scale = svg_scale(size)?;
    let decoded = svg_renderer.render_parsed(
        &parsed,
        SvgSize::ScaleFactor(scale / SMOOTH_SVG_SCALE_FACTOR),
    )?;
    Ok(DecodedImage {
        size: gpui::size(px(size.width), px(size.height)),
        image: decoded,
    })
}

/// Device pixels per logical pixel to draw an SVG of `size` at.
pub(super) fn svg_scale(size: Size<f32>) -> anyhow::Result<f32> {
    let side = MAX_IMAGE_SIDE as f32 / size.width.max(size.height);
    let area = (MAX_IMAGE_PIXELS as f32 / (size.width * size.height)).sqrt();
    let scale = SMOOTH_SVG_SCALE_FACTOR.min(side).min(area);
    if scale < MIN_SVG_SCALE {
        anyhow::bail!(
            "the image is {}×{} pixels, too big to draw",
            size.width.round(),
            size.height.round()
        );
    }
    Ok(scale)
}

impl ExtensionViewHost {
    pub(super) fn prepare_image(
        &mut self,
        index: u32,
        image: &ViewImage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = image.id();
        match self.images.get(&id) {
            Some(state) => {
                if state.decoded.is_some() {
                    self.image_shown.insert(index, id);
                }
            }
            None => self.start_decoding(image.clone(), window, cx),
        }
    }

    fn start_decoding(&mut self, image: ViewImage, window: &mut Window, cx: &mut Context<Self>) {
        let id = image.id();
        let svg_renderer = cx.svg_renderer();
        let decoding = cx.background_spawn(async move { decode(&image, svg_renderer) });
        let decode = cx.spawn_in(window, async move |this, cx| {
            let decoded = decoding.await;
            this.update_in(cx, |this, window, cx| match this.images.get_mut(&id) {
                Some(state) => {
                    state.decoded = Some(decoded.map_err(|error| format!("{error:#}").into()));
                    cx.notify();
                }
                None => {
                    if let Ok(decoded) = decoded {
                        window.drop_image(decoded.image).log_err();
                    }
                }
            })
            .ok();
        });
        self.images.insert(
            id,
            ImageState {
                decoded: None,
                _decode: decode,
            },
        );
    }

    /// Forgets images no node shows or is about to show, and frees their
    /// textures. `seen` is (node index, image id) for every image node.
    pub(super) fn retain_images(&mut self, seen: &[(u32, u64)], window: &mut Window) {
        self.image_shown
            .retain(|index, _| seen.iter().any(|(seen_index, _)| seen_index == index));
        let unused = self
            .images
            .keys()
            .copied()
            .filter(|id| {
                !seen.iter().any(|(_, seen_id)| seen_id == id)
                    && !self.image_shown.values().any(|shown| shown == id)
            })
            .collect::<Vec<_>>();
        for id in unused {
            if let Some(ImageState {
                decoded: Some(Ok(decoded)),
                ..
            }) = self.images.remove(&id)
            {
                window.drop_image(decoded.image).log_err();
            }
        }
    }

    pub(super) fn drop_all_images(&mut self, window: &mut Window) {
        self.image_shown.clear();
        for (_, state) in self.images.drain() {
            if let Some(Ok(decoded)) = state.decoded {
                window.drop_image(decoded.image).log_err();
            }
        }
    }

    pub(super) fn render_image(&self, index: u32, alt: Option<&str>) -> AnyElement {
        let decoded = self
            .image_shown
            .get(&index)
            .and_then(|id| self.images.get(id))
            .and_then(|state| state.decoded.as_ref());
        match decoded {
            None => div().into_any_element(),
            Some(Ok(decoded)) => {
                let picture = img(decoded.image.clone()).size_full();
                let frame = div()
                    .debug_selector(move || format!("lathe-view-image-{index}"))
                    .flex_none();
                if self.images_in_scroll.contains(&index) {
                    frame
                        .w(decoded.size.width)
                        .h(decoded.size.height)
                        .child(picture)
                        .into_any_element()
                } else if self.images_in_row.contains(&index) {
                    // In a row, start at the image's own width and give way
                    // to the siblings when there isn't room for both. The
                    // shape goes on an inner box: a flex item's height is set
                    // before it shrinks, so its own aspect ratio would keep
                    // the full height.
                    frame
                        .flex_shrink(1.)
                        .min_w_0()
                        .w(decoded.size.width)
                        .child(
                            div()
                                .w_full()
                                .aspect_ratio(decoded.size.width / decoded.size.height)
                                .child(picture),
                        )
                        .into_any_element()
                } else {
                    // `img` sizes itself to the image and a max width would
                    // only narrow it, leaving its height, so the frame gets
                    // the aspect ratio and the picture fills the frame.
                    frame
                        .w_full()
                        .max_w(decoded.size.width)
                        .aspect_ratio(decoded.size.width / decoded.size.height)
                        .child(picture)
                        .into_any_element()
                }
            }
            Some(Err(error)) => {
                let text = match alt {
                    Some(alt) => alt.to_string(),
                    None => format!("Couldn't draw this image: {error}"),
                };
                Label::new(text)
                    .color(Color::Muted)
                    .size(LabelSize::Small)
                    .into_any_element()
            }
        }
    }
}
