use anyhow::Result;
use http_client::{AsyncBody, HttpRequestExt as _, Method, Request};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::time::Duration;
use telemetry_events::{Event, EventRequestBody};

// This is the public, write-only token for Lathe's shared Default project.
const PROJECT_TOKEN: &str = "phc_kZU8WvMv2uAACoHYtidP4w3NnRQyCa3XQYJEmdTekzQH";
const CAPTURE_URL: &str = "https://us.i.posthog.com/batch/";

/// Upstream events forwarded to PostHog, with the only upstream properties each may carry.
/// Every listed property must be set by Lathe's own code to a fixed label, number, or bool.
/// Properties whose values come from users or agents (profile names, auth method IDs,
/// messages, model names, paths, session IDs) are left out or mapped to known values.
fn exported_event(upstream_name: &str) -> Option<(&'static str, &'static [&'static str])> {
    Some(match upstream_name {
        "App First Opened" | "App First Opened For Release Channel" | "App Opened" => {
            ("desktop_app_opened", &[])
        }
        "Agent Thread Started" => (
            "desktop_thread_started",
            &["agent", "source", "side", "thread_location"],
        ),
        "Agent Message Sent" => (
            "desktop_message_sent",
            &["agent", "mode", "side", "parent_session_id"],
        ),
        "Agent Turn Completed" => (
            "desktop_agent_turn_completed",
            &[
                "agent",
                "mode",
                "status",
                "turn_time_ms",
                "parent_session_id",
            ],
        ),
        "Agent Tool Call Authorized" => ("desktop_tool_authorized", &["agent", "option"]),
        "Agent Tool Call Completed" => (
            "desktop_tool_call_completed",
            &["agent_telemetry_id", "status", "parent_session_id"],
        ),
        "Agent Panel Error Shown" => (
            "desktop_agent_error_shown",
            &["agent", "kind", "acp_error_code"],
        ),
        "Agent Edits Accepted" => (
            "desktop_edits_accepted",
            &["agent", "language", "lines_added", "lines_removed"],
        ),
        "Agent Edits Rejected" => (
            "desktop_edits_rejected",
            &["agent", "language", "lines_added", "lines_removed"],
        ),
        // Auth method IDs are chosen by the agent, so they're left out.
        "Authenticate Agent Started" => ("desktop_agent_auth_started", &["agent"]),
        "Authenticate Agent Succeeded" => ("desktop_agent_auth_succeeded", &["agent"]),
        "Authenticate Agent Failed" => ("desktop_agent_auth_failed", &["agent"]),
        "Agent Compaction Completed" => (
            "desktop_compaction_completed",
            &[
                "trigger",
                "status",
                "tokens_before",
                "tokens_after",
                "auto_compact_enabled",
            ],
        ),
        "Agent Token Limit Warning" => ("desktop_token_limit_warning", &["agent", "kind"]),
        "Subagent Started" => ("desktop_subagent_started", &["depth", "is_resumed"]),
        // Its upstream `environment` property would overwrite the build environment.
        "Editor Edited" => ("desktop_editor_active", &["duration", "is_via_ssh"]),
        "Git Committed" => ("desktop_git_committed", &["source"]),
        "Git Pushed" => ("desktop_git_pushed", &[]),
        "Extension Installed" => ("desktop_extension_installed", &[]),
        "Remote Connection Established" => (
            "desktop_remote_connected",
            &["remote_connection_type", "remote_os_name"],
        ),
        "AI Account Created" => ("desktop_ai_account_created", &["agent", "sign_in"]),
        "AI Account Switched" => ("desktop_ai_account_switched", &["agent"]),
        "Companion Pairing Started" => ("desktop_companion_pairing_started", &[]),
        "Companion Pairing Completed" => ("desktop_companion_pairing_completed", &["accepted"]),
        "Lathe Feature Used" => ("desktop_feature_used", &["feature"]),
        "Welcome Card Shown" => ("desktop_welcome_card_shown", &["card"]),
        "Welcome Card Clicked" => ("desktop_welcome_card_clicked", &["card", "ready"]),
        _ => return None,
    })
}

/// Collapses an agent ID into a known family. Custom ACP agents report whatever name they
/// like, so anything unrecognized is exported as "other".
fn agent_family(agent: &str) -> &'static str {
    const FAMILIES: [&str; 10] = [
        "claude", "codex", "gemini", "copilot", "cursor", "opencode", "goose", "qwen", "kimi",
        "auggie",
    ];
    let agent = agent.to_ascii_lowercase();
    match agent.as_str() {
        "zed" => "native",
        "terminal" => "terminal",
        _ => FAMILIES
            .into_iter()
            .find(|family| agent.contains(family))
            .unwrap_or("other"),
    }
}

/// Native profile IDs can be built from names users type, and ACP agents define their own
/// mode IDs, so only built-in profiles and the modes well-known agents publish are exported.
fn mode_label(mode: &str) -> &'static str {
    const KNOWN_MODES: [&str; 14] = [
        "write",
        "ask",
        "minimal",
        "default",
        "plan",
        "acceptEdits",
        "dontAsk",
        "bypassPermissions",
        "auto",
        "read-only",
        "full-access",
        "autoEdit",
        "yolo",
        "agent",
    ];
    KNOWN_MODES
        .into_iter()
        .find(|known| *known == mode)
        .unwrap_or("custom")
}

fn is_enumerated_label(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 40
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "_-.+# ".contains(character))
}

fn exported_properties(
    allowed: &[&str],
    upstream: &std::collections::HashMap<String, Value>,
    properties: &mut serde_json::Map<String, Value>,
) {
    for key in allowed {
        let Some(value) = upstream.get(*key) else {
            continue;
        };
        match *key {
            "agent" | "agent_telemetry_id" => {
                if let Some(agent) = value.as_str() {
                    properties.insert("agent".into(), agent_family(agent).into());
                }
            }
            "mode" => {
                if let Some(mode) = value.as_str() {
                    properties.insert("mode".into(), mode_label(mode).into());
                }
            }
            // Only whether a parent exists is exported; the session ID itself stays private.
            "parent_session_id" => {
                properties.insert("is_subagent".into(), (!value.is_null()).into());
            }
            _ => {
                let exported = match value {
                    Value::Bool(_) | Value::Number(_) => Some(value.clone()),
                    Value::String(text) if is_enumerated_label(text) => Some(value.clone()),
                    _ => None,
                };
                if let Some(exported) = exported {
                    properties.insert((*key).to_string(), exported);
                }
            }
        }
    }
}

fn batch(body: &EventRequestBody) -> Option<Value> {
    let installation_id = body.installation_id.as_deref()?;
    if installation_id.is_empty() {
        return None;
    }
    // Namespace the anonymous installation ID so it cannot collide with another app's users.
    let distinct_id = format!(
        "lathe-desktop:{:x}",
        Sha256::digest(installation_id.as_bytes())
    );
    let environment = if cfg!(debug_assertions) {
        "development"
    } else {
        "production"
    };
    let mut first_open_seen = false;
    let events: Vec<Value> = body
        .events
        .iter()
        .filter_map(|wrapper| {
            let Event::Flexible(event) = &wrapper.event;
            let (name, allowed_properties) = exported_event(&event.event_type)?;
            // The initial launch emits two upstream first-open events for the same launch.
            if name == "desktop_app_opened" && std::mem::replace(&mut first_open_seen, true) {
                return None;
            }
            // Rebuild properties instead of forwarding upstream payloads, which may contain content.
            let mut properties = json!({
                "distinct_id": distinct_id,
                "$process_person_profile": false,
                "$geoip_disable": true,
                "product": "lathe",
                "app_name": "lathe-desktop",
                "environment": environment,
                "app_version": body.app_version,
                "release_channel": body.release_channel,
                "os": body.os_name,
                "architecture": body.architecture,
            });
            if let Value::Object(properties) = &mut properties {
                exported_properties(allowed_properties, &event.event_properties, properties);
                if name == "desktop_app_opened" {
                    // Separates new people from installs that lost their data directory and
                    // minted a fresh installation ID, which otherwise look identical.
                    let open_kind = match event.event_type.as_str() {
                        "App First Opened" => "first_launch",
                        "App First Opened For Release Channel" => "first_launch_for_channel",
                        _ => "returning",
                    };
                    properties.insert("open_kind".into(), open_kind.into());
                    properties.insert(
                        "custom_data_dir".into(),
                        paths::has_custom_data_dir().into(),
                    );
                }
            }
            Some(json!({ "event": name, "properties": properties }))
        })
        .collect();
    if events.is_empty() {
        return None;
    }
    Some(json!({ "token": PROJECT_TOKEN, "batch": events }))
}

pub(super) fn build_request(body: &EventRequestBody) -> Result<Option<Request<AsyncBody>>> {
    if super::Telemetry::lathe_usage_pings_disabled() {
        return Ok(None);
    }
    let Some(batch) = batch(body) else {
        return Ok(None);
    };
    Ok(Some(
        Request::builder()
            .method(Method::POST)
            .uri(CAPTURE_URL)
            .header("Content-Type", "application/json")
            .timeout(Duration::from_secs(10))
            .body(serde_json::to_vec(&batch)?.into())?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use telemetry_events::{EventWrapper, FlexibleEvent};

    fn body(events: Vec<(&str, Value)>) -> EventRequestBody {
        EventRequestBody {
            system_id: Some("private-system".into()),
            installation_id: Some("private-installation".into()),
            session_id: Some("private-session".into()),
            metrics_id: Some("private-account".into()),
            is_staff: None,
            app_version: "1.0.0".into(),
            os_name: "macOS".into(),
            os_version: None,
            desktop_environment: None,
            architecture: "aarch64".into(),
            release_channel: Some("stable".into()),
            events: events
                .into_iter()
                .map(|(name, properties)| EventWrapper {
                    signed_in: true,
                    milliseconds_since_first_event: 0,
                    event: Event::Flexible(FlexibleEvent {
                        event_type: name.to_string(),
                        event_properties: serde_json::from_value(properties)
                            .expect("test properties should be an object"),
                    }),
                })
                .collect(),
        }
    }

    fn named(names: &[&str]) -> EventRequestBody {
        body(
            names
                .iter()
                .map(|name| (*name, json!({ "prompt": "private-content" })))
                .collect(),
        )
    }

    fn exported(body: &EventRequestBody) -> Vec<Value> {
        batch(body).expect("an allowed event should produce a batch")["batch"]
            .as_array()
            .expect("batch should be an array")
            .clone()
    }

    #[test]
    fn only_exports_allowed_event_names_and_sanitized_properties() {
        let events = exported(&named(&["Agent Message Sent", "Unknown Event"]));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["event"], "desktop_message_sent");
        let properties = &events[0]["properties"];
        assert_eq!(properties["product"], "lathe");
        assert_eq!(properties["app_name"], "lathe-desktop");
        assert_eq!(properties["release_channel"], "stable");
        assert_eq!(properties["$process_person_profile"], false);
        assert!(
            properties["distinct_id"]
                .as_str()
                .expect("distinct ID")
                .starts_with("lathe-desktop:")
        );
        assert!(properties.get("prompt").is_none());
        assert!(!Value::Array(events).to_string().contains("private-"));
    }

    #[test]
    fn forwards_only_enumerated_values_of_allowed_properties() {
        let events = exported(&body(vec![
            (
                "Agent Turn Completed",
                json!({
                    "agent": "@zed-industries/claude-agent-acp",
                    "session": "private-session-id",
                    "parent_session_id": "private-parent",
                    "model": "private-model",
                    "mode": "plan",
                    "status": "success",
                    "turn_time_ms": 1500,
                }),
            ),
            (
                "Agent Panel Error Shown",
                json!({
                    "agent": "my-private-agent",
                    "session_id": "private-session-id",
                    "kind": "api_error",
                    "acp_error_code": -32000,
                    "message": "private error text",
                }),
            ),
            (
                "Agent Tool Call Completed",
                json!({
                    "agent_telemetry_id": "zed",
                    "session": "private-session-id",
                    "parent_session_id": null,
                    "status": "completed",
                }),
            ),
            (
                "Agent Message Sent",
                json!({ "agent": "zed", "mode": "acme-private-project" }),
            ),
            (
                "Authenticate Agent Started",
                json!({ "agent": "codex-acp", "method": "private-method" }),
            ),
            (
                "Git Committed",
                json!({ "source": "this label is far too long to be an enumerated value" }),
            ),
        ]));

        let turn = &events[0]["properties"];
        assert_eq!(turn["agent"], "claude");
        assert_eq!(turn["mode"], "plan");
        assert_eq!(turn["status"], "success");
        assert_eq!(turn["turn_time_ms"], 1500);
        assert_eq!(turn["is_subagent"], true);

        let error = &events[1]["properties"];
        assert_eq!(error["agent"], "other");
        assert_eq!(error["kind"], "api_error");
        assert_eq!(error["acp_error_code"], -32000);
        assert!(error.get("message").is_none());

        let tool_call = &events[2]["properties"];
        assert_eq!(tool_call["agent"], "native");
        assert_eq!(tool_call["is_subagent"], false);
        assert!(tool_call.get("agent_telemetry_id").is_none());

        assert_eq!(events[3]["properties"]["mode"], "custom");
        assert!(events[4]["properties"].get("method").is_none());
        assert!(events[5]["properties"].get("source").is_none());
        assert!(!Value::Array(events).to_string().contains("private"));
    }

    #[test]
    fn upstream_properties_never_overwrite_common_properties() {
        let events = exported(&body(vec![(
            "Editor Edited",
            json!({ "environment": "terminal", "duration": 60000, "is_via_ssh": false }),
        )]));
        let properties = &events[0]["properties"];
        assert_eq!(
            properties["environment"],
            if cfg!(debug_assertions) {
                "development"
            } else {
                "production"
            }
        );
        assert_eq!(properties["duration"], 60000);
    }

    #[test]
    fn skips_missing_identity_and_unlisted_events_and_deduplicates_first_open() {
        let mut missing_identity = named(&["App Opened"]);
        missing_identity.installation_id = None;
        assert!(batch(&missing_identity).is_none());
        assert!(batch(&named(&["Unknown Event"])).is_none());
        let events = exported(&named(&[
            "App First Opened",
            "App First Opened For Release Channel",
        ]));
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn app_opened_reports_how_new_the_install_is() {
        let open_kind = |name| {
            exported(&named(&[name]))[0]["properties"]["open_kind"]
                .as_str()
                .map(str::to_string)
        };
        assert_eq!(
            open_kind("App First Opened").as_deref(),
            Some("first_launch")
        );
        assert_eq!(
            open_kind("App First Opened For Release Channel").as_deref(),
            Some("first_launch_for_channel")
        );
        assert_eq!(open_kind("App Opened").as_deref(), Some("returning"));

        let opened = &exported(&named(&["App Opened"]))[0]["properties"];
        assert_eq!(opened["custom_data_dir"], false);
        let message = &exported(&named(&["Agent Message Sent"]))[0]["properties"];
        assert!(message.get("open_kind").is_none());
    }

    #[test]
    fn exports_lathe_feature_use_with_its_label_only() {
        let events = exported(&body(vec![(
            "Lathe Feature Used",
            json!({ "feature": telemetry::LatheFeature::GitGraph.label(), "path": "/private/repo" }),
        )]));
        assert_eq!(events[0]["event"], "desktop_feature_used");
        assert_eq!(events[0]["properties"]["feature"], "git_graph");
        assert!(events[0]["properties"].get("path").is_none());
    }

    #[test]
    fn exports_welcome_cards_with_their_label_and_readiness_only() {
        let events = exported(&body(vec![
            (
                "Welcome Card Shown",
                json!({ "card": "git_graph", "project": "/private/repo" }),
            ),
            (
                "Welcome Card Clicked",
                json!({ "card": "git_graph", "ready": false, "project": "/private/repo" }),
            ),
        ]));
        assert_eq!(events[0]["event"], "desktop_welcome_card_shown");
        assert_eq!(events[0]["properties"]["card"], "git_graph");
        assert_eq!(events[1]["event"], "desktop_welcome_card_clicked");
        assert_eq!(events[1]["properties"]["card"], "git_graph");
        assert_eq!(events[1]["properties"]["ready"], false);
        assert!(!Value::Array(events).to_string().contains("private"));
    }
}
