use super::*;
use gpui::{ImageFormat, RenderImage, SMOOTH_SVG_SCALE_FACTOR, Size, SvgRenderer, img};

pub(super) struct ImageState {
    /// `None` while the image is decoding.
    pub(super) decoded: Option<Result<DecodedImage, SharedString>>,
    _decode: Task<()>,
}

#[derive(Clone)]
pub(super) struct DecodedImage {
    image: Arc<RenderImage>,
    /// The image's own size, in logical pixels.
    size: Size<gpui::Pixels>,
}

fn decode(image: &ViewImage, svg_renderer: SvgRenderer) -> anyhow::Result<DecodedImage> {
    let decoded = image.image().to_image_data(svg_renderer)?;
    // gpui rasterizes SVG at this many pixels per point so it stays sharp,
    // and draws other images one pixel per point.
    let scale_factor = match image.format() {
        ImageFormat::Svg => SMOOTH_SVG_SCALE_FACTOR,
        _ => 1.0,
    };
    let pixels = decoded.size(0);
    if pixels.width.0 <= 0 || pixels.height.0 <= 0 {
        anyhow::bail!("the image has no pixels");
    }
    Ok(DecodedImage {
        size: gpui::size(
            px(pixels.width.0 as f32 / scale_factor),
            px(pixels.height.0 as f32 / scale_factor),
        ),
        image: decoded,
    })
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
