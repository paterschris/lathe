//! Text shaping behavior that every platform's text system must share.
//!
//! These tests run against [`gpui_platform::current_text_system`]: CoreText on macOS,
//! DirectWrite on Windows and cosmic-text on Linux. They load only fonts bundled in the
//! repository, because system fonts differ between machines.

use anyhow::{Context as _, Result};
use gpui::{
    FallbackFontClass, Font, FontFallbacks, FontFeatures, FontId, FontMetrics, FontRun, FontStyle,
    FontWeight, GlyphId, LineLayout, MissingGlyph, MissingGlyphSink, Pixels, PlatformTextSystem,
    RenderGlyphParams, SharedString, SvgRenderer, SvgTextFont, TextRun, TextSystem,
    WindowTextSystem, font, px,
};
use std::{
    borrow::Cow,
    mem,
    sync::{Arc, Mutex},
};

const VARIABLE_FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestVariable.ttf");
/// A weight axis from 100 to 900 and no named instances; covers "m" and "l".
#[cfg(not(target_os = "windows"))]
const WEIGHT_AXIS_FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestWeightAxis.ttf");
const IBM_PLEX: &[u8] =
    include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf");
const NOTO_ARABIC: &[u8] =
    include_bytes!("../../gpui_visual_tests/fonts/noto/NotoSansArabic-Regular.ttf");
const NOTO_HEBREW: &[u8] =
    include_bytes!("../../gpui_visual_tests/fonts/noto/NotoSansHebrew-Regular.ttf");
const LILEX: &[u8] = include_bytes!("../../../assets/fonts/lilex/Lilex-Regular.ttf");
const LILEX_BOLD: &[u8] = include_bytes!("../../../assets/fonts/lilex/Lilex-Bold.ttf");
const FEATURES_FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestFeatures.ttf");
/// Covers "A" and "m" but not "b", with ascent 800 and descent 200 at 1000 units per em.
const COLOR_FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestColor.ttf");
/// Covers "A" with a COLRv1 color glyph that also has a plain outline.
const COLOR_V1_FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestColorV1.ttf");
/// Both faces cover "m" and "y", with a different glyph ID for "y"; only Bold covers "x".
const FALLBACK_REGULAR: &[u8] =
    include_bytes!("../../gpui/test_fonts/GpuiTestFallback-Regular.ttf");
const FALLBACK_BOLD: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestFallback-Bold.ttf");
/// Maps printable ASCII and the Private Use Area to one glyph with only a format 13 `cmap`
/// subtable. See `crates/gpui/test_fonts/make_test_format_13_font.py`.
const FORMAT_13_FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestFormat13.ttf");
/// Has a glyph for "x" but none for "m", and 1024 units per em. See
/// `crates/gpui/test_fonts/make_test_without_m_font.py`.
const WITHOUT_M_FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestWithoutM.ttf");

/// Whether a text system applies an OpenType feature when the font doesn't mention it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FeatureDefault {
    /// Applied by default. Some text systems can't turn it off, so setting it to 0 isn't checked.
    Required,
    /// Applied by default and turned off by setting it to 0.
    On,
    /// Applied only when set to 1.
    Off,
}

/// The features `GpuiTestFeatures` implements, each changing only the letter next to it. See
/// `crates/gpui/test_fonts/make_test_features_font.py`.
const OPENTYPE_FEATURES: &[(&str, char, FeatureDefault)] = &[
    ("ccmp", 'a', FeatureDefault::Required),
    ("locl", 'b', FeatureDefault::Required),
    ("rlig", 'c', FeatureDefault::Required),
    ("rvrn", 'd', FeatureDefault::Required),
    ("calt", 'e', FeatureDefault::On),
    ("clig", 'f', FeatureDefault::On),
    ("liga", 'g', FeatureDefault::On),
    ("rclt", 'h', FeatureDefault::Required),
    ("dlig", 'i', FeatureDefault::Off),
    ("smcp", 'j', FeatureDefault::Off),
    ("ss01", 'k', FeatureDefault::Off),
    ("salt", 'l', FeatureDefault::Off),
    ("swsh", 'm', FeatureDefault::Off),
    ("onum", 'n', FeatureDefault::Off),
    ("zero", 'o', FeatureDefault::Off),
    ("kern", 'p', FeatureDefault::Required),
    ("mark", 'q', FeatureDefault::Required),
    ("mkmk", 'r', FeatureDefault::Required),
    ("curs", 's', FeatureDefault::Required),
    ("dist", 't', FeatureDefault::Required),
    ("abvm", 'u', FeatureDefault::Required),
    ("blwm", 'v', FeatureDefault::Required),
];

/// Every character with Bidi_Class=B, which starts a new bidirectional paragraph.
const PARAGRAPH_SEPARATORS: &[char] = &[
    '\u{000a}', '\u{000d}', '\u{001c}', '\u{001d}', '\u{001e}', '\u{0085}', '\u{2029}',
];

#[test]
fn svg_uses_fonts_registered_on_the_shared_text_system() -> Result<()> {
    let system = Arc::new(TextSystem::new(gpui_platform::current_text_system()));
    let renderer = SvgRenderer::new(Arc::new(()), system.clone());
    system.add_fonts(vec![
        Cow::Borrowed(COLOR_FONT),
        Cow::Borrowed(FORMAT_13_FONT),
    ])?;
    let font = SvgTextFont {
        family: "Missing Family, GpuiTestFormat13",
        weight: "normal",
        style: "normal",
        size: 20.,
    };
    let advance = renderer.measure_text_width("iW", &font)?;
    // Both glyphs in GpuiTestFormat13 advance 600 units per 1000-unit em.
    assert!((advance - 24.).abs() < 0.01, "measured {advance}px");
    let stack = SvgTextFont {
        family: "GpuiTestColor, GpuiTestFormat13",
        ..font
    };
    let advance = renderer.measure_text_width("b", &stack)?;
    assert!(
        (advance - 12.).abs() < 0.01,
        "fallback measured {advance}px"
    );
    Ok(())
}

#[test]
fn variable_font_draws_bold_with_its_bold_instance() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(VARIABLE_FONT)])?;
    let family = "GpuiTestVariable";
    let regular = text_system.font_id(&font(family))?;
    let bold = text_system.font_id(&Font {
        weight: FontWeight::BOLD,
        ..font(family)
    })?;
    assert_ne!(regular, bold);

    let (regular_width, bold_width) = (
        ink_width(&*text_system, regular, 'l')?,
        ink_width(&*text_system, bold, 'l')?,
    );
    assert!(
        bold_width > regular_width,
        "bold stem {bold_width} should be wider than regular stem {regular_width}"
    );

    let layout = text_system.layout_line(
        "thin bold",
        px(16.),
        &[
            FontRun {
                font_id: regular,
                len: 5,
            },
            FontRun {
                font_id: bold,
                len: 4,
            },
        ],
    );
    let font_ids = layout
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter().map(|_| run.font_id))
        .collect::<Vec<_>>();
    assert_eq!(font_ids[..5], [regular; 5]);
    assert_eq!(font_ids[5..], [bold; 4]);
    Ok(())
}

/// A variable font is drawn at a weight between its named instances.
///
/// DirectWrite provides only a variable font's named instances, so this doesn't hold on Windows
/// until #420.
#[cfg(not(target_os = "windows"))]
#[test]
fn variable_font_draws_weights_between_its_named_instances() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(VARIABLE_FONT)])?;

    let widths = [FontWeight::NORMAL, FontWeight(550.), FontWeight::BOLD]
        .into_iter()
        .map(|weight| {
            let font_id = text_system.font_id(&Font {
                weight,
                ..font("GpuiTestVariable")
            })?;
            ink_width(&*text_system, font_id, 'l')
        })
        .collect::<Result<Vec<_>>>()?;
    assert!(
        widths.is_sorted_by(|a, b| a < b),
        "stems at 400, 550 and 700 should widen, got {widths:?}"
    );
    Ok(())
}

/// A variable font without named instances is drawn at the requested weight.
///
/// DirectWrite provides only a variable font's named instances, so this doesn't hold on Windows
/// until #420.
#[cfg(not(target_os = "windows"))]
#[test]
fn variable_font_without_named_instances_draws_the_requested_weight() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(WEIGHT_AXIS_FONT)])?;

    let widths = [FontWeight::THIN, FontWeight::NORMAL, FontWeight::BLACK]
        .into_iter()
        .map(|weight| {
            let font_id = text_system.font_id(&Font {
                weight,
                ..font("GpuiTestWeightAxis")
            })?;
            ink_width(&*text_system, font_id, 'l')
        })
        .collect::<Result<Vec<_>>>()?;
    assert!(
        widths.is_sorted_by(|a, b| a < b),
        "stems at 100, 400 and 900 should widen, got {widths:?}"
    );
    Ok(())
}

/// Text laid out in a variable font is drawn at the requested weight, not only the glyphs looked
/// up in it directly.
#[cfg(not(target_os = "windows"))]
#[test]
fn variable_font_lays_out_text_at_the_requested_weight() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(WEIGHT_AXIS_FONT)])?;

    let widths = [FontWeight::THIN, FontWeight::NORMAL, FontWeight::BLACK]
        .into_iter()
        .map(|weight| {
            let font_id = text_system.font_id(&Font {
                weight,
                ..font("GpuiTestWeightAxis")
            })?;
            let layout = text_system.layout_line("l", px(16.), &[FontRun { font_id, len: 1 }]);
            let run = layout.runs.first().context("no run for 'l'")?;
            assert_eq!(run.font_id, font_id);
            let glyph = run.glyphs.first().context("no glyph for 'l'")?;
            glyph_ink_width(&*text_system, run.font_id, glyph.id)
        })
        .collect::<Result<Vec<_>>>()?;
    assert!(
        widths.is_sorted_by(|a, b| a < b),
        "laid out stems at 100, 400 and 900 should widen, got {widths:?}"
    );
    Ok(())
}

#[cfg(target_vendor = "apple")]
#[test]
fn variable_font_reuses_clamped_weights() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(WEIGHT_AXIS_FONT)])?;
    let select = |weight| {
        text_system.font_id(&Font {
            weight: FontWeight(weight),
            ..font("GpuiTestWeightAxis")
        })
    };
    let thin = select(80.)?;
    assert_eq!(thin, select(90.)?);
    assert_eq!(thin, select(100.)?);
    Ok(())
}

#[cfg(target_vendor = "apple")]
#[test]
fn variable_font_keeps_run_ids_across_feature_changes() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(WEIGHT_AXIS_FONT)])?;
    let primary = Font {
        weight: FontWeight(550.),
        ..font("GpuiTestWeightAxis")
    };
    let first = text_system.font_id(&primary)?;
    let second = text_system.font_id(&Font {
        features: FontFeatures::new([("liga".parse()?, 0)]),
        ..primary
    })?;
    assert_ne!(first, second);
    let runs = [first, second].map(|font_id| FontRun { font_id, len: 1 });
    let layout = text_system.layout_line("ll", px(16.), &runs);
    let ids = layout
        .runs
        .iter()
        .map(|run| run.font_id)
        .collect::<Vec<_>>();
    assert_eq!(ids, [first, second]);
    Ok(())
}

#[cfg(target_vendor = "apple")]
#[test]
fn variable_font_ignores_inverted_weight_bounds() -> Result<()> {
    let mut bytes = WEIGHT_AXIS_FONT.to_vec();
    // In this fixture the first fvar axis is wght. Swap its 16.16 minimum and maximum.
    let axis = bytes.windows(4).position(|tag| tag == b"wght").unwrap();
    let bounds = &mut bytes[axis + 4..axis + 16];
    assert_eq!(bounds[..4], (100_i32 << 16).to_be_bytes());
    assert_eq!(bounds[8..], (900_i32 << 16).to_be_bytes());
    let (minimum, maximum) = bounds.split_at_mut(8);
    minimum[..4].swap_with_slice(maximum);

    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Owned(bytes)])?;
    let regular = text_system.font_id(&font("GpuiTestWeightAxis"))?;
    let bold = text_system.font_id(&Font {
        weight: FontWeight::BOLD,
        ..font("GpuiTestWeightAxis")
    })?;
    assert_eq!(regular, bold);
    Ok(())
}

#[test]
fn combining_marks_are_positioned_over_their_base() -> Result<()> {
    let text_system = text_system_with_ibm_plex()?;
    let layout = layout_text(&*text_system, "v\u{0304}v")?;
    let glyphs = layout
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter())
        .collect::<Vec<_>>();
    assert_eq!(glyphs.len(), 3);
    let base = glyphs[0].position;
    let mark = glyphs[1].position;
    let next = glyphs[2].position;
    assert!(mark.x > base.x);
    assert!(
        mark.x < next.x,
        "combining mark positioned after its base: mark.x={:?}, next.x={:?}",
        mark.x,
        next.x
    );
    Ok(())
}

/// Mixed-direction text reaching the shaper through `shape_text`, which only splits lines on
/// `\n`, once crashed cosmic-text.
#[test]
fn shape_text_with_mixed_direction_paragraphs() -> Result<()> {
    let text_system = Arc::new(TextSystem::new(text_system_with_ibm_plex()?));
    let window_text_system = WindowTextSystem::new(text_system);

    let text: SharedString = "first line\n\u{05d0}\u{001c}A".into();
    let runs = [TextRun {
        len: text.len(),
        font: font("IBM Plex Sans"),
        ..Default::default()
    }];

    let lines = window_text_system.shape_text(text, px(14.), &runs, None, None)?;

    assert_eq!(lines.len(), 2);
    assert_eq!(lines[1].len(), "\u{05d0}\u{001c}A".len());
    assert!(lines[1].width() > Pixels::ZERO);
    Ok(())
}

#[test]
fn proportional_wrapping_and_end_truncation_agree() -> Result<()> {
    use gpui::{IndentAdjustment, LineFragment, TruncateFrom};

    let text_system = Arc::new(TextSystem::new(text_system_with_ibm_plex()?));
    let window_text_system = WindowTextSystem::new(text_system.clone());
    let text: SharedString = "i iW".into();
    let font = font("IBM Plex Sans");
    let size = px(16.);
    let width = px(16.256);
    let runs = [TextRun {
        len: text.len(),
        font: font.clone(),
        ..Default::default()
    }];
    let mut wrapper = text_system.line_wrapper(font, size);

    let shaped = window_text_system.shape_text(text.clone(), size, &runs, Some(width), None)?;
    assert_eq!(shaped[0].row_count(), 3);

    let (truncated, truncated_runs) =
        wrapper.truncate_wrapped_line(text.clone(), width, 2, "…", &runs, TruncateFrom::End);
    assert_ne!(truncated, text);
    assert!(truncated.ends_with('…'));
    let shaped =
        window_text_system.shape_text(truncated, size, &truncated_runs, Some(width), None)?;
    assert_eq!(shaped[0].row_count(), 2);

    let breaks = wrapper
        .wrap_line(
            &[LineFragment::text(&text)],
            width,
            IndentAdjustment::NoIndent,
        )
        .map(|boundary| boundary.ix)
        .collect::<Vec<_>>();
    assert_eq!(breaks, [2, 3]);
    Ok(())
}

#[test]
fn layout_line_with_mixed_direction_paragraphs() -> Result<()> {
    let text_system = text_system_with_ibm_plex()?;

    for separator in PARAGRAPH_SEPARATORS {
        for text in [
            format!("\u{05d0}{separator}A"),
            format!("A{separator}\u{05d0}"),
        ] {
            let layout = layout_text(&*text_system, &text)?;

            assert_eq!(layout.len, text.len(), "{text:?}");
            assert!(layout.width > Pixels::ZERO, "{text:?}");
            assert!(
                layout.runs.iter().any(|run| !run.glyphs.is_empty()),
                "{text:?}"
            );
        }
    }

    Ok(())
}

// Wrapping walks the first glyph of each cluster from left to right. Marks
// within a cluster can have their own offsets and need not be in x order.
fn assert_visual_cluster_order(layout: &LineLayout) {
    let mut clusters = layout
        .runs
        .iter()
        .flat_map(|run| &run.glyphs)
        .map(|glyph| (glyph.index, glyph.position.x))
        .collect::<Vec<_>>();
    clusters.dedup_by_key(|(index, _)| *index);
    assert!(
        clusters.is_sorted_by_key(|&(_, x)| x),
        "expected clusters from left to right, got {clusters:?}"
    );
}

/// Switching between Arabic and Hebrew forces real font changes within one
/// RTL word, even on a machine with just one weight of each font.
#[test]
fn rtl_word_keeps_cluster_order_across_font_changes() -> Result<()> {
    let system = text_system_with_ibm_plex()?;
    system.add_fonts(vec![Cow::Borrowed(NOTO_ARABIC), Cow::Borrowed(NOTO_HEBREW)])?;
    let font_id = system.font_id(&Font {
        fallbacks: Some(FontFallbacks::from_fonts(vec![
            "Noto Sans Arabic".into(),
            "Noto Sans Hebrew".into(),
        ])),
        ..font("IBM Plex Sans")
    })?;
    for (text, expected) in [
        ("אבأ", &[4, 2, 0][..]),
        ("אבأגד 13", &[11, 12, 10, 8, 6, 4, 2, 0]),
        ("ab אבأגד", &[0, 1, 2, 11, 9, 7, 5, 3]),
    ] {
        let runs = [FontRun {
            len: text.len(),
            font_id,
        }];
        let layout = system.layout_line(text, px(16.), &runs);
        let hebrew = layout.font_id_for_index(text.find('א').unwrap()).unwrap();
        let arabic = layout.font_id_for_index(text.find('أ').unwrap()).unwrap();
        assert_ne!(hebrew, arabic);
        assert_visual_cluster_order(&layout);
        let mut indices = Vec::new();
        for glyph in layout.runs.iter().flat_map(|run| &run.glyphs) {
            assert_ne!(glyph.id, GlyphId(0));
            indices.push(glyph.index);
        }
        indices.dedup();
        assert_eq!(indices, expected, "{text:?}");
    }
    Ok(())
}

/// The wrapped paragraph from the text_scripts visual scene.
#[test]
fn wrapped_arabic_stays_inside_its_rows() -> Result<()> {
    let text_system = text_system_with_ibm_plex()?;
    text_system.add_fonts(vec![Cow::Borrowed(NOTO_ARABIC)])?;
    let system = WindowTextSystem::new(Arc::new(TextSystem::new(text_system)));
    let text = "هذا نص عربي طويل لاختبار التفاف الأسطر من اليمين إلى اليسار";
    let runs = [TextRun {
        len: text.len(),
        font: Font {
            fallbacks: Some(FontFallbacks::from_fonts(vec!["Noto Sans Arabic".into()])),
            ..font("IBM Plex Sans")
        },
        ..Default::default()
    }];
    let width = px(200.);
    let lines = system.shape_text(text.into(), px(16.), &runs, Some(width), None)?;
    let line = &lines[0];
    assert_visual_cluster_order(&line.unwrapped_layout);
    assert!(line.row_count() > 1);
    for row in line.rows() {
        assert!(row.width() > Pixels::ZERO && row.width() <= width);
        for (_, glyphs) in row.runs() {
            for glyph in glyphs {
                assert_ne!(glyph.id, GlyphId(0));
            }
        }
    }
    Ok(())
}

/// A paragraph's base direction is that of its first strong character (UAX #9, rules P2 and P3).
/// In a right-to-left paragraph the first word is drawn rightmost, so left-to-right words that
/// follow it end up on its left, still reading left to right. Each case lists characters in the
/// order they're drawn from right to left.
#[test]
fn layout_line_orders_words_by_the_paragraph_direction() -> Result<()> {
    let text_system = text_system_with_ibm_plex()?;

    let mut cases: Vec<(&str, &[char])> = vec![
        // Right-to-left paragraphs.
        ("\u{0633}\u{0645} ab", &['\u{0633}', '\u{0645}', 'b', 'a']),
        // Left-to-right paragraphs.
        ("ab \u{0633}\u{0645}", &['\u{0633}', '\u{0645}', 'b', 'a']),
        ("12 ab \u{0633}", &['\u{0633}', 'b', 'a', '2', '1']),
    ];
    // Digits and spaces are weak or neutral, so the first strong character is the Arabic one.
    // cosmic-text 0.19 drops digits at the start of a right-to-left line, so this case doesn't
    // run on Linux.
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        cases.push(("12 \u{0633} ab", &['2', '1', '\u{0633}', 'b', 'a']));
    }
    for (text, right_to_left) in cases {
        let layout = layout_text(&*text_system, text)?;
        assert_visual_cluster_order(&layout);
        let x = |character: char| {
            let index = text.find(character).expect("character is in the text");
            layout
                .runs
                .iter()
                .flat_map(|run| &run.glyphs)
                .find(|glyph| glyph.index == index)
                .map(|glyph| glyph.position.x)
                .with_context(|| format!("no glyph for {character:?} in {text:?}"))
        };
        let positions = right_to_left
            .iter()
            .map(|&character| x(character))
            .collect::<Result<Vec<_>>>()?;
        assert!(
            positions.is_sorted_by(|right, left| right > left),
            "{text:?} should draw {right_to_left:?} from right to left, got x = {positions:?}"
        );
        for glyph in layout.runs.iter().flat_map(|run| &run.glyphs) {
            assert!(
                glyph.position.x >= Pixels::ZERO && glyph.position.x < layout.width,
                "{text:?}: glyph at x = {:?} is outside the line's width {:?}",
                glyph.position.x,
                layout.width
            );
        }
    }

    Ok(())
}

#[test]
fn layout_line_with_separators_at_line_edges() -> Result<()> {
    let text_system = text_system_with_ibm_plex()?;

    for text in [
        "\u{001c}",
        "\u{001c}\u{001c}",
        "\u{001c}\u{05d0}",
        "\u{05d0}\u{001c}",
        "\u{05d0}\u{001c}\u{001c}A",
        "\u{001c}\u{05d0}\u{001c}A\u{001c}",
    ] {
        let layout = layout_text(&*text_system, text)?;
        assert_eq!(layout.len, text.len(), "{text:?}");
    }

    Ok(())
}

/// Glyph indices must stay absolute and positions ordered across paragraph boundaries, otherwise
/// cursor placement and hit testing desync. Uses single-direction text so visual order matches
/// logical order.
#[test]
fn layout_line_keeps_indices_and_positions_ordered_across_paragraphs() -> Result<()> {
    let text_system = text_system_with_ibm_plex()?;
    let text = "ab\u{001c}cd\u{2029}ef";
    let layout = layout_text(&*text_system, text)?;

    let glyphs: Vec<_> = layout.runs.iter().flat_map(|run| &run.glyphs).collect();
    assert!(!glyphs.is_empty());

    for glyph in &glyphs {
        assert!(glyph.index < text.len(), "{:?}", glyph.index);
        assert!(text.is_char_boundary(glyph.index), "{:?}", glyph.index);
    }
    for pair in glyphs.windows(2) {
        assert!(pair[0].index < pair[1].index);
        assert!(pair[0].position.x <= pair[1].position.x);
    }

    // Every paragraph contributes width, so the whole line is wider than its leading paragraph
    // alone.
    assert!(layout.width > layout_text(&*text_system, "ab")?.width);
    Ok(())
}

/// A font run boundary that does not line up with a paragraph boundary must still be laid out.
#[test]
fn layout_line_with_font_run_straddling_a_separator() -> Result<()> {
    let text_system = text_system_with_ibm_plex()?;
    let font_id = text_system.font_id(&font("IBM Plex Sans"))?;
    let text = "ab\u{001c}\u{05d0}\u{05d1}";

    // The run boundary falls inside the trailing right-to-left paragraph.
    let runs = [
        FontRun {
            len: "ab\u{001c}\u{05d0}".len(),
            font_id,
        },
        FontRun {
            len: "\u{05d1}".len(),
            font_id,
        },
    ];
    let layout = text_system.layout_line(text, px(14.), &runs);

    assert_eq!(layout.len, text.len());
    assert!(layout.width > Pixels::ZERO);
    Ok(())
}

/// Line and paragraph separators draw nothing and take no space in a shaped line: every other
/// glyph sits where it would without them, and the cursor steps over each separator with zero
/// width.
#[test]
fn separators_take_no_space_in_shaped_lines() -> Result<()> {
    let platform_text_system = gpui_platform::current_text_system();
    platform_text_system.add_fonts(vec![Cow::Borrowed(LILEX), Cow::Borrowed(LILEX_BOLD)])?;
    let window_text_system = WindowTextSystem::new(Arc::new(TextSystem::new(platform_text_system)));
    let regular = font("Lilex");
    let bold = Font {
        weight: FontWeight::BOLD,
        ..regular.clone()
    };

    let separators = cfg_select! {
        // DirectWrite also starts a new line at CR, VT, FF and NEL.
        target_os = "windows" => ['\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}'],
        _ => ['\u{2028}', '\u{2029}'],
    };
    for separator in separators {
        let without_separators = |text: &str| -> String {
            text.chars()
                .filter(|character| *character != separator)
                .collect()
        };
        for text in [
            ["a", "b", "c", "d", "e", "f"].join(&separator.to_string()),
            format!("{separator}ab{separator}{separator}cd{separator}"),
            format!("{separator}{separator}{separator}{separator}{separator}"),
            format!("é{separator}𐐀{separator}z"),
        ] {
            let first_len = text.chars().next().map_or(0, char::len_utf8);
            for runs in [
                vec![TextRun {
                    len: text.len(),
                    font: regular.clone(),
                    ..Default::default()
                }],
                vec![
                    TextRun {
                        len: first_len,
                        font: regular.clone(),
                        ..Default::default()
                    },
                    TextRun {
                        len: text.len() - first_len,
                        font: bold.clone(),
                        ..Default::default()
                    },
                ],
            ] {
                let context = format!("{text:?} in {} runs", runs.len());
                let shaped =
                    window_text_system.shape_line(text.clone().into(), px(14.), &runs, None);

                let mut offset = 0;
                let reference_runs: Vec<_> = runs
                    .iter()
                    .map(|run| {
                        let end = offset + run.len;
                        let len = without_separators(&text[offset..end]).len();
                        offset = end;
                        TextRun { len, ..run.clone() }
                    })
                    .collect();
                let reference = window_text_system.shape_line(
                    without_separators(&text).into(),
                    px(14.),
                    &reference_runs,
                    None,
                );
                assert!(
                    (shaped.width - reference.width).abs() < px(0.001),
                    "{context}: width {:?}, without separators {:?}",
                    shaped.width,
                    reference.width
                );

                let visible_glyphs: Vec<_> = shaped
                    .runs
                    .iter()
                    .flat_map(|run| run.glyphs.iter().map(|glyph| (run.font_id, glyph)))
                    .filter(|(_, glyph)| !text[glyph.index..].starts_with(separator))
                    .collect();
                let reference_glyphs: Vec<_> = reference
                    .runs
                    .iter()
                    .flat_map(|run| run.glyphs.iter().map(|glyph| (run.font_id, glyph)))
                    .collect();
                assert_eq!(visible_glyphs.len(), reference_glyphs.len(), "{context}");
                for ((font_id, glyph), (reference_font_id, reference_glyph)) in
                    visible_glyphs.into_iter().zip(reference_glyphs)
                {
                    assert_eq!(font_id, reference_font_id, "{context}");
                    assert_eq!(glyph.id, reference_glyph.id, "{context}");
                    let offset = glyph.position - reference_glyph.position;
                    assert!(
                        offset.x.abs() < px(0.001) && offset.y.abs() < px(0.001),
                        "{context}: glyph at {:?}, without separators at {:?}",
                        glyph.position,
                        reference_glyph.position
                    );
                    assert_eq!(
                        without_separators(&text[..glyph.index]).len(),
                        reference_glyph.index,
                        "{context}"
                    );
                }

                let mut cursor = shaped.cursor();
                for (index, character) in text.char_indices() {
                    let piece = cursor.take_until(index + character.len_utf8());
                    assert_eq!(piece.text.as_ref(), character.to_string(), "{context}");
                    assert_eq!(piece.len(), character.len_utf8(), "{context}");
                    if character == separator {
                        assert_eq!(piece.width, px(0.), "{context}");
                    }
                }
            }
        }
    }
    Ok(())
}

/// cosmic-text shapes neighboring spans whose family, stretch, style, weight and features match
/// as one, whatever their other attributes, so ligatures form across runs on Linux.
#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
fn ligatures_break_between_font_runs() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(LILEX), Cow::Borrowed(IBM_PLEX)])?;
    let lilex = text_system.font_id(&font("Lilex"))?;
    let glyphs = |text: &str, runs: &[(FontId, usize)]| -> Vec<GlyphId> {
        let runs: Vec<_> = runs
            .iter()
            .map(|&(font_id, len)| FontRun { font_id, len })
            .collect();
        glyph_ids(&text_system.layout_line(text, px(16.), &runs))
    };

    let greater_than = glyphs(">", &[(lilex, 1)]);
    let [greater_than] = greater_than[..] else {
        anyhow::bail!("> shaped to {greater_than:?}");
    };
    assert_ne!(
        glyphs(">>>", &[(lilex, 3)]),
        [greater_than; 3],
        ">>> in one run"
    );
    assert_eq!(
        glyphs(">>>", &[(lilex, 1), (lilex, 1), (lilex, 1)]),
        [greater_than; 3]
    );
    let ligature = glyphs(">>", &[(lilex, 2)]);
    assert_ne!(ligature, [greater_than; 2], ">> in one run");
    assert_eq!(
        glyphs(">>>", &[(lilex, 2), (lilex, 1)]),
        [&ligature[..], &[greater_than]].concat()
    );
    assert_eq!(
        glyphs(">>>", &[(lilex, 1), (lilex, 2)]),
        [&[greater_than], &ligature[..]].concat()
    );

    for fallbacks in [Vec::new(), vec!["IBM Plex Sans".into()]] {
        let same_font = text_system.font_id(&Font {
            fallbacks: Some(FontFallbacks::from_fonts(fallbacks)),
            ..font("Lilex")
        })?;
        assert_ne!(lilex, same_font);
        assert_eq!(
            glyphs(">>>", &[(lilex, 1), (same_font, 1), (lilex, 1)]),
            [greater_than; 3],
            "runs of distinct font ids for the same font"
        );
    }

    let ibm_plex = text_system.font_id(&font("IBM Plex Sans"))?;
    assert_eq!(
        glyphs(">>", &[(lilex, 1), (ibm_plex, 0), (lilex, 1)]),
        [greater_than; 2],
        "an empty run between two runs of one font"
    );
    Ok(())
}

/// cosmic-text shapes neighboring spans whose family, stretch, style, weight and features match
/// as one, whatever their other attributes, so ligatures form across runs on Linux.
#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
fn ligatures_break_between_font_runs_falling_back_to_one_font() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![
        Cow::Borrowed(LILEX),
        Cow::Borrowed(VARIABLE_FONT),
        Cow::Borrowed(COLOR_FONT),
    ])?;
    let lilex = text_system.font_id(&font("Lilex"))?;
    let lilex_glyphs = |text: &str| {
        glyph_ids(&text_system.layout_line(
            text,
            px(16.),
            &[FontRun {
                font_id: lilex,
                len: text.len(),
            }],
        ))
    };
    let greater_than = lilex_glyphs(">");
    let ligature = lilex_glyphs(">>");
    assert_ne!(ligature, [&greater_than[..], &greater_than[..]].concat());

    let [variable, color] = ["GpuiTestVariable", "GpuiTestColor"].map(|family| {
        text_system.font_id(&Font {
            fallbacks: Some(FontFallbacks::from_fonts(vec!["Lilex".into()])),
            ..font(family)
        })
    });
    let (variable, color) = (variable?, color?);
    let glyphs = |runs: &[(FontId, usize)]| -> Vec<GlyphId> {
        let runs: Vec<_> = runs
            .iter()
            .map(|&(font_id, len)| FontRun { font_id, len })
            .collect();
        glyph_ids(&text_system.layout_line(">>", px(16.), &runs))
    };
    assert_eq!(
        glyphs(&[(variable, 2)]),
        ligature,
        "one run falling back to Lilex"
    );
    assert_eq!(
        glyphs(&[(variable, 1), (color, 1)]),
        [&greater_than[..], &greater_than[..]].concat(),
        "runs of different fonts both falling back to Lilex"
    );
    Ok(())
}

/// A byte order mark shapes no glyph and takes no space: the glyphs around it sit where they would
/// without it, each at its own character's index.
///
/// U+FEFF is a default-ignorable code point. CoreText and DirectWrite leave it out of the shaped
/// glyphs. HarfBuzz, and so cosmic-text on Linux, hides it instead: it shapes it as the font's
/// space glyph with a zero advance, and only removes it with
/// `BufferFlags::REMOVE_DEFAULT_IGNORABLES`, which cosmic-text neither sets nor exposes. That glyph
/// draws nothing and takes no space, but it sits at the same x as the glyph after it, so
/// `LineLayout::closest_index_for_x` at that x returns the mark's index on Linux and the following
/// character's index elsewhere: a click between "a" and "b" in "a\u{feff}b" puts the caret before
/// the mark on Linux and after it on macOS and Windows. Until cosmic-text can remove the glyph, only
/// CoreText and DirectWrite are checked for shaping no glyph at the mark.
#[test]
fn byte_order_marks_shape_no_glyphs() -> Result<()> {
    let text_system = text_system_with_ibm_plex()?;
    let font_id = text_system.font_id(&font("IBM Plex Sans"))?;
    let letters = ['a', 'b'].map(|letter| text_system.glyph_for_char(font_id, letter));
    let [Some(a), Some(b)] = letters else {
        anyhow::bail!("IBM Plex Sans has no glyphs for a and b: {letters:?}");
    };
    let shape = |text: &str, run_lengths: &[usize]| {
        let runs: Vec<_> = run_lengths
            .iter()
            .map(|&len| FontRun { len, font_id })
            .collect();
        text_system.layout_line(text, px(14.), &runs)
    };
    let ab = shape("ab", &[2]);
    let ab_positions: Vec<Pixels> = ab
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.position.x))
        .collect();
    let close = |left: Pixels, right: Pixels| (left - right).abs() < px(0.01);

    for (text, run_lengths, expected_letters) in [
        ("\u{feff}", &[3][..], Vec::new()),
        ("a\u{feff}b", &[5], vec![(a, 0), (b, 4)]),
        ("\u{feff}ab", &[3, 2], vec![(a, 3), (b, 4)]),
    ] {
        let layout = shape(text, run_lengths);
        let context = format!("{text:?} in runs of {run_lengths:?}");
        assert_eq!(layout.len, text.len(), "{context}");
        let (marks, letters): (Vec<_>, Vec<_>) = layout
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter())
            .partition(|glyph| text[glyph.index..].starts_with('\u{feff}'));
        if cfg!(any(target_os = "macos", target_os = "windows")) {
            assert!(marks.is_empty(), "{context}: glyphs at the mark: {marks:?}");
        }
        assert_eq!(
            letters
                .iter()
                .map(|glyph| (glyph.id, glyph.index))
                .collect::<Vec<_>>(),
            expected_letters,
            "{context}"
        );
        let expected_width = if expected_letters.is_empty() {
            Pixels::ZERO
        } else {
            ab.width
        };
        assert!(
            close(layout.width, expected_width),
            "{context}: width {:?}, expected {expected_width:?}",
            layout.width
        );
        if !expected_letters.is_empty() {
            let positions: Vec<Pixels> = letters.iter().map(|glyph| glyph.position.x).collect();
            assert!(
                positions.len() == ab_positions.len()
                    && positions
                        .iter()
                        .zip(&ab_positions)
                        .all(|(&x, &ab_x)| close(x, ab_x)),
                "{context}: glyphs at {positions:?}, \"ab\" at {ab_positions:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn unicode_shaping_preserves_byte_offsets_and_graphemes() -> Result<()> {
    let platform = text_system_with_ibm_plex()?;
    platform.add_fonts(vec![Cow::Borrowed(LILEX)])?;
    let system = WindowTextSystem::new(Arc::new(TextSystem::new(platform)));
    for cluster in [
        "é",
        "v\u{304}",
        "e\u{301}\u{323}",
        "か\u{3099}",
        "א\u{5b0}",
        "س\u{64e}",
        "\u{200b}",
        "\u{ad}",
        "\u{a0}",
        "𐐀",
        "👍🏽",
        "🇯🇵",
        "👩\u{200d}💻",
        "1\u{fe0f}\u{20e3}",
    ] {
        let text = format!("x{cluster}y");
        let suffix = text.len() - 1;
        for split in [false, true] {
            let runs = if split {
                text.chars()
                    .enumerate()
                    .map(|(i, ch)| TextRun {
                        len: ch.len_utf8(),
                        font: font(if i % 2 == 0 { "IBM Plex Sans" } else { "Lilex" }),
                        ..Default::default()
                    })
                    .collect()
            } else {
                vec![TextRun {
                    len: text.len(),
                    font: font("IBM Plex Sans"),
                    ..Default::default()
                }]
            };
            let lines =
                system.shape_text(text.clone().into(), px(16.), &runs, Some(px(1.)), None)?;
            let [line] = lines.as_slice() else {
                panic!("expected one hard line for {text:?}")
            };
            assert_eq!(line.len(), text.len());
            assert!(line.row_count() >= 2, "{text:?}, split={split}");
            let layout = &line.unwrapped_layout;
            let mut offsets = Vec::new();
            for (row_ix, row) in line.rows().enumerate() {
                for (font_id, glyphs) in row.runs() {
                    for glyph in glyphs {
                        let index = glyph.index;
                        assert!(
                            index < text.len() && text.is_char_boundary(index),
                            "{text:?}: {glyph:?}"
                        );
                        assert!(
                            f32::from(glyph.position.x).is_finite()
                                && f32::from(glyph.position.y).is_finite()
                        );
                        if !offsets.iter().any(|&(offset, _)| offset == index) {
                            assert_eq!(layout.x_for_index(index), glyph.position.x, "{text:?}");
                            assert_eq!(layout.font_id_for_index(index), Some(font_id), "{text:?}");
                        }
                        offsets.push((index, row_ix));
                    }
                }
            }
            offsets.sort_unstable();
            assert_eq!(offsets.first().map(|pair| pair.0), Some(0), "{text:?}");
            assert_eq!(offsets.last().map(|pair| pair.0), Some(suffix), "{text:?}");
            for pair in offsets.windows(2) {
                let (index, row) = pair[1];
                if pair[0].1 != row {
                    assert!(
                        pair[0].0 != index && (index == 1 || index == suffix),
                        "{text:?}, split={split}: break at byte {index}"
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn glyph_indices_stay_within_text_across_font_runs() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(LILEX), Cow::Borrowed(IBM_PLEX)])?;
    let ibm_plex = text_system.font_id(&font("IBM Plex Sans"))?;
    let lilex = text_system.font_id(&font("Lilex"))?;
    for (text, runs) in [
        ("hello", vec![(ibm_plex, 5)]),
        ("hello world", vec![(ibm_plex, 5), (ibm_plex, 6)]),
        ("hello world", vec![(ibm_plex, 5), (lilex, 6)]),
        ("abc", vec![(ibm_plex, 1), (ibm_plex, 1), (ibm_plex, 1)]),
        ("", Vec::new()),
    ] {
        let runs: Vec<_> = runs
            .into_iter()
            .map(|(font_id, len)| FontRun { font_id, len })
            .collect();
        let layout = text_system.layout_line(text, px(16.), &runs);
        assert_eq!(layout.len, text.len(), "{text:?} in {runs:?}");
        let indices: Vec<_> = layout
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.index))
            .collect();
        let expected: Vec<_> = text.char_indices().map(|(index, _)| index).collect();
        assert_eq!(indices, expected, "{text:?} in {runs:?}");
    }
    Ok(())
}

/// A tab advances to the next multiple of four times the width of a space in the line's first font,
/// and cursor movement and hit testing treat it as one character spanning that distance.
#[test]
fn tabs_advance_to_the_next_four_space_stop() -> Result<()> {
    let platform_text_system = gpui_platform::current_text_system();
    platform_text_system.add_fonts(vec![Cow::Borrowed(IBM_PLEX), Cow::Borrowed(LILEX)])?;
    let text_system =
        WindowTextSystem::new(Arc::new(TextSystem::new(platform_text_system.clone())));
    for family in ["IBM Plex Sans", "Lilex"] {
        let font = font(family);
        for font_size in [px(12.), px(16.), px(24.)] {
            let tab_interval = tab_interval(
                &*platform_text_system,
                platform_text_system.font_id(&font)?,
                font_size,
            );
            for text in [
                "\t",
                "\t\t",
                "\t\tab",
                "a\tb",
                "abcd\te",
                "ab\t",
                "ab\t\t",
                "a\tb\tc",
                "é\t𐐀\tz",
                "a \tb  ",
            ] {
                for split_runs in [false, true] {
                    let runs_for = |text: &str| {
                        if split_runs {
                            text.chars()
                                .map(|character| TextRun {
                                    len: character.len_utf8(),
                                    font: font.clone(),
                                    ..Default::default()
                                })
                                .collect::<Vec<_>>()
                        } else {
                            vec![TextRun {
                                len: text.len(),
                                font: font.clone(),
                                ..Default::default()
                            }]
                        }
                    };
                    let shaped =
                        text_system.shape_line(text.into(), font_size, &runs_for(text), None);
                    let mut cursor = shaped.cursor();
                    let mut expected_x = px(0.);
                    // The text between two tabs, shaped on its own so kerning within it counts:
                    // its start index, where it starts in the line, and its layout.
                    let mut segment = None;
                    for (index, character) in text.char_indices() {
                        let end = index + character.len_utf8();
                        let expected_end = if character == '\t' {
                            segment = None;
                            tab_interval * ((expected_x / tab_interval).floor() + 1.)
                        } else {
                            let (start, start_x, layout) = segment.get_or_insert_with(|| {
                                let segment_end = text[index..]
                                    .find('\t')
                                    .map_or(text.len(), |offset| index + offset);
                                let segment_text = &text[index..segment_end];
                                let layout = text_system.shape_line(
                                    segment_text.to_string().into(),
                                    font_size,
                                    &runs_for(segment_text),
                                    None,
                                );
                                (index, expected_x, layout)
                            });
                            *start_x + layout.x_for_index(end - *start)
                        };
                        assert!(
                            (shaped.x_for_index(index) - expected_x).abs() < px(0.01),
                            "{family}, {font_size:?}, {text:?}, split runs: {split_runs}, \
                             index {index}: expected x {expected_x:?}, got {:?}",
                            shaped.x_for_index(index)
                        );
                        assert_eq!(
                            shaped.index_for_x(expected_x + px(0.02)),
                            Some(index),
                            "{family}, {font_size:?}, {text:?}, index {index}"
                        );
                        let piece = cursor.take_until(end);
                        assert_eq!(piece.text.as_ref(), character.to_string());
                        assert!(
                            (piece.width - (expected_end - expected_x)).abs() < px(0.01),
                            "{family}, {font_size:?}, {text:?}, index {index}: \
                             expected width {:?}, got {:?}",
                            expected_end - expected_x,
                            piece.width
                        );
                        expected_x = expected_end;
                    }
                    assert!(
                        (shaped.width - expected_x).abs() < px(0.01),
                        "{family}, {font_size:?}, {text:?}: expected width {expected_x:?}, \
                         got {:?}",
                        shaped.width
                    );
                    assert_eq!(shaped.x_for_index(text.len()), shaped.width);
                }
            }
        }
    }
    Ok(())
}

/// The tab interval comes from the line's first font, even for tabs in runs of another font,
/// and line and paragraph separators between tabs take no space.
///
/// cosmic-text, used on Linux and the web, measures each tab against the space of the tab's own
/// font instead, so this holds only for CoreText and DirectWrite.
#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
fn tab_stops_use_the_initial_font() -> Result<()> {
    let platform_text_system = gpui_platform::current_text_system();
    platform_text_system.add_fonts(vec![Cow::Borrowed(IBM_PLEX), Cow::Borrowed(LILEX)])?;
    let text_system =
        WindowTextSystem::new(Arc::new(TextSystem::new(platform_text_system.clone())));
    for (initial_family, other_family) in [("Lilex", "IBM Plex Sans"), ("IBM Plex Sans", "Lilex")] {
        let initial_font = font(initial_family);
        let other_font = font(other_family);
        for font_size in [px(12.), px(24.)] {
            let tab_interval = tab_interval(
                &*platform_text_system,
                platform_text_system.font_id(&initial_font)?,
                font_size,
            );
            let letter_width = text_system
                .shape_line(
                    "b".into(),
                    font_size,
                    &[TextRun {
                        len: 1,
                        font: other_font.clone(),
                        ..Default::default()
                    }],
                    None,
                )
                .width;
            for text in ["\t\tb\t", "\t\u{2028}\tb\t", "\t\u{2029}\tb\t"] {
                let shaped = text_system.shape_line(
                    text.into(),
                    font_size,
                    &[
                        TextRun {
                            len: 1,
                            font: initial_font.clone(),
                            ..Default::default()
                        },
                        TextRun {
                            len: text.len() - 1,
                            font: other_font.clone(),
                            ..Default::default()
                        },
                    ],
                    None,
                );
                let second_tab = text.len() - 3;
                let context =
                    format!("{initial_family} then {other_family}, {font_size:?}, {text:?}");
                assert!(
                    (shaped.x_for_index(second_tab) - tab_interval).abs() < px(0.01),
                    "{context}: second tab starts at {:?}, expected {tab_interval:?}",
                    shaped.x_for_index(second_tab)
                );
                assert!(
                    (shaped.x_for_index(second_tab + 1) - tab_interval * 2.).abs() < px(0.01),
                    "{context}: 'b' starts at {:?}, expected {:?}",
                    shaped.x_for_index(second_tab + 1),
                    tab_interval * 2.
                );
                assert!(
                    (shaped.x_for_index(second_tab + 2) - (tab_interval * 2. + letter_width)).abs()
                        < px(0.01),
                    "{context}: last tab starts at {:?}, expected {:?}",
                    shaped.x_for_index(second_tab + 2),
                    tab_interval * 2. + letter_width
                );
                assert!(
                    (shaped.width - tab_interval * 3.).abs() < px(0.01),
                    "{context}: width {:?}, expected {:?}",
                    shaped.width,
                    tab_interval * 3.
                );
            }
        }
    }
    Ok(())
}

/// Features that apply by default apply unless turned off, and the others apply only when turned
/// on. Reports every feature that disagrees, so one run shows a backend's whole feature set.
#[test]
fn opentype_features_apply_by_default_or_on_request() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(FEATURES_FONT)])?;
    let family = "GpuiTestFeatures";
    let plain_font_id = text_system.font_id(&font(family))?;
    let font_size = px(16.);

    let mut mismatches = Vec::new();
    for &(tag, letter, default) in OPENTYPE_FEATURES {
        let text = letter.to_string();
        let unchanged = unchanged_letter(&*text_system, plain_font_id, letter, font_size)?;
        let applies = |value: Option<u32>| -> Result<bool> {
            let font_id = match value {
                Some(value) => text_system.font_id(&Font {
                    features: FontFeatures::new([(tag.parse()?, value)]),
                    ..font(family)
                })?,
                None => plain_font_id,
            };
            let shaped = shaped_letter(&*text_system, font_id, &text, font_size)?;
            Ok(shaped.differs_from(&unchanged))
        };
        let by_default = ("by default", None, default != FeatureDefault::Off);
        let set_to_0 = ("set to 0", Some(0), false);
        let set_to_1 = ("set to 1", Some(1), true);
        let checks = match default {
            FeatureDefault::Required => vec![by_default, set_to_1],
            FeatureDefault::On | FeatureDefault::Off => vec![by_default, set_to_0, set_to_1],
        };
        for (setting, value, expected) in checks {
            let applied = applies(value)?;
            if applied != expected {
                let outcome = if applied { "applied" } else { "not applied" };
                mismatches.push(format!("{tag} {setting}: {outcome}"));
            }
        }
    }
    assert!(
        mismatches.is_empty(),
        "features that disagree with HarfBuzz's defaults:\n{}",
        mismatches.join("\n")
    );
    Ok(())
}

#[test]
fn fallback_fonts_shape_characters_the_font_lacks() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(LILEX), Cow::Borrowed(COLOR_FONT)])?;
    let font_id = text_system.font_id(&Font {
        fallbacks: Some(FontFallbacks::from_fonts(vec!["Lilex".into()])),
        ..font("GpuiTestColor")
    })?;
    let lilex_id = text_system.font_id(&font("Lilex"))?;

    let layout = text_system.layout_line("Ab", px(16.), &[FontRun { font_id, len: 2 }]);

    assert_eq!(
        shaped_glyph_at(&*text_system, &layout, 0),
        expected_glyph(&*text_system, font_id, 'A')
    );
    assert_eq!(
        shaped_glyph_at(&*text_system, &layout, 1),
        expected_glyph(&*text_system, lilex_id, 'b')
    );
    Ok(())
}

#[test]
fn fallback_fonts_with_a_format_13_cmap_shape_characters_the_font_lacks() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![
        Cow::Borrowed(LILEX),
        Cow::Borrowed(COLOR_FONT),
        Cow::Borrowed(FORMAT_13_FONT),
    ])?;
    let font_id = text_system.font_id(&Font {
        fallbacks: Some(FontFallbacks::from_fonts(vec![
            "GpuiTestFormat13".into(),
            "Lilex".into(),
        ])),
        ..font("GpuiTestColor")
    })?;
    let format_13_id = text_system.font_id(&font("GpuiTestFormat13"))?;

    let layout = text_system.layout_line("Ab", px(16.), &[FontRun { font_id, len: 2 }]);

    assert_eq!(
        shaped_glyph_at(&*text_system, &layout, 0),
        expected_glyph(&*text_system, font_id, 'A')
    );
    assert_eq!(
        shaped_glyph_at(&*text_system, &layout, 1),
        expected_glyph(&*text_system, format_13_id, 'b'),
        "the first fallback font covers the character"
    );
    Ok(())
}

/// Script and emoji fonts often lack Latin glyphs, which a primary font needs on some
/// platforms. They still shape the characters they cover as fallback fonts.
#[test]
fn fallback_fonts_without_an_m_shape_characters_the_font_lacks() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![
        Cow::Borrowed(LILEX),
        Cow::Borrowed(COLOR_FONT),
        Cow::Borrowed(WITHOUT_M_FONT),
    ])?;
    let font_id = text_system.font_id(&Font {
        fallbacks: Some(FontFallbacks::from_fonts(vec![
            "GpuiTestWithoutM".into(),
            "Lilex".into(),
        ])),
        ..font("GpuiTestColor")
    })?;

    let layout = text_system.layout_line("Ax", px(16.), &[FontRun { font_id, len: 2 }]);

    let Some(FaceGlyph {
        glyph_id,
        units_per_em,
        ..
    }) = shaped_glyph_at(&*text_system, &layout, 1)
    else {
        panic!("no glyph shaped for x");
    };
    assert_eq!(
        (glyph_id, units_per_em),
        (GlyphId(2), 1024),
        "the first fallback font covers the character"
    );
    Ok(())
}

#[test]
fn fallback_fonts_shape_characters_only_some_of_their_faces_cover() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![
        Cow::Borrowed(VARIABLE_FONT),
        Cow::Borrowed(FALLBACK_REGULAR),
        Cow::Borrowed(FALLBACK_BOLD),
    ])?;
    let font_id = text_system.font_id(&Font {
        weight: FontWeight::BOLD,
        fallbacks: Some(FontFallbacks::from_fonts(vec!["GpuiTestFallback".into()])),
        ..font("GpuiTestVariable")
    })?;
    let fallback_bold_id = text_system.font_id(&Font {
        weight: FontWeight::BOLD,
        ..font("GpuiTestFallback")
    })?;

    let layout = text_system.layout_line("bx", px(16.), &[FontRun { font_id, len: 2 }]);

    assert_eq!(
        shaped_glyph_at(&*text_system, &layout, 0),
        expected_glyph(&*text_system, font_id, 'b')
    );
    assert_eq!(
        shaped_glyph_at(&*text_system, &layout, 1),
        expected_glyph(&*text_system, fallback_bold_id, 'x')
    );
    Ok(())
}

#[test]
fn fallback_fonts_shape_characters_only_a_heavier_face_covers() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![
        Cow::Borrowed(VARIABLE_FONT),
        Cow::Borrowed(FALLBACK_REGULAR),
        Cow::Borrowed(FALLBACK_BOLD),
    ])?;
    let font_id = text_system.font_id(&Font {
        fallbacks: Some(FontFallbacks::from_fonts(vec!["GpuiTestFallback".into()])),
        ..font("GpuiTestVariable")
    })?;
    let fallback_bold_id = text_system.font_id(&Font {
        weight: FontWeight::BOLD,
        ..font("GpuiTestFallback")
    })?;

    let layout = text_system.layout_line("bx", px(16.), &[FontRun { font_id, len: 2 }]);

    assert_eq!(
        shaped_glyph_at(&*text_system, &layout, 1),
        expected_glyph(&*text_system, fallback_bold_id, 'x'),
        "a regular font falls back to the only face of its fallback family that covers the character"
    );
    Ok(())
}

/// A font that lacks the requested weight falls back to the face of that weight.
///
/// CoreText picks fallback faces for the weight of the face that was matched instead, so this
/// isn't checked on macOS until #418.
#[cfg(not(target_os = "macos"))]
#[test]
fn fallback_fonts_follow_a_weight_the_font_lacks() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![
        Cow::Borrowed(COLOR_FONT),
        Cow::Borrowed(FALLBACK_REGULAR),
        Cow::Borrowed(FALLBACK_BOLD),
    ])?;

    for weight in [FontWeight::NORMAL, FontWeight::BOLD] {
        let font_id = text_system.font_id(&Font {
            weight,
            fallbacks: Some(FontFallbacks::from_fonts(vec!["GpuiTestFallback".into()])),
            ..font("GpuiTestColor")
        })?;
        let fallback_id = text_system.font_id(&Font {
            weight,
            ..font("GpuiTestFallback")
        })?;

        let layout = text_system.layout_line("Ay", px(16.), &[FontRun { font_id, len: 2 }]);

        assert_eq!(
            shaped_glyph_at(&*text_system, &layout, 1),
            expected_glyph(&*text_system, fallback_id, 'y'),
            "a font with only a regular face falls back to the face of the requested weight {weight:?}"
        );
    }
    Ok(())
}

/// A variable fallback font is drawn at the requested weight when the font lacks it.
///
/// DirectWrite provides only a variable font's named instances, and Core Text draws a fallback
/// font at the weight of the font it falls back from, so this holds only for cosmic-text, used on
/// Linux and the web, until #418 and #420.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[test]
fn variable_fallback_fonts_draw_a_weight_the_font_lacks() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![
        Cow::Borrowed(COLOR_FONT),
        Cow::Borrowed(WEIGHT_AXIS_FONT),
    ])?;

    let widths = [FontWeight::THIN, FontWeight::NORMAL, FontWeight::BLACK]
        .into_iter()
        .map(|weight| {
            let font_id = text_system.font_id(&Font {
                weight,
                fallbacks: Some(FontFallbacks::from_fonts(vec!["GpuiTestWeightAxis".into()])),
                ..font("GpuiTestColor")
            })?;
            let layout = text_system.layout_line("Al", px(16.), &[FontRun { font_id, len: 2 }]);
            let (fallback_id, glyph_id) = layout
                .runs
                .iter()
                .find_map(|run| {
                    let glyph = run.glyphs.iter().find(|glyph| glyph.index == 1)?;
                    Some((run.font_id, glyph.id))
                })
                .context("no glyph for 'l'")?;
            assert_eq!(
                Some(FaceGlyph::new(&*text_system, fallback_id, glyph_id)),
                expected_glyph(
                    &*text_system,
                    text_system.font_id(&font("GpuiTestWeightAxis"))?,
                    'l'
                ),
                "'l' falls back to GpuiTestWeightAxis at {weight:?}"
            );
            glyph_ink_width(&*text_system, fallback_id, glyph_id)
        })
        .collect::<Result<Vec<_>>>()?;
    assert!(
        widths.is_sorted_by(|a, b| a < b),
        "fallback stems at 100, 400 and 900 should widen, got {widths:?}"
    );
    Ok(())
}

#[test]
fn adding_the_same_fonts_twice_keeps_one_family_and_its_fallbacks() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    for _ in 0..2 {
        text_system.add_fonts(vec![Cow::Borrowed(LILEX), Cow::Borrowed(COLOR_FONT)])?;
    }
    let font_id = text_system.font_id(&Font {
        fallbacks: Some(FontFallbacks::from_fonts(vec!["Lilex".into()])),
        ..font("GpuiTestColor")
    })?;
    let lilex_id = text_system.font_id(&font("Lilex"))?;

    let font_names = text_system.all_font_names();
    for family in ["Lilex", "GpuiTestColor"] {
        let count = font_names.iter().filter(|name| *name == family).count();
        assert_eq!(count, 1, "{family} is listed {count} times");
    }
    let layout = text_system.layout_line("Ab", px(16.), &[FontRun { font_id, len: 2 }]);
    assert_eq!(
        shaped_glyph_at(&*text_system, &layout, 1),
        expected_glyph(&*text_system, lilex_id, 'b')
    );
    Ok(())
}

#[test]
fn fallback_glyphs_do_not_change_line_ascent_or_descent() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(LILEX), Cow::Borrowed(COLOR_FONT)])?;
    let lilex_id = text_system.font_id(&font("Lilex"))?;
    let font_size = px(20.);

    for primary in [
        Font {
            fallbacks: Some(FontFallbacks::from_fonts(vec!["Lilex".into()])),
            ..font("GpuiTestColor")
        },
        font("GpuiTestColor"),
    ] {
        let primary_id = text_system.font_id(&primary)?;
        for text in ["Am", "Amb", "A\u{2029}b", "A\u{1c}b"] {
            let layout = text_system.layout_line(
                text,
                font_size,
                &[FontRun {
                    font_id: primary_id,
                    len: text.len(),
                }],
            );
            assert_ascent_and_descent(
                &layout,
                (px(16.), px(4.)),
                &format!("{text:?} in {primary:?}"),
            );
        }
    }

    let primary_id = text_system.font_id(&font("GpuiTestColor"))?;
    let layout = text_system.layout_line(
        "Amb",
        font_size,
        &[
            FontRun {
                font_id: primary_id,
                len: 2,
            },
            FontRun {
                font_id: lilex_id,
                len: 1,
            },
        ],
    );
    assert_ascent_and_descent(
        &layout,
        (px(20.5), px(5.5)),
        "a run in a taller font the caller asked for counts towards the line",
    );
    Ok(())
}

#[test]
fn features_and_fallbacks_select_their_own_font_id() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(LILEX), Cow::Borrowed(IBM_PLEX)])?;
    let plain = font("Lilex");
    let configured = Font {
        features: FontFeatures::disable_ligatures(),
        fallbacks: Some(FontFallbacks::from_fonts(vec!["IBM Plex Sans".into()])),
        ..plain.clone()
    };
    let plain_id = text_system.font_id(&plain)?;
    let configured_id = text_system.font_id(&configured)?;

    assert_ne!(plain_id, configured_id);
    assert_eq!(text_system.font_id(&configured)?, configured_id);
    assert_eq!(text_system.font_id(&plain)?, plain_id);
    assert_eq!(
        expected_glyph(&*text_system, configured_id, 'm'),
        expected_glyph(&*text_system, plain_id, 'm')
    );
    Ok(())
}

#[test]
fn missing_weights_and_styles_select_the_face_the_family_has() -> Result<()> {
    let text_system = text_system_with_ibm_plex()?;
    let regular = font("IBM Plex Sans");
    let regular_id = text_system.font_id(&regular)?;
    for (weight, style) in [
        (FontWeight::MEDIUM, FontStyle::Normal),
        (FontWeight::BOLD, FontStyle::Italic),
        (FontWeight::NORMAL, FontStyle::Oblique),
    ] {
        let font_id = text_system.font_id(&Font {
            weight,
            style,
            ..regular.clone()
        })?;
        assert_eq!(
            expected_glyph(&*text_system, font_id, 'm'),
            expected_glyph(&*text_system, regular_id, 'm'),
            "{weight:?} {style:?}"
        );
    }
    Ok(())
}

#[test]
fn all_font_names_lists_added_families() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    let families = ["GpuiTestFeatures", "GpuiTestFallback"];
    let font_names = text_system.all_font_names();
    for family in families {
        assert!(
            !font_names.iter().any(|name| name == family),
            "{family} is listed before it is added"
        );
    }

    text_system.add_fonts(vec![
        Cow::Borrowed(FEATURES_FONT),
        Cow::Borrowed(FALLBACK_REGULAR),
        Cow::Borrowed(FALLBACK_BOLD),
    ])?;
    let font_names = text_system.all_font_names();
    for family in families {
        let count = font_names.iter().filter(|name| *name == family).count();
        assert_eq!(count, 1, "{family} is listed {count} times");
    }
    Ok(())
}

#[test]
fn adding_fonts_resolves_families_that_failed_to_resolve_before() -> Result<()> {
    let platform_text_system = gpui_platform::current_text_system();
    let text_system = TextSystem::new(platform_text_system.clone());
    let missing = font("GpuiTestFeatures");
    let fallback_id = text_system.resolve_font(&missing);
    assert_eq!(text_system.resolve_font(&missing), fallback_id);

    text_system.add_fonts(vec![Cow::Borrowed(FEATURES_FONT)])?;
    let added_id = platform_text_system.font_id(&missing)?;
    assert_ne!(added_id, fallback_id);
    assert_eq!(text_system.resolve_font(&missing), added_id);
    Ok(())
}

#[test]
fn color_glyphs_are_shaped_as_emoji() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(LILEX), Cow::Borrowed(COLOR_FONT)])?;
    let font_size = px(16.);
    let shaped = |family| -> Result<Vec<(Option<GlyphId>, GlyphId, bool)>> {
        let font_id = text_system.font_id(&font(family))?;
        let layout = text_system.layout_line("Am", font_size, &[FontRun { font_id, len: 2 }]);
        Ok(layout
            .runs
            .iter()
            .flat_map(|run| &run.glyphs)
            .zip("Am".chars())
            .map(|(glyph, character)| {
                (
                    text_system.glyph_for_char(font_id, character),
                    glyph.id,
                    glyph.is_emoji,
                )
            })
            .collect())
    };
    for (expected_id, glyph_id, is_emoji) in shaped("Lilex")? {
        assert_eq!(Some(glyph_id), expected_id);
        assert!(!is_emoji, "Lilex has no color glyphs");
    }
    let color_glyphs = shaped("GpuiTestColor")?;
    assert_eq!(color_glyphs.len(), 2);
    for ((expected_id, glyph_id, is_emoji), (character, has_color_layers)) in
        color_glyphs.into_iter().zip([('A', true), ('m', false)])
    {
        assert_eq!(Some(glyph_id), expected_id);
        assert_eq!(
            is_emoji, has_color_layers,
            "only glyphs with color layers are emoji, but {character:?} has is_emoji {is_emoji}"
        );
    }

    let color_id = text_system.font_id(&font("GpuiTestColor"))?;
    let raster_bounds = |character| -> Result<_> {
        let glyph_id = text_system
            .glyph_for_char(color_id, character)
            .with_context(|| format!("no glyph for {character:?}"))?;
        text_system.glyph_raster_bounds(&RenderGlyphParams {
            font_id: color_id,
            glyph_id,
            font_size,
            subpixel_variant: Default::default(),
            scale_factor: 1.,
            is_emoji: true,
            subpixel_rendering: false,
            dilation: 0,
        })
    };
    assert!(!raster_bounds('A')?.is_empty(), "'A' has a color glyph");
    Ok(())
}

/// How a text system draws a color glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColorGlyphDrawing {
    /// As emoji: a color image with 4 bytes per pixel.
    Emoji,
    /// As text in the text color: a coverage mask with 1 byte per pixel.
    Text,
}

#[test]
fn colr_v1_glyphs_are_drawn() -> Result<()> {
    // DirectWrite is asked only for COLRv0 layers, and swash draws only those, so both
    // draw a COLRv1 glyph as text from its outline. CoreText's color glyph check counts
    // COLRv1 paints, so it draws the glyph as emoji.
    let expected = cfg_select! {
        target_os = "macos" => ColorGlyphDrawing::Emoji,
        _ => ColorGlyphDrawing::Text,
    };

    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(COLOR_V1_FONT)])?;
    let font_id = text_system.font_id(&font("GpuiTestColorV1"))?;
    let font_size = px(24.);
    let layout = text_system.layout_line("A", font_size, &[FontRun { font_id, len: 1 }]);
    let glyphs = layout
        .runs
        .iter()
        .flat_map(|run| &run.glyphs)
        .collect::<Vec<_>>();
    let [glyph] = glyphs[..] else {
        anyhow::bail!("expected one glyph for \"A\", got {glyphs:?}");
    };
    let drawing = if glyph.is_emoji {
        ColorGlyphDrawing::Emoji
    } else {
        ColorGlyphDrawing::Text
    };
    assert_eq!(drawing, expected);

    let params = RenderGlyphParams {
        font_id,
        glyph_id: glyph.id,
        font_size,
        subpixel_variant: Default::default(),
        scale_factor: 1.,
        is_emoji: glyph.is_emoji,
        subpixel_rendering: false,
        dilation: 0,
    };
    let bounds = text_system.glyph_raster_bounds(&params)?;
    let (size, pixels) = text_system.rasterize_glyph(&params, bounds)?;
    let bytes_per_pixel = match drawing {
        ColorGlyphDrawing::Emoji => 4,
        ColorGlyphDrawing::Text => 1,
    };
    assert_eq!(
        pixels.len(),
        size.width.0 as usize * size.height.0 as usize * bytes_per_pixel
    );
    assert!(pixels.iter().any(|&byte| byte > 0), "the glyph is drawn");
    Ok(())
}

/// `Window::paint_emoji` sends any glyph to the polychrome atlas, which holds 4 bytes per
/// pixel, so a glyph without color data is drawn from its outline in black.
#[test]
fn plain_glyphs_rasterized_as_emoji_are_drawn_black() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(LILEX)])?;
    let font_id = text_system.font_id(&font("Lilex"))?;
    let params = RenderGlyphParams {
        font_id,
        glyph_id: text_system
            .glyph_for_char(font_id, 'A')
            .context("no glyph for 'A'")?,
        font_size: px(24.),
        subpixel_variant: Default::default(),
        scale_factor: 1.,
        is_emoji: true,
        subpixel_rendering: false,
        dilation: 0,
    };
    let bounds = text_system.glyph_raster_bounds(&params)?;
    let (size, pixels) = text_system.rasterize_glyph(&params, bounds)?;
    assert_eq!(
        pixels.len(),
        size.width.0 as usize * size.height.0 as usize * 4
    );
    assert!(
        pixels
            .chunks_exact(4)
            .all(|pixel| matches!(pixel, [0, 0, 0, _])),
        "every pixel is black"
    );
    assert!(
        pixels.chunks_exact(4).any(|pixel| pixel[3] > 0),
        "the glyph is drawn"
    );
    Ok(())
}

/// A glyph and the face it was drawn from.
///
/// Text systems may give one face several `FontId`s, so faces are told apart by their metrics.
#[derive(Debug, PartialEq)]
struct FaceGlyph {
    glyph_id: GlyphId,
    units_per_em: u32,
    ascent: f32,
    descent: f32,
}

impl FaceGlyph {
    fn new(text_system: &dyn PlatformTextSystem, font_id: FontId, glyph_id: GlyphId) -> Self {
        let FontMetrics {
            units_per_em,
            ascent,
            descent,
            ..
        } = text_system.font_metrics(font_id);
        Self {
            glyph_id,
            units_per_em,
            ascent,
            descent,
        }
    }
}

/// Shaping a line again after adding fonts lays it out afresh instead of returning the layout
/// cached before, because the added fonts can change which font a run resolves to.
#[test]
fn adding_fonts_invalidates_cached_line_layouts() -> Result<()> {
    let text_system = Arc::new(TextSystem::new(text_system_with_ibm_plex()?));
    let window_text_system = WindowTextSystem::new(text_system.clone());
    let text: SharedString = "cached text".into();
    let runs = [TextRun {
        len: text.len(),
        font: font("IBM Plex Sans"),
        ..Default::default()
    }];

    let first_layout = window_text_system.shape_line(text.clone(), px(14.), &runs, None);
    let cached_layout = window_text_system.shape_line(text.clone(), px(14.), &runs, None);
    assert!(std::ptr::eq::<LineLayout>(
        &**first_layout,
        &**cached_layout
    ));

    text_system.add_fonts(vec![Cow::Borrowed(LILEX)])?;

    let refreshed_layout = window_text_system.shape_line(text, px(14.), &runs, None);
    assert!(!std::ptr::eq::<LineLayout>(
        &**first_layout,
        &**refreshed_layout
    ));
    Ok(())
}

/// A grapheme no font covers is reported whole to the missing-glyph sink, with the spacing class
/// of the font its run asked for, and nothing is reported once the sink is removed.
#[test]
fn graphemes_no_font_covers_are_reported() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(IBM_PLEX), Cow::Borrowed(LILEX)])?;
    let sink = Arc::new(CollectedMissingGlyphs::default());
    text_system.set_missing_glyph_sink(Some(sink.clone()));
    let uncovered = UNCOVERED_GRAPHEME;
    let text = format!("a{uncovered}b");
    for (family, font_class) in [
        ("IBM Plex Sans", FallbackFontClass::Proportional),
        ("Lilex", FallbackFontClass::Monospace),
    ] {
        let font_id = text_system.font_id(&font(family))?;
        let runs = [FontRun {
            font_id,
            len: text.len(),
        }];
        text_system.layout_line(&text, px(16.), &runs);
        assert_eq!(
            sink.take(),
            [MissingGlyph::new(uncovered.into(), font_class)],
            "{family}"
        );
    }

    text_system.set_missing_glyph_sink(None);
    let font_id = text_system.font_id(&font("IBM Plex Sans"))?;
    let runs = [FontRun {
        font_id,
        len: text.len(),
    }];
    text_system.layout_line(&text, px(16.), &runs);
    assert_eq!(sink.take(), []);
    Ok(())
}

/// The glyph shaped for the character at `index`.
fn shaped_glyph_at(
    text_system: &dyn PlatformTextSystem,
    layout: &LineLayout,
    index: usize,
) -> Option<FaceGlyph> {
    layout.runs.iter().find_map(|run| {
        let glyph = run.glyphs.iter().find(|glyph| glyph.index == index)?;
        Some(FaceGlyph::new(text_system, run.font_id, glyph.id))
    })
}

/// The glyph `font_id` has for `character`.
fn expected_glyph(
    text_system: &dyn PlatformTextSystem,
    font_id: FontId,
    character: char,
) -> Option<FaceGlyph> {
    let glyph_id = text_system.glyph_for_char(font_id, character)?;
    Some(FaceGlyph::new(text_system, font_id, glyph_id))
}

fn assert_ascent_and_descent(layout: &LineLayout, expected: (Pixels, Pixels), context: &str) {
    let (ascent, descent) = expected;
    assert!(
        (layout.ascent - ascent).abs() < px(0.01) && (layout.descent - descent).abs() < px(0.01),
        "{context}: expected ascent and descent {expected:?}, got {:?}",
        (layout.ascent, layout.descent)
    );
}

/// A shaped letter's glyph and advance, to tell whether a feature changed it.
#[derive(Debug)]
struct ShapedLetter {
    glyph_id: GlyphId,
    width: Pixels,
}

impl ShapedLetter {
    fn differs_from(&self, other: &ShapedLetter) -> bool {
        let ShapedLetter { glyph_id, width } = self;
        *glyph_id != other.glyph_id || (*width - other.width).abs() > px(0.01)
    }
}

fn shaped_letter(
    text_system: &dyn PlatformTextSystem,
    font_id: FontId,
    text: &str,
    font_size: Pixels,
) -> Result<ShapedLetter> {
    let layout = text_system.layout_line(
        text,
        font_size,
        &[FontRun {
            font_id,
            len: text.len(),
        }],
    );
    let glyph = layout
        .runs
        .iter()
        .flat_map(|run| &run.glyphs)
        .next()
        .context("no glyph")?;
    Ok(ShapedLetter {
        glyph_id: glyph.id,
        width: layout.width,
    })
}

/// The letter's own glyph at its own advance, as no feature changes it.
fn unchanged_letter(
    text_system: &dyn PlatformTextSystem,
    font_id: FontId,
    letter: char,
    font_size: Pixels,
) -> Result<ShapedLetter> {
    let glyph_id = text_system
        .glyph_for_char(font_id, letter)
        .with_context(|| format!("no glyph for {letter:?}"))?;
    let advance = text_system.advance(font_id, glyph_id)?.width;
    let units_per_em = text_system.font_metrics(font_id).units_per_em;
    Ok(ShapedLetter {
        glyph_id,
        width: font_size * (advance / units_per_em as f32),
    })
}

/// Four times the width of a laid-out space in `font_id` at `font_size`, so a tab lines up with
/// four typed spaces even where the platform adjusts spacing, as CoreText does with tracking.
fn tab_interval(
    text_system: &dyn PlatformTextSystem,
    font_id: FontId,
    font_size: Pixels,
) -> Pixels {
    let space = text_system.layout_line(" ", font_size, &[FontRun { font_id, len: 1 }]);
    space.width * 4.
}

fn text_system_with_ibm_plex() -> Result<Arc<dyn PlatformTextSystem>> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(IBM_PLEX)])?;
    Ok(text_system)
}

/// The ids of every glyph in `layout`, in order.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn glyph_ids(layout: &LineLayout) -> Vec<GlyphId> {
    layout
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.id))
        .collect()
}

/// Lays `text` out in a single IBM Plex Sans run at 14px.
fn layout_text(text_system: &dyn PlatformTextSystem, text: &str) -> Result<LineLayout> {
    let font_id = text_system.font_id(&font("IBM Plex Sans"))?;
    let runs = [FontRun {
        len: text.len(),
        font_id,
    }];
    Ok(text_system.layout_line(text, px(14.), &runs))
}

/// The width of the ink `character` draws at 64px.
fn ink_width(
    text_system: &dyn PlatformTextSystem,
    font_id: FontId,
    character: char,
) -> Result<i32> {
    let glyph_id = text_system
        .glyph_for_char(font_id, character)
        .with_context(|| format!("no glyph for {character:?}"))?;
    glyph_ink_width(text_system, font_id, glyph_id)
}

/// The width of the ink `glyph_id` draws at 64px.
fn glyph_ink_width(
    text_system: &dyn PlatformTextSystem,
    font_id: FontId,
    glyph_id: GlyphId,
) -> Result<i32> {
    let bounds = text_system.glyph_raster_bounds(&RenderGlyphParams {
        font_id,
        glyph_id,
        font_size: px(64.),
        subpixel_variant: Default::default(),
        scale_factor: 1.,
        is_emoji: false,
        subpixel_rendering: false,
        dilation: 0,
    })?;
    Ok(bounds.size.width.0)
}

/// A grapheme no font has a glyph for: a noncharacter, which fonts don't map, followed by a
/// combining mark that most fonts do map.
const UNCOVERED_GRAPHEME: &str = "\u{10FFFF}\u{0301}";

/// Missing glyphs reported to the sink since the last [`CollectedMissingGlyphs::take`].
#[derive(Default)]
struct CollectedMissingGlyphs(Mutex<Vec<MissingGlyph>>);

impl CollectedMissingGlyphs {
    fn take(&self) -> Vec<MissingGlyph> {
        mem::take(&mut *self.0.lock().unwrap_or_else(|error| error.into_inner()))
    }
}

impl MissingGlyphSink for CollectedMissingGlyphs {
    fn report(&self, missing_glyphs: Vec<MissingGlyph>) {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .extend(missing_glyphs);
    }
}
