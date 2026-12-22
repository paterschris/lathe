use std::{borrow::Cow, fs, sync::Arc};

use anyhow::{Context as _, Result};
use gpui::{
    AnyView, AnyWindowHandle, AppContext as _, Context, Entity, FontFallbacks, HeadlessAppContext,
    IntoElement, ParentElement as _, Pixels, Point, Render, StyleRefinement, Styled as _, Window,
    div, px, size,
};
use image::RgbaImage;

use crate::scene::{FrameContext, FrameName, Palette, SceneSpec, Variant};

/// Noto Sans CJK SC, which is too large to keep in the repository. `fonts/fetch-cjk-font.sh`
/// downloads it.
const CJK_FONT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/fonts/noto/NotoSansCJKsc-Regular.otf"
);

/// The only fonts scenes use besides [`CJK_FONT`], so that machines with different system fonts
/// render alike.
const FONTS: &[&[u8]] = &[
    include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf"),
    include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Italic.ttf"),
    include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-SemiBold.ttf"),
    include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-SemiBoldItalic.ttf"),
    include_bytes!("../../../assets/fonts/lilex/Lilex-Regular.ttf"),
    include_bytes!("../../../assets/fonts/lilex/Lilex-Bold.ttf"),
    include_bytes!("../../../assets/fonts/lilex/Lilex-Italic.ttf"),
    include_bytes!("../../../assets/fonts/lilex/Lilex-BoldItalic.ttf"),
    include_bytes!("../../gpui/test_fonts/GpuiTestColor.ttf"),
    include_bytes!("../../gpui/test_fonts/GpuiTestFallback-Regular.ttf"),
    include_bytes!("../../gpui/test_fonts/GpuiTestFallback-Bold.ttf"),
    include_bytes!("../fonts/noto/NotoSansArabic-Regular.ttf"),
    include_bytes!("../fonts/noto/NotoSansHebrew-Regular.ttf"),
    include_bytes!("../fonts/noto/NotoSansDevanagari-Regular.ttf"),
    include_bytes!("../fonts/GpuiVisualTofu.ttf"),
];

/// The font family that draws every character as a crossed box. It ends every fallback list,
/// so a character no bundled font covers shows as that box instead of in a system font.
pub const TOFU_FONT: &str = "GpuiVisualTofu";

/// The fallback families, in order, of all text in scenes: the bundled fonts for scripts IBM
/// Plex Sans and Lilex lack, then [`TOFU_FONT`].
pub const FALLBACK_FONTS: [&str; 5] = [
    "Noto Sans Arabic",
    "Noto Sans Hebrew",
    "Noto Sans Devanagari",
    "Noto Sans CJK SC",
    TOFU_FONT,
];

/// The fonts scenes may use, for loading into a text system with
/// [`gpui::PlatformTextSystem::add_fonts`]. Fails if the CJK font hasn't been downloaded.
pub fn bundled_fonts() -> Result<Vec<Cow<'static, [u8]>>> {
    let cjk = fs::read(CJK_FONT).with_context(|| {
        format!(
            "reading {CJK_FONT}; run `bash crates/gpui_visual_tests/fonts/fetch-cjk-font.sh` to \
             download it"
        )
    })?;
    Ok(FONTS
        .iter()
        .map(|font| Cow::Borrowed(*font))
        .chain([Cow::Owned(cjk)])
        .collect())
}

/// [`FALLBACK_FONTS`] as a fallback list, preceded by `families`.
pub fn fallback_fonts(families: &[&str]) -> FontFallbacks {
    FontFallbacks::from_fonts(
        families
            .iter()
            .chain(&FALLBACK_FONTS)
            .map(|family| family.to_string())
            .collect(),
    )
}

/// The font family of text a scene doesn't give a family.
pub(crate) const UI_FONT: &str = "IBM Plex Sans";
/// The monospace font family scenes use.
pub(crate) const MONO_FONT: &str = "Lilex";

/// One captured frame of a scene.
pub struct RenderedImage {
    /// The frame this image shows.
    pub frame: FrameName,
    /// The file name, without extension, to save the image as.
    pub file_stem: String,
    /// The rendered pixels.
    pub image: RgbaImage,
}

/// Whether the scene's root view is drawn as a cached view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewCaching {
    /// The root view paints anew every frame.
    Uncached,
    /// The root view is cached, and each captured frame reuses the paint of the frame before.
    Cached,
}

/// How [`SceneRenderer::render_with`] places a scene in its window.
#[derive(Clone, Copy, Debug)]
pub struct RenderOptions {
    /// Where the scene's top left corner is, in logical pixels. The window grows by as much.
    pub offset: Point<Pixels>,
    /// Whether the scene is drawn as a cached view.
    pub caching: ViewCaching,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            offset: Point::default(),
            caching: ViewCaching::Uncached,
        }
    }
}

/// Renders scenes with the platform's text system and headless renderer.
pub struct SceneRenderer {
    cx: HeadlessAppContext,
}

impl SceneRenderer {
    /// Creates a renderer, or fails if this platform has no headless renderer.
    pub fn new() -> Result<Self> {
        gpui_platform::current_headless_renderer()?
            .context("this platform has no headless renderer")?;
        let cx = HeadlessAppContext::with_platform(
            gpui_platform::current_text_system(),
            Arc::new(()),
            gpui_platform::current_headless_renderer,
        );
        cx.text_system().add_fonts(bundled_fonts()?)?;
        Ok(Self { cx })
    }

    /// Renders every frame of `scene` in `variant`.
    pub fn render(&mut self, scene: &SceneSpec, variant: Variant) -> Result<Vec<RenderedImage>> {
        self.render_with(scene, variant, RenderOptions::default())
    }

    /// Renders every frame of `scene` in `variant`, placed in its window as `options` say.
    pub fn render_with(
        &mut self,
        scene: &SceneSpec,
        variant: Variant,
        options: RenderOptions,
    ) -> Result<Vec<RenderedImage>> {
        let RenderOptions { offset, caching } = options;
        let palette = variant.backdrop.palette();
        let window_size = size(scene.size.width + offset.x, scene.size.height + offset.y);
        let window = self.cx.open_window(window_size, |window, cx| {
            let view = scene.build(&palette, window, cx);
            cx.new(|_| Host {
                view,
                palette,
                offset,
                caching,
            })
        })?;
        let host = window
            .entity(&self.cx)
            .context("the scene's window has no root view")?;
        let window: AnyWindowHandle = window.into();
        let view = self.cx.read_entity(&host, |host, _| host.view.clone());

        let images = self.capture_frames(scene, variant, window, &host, view);
        self.cx
            .update_window(window, |_, window, _| window.remove_window())?;
        self.cx.run_until_parked();
        images
    }

    /// Renders each of `scenes` in turn in one window, replacing the previous scene's view, and
    /// returns the first frame of each. The window is as large as the largest scene.
    pub fn render_in_sequence(
        &mut self,
        scenes: &[&SceneSpec],
        variant: Variant,
    ) -> Result<Vec<RgbaImage>> {
        let palette = variant.backdrop.palette();
        let window_size = scenes.iter().fold(size(px(1.), px(1.)), |max, scene| {
            size(
                max.width.max(scene.size.width),
                max.height.max(scene.size.height),
            )
        });
        let first = scenes.first().context("no scenes to render")?;
        let window = self.cx.open_window(window_size, |window, cx| {
            let view = first.build(&palette, window, cx);
            cx.new(|_| Host {
                view,
                palette,
                offset: Point::default(),
                caching: ViewCaching::Uncached,
            })
        })?;
        let host = window
            .entity(&self.cx)
            .context("the scene's window has no root view")?;
        let window: AnyWindowHandle = window.into();
        self.cx
            .simulate_window_scale_factor_change(window, variant.scale.0);

        let mut images = Vec::with_capacity(scenes.len());
        for (index, scene) in scenes.iter().enumerate() {
            if index > 0 {
                self.cx.update_window(window, |_, window, cx| {
                    let view = scene.build(&palette, window, cx);
                    host.update(cx, |host, cx| {
                        host.view = view;
                        cx.notify();
                    });
                })?;
            }
            self.settle(window)?;
            images.push(self.capture_rgba(window)?);
        }
        self.cx
            .update_window(window, |_, window, _| window.remove_window())?;
        self.cx.run_until_parked();
        Ok(images)
    }

    fn capture_frames(
        &mut self,
        scene: &SceneSpec,
        variant: Variant,
        window: AnyWindowHandle,
        host: &Entity<Host>,
        view: AnyView,
    ) -> Result<Vec<RenderedImage>> {
        self.cx
            .simulate_window_scale_factor_change(window, variant.scale.0);
        self.settle(window)?;

        let mut images = Vec::with_capacity(scene.frames.len());
        for frame in &scene.frames {
            let offset = self.cx.read_entity(host, |host, _| host.offset);
            (frame.prepare)(&mut FrameContext::new(
                &mut self.cx,
                window,
                view.clone(),
                offset,
            ))
            .with_context(|| format!("preparing frame {} of {}", frame.name, scene.name))?;
            self.draw(window)?;
            if self.cx.read_entity(host, |host, _| host.caching) == ViewCaching::Cached {
                self.cx.update(|cx| host.update(cx, |_, cx| cx.notify()));
                self.draw_dirty(window)?;
            }
            images.push(RenderedImage {
                frame: frame.name,
                file_stem: variant.file_stem(scene, frame),
                image: self.capture_rgba(window)?,
            });
        }
        Ok(images)
    }

    fn capture_rgba(&mut self, window: AnyWindowHandle) -> Result<RgbaImage> {
        let image = self.cx.capture_screenshot(window)?;
        let size = image.size();
        RgbaImage::from_raw_bgra(size.width.into(), size.height.into(), image.into_bytes())
            .context("converting screenshot to RGBA for comparison")
    }

    /// Draws until loading images and other tasks the first draw started have finished.
    fn settle(&mut self, window: AnyWindowHandle) -> Result<()> {
        self.draw(window)?;
        self.draw(window)
    }

    /// Redraws the whole window.
    fn draw(&mut self, window: AnyWindowHandle) -> Result<()> {
        self.cx.update_window(window, |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        })?;
        self.cx.run_until_parked();
        Ok(())
    }

    /// Draws the window, reusing the paint of views that weren't notified.
    fn draw_dirty(&mut self, window: AnyWindowHandle) -> Result<()> {
        self.cx.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
        })?;
        self.cx.run_until_parked();
        Ok(())
    }
}

/// The root view of a scene's window: the scene's view on the backdrop, in the UI font.
struct Host {
    view: AnyView,
    palette: Palette,
    offset: Point<Pixels>,
    caching: ViewCaching,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let view = match self.caching {
            ViewCaching::Uncached => self.view.clone().into_any_element(),
            ViewCaching::Cached => self
                .view
                .clone()
                .cached(StyleRefinement::default().size_full())
                .into_any_element(),
        };
        let mut root = div();
        root.text_style().font_fallbacks = Some(fallback_fonts(&[]));
        root.size_full()
            .pl(self.offset.x)
            .pt(self.offset.y)
            .bg(self.palette.background)
            .text_color(self.palette.text)
            .font_family(UI_FONT)
            .text_size(px(13.))
            .child(view)
    }
}
