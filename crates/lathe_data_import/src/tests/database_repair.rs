use super::*;

fn shared_database_statements() -> Vec<&'static str> {
    vec![
        "CREATE TABLE migrations (domain TEXT, step INTEGER, migration TEXT)",
        "CREATE TABLE workspaces (workspace_id INTEGER, collab_account_id TEXT, identity_paths TEXT)",
        "INSERT INTO workspaces VALUES (1, NULL, '/project')",
        "INSERT INTO migrations VALUES ('WorkspaceDb', 0, 'CREATE TABLE workspaces (workspace_id INTEGER);')",
        "INSERT INTO migrations VALUES ('WorkspaceDb', 1, 'ALTER TABLE
  workspaces
ADD
  COLUMN collab_account_id TEXT DEFAULT NULL;')",
        "INSERT INTO migrations VALUES ('WorkspaceDb', 2, 'ALTER TABLE workspaces ADD COLUMN identity_paths TEXT;')",
        "INSERT INTO migrations VALUES ('WorkspaceDb', 3, 'ALTER TABLE workspaces ADD COLUMN native_window_state BLOB;')",
        "INSERT INTO migrations VALUES ('ThreadMetadataDb', 0, 'CREATE TABLE sidebar_threads (id TEXT);')",
        "INSERT INTO migrations VALUES ('ThreadMetadataDb', 1, 'ALTER TABLE sidebar_threads ADD COLUMN workspace_id INTEGER;')",
        "INSERT INTO migrations VALUES ('RecentFilesDb', 0, 'CREATE TABLE recent_files (path TEXT);')",
    ]
}

#[test]
fn repairs_zed_database_after_copying_it() {
    let fixture = Fixture::new();
    let relative = database_relative_path("stable");
    let zed_database = fixture.roots.legacy_data.join(&relative);
    create_database(&zed_database, &shared_database_statements());

    let report = fixture.import();

    // Lathe's copy keeps Lathe's rows.
    let lathe_database = fixture.roots.data.join(&relative);
    assert_eq!(migration_rows(&lathe_database, "WorkspaceDb").len(), 4);
    // Zed's copy is back to upstream's list, renumbered, with data intact.
    assert_eq!(
        migration_rows(&zed_database, "WorkspaceDb"),
        vec![
            (
                0,
                "CREATE TABLE workspaces (workspace_id INTEGER);".to_string()
            ),
            (
                1,
                "ALTER TABLE workspaces ADD COLUMN identity_paths TEXT;".to_string()
            ),
            (
                2,
                "ALTER TABLE workspaces ADD COLUMN native_window_state BLOB;".to_string()
            ),
        ]
    );
    assert_eq!(migration_rows(&zed_database, "ThreadMetadataDb").len(), 1);
    assert_eq!(migration_rows(&zed_database, "RecentFilesDb").len(), 1);
    assert_eq!(count_rows(&zed_database, "workspaces"), 1);
    let backup = path_with_suffix(&zed_database, ".before-lathe-repair");
    assert_eq!(migration_rows(&backup, "WorkspaceDb").len(), 4);
    assert!(fixture.marker().completed.contains(&repair_key("stable")));
    assert!(
        report
            .messages
            .iter()
            .any(|(_, message)| message.contains("repaired stock Zed's stable database"))
    );
}

#[test]
fn repair_leaves_healthy_zed_database_alone() {
    let fixture = Fixture::new();
    let zed_database = fixture
        .roots
        .legacy_data
        .join(database_relative_path("stable"));
    create_database(
        &zed_database,
        &[
            "CREATE TABLE migrations (domain TEXT, step INTEGER, migration TEXT)",
            "INSERT INTO migrations VALUES ('WorkspaceDb', 0, 'CREATE TABLE workspaces (workspace_id INTEGER);')",
        ],
    );
    let before = legacy_snapshot(&fixture);

    fixture.import();

    assert_eq!(legacy_snapshot(&fixture), before);
}

#[test]
fn each_channel_copies_and_repairs_only_its_own_scope() {
    let fixture = Fixture::new();
    let beta = fixture
        .roots
        .legacy_data
        .join(database_relative_path("beta"));
    let stable = fixture
        .roots
        .legacy_data
        .join(database_relative_path("stable"));
    let preview = fixture
        .roots
        .legacy_data
        .join(database_relative_path("preview"));
    create_database(&beta, &shared_database_statements());
    create_database(&stable, &shared_database_statements());
    create_database(&preview, &shared_database_statements());
    let lathe_copy = |scope| fixture.roots.data.join(database_relative_path(scope));

    // An older Lathe Stable still uses Zed's 0-stable, so Beta leaves it
    // alone.
    fixture.import_as("beta");
    assert_eq!(migration_rows(&lathe_copy("beta"), "WorkspaceDb").len(), 4);
    assert_eq!(
        migration_rows(&lathe_copy("preview"), "WorkspaceDb").len(),
        4
    );
    assert!(!lathe_copy("stable").exists());
    assert_eq!(migration_rows(&stable, "WorkspaceDb").len(), 4);
    assert_eq!(migration_rows(&preview, "WorkspaceDb").len(), 3);
    // Zed never opens 0-beta, and an older Lathe Beta may still use it.
    assert_eq!(migration_rows(&beta, "WorkspaceDb").len(), 4);

    fixture.import_as("stable");
    assert_eq!(
        migration_rows(&lathe_copy("stable"), "WorkspaceDb").len(),
        4
    );
    assert_eq!(migration_rows(&stable, "WorkspaceDb").len(), 3);
    assert_eq!(migration_rows(&beta, "WorkspaceDb").len(), 4);
}

#[test]
fn stable_redoes_stable_scope_imported_by_beta_1_11_0() {
    let fixture = Fixture::new();
    let stable = fixture
        .roots
        .legacy_data
        .join(database_relative_path("stable"));
    create_database(&stable, &shared_database_statements());
    let lathe_copy = fixture.roots.data.join(database_relative_path("stable"));
    create_database(&lathe_copy, &["CREATE TABLE stale (id INTEGER)"]);
    Marker {
        completed: ["db/0-stable", "repair_zed_db/0-stable"]
            .into_iter()
            .map(String::from)
            .collect(),
        ..Marker::default()
    }
    .save(&fixture.roots.data.join(MARKER_FILE_NAME))
    .expect("save marker");

    fixture.import_as("stable");

    assert_eq!(migration_rows(&lathe_copy, "WorkspaceDb").len(), 4);
    assert_eq!(migration_rows(&stable, "WorkspaceDb").len(), 3);
}
