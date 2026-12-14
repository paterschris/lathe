use std::path::{Path, PathBuf};

use extension_host::wasm_host::lathe::LatheFileEdit;
use fs::Fs;
use gpui::TestAppContext;
use project::Project;
use serde_json::json;
use workspace::MultiWorkspace;

use super::super::edit::apply_edit;
use super::super::read::find_files;

use super::{active_tab, read, setup, tab_paths};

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

    // Saving would write the user's unsaved changes too, so it's refused,
    // along with the rest of the call.
    let error = apply(
        vec![
            edit("sub/c.rs", None, 0..0, "// x\n"),
            edit("b.rs", None, 0..0, "// saved\n"),
        ],
        true,
        cx,
    )
    .await
    .expect_err("saving a dirty file");
    assert!(
        format!("{error:#}").contains("unsaved changes"),
        "{error:#}"
    );
    cx.run_until_parked();
    assert_eq!(read("b.rs", cx).await.unwrap().text, "// DONE: b\n");
    assert_eq!(read("sub/c.rs", cx).await.unwrap().text, "fn c() {}");

    // Saving writes the file, CRLF and all.
    fs.insert_file("/root/crlf.rs", b"// a\r\n".to_vec()).await;
    cx.run_until_parked();
    apply(vec![edit("crlf.rs", None, 0..0, "// saved\n")], true, cx)
        .await
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        fs.load(Path::new("/root/crlf.rs")).await.unwrap(),
        "// saved\r\n// a\r\n"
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
