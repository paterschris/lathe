use super::*;
use theme::{StatusColorField, ThemeRegistry};

fn default_styles() -> ThemeStyles {
    let registry = ThemeRegistry::new(Box::new(()));
    let name = registry
        .list_names()
        .into_iter()
        .next()
        .expect("the registry always holds the fallback theme");
    let theme = registry.get(&name).expect("listed theme exists");
    theme.styles.clone()
}

fn matching(styles: &ThemeStyles, filter: &ColorFilter) -> Vec<CustomizableColor> {
    styles
        .all_customizable_colors()
        .into_iter()
        .filter(|field| filter.matches(*field, styles))
        .collect()
}

#[test]
fn query_matches_keys_and_names_without_case() {
    let styles = default_styles();
    let by_key = matching(
        &styles,
        &ColorFilter {
            lathe_only: false,
            category: None,
            query: "status.error",
        },
    );
    assert!(by_key.contains(&CustomizableColor::Status(StatusColorField::Error)));
    assert!(by_key.iter().all(|field| {
        field.key(&styles).contains("status.error")
            || field
                .display_name(&styles)
                .to_lowercase()
                .contains("status.error")
    }));

    let shouted = matching(
        &styles,
        &ColorFilter {
            lathe_only: false,
            category: None,
            query: "  STATUS.ERROR ",
        },
    );
    assert_eq!(shouted, by_key);

    let error_field = CustomizableColor::Status(StatusColorField::Error);
    let name = error_field.display_name(&styles);
    let by_name = matching(
        &styles,
        &ColorFilter {
            lathe_only: false,
            category: None,
            query: &name.to_uppercase(),
        },
    );
    assert!(by_name.contains(&error_field));
}

#[test]
fn empty_query_filters_nothing_and_unknown_query_matches_nothing() {
    let styles = default_styles();
    let everything = styles.all_customizable_colors();
    let blank = matching(
        &styles,
        &ColorFilter {
            lathe_only: false,
            category: None,
            query: "   ",
        },
    );
    assert_eq!(blank, everything);

    let nothing = matching(
        &styles,
        &ColorFilter {
            lathe_only: false,
            category: None,
            query: "no color is called this",
        },
    );
    assert!(nothing.is_empty());
}

#[test]
fn lathe_only_composes_with_query() {
    let styles = default_styles();
    let all_tab = matching(
        &styles,
        &ColorFilter {
            lathe_only: false,
            category: None,
            query: "tab",
        },
    );
    let lathe_tab = matching(
        &styles,
        &ColorFilter {
            lathe_only: true,
            category: None,
            query: "tab",
        },
    );
    assert!(!lathe_tab.is_empty());
    assert!(lathe_tab.iter().all(CustomizableColor::is_lathe_custom));
    assert!(lathe_tab.iter().all(|field| all_tab.contains(field)));
    assert!(
        lathe_tab.len() < all_tab.len(),
        "non-Lathe tab colors are left out"
    );
}

#[test]
fn category_narrows_without_query() {
    let styles = default_styles();
    let status = matching(
        &styles,
        &ColorFilter {
            lathe_only: false,
            category: Some(ColorCategory::Status),
            query: "",
        },
    );
    assert!(!status.is_empty());
    assert!(
        status
            .iter()
            .all(|field| field.category() == ColorCategory::Status)
    );
}
