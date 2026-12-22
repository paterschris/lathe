use std::{fmt, time::Duration};

use anyhow::Result;
use gpui::{
    AnyView, AnyWindowHandle, App, AppContext as _, Context, Entity, HeadlessAppContext, Hsla,
    Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    PlatformInput, Point, Size, Window, rgb,
};

/// Every scale factor a scene can render at. 1.25 and 1.5 are common on Windows, and the
/// fractional factors are where pixel snapping differs most between backends.
pub const SCALE_FACTORS: [ScaleFactor; 4] = [
    ScaleFactor(1.0),
    ScaleFactor(1.25),
    ScaleFactor(1.5),
    ScaleFactor(2.0),
];

/// One whole and one fractional scale factor, for scenes whose subject doesn't depend on how
/// their edges are snapped to device pixels, such as interaction states and layout.
pub const WHOLE_AND_FRACTIONAL_SCALES: [ScaleFactor; 2] = [ScaleFactor(1.0), ScaleFactor(1.5)];

/// The name of a scene, used in image file names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SceneName(pub &'static str);

impl AsRef<str> for SceneName {
    fn as_ref(&self) -> &str {
        self.0
    }
}

impl fmt::Display for SceneName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// The name of one frame of a scene, used in image file names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrameName(pub &'static str);

impl AsRef<str> for FrameName {
    fn as_ref(&self) -> &str {
        self.0
    }
}

impl fmt::Display for FrameName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// The ratio of device pixels to logical pixels a scene renders at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScaleFactor(pub f32);

impl fmt::Display for ScaleFactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x", self.0)
    }
}

/// The background a scene draws on. Gamma and blending errors, especially in text, often show
/// on only one of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Backdrop {
    /// Dark content on a light background.
    Light,
    /// Light content on a dark background.
    Dark,
}

impl Backdrop {
    /// Both backdrops, in the order images are written.
    pub const ALL: [Backdrop; 2] = [Backdrop::Light, Backdrop::Dark];

    /// The colors scenes draw with on this backdrop.
    pub fn palette(self) -> Palette {
        match self {
            Backdrop::Light => Palette {
                backdrop: self,
                background: rgb(0xffffff).into(),
                surface: rgb(0xf3f4f6).into(),
                raised: rgb(0xffffff).into(),
                text: rgb(0x111827).into(),
                muted_text: rgb(0x6b7280).into(),
                border: rgb(0xd1d5db).into(),
                accent: rgb(0x2563eb).into(),
                accent_text: rgb(0xffffff).into(),
                selection: rgb(0x2563eb).alpha(0.25).into(),
                checker: [rgb(0xe5e7eb).into(), rgb(0xffffff).into()],
                tick: rgb(0xef4444).into(),
                shadow: rgb(0x000000).alpha(0.35).into(),
                syntax: Syntax {
                    keyword: rgb(0x7c3aed).into(),
                    function: rgb(0x2563eb).into(),
                    string: rgb(0x15803d).into(),
                    number: rgb(0xc2410c).into(),
                    comment: rgb(0x6b7280).into(),
                    type_name: rgb(0x0e7490).into(),
                },
            },
            Backdrop::Dark => Palette {
                backdrop: self,
                background: rgb(0x111827).into(),
                surface: rgb(0x1f2937).into(),
                raised: rgb(0x374151).into(),
                text: rgb(0xf9fafb).into(),
                muted_text: rgb(0x9ca3af).into(),
                border: rgb(0x4b5563).into(),
                accent: rgb(0x60a5fa).into(),
                accent_text: rgb(0x111827).into(),
                selection: rgb(0x60a5fa).alpha(0.3).into(),
                checker: [rgb(0x374151).into(), rgb(0x111827).into()],
                tick: rgb(0xf87171).into(),
                shadow: rgb(0x000000).alpha(0.7).into(),
                syntax: Syntax {
                    keyword: rgb(0xc4b5fd).into(),
                    function: rgb(0x93c5fd).into(),
                    string: rgb(0x86efac).into(),
                    number: rgb(0xfdba74).into(),
                    comment: rgb(0x9ca3af).into(),
                    type_name: rgb(0x67e8f9).into(),
                },
            },
        }
    }
}

impl fmt::Display for Backdrop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Backdrop::Light => "light",
            Backdrop::Dark => "dark",
        })
    }
}

/// The colors a scene draws with, chosen by its [`Backdrop`].
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    /// The backdrop these colors are for.
    pub backdrop: Backdrop,
    /// The window background.
    pub background: Hsla,
    /// Panels and cells drawn on the background.
    pub surface: Hsla,
    /// Popovers and dialogs drawn above surfaces.
    pub raised: Hsla,
    /// Body text.
    pub text: Hsla,
    /// Labels and secondary text.
    pub muted_text: Hsla,
    /// Borders and separators.
    pub border: Hsla,
    /// The color of the thing a cell tests.
    pub accent: Hsla,
    /// Text drawn on [`Self::accent`].
    pub accent_text: Hsla,
    /// Translucent selection highlights.
    pub selection: Hsla,
    /// The two colors of the checkerboard behind every cell, which shows through translucency.
    pub checker: [Hsla; 2],
    /// Tick marks at the corners of cells, on whole device pixels.
    pub tick: Hsla,
    /// Drop shadows.
    pub shadow: Hsla,
    /// Colors for highlighted code.
    pub syntax: Syntax,
}

/// Colors for highlighted code.
#[derive(Clone, Copy, Debug)]
pub struct Syntax {
    /// Keywords such as `fn` and `let`.
    pub keyword: Hsla,
    /// Function names.
    pub function: Hsla,
    /// String literals.
    pub string: Hsla,
    /// Number literals.
    pub number: Hsla,
    /// Comments.
    pub comment: Hsla,
    /// Type names.
    pub type_name: Hsla,
}

/// One way of rendering a scene: at a scale factor, on a backdrop.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Variant {
    /// The scale factor the window renders at.
    pub scale: ScaleFactor,
    /// The background and colors the scene draws with.
    pub backdrop: Backdrop,
}

impl Variant {
    /// The file name, without extension, of the image of `frame` of `scene` in this variant.
    pub fn file_stem(&self, scene: &SceneSpec, frame: &Frame) -> String {
        let Variant { scale, backdrop } = self;
        if scene.frames.len() == 1 {
            format!("{}@{scale}-{backdrop}", scene.name)
        } else {
            format!("{}.{}@{scale}-{backdrop}", scene.name, frame.name)
        }
    }
}

/// The scale factors and backdrops a scene renders at: every combination of the two.
///
/// A scene leaves out a backdrop or scale factor whose images would show nothing the others
/// don't. Shapes blend the same way on both backdrops, so their dark images repeat the light
/// ones in other colors, while text contrast depends on the text's color, so text needs both.
#[derive(Clone, Copy, Debug)]
pub struct Variants {
    pub scales: &'static [ScaleFactor],
    pub backdrops: &'static [Backdrop],
}

impl Variants {
    /// Every scale factor on every backdrop.
    pub const ALL: Variants = Variants {
        scales: &SCALE_FACTORS,
        backdrops: &Backdrop::ALL,
    };

    /// Every variant, by scale factor and then backdrop.
    pub fn iter(self) -> impl Iterator<Item = Variant> {
        let Variants { scales, backdrops } = self;
        scales.iter().flat_map(move |scale| {
            backdrops.iter().map(move |backdrop| Variant {
                scale: *scale,
                backdrop: *backdrop,
            })
        })
    }
}

/// Builds the root view of a scene.
type BuildScene = Box<dyn Fn(&Palette, &mut Window, &mut App) -> AnyView>;

/// Brings a scene's window into the state one frame shows, such as hovering a button.
type PrepareFrame = fn(&mut FrameContext) -> Result<()>;

/// A scene of the catalog.
pub struct SceneSpec {
    /// The scene's name, used in image file names.
    pub name: SceneName,
    /// What the scene shows and what correct output looks like. Someone comparing images
    /// reads this to tell an expected difference from a bug.
    pub description: &'static str,
    /// The size of the window, in logical pixels.
    pub size: Size<Pixels>,
    /// The frames captured, in order, from the same window.
    pub frames: Vec<Frame>,
    /// The scale factors and backdrops the scene renders at.
    pub variants: Variants,
    build: BuildScene,
}

impl SceneSpec {
    /// A scene captured once, right after it's first drawn.
    pub fn new(
        name: &'static str,
        description: &'static str,
        size: Size<Pixels>,
        build: impl Fn(&Palette, &mut Window, &mut App) -> AnyView + 'static,
    ) -> Self {
        Self {
            name: SceneName(name),
            description,
            size,
            frames: vec![Frame::new("default", |_| Ok(()))],
            variants: Variants::ALL,
            build: Box::new(build),
        }
    }

    /// Captures `frames`, in order, instead of a single frame.
    pub fn with_frames(mut self, frames: Vec<Frame>) -> Self {
        self.frames = frames;
        self
    }

    /// Renders at `variants` instead of at every scale factor on every backdrop.
    pub fn with_variants(mut self, variants: Variants) -> Self {
        self.variants = variants;
        self
    }

    /// Builds the scene's root view.
    pub fn build(&self, palette: &Palette, window: &mut Window, cx: &mut App) -> AnyView {
        (self.build)(palette, window, cx)
    }
}

/// One captured state of a scene's window.
pub struct Frame {
    /// The frame's name, used in image file names.
    pub name: FrameName,
    /// Brings the window into the state this frame shows. Frames are applied in order to the
    /// same window, so each starts from the state the previous one left.
    pub prepare: PrepareFrame,
}

impl Frame {
    /// A frame named `name`, prepared by `prepare`.
    pub fn new(name: &'static str, prepare: PrepareFrame) -> Self {
        Self {
            name: FrameName(name),
            prepare,
        }
    }
}

/// What a [`Frame`] gets to change the scene's window.
pub struct FrameContext<'a> {
    pub(crate) cx: &'a mut HeadlessAppContext,
    pub(crate) window: AnyWindowHandle,
    pub(crate) view: AnyView,
    pub(crate) offset: Point<Pixels>,
}

impl FrameContext<'_> {
    /// Moves the mouse to `position`, in logical pixels from the scene's top left corner.
    pub fn move_mouse(&mut self, position: Point<Pixels>) -> Result<()> {
        self.dispatch(PlatformInput::MouseMove(MouseMoveEvent {
            position: position + self.offset,
            pressed_button: None,
            modifiers: Modifiers::default(),
        }))
    }

    /// Presses the left mouse button at `position` without releasing it.
    pub fn mouse_down(&mut self, position: Point<Pixels>) -> Result<()> {
        self.dispatch(PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: position + self.offset,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        }))
    }

    /// Releases the left mouse button at `position`.
    pub fn mouse_up(&mut self, position: Point<Pixels>) -> Result<()> {
        self.dispatch(PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: position + self.offset,
            modifiers: Modifiers::default(),
            click_count: 1,
        }))
    }

    /// Presses and releases the key `keystroke`, such as `tab`.
    pub fn press_key(&mut self, keystroke: &'static str) -> Result<()> {
        let keystroke = Keystroke::parse(keystroke).map_err(|error| anyhow::anyhow!("{error}"))?;
        self.dispatch(PlatformInput::KeyDown(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        }))?;
        self.dispatch(PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }))
    }

    /// Advances the clock that animations read.
    pub fn advance_clock(&mut self, duration: Duration) {
        self.cx.advance_clock(duration);
        self.cx.run_until_parked();
    }

    /// Updates the scene's root view, which must be a `V`.
    pub fn update_view<V: 'static>(
        &mut self,
        update: impl FnOnce(&mut V, &mut Window, &mut Context<V>),
    ) -> Result<()> {
        let view: Entity<V> = self.view.clone().downcast().map_err(|_| {
            anyhow::anyhow!(
                "the scene's root view isn't a {}",
                std::any::type_name::<V>()
            )
        })?;
        self.cx.update_window(self.window, |_, window, cx| {
            view.update(cx, |view, cx| update(view, window, cx));
        })?;
        self.cx.run_until_parked();
        Ok(())
    }

    /// Runs `update` with the scene's window.
    pub fn update_window(&mut self, update: impl FnOnce(&mut Window, &mut App)) -> Result<()> {
        self.cx
            .update_window(self.window, |_, window, cx| update(window, cx))?;
        self.cx.run_until_parked();
        Ok(())
    }

    fn dispatch(&mut self, event: PlatformInput) -> Result<()> {
        self.cx.update_window(self.window, |_, window, cx| {
            window.dispatch_event(event, cx);
        })?;
        self.cx.run_until_parked();
        Ok(())
    }
}

impl<'a> FrameContext<'a> {
    pub(crate) fn new(
        cx: &'a mut HeadlessAppContext,
        window: AnyWindowHandle,
        view: AnyView,
        offset: Point<Pixels>,
    ) -> Self {
        Self {
            cx,
            window,
            view,
            offset,
        }
    }
}

impl fmt::Debug for SceneSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SceneSpec")
            .field("name", &self.name)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// Creates a view that renders the element `render` returns.
pub(crate) fn element_view<E: gpui::IntoElement>(
    cx: &mut App,
    render: impl Fn(&mut Window, &mut App) -> E + 'static,
) -> AnyView {
    cx.new(|_| ElementView {
        render: Box::new(move |window, cx| render(window, cx).into_any_element()),
    })
    .into()
}

struct ElementView {
    render: Box<dyn Fn(&mut Window, &mut App) -> gpui::AnyElement>,
}

impl gpui::Render for ElementView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        (self.render)(window, cx)
    }
}
