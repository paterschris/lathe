use std::path::PathBuf;

use super::*;

fn account(agent: &str, name: &str) -> AiAccount {
    AiAccount::new(agent, name, PathBuf::from(format!("/tmp/{agent}/{name}")))
}

#[test]
fn resolve_account_prefers_workspace_binding_over_setting() {
    let mut index = AiAccountsIndex::default();
    let personal = account("claude-acp", "personal");
    let work = account("claude-acp", "work");
    let personal_id = personal.id.clone();
    let work_id = work.id.clone();
    index.upsert(personal);
    index.upsert(work);
    let settings = AiAccountsSettings {
        bindings: HashMap::from_iter([("claude-acp".to_string(), work_id.clone())]),
        ..Default::default()
    };

    let resolve = |workspace_binding| {
        settings
            .resolve_account("claude-acp", workspace_binding, &index)
            .map(|account| account.map(|account| account.id.clone()))
    };
    assert_eq!(
        resolve(Some(personal_id.as_str())),
        Ok(Some(personal_id.clone()))
    );
    assert_eq!(resolve(None), Ok(Some(work_id)));
    assert_eq!(
        resolve(Some("deleted-account")),
        Err(UnresolvedAccountBinding {
            agent_id: "claude-acp".to_string(),
            account_id: "deleted-account".to_string(),
        }),
        "a missing workspace binding must not fall back to the setting's binding"
    );
}

#[test]
fn resolve_account_never_substitutes_default_for_missing_binding() {
    let mut index = AiAccountsIndex::default();
    let only = account("claude-acp", "only");
    index
        .global_defaults
        .insert("claude-acp".to_string(), only.id.clone());
    index.upsert(only.clone());
    let settings = AiAccountsSettings {
        bindings: HashMap::from_iter([("claude-acp".to_string(), "deleted-account".to_string())]),
        ..Default::default()
    };

    assert!(
        settings
            .resolve_account("claude-acp", None, &index)
            .is_err()
    );
    assert_eq!(
        settings
            .resolve_account("claude-acp", Some(&only.id), &index)
            .map(|account| account.map(|account| account.id.clone())),
        Ok(Some(only.id.clone())),
        "a valid workspace binding still wins over a broken setting binding"
    );
}

#[test]
fn remove_bindings_to_drops_only_that_account() {
    let mut bindings = HashMap::from_iter([
        ("claude-acp".to_string(), "deleted".to_string()),
        ("codex-acp".to_string(), "kept".to_string()),
    ]);
    assert!(remove_bindings_to(&mut bindings, "deleted"));
    assert_eq!(
        bindings,
        HashMap::from_iter([("codex-acp".to_string(), "kept".to_string())])
    );
    assert!(!remove_bindings_to(&mut bindings, "deleted"));
}

#[gpui::test]
fn workspace_bindings_drop_deleted_account_everywhere(cx: &mut gpui::App) {
    let first = EntityId::from(1u64);
    let second = EntityId::from(2u64);
    let untouched = EntityId::from(3u64);
    WorkspaceAccountBindings::set(first, "claude-acp", Some("deleted".into()), cx);
    WorkspaceAccountBindings::set(second, "claude-acp", Some("deleted".into()), cx);
    WorkspaceAccountBindings::set(second, "codex-acp", Some("kept".into()), cx);
    WorkspaceAccountBindings::set(untouched, "claude-acp", Some("other".into()), cx);

    WorkspaceAccountBindings::remove_account("deleted", cx);
    assert_eq!(
        WorkspaceAccountBindings::binding_for(second, "codex-acp", cx).as_deref(),
        Some("kept")
    );
    assert_eq!(
        WorkspaceAccountBindings::binding_for(second, "claude-acp", cx),
        None
    );
    assert_eq!(
        WorkspaceAccountBindings::binding_for(untouched, "claude-acp", cx).as_deref(),
        Some("other")
    );
    assert_eq!(
        WorkspaceAccountBindings::binding_for(first, "claude-acp", cx),
        None
    );
}

#[test]
fn terminal_env_matches_launch_profile() {
    let settings = settings_with_profiles(serde_json::json!({
        "custom-agent": {
            "profile_env_var": "AGENT_HOME",
            "env": { "AGENT_DEFAULT": "lathe" },
            "scrub_env": ["AGENT_KEY"],
        },
    }));
    let descriptor = settings
        .descriptor_for("custom-agent")
        .expect("custom-agent profile");
    let work = account("custom-agent", "work");
    let launch_profile = LaunchProfile::new(&descriptor.profile, Some(&work));

    let fresh_env = launch_profile.terminal_env(|_| false);
    assert_eq!(
        fresh_env.get("AGENT_HOME"),
        Some(&work.config_dir.display().to_string())
    );
    assert_eq!(
        fresh_env.get("AGENT_DEFAULT").map(String::as_str),
        Some("lathe")
    );

    let inherited_env =
        launch_profile.terminal_env(|key| key == "AGENT_DEFAULT" || key == "AGENT_HOME");
    assert!(
        !inherited_env.contains_key("AGENT_DEFAULT"),
        "a default must not override a value the user already has"
    );
    assert!(
        inherited_env.contains_key("AGENT_HOME"),
        "the account's profile dir always overrides"
    );
    assert_eq!(launch_profile.removed_env, vec!["AGENT_KEY".to_string()]);
}

fn settings_with_profiles(profiles: serde_json::Value) -> AiAccountsSettings {
    let mut content = SettingsContent::default();
    content.ai_account_profiles =
        Some(serde_json::from_value(profiles).expect("parse ai_account_profiles"));
    AiAccountsSettings::from_settings(&content)
}

fn installed(agent_id: &str, display_name: &str) -> InstalledAgent {
    InstalledAgent {
        agent_id: agent_id.to_string().into(),
        display_name: display_name.to_string().into(),
    }
}

#[test]
fn settings_profile_resolves_for_unknown_agent() {
    let settings = settings_with_profiles(serde_json::json!({
        "opencode": {
            "profile_env_var": "OPENCODE_CONFIG_DIR",
            "login": { "terminal": ["opencode", "auth", "login"] },
            "verify_command": ["opencode", "auth", "list"],
            "env": { "OPENCODE_DISABLE_AUTOUPDATE": "1" },
            "scrub_env": ["OPENAI_API_KEY"],
        },
        "agent-auth-only": { "profile_env_var": "AGENT_HOME" },
    }));

    let opencode = settings
        .descriptor_for("opencode")
        .expect("opencode profile");
    assert_eq!(
        opencode.profile.profile_env_var.as_ref(),
        "OPENCODE_CONFIG_DIR"
    );
    assert_eq!(
        opencode.profile.login_flow,
        LoginFlow::EmbeddedTerminal {
            argv: vec!["opencode".into(), "auth".into(), "login".into()]
        }
    );
    assert_eq!(
        opencode.profile.verify,
        VerifyStrategy::Command(vec!["opencode".into(), "auth".into(), "list".into()])
    );
    assert_eq!(opencode.profile.setup, ProfileSetup::None);

    let minimal = settings
        .descriptor_for("agent-auth-only")
        .expect("minimal profile");
    assert_eq!(minimal.profile.login_flow, LoginFlow::AgentAuth);
    assert_eq!(minimal.profile.verify, VerifyStrategy::OnConnect);
}

#[test]
fn settings_profile_rejects_missing_or_reserved_env_vars() {
    let settings = settings_with_profiles(serde_json::json!({
        "no-var": { "login": "agent" },
        "home": { "profile_env_var": "HOME" },
        "path": { "profile_env_var": "path" },
        "empty-terminal": { "profile_env_var": "X_HOME", "login": { "terminal": [] } },
    }));
    for agent_id in ["no-var", "home", "path", "empty-terminal"] {
        assert!(
            settings.descriptor_for(agent_id).is_none(),
            "{agent_id} must not get a profile contract"
        );
    }
}

#[test]
fn settings_profile_cannot_replace_builtin_contract() {
    let settings = settings_with_profiles(serde_json::json!({
        "codex-acp": { "profile_env_var": "SOMETHING_ELSE" },
    }));
    let codex = settings.descriptor_for("codex-acp").expect("codex");
    assert_eq!(codex.profile.profile_env_var.as_ref(), "CODEX_HOME");
    assert_eq!(codex.profile.setup, ProfileSetup::CodexFileCredentials);
}

#[test]
fn launch_profile_sets_scrubs_and_defaults_env() {
    let profile = ProfileCapability {
        profile_env_var: "AGENT_HOME".into(),
        login_flow: LoginFlow::AgentAuth,
        verify: VerifyStrategy::OnConnect,
        default_env: vec![
            ("MCP_TIMEOUT".into(), "5000".into()),
            ("AGENT_TELEMETRY".into(), "off".into()),
        ],
        scrub_env: vec!["AGENT_API_KEY".into()],
        bound_env: vec![("AGENT_TOKEN_STORE".into(), "file".into())],
        setup: ProfileSetup::None,
        transcripts: TranscriptLayout::None,
        api_key: None,
    };
    let bound = account("custom-agent", "work");
    let mut env = HashMap::from_iter([
        ("AGENT_HOME".to_string(), "/somewhere/else".to_string()),
        ("AGENT_API_KEY".to_string(), "ambient".to_string()),
        ("MCP_TIMEOUT".to_string(), "60000".to_string()),
        ("AGENT_TOKEN_STORE".to_string(), "keychain".to_string()),
    ]);

    let launch_profile = LaunchProfile::new(&profile, Some(&bound));
    launch_profile.apply(&mut env);

    assert_eq!(
        env.get("AGENT_HOME").map(String::as_str),
        Some(bound.config_dir.to_str().expect("utf-8 path")),
        "the bound account's dir must override any configured value"
    );
    assert!(!env.contains_key("AGENT_API_KEY"));
    assert_eq!(
        launch_profile.removed_env,
        vec!["AGENT_API_KEY".to_string()]
    );
    assert_eq!(
        env.get("MCP_TIMEOUT").map(String::as_str),
        Some("60000"),
        "an explicit value wins over a protective default"
    );
    assert_eq!(env.get("AGENT_TELEMETRY").map(String::as_str), Some("off"));
    assert_eq!(
        env.get("AGENT_TOKEN_STORE").map(String::as_str),
        Some("file"),
        "isolation settings override a configured value"
    );
}

#[test]
fn launch_profile_without_account_only_applies_defaults() {
    let descriptor = builtin_descriptor("claude-acp").expect("claude");
    let mut env = HashMap::from_iter([("CLAUDE_CONFIG_DIR".to_string(), "/mine".to_string())]);
    let launch_profile = LaunchProfile::new(&descriptor.profile, None);
    launch_profile.apply(&mut env);
    assert_eq!(
        env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
        Some("/mine")
    );
    assert_eq!(
        env.get("ENABLE_CLAUDEAI_MCP_SERVERS").map(String::as_str),
        Some("false")
    );
    assert!(launch_profile.removed_env.is_empty());
}

#[test]
fn resolve_launch_profile_follows_workspace_binding() {
    let settings = settings_with_profiles(serde_json::json!({
        "custom-agent": { "profile_env_var": "AGENT_HOME" },
    }));
    let mut index = AiAccountsIndex::default();
    let personal = account("custom-agent", "personal");
    let work = account("custom-agent", "work");
    index.upsert(personal.clone());
    index.upsert(work.clone());

    let profile_dir = |binding: Option<&str>| {
        let (_, launch_profile) =
            resolve_launch_profile("custom-agent", binding, &settings, &index)
                .expect("bindings in this test point at existing accounts")
                .expect("custom-agent has a profile contract");
        launch_profile.set_env
    };
    assert_eq!(
        profile_dir(Some(&personal.id)),
        vec![(
            "AGENT_HOME".to_string(),
            personal.config_dir.display().to_string()
        )]
    );
    assert_eq!(
        profile_dir(Some(&work.id)),
        vec![(
            "AGENT_HOME".to_string(),
            work.config_dir.display().to_string()
        )]
    );
    // Two accounts and no binding or default: nothing to select, so the
    // agent launches against its own default profile.
    assert!(profile_dir(None).is_empty());

    assert!(
        matches!(
            resolve_launch_profile("unknown-agent", None, &settings, &index),
            Ok(None)
        ),
        "an agent without a contract is launched untouched"
    );
}

#[test]
fn catalog_lists_builtins_installed_agents_and_classifies_them() {
    let settings = settings_with_profiles(serde_json::json!({
        "opencode": { "profile_env_var": "OPENCODE_CONFIG_DIR" },
    }));
    let mut advertised = AdvertisedAuthMethods::default();
    advertised
        .0
        .insert("auggie".to_string(), vec!["Sign in with Augment".into()]);
    let installed_agents = [
        installed("codex-acp", "Codex"),
        installed("opencode", "OpenCode"),
        installed("auggie", "Auggie"),
        installed("command-code", "Command Code"),
    ];

    let catalog = build_catalog(
        &installed_agents,
        &settings,
        Some(&advertised),
        &AiAccountsIndex::default(),
    );
    let ids: Vec<&str> = catalog
        .iter()
        .map(|entry| entry.agent_id.as_ref())
        .collect();
    assert_eq!(
        ids,
        [
            "claude-acp",
            "gemini",
            "codex-acp",
            "auggie",
            "command-code",
            "opencode"
        ]
    );

    let entry = |agent_id: &str| {
        catalog
            .iter()
            .find(|entry| entry.agent_id.as_ref() == agent_id)
            .expect("catalog entry")
    };
    assert!(!entry("claude-acp").installed);
    assert!(entry("codex-acp").installed);
    assert_eq!(entry("codex-acp").display_name.as_ref(), "Codex CLI");
    let opencode = entry("opencode").descriptor().expect("isolated profile");
    assert_eq!(opencode.display_name.as_ref(), "OpenCode");
    assert_eq!(
        entry("auggie").support,
        AccountSupport::AgentManaged {
            auth_methods: vec!["Sign in with Augment".into()]
        }
    );
    assert_eq!(entry("command-code").support, AccountSupport::Unsupported);
}

#[test]
fn catalog_retains_agents_with_accounts_after_uninstall() {
    let settings = settings_with_profiles(serde_json::json!({
        "opencode": { "profile_env_var": "OPENCODE_CONFIG_DIR" },
    }));
    let mut index = AiAccountsIndex::default();
    index.upsert(account("opencode", "personal"));
    index.upsert(account("opencode", "work"));
    index.upsert(account("removed-agent", "old"));

    let catalog = build_catalog(&[], &settings, None, &index);
    let orphaned: Vec<(&str, bool, bool)> = catalog
        .iter()
        .filter(|entry| builtin_descriptor(&entry.agent_id).is_none())
        .map(|entry| {
            (
                entry.agent_id.as_ref(),
                entry.installed,
                entry.descriptor().is_some(),
            )
        })
        .collect();
    assert_eq!(
        orphaned,
        [("opencode", false, true), ("removed-agent", false, false)],
        "each uninstalled agent with accounts appears once"
    );
}

#[test]
fn builtin_transcript_layouts() {
    let layout = |agent_id| {
        builtin_descriptor(agent_id)
            .expect("built-in agent")
            .profile
            .transcripts
    };
    assert_eq!(layout("claude-acp"), TranscriptLayout::ClaudeProjects);
    assert_eq!(layout("codex-acp"), TranscriptLayout::CodexSessions);
    assert_eq!(layout("gemini"), TranscriptLayout::None);
    let settings = settings_with_profiles(serde_json::json!({
        "opencode": { "profile_env_var": "OPENCODE_CONFIG_DIR" },
    }));
    assert_eq!(
        settings
            .descriptor_for("opencode")
            .expect("opencode")
            .profile
            .transcripts,
        TranscriptLayout::None
    );
}
