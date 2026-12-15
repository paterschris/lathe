use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use editor::Editor;
use extension_host::wasm_host::lathe::{LatheFileContent, LatheSearchOptions};
use fs::{FakeFs, Fs};
use gpui::{Entity, TestAppContext};
use project::Project;
use serde_json::json;
use settings::SettingsStore;
use workspace::{MultiWorkspace, Workspace};

use super::read::{find_files, read_file, search_text};
use super::watch::init;

mod edit;
mod operations;
mod watch;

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
    // `*` stays within one folder, and a plain path isn't a prefix.
    for (glob, expected) in [
        ("*.rs", vec!["a.rs", "alias.rs", "b.rs"]),
        ("sub/*", vec!["sub/c.rs"]),
        ("sub", vec![]),
        ("c.rs", vec![]),
    ] {
        let found = cx
            .update(|cx| find_files(glob.into(), 100, None, cx))
            .unwrap();
        assert_eq!(
            found
                .iter()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            expected,
            "{glob}"
        );
    }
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

    // A minified file is one huge line: each match keeps only the start
    // of it, without copying the rest.
    let line = "function f(){}".repeat(50_000);
    fs.insert_file("/root/app.min.js", line.clone().into_bytes())
        .await;
    cx.run_until_parked();
    let task = search_text(
        "function".into(),
        LatheSearchOptions {
            include_globs: vec!["*.js".into()],
            ..Default::default()
        },
        2_000,
        None,
        &mut cx.to_async(),
    );
    let results = task.await.unwrap();
    assert_eq!(results.matches.len(), 2_000);
    assert!(results.limit_reached);
    for found in &results.matches {
        assert_eq!(found.line, 1);
        assert_eq!(found.line_text, line[..500]);
    }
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

#[gpui::test]
async fn test_moved_folder(cx: &mut TestAppContext) {
    let (fs, _project, _workspace) = setup(cx).await;
    // Opened through a symlink, so judging symlinks needs the folder's
    // real path, not the path it was opened at.
    fs.insert_tree("/real", json!({ "a.rs": "// a" })).await;
    fs.insert_symlink("/real/alias.rs", PathBuf::from("/real/a.rs"))
        .await;
    fs.insert_symlink("/lnk", PathBuf::from("/real")).await;
    let project = Project::test(fs.clone(), [Path::new("/lnk")], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    window
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    let found_paths = |cx: &mut TestAppContext| {
        cx.update(|cx| find_files("**/*.rs".into(), 100, Some(window.into()), cx))
            .unwrap()
            .into_iter()
            .map(|file| file.path)
            .collect::<Vec<_>>()
    };
    assert_eq!(found_paths(cx), vec!["a.rs", "alias.rs"]);

    // The folder moves, still behind a symlink, with its inside symlink
    // still leading inside it, as a relative symlink would.
    fs.rename(Path::new("/real"), Path::new("/real2"), Default::default())
        .await
        .unwrap();
    fs.remove_file(Path::new("/real2/alias.rs"), Default::default())
        .await
        .unwrap();
    fs.insert_symlink("/real2/alias.rs", PathBuf::from("/real2/a.rs"))
        .await;
    fs.insert_symlink("/lnk2", PathBuf::from("/real2")).await;
    let worktree = project.read_with(cx, |project, cx| {
        project.worktrees(cx).next().expect("the folder")
    });
    worktree.update(cx, |worktree, cx| {
        worktree
            .as_local_mut()
            .expect("a local folder")
            .update_abs_path_and_refresh(util::paths::SanitizedPath::new_arc("/lnk2"), cx);
    });
    cx.run_until_parked();
    assert_eq!(
        found_paths(cx),
        vec!["a.rs", "alias.rs"],
        "symlinks are judged against where the folder really is now"
    );
}

#[gpui::test]
async fn test_hard_links_are_refused(cx: &mut TestAppContext) {
    let (fs, _project, _workspace) = setup(cx).await;
    // Its other name could be private or outside the folder.
    fs.set_hard_link_count("/root/notes.md", 2);

    let error = read("notes.md", cx).await.expect_err("a hard-linked file");
    assert!(format!("{error:#}").contains("hard links"), "{error:#}");

    let task = search_text(
        "TODO".into(),
        LatheSearchOptions {
            case_sensitive: true,
            ..Default::default()
        },
        100,
        None,
        &mut cx.to_async(),
    );
    let results = task.await.unwrap();
    assert!(
        results
            .matches
            .iter()
            .all(|found| found.location.path != "notes.md"),
        "search leaves it out"
    );

    let task = super::edit::apply_edit(
        vec![extension_host::wasm_host::lathe::LatheFileEdit {
            path: "notes.md".into(),
            version: None,
            edits: vec![(0..0, "x".into())],
        }],
        true,
        None,
        &mut cx.to_async(),
    );
    let error = task.await.expect_err("editing a hard-linked file");
    assert!(format!("{error:#}").contains("hard links"), "{error:#}");
    assert_eq!(
        fs.load(Path::new("/root/notes.md")).await.unwrap(),
        "TODO: notes"
    );
}
