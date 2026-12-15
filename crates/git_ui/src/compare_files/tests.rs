use super::*;
use gpui::{BorrowAppContext, ClipboardItem, TestAppContext, VisualTestContext};
use project::FakeFs;
use serde_json::json;
use settings::{DiffViewStyle, SettingsStore};
use util::path;
use workspace::{Item as _, MultiWorkspace};

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.editor.diff_view_style = Some(DiffViewStyle::Unified);
            });
        });
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
    });
}

async fn open_workspace_with_file<'a>(
    file_path: &str,
    cx: &'a mut TestAppContext,
) -> (
    Entity<Workspace>,
    Entity<Project>,
    Entity<Editor>,
    &'a mut VisualTestContext,
) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/root"),
        json!({
            "a.txt": "one\ntwo\nthree\n",
            "b.txt": "one\n2\nthree\n",
            "nested": { "c.txt": "c\n" },
        }),
    )
    .await;
    let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());
    let buffer = project
        .update(cx, |project, cx| project.open_local_buffer(file_path, cx))
        .await
        .unwrap();
    let editor = workspace.update_in(cx, |workspace, window, cx| {
        let editor =
            cx.new(|cx| Editor::for_buffer(buffer, Some(workspace.project().clone()), window, cx));
        workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
        editor
    });
    cx.run_until_parked();
    (workspace, project, editor, cx)
}

fn active_item_of<T: 'static>(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<T>
where
    T: workspace::Item,
{
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_item(cx)
            .and_then(|item| item.downcast::<T>())
            .expect("the active item should be the expected type")
    })
}

#[gpui::test]
async fn test_compare_active_file_with_picked_file(cx: &mut TestAppContext) {
    let (workspace, _project, _editor, cx) =
        open_workspace_with_file(path!("/root/a.txt"), cx).await;

    workspace.update_in(cx, |workspace, window, cx| {
        compare_active_file_with(workspace, &CompareActiveFileWith, window, cx);
    });
    let picker = workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<CompareFilePicker>(cx)
            .expect("the compare picker should be open")
            .read(cx)
            .picker
            .clone()
    });

    picker
        .update_in(cx, |picker, window, cx| {
            picker.delegate.update_matches("txt".into(), window, cx)
        })
        .await;
    cx.run_until_parked();
    let matched_paths = picker.read_with(cx, |picker, _| {
        picker
            .delegate
            .matches
            .iter()
            .map(|path_match| path_match.path.as_unix_str().to_string())
            .collect::<Vec<_>>()
    });
    assert!(matched_paths.contains(&"b.txt".to_string()));
    assert!(matched_paths.contains(&"nested/c.txt".to_string()));
    assert!(
        !matched_paths.contains(&"a.txt".to_string()),
        "the active file shouldn't be offered as its own comparison"
    );

    picker
        .update_in(cx, |picker, window, cx| {
            picker.delegate.update_matches("b.txt".into(), window, cx)
        })
        .await;
    cx.run_until_parked();
    picker.update_in(cx, |picker, window, cx| {
        picker.delegate.selected_index = 0;
        picker.delegate.confirm(false, window, cx);
    });
    cx.run_until_parked();

    let diff_view = active_item_of::<FileDiffView>(&workspace, cx);
    diff_view.read_with(cx, |diff_view, cx| {
        assert_eq!(diff_view.tab_content_text(0, cx), "b.txt ↔ a.txt");
    });
    workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.active_modal::<CompareFilePicker>(cx).is_none());
    });
}

#[gpui::test]
async fn test_compare_active_file_with_saved_follows_saves(cx: &mut TestAppContext) {
    let (workspace, project, editor, cx) = open_workspace_with_file(path!("/root/a.txt"), cx).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("one\nTWO\nthree\n", window, cx);
    });

    workspace.update_in(cx, |workspace, window, cx| {
        compare_active_file_with_saved(workspace, &CompareActiveFileWithSaved, window, cx);
    });
    cx.run_until_parked();

    let diff_view = active_item_of::<FileDiffView>(&workspace, cx);
    diff_view.read_with(cx, |diff_view, cx| {
        assert_eq!(diff_view.tab_content_text(0, cx), "a.txt (saved) ↔ a.txt");
        assert_eq!(diff_view.old_buffer().read(cx).text(), "one\ntwo\nthree\n");
        assert_eq!(diff_view.new_buffer().read(cx).text(), "one\nTWO\nthree\n");
    });

    let buffer = diff_view.read_with(cx, |diff_view, _| diff_view.new_buffer().clone());
    project
        .update(cx, |project, cx| project.save_buffer(buffer, cx))
        .await
        .unwrap();
    cx.run_until_parked();
    diff_view.read_with(cx, |diff_view, cx| {
        assert_eq!(
            diff_view.old_buffer().read(cx).text(),
            "one\nTWO\nthree\n",
            "saving should make the current contents the new saved copy"
        );
    });
}

#[gpui::test]
async fn test_compare_active_file_with_clipboard_ignores_selection(cx: &mut TestAppContext) {
    let (workspace, _project, editor, cx) =
        open_workspace_with_file(path!("/root/a.txt"), cx).await;
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([Point::new(1, 0)..Point::new(1, 3)]);
        });
    });
    cx.write_to_clipboard(ClipboardItem::new_string("one\n2\nthree\n".into()));

    workspace.update_in(cx, |workspace, window, cx| {
        compare_active_file_with_clipboard(workspace, &CompareActiveFileWithClipboard, window, cx);
    });
    cx.run_until_parked();

    let diff_view = active_item_of::<TextDiffView>(&workspace, cx);
    diff_view.read_with(cx, |diff_view, cx| {
        assert_eq!(diff_view.tab_content_text(0, cx), "Clipboard ↔ a.txt");
    });
}

#[gpui::test]
async fn test_compare_with_saved_requires_a_file_on_disk(cx: &mut TestAppContext) {
    let (workspace, _project, _editor, cx) =
        open_workspace_with_file(path!("/root/a.txt"), cx).await;
    workspace.update_in(cx, |workspace, window, cx| {
        let untitled = cx.new(|cx| Editor::single_line(window, cx));
        workspace.add_item_to_active_pane(Box::new(untitled), None, true, window, cx);
    });
    cx.run_until_parked();

    workspace.update_in(cx, |workspace, window, cx| {
        compare_active_file_with_saved(workspace, &CompareActiveFileWithSaved, window, cx);
    });
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, cx| {
        let active_item = workspace.active_item(cx).unwrap();
        assert!(active_item.downcast::<FileDiffView>().is_none());
        assert!(active_item.act_as::<Editor>(cx).is_some());
    });
}
