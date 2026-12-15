use std::path::{Path, PathBuf};

use anyhow::Result;
use extension_host::wasm_host::lathe::{LatheFileLocation, LatheFileOperation};
use fs::Fs;
use gpui::{TestAppContext, UpdateGlobal as _};
use serde_json::json;

use util::rel_path::RelPath;

use super::super::operations::{file_operation, is_excluded};
use super::{read, setup};

async fn run(
    operation: LatheFileOperation,
    cx: &mut TestAppContext,
) -> Result<Option<LatheFileLocation>> {
    let task = file_operation(operation, None, &mut cx.to_async());
    let result = task.await;
    cx.run_until_parked();
    result
}

fn create(path: &str, text: &str, overwrite: bool) -> LatheFileOperation {
    LatheFileOperation::CreateFile {
        path: path.into(),
        text: text.into(),
        overwrite,
    }
}

fn copy(source: &str, target: &str, overwrite: bool) -> LatheFileOperation {
    LatheFileOperation::CopyFile {
        source: source.into(),
        target: target.into(),
        overwrite,
    }
}

fn rename(source: &str, target: &str, overwrite: bool) -> LatheFileOperation {
    LatheFileOperation::Rename {
        source: source.into(),
        target: target.into(),
        overwrite,
    }
}

fn create_folder(path: &str) -> LatheFileOperation {
    LatheFileOperation::CreateFolder { path: path.into() }
}

fn delete(path: &str, permanently: bool) -> LatheFileOperation {
    LatheFileOperation::Delete {
        path: path.into(),
        permanently,
    }
}

async fn expect_refused(operation: LatheFileOperation, expected: &str, cx: &mut TestAppContext) {
    let error = run(operation.clone(), cx)
        .await
        .expect_err(&format!("{operation:?}"));
    assert!(
        format!("{error:#}").contains(expected),
        "{operation:?}: {error:#}"
    );
}

async fn exists(fs: &impl Fs, path: &str) -> bool {
    fs.metadata(Path::new(path)).await.unwrap().is_some()
}

#[gpui::test]
async fn test_create(cx: &mut TestAppContext) {
    let (fs, project, _workspace) = setup(cx).await;
    fs.insert_symlink("/root/outdir", PathBuf::from("/outside"))
        .await;
    cx.run_until_parked();

    let created = run(create("new/deep/x.rs", "fn x() {}\n", false), cx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(created.path, "new/deep/x.rs");
    assert_eq!(created.abs_path, "/root/new/deep/x.rs");
    assert_eq!(read("new/deep/x.rs", cx).await.unwrap().text, "fn x() {}\n");
    assert!(
        project.read_with(cx, |project, cx| {
            project
                .entry_for_path(
                    &project
                        .find_project_path("/root/new/deep/x.rs", cx)
                        .unwrap(),
                    cx,
                )
                .is_some()
        }),
        "the project panel sees it straight away"
    );

    expect_refused(create("a.rs", "x", false), "already exists", cx).await;
    assert_eq!(
        read("a.rs", cx).await.unwrap().text,
        "fn a() {}\n// TODO: a\n"
    );
    run(create("a.rs", "replaced\n", true), cx).await.unwrap();
    assert_eq!(read("a.rs", cx).await.unwrap().text, "replaced\n");

    expect_refused(create("sub", "x", true), "is a folder", cx).await;
    expect_refused(create(".env", "x", true), "private", cx).await;
    expect_refused(create("deep/.env.local", "x", false), "private", cx).await;
    expect_refused(create("../escape.rs", "x", false), "`..`", cx).await;
    expect_refused(create("outdir/new.rs", "x", false), "outside", cx).await;
    assert!(!exists(fs.as_ref(), "/outside/new.rs").await);
    expect_refused(create("link.rs", "x", true), "outside its folder", cx).await;
    expect_refused(create("alias.rs", "x", true), "is a symlink", cx).await;
    assert_eq!(read("a.rs", cx).await.unwrap().text, "replaced\n");
    assert_eq!(
        fs.load(Path::new("/outside/secret.rs")).await.unwrap(),
        "// secret"
    );

    // Unsaved changes are never replaced.
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/root/b.rs", cx)
        })
        .await
        .unwrap();
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "typed ")], None, cx));
    expect_refused(create("b.rs", "x", true), "unsaved changes", cx).await;
    assert_eq!(
        fs.load(Path::new("/root/b.rs")).await.unwrap(),
        "// TODO: b\r\n"
    );

    // Folders: a new one with its parents, an existing one is fine, a file
    // in the way isn't.
    let folder = run(
        LatheFileOperation::CreateFolder {
            path: "made/inner".into(),
        },
        cx,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(folder.path, "made/inner");
    assert!(fs.is_dir(Path::new("/root/made/inner")).await);
    run(LatheFileOperation::CreateFolder { path: "sub".into() }, cx)
        .await
        .unwrap();
    expect_refused(
        LatheFileOperation::CreateFolder {
            path: "a.rs".into(),
        },
        "is a file",
        cx,
    )
    .await;
    expect_refused(
        LatheFileOperation::CreateFolder {
            path: "outdir/made".into(),
        },
        "outside",
        cx,
    )
    .await;
}

#[gpui::test]
async fn test_copy(cx: &mut TestAppContext) {
    let (fs, _project, _workspace) = setup(cx).await;

    let copied = run(copy("a.rs", "sub/copies/a.rs", false), cx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(copied.path, "sub/copies/a.rs");
    assert_eq!(
        read("sub/copies/a.rs", cx).await.unwrap().text,
        "fn a() {}\n// TODO: a\n"
    );
    expect_refused(
        copy("notes.md", "sub/copies/a.rs", false),
        "already exists",
        cx,
    )
    .await;
    run(copy("notes.md", "sub/copies/a.rs", true), cx)
        .await
        .unwrap();
    assert_eq!(
        read("sub/copies/a.rs", cx).await.unwrap().text,
        "TODO: notes"
    );

    expect_refused(copy(".env", "env.txt", false), "private", cx).await;
    expect_refused(copy("public.txt", "env.txt", false), "private", cx).await;
    expect_refused(
        copy("link.rs", "secret.rs", false),
        "outside its folder",
        cx,
    )
    .await;
    assert!(!exists(fs.as_ref(), "/root/secret.rs").await);
    assert!(!exists(fs.as_ref(), "/root/env.txt").await);
    expect_refused(copy("sub", "sub2", false), "folder", cx).await;
    expect_refused(copy("a.rs", "alias.rs", true), "the file being copied", cx).await;
    expect_refused(copy("notes.md", "alias.rs", true), "is a symlink", cx).await;
}

#[gpui::test]
async fn test_rename(cx: &mut TestAppContext) {
    let (fs, project, _workspace) = setup(cx).await;
    fs.insert_symlink("/root/outdir", PathBuf::from("/outside"))
        .await;
    fs.insert_tree(
        "/root/config",
        json!({ "keys": { ".env.production": "KEY=1" }, "app.toml": "" }),
    )
    .await;
    cx.run_until_parked();

    // An open file follows the move and keeps its unsaved changes.
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/root/a.rs", cx)
        })
        .await
        .unwrap();
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "typed ")], None, cx));
    let moved = run(rename("a.rs", "src/main.rs", false), cx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(moved.path, "src/main.rs");
    assert!(!exists(fs.as_ref(), "/root/a.rs").await);
    buffer.read_with(cx, |buffer, _| {
        assert_eq!(buffer.file().unwrap().path().as_unix_str(), "src/main.rs");
        assert!(buffer.is_dirty());
        assert!(buffer.text().starts_with("typed "));
    });

    // Folders move with everything in them.
    run(rename("sub", "lib/sub", false), cx).await.unwrap();
    assert_eq!(
        fs.load(Path::new("/root/lib/sub/c.rs")).await.unwrap(),
        "fn c() {}"
    );

    // Something in the way stays unless asked; a replaced file goes to the
    // trash.
    expect_refused(rename("notes.md", "b.rs", false), "already exists", cx).await;
    run(rename("notes.md", "b.rs", true), cx).await.unwrap();
    assert_eq!(
        fs.load(Path::new("/root/b.rs")).await.unwrap(),
        "TODO: notes"
    );
    assert_eq!(fs.trashed_paths().len(), 1);
    expect_refused(rename("b.rs", "lib", true), "is a folder", cx).await;
    expect_refused(rename("lib", "b.rs", true), "a folder can't replace it", cx).await;

    // Private files stay where they are, alone or in a folder.
    expect_refused(rename(".env", "env.txt", false), "private", cx).await;
    expect_refused(rename("b.rs", ".env.copy", false), "private", cx).await;
    expect_refused(
        rename("config", "settings", false),
        "holds private files",
        cx,
    )
    .await;
    assert!(exists(fs.as_ref(), "/root/config/keys/.env.production").await);

    // Nothing moves in or out through a symlinked folder that leads
    // elsewhere, but a symlink itself can be renamed.
    expect_refused(
        rename("outdir/secret.rs", "secret.rs", false),
        "outside",
        cx,
    )
    .await;
    expect_refused(rename("b.rs", "outdir/b.rs", false), "outside", cx).await;
    assert!(exists(fs.as_ref(), "/outside/secret.rs").await);
    run(rename("link.rs", "renamed-link.rs", false), cx)
        .await
        .unwrap();
    assert_eq!(
        fs.read_link(Path::new("/root/renamed-link.rs"))
            .await
            .unwrap(),
        PathBuf::from("/outside/secret.rs")
    );
    assert!(exists(fs.as_ref(), "/outside/secret.rs").await);
}

#[gpui::test]
async fn test_delete(cx: &mut TestAppContext) {
    let (fs, project, _workspace) = setup(cx).await;
    fs.insert_tree(
        "/root/config",
        json!({ "keys": { "id.pem": "KEY" }, "app.toml": "" }),
    )
    .await;
    fs.insert_tree("/root/build", json!({ "out": { "x.o": "" } }))
        .await;
    cx.run_until_parked();

    assert_eq!(run(delete("notes.md", false), cx).await.unwrap(), None);
    assert!(!exists(fs.as_ref(), "/root/notes.md").await);
    assert_eq!(fs.trashed_paths().len(), 1, "to the trash");

    run(delete("build", true), cx).await.unwrap();
    assert!(!exists(fs.as_ref(), "/root/build").await);
    assert_eq!(fs.trashed_paths().len(), 1, "for good");

    // A symlink goes, not what it points to, for a file or a folder.
    run(delete("link.rs", true), cx).await.unwrap();
    assert!(!exists(fs.as_ref(), "/root/link.rs").await);
    assert!(exists(fs.as_ref(), "/outside/secret.rs").await);
    fs.insert_symlink("/root/outdir", PathBuf::from("/outside"))
        .await;
    cx.run_until_parked();
    run(delete("outdir", false), cx).await.unwrap();
    assert!(!exists(fs.as_ref(), "/root/outdir").await);
    assert!(exists(fs.as_ref(), "/outside/secret.rs").await);
    fs.insert_symlink("/root/outdir", PathBuf::from("/outside"))
        .await;
    cx.run_until_parked();
    run(delete("outdir", true), cx).await.unwrap();
    assert!(!exists(fs.as_ref(), "/root/outdir").await);
    assert!(exists(fs.as_ref(), "/outside/secret.rs").await);

    // Files in ignored folders aren't scanned until something asks.
    fs.insert_tree("/root/ignored", json!({ "deep": { "cache.bin": "x" } }))
        .await;
    fs.insert_file("/root/.gitignore", b"ignored/\n".to_vec())
        .await;
    fs.insert_tree("/root/.git", json!({})).await;
    cx.run_until_parked();
    run(delete("ignored/deep/cache.bin", true), cx)
        .await
        .unwrap();
    assert!(!exists(fs.as_ref(), "/root/ignored/deep/cache.bin").await);
    run(rename("ignored/deep", "ignored/moved", false), cx)
        .await
        .unwrap();
    assert!(fs.is_dir(Path::new("/root/ignored/moved")).await);

    expect_refused(delete(".env", false), "private", cx).await;
    expect_refused(delete("config", false), "holds private files", cx).await;
    expect_refused(delete("missing.rs", false), "does not exist", cx).await;

    // Unsaved changes, in the file or anywhere in the folder, stop it.
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/root/sub/c.rs", cx)
        })
        .await
        .unwrap();
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "typed ")], None, cx));
    expect_refused(delete("sub/c.rs", false), "unsaved changes", cx).await;
    expect_refused(delete("sub", true), "unsaved changes", cx).await;
    // Nothing inside is named, as it may be private.
    let error = run(delete("sub", true), cx)
        .await
        .expect_err("unsaved changes inside");
    assert!(!format!("{error:#}").contains("c.rs"), "{error:#}");
    assert!(exists(fs.as_ref(), "/root/sub/c.rs").await);
}

#[gpui::test]
async fn test_symlinks_hide_nothing(cx: &mut TestAppContext) {
    let (fs, project, _workspace) = setup(cx).await;
    fs.insert_symlink("/root/outdir", PathBuf::from("/outside"))
        .await;
    fs.insert_symlink("/root/sub-link", PathBuf::from("/root/sub"))
        .await;
    cx.run_until_parked();

    // A symlink and its target aren't one file to move onto.
    expect_refused(rename("alias.rs", "a.rs", false), "already exists", cx).await;
    assert!(!fs.is_symlink(Path::new("/root/a.rs")).await.unwrap());
    assert_eq!(
        read("a.rs", cx).await.unwrap().text,
        "fn a() {}\n// TODO: a\n"
    );
    expect_refused(rename("link.rs", "outdir/secret.rs", true), "outside", cx).await;
    assert_eq!(
        fs.load(Path::new("/outside/secret.rs")).await.unwrap(),
        "// secret"
    );

    // Following a symlink back inside doesn't make a folder outside one to
    // replace things in.
    fs.insert_symlink("/outside/back.rs", PathBuf::from("/root/notes.md"))
        .await;
    cx.run_until_parked();
    expect_refused(rename("b.rs", "outdir/back.rs", true), "outside", cx).await;
    expect_refused(create("outdir/back.rs", "x", true), "outside", cx).await;
    expect_refused(copy("b.rs", "outdir/back.rs", true), "outside", cx).await;
    assert!(fs.is_symlink(Path::new("/outside/back.rs")).await.unwrap());
    assert!(exists(fs.as_ref(), "/root/b.rs").await);

    // The same file under another path isn't a move onto itself.
    expect_refused(
        rename("sub/c.rs", "sub-link/c.rs", true),
        "already there",
        cx,
    )
    .await;
    expect_refused(rename("a.rs", "/root/a.rs", true), "already there", cx).await;
    assert!(exists(fs.as_ref(), "/root/sub/c.rs").await);
    assert!(fs.trashed_paths().is_empty());

    // Unsaved changes are found through a symlinked folder too.
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/root/sub/c.rs", cx)
        })
        .await
        .unwrap();
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "typed ")], None, cx));
    expect_refused(create("sub-link/c.rs", "x", true), "unsaved changes", cx).await;
    expect_refused(copy("a.rs", "sub-link/c.rs", true), "unsaved changes", cx).await;
    expect_refused(rename("a.rs", "sub-link/c.rs", true), "unsaved changes", cx).await;
    expect_refused(delete("sub-link/c.rs", true), "unsaved changes", cx).await;
    // Found through another name, the refusal names only the path asked for.
    let error = run(delete("sub-link/c.rs", true), cx)
        .await
        .expect_err("unsaved changes through a symlinked folder");
    assert_eq!(
        format!("{error:#}"),
        "/root/sub-link/c.rs has unsaved changes, or holds a file that does"
    );
    assert_eq!(
        fs.load(Path::new("/root/sub/c.rs")).await.unwrap(),
        "fn c() {}"
    );
    assert!(exists(fs.as_ref(), "/root/a.rs").await);
}

#[gpui::test]
async fn test_unsaved_changes_in_another_window(cx: &mut TestAppContext) {
    let (fs, _project, _workspace) = setup(cx).await;
    let other = project::Project::test(fs.clone(), [Path::new("/root")], cx).await;
    cx.run_until_parked();
    let buffer = other
        .update(cx, |project, cx| {
            project.open_local_buffer("/root/notes.md", cx)
        })
        .await
        .unwrap();
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "typed ")], None, cx));
    expect_refused(delete("notes.md", true), "unsaved changes", cx).await;
    expect_refused(create("notes.md", "x", true), "unsaved changes", cx).await;
    assert_eq!(
        fs.load(Path::new("/root/notes.md")).await.unwrap(),
        "TODO: notes"
    );
}

#[gpui::test]
async fn test_unscanned_paths_hide_behind_nothing(cx: &mut TestAppContext) {
    let (fs, project, _workspace) = setup(cx).await;
    fs.insert_tree("/root/.git", json!({ "hooks": {}, "HEAD": "ref" }))
        .await;
    fs.insert_symlink("/root/gitlink", PathBuf::from("/root/.git"))
        .await;
    fs.insert_tree("/two", json!({ ".GIT": { "hooks": {} } }))
        .await;
    fs.set_case_sensitive(false);
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree("/two", true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();

    let scanned = "isn't scanned by Lathe";
    expect_refused(
        create("/root/.git/hooks/pre-commit", "x", false),
        scanned,
        cx,
    )
    .await;
    expect_refused(
        create("/root/gitlink/hooks/pre-commit", "x", false),
        scanned,
        cx,
    )
    .await;
    expect_refused(
        copy("/root/a.rs", "/root/gitlink/hooks/pre-commit", false),
        scanned,
        cx,
    )
    .await;
    expect_refused(
        rename("/root/a.rs", "/root/gitlink/hooks/pre-commit", false),
        scanned,
        cx,
    )
    .await;
    expect_refused(create_folder("/root/gitlink/hooks/new"), scanned, cx).await;
    expect_refused(delete("/root/gitlink/HEAD", true), scanned, cx).await;
    expect_refused(
        create("/two/.GIT/hooks/pre-commit", "x", false),
        scanned,
        cx,
    )
    .await;
    assert!(!exists(fs.as_ref(), "/root/.git/hooks/pre-commit").await);
    assert!(!exists(fs.as_ref(), "/two/.GIT/hooks/pre-commit").await);
    assert!(exists(fs.as_ref(), "/root/.git/HEAD").await);
    assert!(exists(fs.as_ref(), "/root/a.rs").await);
}

#[gpui::test]
async fn test_folder_into_itself(cx: &mut TestAppContext) {
    let (fs, _project, _workspace) = setup(cx).await;
    fs.insert_symlink("/root/sub-link", PathBuf::from("/root/sub"))
        .await;
    cx.run_until_parked();

    let itself = "can't be moved into itself";
    expect_refused(rename("sub", "sub/nested/dir", false), itself, cx).await;
    expect_refused(rename("sub", "sub-link/inner", false), itself, cx).await;
    assert!(!exists(fs.as_ref(), "/root/sub/nested").await);
    assert!(exists(fs.as_ref(), "/root/sub/c.rs").await);

    run(rename("sub", "moved", false), cx).await.unwrap();
    assert!(exists(fs.as_ref(), "/root/moved/c.rs").await);
}

#[gpui::test]
async fn test_several_folders(cx: &mut TestAppContext) {
    let (fs, project, _workspace) = setup(cx).await;
    fs.insert_tree(
        "/two",
        json!({ "sub": { "d.rs": "fn d() {}" }, "only": {}, "a.rs": {} }),
    )
    .await;
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree("/two", true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();

    expect_refused(
        create("sub/new.rs", "x", false),
        "more than one folder open in the window",
        cx,
    )
    .await;
    let created = run(create("only/x.rs", "x", false), cx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(created.abs_path, "/two/only/x.rs");
    // /root/a.rs is a file, so only /two has a folder to put it in.
    let created = run(create("a.rs/inner.rs", "x", false), cx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(created.abs_path, "/two/a.rs/inner.rs");
    run(copy("sub/d.rs", "sub/e.rs", false), cx)
        .await
        .unwrap_err();
    run(copy("/two/sub/d.rs", "/two/sub/e.rs", false), cx)
        .await
        .unwrap();
    assert!(exists(fs.as_ref(), "/two/sub/e.rs").await);
    assert!(!exists(fs.as_ref(), "/root/sub/new.rs").await);
}

#[gpui::test]
async fn test_between_windows(cx: &mut TestAppContext) {
    let (fs, _project, _workspace) = setup(cx).await;
    fs.insert_tree("/other", json!({ "o.rs": "fn o() {}" }))
        .await;
    let other = project::Project::test(fs.clone(), [Path::new("/other")], cx).await;
    cx.add_window(|window, cx| workspace::MultiWorkspace::test_new(other.clone(), window, cx));
    cx.run_until_parked();

    let windows = "in different Lathe windows";
    expect_refused(copy("/root/a.rs", "/other/a.rs", false), windows, cx).await;
    expect_refused(rename("/root/a.rs", "/other/a.rs", false), windows, cx).await;
    assert!(!exists(fs.as_ref(), "/other/a.rs").await);
    assert!(exists(fs.as_ref(), "/root/a.rs").await);
}

#[gpui::test]
async fn test_hard_links(cx: &mut TestAppContext) {
    let (fs, _project, _workspace) = setup(cx).await;
    fs.set_hard_link_count(Path::new("/root/notes.md"), 2);

    let links = "hard links";
    expect_refused(copy("notes.md", "copied.md", false), links, cx).await;
    expect_refused(create("notes.md", "x", true), links, cx).await;
    expect_refused(copy("a.rs", "notes.md", true), links, cx).await;
    expect_refused(rename("a.rs", "notes.md", true), links, cx).await;
    assert_eq!(
        fs.load(Path::new("/root/notes.md")).await.unwrap(),
        "TODO: notes"
    );
}

#[gpui::test]
async fn test_unscanned_folders_inside(cx: &mut TestAppContext) {
    let (fs, _project, _workspace) = setup(cx).await;
    fs.insert_tree(
        "/root",
        json!({
            "subrepo": { ".git": { "HEAD": "ref" }, "lib.rs": "" },
            "kept": { "excluded": { "file.txt": "" }, "other.rs": "" },
        }),
    )
    .await;
    cx.update(|cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.project.worktree.file_scan_exclusions =
                    Some(settings::SplicingVec::from(vec![
                        "**/.git".to_string(),
                        "kept/excluded".to_string(),
                    ]));
            });
        });
    });
    cx.run_until_parked();

    expect_refused(delete("subrepo", true), "move it to the trash instead", cx).await;
    assert!(exists(fs.as_ref(), "/root/subrepo/.git/HEAD").await);
    expect_refused(
        rename("kept", "moved", false),
        "change whether Lathe scans",
        cx,
    )
    .await;
    assert!(exists(fs.as_ref(), "/root/kept/excluded/file.txt").await);

    // Still excluded where it goes, so moving it is fine.
    run(rename("subrepo", "elsewhere", false), cx)
        .await
        .unwrap();
    assert!(exists(fs.as_ref(), "/root/elsewhere/.git/HEAD").await);
    run(delete("elsewhere", false), cx).await.unwrap();
    assert!(!exists(fs.as_ref(), "/root/elsewhere").await);
}

#[gpui::test]
async fn test_unscanned_folders_ignore_letter_case(cx: &mut TestAppContext) {
    let (fs, project, _workspace) = setup(cx).await;
    fs.insert_tree(
        "/three",
        json!({
            "subrepo": { ".GIT": { "HEAD": "ref" } },
            "kept": { "excluded": { "file.txt": "" } },
        }),
    )
    .await;
    fs.set_case_sensitive(false);
    cx.update(|cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.project.worktree.file_scan_exclusions =
                    Some(settings::SplicingVec::from(vec![
                        "**/.git".to_string(),
                        "kept/excluded".to_string(),
                    ]));
            });
        });
    });
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree("/three", true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();

    // A name the extension passes in another case, which this fake disk
    // can't open, is judged by the same check.
    let three = project.read_with(cx, |project, cx| {
        project
            .worktrees(cx)
            .find(|worktree| worktree.read(cx).abs_path().as_ref() == Path::new("/three"))
            .unwrap()
    });
    three.read_with(cx, |worktree, _| {
        assert!(is_excluded(worktree, &RelPath::new_test("KEPT/excluded")));
        assert!(is_excluded(worktree, &RelPath::new_test("subrepo/.GIT")));
        assert!(!is_excluded(worktree, &RelPath::new_test("moved/excluded")));
    });

    expect_refused(
        delete("/three/subrepo", true),
        "move it to the trash instead",
        cx,
    )
    .await;
    assert!(exists(fs.as_ref(), "/three/subrepo/.GIT/HEAD").await);
    // Still excluded under the new name, on a disk that ignores case.
    run(rename("/three/kept", "/three/KEPT", false), cx)
        .await
        .unwrap();
    assert!(exists(fs.as_ref(), "/three/KEPT/excluded/file.txt").await);
}
