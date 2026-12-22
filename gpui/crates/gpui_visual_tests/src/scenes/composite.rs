//! Scenes composed of many elements: a mock application window, layout, lists, interaction
//! states and animation.

use std::{ops::Range, time::Duration};

use gpui::{
    Animation, AnimationExt as _, AnyElement, AppContext as _, BoxShadow, Context, FocusHandle,
    FontWeight, HighlightStyle, Hsla, InteractiveElement as _, IntoElement, ListAlignment,
    ListOffset, ListState, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledText, Transformation,
    UniformListScrollHandle, Window, anchored, div, ease_in_out, list, percentage, point, px, size,
    svg, uniform_list,
};

use gpui::prelude::FluentBuilder as _;

use crate::{
    cells::{label, painted, scene_root},
    render::MONO_FONT,
    scene::{Frame, Palette, SceneSpec, element_view},
    scenes::images,
};

pub(crate) fn kitchen_sink() -> SceneSpec {
    SceneSpec::new(
        "kitchen_sink",
        "A mock code editor window: a tab bar with the first tab active and a focused search \
         field with a focus ring; a file tree with one selected row; an editor with line \
         numbers, highlighted Rust code, a highlighted current line, a selection and a cursor; \
         a completion popover with a shadow over the code; a scrollbar; a status bar; and a \
         toast in the bottom right corner. The \"modal\" frame dims the window and shows a \
         dialog over it. Check z-order (popover and toast above the code, dialog above \
         everything), that clipped text stops at its panel's edge, and that shadows overlap text \
         without hiding it.",
        size(px(960.), px(600.)),
        |palette, window, cx| {
            let palette = *palette;
            let view = cx.new(|cx| KitchenSink {
                palette,
                search: cx.focus_handle(),
                show_modal: false,
            });
            view.update(cx, |view, cx| view.search.focus(window, cx));
            view.into()
        },
    )
    .with_frames(vec![
        Frame::new("editor", |_| Ok(())),
        Frame::new("modal", |frame| {
            frame.update_view(|view: &mut KitchenSink, _, cx| {
                view.show_modal = true;
                cx.notify();
            })
        }),
    ])
}

struct KitchenSink {
    palette: Palette,
    search: FocusHandle,
    show_modal: bool,
}

const CODE: &[&str] = &[
    "use std::collections::HashMap;",
    "",
    "/// Counts how often each word appears.",
    "pub fn word_counts(text: &str) -> HashMap<String, usize> {",
    "    let mut counts = HashMap::new();",
    "    for word in text.split_whitespace() {",
    "        *counts.entry(word.to_lowercase()).or_insert(0) += 1;",
    "    }",
    "    counts",
    "}",
    "",
    "fn main() {",
    "    let counts = word_counts(\"the cat and the hat\");",
    "    println!(\"{} distinct words\", counts.len());",
    "    let limit = 42;",
    "}",
];

/// Syntax highlights for one line of Rust: keywords, types, functions, strings, numbers and
/// comments, found with simple rules that are enough for [`CODE`].
fn highlight_rust(line: &str, palette: &Palette) -> Vec<(Range<usize>, HighlightStyle)> {
    const KEYWORDS: &[&str] = &["use", "pub", "fn", "let", "mut", "for", "in"];
    let syntax = palette.syntax;
    let color = |color: Hsla| HighlightStyle {
        color: Some(color),
        ..HighlightStyle::default()
    };
    if let Some(start) = line.find("//") {
        return vec![(start..line.len(), color(syntax.comment))];
    }
    let mut highlights = Vec::new();
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'"' {
            let end = line[index + 1..]
                .find('"')
                .map_or(line.len(), |offset| index + offset + 2);
            highlights.push((index..end, color(syntax.string)));
            index = end;
        } else if byte.is_ascii_digit() {
            let end = line[index..]
                .find(|character: char| !character.is_ascii_digit())
                .map_or(line.len(), |offset| index + offset);
            highlights.push((index..end, color(syntax.number)));
            index = end;
        } else if byte.is_ascii_alphabetic() || byte == b'_' {
            let end = line[index..]
                .find(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
                .map_or(line.len(), |offset| index + offset);
            let word = &line[index..end];
            if KEYWORDS.contains(&word) {
                highlights.push((index..end, color(syntax.keyword)));
            } else if word.starts_with(|character: char| character.is_ascii_uppercase()) {
                highlights.push((index..end, color(syntax.type_name)));
            } else if line[end..].starts_with('(') || line[end..].starts_with("!(") {
                highlights.push((index..end, color(syntax.function)));
            }
            index = end;
        } else {
            index += 1;
        }
    }
    highlights
}

impl Render for KitchenSink {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(self.tab_bar())
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(file_tree(&palette))
                    .child(editor(&palette)),
            )
            .child(status_bar(&palette))
            .child(toast(&palette))
            .when(self.show_modal, |root| root.child(modal(&palette)))
    }
}

impl KitchenSink {
    fn tab_bar(&self) -> impl IntoElement {
        let palette = self.palette;
        let tab = |name: &'static str, active: bool| {
            let tab = div()
                .relative()
                .h_full()
                .px_3()
                .flex()
                .items_center()
                .border_r_1()
                .border_color(palette.border)
                .child(name);
            if active {
                tab.bg(palette.background).child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(2.))
                        .bg(palette.accent),
                )
            } else {
                tab.text_color(palette.muted_text)
            }
        };
        div()
            .h(px(36.))
            .flex_none()
            .flex()
            .items_center()
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border)
            .child(tab("main.rs", true))
            .child(tab("lib.rs", false))
            .child(tab("Cargo.toml", false))
            .child(div().flex_1())
            .child(
                div()
                    .id("search")
                    .track_focus(&self.search)
                    .mr_2()
                    .w(px(200.))
                    .h(px(24.))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded_md()
                    .bg(palette.background)
                    .border_1()
                    .border_color(palette.border)
                    .focus(|style| style.border_2().border_color(palette.accent))
                    .text_color(palette.muted_text)
                    .child("Search files"),
            )
    }
}

fn file_tree(palette: &Palette) -> impl IntoElement {
    let rows: [(usize, &str, bool, bool); 9] = [
        (0, "src", true, false),
        (1, "main.rs", false, true),
        (1, "lib.rs", false, false),
        (1, "words", true, false),
        (2, "count.rs", false, false),
        (
            2,
            "a_rather_long_file_name_that_gets_clipped.rs",
            false,
            false,
        ),
        (0, "tests", true, false),
        (0, "Cargo.toml", false, false),
        (0, "README.md", false, false),
    ];
    let palette = *palette;
    div()
        .w(px(200.))
        .flex_none()
        .h_full()
        .overflow_hidden()
        .bg(palette.surface)
        .border_r_1()
        .border_color(palette.border)
        .py_1()
        .children(rows.map(|(depth, name, directory, selected)| {
            let muted = palette.muted_text;
            let row =
                div()
                    .h(px(24.))
                    .pl(px(8. + 14. * depth as f32))
                    .flex()
                    .items_center()
                    .gap_1()
                    .whitespace_nowrap()
                    .child(div().size(px(12.)).flex_none().child(painted(
                        move |bounds, window, _| {
                            if directory {
                                let mut builder = gpui::PathBuilder::fill();
                                let origin = bounds.origin;
                                builder.add_polygon(
                                    &[
                                        origin + point(px(2.), px(4.)),
                                        origin + point(px(10.), px(4.)),
                                        origin + point(px(6.), px(9.)),
                                    ],
                                    true,
                                );
                                if let Ok(path) = builder.build() {
                                    window.paint_path(path, muted);
                                }
                            }
                        },
                    )))
                    .child(name);
            if selected {
                row.bg(palette.selection)
            } else {
                row
            }
        }))
}

fn editor(palette: &Palette) -> impl IntoElement {
    let palette = *palette;
    const LINE_HEIGHT: f32 = 20.;
    const CURRENT_LINE: usize = 6;
    let gutter = div()
        .w(px(44.))
        .flex_none()
        .pr_3()
        .text_right()
        .text_color(palette.muted_text)
        .children((1..=CODE.len()).map(|number| {
            let line = div().h(px(LINE_HEIGHT)).child(number.to_string());
            if number == CURRENT_LINE + 1 {
                line.text_color(palette.text)
            } else {
                line
            }
        }));
    let lines = div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .children(CODE.iter().enumerate().map(|(index, code)| {
            let mut highlights = highlight_rust(code, &palette);
            if index == 4 {
                highlights.push((
                    8..18,
                    HighlightStyle {
                        background_color: Some(palette.selection),
                        ..HighlightStyle::default()
                    },
                ));
                highlights.sort_by_key(|(range, _)| range.start);
                highlights = merge_overlapping(highlights);
            }
            let line = div()
                .relative()
                .h(px(LINE_HEIGHT))
                .whitespace_nowrap()
                .child(StyledText::new(SharedString::from(*code)).with_highlights(highlights));
            if index == CURRENT_LINE {
                line.bg(palette.surface).child(
                    div()
                        .absolute()
                        .top(px(2.))
                        .left(px(7.8 * 29.))
                        .w(px(2.))
                        .h(px(LINE_HEIGHT - 4.))
                        .bg(palette.accent),
                )
            } else {
                line
            }
        }));
    let scrollbar = div()
        .w(px(12.))
        .flex_none()
        .h_full()
        .bg(palette.surface)
        .border_l_1()
        .border_color(palette.border)
        .child(
            div()
                .mt(px(40.))
                .mx(px(2.))
                .h(px(120.))
                .rounded_full()
                .bg(palette.border),
        );
    div()
        .relative()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .font_family(MONO_FONT)
        .text_size(px(13.))
        .line_height(px(LINE_HEIGHT))
        .child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .pt_2()
                .child(gutter)
                .child(lines),
        )
        .child(scrollbar)
        .child(completions(
            &palette,
            point(px(44. + 7.8 * 18.), px(8. + LINE_HEIGHT * 7.)),
        ))
}

/// Splits highlights so that none overlap, combining the styles of overlapping parts.
fn merge_overlapping(
    highlights: Vec<(Range<usize>, HighlightStyle)>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut boundaries: Vec<usize> = highlights
        .iter()
        .flat_map(|(range, _)| [range.start, range.end])
        .collect();
    boundaries.sort_unstable();
    boundaries.dedup();
    boundaries
        .windows(2)
        .filter_map(|window| {
            let range = window[0]..window[1];
            let mut style: Option<HighlightStyle> = None;
            for (highlight_range, highlight) in &highlights {
                if highlight_range.start <= range.start && range.end <= highlight_range.end {
                    style = Some(match style {
                        Some(style) => style.highlight(*highlight),
                        None => *highlight,
                    });
                }
            }
            style.map(|style| (range, style))
        })
        .collect()
}

fn completions(palette: &Palette, origin: gpui::Point<gpui::Pixels>) -> impl IntoElement {
    let items: [(&str, &str, Hsla); 4] = [
        (
            "or_insert",
            "fn(self, V) -> &mut V",
            palette.syntax.function,
        ),
        (
            "or_insert_with",
            "fn(self, F) -> &mut V",
            palette.syntax.function,
        ),
        ("or_default", "fn(self) -> &mut V", palette.syntax.function),
        ("key", "fn(&self) -> &K", palette.syntax.keyword),
    ];
    let palette = *palette;
    div()
        .absolute()
        .left(origin.x)
        .top(origin.y)
        .w(px(300.))
        .p_1()
        .rounded_md()
        .bg(palette.raised)
        .border_1()
        .border_color(palette.border)
        .shadow(vec![
            BoxShadow::new(px(0.), px(2.), palette.shadow.opacity(0.5)).blur_radius(px(4.)),
            BoxShadow::new(px(0.), px(8.), palette.shadow.opacity(0.5)).blur_radius(px(16.)),
        ])
        .children(
            items
                .into_iter()
                .enumerate()
                .map(|(index, (name, detail, color))| {
                    let row = div()
                        .h(px(22.))
                        .px_1()
                        .flex()
                        .items_center()
                        .gap_2()
                        .rounded_sm()
                        .child(div().size(px(10.)).flex_none().rounded_sm().bg(color))
                        .child(name)
                        .child(div().flex_1())
                        .child(
                            div()
                                .text_color(palette.muted_text)
                                .text_size(px(11.))
                                .child(detail),
                        );
                    if index == 0 {
                        row.bg(palette.selection)
                    } else {
                        row
                    }
                }),
        )
}

fn status_bar(palette: &Palette) -> impl IntoElement {
    div()
        .h(px(24.))
        .flex_none()
        .px_3()
        .flex()
        .items_center()
        .gap_4()
        .bg(palette.surface)
        .border_t_1()
        .border_color(palette.border)
        .text_size(px(11.))
        .text_color(palette.muted_text)
        .child("Ln 7, Col 30")
        .child(div().flex_1())
        .child("UTF-8")
        .child("Rust")
}

fn toast(palette: &Palette) -> impl IntoElement {
    div()
        .absolute()
        .right(px(24.))
        .bottom(px(40.))
        .w(px(220.))
        .p_3()
        .flex()
        .gap_2()
        .items_center()
        .rounded_lg()
        .bg(palette.raised)
        .border_1()
        .border_color(palette.border)
        .shadow(vec![
            BoxShadow::new(px(0.), px(6.), palette.shadow).blur_radius(px(18.)),
        ])
        .child(div().size(px(8.)).rounded_full().bg(gpui::rgb(0x22c55e)))
        .child("Saved main.rs")
}

fn modal(palette: &Palette) -> impl IntoElement {
    let button = |text: &'static str, primary: bool| {
        let button = div()
            .px_3()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(palette.border)
            .child(text);
        if primary {
            button
                .bg(palette.accent)
                .text_color(palette.accent_text)
                .border_color(palette.accent)
        } else {
            button.bg(palette.surface)
        }
    };
    div()
        .absolute()
        .inset_0()
        .bg(gpui::black().opacity(0.45))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .w(px(360.))
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .rounded_lg()
                .bg(palette.raised)
                .border_1()
                .border_color(palette.border)
                .shadow(vec![
                    BoxShadow::new(px(0.), px(12.), palette.shadow).blur_radius(px(32.)),
                ])
                .child(
                    div()
                        .text_size(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Discard changes?"),
                )
                .child(
                    div()
                        .text_color(palette.muted_text)
                        .child("main.rs has unsaved changes that will be lost if you close it."),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(button("Cancel", false))
                        .child(button("Discard", true)),
                ),
        )
}

/// A scene of large noise images different for each `seed`, which fill the sprite atlas. Not
/// part of the catalog: tests render it between two renders of another scene to check that
/// images evicted from the atlas don't disturb what is drawn after them.
pub(crate) fn atlas_filler(seed: u32) -> SceneSpec {
    SceneSpec::new(
        "atlas_filler",
        "Sixteen 512 px noise images, different for each seed.",
        size(px(800.), px(800.)),
        move |palette, _, cx| atlas_filler_view(seed, palette, cx),
    )
}

fn atlas_filler_view(seed: u32, palette: &Palette, cx: &mut gpui::App) -> gpui::AnyView {
    let images: Vec<_> = (0..16)
        .map(|index| images::noise(512, seed * 16 + index))
        .collect();
    let palette = *palette;
    element_view(cx, move |_, _| {
        scene_root(&palette, "atlas_filler").child(
            div().flex().flex_wrap().gap_1().children(
                images.iter().map(|image| {
                    gpui::img(gpui::ImageSource::Render(image.clone())).size(px(180.))
                }),
            ),
        )
    })
}

pub(crate) fn layout() -> SceneSpec {
    SceneSpec::new(
        "layout",
        "Layout edge cases in labelled cards. A four-column grid where B spans two columns and \
         E two rows; boxes wrapping in a narrow flex container; three boxes justified to the \
         start, center, end, with space between and with space around; growing items limited \
         by min and max widths (the middle one stops at 60 px, the last starts at 80 px); \
         absolutely positioned children at each corner, one overflowing; and a popover anchored \
         past the window's bottom right corner, which must be moved inside the window with an \
         8 px margin. Boxes are labelled so that a wrong order or size can be named.",
        size(px(900.), px(560.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |window, _| {
                let card = |name: &'static str, content: AnyElement| {
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(label(&palette, name))
                        .child(
                            div()
                                .w(px(260.))
                                .p_1()
                                .bg(palette.surface)
                                .border_1()
                                .border_color(palette.border)
                                .child(content),
                        )
                };
                let item = move |name: &'static str| {
                    div()
                        .h(px(24.))
                        .min_w(px(24.))
                        .px_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .bg(palette.accent)
                        .text_color(palette.accent_text)
                        .text_size(px(11.))
                        .child(name)
                };
                let grid = div()
                    .grid()
                    .grid_cols(4)
                    .gap_1()
                    .child(item("A"))
                    .child(item("B").col_span(2))
                    .child(item("C"))
                    .child(item("D"))
                    .child(item("E").row_span(2).h_full())
                    .child(item("F"))
                    .child(item("G"))
                    .child(item("H"))
                    .child(item("I"))
                    .child(item("J"));
                let wrap = div().flex().flex_wrap().gap_1().children(
                    [
                        ("1", 40.),
                        ("2", 70.),
                        ("3", 30.),
                        ("4", 90.),
                        ("5", 50.),
                        ("6", 60.),
                        ("7", 80.),
                        ("8", 40.),
                    ]
                    .map(|(name, width)| item(name).w(px(width))),
                );
                let justify_rows: [(&str, fn(gpui::Div) -> gpui::Div); 5] = [
                    ("start", |row| row.justify_start()),
                    ("center", |row| row.justify_center()),
                    ("end", |row| row.justify_end()),
                    ("between", |row| row.justify_between()),
                    ("around", |row| row.justify_around()),
                ];
                let justify = div().flex().flex_col().gap_1().children(justify_rows.map(
                    |(name, justify)| {
                        justify(div().flex().bg(palette.background))
                            .child(item(name))
                            .child(item("·"))
                            .child(item("·"))
                    },
                ));
                let min_max = div()
                    .flex()
                    .gap_1()
                    .child(item("grow").flex_grow_1())
                    .child(item("max 60").flex_grow_1().max_w(px(60.)))
                    .child(item("min 80").flex_grow_1().min_w(px(80.)));
                let absolute = div()
                    .relative()
                    .h(px(96.))
                    .child(item("TL").absolute().top_0().left_0())
                    .child(item("TR").absolute().top_0().right_0())
                    .child(item("BL").absolute().bottom_0().left_0())
                    .child(item("BR+8").absolute().bottom(px(-8.)).right(px(-8.)));
                let viewport = window.viewport_size();
                let popover = anchored()
                    .position(point(viewport.width - px(40.), viewport.height - px(30.)))
                    .snap_to_window_with_margin(px(8.))
                    .child(
                        div()
                            .w(px(160.))
                            .p_2()
                            .rounded_md()
                            .bg(palette.raised)
                            .border_1()
                            .border_color(palette.border)
                            .shadow(vec![
                                BoxShadow::new(px(0.), px(4.), palette.shadow).blur_radius(px(12.)),
                            ])
                            .child("Anchored popover snapped into the window"),
                    );
                scene_root(&palette, "layout")
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_4()
                            .items_start()
                            .child(card("grid", grid.into_any_element()))
                            .child(card("flex wrap", wrap.into_any_element()))
                            .child(card("justify", justify.into_any_element()))
                            .child(card("min / max width", min_max.into_any_element()))
                            .child(card("absolute", absolute.into_any_element())),
                    )
                    .child(popover)
            })
        },
    )
}

pub(crate) fn lists_scrolled() -> SceneSpec {
    SceneSpec::new(
        "lists_scrolled",
        "Virtualized lists scrolled into their middle. Left: a uniform list of 1000 rows, 24 px \
         each, scrolled so that row 500 starts 7.5 px above the top edge. Right: a list of 200 \
         rows of varying heights, scrolled to 10.5 px into row 50. Rows cut by the top and \
         bottom edges must be clipped cleanly, row numbers must be consecutive with no gaps or \
         repeats, and the alternating row backgrounds must line up with the row text.",
        size(px(620.), px(400.)),
        |palette, _, cx| {
            let palette = *palette;
            let uniform_handle = UniformListScrollHandle::new();
            uniform_handle
                .0
                .borrow()
                .base_handle
                .set_offset(point(px(0.), px(-(500. * 24. + 7.5))));
            let list_state = ListState::new(200, ListAlignment::Top, px(200.));
            list_state.scroll_to(ListOffset {
                item_ix: 50,
                offset_in_item: px(10.5),
            });
            element_view(cx, move |_, _| {
                let row = move |index: usize, height: f32| {
                    div()
                        .w_full()
                        .h(px(height))
                        .px_2()
                        .flex()
                        .items_center()
                        .justify_between()
                        .bg(if index.is_multiple_of(2) {
                            palette.surface
                        } else {
                            palette.background
                        })
                        .border_b_1()
                        .border_color(palette.border)
                        .child(format!("Row {index}"))
                        .child(
                            div()
                                .text_color(palette.muted_text)
                                .font_family(MONO_FONT)
                                .child(format!("{height} px")),
                        )
                };
                let panel = |name: &'static str, content: AnyElement| {
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(label(&palette, name))
                        .child(
                            div()
                                .w(px(270.))
                                .h(px(300.))
                                .border_1()
                                .border_color(palette.border)
                                .child(content),
                        )
                };
                let uniform = uniform_list("uniform", 1000, move |range, _, _| {
                    range.map(|index| row(index, 24.)).collect()
                })
                .track_scroll(&uniform_handle)
                .size_full();
                let variable = list(list_state.clone(), move |index, _, _| {
                    row(index, 24. + (index % 4) as f32 * 12.).into_any_element()
                })
                .size_full();
                scene_root(&palette, "lists_scrolled").child(
                    div()
                        .flex()
                        .gap_6()
                        .child(panel("uniform_list", uniform.into_any_element()))
                        .child(panel("list", variable.into_any_element())),
                )
            })
        },
    )
}

/// Where the button that the "states" scene hovers and presses is, in the window.
const STATES_BUTTON: gpui::Point<gpui::Pixels> = point(px(236.), px(92.));

pub(crate) fn states() -> SceneSpec {
    SceneSpec::new(
        "states",
        "Interaction states, one per frame, driven by real mouse and keyboard events. A card \
         holds a button; hovering the button also hovers the card, whose border turns accent \
         and whose \"more\" dot appears. Frames: \"normal\"; \"hover\", the button lighter; \
         \"active\", the mouse pressed on the button, filled with the accent color; and \
         \"focus_visible\", after the mouse is released and moved away and a key is pressed, \
         the text field focused by keyboard, its 2 px border turned accent without moving \
         its text. A disabled button stays \
         the same in every frame.",
        size(px(560.), px(300.)),
        |palette, _, cx| {
            let palette = *palette;
            cx.new(|cx| States {
                palette,
                field: cx.focus_handle().tab_index(1).tab_stop(true),
            })
            .into()
        },
    )
    .with_frames(vec![
        Frame::new("normal", |_| Ok(())),
        Frame::new("hover", |frame| frame.move_mouse(STATES_BUTTON)),
        Frame::new("active", |frame| frame.mouse_down(STATES_BUTTON)),
        Frame::new("focus_visible", |frame| {
            frame.mouse_up(STATES_BUTTON)?;
            frame.move_mouse(point(px(4.), px(4.)))?;
            frame.press_key("tab")?;
            frame.update_window(|window, cx| window.focus_next(cx))
        }),
    ])
}

struct States {
    palette: Palette,
    field: FocusHandle,
}

impl Render for States {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        let at = |x: f32, y: f32| div().absolute().left(px(x)).top(px(y));
        let row_label = |y: f32, text: &'static str| at(16., y).child(label(&palette, text));
        let button = div()
            .id("button")
            .w(px(120.))
            .h(px(32.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border)
            .hover(|style| style.bg(palette.raised).border_color(palette.accent))
            .active(|style| style.bg(palette.accent).text_color(palette.accent_text))
            .child("Button");
        let card = at(160., 60.)
            .id("card")
            .group("card")
            .w(px(240.))
            .h(px(64.))
            .p_4()
            .flex()
            .items_center()
            .justify_between()
            .rounded_lg()
            .border_1()
            .border_color(palette.border)
            .group_hover("card", |style| style.border_color(palette.accent))
            .child(button)
            .child(
                div()
                    .size(px(10.))
                    .rounded_full()
                    .bg(palette.accent)
                    .invisible()
                    .group_hover("card", |style| style.visible()),
            );
        let field = at(160., 148.)
            .id("field")
            .track_focus(&self.field)
            .w(px(240.))
            .h(px(32.))
            .px_2()
            .flex()
            .items_center()
            .rounded_md()
            .bg(palette.background)
            .border_2()
            .border_color(palette.border)
            .focus_visible(|style| style.border_color(palette.accent))
            .text_color(palette.muted_text)
            .child("Text field");
        let disabled = at(160., 208.)
            .w(px(120.))
            .h(px(32.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border)
            .opacity(0.5)
            .child("Disabled");
        div()
            .relative()
            .size_full()
            .child(scene_root(&palette, "states"))
            .child(row_label(84., "hover / active"))
            .child(row_label(156., "focus visible"))
            .child(row_label(216., "disabled"))
            .child(card)
            .child(field)
            .child(disabled)
    }
}

pub(crate) fn animation_frames() -> SceneSpec {
    SceneSpec::new(
        "animation_frames",
        "Animations captured at 0, 250, 500 and 1000 ms of a one second animation, with the \
         clock advanced by the test scheduler. Rows: a box moving 300 px right with ease-in-out \
         easing (at 250 ms it has moved less than a quarter of the way, at 500 ms exactly half); \
         a box fading in from transparent; a box growing from 20 to 120 px wide; and an arrow \
         turning clockwise a full circle, pointing right, down, left and right again in the \
         four frames. At 1000 ms every animation is at its end state.",
        size(px(560.), px(300.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let duration = Duration::from_secs(1);
                let track = |name: &'static str, content: AnyElement| {
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(80.)).flex_none().child(label(&palette, name)))
                        .child(
                            div()
                                .relative()
                                .w(px(400.))
                                .h(px(40.))
                                .bg(palette.surface)
                                .child(content),
                        )
                };
                let block = || div().absolute().top(px(8.)).h(px(24.)).bg(palette.accent);
                scene_root(&palette, "animation_frames")
                    .child(track(
                        "move",
                        block()
                            .w(px(24.))
                            .with_animation(
                                "move",
                                Animation::new(duration).with_easing(ease_in_out),
                                |block, delta| block.left(px(8. + 300. * delta)),
                            )
                            .into_any_element(),
                    ))
                    .child(track(
                        "fade",
                        block()
                            .left(px(8.))
                            .w(px(120.))
                            .with_animation("fade", Animation::new(duration), |block, delta| {
                                block.opacity(delta)
                            })
                            .into_any_element(),
                    ))
                    .child(track(
                        "grow",
                        block()
                            .left(px(8.))
                            .with_animation("grow", Animation::new(duration), |block, delta| {
                                block.w(px(20. + 100. * delta))
                            })
                            .into_any_element(),
                    ))
                    .child(track(
                        "rotate",
                        div()
                            .absolute()
                            .left(px(8.))
                            .top(px(4.))
                            .child(
                                svg()
                                    .data(images::POINTER_SVG)
                                    .size(px(32.))
                                    .text_color(palette.accent)
                                    .with_animation(
                                        "rotate",
                                        Animation::new(duration),
                                        |icon, delta| {
                                            icon.with_transformation(Transformation::rotate(
                                                percentage(delta),
                                            ))
                                        },
                                    ),
                            )
                            .into_any_element(),
                    ))
            })
        },
    )
    .with_frames(vec![
        Frame::new("0ms", |_| Ok(())),
        Frame::new("250ms", |frame| {
            frame.advance_clock(Duration::from_millis(250));
            Ok(())
        }),
        Frame::new("500ms", |frame| {
            frame.advance_clock(Duration::from_millis(250));
            Ok(())
        }),
        Frame::new("1000ms", |frame| {
            frame.advance_clock(Duration::from_millis(500));
            Ok(())
        }),
    ])
}
