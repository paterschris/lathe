use std::path::Path;
use std::sync::Arc;

use extension_host::wasm_host::lathe::LatheFileChangeKind;
use fs::Fs;
use gpui::TestAppContext;
use project::PathChange;

use super::super::watch::EligibleFiles;

use super::setup;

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
async fn test_tracking_starts_on_first_change(cx: &mut TestAppContext) {
    let (fs, project, _workspace) = setup(cx).await;
    let seen_handle = Arc::new(parking_lot::Mutex::new(
        Vec::<(String, LatheFileChangeKind)>::new(),
    ));
    // Nothing tracked up front, as when no extension watched until now.
    let mut eligible = EligibleFiles::default();
    let _subscription = cx.update({
        let seen = seen_handle.clone();
        |cx| {
            cx.subscribe(&project, move |project, event, cx| {
                if let project::Event::WorktreeUpdatedEntries(worktree_id, changes) = event {
                    let Some(worktree) = project.read(cx).worktree_for_id(*worktree_id, cx) else {
                        return;
                    };
                    let worktree = worktree.read(cx);
                    if !eligible.has(*worktree_id) {
                        eligible.resync_before(worktree, Path::new("/root"), changes);
                    }
                    let changes = eligible.apply(worktree, Path::new("/root"), changes);
                    for change in changes {
                        seen.lock().push((change.location.path, change.kind));
                    }
                }
            })
        }
    });

    fs.insert_file("/root/new.rs", b"new".to_vec()).await;
    cx.run_until_parked();
    assert_eq!(
        std::mem::take(&mut *seen_handle.lock()),
        vec![("new.rs".to_string(), LatheFileChangeKind::Created)],
        "a file added in the first batch is still created"
    );

    fs.remove_file(Path::new("/root/b.rs"), Default::default())
        .await
        .unwrap();
    fs.remove_file(Path::new("/root/.env"), Default::default())
        .await
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        std::mem::take(&mut *seen_handle.lock()),
        vec![("b.rs".to_string(), LatheFileChangeKind::Deleted)],
        "once tracking, deletions are checked as before"
    );
}
