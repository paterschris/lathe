use super::*;

#[test]
fn copied_databases_leave_zeds_identity_behind() {
    let fixture = Fixture::new();
    let kv_store = "CREATE TABLE kv_store (key TEXT PRIMARY KEY, value TEXT NOT NULL)";
    let stable = fixture
        .roots
        .legacy_data
        .join(database_relative_path("stable"));
    create_database(
        &stable,
        &[
            kv_store,
            "INSERT INTO kv_store VALUES ('installation_id', 'zed-installation')",
            "INSERT INTO kv_store VALUES ('device_id', 'zed-device')",
            "INSERT INTO kv_store VALUES ('restore_window', 'kept')",
        ],
    );
    let global = fixture
        .roots
        .legacy_data
        .join(database_relative_path("global"));
    create_database(
        &global,
        &[
            kv_store,
            "INSERT INTO kv_store VALUES ('system_id', 'zed-system')",
            "INSERT INTO kv_store VALUES ('theme_installed', 'kept')",
        ],
    );
    let threads = fixture.roots.legacy_data.join("threads/threads.db");
    create_database(&threads, &["CREATE TABLE threads (id INTEGER)"]);
    let before = legacy_snapshot(&fixture);

    fixture.import();

    let keys = |path: &Path| {
        let database =
            sqlite::Database::open(path, sqlite::OpenMode::ReadOnly).expect("open database");
        let mut keys = Vec::new();
        database
            .query("SELECT key FROM kv_store ORDER BY key", |row| {
                keys.push(row.text(0))
            })
            .expect("query");
        keys
    };
    assert_eq!(
        keys(&fixture.roots.data.join(database_relative_path("stable"))),
        ["restore_window"]
    );
    assert_eq!(
        keys(&fixture.roots.data.join(database_relative_path("global"))),
        ["theme_installed"]
    );
    assert_eq!(
        count_rows(&fixture.roots.data.join("threads/threads.db"), "threads"),
        0
    );
    // Zed keeps its own identity.
    assert_eq!(
        keys(&stable),
        ["device_id", "installation_id", "restore_window"]
    );
    assert_eq!(keys(&global), ["system_id", "theme_installed"]);
    assert_eq!(legacy_snapshot(&fixture), before);
}

fn kv_value(path: &Path, key: &str) -> Option<String> {
    let database = sqlite::Database::open(path, sqlite::OpenMode::ReadOnly).expect("open database");
    let mut value = None;
    database
        .query(
            &format!("SELECT value FROM kv_store WHERE key = '{key}'"),
            |row| value = Some(row.text(0)),
        )
        .expect("query");
    value
}

#[test]
fn stable_refresh_keeps_lathes_own_identity() {
    let fixture = Fixture::new();
    let kv_store = "CREATE TABLE kv_store (key TEXT PRIMARY KEY, value TEXT NOT NULL)";
    let relative = database_relative_path("global");
    let zed_global = fixture.roots.legacy_data.join(&relative);
    create_database(
        &zed_global,
        &[
            kv_store,
            "INSERT INTO kv_store VALUES ('system_id', 'zed-system')",
        ],
    );
    fixture.import_as("beta");

    // Lathe Beta's first launch gives its copy an identity of its own.
    let lathe_global = fixture.roots.data.join(&relative);
    create_database(
        &lathe_global,
        &["INSERT INTO kv_store VALUES ('system_id', 'lathe-system')"],
    );
    // Lathe Stable, still on Zed's folders, keeps writing Zed's copy after that.
    create_database(
        &zed_global,
        &["INSERT INTO kv_store VALUES ('theme_installed', 'new')"],
    );
    let later = SystemTime::now() + Duration::from_secs(60);
    fs::File::options()
        .write(true)
        .open(&zed_global)
        .and_then(|file| file.set_modified(later))
        .expect("set mtime");
    remove_if_exists(&path_with_suffix(&zed_global, "-wal")).expect("remove wal");

    fixture.import_as("stable");

    assert_eq!(
        kv_value(&lathe_global, "theme_installed").as_deref(),
        Some("new")
    );
    assert_eq!(
        kv_value(&lathe_global, "system_id").as_deref(),
        Some("lathe-system")
    );
    assert_eq!(
        kv_value(&zed_global, "system_id").as_deref(),
        Some("zed-system")
    );
}

#[test]
fn retried_import_keeps_the_identity_lathe_already_made() {
    let fixture = Fixture::new();
    let kv_store = "CREATE TABLE kv_store (key TEXT PRIMARY KEY, value TEXT NOT NULL)";
    let relative = database_relative_path("stable");
    create_database(
        &fixture.roots.legacy_data.join(&relative),
        &[
            kv_store,
            "INSERT INTO kv_store VALUES ('installation_id', 'zed-installation')",
            "INSERT INTO kv_store VALUES ('restore_window', 'from-zed')",
        ],
    );
    let key = database_key("stable");
    let mut marker = Marker::default();
    marker.attempts.insert(key.clone(), 1);
    fs::create_dir_all(&fixture.roots.data).expect("create data dir");
    marker
        .save(&fixture.roots.data.join(MARKER_FILE_NAME))
        .expect("save marker");
    // The launch after the failed attempt made and reported its own ID.
    let destination = fixture.roots.data.join(&relative);
    create_database(
        &destination,
        &[
            kv_store,
            "INSERT INTO kv_store VALUES ('installation_id', 'lathe-installation')",
        ],
    );

    fixture.import();

    assert!(fixture.marker().completed.contains(&key));
    assert_eq!(
        kv_value(&destination, "installation_id").as_deref(),
        Some("lathe-installation")
    );
    assert_eq!(
        kv_value(&destination, "restore_window").as_deref(),
        Some("from-zed")
    );
}
