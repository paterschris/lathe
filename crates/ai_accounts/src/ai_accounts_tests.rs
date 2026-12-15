use super::*;

fn write_file(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
    std::fs::write(path, contents).expect("write file");
}

fn account(agent: &str, name: &str) -> AiAccount {
    AiAccount::new(agent, name, PathBuf::from(format!("/tmp/{agent}/{name}")))
}

#[test]
fn upsert_replaces_existing_id() {
    let mut index = AiAccountsIndex::default();
    let mut a = account("claude-acp", "personal");
    index.upsert(a.clone());
    assert_eq!(index.accounts.len(), 1);

    a.display_name = "renamed".into();
    index.upsert(a);
    assert_eq!(index.accounts.len(), 1);
    assert_eq!(index.accounts[0].display_name, "renamed");
}

#[test]
fn remove_clears_global_defaults_pointing_at_id() {
    let mut index = AiAccountsIndex::default();
    let a = account("claude-acp", "personal");
    let id = a.id.clone();
    index.upsert(a);
    index
        .set_default("claude-acp", Some(id.clone()))
        .expect("set default");

    assert_eq!(index.global_defaults.get("claude-acp"), Some(&id));
    index.remove(&id);
    assert!(!index.global_defaults.contains_key("claude-acp"));
}

#[test]
fn is_managed_config_dir_only_matches_lathe_owned_dirs() {
    let managed = accounts_root().join("claude-acp").join("account-id");
    assert!(is_managed_config_dir(&managed));
    if let Some(legacy) = lathe_data_import::legacy_data_dir() {
        let created_before_the_move = legacy.join("ai_accounts").join("gemini").join("id");
        assert!(!is_managed_config_dir(&created_before_the_move));
    }
    // Imported profiles are registered by reference and stay the user's.
    assert!(!is_managed_config_dir(Path::new(
        "/Users/someone/.claude-profiles/personal"
    )));
    assert!(!is_managed_config_dir(Path::new("/Users/someone/.claude")));
}

#[test]
fn default_for_agent_uses_explicit_first() {
    let mut index = AiAccountsIndex::default();
    let a = account("claude-acp", "personal");
    let b = account("claude-acp", "work");
    let a_id = a.id.clone();
    let b_id = b.id.clone();
    index.upsert(a);
    index.upsert(b);
    index
        .set_default("claude-acp", Some(b_id.clone()))
        .expect("set default");
    assert_eq!(
        index.default_for_agent("claude-acp").map(|a| &a.id),
        Some(&b_id)
    );
    let _ = a_id;
}

#[test]
fn default_for_agent_implicit_single_account() {
    let mut index = AiAccountsIndex::default();
    let a = account("gemini", "only");
    let id = a.id.clone();
    index.upsert(a);
    assert_eq!(index.default_for_agent("gemini").map(|a| &a.id), Some(&id));
}

#[test]
fn default_for_agent_none_when_two_without_explicit() {
    let mut index = AiAccountsIndex::default();
    index.upsert(account("codex-acp", "personal"));
    index.upsert(account("codex-acp", "work"));
    assert!(index.default_for_agent("codex-acp").is_none());
}

#[test]
fn set_default_rejects_account_belonging_to_different_agent() {
    let mut index = AiAccountsIndex::default();
    let a = account("claude-acp", "personal");
    let id = a.id.clone();
    index.upsert(a);
    let result = index.set_default("gemini", Some(id));
    assert!(result.is_err());
}

#[test]
fn set_default_rejects_unknown_id() {
    let mut index = AiAccountsIndex::default();
    let result = index.set_default("claude-acp", Some("nope".into()));
    assert!(result.is_err());
}

#[test]
fn json_round_trip() {
    let mut index = AiAccountsIndex::default();
    index.upsert(account("claude-acp", "personal"));
    index.upsert(account("gemini", "default"));
    let bytes = serde_json::to_vec_pretty(&index).expect("serialize");
    let parsed: AiAccountsIndex = serde_json::from_slice(&bytes).expect("parse");
    assert_eq!(parsed.accounts.len(), 2);
    assert_eq!(parsed.accounts[0].agent_id, "claude-acp");
}

#[test]
fn gemini_account_forces_file_token_storage() {
    let gemini = builtin_descriptor("gemini").expect("gemini descriptor");
    let bound = account("gemini", "personal");
    let mut env =
        HashMap::from_iter([("GEMINI_FORCE_FILE_STORAGE".to_string(), "false".to_string())]);
    LaunchProfile::new(&gemini.profile, Some(&bound)).apply(&mut env);
    assert_eq!(
        env.get("GEMINI_FORCE_FILE_STORAGE").map(String::as_str),
        Some("true"),
        "the shared keychain entry would merge every account's Google login"
    );

    let mut unbound_env = HashMap::default();
    LaunchProfile::new(&gemini.profile, None).apply(&mut unbound_env);
    assert!(
        unbound_env.is_empty(),
        "without an account Gemini keeps the user's own token storage"
    );
}

#[test]
fn api_key_setup_switches_gemini_profile_to_key_auth() {
    let root = tempfile::tempdir().expect("tempdir");
    let gemini = builtin_descriptor("gemini").expect("gemini descriptor");
    let settings_path = root.path().join(".gemini/settings.json");
    let selected_type = |path: &Path| {
        let settings: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).expect("read settings"))
                .expect("parse settings");
        settings["security"]["auth"]["selectedType"].clone()
    };

    prepare_profile_for_api_key(&gemini, root.path()).expect("new profile");
    assert_eq!(selected_type(&settings_path), "gemini-api-key");

    // A profile that already signed in another way keeps its other
    // settings but switches its auth type.
    write_file(
        &settings_path,
        r#"{"general":{"vimMode":true},"security":{"auth":{"selectedType":"oauth-personal"}}}"#,
    );
    prepare_profile_for_api_key(&gemini, root.path()).expect("existing profile");
    assert_eq!(selected_type(&settings_path), "gemini-api-key");
    let settings: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&settings_path).expect("read settings"))
            .expect("parse settings");
    assert_eq!(settings["general"]["vimMode"], true);

    write_file(&settings_path, "{ not json");
    assert!(prepare_profile_for_api_key(&gemini, root.path()).is_err());
    assert_eq!(
        std::fs::read_to_string(&settings_path).expect("read settings"),
        "{ not json",
        "a file that doesn't parse must not be overwritten"
    );

    let codex = builtin_descriptor("codex-acp").expect("codex descriptor");
    assert!(
        prepare_profile_for_api_key(&codex, root.path()).is_err(),
        "agents without an API-key option can't be switched to one"
    );
}

#[test]
fn api_key_keychain_url_is_scoped_per_account() {
    let a = api_key_keychain_url("gemini", "acct-1");
    let b = api_key_keychain_url("gemini", "acct-2");
    let c = api_key_keychain_url("codex-acp", "acct-1");
    assert_ne!(a, b, "different accounts must not collide");
    assert_ne!(a, c, "different agents must not collide");
    assert!(a.contains("gemini") && a.contains("acct-1"));
}

#[test]
fn validate_rejects_empty_and_whitespace_names() {
    let index = AiAccountsIndex::default();
    assert!(validate_new_account_name(&index, "claude-acp", "").is_err());
    assert!(validate_new_account_name(&index, "claude-acp", "   ").is_err());
}

#[test]
fn validate_rejects_case_insensitive_collision_within_agent() {
    let mut index = AiAccountsIndex::default();
    index.upsert(account("claude-acp", "Personal"));
    assert!(validate_new_account_name(&index, "claude-acp", "personal").is_err());
    assert!(validate_new_account_name(&index, "claude-acp", "PERSONAL").is_err());
}

#[test]
fn validate_allows_same_name_across_different_agents() {
    let mut index = AiAccountsIndex::default();
    index.upsert(account("claude-acp", "personal"));
    // Same display name is fine on a different agent.
    assert!(validate_new_account_name(&index, "gemini", "personal").is_ok());
}

#[test]
fn validate_trims_whitespace_before_collision_check() {
    let mut index = AiAccountsIndex::default();
    index.upsert(account("codex-acp", "work"));
    assert!(validate_new_account_name(&index, "codex-acp", "  work  ").is_err());
}

#[test]
fn unique_display_name_returns_input_when_unique() {
    let index = AiAccountsIndex::default();
    assert_eq!(
        unique_display_name(&index, "claude-acp", "personal"),
        "personal"
    );
}

#[test]
fn unique_display_name_appends_imported_suffix_on_collision() {
    let mut index = AiAccountsIndex::default();
    index.upsert(account("claude-acp", "personal"));
    assert_eq!(
        unique_display_name(&index, "claude-acp", "personal"),
        "personal (imported)"
    );
}

#[test]
fn unique_display_name_numbers_subsequent_imports() {
    let mut index = AiAccountsIndex::default();
    index.upsert(account("claude-acp", "personal"));
    index.upsert(account("claude-acp", "personal (imported)"));
    assert_eq!(
        unique_display_name(&index, "claude-acp", "personal"),
        "personal (imported 2)"
    );
}

#[test]
fn profile_setup_writes_codex_file_credentials_once() {
    let root = tempfile::tempdir().expect("tempdir");
    apply_profile_setup(ProfileSetup::CodexFileCredentials, root.path()).expect("setup");
    let config_path = root.path().join("config.toml");
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read config"),
        "cli_auth_credentials_store = \"file\"\n"
    );
    std::fs::write(&config_path, "model = \"user-choice\"\n").expect("write config");
    apply_profile_setup(ProfileSetup::CodexFileCredentials, root.path()).expect("setup");
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read config"),
        "model = \"user-choice\"\n"
    );
}
