use super::*;

#[test]
fn test_view_builder_indices() {
    let mut builder = ViewBuilder::column();
    builder
        .text("Title", TextStyle::Heading)
        .nested(true, |row| {
            row.button("ok", "OK", None)
                .spacer()
                .button("cancel", "Cancel", None);
        })
        .divider();
    let view = builder.build();

    assert!(matches!(view.nodes[0].kind, NodeKind::Column));
    assert_eq!(view.nodes[0].children, vec![1, 2, 6]);
    assert!(matches!(view.nodes[2].kind, NodeKind::Row));
    assert_eq!(view.nodes[2].children, vec![3, 4, 5]);
    assert!(matches!(view.nodes[6].kind, NodeKind::Divider));
    assert_eq!(view.nodes.len(), 7);
}

#[test]
fn test_view_builder_scroll_and_inputs() {
    let mut builder = ViewBuilder::column();
    builder
        .text_input("filter", "", Some("Filter"))
        .scrolling(|list| {
            list.tree_item("src", "src", 0, Disclosure::Expanded, false)
                .tree_item("main", "main.rs", 1, Disclosure::None, true);
        })
        .checkbox("hidden", "Show hidden", false)
        .badge("3", Tone::Warning);
    let view = builder.build();
    assert_eq!(view.nodes[0].children, vec![1, 2, 5, 6]);
    assert!(matches!(view.nodes[2].kind, NodeKind::Scroll));
    assert_eq!(view.nodes[2].children, vec![3, 4]);
    let NodeKind::ListItem(item) = &view.nodes[4].kind else {
        panic!("expected a list item");
    };
    assert_eq!((item.indent, item.selected), (1, true));
}

#[test]
fn test_view_builder_menu_select_progress_markdown() {
    let mut builder = ViewBuilder::column();
    builder
        .list_item("todo", "Fix it", None)
        .menu(&[("done", "Mark Done"), ("open", "Open")])
        .select("sort", &[("name", "Name"), ("size", "Size")], Some("size"))
        .progress(Some(0.5), Some("Indexing"))
        .markdown("# Hi")
        .menu(&[("ignored", "Ignored")]);
    let view = builder.build();
    let NodeKind::ListItem(item) = &view.nodes[1].kind else {
        panic!("expected a list item");
    };
    assert_eq!(item.menu.len(), 2);
    assert_eq!(item.menu[1].id, "open");
    let NodeKind::Select(select) = &view.nodes[2].kind else {
        panic!("expected a select");
    };
    assert_eq!(select.selected.as_deref(), Some("size"));
    assert!(matches!(&view.nodes[4].kind, NodeKind::Markdown(text) if text == "# Hi"));
}

#[test]
fn test_view_builder_image() {
    let mut builder = ViewBuilder::column();
    builder.scrolling(|scroll| {
        scroll.image(b"<svg/>".to_vec(), ImageFormat::Svg, Some("A diagram"));
    });
    let view = builder.build();
    assert_eq!(view.nodes[1].children, vec![2]);
    let NodeKind::Image(image) = &view.nodes[2].kind else {
        panic!("expected an image");
    };
    assert_eq!(image.data, b"<svg/>");
    assert!(matches!(image.format, ImageFormat::Svg));
    assert_eq!(image.alt.as_deref(), Some("A diagram"));
}
