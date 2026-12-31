use super::tests::{button, init_test, leaf, open, take};
use super::*;
use extension_host::wasm_host::lathe_views::{Node, validate};
use gpui::TestAppContext;

fn list_item(id: &str, label: &str, detail: &str) -> Node {
    leaf(NodeKind::ListItem {
        id: id.into(),
        label: label.into(),
        detail: Some(detail.into()),
        icon: None,
        tooltip: None,
        selected: false,
        disabled: false,
        indent: 0,
        disclosure: Disclosure::None,
        menu: Vec::new(),
    })
}

#[gpui::test]
async fn test_list_item_in_a_row_lines_its_detail_up_with_the_column(cx: &mut TestAppContext) {
    init_test(cx);
    // `[icon button] [list item]` in a row, under a list item in the column:
    // the row's detail ends where the column item's does, rather than right
    // after its label.
    let view = validate(vec![
        Node {
            kind: NodeKind::Column,
            children: vec![1, 2],
        },
        list_item("header", "Workflows", "7"),
        Node {
            kind: NodeKind::Row,
            children: vec![3, 4],
        },
        button("open", "", "file_code:success"),
        list_item("workflow", "CI", "succeeded"),
    ])
    .expect("valid view");
    let (_host, _views, _recorded, cx) = open(view, cx);
    cx.simulate_resize(gpui::size(px(420.), px(300.)));
    cx.run_until_parked();
    let header = cx
        .debug_bounds("lathe-view-detail-header")
        .expect("header detail");
    let workflow = cx
        .debug_bounds("lathe-view-detail-workflow")
        .expect("row detail");
    assert!(
        (header.right() - workflow.right()).abs() <= px(1.),
        "the details end together: column {:?}, row {:?}",
        header,
        workflow
    );
}

#[gpui::test]
async fn test_detail_stays_whole_when_the_label_is_too_long(cx: &mut TestAppContext) {
    init_test(cx);
    let long = "psscriptanalyzer_psavoidusingwritehost_and_then_some_more_words".repeat(3);
    let view = validate(vec![
        Node {
            kind: NodeKind::Column,
            children: vec![1],
        },
        leaf(NodeKind::ListItem {
            id: "rule".into(),
            label: long.into(),
            detail: Some("PSScriptAnalyzer · Best Practice · 36".into()),
            icon: None,
            tooltip: None,
            selected: false,
            disabled: false,
            indent: 0,
            disclosure: Disclosure::Collapsed,
            menu: Vec::new(),
        }),
    ])
    .expect("valid view");
    let (_host, _views, _recorded, cx) = open(view, cx);
    cx.simulate_resize(gpui::size(px(420.), px(300.)));
    cx.run_until_parked();
    let row = cx
        .debug_bounds("lathe-view-element-rule")
        .expect("rule row");
    let detail = cx
        .debug_bounds("lathe-view-detail-rule")
        .expect("detail label");
    assert!(
        row.size.width <= px(420.),
        "the row fits the panel ({:?})",
        row.size.width
    );
    assert!(
        detail.right() <= row.right() + px(0.5),
        "the detail ends inside the row: detail {:?}, row {:?}",
        detail,
        row
    );
    assert!(
        detail.size.width > px(150.),
        "the detail keeps its full width ({:?}); the label is what shrinks",
        detail.size.width
    );
}

#[gpui::test]
async fn test_detail_wider_than_the_row_shortens_inside_it(cx: &mut TestAppContext) {
    init_test(cx);
    let view = validate(vec![
        Node {
            kind: NodeKind::Column,
            children: vec![1],
        },
        leaf(NodeKind::ListItem {
            id: "rule".into(),
            label: "rule".into(),
            detail: Some("PSScriptAnalyzer · Best Practice · ".repeat(8).into()),
            icon: None,
            tooltip: None,
            selected: false,
            disabled: false,
            indent: 0,
            disclosure: Disclosure::Collapsed,
            menu: Vec::new(),
        }),
    ])
    .expect("valid view");
    let (_host, _views, _recorded, cx) = open(view, cx);
    cx.simulate_resize(gpui::size(px(420.), px(300.)));
    cx.run_until_parked();
    let row = cx
        .debug_bounds("lathe-view-element-rule")
        .expect("rule row");
    let detail = cx
        .debug_bounds("lathe-view-detail-rule")
        .expect("detail label");
    assert!(
        detail.right() <= row.right() + px(0.5),
        "the detail ends inside the row: detail {:?}, row {:?}",
        detail,
        row
    );
}

#[gpui::test]
async fn test_tree_arrow_is_inside_the_row(cx: &mut TestAppContext) {
    init_test(cx);
    // `src` is a top-level tree row, expanded or collapsed.
    for disclosure in [Disclosure::Expanded, Disclosure::Collapsed] {
        let view = validate(vec![
            Node {
                kind: NodeKind::Column,
                children: vec![1],
            },
            leaf(NodeKind::ListItem {
                id: "src".into(),
                label: "src".into(),
                detail: None,
                icon: None,
                tooltip: None,
                selected: false,
                disabled: false,
                indent: 0,
                disclosure,
                menu: Vec::new(),
            }),
        ])
        .expect("valid view");
        let (_host, _views, recorded, cx) = open(view, cx);
        let bounds = cx
            .debug_bounds("lathe-view-element-src")
            .expect("the row is rendered");
        // Without hovering, near the row's left edge: the arrow.
        let near_left = gpui::point(bounds.origin.x + px(14.), bounds.center().y);
        cx.simulate_click(near_left, gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(
            take(&recorded),
            vec![(
                "src".to_string(),
                ViewEvent::Toggled(disclosure == Disclosure::Collapsed)
            )],
            "the arrow is visible and clickable at the row's left edge ({disclosure:?})"
        );
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(
            take(&recorded),
            vec![("src".to_string(), ViewEvent::Clicked)]
        );
    }
}
