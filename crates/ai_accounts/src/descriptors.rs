use gpui::SharedString;
use settings::{AiAccountLoginContent, AiAccountProfileContent};

/// How a new account signs in.
#[derive(Clone, Debug, PartialEq)]
pub enum LoginFlow {
    /// Open an ACP thread bound to the new, still empty profile. The agent
    /// reports that authentication is required, and the thread offers the
    /// authentication methods the agent advertises over ACP.
    AgentAuth,
    /// Open a regular terminal pane and run the agent's login command interactively.
    EmbeddedTerminal { argv: Vec<SharedString> },
}

/// A provider API key the user can paste when adding an account, instead of
/// going through the agent's sign-in. Lathe stores the key in the system
/// keychain scoped to the account (see [`api_key_keychain_url`]) and injects
/// it into the subprocess at spawn.
#[derive(Clone, Debug, PartialEq)]
pub struct ApiKeyOption {
    /// Where the user obtains a key. Opened in the browser from the modal.
    pub key_url: SharedString,
    /// Subprocess environment variable the key is injected as (e.g.
    /// `GEMINI_API_KEY`).
    pub env_var: SharedString,
    /// Run on the profile dir when the account is created with a key, so the
    /// agent uses the key rather than asking to sign in.
    pub setup: ProfileSetup,
}

/// How the Manage AI Accounts modal checks that an account is signed in.
#[derive(Clone, Debug, PartialEq)]
pub enum VerifyStrategy {
    /// Run this command with the profile env var set. A zero exit means the
    /// account is signed in.
    Command(Vec<SharedString>),
    /// A key stored in the keychain counts as signed in. Without one, the
    /// agent checks its own sign-in when a thread connects.
    StoredApiKey,
    /// There is no offline check. The agent reports missing credentials when a
    /// thread connects to it.
    OnConnect,
}

/// Agent-specific preparation of a freshly created profile directory, for
/// CLIs that would otherwise escape the profile or fail to start in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileSetup {
    None,
    /// Without `cli_auth_credentials_store = "file"`, Codex stores OAuth tokens
    /// in the OS keyring, bypassing `CODEX_HOME` and breaking per-account
    /// isolation.
    CodexFileCredentials,
    /// The Gemini CLI chooses its auth method from
    /// `<GEMINI_CLI_HOME>/.gemini/settings.json` (`security.auth.selectedType`),
    /// not from the presence of GEMINI_API_KEY. We inject the key at spawn, but
    /// without a recorded auth type the ACP server reports AuthRequired and
    /// offers its sign-in methods instead.
    GeminiApiKeyAuth,
}

/// Where an agent keeps conversation transcripts inside its profile dir, so
/// switching accounts can copy the open conversation into the new profile and
/// reload it there. Each layout is an adapter for one agent's on-disk format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranscriptLayout {
    /// The layout is unknown, so a switch can't carry the open conversation
    /// and only applies to threads started afterwards. Gemini keys its chat
    /// files by project hash rather than session id, so it stays here too.
    None,
    /// `projects/<encoded cwd>/<session id>.jsonl` plus a sidecar dir.
    ClaudeProjects,
    /// `sessions/**/rollout-<timestamp>-<session id>.jsonl`.
    CodexSessions,
}

/// The contract that lets Lathe keep several accounts for one agent apart: an
/// environment variable that relocates all of the agent's credentials and
/// state, plus how to sign in to and verify a profile.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileCapability {
    /// Set to the account's config dir in the agent's child process.
    pub profile_env_var: SharedString,
    pub login_flow: LoginFlow,
    pub verify: VerifyStrategy,
    /// Default environment variables injected at ACP spawn time, in addition
    /// to `profile_env_var`. These are protective defaults (e.g. disabling
    /// cloud-managed MCP servers that would otherwise block thread startup
    /// waiting for OAuth). Always applied with entry-or-insert semantics so an
    /// explicit value upstream of the spawn (workspace settings, user shell
    /// env) wins.
    pub default_env: Vec<(SharedString, SharedString)>,
    /// Environment variables to *remove* from the agent subprocess (and its
    /// login terminal) when a Lathe AI account is bound. These are API-key
    /// vars that would otherwise override the per-account subscription/OAuth
    /// login. Because the subprocess inherits Lathe's own environment by
    /// default, omitting the key from the injected env map is not enough; it
    /// must be explicitly removed.
    pub scrub_env: Vec<SharedString>,
    /// Set alongside `profile_env_var` whenever an account is bound, overriding
    /// any configured value, because isolation depends on them.
    pub bound_env: Vec<(SharedString, SharedString)>,
    pub setup: ProfileSetup,
    pub transcripts: TranscriptLayout,
    pub api_key: Option<ApiKeyOption>,
}

/// Hex-coded per-agent identification color, with light- and dark-theme
/// variants. Applied sparingly (chip dot, modal section dividers, primary
/// CTA tint), never as a panel-wide skin. Values are muted from each agent's
/// full-saturation marketing color to keep contrast acceptable in both themes
/// and to avoid trademarked-asset replication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrandAccent {
    pub light: &'static str,
    pub dark: &'static str,
}

/// An agent Lathe can keep multiple isolated accounts for.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentDescriptor {
    pub agent_id: SharedString,
    pub display_name: SharedString,
    pub signup_url: Option<SharedString>,
    /// Only built-in agents have one; others render with a neutral dot.
    pub brand_accent: Option<BrandAccent>,
    pub profile: ProfileCapability,
}

pub const CLAUDE_CODE_AGENT_ID: &str = "claude-acp";
pub const GEMINI_AGENT_ID: &str = "gemini";
pub const CODEX_AGENT_ID: &str = "codex-acp";

/// Agents with a profile contract built into Lathe, in display order. They are
/// always listed in the account UI, installed or not.
pub const BUILTIN_AGENT_IDS: &[&str] = &[CLAUDE_CODE_AGENT_ID, GEMINI_AGENT_ID, CODEX_AGENT_ID];

pub fn builtin_descriptor(agent_id: &str) -> Option<AgentDescriptor> {
    match agent_id {
        CLAUDE_CODE_AGENT_ID => Some(AgentDescriptor {
            agent_id: CLAUDE_CODE_AGENT_ID.into(),
            display_name: "Claude Agent".into(),
            signup_url: Some("https://claude.ai/upgrade".into()),
            brand_accent: Some(BrandAccent {
                light: "#cc6633",
                dark: "#e89968",
            }),
            profile: ProfileCapability {
                profile_env_var: "CLAUDE_CONFIG_DIR".into(),
                login_flow: LoginFlow::AgentAuth,
                verify: VerifyStrategy::Command(vec!["claude".into(), "/status".into()]),
                // Default-off the claude.ai cloud connectors (Gmail/Calendar/Drive
                // that come down from a Claude Max account) so a user who hasn't
                // OAuth'd them doesn't get a hung ACP thread on first launch. Opt
                // in by setting ENABLE_CLAUDEAI_MCP_SERVERS=true in workspace
                // `.zed/settings.json` under `agent_servers.claude-acp.env`, or in
                // the user's shell env.
                //
                // MCP_TIMEOUT is a belt-and-braces 5s cap so any other slow MCP
                // server can't block thread spawn either; Claude Code gives up
                // after the timeout and proceeds without that server's tools.
                default_env: vec![
                    ("ENABLE_CLAUDEAI_MCP_SERVERS".into(), "false".into()),
                    ("MCP_TIMEOUT".into(), "5000".into()),
                ],
                scrub_env: Vec::new(),
                setup: ProfileSetup::None,
                bound_env: Vec::new(),
                transcripts: TranscriptLayout::ClaudeProjects,
                api_key: None,
            },
        }),
        GEMINI_AGENT_ID => Some(AgentDescriptor {
            agent_id: GEMINI_AGENT_ID.into(),
            display_name: "Gemini CLI".into(),
            signup_url: Some("https://aistudio.google.com/apikey".into()),
            brand_accent: Some(BrandAccent {
                light: "#4285f4",
                dark: "#7aa9f8",
            }),
            profile: ProfileCapability {
                // The Gemini CLI relocates its config/credential storage via
                // GEMINI_CLI_HOME (it creates a `.gemini` folder under this
                // root). GEMINI_CONFIG_DIR is NOT honored, so using it left
                // every account sharing ~/.gemini.
                profile_env_var: "GEMINI_CLI_HOME".into(),
                // The CLI advertises its own sign-in methods over ACP (Google
                // login, Gemini API key, Vertex AI, gateway), so a new account
                // signs in through them in a thread.
                login_flow: LoginFlow::AgentAuth,
                verify: VerifyStrategy::StoredApiKey,
                default_env: Vec::new(),
                // Nothing to scrub: an account added with a key needs the
                // injected GEMINI_API_KEY to reach the subprocess.
                scrub_env: Vec::new(),
                // On macOS the CLI keeps Google login tokens in one fixed
                // keychain entry (`gemini-cli-oauth` / `main-account`) that
                // ignores GEMINI_CLI_HOME, so every account would share one
                // login. Forcing file storage puts them in
                // `<GEMINI_CLI_HOME>/.gemini/gemini-credentials.json` instead.
                bound_env: vec![("GEMINI_FORCE_FILE_STORAGE".into(), "true".into())],
                setup: ProfileSetup::None,
                transcripts: TranscriptLayout::None,
                api_key: Some(ApiKeyOption {
                    key_url: "https://aistudio.google.com/apikey".into(),
                    env_var: "GEMINI_API_KEY".into(),
                    setup: ProfileSetup::GeminiApiKeyAuth,
                }),
            },
        }),
        CODEX_AGENT_ID => Some(AgentDescriptor {
            agent_id: CODEX_AGENT_ID.into(),
            display_name: "Codex CLI".into(),
            signup_url: Some("https://chatgpt.com/#pricing".into()),
            brand_accent: Some(BrandAccent {
                light: "#10a37f",
                dark: "#2dc59a",
            }),
            profile: ProfileCapability {
                profile_env_var: "CODEX_HOME".into(),
                login_flow: LoginFlow::EmbeddedTerminal {
                    argv: vec!["codex".into(), "login".into()],
                },
                verify: VerifyStrategy::Command(vec![
                    "codex".into(),
                    "login".into(),
                    "status".into(),
                ]),
                default_env: Vec::new(),
                scrub_env: Vec::new(),
                setup: ProfileSetup::CodexFileCredentials,
                bound_env: Vec::new(),
                transcripts: TranscriptLayout::CodexSessions,
                api_key: None,
            },
        }),
        _ => None,
    }
}

/// Environment variables a settings-defined profile may not claim. Pointing
/// them at a profile dir would change far more than the agent's credentials
/// (the shell, git config, tool lookup), which is exactly the guesswork about
/// unknown agents the profile contract exists to avoid.
const RESERVED_PROFILE_ENV_VARS: &[&str] = &["HOME", "USERPROFILE", "PATH"];

/// A profile contract declared in the user's `ai_account_profiles` setting,
/// for an agent Lathe has no built-in descriptor for.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileOverride {
    pub profile: ProfileCapability,
    pub signup_url: Option<SharedString>,
}

impl ProfileOverride {
    pub(crate) fn from_content(agent_id: &str, content: &AiAccountProfileContent) -> Option<Self> {
        let profile_env_var = content
            .profile_env_var
            .as_deref()
            .map(str::trim)
            .unwrap_or_default();
        if profile_env_var.is_empty() {
            log::warn!(
                "ai_accounts: ignoring ai_account_profiles.{agent_id}: profile_env_var is required"
            );
            return None;
        }
        if RESERVED_PROFILE_ENV_VARS
            .iter()
            .any(|reserved| reserved.eq_ignore_ascii_case(profile_env_var))
        {
            log::warn!(
                "ai_accounts: ignoring ai_account_profiles.{agent_id}: {profile_env_var} \
                 can't be used as a profile directory variable"
            );
            return None;
        }
        let login_flow = match &content.login {
            None | Some(AiAccountLoginContent::Agent) => LoginFlow::AgentAuth,
            Some(AiAccountLoginContent::Terminal(argv)) if !argv.is_empty() => {
                LoginFlow::EmbeddedTerminal {
                    argv: argv.iter().cloned().map(SharedString::from).collect(),
                }
            }
            Some(AiAccountLoginContent::Terminal(_)) => {
                log::warn!(
                    "ai_accounts: ignoring ai_account_profiles.{agent_id}: login terminal command is empty"
                );
                return None;
            }
        };
        let verify = match content.verify_command.as_deref() {
            Some(argv) if !argv.is_empty() => {
                VerifyStrategy::Command(argv.iter().cloned().map(SharedString::from).collect())
            }
            _ => VerifyStrategy::OnConnect,
        };
        let mut default_env: Vec<(SharedString, SharedString)> = content
            .env
            .iter()
            .flatten()
            .map(|(key, value)| (key.clone().into(), value.clone().into()))
            .collect();
        default_env.sort();
        Some(Self {
            profile: ProfileCapability {
                profile_env_var: profile_env_var.to_string().into(),
                login_flow,
                verify,
                default_env,
                scrub_env: content
                    .scrub_env
                    .iter()
                    .flatten()
                    .cloned()
                    .map(SharedString::from)
                    .collect(),
                bound_env: Vec::new(),
                setup: ProfileSetup::None,
                transcripts: TranscriptLayout::None,
                api_key: None,
            },
            signup_url: content.signup_url.clone().map(SharedString::from),
        })
    }
}

#[cfg(test)]
mod tests;
