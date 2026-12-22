//! A catalog of scenes that GPUI renders to images.
//!
//! Each `SceneSpec` draws a labelled grid in which every cell varies one input, such as a
//! corner radius or a font size, so that a difference between two images can be named by the
//! cell it is in. Scenes render through `gpui::HeadlessAppContext` with the platform's real
//! text system and headless renderer: Metal on macOS, Direct3D 11 on Windows and wgpu on Linux.
//!
//! Every scene renders at each `ScaleFactor` in `SCALE_FACTORS` on a light and a dark
//! `Backdrop`, unless its `Variants` leave out the ones that would show nothing new. Some
//! scenes have several `Frame`s, such as the hover and focus states of a button, or the steps
//! of an animation.
//!
//! The `render_scenes` binary writes every image and a [`Manifest`] describing them. The
//! `compare_scenes` binary compares such a set of images from each platform with a baseline set,
//! for the daily `Visual` workflow. The tests in `tests/invariants.rs` check properties that need
//! no reference image, such as that translating a scene translates its pixels.
//!
//! Rendering needs the `test-support` feature. Comparing doesn't, so that `compare_scenes`
//! builds without GPUI.

pub mod compare;
mod manifest;

#[cfg(feature = "test-support")]
mod cells;
#[cfg(feature = "test-support")]
mod render;
#[cfg(feature = "test-support")]
mod scene;
#[cfg(feature = "test-support")]
mod scenes;

pub use manifest::{ImageEntry, MANIFEST_FILE, Manifest, Platform, Runner, SceneEntry};
#[cfg(feature = "test-support")]
pub use render::{
    FALLBACK_FONTS, RenderOptions, RenderedImage, SceneRenderer, TOFU_FONT, ViewCaching,
    bundled_fonts, fallback_fonts,
};
#[cfg(feature = "test-support")]
pub use scene::{
    Backdrop, Frame, FrameContext, FrameName, Palette, SCALE_FACTORS, ScaleFactor, SceneName,
    SceneSpec, Variant, Variants, WHOLE_AND_FRACTIONAL_SCALES,
};
#[cfg(feature = "test-support")]
pub use scenes::{SCRIPT_SAMPLES, WRAPPED_SCRIPT_SAMPLES, atlas_filler, catalog};
