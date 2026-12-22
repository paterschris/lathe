use std::hash::{BuildHasher, RandomState};

use gpui::{
    FontId, FontWeight, GlyphId, HighlightStyle, LinearColorStop, RenderGlyphParams, ScaledPixels,
    TransformationMatrix, linear_gradient, point, px,
};

#[test]
fn pixels_nan_agrees_with_ordering() {
    let nan = px(f32::NAN);
    assert_eq!(nan, nan);
    assert_eq!(nan.cmp(&nan), std::cmp::Ordering::Equal);
}

#[test]
fn scaled_pixels_equality_matches_ordering() {
    for (a, b) in [(-0.0, 0.0), (f32::NAN, f32::NAN)] {
        assert_eq!(ScaledPixels(a), ScaledPixels(b));
        assert!(ScaledPixels(a).cmp(&ScaledPixels(b)).is_eq());
    }
}

#[test]
fn font_weight_keys_agree_on_signed_zero_and_nan() {
    let hasher = RandomState::new();
    assert_eq!(FontWeight(-0.0), FontWeight(0.0));
    assert_eq!(
        hasher.hash_one(FontWeight(-0.0)),
        hasher.hash_one(FontWeight(0.0))
    );
    let nan = FontWeight(f32::NAN);
    assert_eq!(nan, nan);
    assert_eq!(nan.partial_cmp(&nan), Some(std::cmp::Ordering::Equal));
}

#[test]
fn highlight_fade_agrees_on_signed_zero_and_nan() {
    let style = |fade| HighlightStyle {
        fade_out: Some(fade),
        ..Default::default()
    };
    let hasher = RandomState::new();
    assert_eq!(style(-0.0), style(0.0));
    assert_eq!(hasher.hash_one(style(-0.0)), hasher.hash_one(style(0.0)));
    assert_eq!(style(f32::NAN), style(f32::NAN));
}

#[test]
fn transformations_with_nan_are_reflexive() {
    let matrix = TransformationMatrix {
        rotation_scale: [[f32::NAN, 0.0], [0.0, 1.0]],
        translation: [0.0, f32::NAN],
    };
    assert_eq!(matrix, matrix);
}

#[test]
fn gradients_with_nan_are_reflexive() {
    let stop = LinearColorStop {
        percentage: f32::NAN,
        ..Default::default()
    };
    let gradient = linear_gradient(f32::NAN, stop, LinearColorStop::default());
    assert_eq!(gradient, gradient);
}

#[test]
fn pixels_hash_agrees_with_equality_on_signed_zero() {
    let positive = px(0.0);
    let negative = -px(0.0);
    assert_eq!(positive, negative);
    let hasher = RandomState::new();
    assert_eq!(hasher.hash_one(positive), hasher.hash_one(negative));
}

#[test]
fn render_glyph_params_keys_agree_on_signed_zero_and_nan() {
    let params = RenderGlyphParams {
        font_id: FontId(0),
        glyph_id: GlyphId(0),
        font_size: px(0.0),
        subpixel_variant: point(0u8, 0u8),
        scale_factor: 0.0,
        is_emoji: false,
        subpixel_rendering: false,
        dilation: 0,
    };
    let hasher = RandomState::new();
    for (font_size, scale_factor) in [(-0.0, 0.0), (0.0, -0.0), (-0.0, -0.0)] {
        let negated = RenderGlyphParams {
            font_size: px(font_size),
            scale_factor,
            ..params.clone()
        };
        assert_eq!(params, negated);
        assert_eq!(hasher.hash_one(&params), hasher.hash_one(&negated));
    }
    let nan = RenderGlyphParams {
        scale_factor: f32::NAN,
        ..params
    };
    assert_eq!(nan, nan.clone());
}
