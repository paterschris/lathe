//! Labelled grids of cells, the layout most scenes share.

use gpui::{
    AnyElement, App, Bounds, Div, FontWeight, IntoElement, ParentElement, Pixels, RenderOnce,
    SharedString, Size, Styled, Window, canvas, div, fill, point, px, size,
};

use crate::scene::Palette;

/// The side of the checkerboard's squares.
const CHECKER: Pixels = px(8.);
/// How long the tick marks at a cell's corners are.
const TICK: Pixels = px(6.);
/// The width of the column of row labels.
const ROW_LABEL_WIDTH: Pixels = px(120.);

/// The root of a scene: its title above its content.
pub(crate) fn scene_root(palette: &Palette, title: &'static str) -> Div {
    div().flex().flex_col().gap_3().p_4().size_full().child(
        div()
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette.muted_text)
            .child(title),
    )
}

/// A small label, such as a grid's row and column headers.
pub(crate) fn label(palette: &Palette, text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(10.))
        .line_height(px(14.))
        .text_color(palette.muted_text)
        .child(text.into())
}

/// A row of a table: `label` in the label column, then `content`.
pub(crate) fn labeled_row(
    palette: &Palette,
    row_label: impl Into<SharedString>,
    content: impl IntoElement,
) -> Div {
    div()
        .flex()
        .gap_2()
        .items_center()
        .child(
            div()
                .w(ROW_LABEL_WIDTH)
                .flex_none()
                .child(label(palette, row_label)),
        )
        .child(content)
}

/// A header row for a table of [`labeled_row`]s whose content is columns `width` wide, 16 px
/// apart, labelled `columns`.
pub(crate) fn header_row<S: Into<SharedString>>(
    palette: &Palette,
    columns: impl IntoIterator<Item = S>,
    width: Pixels,
) -> Div {
    labeled_row(
        palette,
        "",
        div().flex().gap_4().children(
            columns
                .into_iter()
                .map(|column| div().w(width).flex_none().child(label(palette, column))),
        ),
    )
}

/// A canvas filling its parent that paints with `paint`.
pub(crate) fn painted(
    paint: impl Fn(Bounds<Pixels>, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| paint(bounds, window, cx),
    )
    .size_full()
}

/// A grid whose rows and columns are labelled with the input each varies.
#[derive(IntoElement)]
pub(crate) struct Grid {
    palette: Palette,
    cell_size: Size<Pixels>,
    columns: Vec<SharedString>,
    rows: Vec<(SharedString, Vec<AnyElement>)>,
}

impl Grid {
    /// A grid of cells `cell_size` large, with a column for each of `columns`.
    pub(crate) fn new<S: Into<SharedString>>(
        palette: &Palette,
        cell_size: Size<Pixels>,
        columns: impl IntoIterator<Item = S>,
    ) -> Self {
        Self {
            palette: *palette,
            cell_size,
            columns: columns.into_iter().map(Into::into).collect(),
            rows: Vec::new(),
        }
    }

    /// Adds a row labelled `label`, with an element per column centered in its cell.
    pub(crate) fn row<E: IntoElement>(
        mut self,
        label: impl Into<SharedString>,
        cells: impl IntoIterator<Item = E>,
    ) -> Self {
        self.rows.push((
            label.into(),
            cells
                .into_iter()
                .map(IntoElement::into_any_element)
                .collect(),
        ));
        self
    }
}

impl RenderOnce for Grid {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Grid {
            palette,
            cell_size,
            columns,
            rows,
        } = self;
        let header = div()
            .flex()
            .gap_2()
            .child(div().w(ROW_LABEL_WIDTH).flex_none())
            .children(columns.into_iter().map(|column| {
                div()
                    .w(cell_size.width)
                    .flex_none()
                    .flex()
                    .justify_center()
                    .child(label(&palette, column))
            }));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(header)
            .children(rows.into_iter().map(|(row_label, cells)| {
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .w(ROW_LABEL_WIDTH)
                            .flex_none()
                            .child(label(&palette, row_label)),
                    )
                    .children(
                        cells
                            .into_iter()
                            .map(|content| cell(&palette, cell_size, content)),
                    )
            }))
    }
}

/// A cell `cell_size` large: `content` centered on a checkerboard, with tick marks at the
/// cell's corners.
pub(crate) fn cell(palette: &Palette, cell_size: Size<Pixels>, content: AnyElement) -> Div {
    let checker = palette.checker;
    let tick = palette.tick;
    div()
        .relative()
        .flex_none()
        .w(cell_size.width)
        .h(cell_size.height)
        .child(
            div()
                .absolute()
                .inset_0()
                .child(painted(move |bounds, window, _| {
                    paint_checkerboard(bounds, checker, window)
                })),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(content),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .child(painted(move |bounds, window, _| {
                    paint_corner_ticks(bounds, tick, window)
                })),
        )
}

/// Paints a checkerboard of `colors` over `bounds`.
pub(crate) fn paint_checkerboard(
    bounds: Bounds<Pixels>,
    colors: [gpui::Hsla; 2],
    window: &mut Window,
) {
    window.paint_quad(fill(bounds, colors[1]));
    let columns = (bounds.size.width / CHECKER).ceil() as usize;
    let rows = (bounds.size.height / CHECKER).ceil() as usize;
    for row in 0..rows {
        for column in (row % 2..columns).step_by(2) {
            let origin = bounds.origin + point(CHECKER * column as f32, CHECKER * row as f32);
            let square = Bounds {
                origin,
                size: size(CHECKER, CHECKER),
            }
            .intersect(&bounds);
            window.paint_quad(fill(square, colors[0]));
        }
    }
}

/// Paints a one device pixel wide L at each corner of `bounds`, inside it.
fn paint_corner_ticks(bounds: Bounds<Pixels>, color: gpui::Hsla, window: &mut Window) {
    let hairline = px(1. / window.scale_factor());
    let Bounds {
        origin,
        size: extent,
    } = bounds;
    let right = origin.x + extent.width - hairline;
    let bottom = origin.y + extent.height - hairline;
    for (x, y, toward_x, toward_y) in [
        (origin.x, origin.y, 1., 1.),
        (right, origin.y, -1., 1.),
        (origin.x, bottom, 1., -1.),
        (right, bottom, -1., -1.),
    ] {
        let horizontal_x = if toward_x > 0. {
            x
        } else {
            x + hairline - TICK
        };
        let vertical_y = if toward_y > 0. {
            y
        } else {
            y + hairline - TICK
        };
        window.paint_quad(fill(
            Bounds {
                origin: point(horizontal_x, y),
                size: size(TICK, hairline),
            },
            color,
        ));
        window.paint_quad(fill(
            Bounds {
                origin: point(x, vertical_y),
                size: size(hairline, TICK),
            },
            color,
        ));
    }
}
