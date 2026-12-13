use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use editor::Editor;
use extension_host::wasm_host::lathe::{
    LatheFileChangeKind, LatheFileContent, LatheFileEdit, LatheSearchOptions,
};
use fs::{FakeFs, Fs};
use gpui::{Entity, TestAppContext};
use project::{PathChange, Project};
use serde_json::json;
use settings::SettingsStore;
use workspace::{MultiWorkspace, Workspace};

use super::edit::apply_edit;
use super::read::{find_files, read_file, search_text};
use super::watch::{EligibleFiles, init};

async fn setup(cx: &mut TestAppContext) -> (Arc<FakeFs>, Entity<Project>, Entity<Workspace>) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        editor::init(cx);
        init(cx);
    });
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/root",
        json!({
            "a.rs": "fn a() {}\n// TODO: a\n",
            "b.rs": "// TODO: b\r\n",
            ".env": "SECRET=1",
            "notes.md": "TODO: notes",
            "sub": { "c.rs": "fn c() {}" },
        }),
    )
    .await;
    fs.insert_tree("/outside", json!({ "secret.rs": "// secret" }))
        .await;
    fs.insert_symlink("/root/link.rs", PathBuf::from("/outside/secret.rs"))
        .await;
    fs.insert_symlink("/root/public.txt", PathBuf::from("/root/.env"))
        .await;
    fs.insert_symlink("/root/alias.rs", PathBuf::from("/root/a.rs"))
        .await;
    let project = Project::test(fs.clone(), [Path::new("/root")], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    cx.run_until_parked();
    (fs, project, workspace)
}

async fn read(path: &str, cx: &mut TestAppContext) -> Result<LatheFileContent> {
    let task = read_file(path.to_string(), None, &mut cx.to_async());
    task.await
}

fn tab_paths(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Vec<String> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .items_of_type::<Editor>(cx)
            .filter_map(|editor| {
                let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
                Some(buffer.read(cx).file()?.path().as_unix_str().to_string())
            })
            .collect()
    })
}

fn active_tab(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Option<String> {
    workspace.read_with(cx, |workspace, cx| {
        let editor = workspace.active_item(cx)?.act_as::<Editor>(cx)?;
        let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
        Some(buffer.read(cx).file()?.path().as_unix_str().to_string())
    })
}

#[gpui::test]
async fn test_read_and_find(cx: &mut TestAppContext) {
    let (fs, project, _workspace) = setup(cx).await;

    let a = read("a.rs", cx).await.unwrap();
    assert_eq!(a.text, "fn a() {}\n// TODO: a\n");
    assert_eq!(a.location.path, "a.rs");
    assert_eq!(a.location.folder, "/root");
    assert_eq!(a.location.abs_path, "/root/a.rs");
    assert!(!a.dirty);
    assert_eq!(read("/root/a.rs", cx).await.unwrap(), a);
    assert_eq!(
        read("b.rs", cx).await.unwrap().text,
        "// TODO: b\n",
        "line endings are normalized"
    );

    for (path, expected) in [
        (".env", "private"),
        (".ENV", "private"),
        ("public.txt", "private"),
        ("../outside/secret.rs", "`..`"),
        ("/outside/secret.rs", "not in a folder open in Lathe"),
        ("link.rs", "outside its folder"),
        ("missing.rs", "does not exist"),
        ("sub", "folder"),
    ] {
        let error = read(path, cx).await.expect_err(path);
        assert!(format!("{error:#}").contains(expected), "{path}: {error:#}");
    }

    let found = cx
        .update(|cx| find_files("**/*.rs".into(), 100, None, cx))
        .unwrap();
    assert_eq!(
        found
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a.rs", "alias.rs", "b.rs", "sub/c.rs"]
    );
    let found = cx
        .update(|cx| find_files("**/*".into(), 2, None, cx))
        .unwrap();
    assert_eq!(
        found
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a.rs", "alias.rs"],
        "the limit keeps the first files in order"
    );
    let found = cx
        .update(|cx| find_files("**/*".into(), 100, None, cx))
        .unwrap();
    assert_eq!(
        found
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a.rs", "alias.rs", "b.rs", "notes.md", "sub/c.rs"],
    );
    let found = cx
        .update(|cx| find_files("**/.env".into(), 100, None, cx))
        .unwrap();
    assert!(found.is_empty(), "private files aren't listed");
    fs.insert_file("/root/.ENV", b"SECRET=2".to_vec()).await;
    cx.run_until_parked();
    let found = cx
        .update(|cx| find_files("**/*".into(), 100, None, cx))
        .unwrap();
    assert!(
        found
            .iter()
            .all(|file| !file.path.eq_ignore_ascii_case(".env")),
        "private files aren't listed in any letter case: {found:?}"
    );

    // A symlink leading outside stays refused while its file is open.
    let _open = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/root/link.rs", cx)
        })
        .await
        .unwrap();
    let error = read("link.rs", cx).await.expect_err("open symlink");
    assert!(
        format!("{error:#}").contains("outside its folder"),
        "{error:#}"
    );
}

#[gpui::test]
async fn test_search(cx: &mut TestAppContext) {
    let (fs, _project, _workspace) = setup(cx).await;
    let options = LatheSearchOptions {
        case_sensitive: true,
        include_globs: vec!["**/*.rs".into()],
        ..Default::default()
    };
    let task = search_text(
        "TODO".into(),
        options.clone(),
        100,
        None,
        &mut cx.to_async(),
    );
    let results = task.await.unwrap();
    assert!(!results.limit_reached);
    let found = results
        .matches
        .iter()
        .map(|found| {
            (
                found.location.path.as_str(),
                found.range.clone(),
                found.line,
                found.column,
                found.line_text.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        found,
        vec![
            ("a.rs", 13..17, 2, 4, "// TODO: a"),
            // A symlink to a file in the folder is fine.
            ("alias.rs", 13..17, 2, 4, "// TODO: a"),
            ("b.rs", 3..7, 1, 4, "// TODO: b"),
        ]
    );

    // Search reads through symlinks; what they lead to is checked.
    for query in ["secret", "SECRET"] {
        let task = search_text(
            query.into(),
            LatheSearchOptions {
                case_sensitive: true,
                include_ignored: true,
                ..Default::default()
            },
            100,
            None,
            &mut cx.to_async(),
        );
        let results = task.await.unwrap();
        assert_eq!(results.matches, Vec::new(), "{query}");
    }

    // Refused files' matches don't use up the limit.
    fs.insert_file("/root/z_real.rs", b"// SECRET".to_vec())
        .await;
    cx.run_until_parked();
    let task = search_text(
        "SECRET".into(),
        LatheSearchOptions {
            case_sensitive: true,
            include_ignored: true,
            ..Default::default()
        },
        1,
        None,
        &mut cx.to_async(),
    );
    let results = task.await.unwrap();
    assert_eq!(
        results
            .matches
            .iter()
            .map(|found| found.location.path.as_str())
            .collect::<Vec<_>>(),
        vec!["z_real.rs"]
    );
    assert!(!results.limit_reached);

    let task = search_text(
        "TODO".into(),
        LatheSearchOptions::default(),
        1,
        None,
        &mut cx.to_async(),
    );
    let results = task.await.unwrap();
    assert_eq!(results.matches.len(), 1);
    assert!(results.limit_reached);
}

#[gpui::test]
async fn test_apply_edit(cx: &mut TestAppContext) {
    let (fs, project, workspace) = setup(cx).await;
    let a = read("a.rs", cx).await.unwrap();
    let b = read("b.rs", cx).await.unwrap();
    let edit = |path: &str, version, range: std::ops::Range<usize>, text: &str| LatheFileEdit {
        path: path.into(),
        version,
        edits: vec![(range, text.into())],
    };
    let apply = |edits, save, cx: &mut TestAppContext| {
        let task = apply_edit(edits, save, None, &mut cx.to_async());
        task
    };

    // Anything wrong anywhere means nothing changes.
    for (edits, expected) in [
        (
            vec![
                edit("a.rs", Some(a.version), 13..17, "DONE"),
                edit("b.rs", Some(b.version + 1), 3..7, "DONE"),
            ],
            "changed since it was read",
        ),
        (
            vec![
                edit("a.rs", Some(a.version), 13..17, "DONE"),
                edit("b.rs", None, 3..700, "DONE"),
            ],
            "past the end",
        ),
        (
            vec![
                edit("a.rs", None, 13..17, "DONE"),
                edit(".env", None, 0..0, "x"),
            ],
            "private",
        ),
        (
            vec![
                edit("a.rs", None, 13..17, "DONE"),
                edit("new.rs", None, 0..0, "x"),
            ],
            "does not exist",
        ),
        (
            vec![
                edit("a.rs", None, 13..17, "DONE"),
                edit("/root/a.rs", None, 0..0, "x"),
            ],
            "more than once",
        ),
        (
            vec![
                edit("a.rs", None, 13..17, "DONE"),
                edit("alias.rs", None, 0..0, "x"),
            ],
            "more than once",
        ),
        (vec![edit("public.txt", None, 0..0, "x")], "private"),
    ] {
        let error = apply(edits, false, cx).await.expect_err(expected);
        assert!(format!("{error:#}").contains(expected), "{error:#}");
        assert_eq!(read("a.rs", cx).await.unwrap().text, a.text, "{expected}");
        assert!(
            project.read_with(cx, |project, cx| {
                project
                    .opened_buffers(cx)
                    .iter()
                    .all(|buffer| !buffer.read(cx).is_dirty())
            }),
            "{expected}: no buffer was edited"
        );
    }
    assert_eq!(tab_paths(&workspace, cx), Vec::<String>::new());

    // The user is looking at notes.md; edited files mustn't take over.
    let worktree_id = project.read_with(cx, |project, cx| {
        project.worktrees(cx).next().unwrap().read(cx).id()
    });
    let window = cx.windows()[0].downcast::<MultiWorkspace>().unwrap();
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.open_path(
                    (worktree_id, util::rel_path::rel_path("notes.md")),
                    None,
                    true,
                    window,
                    cx,
                )
            })
        })
        .unwrap()
        .await
        .unwrap();
    cx.run_until_parked();

    apply(
        vec![
            edit("a.rs", Some(a.version), 13..17, "DONE"),
            edit("b.rs", Some(b.version), 3..7, "DONE"),
        ],
        false,
        cx,
    )
    .await
    .unwrap();
    cx.run_until_parked();
    let a_now = read("a.rs", cx).await.unwrap();
    assert_eq!(a_now.text, "fn a() {}\n// DONE: a\n");
    assert!(a_now.dirty, "unsaved edits stay unsaved");
    assert_eq!(fs.load(Path::new("/root/a.rs")).await.unwrap(), a.text);
    let mut tabs = tab_paths(&workspace, cx);
    tabs.sort();
    assert_eq!(
        tabs,
        vec!["a.rs", "b.rs", "notes.md"],
        "edited files open in tabs"
    );
    assert_eq!(
        active_tab(&workspace, cx).as_deref(),
        Some("notes.md"),
        "the tabs open in the background"
    );

    // Editing again doesn't open another tab.
    apply(vec![edit("a.rs", None, 0..0, "// x\n")], false, cx)
        .await
        .unwrap();
    cx.run_until_parked();
    assert_eq!(tab_paths(&workspace, cx).len(), 3);

    // Saving writes the file, CRLF and all.
    apply(vec![edit("b.rs", None, 0..0, "// saved\n")], true, cx)
        .await
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        fs.load(Path::new("/root/b.rs")).await.unwrap(),
        "// saved\r\n// DONE: b\r\n"
    );
}
#[gpui::test]
async fn test_review_cases(cx: &mut TestAppContext) {
    let (fs, project, _workspace) = setup(cx).await;

    // A byte order mark is dropped, as buffers drop it, so a versioned
    // edit made from a disk read still applies.
    fs.insert_file("/root/bom.rs", "\u{feff}// TODO bom\n".as_bytes().to_vec())
        .await;
    cx.run_until_parked();
    let bom = read("bom.rs", cx).await.unwrap();
    assert_eq!(bom.text, "// TODO bom\n");
    let task = apply_edit(
        vec![LatheFileEdit {
            path: "bom.rs".into(),
            version: Some(bom.version),
            edits: vec![(3..7, "DONE".into())],
        }],
        false,
        None,
        &mut cx.to_async(),
    );
    task.await.unwrap();
    assert_eq!(read("bom.rs", cx).await.unwrap().text, "// DONE bom\n");

    // An extension edit is its own undo step, even right after typing.
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/root/b.rs", cx)
        })
        .await
        .unwrap();
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "typed ")], None, cx);
    });
    let task = apply_edit(
        vec![LatheFileEdit {
            path: "b.rs".into(),
            version: None,
            edits: vec![(0..0, "ext ".into())],
        }],
        false,
        None,
        &mut cx.to_async(),
    );
    task.await.unwrap();
    buffer.update(cx, |buffer, cx| {
        assert_eq!(buffer.text(), "ext typed // TODO: b\n");
        buffer.undo(cx);
        assert_eq!(
            buffer.text(),
            "typed // TODO: b\n",
            "typing survives the undo"
        );
    });

    // A dangling symlink is refused even though nothing is there.
    fs.insert_symlink("/root/dangling.rs", PathBuf::from("/outside/gone.rs"))
        .await;
    cx.run_until_parked();
    let error = read("dangling.rs", cx).await.expect_err("dangling symlink");
    assert!(format!("{error:#}").contains("symlink"), "{error:#}");

    // A missing path whose folder is missing too is reported as missing,
    // and a dangling symlink on the way is still refused.
    let error = read("gone/file.rs", cx).await.expect_err("missing folder");
    assert!(format!("{error:#}").contains("does not exist"), "{error:#}");
    fs.insert_symlink("/root/gone-dir", PathBuf::from("/outside/no-dir"))
        .await;
    cx.run_until_parked();
    let error = read("gone-dir/x.rs", cx)
        .await
        .expect_err("under a dangling folder symlink");
    assert!(format!("{error:#}").contains("symlink"), "{error:#}");

    // An open file whose folder was deleted is still read from its tab.
    let _open = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/root/sub/c.rs", cx)
        })
        .await
        .unwrap();
    fs.remove_dir(
        Path::new("/root/sub"),
        fs::RemoveOptions {
            recursive: true,
            ignore_if_not_exists: false,
        },
    )
    .await
    .unwrap();
    cx.run_until_parked();
    let c = read("sub/c.rs", cx).await.expect("open, folder deleted");
    assert_eq!(c.location.path, "sub/c.rs");

    // A symlink to a private file isn't listed.
    let found = cx
        .update(|cx| find_files("**/*".into(), 100, None, cx))
        .unwrap();
    assert!(
        found.iter().all(|file| file.path != "public.txt"),
        "{found:?}"
    );

    // A folder no window shows: unsaved edits would have nowhere to
    // live, so they're refused; saving works.
    fs.insert_tree("/hidden", json!({ "h.rs": "// h" })).await;
    let _hidden = Project::test(fs.clone(), [Path::new("/hidden")], cx).await;
    cx.run_until_parked();
    let edit = |save, cx: &mut TestAppContext| {
        apply_edit(
            vec![LatheFileEdit {
                path: "/hidden/h.rs".into(),
                version: None,
                edits: vec![(0..0, "x".into())],
            }],
            save,
            None,
            &mut cx.to_async(),
        )
    };
    let error = edit(false, cx).await.expect_err("no window for the folder");
    assert!(
        format!("{error:#}").contains("no Lathe window"),
        "{error:#}"
    );
    assert_eq!(fs.load(Path::new("/hidden/h.rs")).await.unwrap(), "// h");
    edit(true, cx).await.unwrap();
    cx.run_until_parked();
    assert_eq!(fs.load(Path::new("/hidden/h.rs")).await.unwrap(), "x// h");
}

#[gpui::test]
async fn test_eligible_file_changes(cx: &mut TestAppContext) {
    let (fs, project, _workspace) = setup(cx).await;
    let seen_handle = Arc::new(parking_lot::Mutex::new(
        Vec::<(String, LatheFileChangeKind)>::new(),
    ));
    let mut eligible = EligibleFiles::default();
    // Prime from what's already there, as the real subscription does
    // from the initial scan.
    project.update(cx, |project, cx| {
        for worktree in project.visible_worktrees(cx) {
            let worktree = worktree.read(cx);
            let loaded = worktree
                .entries(true, 0)
                .map(|entry| (entry.path.clone(), entry.id, PathChange::Loaded))
                .collect::<Vec<_>>();
            assert!(
                eligible
                    .apply(worktree, Path::new("/root"), &loaded.into())
                    .is_empty()
            );
        }
    });
    let _subscription = cx.update({
        let seen = seen_handle.clone();
        |cx| {
            cx.subscribe(&project, move |project, event, cx| {
                if let project::Event::WorktreeUpdatedEntries(worktree_id, changes) = event {
                    let Some(worktree) = project.read(cx).worktree_for_id(*worktree_id, cx) else {
                        return;
                    };
                    let changes = eligible.apply(worktree.read(cx), Path::new("/root"), changes);
                    for change in changes {
                        seen.lock().push((change.location.path, change.kind));
                    }
                }
            })
        }
    });

    fs.save(
        Path::new("/root/a.rs"),
        &"changed".into(),
        Default::default(),
    )
    .await
    .unwrap();
    fs.insert_file("/root/new.rs", b"new".to_vec()).await;
    fs.remove_file(Path::new("/root/.env"), Default::default())
        .await
        .unwrap();
    fs.remove_dir(
        Path::new("/root/sub"),
        fs::RemoveOptions {
            recursive: true,
            ignore_if_not_exists: false,
        },
    )
    .await
    .unwrap();
    cx.run_until_parked();

    let mut seen = seen_handle.lock().clone();
    seen.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        seen,
        vec![
            ("a.rs".to_string(), LatheFileChangeKind::Changed),
            ("new.rs".to_string(), LatheFileChangeKind::Created),
            ("sub/c.rs".to_string(), LatheFileChangeKind::Deleted),
        ],
        "private files and folders aren't reported, even when deleted"
    );

    // Renames, either way round in path order. One onto a private name
    // is a deletion, without the private name.
    seen_handle.lock().clear();
    fs.rename(
        Path::new("/root/a.rs"),
        Path::new("/root/0.rs"),
        Default::default(),
    )
    .await
    .unwrap();
    fs.rename(
        Path::new("/root/b.rs"),
        Path::new("/root/.env2"),
        Default::default(),
    )
    .await
    .unwrap();
    cx.run_until_parked();
    fs.save(Path::new("/root/0.rs"), &"again".into(), Default::default())
        .await
        .unwrap();
    cx.run_until_parked();
    let mut seen = seen_handle.lock().clone();
    seen.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(format!("{:?}", a.1).cmp(&format!("{:?}", b.1)))
    });
    assert_eq!(
        seen,
        vec![
            ("0.rs".to_string(), LatheFileChangeKind::Changed),
            ("0.rs".to_string(), LatheFileChangeKind::Created),
            ("a.rs".to_string(), LatheFileChangeKind::Deleted),
            ("b.rs".to_string(), LatheFileChangeKind::Deleted),
        ],
        "a renamed file is still tracked under its new name"
    );
}

#[gpui::test]
async fn test_symlinked_folders(cx: &mut TestAppContext) {
    let (fs, _project, _workspace) = setup(cx).await;
    fs.insert_tree(
        "/real",
        json!({
            "a.rs": "// a",
            ".envs": { "x.rs": "// x", "y.rs": "// y" },
        }),
    )
    .await;
    fs.insert_symlink("/real/alias.rs", PathBuf::from("/real/a.rs"))
        .await;
    fs.insert_symlink("/real/envdir", PathBuf::from("/real/.envs"))
        .await;
    fs.insert_symlink("/lnk", PathBuf::from("/real")).await;
    // Opened through a symlink, so the folder's own path isn't where its
    // symlinks lead.
    let project = Project::test(fs.clone(), [Path::new("/lnk")], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    window
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();

    let found = cx
        .update(|cx| find_files("**/*.rs".into(), 100, Some(window.into()), cx))
        .unwrap();
    assert_eq!(
        found
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a.rs", "alias.rs"],
        "a symlink inside the folder is listed; files under a symlink to a private folder aren't"
    );
    let read_lnk = |path: &str, cx: &mut TestAppContext| {
        read_file(
            format!("/lnk/{path}"),
            Some(window.into()),
            &mut cx.to_async(),
        )
    };
    read_lnk("alias.rs", cx).await.expect("an inside symlink");
    let error = read_lnk("envdir/x.rs", cx)
        .await
        .expect_err("under a symlink to a private folder");
    assert!(format!("{error:#}").contains("private"), "{error:#}");

    // Gone from disk but open: still private by where it would be.
    let _open = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/lnk/envdir/y.rs", cx)
        })
        .await
        .unwrap();
    fs.remove_file(Path::new("/real/.envs/y.rs"), Default::default())
        .await
        .unwrap();
    cx.run_until_parked();
    let error = read_lnk("envdir/y.rs", cx)
        .await
        .expect_err("open buffer of a deleted private file");
    assert!(format!("{error:#}").contains("private"), "{error:#}");
}
