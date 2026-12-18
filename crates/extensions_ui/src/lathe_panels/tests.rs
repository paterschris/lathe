use super::*;
use crate::lathe_ui::{ExtensionViews, GlobalExtensionViews};
use extension_host::wasm_host::lathe::{LatheDockSide, LatheSurfaceEvent};
use gpui::{Focusable as _, TestAppContext, VisualTestContext};
use parking_lot::Mutex;
use project::Project;
use workspace::AppState;
use workspace::dock::{Panel as _, PanelDrop, PanelHandle as _, PanelSizeState};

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

fn tab(id: &str) -> PanelRef {
    PanelRef {
        extension_id: "tables".into(),
        panel_id: id.into(),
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
    let panels = extension_panels(workspace, cx)
        .first()
        .and_then(|(_, panel)| panel.read_with(cx, |panel, _| panel.workspace_panels.upgrade()));
    // From the center pane, as the command palette leaves it.
    workspace.update_in(cx, |workspace, window, cx| {
        let center = workspace.active_pane().read(cx).focus_handle(cx);
        window.focus(&center, cx);
        if let Some(panels) = panels {
            toggle_panel(workspace, &panels, &action, window, cx);
        }
    });
    cx.run_until_parked();
}

/// The workspace's extension dock panels, by dock.
fn extension_panels(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<(DockPosition, Entity<ExtensionPanel>)> {
    workspace.read_with(cx, |workspace, cx| {
        [
            workspace.left_dock(),
            workspace.right_dock(),
            workspace.bottom_dock(),
        ]
        .into_iter()
        .flat_map(|dock| {
            let dock = dock.read(cx);
            dock.iter_panels()
                .filter_map(|panel| panel.to_any().downcast::<ExtensionPanel>().ok())
                .map(|panel| (dock.position(), panel))
                .collect::<Vec<_>>()
        })
        .collect()
    })
}

/// The enabled panels (the ones with a dock button), as (dock, tooltip).
fn buttons(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<(DockPosition, String)> {
    let panels = extension_panels(workspace, cx);
    cx.update(|window, cx| {
        let mut buttons = panels
            .iter()
            .filter(|(_, panel)| panel.read(cx).enabled(cx))
            .map(|(position, panel)| {
                let tooltip = panel.read(cx).icon_tooltip(window, cx).unwrap_or_default();
                (*position, tooltip.to_string())
            })
            .collect::<Vec<_>>();
        buttons.sort_by_key(|(position, tooltip)| (format!("{position:?}"), tooltip.clone()));
        buttons
    })
}

fn panel_with(
    workspace: &Entity<Workspace>,
    id: &str,
    cx: &mut VisualTestContext,
) -> Entity<ExtensionPanel> {
    let tab = tab(id);
    extension_panels(workspace, cx)
        .into_iter()
        .map(|(_, panel)| panel)
        .find(|panel| panel.read_with(cx, |panel, _| panel.tabs.contains(&tab)))
        .expect("every known panel has a dock panel")
}

fn right_dock_open(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    workspace.read_with(cx, |workspace, cx| {
        workspace.right_dock().read(cx).is_open()
    })
}

#[test]
fn test_interned_strings_are_reused() {
    let first = intern("Codacy");
    let second = intern(&String::from("Codacy"));
    assert_eq!(first, "Codacy");
    assert!(std::ptr::eq(first, second), "one leak per distinct string");
}

#[test]
fn test_layout_combines_and_separates() {
    let mut layout = PanelLayout::default();
    layout.learn(&[
        panel("a", "A", LatheDockSide::Right),
        panel("b", "B", LatheDockSide::Left),
        panel("c", "C", LatheDockSide::Right),
    ]);
    assert_eq!(
        layout.groups(),
        vec![vec![tab("a")], vec![tab("b")], vec![tab("c")]]
    );
    assert!(layout.priority(&tab("a")) < layout.priority(&tab("c")));

    layout.combine(&[tab("c")], &[tab("a")]);
    assert_eq!(
        layout.groups(),
        vec![vec![tab("b")], vec![tab("c"), tab("a")]]
    );

    layout.combine(&[tab("c"), tab("a")], &[tab("b")]);
    assert_eq!(layout.groups(), vec![vec![tab("c"), tab("a"), tab("b")]]);

    layout.combine(&[tab("b")], &[tab("c")]);
    assert_eq!(
        layout.groups(),
        vec![vec![tab("a"), tab("b"), tab("c")]],
        "moving a tab within its own group puts it last"
    );

    layout.separate(&tab("a"));
    assert_eq!(
        layout.groups(),
        vec![vec![tab("a")], vec![tab("b"), tab("c")]]
    );
    layout.separate(&tab("c"));
    assert_eq!(
        layout.groups(),
        vec![vec![tab("a")], vec![tab("b")], vec![tab("c")]],
        "a group of one is no group"
    );
    assert!(layout.combined.is_empty());
}

#[gpui::test]
async fn test_each_extension_panel_gets_its_own_button(cx: &mut TestAppContext) {
    let (workspace, fake, cx) = open(cx).await;
    assert!(buttons(&workspace, cx).is_empty());

    fake.set(
        vec![
            panel("counter", "Counter", LatheDockSide::Right),
            panel("notes", "Notes", LatheDockSide::Right),
            panel("files", "Files", LatheDockSide::Left),
        ],
        cx,
    );
    assert_eq!(
        buttons(&workspace, cx),
        vec![
            (DockPosition::Left, "Files".to_string()),
            (DockPosition::Right, "Counter".to_string()),
            (DockPosition::Right, "Notes".to_string()),
        ]
    );
    let keys = extension_panels(&workspace, cx)
        .into_iter()
        .map(|(_, panel)| cx.update(|_, cx| panel.panel_key(cx)))
        .collect::<collections::HashSet<_>>();
    assert_eq!(keys.len(), 3, "each panel keeps its own placement and size");

    let counter = panel_with(&workspace, "counter", cx);
    fake.set(vec![panel("notes", "Notes", LatheDockSide::Right)], cx);
    assert_eq!(
        buttons(&workspace, cx),
        vec![(DockPosition::Right, "Notes".to_string())],
        "buttons go away when their extension unloads"
    );
    fake.set(
        vec![
            panel("counter", "Counter", LatheDockSide::Right),
            panel("notes", "Notes", LatheDockSide::Right),
        ],
        cx,
    );
    assert_eq!(
        panel_with(&workspace, "counter", cx),
        counter,
        "a reloaded extension's panel comes back as the same dock panel"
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
        "opening one panel in the dock hides the other"
    );

    // `toggle` moves focus off the panel first, like the palette does, so
    // this checks a showing panel closes even when it isn't focused.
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
}

#[gpui::test]
async fn test_combine_by_dropping_and_drag_a_tab_out(cx: &mut TestAppContext) {
    let (workspace, fake, cx) = open(cx).await;
    fake.set(
        vec![
            panel("counter", "Counter", LatheDockSide::Right),
            panel("files", "Files", LatheDockSide::Left),
        ],
        cx,
    );
    let counter = panel_with(&workspace, "counter", cx);
    let files = panel_with(&workspace, "files", cx);
    let drop = PanelDrop::Panel(files.entity_id());
    assert!(cx.update(|_, cx| counter.accepts_drop(&drop, cx)));
    assert!(
        !cx.update(|_, cx| counter.accepts_drop(&PanelDrop::Panel(counter.entity_id()), cx)),
        "a panel can't be dropped on itself"
    );

    cx.update(|window, cx| counter.handle_drop(drop, window, cx));
    cx.run_until_parked();
    assert_eq!(
        buttons(&workspace, cx),
        vec![(DockPosition::Right, "Counter, Files".to_string())],
        "the dropped panel joins the one it was dropped on"
    );
    assert_eq!(
        extension_panels(&workspace, cx).len(),
        1,
        "the dropped panel's own dock panel is gone"
    );
    assert_eq!(
        counter.read_with(cx, |panel, _| panel.selected.clone()),
        Some(tab("files")),
        "the dropped panel's tab is the one showing"
    );
    assert!(right_dock_open(&workspace, cx));
    assert_eq!(
        fake.take_shown(),
        vec![LatheSurfaceEvent::ViewShown("files".into())]
    );

    // Toggling either tab's panel finds it in the combined panel.
    toggle(&workspace, "counter", cx);
    assert_eq!(
        counter.read_with(cx, |panel, _| panel.selected.clone()),
        Some(tab("counter"))
    );

    cx.update(|window, cx| {
        counter.detach_tab(tab("counter").tab_id(), DockPosition::Bottom, window, cx)
    });
    cx.run_until_parked();
    assert_eq!(
        buttons(&workspace, cx),
        vec![
            (DockPosition::Bottom, "Counter".to_string()),
            (DockPosition::Right, "Files".to_string()),
        ],
        "a tab dragged out gets its own panel where it was dropped, and the rest stay put"
    );
}

#[gpui::test]
async fn test_unknown_panel_is_an_error(cx: &mut TestAppContext) {
    let (workspace, _fake, cx) = open(cx).await;
    toggle(&workspace, "missing", cx);
    assert!(!right_dock_open(&workspace, cx));
}

fn drop_panel(
    target: &Entity<ExtensionPanel>,
    dropped: &Entity<ExtensionPanel>,
    cx: &mut VisualTestContext,
) {
    let drop = PanelDrop::Panel(dropped.entity_id());
    cx.update(|window, cx| target.handle_drop(drop, window, cx));
    cx.run_until_parked();
}

fn dock_of(
    workspace: &Entity<Workspace>,
    panel: &Entity<ExtensionPanel>,
    cx: &mut VisualTestContext,
) -> Option<DockPosition> {
    extension_panels(workspace, cx)
        .into_iter()
        .find(|(_, candidate)| candidate == panel)
        .map(|(position, _)| position)
}

#[gpui::test]
async fn test_group_keeps_its_place_when_its_first_tab_leaves(cx: &mut TestAppContext) {
    let (workspace, fake, cx) = open(cx).await;
    fake.set(
        vec![
            panel("counter", "Counter", LatheDockSide::Right),
            panel("files", "Files", LatheDockSide::Right),
            panel("notes", "Notes", LatheDockSide::Right),
        ],
        cx,
    );
    let counter = panel_with(&workspace, "counter", cx);
    let files = panel_with(&workspace, "files", cx);
    drop_panel(&counter, &files, cx);
    let notes = panel_with(&workspace, "notes", cx);
    drop_panel(&counter, &notes, cx);

    let size = PanelSizeState {
        size: Some(px(420.)),
        flex: None,
    };
    workspace.update_in(cx, |workspace, _, cx| {
        workspace.move_panel_to_position(&counter, DockPosition::Left, cx);
    });
    cx.run_until_parked();
    workspace.update_in(cx, |workspace, _, cx| {
        workspace.left_dock().update(cx, |dock, cx| {
            dock.set_panel_size_state(&counter, size, cx);
        });
    });
    assert_eq!(dock_of(&workspace, &counter, cx), Some(DockPosition::Left));

    // What another window sees when the group is split in this one: only
    // the layout changes under it.
    cx.update(|_, cx| {
        cx.update_global::<PanelLayout, _>(|layout, cx| {
            layout.separate(&tab("counter"));
            layout.save(cx);
        })
    });
    cx.run_until_parked();

    let rest = panel_with(&workspace, "files", cx);
    assert_ne!(rest, counter, "the rest of the group is a panel of its own");
    assert_eq!(
        rest.read_with(cx, |panel, _| panel.tabs.clone()),
        vec![tab("files"), tab("notes")]
    );
    assert_eq!(
        dock_of(&workspace, &rest, cx),
        Some(DockPosition::Left),
        "it stays where the group was, not on the side its extension asked for"
    );
    let kept_size = workspace.read_with(cx, |workspace, cx| {
        workspace
            .left_dock()
            .read(cx)
            .stored_panel_size_state(&rest)
    });
    assert_eq!(kept_size, Some(size), "and keeps the group's size");
}

#[gpui::test]
async fn test_combining_shows_a_loaded_tab(cx: &mut TestAppContext) {
    let (workspace, fake, cx) = open(cx).await;
    fake.set(
        vec![
            panel("counter", "Counter", LatheDockSide::Right),
            panel("files", "Files", LatheDockSide::Right),
            panel("notes", "Notes", LatheDockSide::Left),
        ],
        cx,
    );
    let counter = panel_with(&workspace, "counter", cx);
    let files = panel_with(&workspace, "files", cx);
    drop_panel(&counter, &files, cx);

    // The group's first tab's extension unloads; the group still shows Files.
    fake.set(
        vec![
            panel("files", "Files", LatheDockSide::Right),
            panel("notes", "Notes", LatheDockSide::Left),
        ],
        cx,
    );
    let group = panel_with(&workspace, "files", cx);
    let notes = panel_with(&workspace, "notes", cx);
    drop_panel(&notes, &group, cx);

    assert_eq!(
        notes.read_with(cx, |panel, _| panel.selected.clone()),
        Some(tab("files")),
        "the dropped tab that can show something is the one shown"
    );
}
