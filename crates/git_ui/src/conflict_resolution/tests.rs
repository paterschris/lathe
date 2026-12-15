use super::*;
use fs::Fs as _;
use git::{
    repository::repo_path,
    status::{FileStatus, UnmergedStatus, UnmergedStatusCode},
};
use gpui::{TestAppContext, VisualTestContext};
use project::FakeFs;
use serde_json::json;
use settings::SettingsStore;
use std::path::Path;
use theme::LoadThemes;
use util::path;
use workspace::MultiWorkspace;

fn init_test(cx: &mut TestAppContext) {
    zlog::init_test();
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        theme_settings::init(LoadThemes::JustBase, cx);
        language_model::init(cx);
        editor::init(cx);
        crate::init(cx);
    });
}

#[gpui::test]
async fn test_whole_file_conflict_resolved_by_taking_the_deletion(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.background_executor.clone());
    // Ours changed the file and theirs deleted it; git leaves our version
    // in the working tree without markers.
    fs.insert_tree(
        path!("/project"),
        json!({ ".git": {}, "notes.txt": "ours\n" }),
    )
    .await;
    let dot_git = Path::new(path!("/project/.git"));
    fs.set_status_for_repo(
        dot_git,
        &[(
            "notes.txt",
            FileStatus::Unmerged(UnmergedStatus {
                first_head: UnmergedStatusCode::Updated,
                second_head: UnmergedStatusCode::Deleted,
            }),
        )],
    );
    fs.with_git_state(dot_git, true, |state| {
        state.conflict_stages.insert(
            repo_path("notes.txt"),
            ConflictStages {
                base: Some("base\n".into()),
                ours: Some("ours\n".into()),
                theirs: None,
                binary: false,
            },
        );
    })
    .unwrap();

    let project = Project::test(fs.clone(), [Path::new(path!("/project"))], cx).await;
    let window_handle =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window_handle
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = &mut VisualTestContext::from_window(window_handle.into(), cx);
    cx.run_until_parked();

    let repository = project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .expect("project should have a repository");
    cx.update(|window, cx| {
        open_conflict_resolution(workspace.clone(), repository, window, cx);
    });
    cx.run_until_parked();

    let view = workspace
        .read_with(cx, |workspace, cx| {
            workspace.items_of_type::<ConflictResolutionView>(cx).next()
        })
        .expect("the conflicts tab should be open");
    view.read_with(cx, |view, _| {
        assert!(view.merge_editor.is_none());
        let whole_file = view
            .whole_file
            .as_ref()
            .expect("a deletion conflict should get the whole-file choice");
        assert_eq!(whole_file.path, repo_path("notes.txt"));
        assert_eq!(
            whole_file.description(),
            "Ours changed this file and theirs deleted it."
        );
        assert_eq!(
            whole_file.resolution_for(ConflictSide::Ours),
            WholeFileResolution::KeepOurs
        );
        assert_eq!(
            whole_file.resolution_for(ConflictSide::Theirs),
            WholeFileResolution::Delete
        );
    });

    // "File: all theirs" takes their side, which is the deletion.
    view.update(cx, |view, cx| {
        view.resolve_selected_file_with(ConflictSide::Theirs, cx)
    });
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        let whole_file = view.whole_file.as_ref().unwrap();
        assert_eq!(whole_file.resolved, Some(WholeFileResolution::Delete));
        assert!(!whole_file.resolving);
        assert_eq!(view.unresolved_count(), 0);
    });
    assert!(!fs.is_file(Path::new(path!("/project/notes.txt"))).await);
    let unmerged = fs
        .with_git_state(dot_git, false, |state| state.unmerged_paths.len())
        .unwrap();
    assert_eq!(unmerged, 0);

    // Selecting the file again must not open a buffer for it, which would
    // recreate the deleted file on save.
    view.update_in(cx, |view, window, cx| {
        view.selected_path = None;
        view.select_path(repo_path("notes.txt"), window, cx);
    });
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert!(view.merge_editor.is_none());
        assert!(view.whole_file.is_none());
        assert_eq!(
            view.body_message.as_deref(),
            Some("notes.txt has been deleted")
        );
    });
}

#[gpui::test]
async fn test_text_conflict_without_markers(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.background_executor.clone());
    // With a -merge attribute git leaves ours in the working copy with no
    // markers. "edited.txt" is in the same state except the user has
    // already rewritten it by hand.
    fs.insert_tree(
        path!("/project"),
        json!({ ".git": {}, "deps.lock": "ours\n", "edited.txt": "by hand\n" }),
    )
    .await;
    let dot_git = Path::new(path!("/project/.git"));
    let both_modified = FileStatus::Unmerged(UnmergedStatus {
        first_head: UnmergedStatusCode::Updated,
        second_head: UnmergedStatusCode::Updated,
    });
    fs.set_status_for_repo(
        dot_git,
        &[("deps.lock", both_modified), ("edited.txt", both_modified)],
    );
    fs.with_git_state(dot_git, true, |state| {
        for name in ["deps.lock", "edited.txt"] {
            state.conflict_stages.insert(
                repo_path(name),
                ConflictStages {
                    base: Some("base\n".into()),
                    ours: Some("ours\n".into()),
                    theirs: Some("theirs\n".into()),
                    binary: false,
                },
            );
        }
    })
    .unwrap();

    let project = Project::test(fs.clone(), [Path::new(path!("/project"))], cx).await;
    let window_handle =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window_handle
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = &mut VisualTestContext::from_window(window_handle.into(), cx);
    cx.run_until_parked();

    let repository = project
        .read_with(cx, |project, cx| project.active_repository(cx))
        .expect("project should have a repository");
    cx.update(|window, cx| {
        open_conflict_resolution(workspace.clone(), repository, window, cx);
    });
    cx.run_until_parked();
    let view = workspace
        .read_with(cx, |workspace, cx| {
            workspace.items_of_type::<ConflictResolutionView>(cx).next()
        })
        .expect("the conflicts tab should be open");

    view.update_in(cx, |view, window, cx| {
        view.select_path(repo_path("deps.lock"), window, cx)
    });
    cx.run_until_parked();
    view.read_with(cx, |view, cx| {
        assert!(view.whole_file.is_none());
        let (_, merge_editor) = view
            .merge_editor
            .as_ref()
            .expect("an untouched file without markers is merged and opened");
        assert_eq!(
            merge_editor.read(cx).buffer_text(cx),
            "<<<<<<< ours\nours\n=======\ntheirs\n>>>>>>> theirs\n"
        );
        assert!(view.merge_note.is_some());
    });
    assert_eq!(
        fs.load(Path::new(path!("/project/deps.lock")))
            .await
            .unwrap(),
        "ours\n",
        "the merge only touches the buffer until saved"
    );

    view.update_in(cx, |view, window, cx| {
        view.select_path(repo_path("edited.txt"), window, cx)
    });
    cx.run_until_parked();
    view.read_with(cx, |view, cx| {
        assert!(view.whole_file.is_none());
        assert!(view.merge_note.is_none());
        let (_, merge_editor) = view
            .merge_editor
            .as_ref()
            .expect("a file edited by hand opens normally so it can be marked resolved");
        assert_eq!(merge_editor.read(cx).buffer_text(cx), "by hand\n");
    });
}

#[test]
fn test_whole_file_descriptions() {
    let conflict = |base: bool, ours: bool, theirs: bool| WholeFileConflict {
        path: repo_path("file.txt"),
        stages: ConflictStages {
            base: base.then(Vec::new),
            ours: ours.then(Vec::new),
            theirs: theirs.then(Vec::new),
            binary: false,
        },
        resolving: false,
        resolved: None,
    };
    assert_eq!(
        conflict(true, false, true).description(),
        "Ours deleted this file and theirs changed it."
    );
    // A rename on both sides leaves each new name with one version and
    // no base; that isn't a deletion by the other side.
    assert_eq!(
        conflict(false, true, false).description(),
        "Only ours has this file. It was added or renamed on our side."
    );
    assert_eq!(
        conflict(true, false, false).description(),
        "Both sides deleted or renamed this file."
    );
}
