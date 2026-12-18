use super::ui_hosts::*;
use super::*;

fn spec(id: &str, title: &str) -> CommandSpec {
    CommandSpec {
        id: id.into(),
        title: title.into(),
    }
}

#[test]
fn test_register_command_validation() {
    let mut state = LatheState {
        initializing: true,
        ..Default::default()
    };

    assert!(register_command(&mut state, spec("say-hello", " Say Hello ")).is_ok());
    assert_eq!(&*state.commands[0].title, "Say Hello");
    assert!(register_command(&mut state, spec("say-hello", "Again")).is_err());
    assert!(register_command(&mut state, spec("Say_Hello", "Bad id")).is_err());
    assert!(register_command(&mut state, spec("", "Empty id")).is_err());
    assert!(register_command(&mut state, spec("no-title", "  ")).is_err());

    state.initializing = false;
    assert!(register_command(&mut state, spec("late", "Too Late")).is_err());
    assert_eq!(state.commands.len(), 1);
}

#[test]
fn test_register_panels_and_previews() {
    use v0_2_0::lathe::extension0_2_0::surfaces::{DockSide, PanelSpec, PreviewSpec};
    let panel = |id: &str, title: &str| PanelSpec {
        id: id.into(),
        title: title.into(),
        icon: None,
        dock: DockSide::Left,
    };
    let preview = |id: &str, suffixes: &[&str]| PreviewSpec {
        id: id.into(),
        title: "Preview".into(),
        file_suffixes: suffixes.iter().map(|suffix| suffix.to_string()).collect(),
    };
    let mut state = LatheState::default();
    assert!(
        register_panel(&mut state, panel("a", "A"))
            .unwrap_err()
            .to_string()
            .contains("while the extension initializes")
    );
    state.initializing = true;
    register_panel(&mut state, panel("a", "A")).unwrap();
    assert!(
        register_panel(&mut state, panel("a", "A")).is_err(),
        "duplicate"
    );
    assert!(register_panel(&mut state, panel("Bad Id", "A")).is_err());
    assert!(
        register_panel(&mut state, panel("b", "  ")).is_err(),
        "blank title"
    );
    for id in ["b", "c", "d"] {
        register_panel(&mut state, panel(id, id)).unwrap();
    }
    assert!(
        register_panel(&mut state, panel("e", "E"))
            .unwrap_err()
            .to_string()
            .contains("at most")
    );

    register_preview(&mut state, preview("csv", &[".csv", "Dockerfile"])).unwrap();
    assert!(register_preview(&mut state, preview("none", &[])).is_err());
    assert!(register_preview(&mut state, preview("slash", &["a/b"])).is_err());
    assert!(register_preview(&mut state, preview("empty", &[""])).is_err());
    assert!(state.previews[0].matches("x.csv") && state.previews[0].matches("Dockerfile"));
    assert!(!state.previews[0].matches("x.csv.bak"));
}

#[test]
fn test_validate_ranges() {
    let text = "héllo";
    assert!(validate_ranges(text, &[0..1, 1..3, 6..6], true).is_ok());
    assert!(validate_ranges(text, &[0..2], true).is_err(), "inside é");
    assert!(
        validate_ranges(text, &[0..7], true).is_err(),
        "past the end"
    );
    #[allow(clippy::reversed_empty_ranges)]
    let reversed = [3..1];
    assert!(validate_ranges(text, &reversed, true).is_err());
    assert!(
        validate_ranges(text, &[0..3, 1..4], true).is_err(),
        "overlap"
    );
    assert!(
        validate_ranges(text, &[3..4, 0..1], true).is_err(),
        "unsorted"
    );
    assert!(
        validate_ranges(text, &[3..4, 0..1], false).is_ok(),
        "selections may be in any order"
    );
}

#[test]
fn test_grants() {
    let mut grants = LatheGrants::default();
    grants.grant("a".into(), [LatheCapability::BufferRead]);
    grants.grant("a".into(), [LatheCapability::UiStatus]);
    assert_eq!(
        grants.granted("a"),
        BTreeSet::from_iter([LatheCapability::BufferRead, LatheCapability::UiStatus])
    );
    assert!(grants.granted("b").is_empty());

    let round_tripped: LatheGrants =
        serde_json::from_str(&serde_json::to_string(&grants).unwrap()).unwrap();
    assert_eq!(round_tripped, grants);

    grants
        .extensions
        .get_mut("a")
        .unwrap()
        .insert("from-a-newer-lathe".into());
    assert_eq!(grants.granted("a").len(), 2, "unknown names are ignored");

    grants.revoke("a");
    assert!(grants.granted("a").is_empty());
}

#[test]
fn test_truncate_chars() {
    assert_eq!(truncate_chars("héllo", 10), "héllo");
    assert_eq!(truncate_chars("héllo", 2), "hé…");
    assert_eq!(truncate_chars("", 0), "");
}

#[test]
fn test_validate_agent_thread() {
    assert!(validate_agent_thread("Fix it", "Please fix it").is_ok());
    assert!(validate_agent_thread(" ", "Please fix it").is_err());
    assert!(validate_agent_thread("Fix it", "\n").is_err());
    let long_title = "x".repeat(MAX_AGENT_THREAD_TITLE_CHARS + 1);
    assert!(validate_agent_thread(&long_title, "Please fix it").is_err());
    let long_prompt = "é".repeat(MAX_AGENT_THREAD_PROMPT_CHARS + 1);
    assert!(validate_agent_thread("Fix it", &long_prompt).is_err());
    let longest_prompt = "é".repeat(MAX_AGENT_THREAD_PROMPT_CHARS);
    assert!(validate_agent_thread("Fix it", &longest_prompt).is_ok());
}

#[test]
fn test_parse_command_arguments() {
    assert_eq!(
        parse_command_arguments("").unwrap(),
        Vec::<serde_json::Value>::new()
    );
    assert_eq!(
        parse_command_arguments(r#"[1, "two"]"#).unwrap(),
        vec![serde_json::json!(1), serde_json::json!("two")]
    );
    assert!(parse_command_arguments(r#"{"not": "an array"}"#).is_err());
    assert!(parse_command_arguments("[1,").is_err());
}

#[test]
fn test_capability_parsing() {
    let capabilities =
        LatheCapability::parse_all(&["buffer:read".into(), "buffer:write".into()]).unwrap();
    assert_eq!(capabilities.len(), 2);
    assert!(LatheCapability::parse_all(&["buffer:delete".into()]).is_err());
}

#[test]
fn test_api_version_gating() {
    let version = Version::new(0, 1, 0);
    assert!(is_supported_api_version(ReleaseChannel::Beta, &version));
    assert!(
        is_supported_api_version(ReleaseChannel::Beta, &Version::new(0, 2, 3)),
        "0.2.x extensions load"
    );
    assert!(is_supported_api_version(ReleaseChannel::Dev, &version));
    assert!(
        is_supported_api_version(ReleaseChannel::Beta, &Version::new(0, 1, 7)),
        "a patch release of lathe_extension_api still loads"
    );
    assert!(!is_supported_api_version(
        ReleaseChannel::Beta,
        &Version::new(0, 3, 0)
    ));
    assert!(
        is_supported_api_version(ReleaseChannel::Stable, &Version::new(0, 1, 2)),
        "0.1 extensions load on Stable"
    );
    assert!(
        is_supported_api_version(ReleaseChannel::Stable, &Version::new(0, 2, 0)),
        "0.2 alpha extensions load on Stable"
    );
    assert!(!is_supported_api_version(
        ReleaseChannel::Stable,
        &Version::new(0, 3, 0)
    ));
}

/// The legacy types have the same names and fields as the current ones, so a
/// faithful conversion prints the same. This catches fields copied into the
/// wrong place, which the compiler can't when they share a type.
#[test]
fn test_legacy_view_conversion_keeps_every_field() {
    use super::legacy_views::lathe::extension::views as legacy;

    let nodes = vec![
        legacy::NodeKind::Column,
        legacy::NodeKind::Row,
        legacy::NodeKind::Scroll,
        legacy::NodeKind::Text(legacy::TextNode {
            text: "text".into(),
            style: legacy::TextStyle::Code,
            tone: legacy::Tone::Warning,
        }),
        legacy::NodeKind::Button(legacy::ButtonNode {
            id: "button".into(),
            label: "label".into(),
            icon: Some("icon".into()),
            tooltip: Some("tooltip".into()),
            disabled: true,
        }),
        legacy::NodeKind::ListItem(legacy::ListItemNode {
            id: "item".into(),
            label: "label".into(),
            detail: Some("detail".into()),
            icon: Some("icon".into()),
            tooltip: Some("tooltip".into()),
            selected: true,
            disabled: false,
            indent: 3,
            disclosure: legacy::Disclosure::Collapsed,
            menu: vec![legacy::MenuEntry {
                id: "entry".into(),
                label: "Entry".into(),
            }],
        }),
        legacy::NodeKind::TextInput(legacy::TextInputNode {
            id: "input".into(),
            value: "value".into(),
            placeholder: Some("placeholder".into()),
            disabled: true,
        }),
        legacy::NodeKind::Checkbox(legacy::CheckboxNode {
            id: "checkbox".into(),
            label: "label".into(),
            checked: true,
            disabled: false,
        }),
        legacy::NodeKind::Badge(legacy::BadgeNode {
            text: "badge".into(),
            tone: legacy::Tone::Success,
        }),
        legacy::NodeKind::Select(legacy::SelectNode {
            id: "select".into(),
            options: vec![legacy::SelectOption {
                value: "value".into(),
                label: "label".into(),
            }],
            selected: Some("value".into()),
            placeholder: Some("placeholder".into()),
            disabled: true,
        }),
        legacy::NodeKind::VirtualList(legacy::VirtualListNode {
            id: "list".into(),
            row_count: 7,
            revision: 9,
        }),
        legacy::NodeKind::Progress(legacy::ProgressNode {
            fraction: Some(0.25),
            label: Some("progress".into()),
        }),
        legacy::NodeKind::Markdown("**markdown**".into()),
        legacy::NodeKind::Icon("icon".into()),
        legacy::NodeKind::Divider,
        legacy::NodeKind::Spacer,
    ];
    let view = legacy::View {
        nodes: nodes
            .into_iter()
            .enumerate()
            .map(|(index, kind)| legacy::Node {
                kind,
                children: vec![index as u32],
            })
            .collect(),
    };

    let expected = format!("{view:?}");
    let converted = super::legacy_views::to_current_view(view);
    assert_eq!(format!("{converted:?}"), expected);
}
