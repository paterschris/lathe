use super::*;

// Proves the field enums cover every struct field on which the light and
// dark palettes disagree; a field missing from the enum leaves the light
// value in place and fails the equality check.
#[test]
fn theme_color_field_covers_all_theme_colors() {
    let mut light = ThemeColors::light();
    let dark = ThemeColors::dark();
    for field in ThemeColorField::iter() {
        light.set_color(field, dark.color(field));
    }
    // Setting an optional color makes it explicit, where the palette
    // leaves it unset and falls back to another color.
    let code_lens = dark.color(ThemeColorField::EditorCodeLensForeground);
    assert_eq!(
        light,
        ThemeColors {
            editor_code_lens_foreground: Some(code_lens),
            ..dark
        }
    );
}

#[test]
fn status_color_field_covers_all_status_colors() {
    let mut light = StatusColors::light();
    let dark = StatusColors::dark();
    for field in StatusColorField::iter() {
        light.set_color(field, dark.color(field));
    }
    assert_eq!(light, dark);
}

#[test]
fn every_theme_color_field_is_categorized() {
    for field in ThemeColorField::iter() {
        assert_ne!(
            field.category(),
            ColorCategory::Other,
            "{} is uncategorized",
            field.as_ref()
        );
    }
}
