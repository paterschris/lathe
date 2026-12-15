use super::*;
use crate::lathe_editor::ExtensionBufferDelegate;
use collections::HashSet;
use extension_host::extension_settings::ExtensionSettings;
use extension_host::wasm_host::lathe::LatheEditorDelegate as _;
use fs::FakeFs;
use gpui::TestAppContext;
use project::trusted_worktrees::{self, DbTrustedPaths, PathTrust, TrustedWorktrees};
use serde_json::json;
use settings::{Settings as _, SettingsLocation, SettingsStore};
use std::path::Path;

fn run_on_save_settings(
    delegate: &ExtensionBufferDelegate,
    cx: &mut TestAppContext,
) -> Option<serde_json::Value> {
    let location = delegate.settings_location(&mut cx.to_async());
    cx.update(|cx| {
        let location = location
            .as_ref()
            .map(|(worktree_id, path)| SettingsLocation {
                worktree_id: *worktree_id,
                path: path.as_ref(),
            });
        ExtensionSettings::get(location, cx)
            .extension_settings
            .get("run-on-save")
            .cloned()
    })
}

#[gpui::test]
async fn test_project_extension_settings_need_trust(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        ExtensionSettings::register(cx);
        trusted_worktrees::init(DbTrustedPaths::default(), cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content
                    .project
                    .extension_settings
                    .insert("run-on-save".into(), json!({ "rules": ["from user"] }));
            });
        });
    });

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/project",
        json!({
            ".zed": {
                "settings.json": r#"{ "extension_settings": { "run-on-save": { "rules": ["from project"] } } }"#,
            },
            "notes.md": "hello",
        }),
    )
    .await;
    let project = Project::test_with_worktree_trust(fs.clone(), [Path::new("/project")], cx).await;
    cx.run_until_parked();
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/project/notes.md", cx)
        })
        .await
        .unwrap();
    let delegate =
        ExtensionBufferDelegate::new(buffer.downgrade(), ExtensionEditedBuffers::default());

    assert_eq!(
        run_on_save_settings(&delegate, cx),
        Some(json!({ "rules": ["from user"] })),
        "an untrusted project's settings file is not applied"
    );

    let worktree_store = project.read_with(cx, |project, _| project.worktree_store());
    let worktree_id = worktree_store.read_with(cx, |store, cx| {
        store.worktrees().next().unwrap().read(cx).id()
    });
    let trusted = cx.update(|cx| TrustedWorktrees::try_get_global(cx).unwrap());
    trusted.update(cx, |trusted, cx| {
        trusted.trust(
            &worktree_store,
            HashSet::from_iter([PathTrust::Worktree(worktree_id)]),
            cx,
        )
    });
    cx.run_until_parked();

    assert_eq!(
        run_on_save_settings(&delegate, cx),
        Some(json!({ "rules": ["from project"] })),
        "once trusted, the project's value overrides the user's for its files"
    );

    let scratch = cx.new(|cx| Buffer::local("scratch", cx));
    let scratch_delegate =
        ExtensionBufferDelegate::new(scratch.downgrade(), ExtensionEditedBuffers::default());
    assert_eq!(
        run_on_save_settings(&scratch_delegate, cx),
        Some(json!({ "rules": ["from user"] })),
        "buffers outside the project only see the user's settings"
    );
}
