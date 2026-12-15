use ai_accounts::{AccountState, AiAccount};
use gpui::Rgba;

use super::account_rows::state_label;
use super::*;

fn builtin_descriptors() -> impl Iterator<Item = ai_accounts::AgentDescriptor> {
    ai_accounts::BUILTIN_AGENT_IDS
        .iter()
        .filter_map(|agent_id| builtin_descriptor(agent_id))
}

#[test]
fn descriptors_have_unique_brand_accents() {
    let mut light_seen = std::collections::HashSet::new();
    let mut dark_seen = std::collections::HashSet::new();
    for descriptor in builtin_descriptors() {
        let accent = descriptor
            .brand_accent
            .expect("built-in agents have an accent");
        assert!(
            light_seen.insert(accent.light),
            "duplicate light accent for {}",
            descriptor.agent_id
        );
        assert!(
            dark_seen.insert(accent.dark),
            "duplicate dark accent for {}",
            descriptor.agent_id
        );
    }
}

#[test]
fn brand_accents_parse_as_rgba() {
    for descriptor in builtin_descriptors() {
        let accent = descriptor
            .brand_accent
            .expect("built-in agents have an accent");
        assert!(
            Rgba::try_from(accent.light).is_ok(),
            "light hex parse failed for {}",
            descriptor.agent_id
        );
        assert!(
            Rgba::try_from(accent.dark).is_ok(),
            "dark hex parse failed for {}",
            descriptor.agent_id
        );
    }
}

#[test]
fn state_label_covers_every_variant() {
    // Forces a compile error if a new AccountState variant is added without a label.
    for state in [
        AccountState::Created,
        AccountState::Pending,
        AccountState::Authenticated,
        AccountState::Failed,
        AccountState::Expired,
    ] {
        let (text, _color) = state_label(state);
        assert!(!text.is_empty());
    }
}

#[test]
fn agents_without_profiles_or_accounts_are_grouped_separately() {
    let entry = |agent_id: &str, support| CatalogEntry {
        agent_id: agent_id.to_string().into(),
        display_name: agent_id.to_string().into(),
        installed: true,
        support,
    };
    let catalog = [
        entry(
            "claude-acp",
            AccountSupport::IsolatedProfile(
                builtin_descriptor("claude-acp").expect("claude descriptor"),
            ),
        ),
        entry("copilot", AccountSupport::Unsupported),
        entry(
            "auggie",
            AccountSupport::AgentManaged {
                auth_methods: vec!["Sign in".into()],
            },
        ),
        entry("profile-lost", AccountSupport::Unsupported),
    ];
    let mut index = AiAccountsIndex::default();
    index.upsert(AiAccount::new(
        "profile-lost",
        "old",
        std::path::PathBuf::from("/tmp/profile-lost/old"),
    ));

    let (with_accounts, without_profiles) = partition_catalog(&catalog, &index);
    let ids = |entries: Vec<&CatalogEntry>| {
        entries
            .into_iter()
            .map(|entry| entry.agent_id.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids(with_accounts),
        ["claude-acp", "profile-lost"],
        "an agent that still has accounts keeps its own section"
    );
    assert_eq!(ids(without_profiles), ["copilot", "auggie"]);
}

#[test]
fn section_explanation_matches_support() {
    let entry = |agent_id: &str, installed, support| CatalogEntry {
        agent_id: agent_id.to_string().into(),
        display_name: agent_id.to_string().into(),
        installed,
        support,
    };
    let claude = builtin_descriptor("claude-acp").expect("claude descriptor");
    let isolated = AccountSupport::IsolatedProfile(claude);

    assert!(section_explanation(&entry("claude-acp", false, isolated.clone()), false).is_none());
    assert!(
        section_explanation(&entry("opencode", false, isolated.clone()), false)
            .is_some_and(|text| text.contains("not installed"))
    );
    assert!(
        section_explanation(&entry("opencode", true, isolated), true)
            .is_some_and(|text| text.starts_with("No accounts yet"))
    );
    assert!(
        section_explanation(
            &entry(
                "auggie",
                true,
                AccountSupport::AgentManaged {
                    auth_methods: vec!["Sign in".into()]
                }
            ),
            true
        )
        .is_some_and(|text| text.contains("(Sign in)"))
    );
    assert!(
        section_explanation(
            &entry("command-code", true, AccountSupport::Unsupported),
            true
        )
        .is_some_and(|text| text.contains("ai_account_profiles"))
    );
}
