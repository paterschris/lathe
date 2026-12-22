use super::*;

fn container(kind: NodeKind, children: &[u32]) -> Node {
    Node {
        kind,
        children: children.to_vec(),
    }
}

fn leaf(kind: NodeKind) -> Node {
    Node {
        kind,
        children: Vec::new(),
    }
}

fn button(id: &str) -> NodeKind {
    NodeKind::Button {
        id: id.into(),
        label: "Go".into(),
        icon: None,
        tooltip: None,
        disabled: false,
    }
}

fn input(id: &str) -> NodeKind {
    NodeKind::TextInput {
        id: id.into(),
        value: "".into(),
        placeholder: None,
        disabled: false,
    }
}

fn list_item(id: &str, indent: u8) -> NodeKind {
    NodeKind::ListItem {
        id: id.into(),
        label: id.into(),
        detail: None,
        icon: None,
        tooltip: None,
        selected: false,
        disabled: false,
        indent,
        disclosure: Disclosure::None,
        menu: Vec::new(),
    }
}

fn error(nodes: Vec<Node>) -> String {
    format!("{:#}", validate(nodes).unwrap_err())
}

#[test]
fn test_valid_view() {
    let view = validate(vec![
        container(NodeKind::Column, &[1, 2]),
        leaf(NodeKind::Text {
            text: "Hi".into(),
            style: TextStyle::Heading,
            tone: Tone::Neutral,
        }),
        container(NodeKind::Row, &[3]),
        leaf(button("go")),
    ])
    .unwrap();
    assert_eq!(view.len(), 4);
    assert!(view.has_element("go"));
    assert!(!view.has_element("missing"));
    assert_eq!(view.root().children, vec![1, 2]);
}

#[test]
fn test_rejected_views() {
    assert!(error(vec![]).contains("root"));
    assert!(error(vec![container(NodeKind::Column, &[5])]).contains("doesn't exist"));
    assert!(
        error(vec![
            container(NodeKind::Column, &[1]),
            container(NodeKind::Row, &[0])
        ])
        .contains("more than once"),
        "cycle back to the root"
    );
    assert!(
        error(vec![
            container(NodeKind::Column, &[1, 2]),
            container(NodeKind::Row, &[3]),
            container(NodeKind::Row, &[3]),
            leaf(NodeKind::Divider),
        ])
        .contains("more than once"),
        "shared child"
    );
    assert!(
        error(vec![
            container(NodeKind::Column, &[]),
            leaf(NodeKind::Divider)
        ])
        .contains("isn't reachable")
    );
    assert!(error(vec![container(button("x"), &[0])]).contains("only rows, columns and scrolls"));
    assert!(
        error(vec![
            container(NodeKind::Column, &[1, 2]),
            leaf(button("same")),
            leaf(button("same"))
        ])
        .contains("more than once"),
        "duplicate element id"
    );
    assert!(error(vec![container(NodeKind::Column, &[1]), leaf(button(""))]).contains("empty"));
    assert!(
        error(vec![leaf(NodeKind::Text {
            text: "x".repeat(MAX_TEXT_CHARS + 1).into(),
            style: TextStyle::Body,
            tone: Tone::Neutral,
        })])
        .contains("longer than")
    );
}

#[test]
fn test_inputs_scroll_and_indent() {
    assert!(
        error(vec![
            container(NodeKind::Column, &[1, 2]),
            leaf(input("x")),
            leaf(button("x")),
        ])
        .contains("more than once"),
        "an input and a button can't share an id"
    );
    assert!(
        error(vec![
            container(NodeKind::Column, &[1]),
            leaf(list_item("deep", MAX_INDENT + 1)),
        ])
        .contains("indent")
    );
    assert!(
        validate(vec![
            container(NodeKind::Scroll, &[1, 2]),
            leaf(list_item("shallow", MAX_INDENT)),
            leaf(input("filter")),
        ])
        .is_ok(),
        "a scroll can hold children"
    );
}

#[test]
fn test_menus_selects_progress_and_markdown() {
    let column = |children: &[u32]| container(NodeKind::Column, children);
    let entry = |id: &str| MenuEntry {
        id: id.into(),
        label: id.into(),
    };
    let mut item = list_item("item", 0);
    if let NodeKind::ListItem { menu, .. } = &mut item {
        *menu = vec![entry("a"), entry("a")];
    }
    assert!(error(vec![column(&[1]), leaf(item)]).contains("menu entry id"));

    let select = |selected: Option<&str>| NodeKind::Select {
        id: "sort".into(),
        options: vec![SelectOption {
            value: "name".into(),
            label: "Name".into(),
        }],
        selected: selected.map(Into::into),
        placeholder: None,
        disabled: false,
    };
    assert!(validate(vec![column(&[1]), leaf(select(Some("name")))]).is_ok());
    assert!(error(vec![column(&[1]), leaf(select(Some("size")))]).contains("not one of"));
    assert!(
        error(vec![
            column(&[1, 2]),
            leaf(select(None)),
            leaf(button("sort"))
        ])
        .contains("more than once"),
        "a select's id is an element id"
    );

    let progress = |fraction: f32| NodeKind::Progress {
        fraction: Some(fraction),
        label: None,
    };
    assert!(validate(vec![column(&[1]), leaf(progress(1.0))]).is_ok());
    assert!(error(vec![column(&[1]), leaf(progress(1.5))]).contains("fraction"));
    assert!(error(vec![column(&[1]), leaf(progress(f32::NAN))]).contains("fraction"));

    assert!(
        error(vec![
            column(&[1]),
            leaf(NodeKind::Markdown(
                "x".repeat(MAX_MARKDOWN_CHARS + 1).into()
            )),
        ])
        .contains("markdown")
    );
}

#[test]
fn test_virtual_lists_and_rows() {
    let list = |row_count: u32| NodeKind::VirtualList {
        id: "files".into(),
        row_count,
        revision: 0,
    };
    let column = |children: &[u32]| container(NodeKind::Column, children);
    assert!(validate(vec![column(&[1]), leaf(list(MAX_VIRTUAL_ROWS))]).is_ok());
    assert!(error(vec![column(&[1]), leaf(list(MAX_VIRTUAL_ROWS + 1))]).contains("at most"));

    let rows = vec![list_item("a", 0), list_item("b", 1)];
    assert!(validate_rows(&rows, 2).is_ok());
    assert!(
        validate_rows(&rows, 1)
            .unwrap_err()
            .to_string()
            .contains("asked for 1")
    );
    assert!(
        validate_rows(&[list_item("a", 0), list_item("a", 0)], 2)
            .unwrap_err()
            .to_string()
            .contains("more than once")
    );
    assert!(validate_rows(&[NodeKind::Divider], 1).is_err());
    assert!(validate_rows(&[list_item("deep", MAX_INDENT + 1)], 1).is_err());
}

#[test]
fn test_depth_and_size_limits() {
    let deep = (0..=MAX_DEPTH as u32)
        .map(|index| {
            let next = index + 1;
            if (next as usize) <= MAX_DEPTH {
                container(NodeKind::Column, &[next])
            } else {
                leaf(NodeKind::Divider)
            }
        })
        .collect::<Vec<_>>();
    assert!(error(deep).contains("levels deep"));

    let mut wide = vec![container(
        NodeKind::Column,
        &(1..=MAX_NODES as u32).collect::<Vec<_>>(),
    )];
    wide.extend((0..MAX_NODES).map(|_| leaf(NodeKind::Divider)));
    assert!(error(wide).contains("at most"));
}

fn image(bytes: usize, alt: Option<&str>) -> NodeKind {
    NodeKind::Image {
        image: ViewImage::new(gpui::ImageFormat::PNG, vec![1; bytes]),
        alt: alt.map(Into::into),
    }
}

#[test]
fn test_images() {
    let fits = validate(vec![
        container(NodeKind::Column, &[1, 2]),
        leaf(image(MAX_IMAGE_BYTES_PER_VIEW / 2, Some("A diagram"))),
        leaf(image(MAX_IMAGE_BYTES_PER_VIEW / 2, None)),
    ]);
    assert!(fits.is_ok(), "{:?}", fits.err());

    let too_big = validate(vec![
        container(NodeKind::Column, &[1, 2]),
        leaf(image(MAX_IMAGE_BYTES_PER_VIEW / 2, None)),
        leaf(image(MAX_IMAGE_BYTES_PER_VIEW / 2 + 1, None)),
    ]);
    assert!(
        too_big.is_err(),
        "the limit is for the view, not each image"
    );

    let empty = validate(vec![
        container(NodeKind::Column, &[1]),
        leaf(image(0, None)),
    ]);
    assert!(empty.is_err());

    let long_alt = "a".repeat(MAX_TEXT_CHARS + 1);
    let long_alt = validate(vec![
        container(NodeKind::Column, &[1]),
        leaf(image(4, Some(&long_alt))),
    ]);
    assert!(long_alt.is_err());

    let with_children = validate(vec![
        container(NodeKind::Column, &[1]),
        container(image(4, None), &[2]),
        leaf(NodeKind::Divider),
    ]);
    assert!(with_children.is_err(), "images aren't containers");
}

#[test]
fn test_image_equality_and_debug() {
    let first = ViewImage::new(gpui::ImageFormat::SVG, b"<svg/>".to_vec());
    let same_bytes = ViewImage::new(gpui::ImageFormat::SVG, b"<svg/>".to_vec());
    let other = ViewImage::new(gpui::ImageFormat::SVG, b"<svg></svg>".to_vec());
    assert_eq!(first, same_bytes);
    assert_eq!(first.id(), same_bytes.id());
    assert_ne!(first, other);
    assert_eq!(format!("{first:?}"), "ViewImage { format: Svg, bytes: 6 }");
}
