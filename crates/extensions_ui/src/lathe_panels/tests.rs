use super::*;
use crate::lathe_ui::ExtensionViews;
use extension_host::wasm_host::lathe::LatheSurfaceEvent;
use gpui::{TestAppContext, VisualTestContext};
use parking_lot::Mutex;
use project::Project;
use workspace::AppState;

type Shown = Arc<Mutex<Vec<LatheSurfaceEvent>>>;

struct Fake {
    panels: Arc<Mutex<Vec<AvailablePanel>>>,
    notifier: Entity<()>,
    shown: Shown,
}

impl Fake {
    fn set(&self, panels: Vec<AvailablePanel>, cx: &mut VisualTestContext) {
        *self.panels.lock() = panels;
        self.notifier.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
    }

    fn take_shown(&self) -> Vec<LatheSurfaceEvent> {
        std::mem::take(&mut *self.shown.lock())
    }
}

fn panel(id: &str, title: &str, dock: LatheDockSide) -> AvailablePanel {
    AvailablePanel {
        extension_id: "tables".into(),
        extension_name: "Tables".into(),
        panel: LathePanel {
            id: id.into(),
            title: title.into(),
            icon: Some("list_tree".into()),
            dock,
        },
    }
}

async fn open(cx: &mut TestAppContext) -> (Entity<Workspace>, Fake, &mut VisualTestContext) {
    let shown = Shown::default();
    let fake = cx.update(|cx| {
        let app_state = AppState::test(cx);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        editor::init(cx);
        let views = cx.new(|_| {
            ExtensionViews::with_surface_sink({
                let shown = shown.clone();
                Arc::new(move |_, event, _| shown.lock().push(event))
            })
        });
        cx.set_global(GlobalExtensionViews(views));
        let fake = Fake {
            panels: Arc::default(),
            notifier: cx.new(|_| ()),
            shown,
        };
        let panels = fake.panels.clone();
        let notifier = fake.notifier.clone();
        cx.set_global(PanelBackend {
            panels: Arc::new(move |_| panels.lock().clone()),
            observe: Arc::new(move |callback, cx| {
                Some(cx.observe(&notifier, move |_, cx| callback(cx)))
            }),
        });
        register(cx);
        (app_state, fake)
    });
    let (app_state, fake) = fake;
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let (workspace, cx) = cx
        .add_window_view(|window, cx| Workspace::new(None, project, app_state.clone(), window, cx));
    cx.run_until_parked();
    (workspace, fake, cx)
}

fn toggle(workspace: &Entity<Workspace>, id: &str, cx: &mut VisualTestContext) {
    let action = TogglePanel {
        extension_id: "tables".into(),
        panel: id.into(),
    };
    workspace.update_in(cx, |workspace, window, cx| {
        toggle_panel(workspace, &action, window, cx)
    });
    cx.run_until_parked();
}

fn right(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<ExtensionPanels<RightSide>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .panel::<ExtensionPanels<RightSide>>(cx)
            .expect("the right container is added to every workspace")
    })
}

fn icon_and_enabled(
    container: &Entity<ExtensionPanels<RightSide>>,
    cx: &mut VisualTestContext,
) -> (Option<IconName>, bool) {
    cx.update(|window, cx| {
        let container = container.read(cx);
        (container.icon(window, cx), container.enabled(cx))
    })
}

fn tooltip(
    container: &Entity<ExtensionPanels<RightSide>>,
    cx: &mut VisualTestContext,
) -> Option<&'static str> {
    cx.update(|window, cx| container.read(cx).icon_tooltip(window, cx))
}

#[test]
fn test_interned_tooltips_are_reused() {
    let first = interned_tooltip("Codacy");
    let second = interned_tooltip(&String::from("Codacy"));
    assert_eq!(first, "Codacy");
    assert!(std::ptr::eq(first, second), "one leak per distinct title");
}

fn right_dock_open(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    workspace.read_with(cx, |workspace, cx| {
        workspace.right_dock().read(cx).is_open()
    })
}

#[gpui::test]
async fn test_containers_appear_with_panels(cx: &mut TestAppContext) {
    let (workspace, fake, cx) = open(cx).await;
    let container = right(&workspace, cx);
    assert_eq!(
        icon_and_enabled(&container, cx),
        (None, false),
        "no button while no extension has a panel on this side"
    );

    fake.set(vec![panel("counter", "Counter", LatheDockSide::Right)], cx);
    assert_eq!(
        icon_and_enabled(&container, cx),
        (Some(IconName::ListTree), true)
    );
    assert_eq!(
        tooltip(&container, cx),
        Some("Counter"),
        "a side with one extension panel is named for it"
    );
    fake.set(
        vec![
            panel("counter", "Counter", LatheDockSide::Right),
            panel("notes", "Notes", LatheDockSide::Right),
        ],
        cx,
    );
    assert_eq!(tooltip(&container, cx), Some("Extension Panels"));
    fake.set(vec![panel("counter", "Counter", LatheDockSide::Right)], cx);
    workspace.read_with(cx, |workspace, cx| {
        let left = workspace.panel::<ExtensionPanels<LeftSide>>(cx).unwrap();
        assert!(
            left.read(cx).panels.is_empty(),
            "a right panel stays on the right"
        );
    });

    fake.set(Vec::new(), cx);
    assert_eq!(
        icon_and_enabled(&container, cx),
        (None, false),
        "the button goes away when the extension unloads"
    );
}

#[gpui::test]
async fn test_toggle_select_and_close(cx: &mut TestAppContext) {
    let (workspace, fake, cx) = open(cx).await;
    fake.set(
        vec![
            panel("counter", "Counter", LatheDockSide::Right),
            panel("files", "Files", LatheDockSide::Right),
        ],
        cx,
    );
    assert!(
        fake.take_shown().is_empty(),
        "nothing is shown until opened"
    );

    toggle(&workspace, "files", cx);
    assert!(right_dock_open(&workspace, cx));
    let container = right(&workspace, cx);
    assert_eq!(
        container.read_with(cx, |container, _| container.selected.clone()),
        Some(("tables".into(), "files".into()))
    );
    assert_eq!(
        fake.take_shown(),
        vec![LatheSurfaceEvent::ViewShown("files".into())]
    );

    toggle(&workspace, "counter", cx);
    let mut events = fake.take_shown();
    events.sort_by_key(|event| format!("{event:?}"));
    assert_eq!(
        events,
        vec![
            LatheSurfaceEvent::ViewHidden("files".into()),
            LatheSurfaceEvent::ViewShown("counter".into()),
        ],
        "switching tabs hides one view and shows the other"
    );

    // What running the toggle from the palette looks like: focus has
    // moved away from the panel, which is still showing.
    workspace.update_in(cx, |workspace, window, cx| {
        let center = workspace.active_pane().read(cx).focus_handle(cx);
        window.focus(&center, cx);
    });
    cx.run_until_parked();
    toggle(&workspace, "counter", cx);
    assert!(
        !right_dock_open(&workspace, cx),
        "toggling a showing panel closes it, focused or not"
    );
    assert_eq!(
        fake.take_shown(),
        vec![LatheSurfaceEvent::ViewHidden("counter".into())],
        "closing the dock hides the view"
    );

    toggle(&workspace, "counter", cx);
    assert_eq!(
        fake.take_shown(),
        vec![LatheSurfaceEvent::ViewShown("counter".into())]
    );
    fake.set(vec![panel("files", "Files", LatheDockSide::Right)], cx);
    let mut events = fake.take_shown();
    events.sort_by_key(|event| format!("{event:?}"));
    assert_eq!(
        events,
        vec![
            LatheSurfaceEvent::ViewHidden("counter".into()),
            LatheSurfaceEvent::ViewShown("files".into()),
        ],
        "when the selected panel goes away, the next one is selected"
    );
}

#[gpui::test]
async fn test_unknown_panel_is_an_error(cx: &mut TestAppContext) {
    let (workspace, _fake, cx) = open(cx).await;
    toggle(&workspace, "missing", cx);
    assert!(!right_dock_open(&workspace, cx));
}
