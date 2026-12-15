use super::*;
use gpui::{TestAppContext, VisualTestContext};
use serde_json::json;
use std::path::Path;
use util::path;
use workspace::{AppState, MultiWorkspace, open_paths};

fn init_test(cx: &mut TestAppContext) -> Arc<AppState> {
    cx.update(|cx| {
        cx.set_global(db::AppDatabase::test_new());
        let state = AppState::test(cx);
        crate::init(cx);
        editor::init(cx);
        state
    })
}

fn worktree_roots(window: gpui::AnyWindowHandle, cx: &mut TestAppContext) -> Vec<PathBuf> {
    let multi_workspace = window.downcast::<MultiWorkspace>().unwrap();
    multi_workspace
        .read_with(cx, |multi_workspace, cx| {
            multi_workspace
                .workspace()
                .read(cx)
                .project()
                .read(cx)
                .visible_worktrees(cx)
                .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
                .collect()
        })
        .unwrap()
}

/// Every worktree, including the hidden ones single files open into.
fn all_worktree_roots(window: gpui::AnyWindowHandle, cx: &mut TestAppContext) -> Vec<PathBuf> {
    let multi_workspace = window.downcast::<MultiWorkspace>().unwrap();
    multi_workspace
        .read_with(cx, |multi_workspace, cx| {
            multi_workspace
                .workspace()
                .read(cx)
                .project()
                .read(cx)
                .worktrees(cx)
                .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
                .collect()
        })
        .unwrap()
}

#[gpui::test]
async fn test_recent_file_opens_only_that_file(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    app_state
        .fs
        .as_fake()
        .insert_tree(
            path!("/project"),
            json!({ "src": { "main.rs": "fn main() {}" }, "other.rs": "" }),
        )
        .await;

    cx.update(|cx| {
        open_paths(
            &[PathBuf::from(path!("/project"))],
            app_state.clone(),
            workspace::OpenOptions::default(),
            cx,
        )
    })
    .await
    .unwrap();
    cx.run_until_parked();

    let window = cx.update(|cx| cx.windows()[0]);
    let workspace = window
        .downcast::<MultiWorkspace>()
        .unwrap()
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = &mut VisualTestContext::from_window(window, cx);

    let main_rs = PathBuf::from(path!("/project/src/main.rs"));
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_abs_path(main_rs.clone(), OpenOptions::default(), window, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();

    let recorded = cx
        .update(|_, cx| RecentFilesDb::global(cx))
        .recent_files(app_state.fs.clone())
        .await
        .unwrap();
    assert_eq!(
        recorded,
        vec![main_rs.clone()],
        "activating a file should record it"
    );

    cx.dispatch_action(zed_actions::OpenRecentFile);
    cx.run_until_parked();
    let picker = workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<RecentFiles>(cx)
            .expect("the recent files picker should open")
            .read(cx)
            .picker
            .clone()
    });
    picker.read_with(cx, |picker, _| {
        assert_eq!(picker.delegate.match_count(), 1);
        assert_eq!(picker.delegate.files[0].path, main_rs);
    });

    // This window already has a project, so the file gets a window of its own
    // holding just that file, not the folder it came from.
    picker.update_in(cx, |picker, window, cx| {
        picker.delegate.confirm(false, window, cx)
    });
    cx.run_until_parked();

    let windows = cx.update(|_, cx| cx.windows());
    assert_eq!(windows.len(), 2, "the file should open in a new window");
    assert_eq!(
        all_worktree_roots(windows[1], cx),
        vec![main_rs.clone()],
        "only the file should be opened, without its project folder"
    );
    assert_eq!(
        worktree_roots(window, cx),
        vec![PathBuf::from(path!("/project"))],
        "the original window keeps its project"
    );
}

#[gpui::test]
async fn test_recent_file_from_empty_window_reuses_it(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/project"), json!({ "lib.rs": "" }))
        .await;
    let lib_rs = PathBuf::from(path!("/project/lib.rs"));
    cx.update(|cx| RecentFilesDb::global(cx))
        .record_recent_file(lib_rs.clone())
        .await
        .unwrap();

    // A freshly launched instance: one window with nothing open.
    cx.update(|cx| {
        workspace::open_new(
            workspace::OpenOptions::default(),
            app_state.clone(),
            cx,
            |_, _, _| {},
        )
    })
    .await
    .unwrap();
    cx.run_until_parked();

    let window = cx.update(|cx| cx.windows()[0]);
    let workspace = window
        .downcast::<MultiWorkspace>()
        .unwrap()
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = &mut VisualTestContext::from_window(window, cx);

    workspace.update_in(cx, |workspace, window, cx| {
        RecentFiles::toggle(workspace, window, cx)
    });
    cx.run_until_parked();
    let picker = workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<RecentFiles>(cx)
            .unwrap()
            .read(cx)
            .picker
            .clone()
    });
    picker.update_in(cx, |picker, window, cx| {
        picker.delegate.confirm(false, window, cx)
    });
    cx.run_until_parked();

    assert_eq!(
        cx.update(|_, cx| cx.windows().len()),
        1,
        "the empty window should be reused rather than left behind"
    );
    assert_eq!(
        all_worktree_roots(window, cx),
        vec![lib_rs.clone()],
        "only the file should be opened, without its project folder"
    );
    let active_path = workspace.read_with(cx, |workspace, cx| {
        let project_path = workspace.active_item(cx)?.project_path(cx)?;
        workspace
            .project()
            .read(cx)
            .absolute_path(&project_path, cx)
    });
    assert_eq!(active_path, Some(lib_rs));
}

#[gpui::test]
async fn test_recent_file_secondary_opens_in_current_window(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/project"), json!({ "a.rs": "" }))
        .await;
    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/elsewhere"), json!({ "notes.md": "" }))
        .await;
    cx.update(|cx| RecentFilesDb::global(cx))
        .record_recent_file(PathBuf::from(path!("/elsewhere/notes.md")))
        .await
        .unwrap();

    cx.update(|cx| {
        open_paths(
            &[PathBuf::from(path!("/project"))],
            app_state.clone(),
            workspace::OpenOptions::default(),
            cx,
        )
    })
    .await
    .unwrap();
    cx.run_until_parked();

    let window = cx.update(|cx| cx.windows()[0]);
    let workspace = window
        .downcast::<MultiWorkspace>()
        .unwrap()
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = &mut VisualTestContext::from_window(window, cx);

    workspace.update_in(cx, |workspace, window, cx| {
        RecentFiles::toggle(workspace, window, cx)
    });
    cx.run_until_parked();
    let picker = workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<RecentFiles>(cx)
            .unwrap()
            .read(cx)
            .picker
            .clone()
    });
    picker.update_in(cx, |picker, window, cx| {
        picker.delegate.confirm(true, window, cx)
    });
    cx.run_until_parked();

    assert_eq!(cx.update(|_, cx| cx.windows().len()), 1);
    let active_path = workspace.read_with(cx, |workspace, cx| {
        let project_path = workspace.active_item(cx)?.project_path(cx)?;
        workspace
            .project()
            .read(cx)
            .absolute_path(&project_path, cx)
    });
    assert_eq!(
        active_path.as_deref(),
        Some(Path::new(path!("/elsewhere/notes.md")))
    );
    assert_eq!(
        worktree_roots(window, cx),
        vec![PathBuf::from(path!("/project"))],
        "opening the file here must not add its folder to the project"
    );
}
