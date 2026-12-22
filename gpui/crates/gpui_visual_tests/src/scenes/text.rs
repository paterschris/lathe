//! Scenes of text: sizes, contrast, positioning, shaping, wrapping and decorations.

use std::ops::Range;

use gpui::{
    AnyElement, Font, FontFeatures, FontStyle, FontWeight, HighlightStyle, Hsla, IntoElement,
    ParentElement as _, SharedString, Styled as _, StyledText, UnderlineStyle, div, font, px, rgb,
    size,
};

use crate::{
    cells::{header_row, label, labeled_row, painted, scene_root},
    render::{MONO_FONT, UI_FONT, fallback_fonts},
    scene::{Palette, SceneSpec, element_view},
};

/// The bundled font family whose glyphs for "A" and "m" are color glyphs. It has no other
/// glyphs.
const COLOR_FONT: &str = "GpuiTestColor";
/// The bundled font family whose Bold face covers "m" and "x", and Regular face only "m".
const FALLBACK_FONT: &str = "GpuiTestFallback";

/// A font of `family` with `weight` and `style`.
fn face(family: &'static str, weight: FontWeight, style: FontStyle) -> Font {
    Font {
        weight,
        style,
        ..font(family)
    }
}

/// A font of `family` that falls back to `fallbacks`, then to the fallbacks of all scenes, for
/// characters it lacks.
fn with_fallbacks(family: &'static str, fallbacks: &[&str]) -> Font {
    Font {
        fallbacks: Some(fallback_fonts(fallbacks)),
        ..font(family)
    }
}

/// Text in scripts that IBM Plex Sans lacks, which the bundled Noto fonts draw, labelled with
/// what each sample shows. The `text_scripts` scene draws them, and a test checks that no
/// character in them falls through to [`crate::TOFU_FONT`].
pub const SCRIPT_SAMPLES: [(&str, &str); 10] = [
    ("Hebrew, RTL", "שלום עולם"),
    ("Arabic, joined", "مرحبا بالعالم"),
    ("Arabic, isolated", "م ر ح ب ا"),
    ("RTL with Latin", "Hello שלום 123 world"),
    ("Arabic with digits", "العدد 42 مكتوب"),
    ("Devanagari", "नमस्ते दुनिया"),
    ("Chinese", "你好，世界。排版测试"),
    ("Japanese", "こんにちは、世界。カタカナと漢字"),
    ("Korean", "안녕하세요, 세계"),
    ("CJK with Latin", "GPUI 渲染测试 Rendering テスト 123"),
];

/// Paragraphs that wrap in the `text_scripts` scene, labelled like [`SCRIPT_SAMPLES`].
pub const WRAPPED_SCRIPT_SAMPLES: [(&str, &str); 2] = [
    (
        "Chinese, wrapped",
        "这是一段用于测试自动换行的中文文本，每个汉字之间都可以断行。",
    ),
    (
        "Arabic, wrapped",
        "هذا نص عربي طويل لاختبار التفاف الأسطر من اليمين إلى اليسار",
    ),
];

pub(crate) fn text_scripts() -> SceneSpec {
    SceneSpec::new(
        "text_scripts",
        "Text in scripts beyond Latin, drawn by the bundled Noto fonts through font fallback \
         from IBM Plex Sans, at 20 px. Hebrew and Arabic must read right to left, with Arabic \
         letters joined into words (the isolated row shows the same letters apart); Latin \
         words and digits inside right-to-left text keep their left-to-right order; Devanagari \
         vowel signs attach to their consonants, and the conjunct in नमस्ते is one cluster; \
         Chinese, Japanese and Korean glyphs share a baseline with Latin text. Below, a \
         Chinese paragraph wraps between any two characters, and an Arabic paragraph wraps at \
         spaces with its lines in reading order: the first line holds the paragraph's first \
         words, هذا نص, at its right end. The last row holds Private Use Area \
         characters, which no bundled font covers, so they must show as crossed boxes, never \
         in a font from the machine.",
        size(px(760.), px(620.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let rows = SCRIPT_SAMPLES.map(|(name, sample)| {
                    labeled_row(&palette, name, div().text_size(px(20.)).child(sample))
                });
                let wrapped = labeled_row(
                    &palette,
                    "wrapped",
                    div()
                        .flex()
                        .gap_4()
                        .items_start()
                        .children(WRAPPED_SCRIPT_SAMPLES.map(|(_, sample)| {
                            div()
                                .w(px(200.))
                                .p_1()
                                .bg(palette.surface)
                                .text_size(px(16.))
                                .child(sample)
                        })),
                );
                let missing = labeled_row(
                    &palette,
                    "not covered",
                    div()
                        .text_size(px(20.))
                        .child("private use \u{E000}\u{E001}, \u{F0000}\u{F0001}"),
                );
                scene_root(&palette, "text_scripts")
                    .gap_2()
                    .children(rows)
                    .child(wrapped)
                    .child(missing)
            })
        },
    )
}

pub(crate) fn text_sizes() -> SceneSpec {
    SceneSpec::new(
        "text_sizes",
        "The same sample, \"Hxbg 0Oo1lI\", at sizes from 8 to 48 px (rows) in four faces of \
         the bundled fonts (columns): IBM Plex Sans Regular, IBM Plex Sans SemiBold Italic, \
         Lilex Regular and Lilex Bold. The sample shows the x-height, descenders and the \
         characters that are easy to confuse. Glyph shapes come from each platform's rasterizer, \
         so stem darkness and hinting differ between platforms; sizes, weights, slants and \
         spacing must not.",
        size(px(1600.), px(620.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let faces = [
                    (
                        "Plex Regular",
                        face(UI_FONT, FontWeight::NORMAL, FontStyle::Normal),
                    ),
                    (
                        "Plex SemiBold Italic",
                        face(UI_FONT, FontWeight::SEMIBOLD, FontStyle::Italic),
                    ),
                    (
                        "Lilex Regular",
                        face(MONO_FONT, FontWeight::NORMAL, FontStyle::Normal),
                    ),
                    (
                        "Lilex Bold",
                        face(MONO_FONT, FontWeight::BOLD, FontStyle::Normal),
                    ),
                ];
                let column_width = px(350.);
                let header =
                    header_row(&palette, faces.iter().map(|(name, _)| *name), column_width);
                let rows = [8., 9., 10., 11., 12., 13., 14., 16., 20., 32., 48.].map(|text_size| {
                    labeled_row(
                        &palette,
                        format!("{text_size} px"),
                        div().flex().gap_4().children(faces.iter().map(|(_, face)| {
                            div()
                                .w(column_width)
                                .flex_none()
                                .whitespace_nowrap()
                                .font(face.clone())
                                .text_size(px(text_size))
                                .child("Hxbg 0Oo1lI")
                        })),
                    )
                });
                scene_root(&palette, "text_sizes")
                    .gap_2()
                    .child(header)
                    .children(rows)
            })
        },
    )
}

pub(crate) fn text_contrast() -> SceneSpec {
    SceneSpec::new(
        "text_contrast",
        "A sentence in foreground colors from full contrast to low contrast against the \
         backdrop (rows), at 11, 13 and 16 px in IBM Plex Sans and 13 px in Lilex (columns). \
         The last rows draw colored text and text on an accent background. Platforms apply \
         different gamma and contrast to text, so the same color may look lighter or heavier on \
         one platform; each row must still be lighter or heavier than the next in the same \
         order everywhere, and no text may vanish or show colored fringes on the dark backdrop.",
        size(px(1040.), px(360.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let grays: [u32; 5] = match palette.backdrop {
                    crate::Backdrop::Light => [0x000000, 0x333333, 0x555555, 0x777777, 0x999999],
                    crate::Backdrop::Dark => [0xffffff, 0xcccccc, 0xaaaaaa, 0x888888, 0x666666],
                };
                let red: u32 = match palette.backdrop {
                    crate::Backdrop::Light => 0xdc2626,
                    crate::Backdrop::Dark => 0xf87171,
                };
                let mut colors: Vec<(String, Hsla, Option<Hsla>)> = grays
                    .iter()
                    .map(|gray| (format!("#{gray:06x}"), rgb(*gray).into(), None))
                    .collect();
                colors.push(("accent".into(), palette.accent, None));
                colors.push((format!("#{red:06x}"), rgb(red).into(), None));
                colors.push((
                    "on accent".into(),
                    palette.accent_text,
                    Some(palette.accent),
                ));
                let columns: [(&str, &'static str, f32, &str); 4] = [
                    ("Plex 11", UI_FONT, 11., "The quick brown fox jumps over"),
                    ("Plex 13", UI_FONT, 13., "The quick brown fox jumps over"),
                    ("Plex 16", UI_FONT, 16., "The quick brown fox jumps"),
                    ("Lilex 13", MONO_FONT, 13., "fn main() { let x = 1; }"),
                ];
                let column_width = px(210.);
                let header = header_row(
                    &palette,
                    columns.iter().map(|(name, ..)| *name),
                    column_width,
                );
                let rows = colors.into_iter().map(|(name, color, background)| {
                    labeled_row(
                        &palette,
                        name,
                        div().flex().gap_4().children(columns.iter().map(
                            move |(_, family, text_size, sample)| {
                                let cell = div()
                                    .w(column_width)
                                    .flex_none()
                                    .px_1()
                                    .py_0p5()
                                    .line_height(px(24.))
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .font_family(*family)
                                    .text_size(px(*text_size))
                                    .text_color(color)
                                    .child(*sample);
                                match background {
                                    Some(background) => cell.bg(background),
                                    None => cell,
                                }
                            },
                        )),
                    )
                });
                scene_root(&palette, "text_contrast")
                    .gap_2()
                    .child(header)
                    .children(rows)
            })
        },
    )
}

pub(crate) fn text_subpixel() -> SceneSpec {
    SceneSpec::new(
        "text_subpixel",
        "The word \"illusion|\" placed at fractional horizontal offsets from 4 px right of a one \
         device pixel wide reference line (rows: 0 to 0.875 px in eighths), in IBM Plex Sans and Lilex at \
         13 px. Text systems that position glyphs at subpixel offsets move the word smoothly \
         from row to row; others jump by whole pixels. Every row must show the same glyph \
         shapes and spacing, and no glyph may be cut off or doubled.",
        size(px(560.), px(440.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let offsets = [0., 0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875];
                let header = header_row(&palette, ["Plex 13", "Lilex 13"], px(160.));
                let rows = offsets.map(|offset| {
                    labeled_row(
                        &palette,
                        format!("+{offset}"),
                        div()
                            .flex()
                            .gap_4()
                            .children([UI_FONT, MONO_FONT].map(|family| {
                                let tick = palette.tick;
                                div()
                                    .relative()
                                    .w(px(160.))
                                    .h(px(36.))
                                    .flex_none()
                                    .bg(palette.surface)
                                    .child(
                                        div()
                                            .absolute()
                                            .left(px(8.))
                                            .top_0()
                                            .h_full()
                                            .w(px(1.))
                                            .child(painted(move |bounds, window, _| {
                                                let hairline = px(1. / window.scale_factor());
                                                window.paint_quad(gpui::fill(
                                                    gpui::Bounds {
                                                        origin: bounds.origin,
                                                        size: size(hairline, bounds.size.height),
                                                    },
                                                    tick,
                                                ));
                                            })),
                                    )
                                    .child(
                                        div()
                                            .absolute()
                                            .left(px(12. + offset))
                                            .top(px(8.))
                                            .font_family(family)
                                            .text_size(px(13.))
                                            .whitespace_nowrap()
                                            .child("illusion|"),
                                    )
                            })),
                    )
                });
                scene_root(&palette, "text_subpixel")
                    .gap_2()
                    .child(header)
                    .children(rows)
            })
        },
    )
}

pub(crate) fn text_baselines() -> SceneSpec {
    SceneSpec::new(
        "text_baselines",
        "Text of mixed sizes and fonts in one row: 10 px Plex, 16 px Lilex, 32 px Plex \
         SemiBold, 20 px Plex Italic, then a 24 px box. Rows set the cross-axis alignment. With \
         baseline alignment the text must share one baseline; with start, center and end \
         alignment the items' tops, centers or bottoms line up instead. Below, a paragraph \
         wraps at a fixed width with line heights of 1, 1.25, 1.5, 2 and 24 px: each box's \
         height is its line count times the line height, and the text sits in the middle of \
         each line.",
        size(px(980.), px(560.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let items = || {
                    [
                        div().font_family(UI_FONT).text_size(px(10.)).child("Small"),
                        div()
                            .font_family(MONO_FONT)
                            .text_size(px(16.))
                            .child("Mono"),
                        div()
                            .font_family(UI_FONT)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(32.))
                            .child("Large"),
                        div()
                            .font_family(UI_FONT)
                            .italic()
                            .text_size(px(20.))
                            .child("Italic"),
                        div().size(px(24.)).bg(palette.accent),
                    ]
                };
                let alignments: [(&str, fn(gpui::Div) -> gpui::Div); 4] = [
                    ("baseline", |row| row.items_baseline()),
                    ("start", |row| row.items_start()),
                    ("center", |row| row.items_center()),
                    ("end", |row| row.items_end()),
                ];
                let alignment_rows = alignments.map(|(name, align)| {
                    labeled_row(
                        &palette,
                        name,
                        align(div().flex().gap_3().bg(palette.surface).px_2()).children(items()),
                    )
                });
                let line_heights: [(&str, gpui::DefiniteLength); 5] = [
                    ("1", gpui::relative(1.)),
                    ("1.25", gpui::relative(1.25)),
                    ("1.5", gpui::relative(1.5)),
                    ("2", gpui::relative(2.)),
                    ("24 px", px(24.).into()),
                ];
                let paragraphs = labeled_row(
                    &palette,
                    "line height",
                    div()
                        .flex()
                        .gap_3()
                        .items_start()
                        .children(line_heights.map(|(name, line_height)| {
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(label(&palette, name))
                                .child(
                                    div()
                                        .w(px(110.))
                                        .bg(palette.surface)
                                        .text_size(px(13.))
                                        .line_height(line_height)
                                        .child("Wrapping text across three short lines here"),
                                )
                        })),
                );
                scene_root(&palette, "text_baselines")
                    .children(alignment_rows)
                    .child(paragraphs)
            })
        },
    )
}

pub(crate) fn text_shaping() -> SceneSpec {
    SceneSpec::new(
        "text_shaping",
        "Shaping features with the bundled fonts. Rows: Lilex programming ligatures, which \
         join \"=>\", \"!=\" and the like into single glyphs; the same with the `calt` feature \
         off, which must show the characters separately; GpuiTestColor, whose \"A\" is a red \
         color glyph and whose \"m\" is blank, with \"b\" falling back to Lilex in the text \
         color; \
         GpuiTestColor falling back to GpuiTestFallback, whose Bold face alone has an \"x\"; \
         combining accents next to the same letters precomposed, which must look identical; \
         kerning pairs in IBM Plex Sans; and one line mixing fonts, weights and slants, whose \
         runs must share a baseline.",
        size(px(900.), px(520.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let ligatures = "=> != === -> <= >= :: |> www <!-- -->";
                let rows: Vec<(&str, AnyElement)> = vec![
                    (
                        "ligatures",
                        div()
                            .font_family(MONO_FONT)
                            .text_size(px(18.))
                            .child(ligatures)
                            .into_any_element(),
                    ),
                    (
                        "ligatures off",
                        div()
                            .font(Font {
                                features: FontFeatures::disable_ligatures(),
                                ..font(MONO_FONT)
                            })
                            .text_size(px(18.))
                            .child(ligatures)
                            .into_any_element(),
                    ),
                    (
                        "color glyphs",
                        div()
                            .flex()
                            .gap_4()
                            .items_baseline()
                            .children([16., 32., 48.].map(|text_size| {
                                div()
                                    .font(with_fallbacks(COLOR_FONT, &[MONO_FONT]))
                                    .text_size(px(text_size))
                                    .child("AmbAm")
                            }))
                            .into_any_element(),
                    ),
                    (
                        "face fallback",
                        div()
                            .flex()
                            .gap_4()
                            .children([FontWeight::NORMAL, FontWeight::BOLD].map(|weight| {
                                div()
                                    .font(Font {
                                        weight,
                                        ..with_fallbacks(COLOR_FONT, &[FALLBACK_FONT])
                                    })
                                    .text_size(px(32.))
                                    .child("Amxm")
                            }))
                            .into_any_element(),
                    ),
                    (
                        "combining marks",
                        div()
                            .flex()
                            .gap_6()
                            .text_size(px(24.))
                            .child("e\u{301} n\u{303} a\u{308} o\u{302}\u{323}")
                            .child("é ñ ä ộ")
                            .into_any_element(),
                    ),
                    (
                        "kerning",
                        div()
                            .text_size(px(28.))
                            .child("AVATAR Ty To Wa LT P.")
                            .into_any_element(),
                    ),
                    ("mixed runs", mixed_runs(&palette).into_any_element()),
                ];
                scene_root(&palette, "text_shaping").children(
                    rows.into_iter()
                        .map(|(name, element)| labeled_row(&palette, name, element)),
                )
            })
        },
    )
}

/// One line of text in runs of different fonts, weights, slants and sizes.
fn mixed_runs(palette: &Palette) -> impl IntoElement {
    let runs: [(&str, &'static str, FontWeight, FontStyle); 4] = [
        ("Plex ", UI_FONT, FontWeight::NORMAL, FontStyle::Normal),
        ("Lilex ", MONO_FONT, FontWeight::NORMAL, FontStyle::Normal),
        ("bold ", UI_FONT, FontWeight::BOLD, FontStyle::Normal),
        ("italic", MONO_FONT, FontWeight::NORMAL, FontStyle::Italic),
    ];
    let text: String = runs.iter().map(|(text, ..)| *text).collect();
    let mut start = 0;
    let highlights: Vec<(Range<usize>, HighlightStyle)> = runs
        .iter()
        .map(|(text, family, weight, style)| {
            let range = start..start + text.len();
            start = range.end;
            let highlight = HighlightStyle {
                font_weight: Some(*weight),
                font_style: Some(*style),
                color: (*family == MONO_FONT).then_some(palette.accent),
                ..HighlightStyle::default()
            };
            (range, highlight)
        })
        .collect();
    div()
        .text_size(px(20.))
        .child(StyledText::new(SharedString::from(text)).with_highlights(highlights))
}

pub(crate) fn text_wrap() -> SceneSpec {
    SceneSpec::new(
        "text_wrap",
        "Text in 180 px boxes. Cards: a paragraph wrapping at word boundaries; a word longer \
         than the box, which must break inside the word; truncation with an ellipsis at the \
         end, at the start and in the middle; two lines clamped with an ellipsis; a line that \
         doesn't wrap and is clipped; tab stops in Lilex, where each column of letters must \
         line up; a selection highlight across a line break; and right and center alignment. \
         Line breaks fall at the same words on every platform unless the fonts' advances \
         differ, which they must not, since the fonts are bundled. Across scale factors, \
         breaks may move by a letter where a glyph ends within a fraction of a pixel of the \
         box's edge: the 1 px border stays one device pixel at 1.25x and 1.5x, so the content \
         box is slightly wider there (170.4 and 170.67 px instead of 170). In the long word this \
         puts the break after \"expialidoc\" at 1x, 1.25x and 2x but after \"expialidoci\" at 1.5x.",
        size(px(860.), px(472.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                let paragraph = "The quick brown fox jumps over the lazy dog near the riverbank.";
                let card = |name: &'static str, content: AnyElement| {
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(label(&palette, name))
                        .child(
                            div()
                                .w(px(180.))
                                .p_1()
                                .bg(palette.surface)
                                .border_1()
                                .border_color(palette.border)
                                .child(content),
                        )
                };
                let selection_text = "Select across the line break here";
                let cards = [
                    card("wrap", div().child(paragraph).into_any_element()),
                    card(
                        "long word",
                        div()
                            .child("Supercalifragilisticexpialidocious_and_even_longer")
                            .into_any_element(),
                    ),
                    card(
                        "ellipsis end",
                        div().truncate().child(paragraph).into_any_element(),
                    ),
                    card(
                        "ellipsis start",
                        div()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis_start()
                            .child(paragraph)
                            .into_any_element(),
                    ),
                    card(
                        "ellipsis middle",
                        div()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis_middle()
                            .child(paragraph)
                            .into_any_element(),
                    ),
                    card(
                        "clamp 2 lines",
                        div()
                            .line_clamp(2)
                            .text_ellipsis()
                            .child(paragraph)
                            .into_any_element(),
                    ),
                    card(
                        "nowrap, clipped",
                        div()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(paragraph)
                            .into_any_element(),
                    ),
                    card(
                        "tab stops",
                        div()
                            .font_family(MONO_FONT)
                            .child("a\tbb\tccc\nddd\te\tf\n\tindented")
                            .into_any_element(),
                    ),
                    card(
                        "selection",
                        div()
                            .child(StyledText::new(selection_text).with_highlights([(
                                7..31,
                                HighlightStyle {
                                    background_color: Some(palette.selection),
                                    ..HighlightStyle::default()
                                },
                            )]))
                            .into_any_element(),
                    ),
                    card(
                        "right aligned",
                        div().text_right().child(paragraph).into_any_element(),
                    ),
                    card(
                        "centered",
                        div().text_center().child(paragraph).into_any_element(),
                    ),
                ];
                scene_root(&palette, "text_wrap").child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_4()
                        .items_start()
                        .children(cards),
                )
            })
        },
    )
}

pub(crate) fn text_decorations() -> SceneSpec {
    SceneSpec::new(
        "text_decorations",
        "Decorations on text at 13 and 20 px (columns). Rows: a solid underline; a 2 px wavy \
         underline in red; a strikethrough; background highlights over parts of a line that \
         change color and weight inside the highlight, which must be one continuous highlight \
         per range; an underline spanning a change to bold, which must be one continuous line; \
         and a background behind a whole element's text. Underlines sit below the baseline \
         without touching descenders' bottoms by more than their thickness; strikethroughs \
         cross the x-height's middle.",
        size(px(980.), px(400.)),
        |palette, _, cx| {
            let palette = *palette;
            element_view(cx, move |_, _| {
                type Decorate = fn(gpui::Div, &Palette, f32) -> AnyElement;
                let rows: [(&str, Decorate); 6] = [
                    ("underline", |cell, _, _| {
                        cell.underline()
                            .child("Typography quickly jumps")
                            .into_any_element()
                    }),
                    ("wavy underline", |cell, _, _| {
                        cell.underline()
                            .text_decoration_wavy()
                            .text_decoration_2()
                            .text_decoration_color(rgb(0xef4444))
                            .child("Typography quickly jumps")
                            .into_any_element()
                    }),
                    ("strikethrough", |cell, _, _| {
                        cell.line_through()
                            .child("Typography quickly jumps")
                            .into_any_element()
                    }),
                    ("highlights across runs", |cell, palette, _| {
                        let code = "let value = compute(input, 42);";
                        cell.font_family(MONO_FONT)
                            .child(StyledText::new(code).with_highlights(code_highlights(palette)))
                            .into_any_element()
                    }),
                    ("underline across runs", |cell, palette, text_size| {
                        let text = "plain then bold text";
                        let underline = UnderlineStyle {
                            thickness: px((text_size / 13.).round()),
                            color: Some(palette.accent),
                            wavy: false,
                        };
                        cell.child(StyledText::new(text).with_highlights([
                            (
                                0..11,
                                HighlightStyle {
                                    underline: Some(underline),
                                    ..HighlightStyle::default()
                                },
                            ),
                            (
                                11..20,
                                HighlightStyle {
                                    underline: Some(underline),
                                    font_weight: Some(FontWeight::BOLD),
                                    ..HighlightStyle::default()
                                },
                            ),
                        ]))
                        .into_any_element()
                    }),
                    ("text background", |cell, palette, _| {
                        cell.text_bg(palette.selection)
                            .child("Typography quickly jumps")
                            .into_any_element()
                    }),
                ];
                let column_width = px(380.);
                let rows = rows.map(|(name, decorate)| {
                    labeled_row(
                        &palette,
                        name,
                        div().flex().gap_4().children([13., 20.].map(|text_size| {
                            let cell = div()
                                .w(column_width)
                                .flex_none()
                                .whitespace_nowrap()
                                .text_size(px(text_size));
                            decorate(cell, &palette, text_size)
                        })),
                    )
                });
                scene_root(&palette, "text_decorations")
                    .gap_4()
                    .child(header_row(&palette, ["13 px", "20 px"], column_width))
                    .children(rows)
            })
        },
    )
}

/// Highlights for `let value = compute(input, 42);`: syntax colors, with background
/// highlights that start and end inside colored runs.
fn code_highlights(palette: &Palette) -> Vec<(Range<usize>, HighlightStyle)> {
    let color = |color: Hsla| HighlightStyle {
        color: Some(color),
        ..HighlightStyle::default()
    };
    let syntax = palette.syntax;
    vec![
        (0..3, color(syntax.keyword)),
        (
            4..9,
            HighlightStyle {
                background_color: Some(palette.selection),
                ..HighlightStyle::default()
            },
        ),
        (
            12..19,
            HighlightStyle {
                color: Some(syntax.function),
                font_weight: Some(FontWeight::BOLD),
                background_color: Some(palette.selection),
                ..HighlightStyle::default()
            },
        ),
        (
            19..25,
            HighlightStyle {
                background_color: Some(palette.selection),
                ..HighlightStyle::default()
            },
        ),
        (27..29, color(syntax.number)),
    ]
}
