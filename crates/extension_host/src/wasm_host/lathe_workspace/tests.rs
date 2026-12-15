use super::*;
use LatheFileChangeKind::*;

#[test]
fn test_change_kind_merging() {
    assert_eq!(Created.then(Changed), Some(Created));
    assert_eq!(Created.then(Deleted), None);
    assert_eq!(Deleted.then(Created), Some(Changed));
    assert_eq!(Changed.then(Deleted), Some(Deleted));
    assert_eq!(Changed.then(Changed), Some(Changed));
}

fn change(path: &str, kind: LatheFileChangeKind) -> LatheFileChange {
    LatheFileChange {
        location: LatheFileLocation {
            abs_path: format!("/root/{path}"),
            path: path.into(),
            folder: "/root".into(),
        },
        kind,
    }
}

#[test]
fn test_pending_file_changes() {
    let mut pending = PendingFileChanges::default();
    assert!(pending.is_empty());
    pending.push(change("b.rs", Created));
    pending.push(change("b.rs", Changed));
    pending.push(change("a.rs", Created));
    pending.push(change("a.rs", Deleted));
    pending.push(change("c.rs", Changed));
    let (changes, truncated) = pending.into_batch();
    assert!(!truncated);
    assert_eq!(
        changes,
        vec![change("b.rs", Created), change("c.rs", Changed)]
    );

    let mut pending = PendingFileChanges::default();
    for index in 0..MAX_FILE_CHANGES + 5 {
        pending.push(change(&format!("{index:05}.rs"), Changed));
    }
    // A file already listed still merges once the batch is full.
    pending.push(change("00000.rs", Deleted));
    let (changes, truncated) = pending.into_batch();
    assert!(truncated);
    assert_eq!(changes.len(), MAX_FILE_CHANGES);
    assert_eq!(changes[0], change("00000.rs", Deleted));
}

#[test]
fn test_workspace_globs() {
    let globs = |globs: &[&str]| {
        WorkspaceGlobs::new(
            &globs
                .iter()
                .map(|glob| glob.to_string())
                .collect::<Vec<_>>(),
        )
        .unwrap()
    };
    let toml = globs(&["src/*.toml"]);
    assert!(toml.is_match("src/a.toml"));
    assert!(!toml.is_match("src/a/b.toml"));
    let rust = globs(&["**/*.rs"]);
    assert!(rust.is_match("main.rs"));
    assert!(rust.is_match("crates/foo/src/main.rs"));
    // A plain path is a glob like any other, not a prefix or suffix.
    assert!(!globs(&["src"]).is_match("src/main.rs"));
    assert!(!globs(&["main.rs"]).is_match("crates/foo/src/main.rs"));
    assert!(globs(&["src/**"]).is_match("src/a/b.rs"));
    // `\\` escapes everywhere.
    assert!(globs(&["\\*.rs"]).is_match("*.rs"));
    assert!(!globs(&["\\*.rs"]).is_match("a.rs"));
    assert!(WorkspaceGlobs::new(&["[".to_string()]).is_err());
}

#[test]
fn test_validate_file_edits() {
    let edit = |path: &str| LatheFileEdit {
        path: path.into(),
        version: None,
        edits: vec![(0..0, "x".into())],
    };
    assert!(validate_file_edits(&[edit("a.rs")]).is_ok());
    assert!(validate_file_edits(&[]).is_err());
    assert!(validate_file_edits(&[edit("")]).is_err());
    assert!(validate_file_edits(&vec![edit("a.rs"); MAX_EDITED_FILES + 1]).is_err());
}

#[test]
fn test_validate_file_operations() {
    assert!(
        LatheFileOperation::CreateFile {
            path: "a.rs".into(),
            text: String::new(),
            overwrite: false,
        }
        .validate()
        .is_ok()
    );
    assert!(
        LatheFileOperation::CreateFile {
            path: "a.rs".into(),
            text: "x".repeat(MAX_FILE_BYTES + 1),
            overwrite: false,
        }
        .validate()
        .is_err()
    );
    assert!(
        LatheFileOperation::Rename {
            source: "a.rs".into(),
            target: String::new(),
            overwrite: false,
        }
        .validate()
        .is_err()
    );
    assert!(
        LatheFileOperation::Delete {
            path: String::new(),
            permanently: false,
        }
        .validate()
        .is_err()
    );
}

#[test]
fn test_watch_files_rules() {
    let mut state = LatheState::default();
    assert!(watch_files(&mut state, vec!["**/*.rs".into()]).is_err());
    state.initializing = true;
    assert!(watch_files(&mut state, Vec::new()).is_err());
    assert!(watch_files(&mut state, vec!["[".into()]).is_err());
    assert!(watch_files(&mut state, vec!["**/*.rs".into()]).is_ok());
    assert_eq!(state.file_watch_globs, Some(vec!["**/*.rs".to_string()]));
}
