use super::*;

fn linux_roots(path: &Path) -> Roots {
    Roots {
        legacy_config: path.join("config/zed"),
        legacy_data: path.join("share/zed"),
        config: path.join("config/lathe"),
        data: path.join("share").join(paths::LINUX_DATA_DIR_NAME),
    }
}

#[test]
fn relocate_linux_data_leaves_the_installation_behind() {
    let root = tempfile::tempdir().expect("temp dir");
    let roots = linux_roots(root.path());
    let old = root.path().join("share").join(paths::APP_NAME_LOWERCASE);
    write(&old.join("libexec/lathe-editor"), "binary");
    write(&old.join("bin/lathe"), "cli");
    write(&old.join("db/0-beta/db.sqlite"), "db");
    write(&old.join("ai_accounts/claude-acp/one/settings.json"), "{}");
    write(&old.join(MARKER_FILE_NAME), "{}");
    let account_dir = old.join("ai_accounts/claude-acp/one");
    let elsewhere = root.path().join("profiles/work");
    write(
        &roots.config.join("ai_accounts.json"),
        &serde_json::json!({
            "accounts": [
                { "id": "one", "config_dir": account_dir },
                { "id": "two", "config_dir": elsewhere },
            ]
        })
        .to_string(),
    );

    let mut report = ImportReport::default();
    relocate_linux_data(&roots, &mut report).expect("relocate");

    assert!(old.join("libexec/lathe-editor").exists());
    assert!(old.join("bin/lathe").exists());
    assert!(!old.join("db").exists());
    assert!(!old.join(MARKER_FILE_NAME).exists());
    assert!(roots.data.join("db/0-beta/db.sqlite").exists());
    assert!(roots.data.join(MARKER_FILE_NAME).exists());
    let index: serde_json::Value = serde_json::from_slice(
        &fs::read(roots.config.join("ai_accounts.json")).expect("read index"),
    )
    .expect("parse index");
    assert_eq!(
        index["accounts"][0]["config_dir"],
        serde_json::json!(roots.data.join("ai_accounts/claude-acp/one"))
    );
    assert_eq!(
        index["accounts"][1]["config_dir"],
        serde_json::json!(elsewhere)
    );
}

#[test]
fn relocate_linux_data_ignores_a_bare_installation() {
    let root = tempfile::tempdir().expect("temp dir");
    let roots = linux_roots(root.path());
    let old = root.path().join("share").join(paths::APP_NAME_LOWERCASE);
    write(&old.join("libexec/lathe-editor"), "binary");
    write(&old.join("node/bin/node"), "x");

    let mut report = ImportReport::default();
    relocate_linux_data(&roots, &mut report).expect("relocate");

    assert!(old.join("node/bin/node").exists());
    assert!(!roots.data.exists());
}

#[test]
fn legacy_sibling_uses_zeds_name() {
    let lathe = Path::new("/data").join(paths::APP_NAME);
    let lowercase = Path::new("/config").join(paths::APP_NAME_LOWERCASE);
    if paths::APP_NAME == LEGACY_APP_NAME {
        assert_eq!(legacy_sibling(&lathe), None);
    } else {
        assert_eq!(legacy_sibling(&lathe), Some(PathBuf::from("/data/Zed")));
        assert_eq!(
            legacy_sibling(&lowercase),
            Some(PathBuf::from("/config/zed"))
        );
        assert_eq!(
            legacy_sibling(&Path::new("/share").join(paths::LINUX_DATA_DIR_NAME)),
            Some(PathBuf::from("/share/zed"))
        );
    }
    assert_eq!(legacy_sibling(Path::new("/custom/dir")), None);
}
