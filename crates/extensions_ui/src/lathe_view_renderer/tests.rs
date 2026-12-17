use super::*;
use extension_host::wasm_host::lathe_views::{Node, validate};
use gpui::{TestAppContext, VisualTestContext};
use parking_lot::Mutex;
use settings::SettingsStore;

pub(super) fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        editor::init(cx);
    });
}

fn leaf(kind: NodeKind) -> Node {
    Node {
        kind,
        children: Vec::new(),
    }
}

pub(super) fn sample_view(input_value: &str, checked: bool) -> LatheView {
    validate(vec![
        Node {
            kind: NodeKind::Column,
            children: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
        },
        leaf(NodeKind::Text {
            text: "Heading".into(),
            style: TextStyle::Heading,
            tone: Tone::Neutral,
        }),
        leaf(NodeKind::Button {
            id: "go".into(),
            label: "Go".into(),
            icon: Some("plus".into()),
            tooltip: Some("Go somewhere".into()),
            disabled: false,
        }),
        leaf(NodeKind::TextInput {
            id: "filter".into(),
            value: input_value.into(),
            placeholder: Some("Filter".into()),
            disabled: false,
        }),
        leaf(NodeKind::Checkbox {
            id: "hidden".into(),
            label: "Show hidden".into(),
            checked,
            disabled: false,
        }),
        leaf(NodeKind::Badge {
            text: "3".into(),
            tone: Tone::Warning,
        }),
        leaf(NodeKind::Text {
            text: "error".into(),
            style: TextStyle::Code,
            tone: Tone::Error,
        }),
        leaf(NodeKind::Icon("not_an_icon".into())),
        leaf(NodeKind::Divider),
        leaf(NodeKind::Spacer),
        Node {
            kind: NodeKind::Scroll,
            children: vec![11, 12],
        },
        leaf(NodeKind::ListItem {
            id: "src".into(),
            label: "src".into(),
            detail: None,
            icon: Some("folder".into()),
            tooltip: None,
            selected: false,
            disabled: false,
            indent: 0,
            disclosure: Disclosure::Collapsed,
            menu: Vec::new(),
        }),
        leaf(NodeKind::ListItem {
            id: "main".into(),
            label: "main.rs".into(),
            detail: Some("2 KB".into()),
            icon: None,
            tooltip: Some("src/main.rs".into()),
            selected: true,
            disabled: false,
            indent: 1,
            disclosure: Disclosure::None,
            menu: Vec::new(),
        }),
    ])
    .expect("valid view")
}

type Recorded = Arc<Mutex<Vec<(String, ViewEvent)>>>;

pub(super) fn open(
    view: LatheView,
    cx: &mut TestAppContext,
) -> (
    Entity<ExtensionViewHost>,
    Entity<ExtensionViews>,
    Recorded,
    &mut VisualTestContext,
) {
    let views = cx.new(|_| ExtensionViews::default());
    views.update(cx, |views, cx| {
        views.set_view("ext".into(), "main".into(), view);
        cx.notify();
    });
    let recorded = Recorded::default();
    // Events say which window they happened in, so an extension acts there
    // even if the user switches windows while it works.
    let host_window = Arc::new(Mutex::new(None::<AnyWindowHandle>));
    let sink: ViewEventSink = {
        let recorded = recorded.clone();
        let host_window = host_window.clone();
        Arc::new(
            move |extension_id, view_id, element_id, event, window, _cx| {
                assert_eq!((&*extension_id, &*view_id), ("ext", "main"));
                assert_eq!(Some(window), *host_window.lock());
                recorded.lock().push((element_id.to_string(), event));
            },
        )
    };
    let (host, cx) = cx.add_window_view({
        let views = views.clone();
        move |window, cx| {
            *host_window.lock() = Some(window.window_handle());
            ExtensionViewHost::with_sink("ext".into(), "main".into(), views, sink, window, cx)
        }
    });
    cx.run_until_parked();
    (host, views, recorded, cx)
}

pub(super) fn click(selector: &str, cx: &mut VisualTestContext) {
    // `debug_bounds` wants a `&'static str`; leaking a few test strings is fine.
    let name: &'static str = Box::leak(format!("lathe-view-element-{selector}").into_boxed_str());
    let bounds = cx
        .debug_bounds(name)
        .unwrap_or_else(|| panic!("{selector} was not rendered"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
}

pub(super) fn take(recorded: &Recorded) -> Vec<(String, ViewEvent)> {
    std::mem::take(&mut *recorded.lock())
}

#[test]
fn test_icon_names() {
    assert_eq!(icon_name("plus"), Some(IconName::Plus));
    assert_eq!(icon_name("not_an_icon"), None);
    assert_eq!(icon_name("check:success"), Some(IconName::Check));
    assert_eq!(icon_name("check:not_a_tone"), Some(IconName::Check));

    assert_eq!(icon_color("check", Color::Muted), Color::Muted);
    assert_eq!(icon_color("check:success", Color::Muted), Color::Success);
    assert_eq!(icon_color("stop:error", Color::Muted), Color::Error);
    assert_eq!(icon_color("check:neutral", Color::Muted), Color::Default);
    assert_eq!(icon_color("check:not_a_tone", Color::Muted), Color::Muted);
}

#[gpui::test]
async fn test_long_rows_scroll_sideways(cx: &mut TestAppContext) {
    init_test(cx);
    let long = "TODO: ".to_string() + &"a very long comment that goes on ".repeat(40);
    let row = |id: &str, label: &str| {
        leaf(NodeKind::ListItem {
            id: id.into(),
            label: label.into(),
            detail: None,
            icon: None,
            tooltip: None,
            selected: false,
            disabled: false,
            indent: 0,
            disclosure: Disclosure::None,
            menu: Vec::new(),
        })
    };
    let view = validate(vec![
        Node {
            kind: NodeKind::Scroll,
            children: vec![1, 2],
        },
        row("long", &long),
        row("short", "short"),
    ])
    .expect("valid view");
    let (_host, _views, _recorded, cx) = open(view, cx);
    let area = cx.debug_bounds("lathe-view-scroll-0").expect("scroll area");
    let content = cx
        .debug_bounds("lathe-view-scroll-content-0")
        .expect("scroll content");
    let long_row = cx
        .debug_bounds("lathe-view-element-long")
        .expect("long row");
    let short_row = cx
        .debug_bounds("lathe-view-element-short")
        .expect("short row");
    assert!(
        long_row.size.width > area.size.width,
        "the long row keeps its width ({:?}) instead of being squeezed into the \
         scroll area ({:?})",
        long_row.size.width,
        area.size.width
    );
    assert_eq!(content.size.width, long_row.size.width);
    assert_eq!(
        short_row.size.width, long_row.size.width,
        "short rows stretch to the widest row, so highlights line up"
    );
}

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

fn button(id: &str, label: &str, icon: &str) -> Node {
    leaf(NodeKind::Button {
        id: id.into(),
        label: label.into(),
        icon: Some(icon.into()),
        tooltip: Some("tip".into()),
        disabled: false,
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
async fn test_empty_label_button_is_a_compact_icon_button(cx: &mut TestAppContext) {
    init_test(cx);
    let view = validate(vec![
        Node {
            kind: NodeKind::Row,
            children: vec![1, 2],
        },
        button("icon-only", "", "stop:error"),
        button("labeled", "Stop", "stop:error"),
    ])
    .expect("valid view");
    let (_host, _views, recorded, cx) = open(view, cx);
    let icon_only = cx
        .debug_bounds("lathe-view-element-icon-only")
        .expect("icon-only button");
    let labeled = cx
        .debug_bounds("lathe-view-element-labeled")
        .expect("labeled button");
    assert!(
        icon_only.size.width < labeled.size.width,
        "the icon-only button ({:?}) is narrower than the labeled one ({:?})",
        icon_only.size.width,
        labeled.size.width
    );
    assert!(
        icon_only.size.width <= px(32.),
        "the icon-only button is compact ({:?})",
        icon_only.size.width
    );
    click("icon-only", cx);
    assert_eq!(
        take(&recorded),
        [("icon-only".to_string(), ViewEvent::Clicked)]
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
async fn test_panel_keeps_its_view_until_the_extension_redraws_for_its_window(
    cx: &mut TestAppContext,
) {
    init_test(cx);
    let row = |id: &str| {
        validate(vec![
            Node {
                kind: NodeKind::Column,
                children: vec![1],
            },
            leaf(NodeKind::ListItem {
                id: id.into(),
                label: id.into(),
                detail: None,
                icon: None,
                tooltip: None,
                selected: false,
                disabled: false,
                indent: 0,
                disclosure: Disclosure::None,
                menu: Vec::new(),
            }),
        ])
        .expect("valid view")
    };
    let views = cx.new(|_| ExtensionViews::default());
    views.update(cx, |views, cx| {
        views.set_view("ext".into(), "main".into(), row("this-window"));
        cx.notify();
    });
    let (_host, cx) = cx.add_window_view({
        let views = views.clone();
        move |window, cx| {
            ExtensionViewHost::with_sink(
                "ext".into(),
                "main".into(),
                views,
                Arc::new(|_, _, _, _, _, _| {}),
                window,
                cx,
            )
            .follow_active_window(window, cx)
        }
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert!(cx.update(|window, _| window.is_window_active()));
    assert!(cx.debug_bounds("lathe-view-element-this-window").is_some());

    // The user switched here, and the shared view still shows the window
    // they left while the extension's handler runs.
    views.update(cx, |views, cx| {
        views.start_window_redraw("ext".into());
        views.set_view("ext".into(), "main".into(), row("other-window"));
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("lathe-view-element-this-window").is_some());
    assert!(cx.debug_bounds("lathe-view-element-other-window").is_none());

    // Once the handler is done, what it drew is this window's.
    views.update(cx, |views, cx| {
        views.set_view("ext".into(), "main".into(), row("redrawn"));
        views.finish_window_redraw(&Arc::from("ext"));
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("lathe-view-element-redrawn").is_some());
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

#[gpui::test]
async fn test_removed_view_renders_nothing(cx: &mut TestAppContext) {
    init_test(cx);
    let (_host, views, _recorded, cx) = open(sample_view("", false), cx);
    assert!(cx.debug_bounds("lathe-view-element-go").is_some());
    views.update(cx, |views, cx| {
        views.remove("ext".into(), "main".into());
        cx.notify();
    });
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("lathe-view-element-go").is_none());
}
