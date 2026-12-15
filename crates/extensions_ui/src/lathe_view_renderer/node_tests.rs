use super::menus::{entry_menu, select_menu};
use super::*;
use crate::lathe_ui::SurfaceEventSink;
use extension_host::wasm_host::lathe::LatheSurfaceEvent;
use extension_host::wasm_host::lathe_views::{Node, validate};
use gpui::{TestAppContext, VisualTestContext};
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

fn leaf(kind: NodeKind) -> Node {
    Node {
        kind,
        children: Vec::new(),
    }
}

fn view(markdown: &str, sort: Option<&str>) -> LatheView {
    validate(vec![
        Node {
            kind: NodeKind::Column,
            children: vec![1, 2, 3, 4, 5],
        },
        leaf(NodeKind::ListItem {
            id: "todo".into(),
            label: "A TODO".into(),
            detail: None,
            icon: None,
            tooltip: None,
            selected: false,
            disabled: false,
            indent: 0,
            disclosure: Disclosure::None,
            menu: vec![
                MenuEntry {
                    id: "done".into(),
                    label: "Mark Done".into(),
                },
                MenuEntry {
                    id: "skip".into(),
                    label: "Skip".into(),
                },
            ],
        }),
        leaf(NodeKind::Select {
            id: "sort".into(),
            options: vec![
                SelectOption {
                    value: "name".into(),
                    label: "Name".into(),
                },
                SelectOption {
                    value: "size".into(),
                    label: "Size".into(),
                },
            ],
            selected: sort.map(Into::into),
            placeholder: Some("Sort by".into()),
            disabled: false,
        }),
        leaf(NodeKind::Progress {
            fraction: Some(0.4),
            label: Some("Indexing".into()),
        }),
        leaf(NodeKind::Progress {
            fraction: None,
            label: None,
        }),
        leaf(NodeKind::Markdown(markdown.into())),
    ])
    .expect("valid view")
}

type Recorded = Arc<Mutex<Vec<(String, ViewEvent)>>>;
type Surfaces = Arc<Mutex<Vec<LatheSurfaceEvent>>>;

fn open(
    cx: &mut TestAppContext,
) -> (
    Entity<ExtensionViewHost>,
    Entity<ExtensionViews>,
    Recorded,
    Surfaces,
    &mut VisualTestContext,
) {
    let surfaces = Surfaces::default();
    let surface_sink: SurfaceEventSink = {
        let surfaces = surfaces.clone();
        Arc::new(move |_, event, _| surfaces.lock().push(event))
    };
    let views = cx.new(|_| ExtensionViews::with_surface_sink(surface_sink));
    views.update(cx, |views, cx| {
        views.set_view("ext".into(), "main".into(), view("**Hi**", None));
        cx.notify();
    });
    let recorded = Recorded::default();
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
        }
    });
    cx.run_until_parked();
    (host, views, recorded, surfaces, cx)
}

#[test]
fn test_openable_urls() {
    assert!(is_openable_url("https://lathe-ide.com"));
    assert!(is_openable_url("MAILTO:someone@example.com"));
    assert!(!is_openable_url("file:///etc/passwd"));
    assert!(!is_openable_url("zed://settings"));
    assert!(!is_openable_url("javascript:alert(1)"));
}

/// Picks the last entry of a menu the way the keyboard does.
fn choose_last(menu: &Entity<ContextMenu>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        menu.update(cx, |menu, cx| {
            menu.select_last(window, cx);
            menu.confirm(&menu::Confirm, window, cx);
        })
    });
    cx.run_until_parked();
}

// Opening these menus is the `ui` crate's job, and their focus moves on a
// platform frame callback that test windows don't run, so these build the
// menus the renderer hands to `right_click_menu` and `DropdownMenu`.
#[gpui::test]
async fn test_right_click_menu(cx: &mut TestAppContext) {
    init_test(cx);
    let (host, _views, recorded, _surfaces, cx) = open(cx);
    assert!(
        cx.debug_bounds("lathe-view-element-todo").is_some(),
        "the list item with a menu renders"
    );
    let entries = [
        MenuEntry {
            id: "done".into(),
            label: "Mark Done".into(),
        },
        MenuEntry {
            id: "skip".into(),
            label: "Skip".into(),
        },
    ];
    let menu =
        cx.update(|window, cx| entry_menu(host.downgrade(), "todo".into(), &entries, window, cx));
    choose_last(&menu, cx);
    assert_eq!(
        std::mem::take(&mut *recorded.lock()),
        vec![("todo".to_string(), ViewEvent::MenuChosen("skip".into()))]
    );
}

#[gpui::test]
async fn test_select(cx: &mut TestAppContext) {
    init_test(cx);
    let (host, _views, recorded, _surfaces, cx) = open(cx);
    assert!(cx.debug_bounds("lathe-view-element-sort").is_some());
    let options = [
        SelectOption {
            value: "name".into(),
            label: "Name".into(),
        },
        SelectOption {
            value: "size".into(),
            label: "Size".into(),
        },
    ];
    let menu = cx.update(|window, cx| {
        select_menu(
            host.downgrade(),
            "sort".into(),
            &options,
            Some("name"),
            window,
            cx,
        )
    });
    choose_last(&menu, cx);
    assert_eq!(
        std::mem::take(&mut *recorded.lock()),
        vec![("sort".to_string(), ViewEvent::Selected("size".into()))]
    );
}

#[gpui::test]
async fn test_markdown_follows_updates(cx: &mut TestAppContext) {
    init_test(cx);
    let (host, views, _recorded, _surfaces, cx) = open(cx);
    let sources = |host: &Entity<ExtensionViewHost>, cx: &mut VisualTestContext| {
        host.read_with(cx, |host, cx| {
            host.markdown
                .values()
                .map(|markdown| markdown.read(cx).source().to_string())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(sources(&host, cx), vec!["**Hi**".to_string()]);
    views.update(cx, |views, cx| {
        views.set_view("ext".into(), "main".into(), view("_Bye_", Some("name")));
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(sources(&host, cx), vec!["_Bye_".to_string()]);
}

#[gpui::test]
async fn test_shown_while_a_host_exists(cx: &mut TestAppContext) {
    init_test(cx);
    let (_host, views, _recorded, surfaces, cx) = open(cx);
    assert_eq!(
        std::mem::take(&mut *surfaces.lock()),
        vec![LatheSurfaceEvent::ViewShown("main".into())]
    );
    let sink: ViewEventSink = Arc::new(|_, _, _, _, _, _| {});
    let new_host = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            let views = views.clone();
            let sink = sink.clone();
            cx.new(|cx| {
                ExtensionViewHost::with_sink("ext".into(), "other".into(), views, sink, window, cx)
            })
        })
    };
    let first = new_host(cx);
    let second = new_host(cx);
    cx.run_until_parked();
    drop(first);
    cx.update(|_, _| {});
    cx.run_until_parked();
    assert_eq!(
        std::mem::take(&mut *surfaces.lock()),
        vec![LatheSurfaceEvent::ViewShown("other".into())],
        "shown once for two hosts, and still shown while one remains"
    );
    drop(second);
    // Released entities are only cleaned up when effects next flush.
    cx.update(|_, _| {});
    cx.run_until_parked();
    assert_eq!(
        std::mem::take(&mut *surfaces.lock()),
        vec![LatheSurfaceEvent::ViewHidden("other".into())]
    );
}
