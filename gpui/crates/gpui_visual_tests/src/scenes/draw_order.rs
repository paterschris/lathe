use std::sync::Arc;

use gpui::{
    App, Bounds, BoxShadow, Corners, FontWeight, ParentElement, PathBuilder, Pixels, Point,
    RenderImage, ShapedLine, Styled, TextAlign, TextRun, Window, div, fill, font, point, px, rgb,
    size,
};

use crate::cells::{painted, scene_root};
use crate::render::UI_FONT;
use crate::scene::{SceneSpec, element_view};
use crate::scenes::images::color_bars;

/// Shows the same stack with an opaque quad behind it and in front of it.
pub(crate) fn draw_order() -> SceneSpec {
    SceneSpec::new(
        "draw_order",
        "Both rows show dark GPUI lettering over an orange pennant and a soft shadow over the \
         right half of a color-bar sprite. In the top row, the blue band is behind everything: \
         the lettering and bars are unbroken, and the shadow darkens the blue where they meet. \
         In the bottom row, the blue band is in front: it cuts through the pennant, lettering, \
         bars, and shadow without a break or any darkening.",
        size(px(408.), px(280.)),
        |palette, _, cx| {
            let palette = *palette;
            let bars = color_bars();
            element_view(cx, move |_, _| {
                let bars = bars.clone();
                scene_root(
                    &palette,
                    "draw order · top: blue behind / bottom: blue in front",
                )
                .child(div().w(px(376.)).h(px(192.)).child(painted(
                    move |bounds, window, cx| {
                        let top = bounds.origin;
                        let bottom = top + point(px(0.), px(104.));
                        let band = |origin| {
                            fill(
                                Bounds::new(
                                    origin + point(px(0.), px(36.)),
                                    size(px(376.), px(16.)),
                                ),
                                palette.accent,
                            )
                        };
                        let text = lettering(window);

                        window.paint_quad(band(top));
                        paint_stack(top, &text, &bars, window, cx);
                        paint_stack(bottom, &text, &bars, window, cx);
                        window.paint_quad(band(bottom));
                    },
                )))
            })
        },
    )
}

fn lettering(window: &Window) -> ShapedLine {
    let text = "GPUI";
    let mut font = font(UI_FONT);
    font.weight = FontWeight::BOLD;
    window.text_system().shape_line(
        text.into(),
        px(48.),
        &[TextRun {
            len: text.len(),
            font,
            color: rgb(0x231508).into(),
            ..Default::default()
        }],
        None,
    )
}

fn paint_stack(
    origin: Point<Pixels>,
    text: &ShapedLine,
    bars: &Arc<RenderImage>,
    window: &mut Window,
    cx: &mut App,
) {
    let at = |x, y| origin + point(px(x), px(y));
    let mut pennant = PathBuilder::fill();
    pennant.move_to(at(12., 8.));
    pennant.line_to(at(144., 8.));
    pennant.line_to(at(192., 44.));
    pennant.line_to(at(144., 80.));
    pennant.line_to(at(12., 80.));
    pennant.close();
    window.paint_path(
        pennant.build().expect("tessellating the pennant"),
        rgb(0xfbbf60),
    );
    text.paint(at(24., 12.), px(64.), TextAlign::Left, None, window, cx)
        .expect("painting the lettering");

    let image = Bounds::new(at(216., 12.), size(px(128.), px(64.)));
    window
        .paint_image(image, image, Corners::default(), bars.clone(), 0, false)
        .expect("painting the color bars");
    window.paint_drop_shadows(
        Bounds::new(at(280., 20.), size(px(72.), px(48.))),
        Corners::all(px(8.)),
        &[BoxShadow::new(px(0.), px(0.), rgb(0x000000).alpha(0.6).into()).blur_radius(px(5.))],
    );
}
