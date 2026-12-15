use std::path::{Path, PathBuf};

use fs::Fs;
use gpui::{TestAppContext, UpdateGlobal as _};
use serde_json::json;
use util::rel_path::RelPath;

use super::super::super::operations::is_excluded;
use super::super::{read, setup};
use super::{copy, create, create_folder, delete, exists, expect_refused, rename, run};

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
    expect_refused(rename("alias.rs", "a.rs", true), "is what", cx).await;
    // Nor is a link to a link to it.
    fs.insert_symlink("/root/link2", PathBuf::from("/root/a.rs"))
        .await;
    fs.insert_symlink("/root/link1", PathBuf::from("link2"))
        .await;
    cx.run_until_parked();
    expect_refused(rename("link1", "link2", true), "is what", cx).await;
    expect_refused(rename("link1", "a.rs", true), "is what", cx).await;
    assert!(fs.trashed_paths().is_empty());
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
    // Nor copied out through a symlink to a file in it.
    fs.insert_symlink("/root/head-link", PathBuf::from("/root/.git/HEAD"))
        .await;
    cx.run_until_parked();
    expect_refused(
        copy("/root/head-link", "/root/copied.txt", false),
        scanned,
        cx,
    )
    .await;
    assert!(!exists(fs.as_ref(), "/root/copied.txt").await);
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
        json!({ "sub": { "d.rs": "fn d() {}" }, "only": {}, "a.rs": {}, ".env": "X=1" }),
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
    // Something that's in both folders is refused too, rather than changed
    // in whichever comes first.
    let both = "is in more than one folder open in the window";
    expect_refused(delete("sub", false), both, cx).await;
    expect_refused(rename("sub", "renamed", false), both, cx).await;
    // A private path is refused as private whether it's in both folders,
    // one, or neither, so the answer says nothing about which.
    expect_refused(delete(".env", false), "is private", cx).await;
    expect_refused(delete("sub/.env", false), "is private", cx).await;
    expect_refused(delete("nowhere/.env", false), "is private", cx).await;
    let edit = super::super::super::edit::apply_edit(
        vec![extension_host::wasm_host::lathe::LatheFileEdit {
            path: "a.rs".into(),
            version: None,
            edits: vec![(0..0, "x".into())],
        }],
        true,
        None,
        &mut cx.to_async(),
    );
    let error = edit.await.expect_err("editing a path in both folders");
    assert!(format!("{error:#}").contains(both), "{error:#}");
    assert!(exists(fs.as_ref(), "/root/sub/c.rs").await);
    assert_eq!(
        read("/root/a.rs", cx).await.unwrap().text,
        "fn a() {}\n// TODO: a\n"
    );
    // Moves stay within one folder.
    expect_refused(
        rename("/root/b.rs", "/two/b.rs", false),
        "in different open folders",
        cx,
    )
    .await;
    assert!(exists(fs.as_ref(), "/root/b.rs").await);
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
