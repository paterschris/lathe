use collections::HashMap;

use super::sign_in::unset_in_login_terminal;
use super::*;

#[test]
fn default_agent_id_resolves_to_descriptor() {
    // Acts as a guard: AddAiAccountModal::register falls back to
    // CLAUDE_CODE_AGENT_ID when the action carries no agent_id, and
    // built-in agents are always offered.
    assert!(builtin_descriptor(CLAUDE_CODE_AGENT_ID).is_some());
}

#[test]
fn signup_url_is_present_for_every_builtin_agent() {
    for descriptor in ai_accounts::BUILTIN_AGENT_IDS
        .iter()
        .filter_map(|agent_id| builtin_descriptor(agent_id))
    {
        assert!(
            descriptor
                .signup_url
                .as_ref()
                .is_some_and(|url| url.starts_with("https://")),
            "{} signup_url must be https",
            descriptor.agent_id
        );
    }
}

#[cfg(unix)]
#[test]
fn login_terminal_unsets_removed_env() {
    let mut env = HashMap::from_iter([
        ("AGENT_HOME".to_string(), "/accounts/work".to_string()),
        ("AGENT_KEY".to_string(), "ambient".to_string()),
    ]);
    let argv = unset_in_login_terminal(
        &["AGENT_KEY".to_string()],
        vec!["agent".to_string(), "login".to_string()],
        &mut env,
    );
    assert_eq!(argv, ["env", "-u", "AGENT_KEY", "agent", "login"]);
    assert!(!env.contains_key("AGENT_KEY"));
    assert!(env.contains_key("AGENT_HOME"));

    let mut env = HashMap::default();
    let argv = unset_in_login_terminal(&[], vec!["agent".to_string()], &mut env);
    assert_eq!(
        argv,
        ["agent"],
        "nothing to remove leaves the command as is"
    );
}
