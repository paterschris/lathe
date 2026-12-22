//! Scenes of the renderer's primitives: quads, shadows, paths, underlines and sprites.

use gpui::{
    AnyElement, App, Background, BorderStyle, Bounds, BoxShadow, ColorSpace, Corners, Edges,
    FillOptions, FillRule, Hsla, ImageSource, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, PathBuilder, PathStyle, Pixels, ScrollHandle,
    StatefulInteractiveElement as _, StrikethroughStyle, Styled as _, StyledImage as _,
    UnderlineStyle, Window, checkerboard, div, hsla, img, linear_color_stop, linear_gradient,
    pattern_slash, point, px, quad, rgb, size, svg, transparent_black,
};

use crate::{
    cells::{Grid, label, labeled_row, painted, scene_root},
    scene::{Palette, SceneSpec, element_view},
    scenes::images,
};

/// A box `width` by `height` logical pixels painted by `paint`.
fn shape(
    width: f32,
    height: f32,
    paint: impl Fn(Bounds<Pixels>, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .flex_none()
        .w(px(width))
        .h(px(height))
        .child(painted(paint))
        .into_any_element()
}

/// A quad with no border.
fn filled(
    bounds: Bounds<Pixels>,
    corner_radii: Corners<Pixels>,
    background: impl Into<Background>,
) -> gpui::PaintQuad {
    quad(
        bounds,
        corner_radii,
        background,
        Edges::default(),
        transparent_black(),
        BorderStyle::Solid,
    )
}

/// Whether a `quad_corners` column clamps its radii the way divs do.
#[derive(Clone, Copy)]
enum RadiusClamp {
    ToHalfSide,
    Unclamped,
}

pub(crate) fn quad_corners() -> SceneSpec {
    SceneSpec::new(
        "quad_corners",
        "Filled quads in the accent color. Columns set the corner radius: 0, 0.5, 1 and 4 px; \
         half the shorter side, which makes a circle or a pill; the whole side; and mixed radii \
         of 0, a quarter, a half and an eighth of the side, clockwise from the top left. Rows \
         set the quad's size. These columns clamp the radii to half the shorter side, as divs \
         do, so the 4 px radius on the 4×4 quad and the whole-side radius make the same circle \
         or pill as the half column. The last column paints the whole-side radius unclamped, \
         which `paint_quad` allows: its arcs must meet in sharp points, making a diamond on a \
         square. Corners must be smooth and symmetric, and no quad may extend past its size.",
        size(px(760.), px(400.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let radii: [(&str, RadiusClamp, fn(f32) -> Corners<Pixels>); 8] = [
                    ("0", RadiusClamp::ToHalfSide, |_| Corners::all(px(0.))),
                    ("0.5", RadiusClamp::ToHalfSide, |_| Corners::all(px(0.5))),
                    ("1", RadiusClamp::ToHalfSide, |_| Corners::all(px(1.))),
                    ("4", RadiusClamp::ToHalfSide, |_| Corners::all(px(4.))),
                    ("half", RadiusClamp::ToHalfSide, |side| {
                        Corners::all(px(side / 2.))
                    }),
                    ("over", RadiusClamp::ToHalfSide, |side| {
                        Corners::all(px(side))
                    }),
                    ("mixed", RadiusClamp::ToHalfSide, |side| Corners {
                        top_left: px(0.),
                        top_right: px(side / 4.),
                        bottom_right: px(side / 2.),
                        bottom_left: px(side / 8.),
                    }),
                    ("unclamped", RadiusClamp::Unclamped, |side| {
                        Corners::all(px(side))
                    }),
                ];
                let mut grid = Grid::new(
                    &palette,
                    size(px(64.), px(64.)),
                    radii.iter().map(|(name, ..)| *name),
                );
                for (width, height) in [(4., 4.), (17., 17.), (48., 48.), (48., 24.)] {
                    let accent = palette.accent;
                    grid = grid.row(
                        format!("{width}×{height}"),
                        radii.map(|(_, clamp, radii)| {
                            shape(width, height, move |bounds, window, _| {
                                let side = bounds.size.width.min(bounds.size.height).as_f32();
                                let radii = match clamp {
                                    RadiusClamp::ToHalfSide => {
                                        radii(side).clamp_radii_for_quad_size(bounds.size)
                                    }
                                    RadiusClamp::Unclamped => radii(side),
                                };
                                window.paint_quad(filled(bounds, radii, accent));
                            })
                        }),
                    );
                }
                scene_root(&palette, "quad_corners").child(grid)
            })
        },
    )
}

pub(crate) fn quad_borders() -> SceneSpec {
    SceneSpec::new(
        "quad_borders",
        "48 px squares with an accent border over a surface fill. Columns set the border width: \
         0.5, 1, 1.5 and 3 px on every side, then 1, 2, 3 and 4 px on the top, right, bottom and \
         left. Rows set the style and corner radius; the last row has no fill. Borders must sit \
         inside the square, have the width their column says (rounded to whole device pixels, \
         at least one), follow the rounded corners without gaps, and dashes must be evenly \
         spaced around the whole outline.",
        size(px(540.), px(540.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let widths: [(&str, Edges<Pixels>); 5] = [
                    ("0.5", Edges::all(px(0.5))),
                    ("1", Edges::all(px(1.))),
                    ("1.5", Edges::all(px(1.5))),
                    ("3", Edges::all(px(3.))),
                    (
                        "1/2/3/4",
                        Edges {
                            top: px(1.),
                            right: px(2.),
                            bottom: px(3.),
                            left: px(4.),
                        },
                    ),
                ];
                let mut grid = Grid::new(
                    &palette,
                    size(px(64.), px(64.)),
                    widths.iter().map(|(name, _)| *name),
                );
                let rows: [(&str, BorderStyle, f32, Hsla); 6] = [
                    ("solid", BorderStyle::Solid, 0., palette.surface),
                    ("solid r=8", BorderStyle::Solid, 8., palette.surface),
                    ("solid r=24", BorderStyle::Solid, 24., palette.surface),
                    ("dashed", BorderStyle::Dashed, 0., palette.surface),
                    ("dashed r=8", BorderStyle::Dashed, 8., palette.surface),
                    (
                        "solid r=8, no fill",
                        BorderStyle::Solid,
                        8.,
                        transparent_black(),
                    ),
                ];
                for (name, style, radius, background) in rows {
                    let border = palette.accent;
                    grid = grid.row(
                        name,
                        widths.map(|(_, widths)| {
                            shape(48., 48., move |bounds, window, _| {
                                window.paint_quad(quad(
                                    bounds,
                                    Corners::all(px(radius)),
                                    background,
                                    widths,
                                    border,
                                    style,
                                ));
                            })
                        }),
                    );
                }
                scene_root(&palette, "quad_borders").child(grid)
            })
        },
    )
}

pub(crate) fn subpixel_position() -> SceneSpec {
    SceneSpec::new(
        "subpixel_position",
        "The same shape placed at fractional offsets from the cell's top left corner (columns: \
         0, 0.25, 0.5 and 0.75 px, horizontally, or both ways where the row says (x,y)). GPUI \
         rounds each quad edge to the nearest device pixel on its own (halves toward zero), so \
         a column may look identical to its neighbour. Edges must stay sharp: no partially \
         covered, blurred or doubled edge pixels. A shape whose size is a whole number of device \
         pixels must keep that size in every column; a shape whose size isn't (10 px at 1.25x, \
         a 1 px hairline at 1.25x or 1.5x) may be one device pixel narrower or wider from one \
         column to the next, since its width is round(right) - round(left).",
        size(px(420.), px(440.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let offsets = [0., 0.25, 0.5, 0.75];
                let mut grid = Grid::new(
                    &palette,
                    size(px(48.), px(48.)),
                    offsets.map(|offset| format!("+{offset}")),
                );
                type PaintAt = fn(Bounds<Pixels>, Palette, &mut Window);
                let rows: [(&str, bool, PaintAt); 6] = [
                    ("fill 10×10", false, |bounds, palette, window| {
                        window.paint_quad(filled(
                            resized(bounds, 10., 10.),
                            Corners::default(),
                            palette.accent,
                        ));
                    }),
                    ("fill 10×10 (x,y)", true, |bounds, palette, window| {
                        window.paint_quad(filled(
                            resized(bounds, 10., 10.),
                            Corners::default(),
                            palette.accent,
                        ));
                    }),
                    ("fill 10.5×10.5", false, |bounds, palette, window| {
                        window.paint_quad(filled(
                            resized(bounds, 10.5, 10.5),
                            Corners::default(),
                            palette.accent,
                        ));
                    }),
                    ("hairline 1×20", false, |bounds, palette, window| {
                        window.paint_quad(filled(
                            resized(bounds, 1., 20.),
                            Corners::default(),
                            palette.accent,
                        ));
                    }),
                    ("border 1, 20×20", false, |bounds, palette, window| {
                        window.paint_quad(quad(
                            resized(bounds, 20., 20.),
                            Corners::default(),
                            transparent_black(),
                            Edges::all(px(1.)),
                            palette.accent,
                            BorderStyle::Solid,
                        ));
                    }),
                    ("rounded r=4, 20×20", true, |bounds, palette, window| {
                        window.paint_quad(filled(
                            resized(bounds, 20., 20.),
                            Corners::all(px(4.)),
                            palette.accent,
                        ));
                    }),
                ];
                for (name, diagonal, paint) in rows {
                    grid = grid.row(
                        name,
                        offsets.map(|offset| {
                            shape(48., 48., move |bounds, window, _| {
                                let shift = point(
                                    px(12. + offset),
                                    px(if diagonal { 12. + offset } else { 12. }),
                                );
                                let bounds = Bounds {
                                    origin: bounds.origin + shift,
                                    size: bounds.size,
                                };
                                paint(bounds, palette, window);
                            })
                        }),
                    );
                }
                scene_root(&palette, "subpixel_position").child(grid)
            })
        },
    )
}

/// `bounds` with its origin kept and its size set to `width` by `height`.
fn resized(bounds: Bounds<Pixels>, width: f32, height: f32) -> Bounds<Pixels> {
    Bounds {
        origin: bounds.origin,
        size: size(px(width), px(height)),
    }
}

pub(crate) fn patterns() -> SceneSpec {
    SceneSpec::new(
        "patterns",
        "Pattern fills. Slash rows give stripe width and gap; checker rows give square size. \
         The first two columns must start at the same phase relative to the box, even when \
         shifted. Stripes run from bottom left to top right and the top left checker is clear. \
         Rounding clips the pattern without moving it; half opacity fades only the ink.",
        size(px(600.), px(510.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let ink = palette.accent;
                let mut grid = Grid::new(
                    &palette,
                    size(px(96.), px(60.)),
                    ["plain", "shift 3, 5", "r=12", "50%"],
                );
                for (label, background) in [
                    ("slash 1 / 3", pattern_slash(ink, 1., 3.)),
                    ("slash 2.5 / 4.5", pattern_slash(ink, 2.5, 4.5)),
                    ("slash 6 / 2", pattern_slash(ink, 6., 2.)),
                    ("checker 2", checkerboard(ink, 2.)),
                    ("checker 4.5", checkerboard(ink, 4.5)),
                    ("checker 9", checkerboard(ink, 9.)),
                ] {
                    let sample = || div().w(px(72.)).h(px(40.)).bg(background);
                    grid = grid.row(
                        label,
                        [
                            sample(),
                            sample().relative().left(px(3.)).top(px(5.)),
                            sample().rounded(px(12.)),
                            sample().opacity(0.5),
                        ],
                    );
                }
                scene_root(&palette, "patterns").child(grid)
            })
        },
    )
}

pub(crate) fn gradients() -> SceneSpec {
    SceneSpec::new(
        "gradients",
        "Linear gradients. Columns set the angle in degrees: 0 runs bottom to top, 90 left to \
         right, as in CSS. Rows: red to blue mixed in sRGB, the same in Oklab (a brighter, more \
         purple middle), and sRGB inside a 16 px corner radius. Two alpha ramps show the \
         checkerboard through transparent-to-accent and through red at 25% opacity to blue at \
         70%. The remaining rows move the opaque red and blue stops: narrow (45–55%), \
         asymmetric (10–60%), inset (25–75%), and hard (both at 50%). Outside the stops, the \
         endpoint colors should hold steady. Coincident stops should meet without a visible \
         ramp. Below the grid, long strips between nearby dark and light grays reveal banding, \
         and red to green has a muddy brown middle in sRGB and a yellow one in Oklab.",
        size(px(780.), px(970.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let angles = [0., 45., 90., 135., 180., 225., 270., 315.];
                let mut grid = Grid::new(
                    &palette,
                    size(px(64.), px(64.)),
                    angles.map(|angle| format!("{angle}°")),
                );
                let red: Hsla = rgb(0xff0000).into();
                let blue: Hsla = rgb(0x0000ff).into();
                let accent = palette.accent;
                let full = [0., 1.];
                let rows = [
                    ("sRGB", [red, blue], full, ColorSpace::Srgb, 0.),
                    ("Oklab", [red, blue], full, ColorSpace::Oklab, 0.),
                    ("sRGB r=16", [red, blue], full, ColorSpace::Srgb, 16.),
                    (
                        "transparent → accent",
                        [accent.opacity(0.), accent],
                        full,
                        ColorSpace::Srgb,
                        0.,
                    ),
                    (
                        "translucent red → blue",
                        [red.opacity(0.25), blue.opacity(0.7)],
                        full,
                        ColorSpace::Srgb,
                        0.,
                    ),
                    ("narrow", [red, blue], [0.45, 0.55], ColorSpace::Srgb, 0.),
                    ("asymmetric", [red, blue], [0.1, 0.6], ColorSpace::Srgb, 0.),
                    ("inset", [red, blue], [0.25, 0.75], ColorSpace::Srgb, 0.),
                    ("hard", [red, blue], [0.5, 0.5], ColorSpace::Srgb, 0.),
                ];
                for (name, [from, to], [start, end], color_space, radius) in rows {
                    grid = grid.row(
                        name,
                        angles.map(|angle| {
                            shape(56., 56., move |bounds, window, _| {
                                let background = linear_gradient(
                                    angle,
                                    linear_color_stop(from, start),
                                    linear_color_stop(to, end),
                                )
                                .color_space(color_space);
                                window.paint_quad(filled(
                                    bounds,
                                    Corners::all(px(radius)),
                                    background,
                                ));
                            })
                        }),
                    );
                }
                let strip = |name: &'static str, background: Background| {
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(label(&palette, name))
                        .child(shape(720., 28., move |bounds, window, _| {
                            window.paint_quad(filled(bounds, Corners::default(), background));
                        }))
                };
                let green: Hsla = rgb(0x00ff00).into();
                scene_root(&palette, "gradients")
                    .child(grid)
                    .child(strip(
                        "#101010 → #1c1c1c, sRGB",
                        two_stop(
                            90.,
                            rgb(0x101010).into(),
                            rgb(0x1c1c1c).into(),
                            ColorSpace::Srgb,
                        ),
                    ))
                    .child(strip(
                        "#e8e8e8 → #f6f6f6, sRGB",
                        two_stop(
                            90.,
                            rgb(0xe8e8e8).into(),
                            rgb(0xf6f6f6).into(),
                            ColorSpace::Srgb,
                        ),
                    ))
                    .child(strip(
                        "red → green, sRGB",
                        two_stop(90., red, green, ColorSpace::Srgb),
                    ))
                    .child(strip(
                        "red → green, Oklab",
                        two_stop(90., red, green, ColorSpace::Oklab),
                    ))
            })
        },
    )
}

fn two_stop(angle: f32, from: Hsla, to: Hsla, color_space: ColorSpace) -> Background {
    linear_gradient(
        angle,
        linear_color_stop(from, 0.),
        linear_color_stop(to, 1.),
    )
    .color_space(color_space)
}

pub(crate) fn shadows() -> SceneSpec {
    SceneSpec::new(
        "shadows",
        "40 px boxes with box shadows in the palette's shadow color. Rows set the blur radius. \
         Columns: a centered shadow; 4 px of spread; offset 6 px right and down; the same offset \
         with −4 px spread, so the shadow is smaller; uniform 12 px corners; mixed 0, 6, 12 and \
         18 px corners clockwise from the top left; an inset shadow offset 2 px, drawn inside \
         the box over its fill; two stacked shadows, a tight one and a wide one; and a box with \
         a translucent fill that reveals the shadow beneath. The shadows should follow the \
         corner radii. With blur 0 the shadow has a hard edge. Blurs must fade smoothly to \
         nothing, without banding or a visible clip at the edge of the shadow's bounds.",
        size(px(1120.), px(520.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let blurs = [0., 2., 8., 32.];
                let columns = ShadowCase::ALL;
                let mut grid = Grid::new(
                    &palette,
                    size(px(96.), px(96.)),
                    columns.map(ShadowCase::label),
                );
                for blur in blurs {
                    let cells = columns.map(|case| {
                        shape(40., 40., move |bounds, window, _| {
                            let ShadowCell {
                                shadows,
                                radii,
                                fill,
                            } = case.cell(&palette, px(blur));
                            window.paint_drop_shadows(bounds, radii, &shadows);
                            window.paint_quad(filled(bounds, radii, fill));
                            window.paint_inset_shadows(bounds, radii, &shadows);
                        })
                    });
                    grid = grid.row(format!("blur {blur}"), cells);
                }
                scene_root(&palette, "shadows").child(grid)
            })
        },
    )
}

/// A column of the shadows scene.
#[derive(Clone, Copy)]
enum ShadowCase {
    Centered,
    Spread,
    Offset,
    NegativeSpread,
    Rounded,
    MixedCorners,
    Inset,
    Stacked,
    TranslucentFill,
}

/// What a cell of the shadows scene paints.
struct ShadowCell {
    shadows: Vec<BoxShadow>,
    radii: Corners<Pixels>,
    fill: Hsla,
}

impl ShadowCase {
    const ALL: [ShadowCase; 9] = [
        ShadowCase::Centered,
        ShadowCase::Spread,
        ShadowCase::Offset,
        ShadowCase::NegativeSpread,
        ShadowCase::Rounded,
        ShadowCase::MixedCorners,
        ShadowCase::Inset,
        ShadowCase::Stacked,
        ShadowCase::TranslucentFill,
    ];

    fn label(self) -> &'static str {
        match self {
            ShadowCase::Centered => "centered",
            ShadowCase::Spread => "spread 4",
            ShadowCase::Offset => "offset 6,6",
            ShadowCase::NegativeSpread => "spread −4",
            ShadowCase::Rounded => "r=12",
            ShadowCase::MixedCorners => "mixed corners",
            ShadowCase::Inset => "inset",
            ShadowCase::Stacked => "stacked",
            ShadowCase::TranslucentFill => "translucent fill",
        }
    }

    fn cell(self, palette: &Palette, blur: Pixels) -> ShadowCell {
        let color = palette.shadow;
        let shadow = |x: f32, y: f32| BoxShadow::new(px(x), px(y), color).blur_radius(blur);
        let square = Corners::default();
        let (shadows, radii, fill) = match self {
            ShadowCase::Centered => (vec![shadow(0., 0.)], square, palette.surface),
            ShadowCase::Spread => (
                vec![shadow(0., 0.).spread_radius(px(4.))],
                square,
                palette.surface,
            ),
            ShadowCase::Offset => (vec![shadow(6., 6.)], square, palette.surface),
            ShadowCase::NegativeSpread => (
                vec![shadow(6., 6.).spread_radius(px(-4.))],
                square,
                palette.surface,
            ),
            ShadowCase::Rounded => (vec![shadow(0., 4.)], Corners::all(px(12.)), palette.surface),
            ShadowCase::MixedCorners => (
                vec![shadow(0., 4.)],
                Corners {
                    top_left: px(0.),
                    top_right: px(6.),
                    bottom_right: px(12.),
                    bottom_left: px(18.),
                },
                palette.surface,
            ),
            ShadowCase::Inset => (vec![shadow(2., 2.).inset()], square, palette.surface),
            ShadowCase::Stacked => (
                vec![
                    shadow(0., 1.).blur_radius(blur / 4.),
                    BoxShadow::new(px(0.), px(8.), color.opacity(0.5)).blur_radius(blur),
                ],
                square,
                palette.surface,
            ),
            ShadowCase::TranslucentFill => {
                (vec![shadow(0., 4.)], square, palette.accent.opacity(0.3))
            }
        };
        ShadowCell {
            shadows,
            radii,
            fill,
        }
    }
}

pub(crate) fn opacity_blend() -> SceneSpec {
    SceneSpec::new(
        "opacity_blend",
        "Element opacity and translucent colors over the checkerboard. Rows set the opacity of \
         the element each cell tests. Columns: one accent square; three nested elements each \
         with the row's opacity, so the square inside is the row's opacity cubed; red, green \
         and blue circles at the row's opacity overlapping, where overlaps mix; a bordered box \
         with a shadow; the text \"Aa\"; an image; and an accent square in a cached view inside \
         an element with the row's opacity, which must look the same as the first column. \
         Translucent edges must not show dark or light fringes.",
        size(px(760.), px(260.)),
        |palette, _, cx| {
            let palette = *palette;
            let cached_square =
                element_view(cx, move |_, _| div().size(px(40.)).bg(palette.accent));
            let icon = images::app_icon().ok();
            element_view(cx, move |_, _| {
                let columns = [
                    "square",
                    "nested ×3",
                    "overlap",
                    "border + shadow",
                    "text",
                    "image",
                    "cached view",
                ];
                let mut grid = Grid::new(&palette, size(px(72.), px(72.)), columns);
                for opacity in [0.5, 0.2] {
                    let nested = div().opacity(opacity).child(
                        div().opacity(opacity).child(
                            div()
                                .opacity(opacity)
                                .child(div().size(px(40.)).bg(palette.accent)),
                        ),
                    );
                    let circle = |x: f32, y: f32, color: u32| {
                        div()
                            .absolute()
                            .left(px(x))
                            .top(px(y))
                            .size(px(28.))
                            .rounded_full()
                            .bg(rgb(color))
                            .opacity(opacity)
                    };
                    let overlap = div()
                        .relative()
                        .size(px(56.))
                        .child(circle(6., 6., 0xff0000))
                        .child(circle(22., 6., 0x00ff00))
                        .child(circle(14., 20., 0x0000ff));
                    let boxed = div()
                        .size(px(40.))
                        .opacity(opacity)
                        .bg(palette.surface)
                        .border_2()
                        .border_color(palette.accent)
                        .rounded_md()
                        .shadow(vec![
                            BoxShadow::new(px(0.), px(4.), palette.shadow).blur_radius(px(6.)),
                        ]);
                    let text = div()
                        .opacity(opacity)
                        .text_size(px(28.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("Aa");
                    let image = match &icon {
                        Some(icon) => img(ImageSource::Render(icon.clone()))
                            .size(px(48.))
                            .object_fit(ObjectFit::Contain)
                            .opacity(opacity)
                            .into_any_element(),
                        None => label(&palette, "no image").into_any_element(),
                    };
                    let cached = div().opacity(opacity).size(px(40.)).child(
                        cached_square
                            .clone()
                            .cached(gpui::StyleRefinement::default().size_full()),
                    );
                    grid = grid.row(
                        format!("opacity {opacity}"),
                        [
                            div()
                                .size(px(40.))
                                .bg(palette.accent)
                                .opacity(opacity)
                                .into_any_element(),
                            nested.into_any_element(),
                            overlap.into_any_element(),
                            boxed.into_any_element(),
                            text.into_any_element(),
                            image,
                            cached.into_any_element(),
                        ],
                    );
                }
                scene_root(&palette, "opacity_blend").child(grid)
            })
        },
    )
}

pub(crate) fn content_masks() -> SceneSpec {
    SceneSpec::new(
        "content_masks",
        "Containers that clip their children. Columns: a 40 px box clipping a wider bar; two \
         nested clips offset by 16 px, leaving only their 24 px overlap; a clip whose bounds \
         are fractional (x+0.5, y+0.25, 40.25×40.75); a box with 16 px corner radius clipping \
         stripes (children are clipped to the box's rectangle, so the stripes keep square \
         corners); a scrolled container showing rows from the middle, cut at the top and bottom; \
         text cut at the box's right edge; and a child's shadow cut by the box. The second row \
         draws the same inside an element with opacity 0.6. Nothing may be drawn outside a \
         clipping box's bounds, and clipped edges must be straight.",
        size(px(760.), px(260.)),
        |palette, _, cx| {
            let palette = *palette;
            let scroll_handles = [ScrollHandle::new(), ScrollHandle::new()];
            for handle in &scroll_handles {
                handle.set_offset(point(px(0.), px(-37.5)));
            }
            element_view(cx, move |_, _| {
                let columns = [
                    "overflow",
                    "nested",
                    "fractional",
                    "rounded",
                    "scrolled",
                    "text",
                    "shadow",
                ];
                let mut grid = Grid::new(&palette, size(px(72.), px(72.)), columns);
                for (row, opacity) in [(0, 1.), (1, 0.6)] {
                    let frame = || {
                        div()
                            .relative()
                            .size(px(40.))
                            .overflow_hidden()
                            .border_1()
                            .border_color(palette.border)
                    };
                    let overflow = frame().child(
                        div()
                            .absolute()
                            .left(px(-12.))
                            .top(px(12.))
                            .w(px(64.))
                            .h(px(16.))
                            .bg(palette.accent),
                    );
                    let nested = div().relative().size(px(56.)).child(
                        div().absolute().size(px(40.)).overflow_hidden().child(
                            div()
                                .absolute()
                                .left(px(16.))
                                .top(px(16.))
                                .size(px(40.))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .absolute()
                                        .left(px(-16.))
                                        .top(px(-16.))
                                        .size(px(80.))
                                        .bg(palette.accent),
                                ),
                        ),
                    );
                    let fractional = div().relative().size(px(48.)).child(
                        div()
                            .absolute()
                            .left(px(4.5))
                            .top(px(4.25))
                            .w(px(40.25))
                            .h(px(40.75))
                            .overflow_hidden()
                            .child(div().size(px(64.)).bg(palette.accent)),
                    );
                    let rounded = div()
                        .size(px(48.))
                        .rounded(px(16.))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .children((0..6_u32).map(|stripe| {
                            div().h(px(8.)).w_full().bg(if stripe.is_multiple_of(2) {
                                palette.accent
                            } else {
                                palette.text
                            })
                        }));
                    let scrolled = div()
                        .id(("scrolled", row))
                        .size(px(48.))
                        .overflow_y_scroll()
                        .track_scroll(&scroll_handles[row])
                        .border_1()
                        .border_color(palette.border)
                        .children((0..10).map(|index| {
                            div().h(px(12.)).w_full().flex_none().bg(hsla(
                                index as f32 / 10.,
                                0.7,
                                0.5,
                                1.,
                            ))
                        }));
                    let text = frame().child(
                        div()
                            .whitespace_nowrap()
                            .text_size(px(13.))
                            .child("Clipped text"),
                    );
                    let shadow = frame().flex().items_center().justify_center().child(
                        div().size(px(20.)).bg(palette.accent).shadow(vec![
                            BoxShadow::new(px(8.), px(8.), palette.shadow).blur_radius(px(8.)),
                        ]),
                    );
                    grid = grid.row(
                        format!("opacity {opacity}"),
                        [
                            overflow.into_any_element(),
                            nested.into_any_element(),
                            fractional.into_any_element(),
                            rounded.into_any_element(),
                            scrolled.into_any_element(),
                            text.into_any_element(),
                            shadow.into_any_element(),
                        ]
                        .map(|cell| div().opacity(opacity).child(cell)),
                    );
                }
                scene_root(&palette, "content_masks").child(grid)
            })
        },
    )
}

pub(crate) fn paths() -> SceneSpec {
    SceneSpec::new(
        "paths",
        "Vector paths. The first grid strokes a zigzag and a curve at the column's width, solid \
         and with a 4 px dash pattern; lines must have even width along their length, and the \
         0.5 px stroke must still be visible. The second grid fills shapes: a self-intersecting \
         five-pointed star (its center pentagon is filled, by the non-zero rule), a circle made \
         of arcs, a long thin sliver, two overlapping translucent circles whose overlap is \
         darker, and a curved shape filled with a vertical gradient. Edges must be antialiased.",
        size(px(720.), px(420.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let widths = [0.5, 1., 2., 4., 8.];
                let mut strokes = Grid::new(
                    &palette,
                    size(px(96.), px(96.)),
                    widths.map(|width| format!("width {width}")),
                );
                for (name, dashed) in [("solid", false), ("dashed 4,4", true)] {
                    strokes = strokes.row(
                        name,
                        widths.map(|width| {
                            shape(80., 80., move |bounds, window, _| {
                                let origin = bounds.origin;
                                let mut builder = PathBuilder::stroke(px(width));
                                if dashed {
                                    builder = builder.dash_array(&[px(4.), px(4.)]);
                                }
                                builder.move_to(origin + point(px(4.), px(30.)));
                                for (index, x) in
                                    [16., 28., 40., 52., 64., 76.].into_iter().enumerate()
                                {
                                    let y = if index.is_multiple_of(2) { 6. } else { 30. };
                                    builder.line_to(origin + point(px(x), px(y)));
                                }
                                builder.move_to(origin + point(px(4.), px(74.)));
                                builder.curve_to(
                                    origin + point(px(76.), px(74.)),
                                    origin + point(px(40.), px(20.)),
                                );
                                if let Ok(path) = builder.build() {
                                    window.paint_path(path, palette.accent);
                                }
                            })
                        }),
                    );
                }
                let fills = FillShape::ALL;
                let fill_grid = Grid::new(
                    &palette,
                    size(px(96.), px(96.)),
                    fills.map(FillShape::label),
                )
                .row(
                    "fill",
                    fills.map(|kind| {
                        shape(80., 80., move |bounds, window, _| {
                            paint_fill_shape(kind, bounds, &palette, window);
                        })
                    }),
                );
                scene_root(&palette, "paths")
                    .child(strokes)
                    .child(fill_grid)
            })
        },
    )
}

/// A shape of the paths scene's fill row.
#[derive(Clone, Copy)]
enum FillShape {
    Star,
    Circle,
    Sliver,
    Overlap,
    Gradient,
}

impl FillShape {
    const ALL: [FillShape; 5] = [
        FillShape::Star,
        FillShape::Circle,
        FillShape::Sliver,
        FillShape::Overlap,
        FillShape::Gradient,
    ];

    fn label(self) -> &'static str {
        match self {
            FillShape::Star => "star",
            FillShape::Circle => "circle",
            FillShape::Sliver => "sliver",
            FillShape::Overlap => "overlap",
            FillShape::Gradient => "gradient",
        }
    }
}

fn paint_fill_shape(
    kind: FillShape,
    bounds: Bounds<Pixels>,
    palette: &Palette,
    window: &mut Window,
) {
    let origin = bounds.origin;
    let at = |x: f32, y: f32| origin + point(px(x), px(y));
    let circle = |center_x: f32, center_y: f32, radius: f32| {
        let mut builder = PathBuilder::fill();
        let radii = point(px(radius), px(radius));
        builder.move_to(at(center_x + radius, center_y));
        builder.arc_to(radii, px(0.), false, false, at(center_x - radius, center_y));
        builder.arc_to(radii, px(0.), false, false, at(center_x + radius, center_y));
        builder.close();
        builder.build()
    };
    match kind {
        FillShape::Star => {
            let mut builder = PathBuilder::fill();
            let points: Vec<_> = (0..5)
                .map(|index| {
                    let angle = -std::f32::consts::FRAC_PI_2
                        + index as f32 * 4. * std::f32::consts::PI / 5.;
                    at(40. + 36. * angle.cos(), 42. + 36. * angle.sin())
                })
                .collect();
            builder = builder.with_style(PathStyle::Fill(FillOptions {
                fill_rule: FillRule::NonZero,
            }));
            builder.add_polygon(&points, true);
            if let Ok(path) = builder.build() {
                window.paint_path(path, palette.accent);
            }
        }
        FillShape::Circle => {
            if let Ok(path) = circle(40., 40., 34.) {
                window.paint_path(path, palette.accent);
            }
        }
        FillShape::Sliver => {
            let mut builder = PathBuilder::fill();
            builder.add_polygon(&[at(2., 70.), at(78., 8.), at(78., 11.)], true);
            if let Ok(path) = builder.build() {
                window.paint_path(path, palette.accent);
            }
        }
        FillShape::Overlap => {
            for center_x in [28., 52.] {
                if let Ok(path) = circle(center_x, 40., 24.) {
                    window.paint_path(path, palette.accent.opacity(0.5));
                }
            }
        }
        FillShape::Gradient => {
            let mut builder = PathBuilder::fill();
            builder.move_to(at(4., 76.));
            builder.curve_to(at(40., 4.), at(4., 4.));
            builder.curve_to(at(76., 76.), at(76., 4.));
            builder.close();
            if let Ok(path) = builder.build() {
                window.paint_path(
                    path,
                    linear_gradient(
                        180.,
                        linear_color_stop(palette.accent, 0.),
                        linear_color_stop(rgb(0xf59e0b), 1.),
                    ),
                );
            }
        }
    }
}

pub(crate) fn underlines() -> SceneSpec {
    SceneSpec::new(
        "underlines",
        "Underline and strikethrough primitives, 100 px long, in the accent color. Columns set \
         the thickness. A solid underline is a straight bar; a wavy underline is a smooth wave \
         of even amplitude whose thickness grows with the column; a strikethrough is a straight \
         bar. Every line starts and ends at the same x in each column.",
        size(px(700.), px(240.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let thicknesses = [1., 1.5, 2., 3.];
                let mut grid = Grid::new(
                    &palette,
                    size(px(120.), px(40.)),
                    thicknesses.map(|thickness| format!("{thickness} px")),
                );
                for kind in ["underline", "wavy underline", "strikethrough"] {
                    grid = grid.row(
                        kind,
                        thicknesses.map(|thickness| {
                            shape(100., 20., move |bounds, window, _| {
                                let origin = bounds.origin + point(px(0.), px(8.));
                                let thickness = px(thickness);
                                let color = Some(palette.accent);
                                match kind {
                                    "strikethrough" => window.paint_strikethrough(
                                        origin,
                                        bounds.size.width,
                                        &StrikethroughStyle { thickness, color },
                                    ),
                                    _ => window.paint_underline(
                                        origin,
                                        bounds.size.width,
                                        &UnderlineStyle {
                                            thickness,
                                            color,
                                            wavy: kind == "wavy underline",
                                        },
                                    ),
                                }
                            })
                        }),
                    );
                }
                scene_root(&palette, "underlines").child(grid)
            })
        },
    )
}

pub(crate) fn image_fit() -> SceneSpec {
    SceneSpec::new(
        "image_fit",
        "A 64×48 image with a white circle and red, yellow, green and blue corners clockwise \
         from the top left. Only fill stretches the circle. Contain centers the whole image; \
         cover crops it symmetrically. Scale down matches contain in small boxes but centers \
         the original in larger ones. None keeps the original size at the top left. No color \
         may escape the box.",
        size(px(720.), px(460.)),
        |palette, _, cx| {
            let palette = *palette;
            let target = images::fit_target();
            element_view(cx, move |_, _| {
                const FITS: [(&str, ObjectFit); 5] = [
                    ("fill", ObjectFit::Fill),
                    ("contain", ObjectFit::Contain),
                    ("cover", ObjectFit::Cover),
                    ("scale down", ObjectFit::ScaleDown),
                    ("none", ObjectFit::None),
                ];
                let mut grid = Grid::new(
                    &palette,
                    size(px(100.), px(84.)),
                    FITS.map(|(label, _)| label),
                );
                for (width, height) in [(48, 48), (88, 32), (32, 72), (88, 72)] {
                    grid = grid.row(
                        format!("{width}×{height}"),
                        FITS.map(|(_, fit)| {
                            img(ImageSource::Render(target.clone()))
                                .flex_none()
                                .w(px(width as f32))
                                .h(px(height as f32))
                                .bg(palette.muted_text)
                                .object_fit(fit)
                        }),
                    );
                }
                scene_root(&palette, "image_fit").child(grid)
            })
        },
    )
}

pub(crate) fn sprites() -> SceneSpec {
    SceneSpec::new(
        "sprites",
        "Images and SVGs. Rows: a stroked monochrome icon tinted with the accent color, at the \
         column's size; a multi-colored SVG drawn as a monochrome mask, which tints all of it \
         the accent color; 8×8 color bars magnified (bars must keep their order: white, yellow, \
         cyan, green, magenta, red, blue, black; the bottom row is half transparent); a 256 px \
         zone plate of concentric rings minified, where new rings that don't follow the \
         source's are aliasing; and a 64 px field of hues, light at the top and dark at the \
         bottom, with corner radii 0, 8 and full, and in grayscale. Images must not \
         bleed colors from the atlas at their edges. SVG text below the grid shows Plex \
         regular, semibold, italic and monospaced Lilex. Below that, only the digits are \
         bold Lilex at 12 and 20 px. The two Å│Å samples must match: Plex lacks │, so \
         the first falls back to Lilex and the second selects it explicitly.",
        size(px(540.), px(560.)),
        |palette, _, cx| {
            let palette = *palette;
            let bars = images::color_bars();
            let plate = images::zone_plate();
            let hues = images::hue_field();
            element_view(cx, move |_, _| {
                let image = |source: &std::sync::Arc<gpui::RenderImage>, side: f32| {
                    img(ImageSource::Render(source.clone()))
                        .size(px(side))
                        .flex_none()
                        .into_any_element()
                };
                let hue_cell = |style: &str| -> AnyElement {
                    let element = img(ImageSource::Render(hues.clone()))
                        .size(px(64.))
                        .flex_none();
                    match style {
                        "r=8" => element.rounded_lg().into_any_element(),
                        "full" => element.rounded_full().into_any_element(),
                        "grayscale" => element.grayscale(true).into_any_element(),
                        _ => element.into_any_element(),
                    }
                };
                let grid = Grid::new(&palette, size(px(80.), px(80.)), ["a", "b", "c", "d"])
                    .row(
                        "icon 12/16/24/48",
                        [12., 16., 24., 48.].map(|side| {
                            svg()
                                .data(images::ARROW_SVG)
                                .size(px(side))
                                .flex_none()
                                .text_color(palette.accent)
                                .into_any_element()
                        }),
                    )
                    .row(
                        "color svg 12/16/24/48",
                        [12., 16., 24., 48.].map(|side| {
                            svg()
                                .data(images::COLOR_SVG)
                                .size(px(side))
                                .flex_none()
                                .text_color(palette.accent)
                                .into_any_element()
                        }),
                    )
                    .row(
                        "bars 8/16/40/64",
                        [8., 16., 40., 64.].map(|side| image(&bars, side)),
                    )
                    .row(
                        "zone plate 64/48/32/16",
                        [64., 48., 32., 16.].map(|side| image(&plate, side)),
                    )
                    .row(
                        "hues 0/r=8/full/gray",
                        ["0", "r=8", "full", "grayscale"].map(hue_cell),
                    );
                scene_root(&palette, "sprites")
                    .child(grid)
                    .child(labeled_row(
                        &palette,
                        "SVG text / fallback",
                        svg()
                            .data(images::TEXT_SVG)
                            .w(px(344.))
                            .h(px(40.))
                            .text_color(palette.text),
                    ))
            })
        },
    )
}
