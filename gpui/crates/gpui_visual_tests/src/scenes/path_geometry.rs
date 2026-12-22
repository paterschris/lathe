use gpui::{
    AnyElement, FillOptions, FillRule, Hsla, IntoElement, LineCap, LineJoin, ParentElement as _,
    PathBuilder, PathStyle, StrokeOptions, point, px, size,
};

use crate::{
    cells::{Grid, painted, scene_root},
    scene::{Palette, SceneSpec, element_view},
};

/// Compares stroke styles and fill rules on matching path geometry.
pub(crate) fn path_geometry() -> SceneSpec {
    SceneSpec::new(
        "path_geometry",
        "Stroke caps on identical lines; joins on the same acute corner at miter limits 5 and 2. \
         At limit 2, Miter bevels and MiterClip truncates the tip. The same cubic is stroked, \
         dashed with the repeating 18,9,5 pattern, and filled. EvenOdd leaves holes in the star \
         and both nested contours. NonZero fills the star center and the same-winding contours \
         but leaves a hole for opposite windings.",
        size(px(624.), px(688.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                scene_root(&palette, "path_geometry")
                    .child(stroke_caps(&palette))
                    .child(stroke_joins(&palette))
                    .child(cubic_paths(&palette))
                    .child(fill_rules(&palette))
            })
        },
    )
}

fn stroke_caps(palette: &Palette) -> Grid {
    let caps = [LineCap::Butt, LineCap::Round, LineCap::Square];
    Grid::new(
        palette,
        size(px(104.), px(48.)),
        ["Butt", "Round", "Square"],
    )
    .row(
        "Stroke caps",
        caps.map(|line_cap| {
            path_cell(palette.accent, move || {
                let mut path =
                    PathBuilder::default().with_style(PathStyle::Stroke(StrokeOptions {
                        line_width: 16.,
                        line_cap,
                        ..Default::default()
                    }));
                path.move_to(point(px(24.), px(24.)));
                path.line_to(point(px(80.), px(24.)));
                path
            })
        }),
    )
}

fn stroke_joins(palette: &Palette) -> Grid {
    let joins = [
        LineJoin::Miter,
        LineJoin::MiterClip,
        LineJoin::Round,
        LineJoin::Bevel,
    ];
    let mut grid = Grid::new(
        palette,
        size(px(104.), px(96.)),
        ["Miter", "MiterClip", "Round", "Bevel"],
    );
    for (label, miter_limit) in [("Miter limit 5", 5.), ("Miter limit 2", 2.)] {
        grid = grid.row(
            label,
            joins.map(|line_join| {
                path_cell(palette.accent, move || {
                    let mut path =
                        PathBuilder::default().with_style(PathStyle::Stroke(StrokeOptions {
                            line_width: 16.,
                            line_join,
                            miter_limit,
                            ..Default::default()
                        }));
                    path.move_to(point(px(40.), px(84.)));
                    path.line_to(point(px(52.), px(42.)));
                    path.line_to(point(px(64.), px(84.)));
                    path
                })
            }),
        );
    }
    grid
}

fn cubic_paths(palette: &Palette) -> Grid {
    Grid::new(
        palette,
        size(px(104.), px(72.)),
        ["Solid", "Dash 18,9,5", "Fill"],
    )
    .row(
        "Cubic Bézier",
        [
            path_cell(palette.accent, || cubic(PathBuilder::stroke(px(6.)))),
            path_cell(palette.accent, || {
                cubic(PathBuilder::stroke(px(6.)).dash_array(&[px(18.), px(9.), px(5.)]))
            }),
            path_cell(palette.accent, || cubic(PathBuilder::fill())),
        ],
    )
}

fn cubic(mut path: PathBuilder) -> PathBuilder {
    path.move_to(point(px(10.), px(36.)));
    path.cubic_bezier_to(
        point(px(94.), px(36.)),
        point(px(34.), px(-12.)),
        point(px(70.), px(84.)),
    );
    path
}

fn fill_rules(palette: &Palette) -> Grid {
    let mut grid = Grid::new(
        palette,
        size(px(104.), px(80.)),
        ["Star", "Same winding", "Opposite winding"],
    );
    for (label, rule) in [
        ("EvenOdd", FillRule::EvenOdd),
        ("NonZero", FillRule::NonZero),
    ] {
        grid = grid.row(
            label,
            [
                path_cell(palette.accent, move || star(rule)),
                path_cell(palette.accent, move || nested_contours(rule, Winding::Same)),
                path_cell(palette.accent, move || {
                    nested_contours(rule, Winding::Opposite)
                }),
            ],
        );
    }
    grid
}

fn star(fill_rule: FillRule) -> PathBuilder {
    let mut path = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions { fill_rule }));
    path.add_polygon(
        &[
            point(px(52.), px(8.)),
            point(px(72.), px(70.)),
            point(px(20.), px(32.)),
            point(px(84.), px(32.)),
            point(px(32.), px(70.)),
        ],
        true,
    );
    path
}

enum Winding {
    Same,
    Opposite,
}

fn nested_contours(fill_rule: FillRule, winding: Winding) -> PathBuilder {
    let mut path = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions { fill_rule }));
    let outer = [
        point(px(20.), px(8.)),
        point(px(84.), px(8.)),
        point(px(84.), px(72.)),
        point(px(20.), px(72.)),
    ];
    let mut inner = [
        point(px(36.), px(24.)),
        point(px(68.), px(24.)),
        point(px(68.), px(56.)),
        point(px(36.), px(56.)),
    ];
    if matches!(winding, Winding::Opposite) {
        inner.reverse();
    }
    path.add_polygon(&outer, true);
    path.add_polygon(&inner, true);
    path
}

fn path_cell(color: Hsla, build: impl Fn() -> PathBuilder + 'static) -> AnyElement {
    painted(move |bounds, window, _| {
        let mut path = build();
        path.translate(bounds.origin);
        let path = path.build().expect("scene path should be valid");
        window.paint_path(path, color);
    })
    .into_any_element()
}
