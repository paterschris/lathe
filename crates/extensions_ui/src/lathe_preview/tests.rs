use std::path::PathBuf;

use workspace::ItemId;

use super::*;
use crate::lathe_ui::ExtensionViews;
use gpui::{TestAppContext, VisualTestContext};
use parking_lot::Mutex;
use project::Project;
use serde_json::json;
use std::sync::atomic::AtomicBool;
use util::path;
use util::rel_path::rel_path;
use workspace::{AppState, SaveIntent};

/// Events the fake extension received, with the text `active_buffer()`
/// would have returned.
type Received = Arc<Mutex<Vec<(LatheSurfaceEvent, Option<String>)>>>;

/// Whether the fake extension is loaded, which copy of it is, and an entity
/// to notify when that changes (the way the extension store notifies).
#[derive(Clone)]
struct Availability {
    loaded: Arc<AtomicBool>,
    instance: Arc<Mutex<InterruptHandle>>,
    notifier: Entity<()>,
}

impl Availability {
    fn set_loaded(&self, cx: &mut VisualTestContext) {
        self.loaded.store(true, Ordering::SeqCst);
        self.notify(cx);
    }

    /// What rebuilding the extension does: a new copy replaces the old one.
    fn reload(&self, cx: &mut VisualTestContext) {
        *self.instance.lock() = InterruptHandle::default();
        self.notify(cx);
    }

    fn notify(&self, cx: &mut VisualTestContext) {
        self.notifier.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
    }
}

fn init_test(fail_opens: Arc<AtomicBool>, cx: &mut TestAppContext) -> (Arc<AppState>, Received) {
    let (app_state, received, _) = init_test_with(fail_opens, true, cx);
    (app_state, received)
}

fn init_test_with(
    fail_opens: Arc<AtomicBool>,
    loaded: bool,
    cx: &mut TestAppContext,
) -> (Arc<AppState>, Received, Availability) {
    let received = Received::default();
    let availability = cx.update(|cx| Availability {
        loaded: Arc::new(AtomicBool::new(loaded)),
        instance: Arc::default(),
        notifier: cx.new(|_| ()),
    });
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        editor::init(cx);
        let views = cx.new(|_| ExtensionViews::default());
        cx.set_global(GlobalExtensionViews(views));
        let loaded = availability.loaded.clone();
        let instance = availability.instance.clone();
        let notifier = availability.notifier.clone();
        cx.set_global(PreviewBackend {
            previews: Arc::new(move |_| {
                if !loaded.load(Ordering::SeqCst) {
                    return Vec::new();
                }
                vec![AvailablePreview {
                    extension_id: "tables".into(),
                    extension_name: "Tables".into(),
                    preview: LathePreview {
                        id: "csv".into(),
                        title: "CSV Preview".into(),
                        file_suffixes: Arc::from([Arc::<str>::from(".csv")]),
                    },
                    instance: Some(instance.lock().clone()),
                }]
            }),
            send: Arc::new({
                let received = received.clone();
                move |extension_id, event, buffer, cx| {
                    assert_eq!(&*extension_id, "tables");
                    let received = received.clone();
                    let fail = matches!(event, LatheSurfaceEvent::PreviewOpened { .. })
                        && fail_opens.load(Ordering::SeqCst);
                    cx.spawn(async move |cx| {
                        let text = match buffer {
                            Some(buffer) => buffer.snapshot(cx)?.map(|snapshot| snapshot.text),
                            None => None,
                        };
                        received.lock().push((event, text));
                        if fail {
                            anyhow::bail!("the extension trapped");
                        }
                        Ok(())
                    })
                }
            }),
            observe: Arc::new(move |callback, cx| {
                Some(cx.observe(&notifier, move |_, cx| callback(cx)))
            }),
            edited_by_extensions: ExtensionEditedBuffers::default(),
        });
        register(cx);
        app_state
    });
    (app_state, received, availability)
}

async fn open_workspace<'a>(
    app_state: &Arc<AppState>,
    cx: &'a mut TestAppContext,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    app_state
        .fs
        .as_fake()
        .insert_tree(
            path!("/root"),
            json!({ "data.csv": "a,b\n1,2\n3,4\n", "notes.json": "{}" }),
        )
        .await;
    let project = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
    cx.add_window_view(|window, cx| Workspace::new(None, project, app_state.clone(), window, cx))
}

async fn open_file(workspace: &Entity<Workspace>, name: &str, cx: &mut VisualTestContext) {
    let worktree_id = workspace.read_with(cx, |workspace, cx| {
        workspace
            .project()
            .read(cx)
            .worktrees(cx)
            .next()
            .map(|worktree| worktree.read(cx).id())
            .expect("a worktree")
    });
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_path((worktree_id, rel_path(name)), None, true, window, cx)
        })
        .await
        .expect("opening the file");
    cx.run_until_parked();
}

fn previews(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<Entity<ExtensionPreview>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .panes()
            .iter()
            .flat_map(|pane| {
                pane.read(cx)
                    .items_of_type::<ExtensionPreview>()
                    .collect::<Vec<_>>()
            })
            .collect()
    })
}

/// Runs the `extension::OpenPreview` handler the way the workspace does.
fn open(workspace: &Entity<Workspace>, action: OpenPreview, cx: &mut VisualTestContext) {
    workspace.update_in(cx, |workspace, window, cx| {
        open_preview(workspace, &action, window, cx)
    });
    cx.run_until_parked();
}

fn open_preview_action() -> OpenPreview {
    OpenPreview {
        extension_id: "tables".into(),
        preview: "csv".into(),
    }
}

#[gpui::test]
async fn test_open_and_close_preview(cx: &mut TestAppContext) {
    let (app_state, received) = init_test(Arc::default(), cx);
    let (workspace, cx) = open_workspace(&app_state, cx).await;
    open_file(&workspace, "data.csv", cx).await;

    let editor = workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_item_as::<Editor>(cx)
            .expect("the csv editor")
    });
    open(&workspace, open_preview_action(), cx);

    let opened = previews(&workspace, cx);
    assert_eq!(opened.len(), 1);
    let (title, ready) = opened[0].read_with(cx, |preview, cx| {
        (
            preview.tab_content_text(0, cx),
            matches!(preview.state, PreviewState::Ready(_)),
        )
    });
    let view_id = match received.lock().first() {
        Some((LatheSurfaceEvent::PreviewOpened { view_id, .. }, _)) => view_id.clone(),
        other => panic!("expected preview-opened first, got {other:?}"),
    };
    assert_eq!(title.as_ref(), "CSV Preview: data.csv");
    assert!(
        ready,
        "the view host is created once the extension answered"
    );
    assert_eq!(
        std::mem::take(&mut *received.lock()),
        vec![(
            LatheSurfaceEvent::PreviewOpened {
                preview_id: "csv".into(),
                view_id: view_id.clone(),
                path: Some("data.csv".into()),
                abs_path: Some(path!("/root/data.csv").into()),
            },
            Some("a,b\n1,2\n3,4\n".to_string()),
        )],
        "the extension can read the previewed file"
    );
    assert_eq!(
        workspace.read_with(cx, |workspace, _| workspace.panes().len()),
        2,
        "the preview opens beside the editor"
    );
    let editor_focused =
        cx.update(|window, cx| editor.focus_handle(cx).contains_focused(window, cx));
    assert!(editor_focused, "focus stays in the editor");

    open(&workspace, open_preview_action(), cx);
    assert_eq!(
        previews(&workspace, cx).len(),
        1,
        "opening it again reuses the tab"
    );
    assert!(received.lock().is_empty());

    let preview_pane = workspace.read_with(cx, |workspace, cx| {
        workspace
            .panes()
            .iter()
            .find(|pane| {
                pane.read(cx)
                    .items_of_type::<ExtensionPreview>()
                    .next()
                    .is_some()
            })
            .cloned()
            .expect("the preview's pane")
    });
    let preview_id = opened[0].entity_id();
    drop(opened);
    preview_pane
        .update_in(cx, |pane, window, cx| {
            pane.close_item_by_id(preview_id, SaveIntent::Skip, window, cx)
        })
        .await
        .unwrap();
    // The workspace holds items it's about to serialize until its
    // throttle fires; the preview is released after that.
    cx.executor()
        .advance_clock(workspace::SERIALIZATION_THROTTLE_TIME * 2);
    cx.run_until_parked();
    assert!(previews(&workspace, cx).is_empty());
    assert_eq!(
        std::mem::take(&mut *received.lock()),
        vec![(LatheSurfaceEvent::PreviewClosed(view_id), None)]
    );
}

#[gpui::test]
async fn test_preview_needs_a_matching_file(cx: &mut TestAppContext) {
    let (app_state, received) = init_test(Arc::default(), cx);
    let (workspace, cx) = open_workspace(&app_state, cx).await;
    open_file(&workspace, "notes.json", cx).await;

    open(&workspace, open_preview_action(), cx);
    assert!(previews(&workspace, cx).is_empty());
    assert!(received.lock().is_empty(), "the extension isn't asked");

    open(
        &workspace,
        OpenPreview {
            extension_id: "tables".into(),
            preview: "missing".into(),
        },
        cx,
    );
    assert!(previews(&workspace, cx).is_empty());
}

#[gpui::test]
async fn test_failed_open_shows_the_error(cx: &mut TestAppContext) {
    let (app_state, _received) = init_test(Arc::new(AtomicBool::new(true)), cx);
    let (workspace, cx) = open_workspace(&app_state, cx).await;
    open_file(&workspace, "data.csv", cx).await;

    open(&workspace, open_preview_action(), cx);
    let opened = previews(&workspace, cx);
    assert_eq!(opened.len(), 1);
    let error = opened[0].read_with(cx, |preview, _| match &preview.state {
        PreviewState::Failed(error) => error.to_string(),
        _ => String::new(),
    });
    assert!(error.contains("the extension trapped"), "{error:?}");
}

fn buffer_of(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<Buffer> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_item_as::<Editor>(cx)
            .and_then(|editor| editor.read(cx).buffer().read(cx).as_singleton())
            .expect("the file's buffer")
    })
}

#[gpui::test]
async fn test_changes_reach_the_extension(cx: &mut TestAppContext) {
    let (app_state, received) = init_test(Arc::default(), cx);
    let (workspace, cx) = open_workspace(&app_state, cx).await;
    open_file(&workspace, "data.csv", cx).await;
    let buffer = buffer_of(&workspace, cx);
    open(&workspace, open_preview_action(), cx);
    let view_id = match received.lock().first() {
        Some((LatheSurfaceEvent::PreviewOpened { view_id, .. }, _)) => view_id.clone(),
        other => panic!("expected preview-opened, got {other:?}"),
    };
    received.lock().clear();

    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "x")], None, cx));
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "y")], None, cx));
    cx.run_until_parked();
    assert!(received.lock().is_empty(), "nothing until typing pauses");
    cx.executor().advance_clock(CHANGE_DEBOUNCE);
    cx.run_until_parked();
    assert_eq!(
        std::mem::take(&mut *received.lock()),
        vec![(
            LatheSurfaceEvent::PreviewChanged(view_id),
            Some("yxa,b\n1,2\n3,4\n".to_string())
        )],
        "one event after the pause, with the new text readable"
    );

    // An edit the extension made itself doesn't come back as a change.
    let backend = cx.update(|_, cx| cx.global::<PreviewBackend>().clone());
    let delegate = ExtensionBufferDelegate::new(buffer.downgrade(), backend.edited_by_extensions);
    let mut async_cx = cx.to_async();
    let snapshot = delegate.snapshot(&mut async_cx).unwrap().unwrap();
    delegate
        .edit(snapshot.version, vec![(0..0, "!".into())], &mut async_cx)
        .unwrap();
    cx.executor().advance_clock(CHANGE_DEBOUNCE);
    cx.run_until_parked();
    assert!(received.lock().is_empty(), "{:?}", received.lock());
}

#[gpui::test]
async fn test_waits_for_the_extension(cx: &mut TestAppContext) {
    let (app_state, received, availability) = init_test_with(Arc::default(), false, cx);
    let (workspace, cx) = open_workspace(&app_state, cx).await;
    open_file(&workspace, "data.csv", cx).await;
    let buffer = buffer_of(&workspace, cx);
    let backend = cx.update(|_, cx| cx.global::<PreviewBackend>().clone());

    // What restoring at startup does: create the tab before the
    // extension has loaded.
    let preview = cx.update(|window, cx| {
        cx.new(|cx| {
            ExtensionPreview::new(
                "tables".into(),
                "csv".into(),
                "CSV Preview: data.csv".into(),
                buffer.clone(),
                backend,
                window,
                cx,
            )
        })
    });
    cx.run_until_parked();
    assert!(preview.read_with(cx, |preview, _| matches!(
        preview.state,
        PreviewState::Waiting
    )));
    assert!(received.lock().is_empty());

    availability.set_loaded(cx);
    assert!(
        preview.read_with(cx, |preview, _| matches!(
            preview.state,
            PreviewState::Ready(_)
        )),
        "it opens once the extension loads"
    );
    assert!(matches!(
        received.lock().first(),
        Some((LatheSurfaceEvent::PreviewOpened { .. }, Some(_)))
    ));
}

#[gpui::test]
async fn test_save_and_restore(cx: &mut TestAppContext) {
    let (app_state, _received) = init_test(Arc::default(), cx);
    let (workspace, cx) = open_workspace(&app_state, cx).await;
    let db = cx.update(|_, cx| workspace::WorkspaceDb::global(cx));
    let workspace_id = db.next_id().await.unwrap();
    let preview_db = cx.update(|_, cx| persistence::LathePreviewDb::global(cx));
    let item_id: ItemId = 42;
    preview_db
        .save_preview(
            item_id,
            workspace_id,
            PathBuf::from(path!("/root/data.csv")),
            "tables".into(),
            "csv".into(),
            "CSV Preview: data.csv".into(),
        )
        .await
        .unwrap();

    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
    let restored = cx
        .update(|window, cx| {
            ExtensionPreview::deserialize(
                project.clone(),
                workspace.downgrade(),
                workspace_id,
                item_id,
                window,
                cx,
            )
        })
        .await
        .expect("restoring the preview");
    cx.run_until_parked();
    restored.read_with(cx, |preview, cx| {
        assert_eq!(
            preview.tab_content_text(0, cx).as_ref(),
            "CSV Preview: data.csv"
        );
        assert_eq!(preview.buffer.read(cx).text(), "a,b\n1,2\n3,4\n");
        assert!(matches!(preview.state, PreviewState::Ready(_)));
    });

    let missing = cx
        .update(|window, cx| {
            ExtensionPreview::deserialize(
                project,
                workspace.downgrade(),
                workspace_id,
                7,
                window,
                cx,
            )
        })
        .await;
    assert!(missing.is_err(), "nothing saved under that item id");
}

#[gpui::test]
async fn test_toolbar_matches_by_file_name(cx: &mut TestAppContext) {
    let (app_state, _received) = init_test(Arc::default(), cx);
    let (workspace, cx) = open_workspace(&app_state, cx).await;
    let matching = |workspace: &Entity<Workspace>, cx: &mut VisualTestContext| {
        workspace.read_with(cx, |workspace, cx| {
            let editor = workspace.active_item_as::<Editor>(cx).expect("an editor");
            matching_previews(&editor, cx)
                .into_iter()
                .map(|available| available.label().to_string())
                .collect::<Vec<_>>()
        })
    };
    open_file(&workspace, "data.csv", cx).await;
    assert_eq!(
        matching(&workspace, cx),
        vec!["Tables: CSV Preview".to_string()]
    );
    open_file(&workspace, "notes.json", cx).await;
    assert!(matching(&workspace, cx).is_empty());
}

#[gpui::test]
async fn test_rebuilding_the_extension_redraws_open_previews(cx: &mut TestAppContext) {
    let (app_state, received, availability) = init_test_with(Arc::default(), true, cx);
    let (workspace, cx) = open_workspace(&app_state, cx).await;
    open_file(&workspace, "data.csv", cx).await;
    open(&workspace, open_preview_action(), cx);
    let preview = previews(&workspace, cx)
        .into_iter()
        .next()
        .expect("the preview");
    let view_id = match received.lock().first() {
        Some((LatheSurfaceEvent::PreviewOpened { view_id, .. }, _)) => view_id.clone(),
        other => panic!("expected preview-opened, got {other:?}"),
    };
    received.lock().clear();
    let host = |preview: &Entity<ExtensionPreview>, cx: &mut VisualTestContext| {
        preview.read_with(cx, |preview, _| match &preview.state {
            PreviewState::Ready(host) => Some(host.entity_id()),
            _ => None,
        })
    };
    let first_host = host(&preview, cx).expect("ready");

    availability.notify(cx);
    assert!(
        received.lock().is_empty(),
        "a store change that leaves the extension loaded asks for nothing"
    );

    availability.reload(cx);
    assert_eq!(
        std::mem::take(&mut *received.lock()),
        vec![(
            LatheSurfaceEvent::PreviewOpened {
                preview_id: "csv".into(),
                view_id,
                path: Some("data.csv".into()),
                abs_path: Some(path!("/root/data.csv").into()),
            },
            Some("a,b\n1,2\n3,4\n".to_string()),
        )],
        "the rebuilt extension hears about the open preview, under the same view id"
    );
    assert_eq!(
        host(&preview, cx),
        Some(first_host),
        "the old drawing stays up until the new copy replaces it"
    );

    availability.notify(cx);
    assert!(received.lock().is_empty(), "once per reload");
}

#[gpui::test]
async fn test_rebuilding_retries_a_failed_preview(cx: &mut TestAppContext) {
    let fail_opens = Arc::new(AtomicBool::new(true));
    let (app_state, received, availability) = init_test_with(fail_opens.clone(), true, cx);
    let (workspace, cx) = open_workspace(&app_state, cx).await;
    open_file(&workspace, "data.csv", cx).await;
    open(&workspace, open_preview_action(), cx);
    let preview = previews(&workspace, cx)
        .into_iter()
        .next()
        .expect("the preview");
    assert!(preview.read_with(cx, |preview, _| matches!(
        preview.state,
        PreviewState::Failed(_)
    )));

    fail_opens.store(false, Ordering::SeqCst);
    received.lock().clear();
    availability.reload(cx);
    assert!(
        preview.read_with(cx, |preview, _| matches!(
            preview.state,
            PreviewState::Ready(_)
        )),
        "a fixed and rebuilt extension gets another chance"
    );
    assert!(matches!(
        received.lock().first(),
        Some((LatheSurfaceEvent::PreviewOpened { .. }, _))
    ));
}
