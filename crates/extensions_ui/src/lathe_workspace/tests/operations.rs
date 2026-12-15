mod refusals;

use std::path::{Path, PathBuf};

use anyhow::Result;
use extension_host::wasm_host::lathe::{LatheFileLocation, LatheFileOperation};
use fs::Fs;
use gpui::TestAppContext;
use serde_json::json;

use super::super::operations::{MAX_CHECKED_ENTRIES, file_operation};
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
    // Through a folder that doesn't exist yet, under the outside link.
    expect_refused(
        create("outdir/new/deep.rs", "x", false),
        "not inside its folder",
        cx,
    )
    .await;
    expect_refused(
        create_folder("outdir/new/deeper"),
        "not inside its folder",
        cx,
    )
    .await;
    expect_refused(
        copy("a.rs", "outdir/new/copied.rs", false),
        "not inside its folder",
        cx,
    )
    .await;
    expect_refused(
        rename("b.rs", "outdir/new/b.rs", false),
        "not inside its folder",
        cx,
    )
    .await;
    assert!(!exists(fs.as_ref(), "/outside/new").await);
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
    // A move that fails leaves the file it would have replaced in place.
    fs.set_rename_error("/root/src/main.rs", "simulated failure".into());
    expect_refused(rename("src/main.rs", "b.rs", true), "simulated failure", cx).await;
    assert_eq!(
        fs.load(Path::new("/root/b.rs")).await.unwrap(),
        "TODO: notes"
    );
    assert!(exists(fs.as_ref(), "/root/src/main.rs").await);
    assert!(!exists(fs.as_ref(), "/root/.b.rs.lathe-replaced-0").await);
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

    // A folder too big to check in reasonable time is refused.
    let many = (0..=MAX_CHECKED_ENTRIES)
        .map(|index| (format!("{index}.txt"), json!("")))
        .collect::<serde_json::Map<_, _>>();
    fs.insert_tree("/root/many", serde_json::Value::Object(many))
        .await;
    cx.run_until_parked();
    expect_refused(delete("many", false), "too many to check", cx).await;
    assert!(exists(fs.as_ref(), "/root/many/0.txt").await);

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
