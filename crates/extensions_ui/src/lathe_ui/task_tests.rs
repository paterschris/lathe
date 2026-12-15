use super::ui_delegate::spawn_in_terminal;
use super::*;
use crate::lathe_editor::ExtensionBufferDelegate;
use extension_host::wasm_host::lathe::LatheEditorDelegate as _;
use fs::FakeFs;
use gpui::TestAppContext;
use serde_json::json;
use settings::SettingsStore;
use std::path::{Path, PathBuf};

#[test]
fn test_spawn_in_terminal_conversion() {
    let spawn = spawn_in_terminal(
        TaskSpec {
            label: "Run On Save: cargo fmt".into(),
            command: "cargo".into(),
            args: vec!["fmt".into(), "--".into(), "src/main.rs".into()],
            cwd: None,
            env: vec![("RUST_LOG".into(), "info".into())],
            reveal: TaskReveal::Never,
        },
        Some(PathBuf::from("/project")),
    );
    assert_eq!(spawn.label, "Run On Save: cargo fmt");
    assert_eq!(spawn.full_label, "Run On Save: cargo fmt");
    assert_eq!(spawn.command.as_deref(), Some("cargo"));
    assert_eq!(spawn.command_label, "cargo fmt -- src/main.rs");
    assert_eq!(spawn.cwd.as_deref(), Some(Path::new("/project")));
    assert_eq!(spawn.env.get("RUST_LOG").map(String::as_str), Some("info"));
    assert_eq!(spawn.reveal, task::RevealStrategy::Never);
    assert!(
        !spawn.allow_concurrent_runs,
        "a rerun waits for the previous one"
    );
    assert!(!spawn.use_new_terminal, "a rerun reuses the terminal");
    assert_eq!(
        spawn.id,
        spawn_in_terminal(
            TaskSpec {
                label: "Run On Save: cargo fmt".into(),
                command: "other".into(),
                args: vec![],
                cwd: None,
                env: vec![],
                reveal: TaskReveal::Always,
            },
            None,
        )
        .id,
        "the same label maps to the same task id"
    );
}

#[gpui::test]
async fn test_snapshot_file_location(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
    });
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/work/app", json!({ "src": { "main.rs": "fn main() {}" } }))
        .await;
    let project = Project::test(fs.clone(), [Path::new("/work/app")], cx).await;
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/work/app/src/main.rs", cx)
        })
        .await
        .unwrap();

    let delegate =
        ExtensionBufferDelegate::new(buffer.downgrade(), ExtensionEditedBuffers::default());
    let snapshot = delegate.snapshot(&mut cx.to_async()).unwrap().unwrap();
    assert_eq!(snapshot.path.as_deref(), Some("src/main.rs"));
    assert_eq!(snapshot.abs_path.as_deref(), Some("/work/app/src/main.rs"));
    assert_eq!(snapshot.worktree_root.as_deref(), Some("/work/app"));

    let scratch = cx.new(|cx| Buffer::local("scratch", cx));
    let delegate =
        ExtensionBufferDelegate::new(scratch.downgrade(), ExtensionEditedBuffers::default());
    let snapshot = delegate.snapshot(&mut cx.to_async()).unwrap().unwrap();
    assert_eq!(
        (snapshot.path, snapshot.abs_path, snapshot.worktree_root),
        (None, None, None)
    );
}
