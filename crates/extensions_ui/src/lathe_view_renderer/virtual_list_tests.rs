use super::*;
use extension_host::wasm_host::lathe_views::{Node, validate};
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use parking_lot::Mutex;
use settings::SettingsStore;

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        editor::init(cx);
    });
}

fn list_view(revision: u32) -> LatheView {
    validate(vec![
        Node {
            kind: NodeKind::Column,
            children: vec![1],
        },
        Node {
            kind: NodeKind::VirtualList {
                id: "files".into(),
                row_count: 100_000,
                revision,
            },
            children: Vec::new(),
        },
    ])
    .expect("valid view")
}

fn row(index: u32, revision: u32) -> NodeKind {
    NodeKind::ListItem {
        id: format!("row-{index}").into(),
        label: format!("r{revision} file {index}").into(),
        detail: None,
        icon: None,
        tooltip: None,
        selected: false,
        disabled: false,
        indent: 0,
        disclosure: Disclosure::None,
        menu: Vec::new(),
    }
}

#[gpui::test]
async fn test_rows_load_by_page(cx: &mut TestAppContext) {
    init_test(cx);
    let views = cx.new(|_| ExtensionViews::default());
    views.update(cx, |views, cx| {
        views.set_view("ext".into(), "main".into(), list_view(1));
        cx.notify();
    });
    let requests = Arc::new(Mutex::new(Vec::new()));
    let row_source: RowSource = {
        let requests = requests.clone();
        let views = views.clone();
        Arc::new(move |_, _, list_id, start, count, cx| {
            assert_eq!(&*list_id, "files");
            requests.lock().push((start, count));
            let revision = match views
                .read(cx)
                .view("ext", "main")
                .map(|view| view.node(1).kind.clone())
            {
                Some(NodeKind::VirtualList { revision, .. }) => revision,
                _ => 0,
            };
            Task::ready(Ok((start..start + count)
                .map(|index| row(index, revision))
                .collect()))
        })
    };
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let sink: ViewEventSink = {
        let recorded = recorded.clone();
        Arc::new(move |_, _, element_id, event, _, _| {
            recorded.lock().push((element_id.to_string(), event))
        })
    };
    let (host, cx) = cx.add_window_view({
        let views = views.clone();
        move |window, cx| {
            ExtensionViewHost::with_sink("ext".into(), "main".into(), views, sink, window, cx)
                .with_row_source(row_source)
        }
    });
    cx.run_until_parked();
    let redraw = |cx: &mut VisualTestContext| {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    };
    redraw(cx);
    assert_eq!(
        std::mem::take(&mut *requests.lock()),
        vec![(0, ROWS_PER_REQUEST)],
        "only the first page is on screen, out of 100,000 rows"
    );
    let label = |index: usize, host: &Entity<ExtensionViewHost>, cx: &mut VisualTestContext| {
        host.read_with(cx, |host, _| {
            host.virtual_lists["files"]
                .pages
                .get(&0)
                .and_then(|rows| match rows.get(index) {
                    Some(NodeKind::ListItem { label, .. }) => Some(label.to_string()),
                    _ => None,
                })
        })
    };
    assert_eq!(label(3, &host, cx).as_deref(), Some("r1 file 3"));

    let bounds = cx
        .debug_bounds("lathe-view-element-row-2")
        .expect("row 2 is drawn once its page arrives");
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        std::mem::take(&mut *recorded.lock()),
        vec![("row-2".to_string(), ViewEvent::Clicked)],
        "row events use the row's id"
    );

    host.update(cx, |host, cx| {
        host.virtual_lists["files"]
            .scroll
            .scroll_to_item(50_000, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    redraw(cx);
    let page = 50_000 / ROWS_PER_REQUEST;
    assert!(
        requests
            .lock()
            .contains(&(page * ROWS_PER_REQUEST, ROWS_PER_REQUEST)),
        "scrolling far down asks for that page: {:?}",
        requests.lock()
    );
    requests.lock().clear();

    views.update(cx, |views, cx| {
        views.set_view("ext".into(), "main".into(), list_view(2));
        cx.notify();
    });
    redraw(cx);
    assert!(
        !requests.lock().is_empty(),
        "a new revision drops cached rows and asks again"
    );
    let refreshed = host.read_with(cx, |host, _| {
        host.virtual_lists["files"].pages.values().any(|rows| {
            rows.iter().any(
                |row| matches!(row, NodeKind::ListItem { label, .. } if label.starts_with("r2 ")),
            )
        })
    });
    assert!(refreshed);
}

#[gpui::test]
async fn test_failed_page_is_not_retried(cx: &mut TestAppContext) {
    init_test(cx);
    let views = cx.new(|_| ExtensionViews::default());
    views.update(cx, |views, cx| {
        views.set_view("ext".into(), "main".into(), list_view(1));
        cx.notify();
    });
    let calls = Arc::new(Mutex::new(0));
    let row_source: RowSource = {
        let calls = calls.clone();
        Arc::new(move |_, _, _, _, _, _| {
            *calls.lock() += 1;
            Task::ready(Err(anyhow::anyhow!("extension trapped")))
        })
    };
    let sink: ViewEventSink = Arc::new(|_, _, _, _, _, _| {});
    let (_host, cx) = cx.add_window_view({
        let views = views.clone();
        move |window, cx| {
            ExtensionViewHost::with_sink("ext".into(), "main".into(), views, sink, window, cx)
                .with_row_source(row_source)
        }
    });
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    assert_eq!(
        *calls.lock(),
        1,
        "a failing page isn't requested on every frame"
    );
}
