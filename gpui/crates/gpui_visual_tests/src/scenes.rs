mod composite;
mod draw_order;
mod images;
mod path_geometry;
mod primitives;
mod text;

use crate::scene::{
    Backdrop, SCALE_FACTORS, ScaleFactor, SceneSpec, Variants, WHOLE_AND_FRACTIONAL_SCALES,
};

pub use text::{SCRIPT_SAMPLES, WRAPPED_SCRIPT_SAMPLES};

/// A scene, not in the catalog, of large images that fill the sprite atlas, different for each
/// `seed`. Render it between two renders of another scene in one window, with
/// [`crate::SceneRenderer::render_in_sequence`], to check that images evicted from the atlas
/// don't change what is drawn after them.
pub fn atlas_filler(seed: u32) -> SceneSpec {
    composite::atlas_filler(seed)
}

/// Shapes blend the same way on both backdrops, so a dark image would repeat the light one in
/// other colors.
const SHAPES: Variants = Variants {
    scales: &SCALE_FACTORS,
    backdrops: &[Backdrop::Light],
};

/// Interface scenes whose subject is what they show, not how their edges are snapped.
const INTERFACE: Variants = Variants {
    scales: &WHOLE_AND_FRACTIONAL_SCALES,
    backdrops: &Backdrop::ALL,
};

/// Interface scenes that draw mostly shapes, so their dark images add nothing.
const LIGHT_INTERFACE: Variants = Variants {
    scales: &WHOLE_AND_FRACTIONAL_SCALES,
    backdrops: &[Backdrop::Light],
};

/// Animation steps, which differ in time rather than in rendering.
const ANIMATION: Variants = Variants {
    scales: &[ScaleFactor(1.5)],
    backdrops: &[Backdrop::Light],
};

/// Every scene of the catalog, in the order they are rendered. Text depends on its color, and
/// shadows on the backdrop they fall on, so those scenes render at every scale factor on both
/// backdrops; the others leave out what would repeat.
pub fn catalog() -> Vec<SceneSpec> {
    vec![
        primitives::quad_corners().with_variants(SHAPES),
        primitives::quad_borders().with_variants(SHAPES),
        primitives::subpixel_position().with_variants(SHAPES),
        primitives::gradients().with_variants(SHAPES),
        primitives::patterns().with_variants(SHAPES),
        primitives::shadows(),
        primitives::opacity_blend().with_variants(SHAPES),
        draw_order::draw_order().with_variants(SHAPES),
        primitives::content_masks().with_variants(SHAPES),
        primitives::paths().with_variants(SHAPES),
        path_geometry::path_geometry().with_variants(SHAPES),
        primitives::underlines().with_variants(SHAPES),
        primitives::sprites().with_variants(SHAPES),
        primitives::image_fit().with_variants(SHAPES),
        text::text_sizes(),
        text::text_contrast(),
        text::text_subpixel(),
        text::text_baselines(),
        text::text_shaping(),
        text::text_wrap(),
        text::text_decorations(),
        text::text_scripts(),
        composite::kitchen_sink().with_variants(INTERFACE),
        composite::layout().with_variants(LIGHT_INTERFACE),
        composite::lists_scrolled().with_variants(LIGHT_INTERFACE),
        composite::states().with_variants(LIGHT_INTERFACE),
        composite::animation_frames().with_variants(ANIMATION),
    ]
}
