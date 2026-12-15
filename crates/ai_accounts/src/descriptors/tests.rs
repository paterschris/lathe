use super::*;
use crate::*;

#[test]
fn descriptor_lookup() {
    let settings = AiAccountsSettings::default();
    let display_name = |agent_id| settings.descriptor_for(agent_id).map(|d| d.display_name);
    assert_eq!(display_name("claude-acp"), Some("Claude Agent".into()));
    assert_eq!(display_name("gemini"), Some("Gemini CLI".into()));
    assert_eq!(display_name("codex-acp"), Some("Codex CLI".into()));
    assert!(display_name("nope").is_none());
}

#[test]
fn gemini_signs_in_through_the_agent_with_an_optional_key() {
    let gemini = builtin_descriptor("gemini").expect("gemini descriptor");
    assert_eq!(gemini.profile.login_flow, LoginFlow::AgentAuth);
    assert_eq!(gemini.profile.setup, ProfileSetup::None);
    let api_key = gemini.profile.api_key.expect("gemini accepts a key");
    assert!(
        api_key.key_url.starts_with("https://"),
        "key_url must be https"
    );
    assert_eq!(api_key.env_var.as_ref(), "GEMINI_API_KEY");
    assert_eq!(api_key.setup, ProfileSetup::GeminiApiKeyAuth);
}

#[test]
fn api_key_agents_do_not_scrub_their_own_key() {
    // Scrubbing is an OAuth-only protection. An agent that stripped its
    // own key var would defeat the auth an API-key account depends on
    // (this is the exact conflict that made "add a Gemini account" break
    // before).
    for descriptor in BUILTIN_AGENT_IDS
        .iter()
        .filter_map(|id| builtin_descriptor(id))
    {
        if let Some(api_key) = &descriptor.profile.api_key {
            assert!(
                !descriptor.profile.scrub_env.contains(&api_key.env_var),
                "{} must not scrub its own API-key var {}",
                descriptor.agent_id,
                api_key.env_var
            );
        }
    }
}
