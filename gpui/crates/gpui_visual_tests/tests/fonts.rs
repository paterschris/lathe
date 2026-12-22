//! The bundled fonts cover the text scenes draw, so no scene depends on the machine's fonts.

use anyhow::{Context as _, Result};
use gpui::{Font, FontId, FontRun, PlatformTextSystem, font, px};
use gpui_visual_tests::{
    SCRIPT_SAMPLES, TOFU_FONT, WRAPPED_SCRIPT_SAMPLES, bundled_fonts, fallback_fonts,
};

/// The platform's text system with the bundled fonts, the font scenes draw text in by default,
/// and the tofu font's ID.
fn text_system() -> Result<(std::sync::Arc<dyn PlatformTextSystem>, FontId, FontId)> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(bundled_fonts()?)?;
    let ui_font = text_system.font_id(&Font {
        fallbacks: Some(fallback_fonts(&[])),
        ..font("IBM Plex Sans")
    })?;
    let tofu = text_system
        .font_id(&font(TOFU_FONT))
        .context("loading the tofu font")?;
    Ok((text_system, ui_font, tofu))
}

/// The characters of `text` that shape with `font_id`.
fn characters_drawn_with(
    text_system: &dyn PlatformTextSystem,
    text: &str,
    ui_font: FontId,
    font_id: FontId,
) -> Vec<char> {
    let layout = text_system.layout_line(
        text,
        px(16.),
        &[FontRun {
            len: text.len(),
            font_id: ui_font,
        }],
    );
    let mut characters: Vec<char> = layout
        .runs
        .iter()
        .filter(|run| run.font_id == font_id)
        .flat_map(|run| run.glyphs.iter())
        .filter_map(|glyph| text[glyph.index..].chars().next())
        .collect();
    characters.sort_unstable();
    characters.dedup();
    characters
}

#[test]
fn bundled_fonts_cover_every_script_sample() -> Result<()> {
    let (text_system, ui_font, tofu) = text_system()?;
    let uncovered: Vec<String> = SCRIPT_SAMPLES
        .iter()
        .chain(&WRAPPED_SCRIPT_SAMPLES)
        .filter_map(|(name, sample)| {
            let missing = characters_drawn_with(&*text_system, sample, ui_font, tofu);
            (!missing.is_empty()).then(|| format!("{name}: {missing:?}"))
        })
        .collect();
    assert!(
        uncovered.is_empty(),
        "no bundled font covers these characters, which draw as tofu:\n{}",
        uncovered.join("\n")
    );
    Ok(())
}

/// Shape each sample separately. Core Text can keep drawing with the previous character's
/// font even when it wouldn't pick that font for the next character on its own (#470).
#[test]
fn tofu_covers_bmp_and_supplementary_characters() -> Result<()> {
    let (text_system, ui_font, tofu) = text_system()?;
    for ch in [
        '\u{10000}',
        '\u{10001}',
        '\u{16A0}',
        '\u{E000}',
        '\u{F0000}',
    ] {
        let drawn = characters_drawn_with(&*text_system, &ch.to_string(), ui_font, tofu);
        assert_eq!(drawn, [ch], "expected U+{:04X} to draw as tofu", ch as u32);
    }
    Ok(())
}

/// Check that a run of uncovered characters stays in the tofu font, including an emoji.
#[test]
fn uncovered_characters_fall_back_to_the_tofu_font() -> Result<()> {
    let (text_system, ui_font, tofu) = text_system()?;
    let text = "\u{E000}\u{F0000}\u{1F600}";
    let drawn = characters_drawn_with(&*text_system, text, ui_font, tofu);
    let mut expected: Vec<char> = text.chars().collect();
    expected.sort_unstable();
    assert_eq!(
        drawn, expected,
        "only {drawn:?} of {text:?} drew with the tofu font"
    );
    Ok(())
}
