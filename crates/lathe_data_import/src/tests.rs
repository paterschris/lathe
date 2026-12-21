use super::*;
use std::time::UNIX_EPOCH;

mod database_repair;
mod linux_relocation;

struct Fixture {
    _root: tempfile::TempDir,
    roots: Roots,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("temp dir");
        let path = root.path();
        let roots = Roots {
            legacy_config: path.join("config/zed"),
            legacy_data: path.join("data/Zed"),
            config: path.join("config/lathe"),
            data: path.join("data/Lathe"),
        };
        Self { _root: root, roots }
    }

    fn write_legacy_config(&self, relative: &str, contents: &str) {
        write(&self.roots.legacy_config.join(relative), contents);
    }

    fn write_legacy_data(&self, relative: &str, contents: &str) {
        write(&self.roots.legacy_data.join(relative), contents);
    }

    fn import(&self) -> ImportReport {
        self.import_as("stable")
    }

    fn import_as(&self, release_channel: &str) -> ImportReport {
        let mut report = ImportReport::default();
        import(&self.roots, release_channel, &mut report).expect("import");
        report
    }

    fn marker(&self) -> Marker {
        Marker::load(&self.roots.data.join(MARKER_FILE_NAME))
            .expect("marker readable")
            .expect("marker exists")
    }
}

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
    fs::write(path, contents).expect("write");
}

/// Every file under `root` with its size, modification time and contents,
/// excluding SQLite's own `-wal`/`-shm` files, which any reader may create.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (u64, u128, Vec<u8>)> {
    fn walk(path: &Path, into: &mut BTreeMap<PathBuf, (u64, u128, Vec<u8>)>) {
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.to_string_lossy();
            if name.ends_with("-wal") || name.ends_with("-shm") {
                continue;
            }
            let metadata = entry.metadata().expect("metadata");
            if metadata.is_dir() {
                walk(&path, into);
            } else {
                let modified = metadata
                    .modified()
                    .expect("mtime")
                    .duration_since(UNIX_EPOCH)
                    .expect("after epoch")
                    .as_nanos();
                let contents = fs::read(&path).expect("read");
                into.insert(path, (metadata.len(), modified, contents));
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(root, &mut files);
    files
}

fn legacy_snapshot(fixture: &Fixture) -> Vec<BTreeMap<PathBuf, (u64, u128, Vec<u8>)>> {
    vec![
        snapshot(&fixture.roots.legacy_config),
        snapshot(&fixture.roots.legacy_data),
    ]
}

fn create_database(path: &Path, statements: &[&str]) {
    fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
    let database =
        sqlite::Database::open(path, sqlite::OpenMode::ReadWriteCreate).expect("open database");
    for statement in statements {
        database.execute(statement).expect("execute");
    }
}

fn migration_rows(path: &Path, domain: &str) -> Vec<(i64, String)> {
    let database = sqlite::Database::open(path, sqlite::OpenMode::ReadOnly).expect("open database");
    let mut rows = Vec::new();
    database
        .query(
            &format!(
                "SELECT step, migration FROM migrations WHERE domain = '{domain}' ORDER BY step"
            ),
            |row| rows.push((row.integer(0), row.text(1))),
        )
        .expect("query");
    rows
}

fn count_rows(path: &Path, table: &str) -> i64 {
    let database = sqlite::Database::open(path, sqlite::OpenMode::ReadOnly).expect("open database");
    let mut count = 0;
    database
        .query(&format!("SELECT COUNT(*) FROM {table}"), |row| {
            count = row.integer(0)
        })
        .expect("query");
    count
}

#[test]
fn nothing_to_import_creates_nothing() {
    let fixture = Fixture::new();
    fixture.import();
    assert!(!fixture.roots.data.exists());
    assert!(!fixture.roots.config.exists());
}

#[test]
fn copies_config_and_data_without_touching_zed() {
    let fixture = Fixture::new();
    fixture.write_legacy_config("settings.json", r#"{"theme": "Lathe"}"#);
    fixture.write_legacy_config("keymap.json", "[]");
    fixture.write_legacy_config("themes/mine.json", "{}");
    fixture.write_legacy_data("extensions/installed/html/extension.toml", "id = 'html'");
    fixture.write_legacy_data("extensions/index.json", "{}");
    fixture.write_legacy_data("extensions/staging/half/file", "x");
    fixture.write_legacy_data("ai_accounts/claude-acp/one/settings.json", "{}");
    fixture.write_legacy_data("node/stable/bin/node", "x");
    let before = legacy_snapshot(&fixture);

    fixture.import();

    assert_eq!(legacy_snapshot(&fixture), before);
    let read = |path: PathBuf| fs::read_to_string(path).expect("copied");
    assert_eq!(
        read(fixture.roots.config.join("settings.json")),
        r#"{"theme": "Lathe"}"#
    );
    assert_eq!(read(fixture.roots.config.join("themes/mine.json")), "{}");
    assert_eq!(
        read(
            fixture
                .roots
                .data
                .join("extensions/installed/html/extension.toml")
        ),
        "id = 'html'"
    );
    assert!(fixture.roots.data.join("extensions/index.json").exists());
    assert!(!fixture.roots.data.join("extensions/staging").exists());
    assert!(!fixture.roots.data.join("ai_accounts").exists());
    assert!(!fixture.roots.data.join("node").exists());
    let marker = fixture.marker();
    assert!(!marker.adopted_existing);
    assert!(marker.completed.contains("config"));
    assert!(marker.attempts.is_empty());
}

#[cfg(target_os = "macos")]
#[test]
fn clones_caches_where_free() {
    let fixture = Fixture::new();
    fixture.write_legacy_data("languages/rust-analyzer/rust-analyzer", "binary");
    let before = legacy_snapshot(&fixture);

    fixture.import();

    assert_eq!(legacy_snapshot(&fixture), before);
    assert_eq!(
        fs::read_to_string(
            fixture
                .roots
                .data
                .join("languages/rust-analyzer/rust-analyzer")
        )
        .expect("cloned"),
        "binary"
    );
}

#[test]
fn existing_lathe_data_is_not_overwritten() {
    let fixture = Fixture::new();
    fixture.write_legacy_config("settings.json", "zed");
    write(&fixture.roots.config.join("settings.json"), "lathe");

    fixture.import();

    assert_eq!(
        fs::read_to_string(fixture.roots.config.join("settings.json")).expect("read"),
        "lathe"
    );
    assert!(fixture.marker().adopted_existing);
}

#[test]
fn runs_once() {
    let fixture = Fixture::new();
    fixture.write_legacy_config("settings.json", "first");
    fixture.import();
    fs::remove_file(fixture.roots.config.join("settings.json")).expect("remove");

    fixture.import();

    assert!(!fixture.roots.config.join("settings.json").exists());
}

#[cfg(unix)]
#[test]
fn failed_items_are_retried_then_given_up() {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Fixture::new();
    fixture.write_legacy_config("settings.json", "{}");
    fixture.write_legacy_data("prompts/prompt.md", "hello");
    let prompts = fixture.roots.legacy_data.join("prompts");
    fs::set_permissions(&prompts, fs::Permissions::from_mode(0o000)).expect("chmod");

    fixture.import();
    let marker = fixture.marker();
    assert!(marker.completed.contains("config"));
    assert_eq!(marker.attempts.get("prompts"), Some(&1));

    fs::set_permissions(&prompts, fs::Permissions::from_mode(0o755)).expect("chmod");
    fixture.import();
    let marker = fixture.marker();
    assert!(marker.completed.contains("prompts"));
    assert!(marker.attempts.is_empty());
    assert_eq!(
        fs::read_to_string(fixture.roots.data.join("prompts/prompt.md")).expect("read"),
        "hello"
    );
}

#[test]
fn stable_catches_up_on_what_it_changed_after_betas_import() {
    let fixture = Fixture::new();
    fixture.write_legacy_config("settings.json", "{ \"theme\": \"old\" }");
    fixture.write_legacy_config("keymap.json", "[]");
    let threads = fixture.roots.legacy_data.join("threads/threads.db");
    create_database(&threads, &["CREATE TABLE threads (id INTEGER)"]);
    fixture.import_as("beta");

    // Lathe Stable, still on Zed's folders, keeps writing after that.
    let later = SystemTime::now() + Duration::from_secs(60);
    fixture.write_legacy_config("settings.json", "{ \"theme\": \"new\" }");
    create_database(&threads, &["INSERT INTO threads VALUES (1)"]);
    for path in [
        fixture.roots.legacy_config.join("settings.json"),
        threads.clone(),
    ] {
        fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_modified(later))
            .expect("set mtime");
    }
    remove_if_exists(&path_with_suffix(&threads, "-wal")).expect("remove wal");

    fixture.import_as("stable");

    let settings = fixture.roots.config.join("settings.json");
    assert_eq!(
        fs::read_to_string(&settings).expect("read"),
        "{ \"theme\": \"new\" }"
    );
    assert_eq!(
        fs::read_to_string(path_with_suffix(
            &settings,
            &format!(".{STABLE_REFRESH_BACKUP_SUFFIX}")
        ))
        .expect("read backup"),
        "{ \"theme\": \"old\" }"
    );
    assert!(
        !path_with_suffix(
            &fixture.roots.config.join("keymap.json"),
            &format!(".{STABLE_REFRESH_BACKUP_SUFFIX}")
        )
        .exists()
    );
    assert_eq!(
        count_rows(&fixture.roots.data.join("threads/threads.db"), "threads"),
        1
    );
    assert!(fixture.marker().completed.contains(STABLE_REFRESH_KEY));
}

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

#[test]
fn database_created_after_a_failed_copy_is_replaced_on_retry() {
    let fixture = Fixture::new();
    let relative = database_relative_path("global");
    create_database(
        &fixture.roots.legacy_data.join(&relative),
        &[
            "CREATE TABLE items (id INTEGER)",
            "INSERT INTO items VALUES (1)",
        ],
    );
    let key = database_key("global");
    let mut marker = Marker::default();
    marker.attempts.insert(key.clone(), 1);
    fs::create_dir_all(&fixture.roots.data).expect("create data dir");
    marker
        .save(&fixture.roots.data.join(MARKER_FILE_NAME))
        .expect("save marker");
    // What Lathe opens when it starts without the import.
    let destination = fixture.roots.data.join(&relative);
    create_database(&destination, &["CREATE TABLE items (id INTEGER)"]);

    fixture.import();

    assert!(fixture.marker().completed.contains(&key));
    assert_eq!(count_rows(&destination, "items"), 1);
    assert!(path_with_suffix(&destination, &format!(".{FAILED_IMPORT_BACKUP_SUFFIX}")).exists());
}

#[test]
fn copies_databases_while_another_connection_is_writing() {
    let fixture = Fixture::new();
    let relative = database_relative_path("stable");
    let source = fixture.roots.legacy_data.join(&relative);
    create_database(
        &source,
        &[
            "PRAGMA journal_mode = WAL",
            "CREATE TABLE items (value TEXT)",
            "INSERT INTO items VALUES ('committed')",
        ],
    );
    let writer = sqlite::Database::open(&source, sqlite::OpenMode::ReadWrite).expect("open writer");
    writer
        .execute("INSERT INTO items VALUES ('also committed')")
        .expect("insert");
    writer.execute("BEGIN").expect("begin");
    writer
        .execute("INSERT INTO items VALUES ('uncommitted')")
        .expect("insert");
    let before = legacy_snapshot(&fixture);

    fixture.import();

    assert_eq!(legacy_snapshot(&fixture), before);
    assert_eq!(count_rows(&fixture.roots.data.join(&relative), "items"), 2);
    writer.execute("ROLLBACK").expect("rollback");
}

#[test]
fn concurrent_imports_copy_once() {
    let fixture = Fixture::new();
    fixture.write_legacy_config("settings.json", "{}");
    fs::create_dir_all(&fixture.roots.data).expect("create");
    let lock = ImportLock::acquire(&fixture.roots.data.join(LOCK_FILE_NAME))
        .expect("lock")
        .expect("acquired");

    let report = fixture.import();

    assert!(!fixture.roots.config.join("settings.json").exists());
    assert!(
        report
            .messages
            .iter()
            .any(|(_, message)| message.contains("another Lathe instance"))
    );
    drop(lock);
    fixture.import();
    assert!(fixture.roots.config.join("settings.json").exists());
}

#[test]
fn missing_account_directories_are_expired() {
    let fixture = Fixture::new();
    let present = fixture.roots.legacy_data.join("ai_accounts/gemini/present");
    fs::create_dir_all(&present).expect("create");
    let index = serde_json::json!({
        "accounts": [
            {"display_name": "present", "config_dir": present, "state": "authenticated"},
            {"display_name": "gone", "config_dir": "/nonexistent/lathe-test", "state": "authenticated"},
            {"display_name": "never signed in", "config_dir": "/nonexistent/other", "state": "created"},
        ],
        "active_id": null,
    });
    fixture.write_legacy_config("ai_accounts.json", &index.to_string());

    let report = fixture.import();

    assert_eq!(report.accounts_needing_sign_in, vec!["gone".to_string()]);
    let copied: serde_json::Value = serde_json::from_slice(
        &fs::read(fixture.roots.config.join("ai_accounts.json")).expect("read"),
    )
    .expect("parse");
    let states: Vec<_> = copied["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .map(|account| account["state"].as_str().expect("state").to_string())
        .collect();
    assert_eq!(states, ["authenticated", "expired", "created"]);
    assert_eq!(
        copied["accounts"][0]["config_dir"],
        serde_json::json!(present)
    );
}

/// New upstream code that hardcodes one of Zed's paths merges cleanly and
/// silently uses Zed's folders. This fails on any such hit that isn't in
/// the reviewed allowlist below. Run it after every upstream sync.
#[test]
fn no_new_hardcoded_zed_paths() {
    const PATTERNS: &[&str] = &[
        "Application Support/Zed",
        "Library/Logs/Zed",
        "Library/Caches/Zed",
        ".config/zed",
        ".local/share/zed",
        "join(\"Zed\")",
        "join(\"zed\")",
        "\"zed:url=",
        "\"Zed.log",
    ];
    // `path:pattern` pairs reviewed and known not to touch local user data:
    // comments, test fixtures, remote-host paths and temp dirs.
    const ALLOWED: &[&str] = &ALLOWED_HARDCODED_ZED_PATHS;

    let crates_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut hits = BTreeSet::new();
    let mut stack = vec![crates_dir.clone()];
    while let Some(directory) = stack.pop() {
        for entry in fs::read_dir(&directory).expect("read crates").flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|name| name != "target") {
                    stack.push(path);
                }
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let Ok(contents) = fs::read_to_string(&path) else {
                continue;
            };
            let relative = path
                .strip_prefix(&crates_dir)
                .expect("under crates")
                .to_string_lossy()
                .replace('\\', "/");
            if relative.starts_with("lathe_data_import/") {
                continue;
            }
            for line in contents.lines() {
                let code = line.trim_start();
                if code.starts_with("//") {
                    continue;
                }
                for pattern in PATTERNS {
                    if code.contains(pattern) {
                        hits.insert(format!("{relative}:{pattern}"));
                    }
                }
            }
        }
    }

    let allowed: BTreeSet<String> = ALLOWED.iter().map(|entry| entry.to_string()).collect();
    let unexpected: Vec<_> = hits.difference(&allowed).collect();
    assert!(
        unexpected.is_empty(),
        "New hardcoded Zed paths. Route them through `paths` (APP_NAME), or add them to \
         ALLOWED_HARDCODED_ZED_PATHS if they don't touch local user data:\n{unexpected:#?}"
    );
}

const ALLOWED_HARDCODED_ZED_PATHS: [&str; 10] = [
    // Temp directories for extracting and testing update archives.
    "auto_update/src/auto_update.rs:join(\"zed\")",
    // `--user-data-dir` help text, and the Flatpak `bin/zed` launcher.
    "cli/src/main.rs:Application Support/Zed",
    "cli/src/main.rs:join(\"zed\")",
    // Test fixtures for paths inside a container.
    "prettier/src/prettier.rs:.config/zed",
    "settings/src/settings_file.rs:.config/zed",
    // Remote hosts, not local user data.
    "remote/src/transport/docker.rs:.local/share/zed",
    "remote/src/transport/ssh.rs:.local/share/zed",
    "remote/src/transport/wsl.rs:.local/share/zed",
    "remote_server/tests/command.rs:.local/share/zed",
    // Temp project directories named `zed`.
    "zed/src/visual_test_runner.rs:join(\"zed\")",
];
