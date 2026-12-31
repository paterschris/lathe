use super::*;
use pretty_assertions::assert_eq;
use serde_json::json;

#[test]
fn desktop_messages_use_the_app_wire_format() {
    let message = DesktopMessage::ThreadDelta {
        thread_id: "t1".into(),
        seq: 7,
        op: DeltaOp::UpdateEntry {
            index: 2,
            entry: Entry::AssistantMessage {
                markdown: "Done.".into(),
            },
        },
    };
    assert_eq!(
        serde_json::to_value(&message).unwrap(),
        json!({
            "type": "thread_delta",
            "thread_id": "t1",
            "seq": 7,
            "op": {
                "kind": "update_entry",
                "index": 2,
                "entry": { "kind": "assistant_message", "markdown": "Done." }
            }
        })
    );

    let message = DesktopMessage::Ack {
        client_msg_id: "m1".into(),
        ok: false,
        error: Some(ErrorBody::new(
            ErrorCode::WorkspaceNotOpen,
            "Open it in Lathe",
        )),
        thread_id: None,
    };
    assert_eq!(
        serde_json::to_value(&message).unwrap(),
        json!({
            "type": "ack",
            "client_msg_id": "m1",
            "ok": false,
            "error": { "code": "workspace_not_open", "message": "Open it in Lathe" }
        })
    );

    let message = DesktopMessage::Threads {
        list: vec![ThreadSummary {
            thread_id: "t1".into(),
            session_id: None,
            agent_id: "claude-acp".into(),
            title: "Fix the build".into(),
            workspace_id: "w1".into(),
            updated_at: "2026-10-20T14:00:00Z".into(),
            status: ThreadStatus::WaitingAuthorization,
            needs_attention: true,
            is_loaded: true,
        }],
    };
    assert_eq!(
        serde_json::to_value(&message).unwrap(),
        json!({
            "type": "threads",
            "list": [{
                "thread_id": "t1",
                "agent_id": "claude-acp",
                "title": "Fix the build",
                "workspace_id": "w1",
                "updated_at": "2026-10-20T14:00:00Z",
                "status": "waiting_authorization",
                "needs_attention": true,
                "is_loaded": true
            }]
        })
    );
}

#[test]
fn phone_messages_parse_from_the_app_wire_format() {
    let parsed: PhoneEnvelope = serde_json::from_value(json!({
        "type": "authorize",
        "client_msg_id": "m1",
        "thread_id": "t1",
        "request_id": "r1",
        "option_id": "allow"
    }))
    .unwrap();
    assert_eq!(parsed.client_msg_id, "m1");
    assert_eq!(
        parsed.message,
        PhoneMessage::Authorize {
            thread_id: "t1".into(),
            request_id: "r1".into(),
            option_id: "allow".into(),
        }
    );

    let parsed: PhoneEnvelope = serde_json::from_value(json!({
        "type": "rename_thread", "client_msg_id": "m4", "thread_id": "t1", "title": "Relay fix"
    }))
    .unwrap();
    assert_eq!(
        parsed.message,
        PhoneMessage::RenameThread {
            thread_id: "t1".into(),
            title: "Relay fix".into(),
        }
    );

    let parsed: PhoneEnvelope = serde_json::from_value(json!({
        "type": "rename_terminal", "client_msg_id": "m5", "terminal_id": "term1", "title": "Release build"
    }))
    .unwrap();
    assert_eq!(
        parsed.message,
        PhoneMessage::RenameTerminal {
            terminal_id: "term1".into(),
            title: "Release build".into(),
        }
    );

    let parsed: PhoneEnvelope = serde_json::from_value(json!({
        "type": "attachment_chunk", "client_msg_id": "m6", "attachment_id": "a1",
        "index": 0, "total": 2, "mime_type": "image/jpeg", "data": "/9j/"
    }))
    .unwrap();
    assert_eq!(
        parsed.message,
        PhoneMessage::AttachmentChunk {
            attachment_id: "a1".into(),
            index: 0,
            total: 2,
            mime_type: "image/jpeg".into(),
            data: "/9j/".into(),
        }
    );

    let parsed: PhoneEnvelope = serde_json::from_value(json!({
        "type": "send_message", "client_msg_id": "m7", "thread_id": "t1", "text": "",
        "attachments": ["a1"]
    }))
    .unwrap();
    assert_eq!(
        parsed.message,
        PhoneMessage::SendMessage {
            thread_id: "t1".into(),
            text: String::new(),
            attachments: vec!["a1".into()],
        }
    );

    // An app from before pictures sends neither field.
    let parsed: PhoneEnvelope = serde_json::from_value(json!({
        "type": "new_thread", "client_msg_id": "m8", "workspace_id": "w1", "agent_id": "a",
        "text": "Hi"
    }))
    .unwrap();
    assert_eq!(
        parsed.message,
        PhoneMessage::NewThread {
            workspace_id: "w1".into(),
            agent_id: "a".into(),
            text: "Hi".into(),
            attachments: Vec::new(),
        }
    );

    let parsed: PhoneEnvelope =
        serde_json::from_value(json!({ "type": "refresh", "client_msg_id": "m2" })).unwrap();
    assert_eq!(parsed.message, PhoneMessage::Refresh {});

    let parsed: PhoneEnvelope = serde_json::from_value(json!({
        "type": "subscribe", "client_msg_id": "m3", "thread_id": "t1"
    }))
    .unwrap();
    assert_eq!(
        parsed.message,
        PhoneMessage::Subscribe {
            thread_id: "t1".into(),
            since_seq: None,
            accepts: Vec::new(),
        }
    );
}

/// Writes one of every desktop message for the app's schemas to check:
/// `LATHE_COMPANION_SAMPLES=/tmp/samples.jsonl cargo test -p lathe_companion
/// -- --ignored write_samples`.
#[test]
#[ignore]
fn write_samples_for_the_app() {
    let Ok(path) = std::env::var("LATHE_COMPANION_SAMPLES") else {
        return;
    };
    let entries = vec![
        Entry::UserMessage {
            text: "Fix it".into(),
        },
        Entry::AssistantMessage {
            markdown: "Done.".into(),
        },
        Entry::Thought {
            markdown: "Thinking".into(),
        },
        Entry::ToolCall {
            tool_call_id: "1".into(),
            title: "Edit relay.rs".into(),
            tool_kind: "edit".into(),
            status: ToolCallStatus::Completed,
            diff: Some(vec![FileDiff {
                path: "relay.rs".into(),
                unified_diff: "@@ -1 +1 @@\n-a\n+b\n".into(),
            }]),
        },
        Entry::Plan {
            items: vec![PlanItem {
                text: "Step".into(),
                status: PlanItemStatus::InProgress,
            }],
        },
    ];
    let messages = vec![
        DesktopMessage::Hello {
            protocol_version: 1,
            lathe_version: "1.13.0".into(),
            channel: "beta".into(),
            desktop_name: "Lathe Beta on Mac".into(),
            features: vec![FEATURE_PULL_REQUESTS.into()],
        },
        DesktopMessage::Workspaces {
            list: vec![WorkspaceSummary {
                workspace_id: "w".into(),
                name: "lathe".into(),
                paths: vec!["/code/lathe".into()],
                is_open: true,
                agents: Some(vec![AgentSummary {
                    agent_id: "claude-acp".into(),
                    name: "Claude Code".into(),
                    accepts_images: Some(true),
                }]),
                default_agent_id: Some("claude-acp".into()),
            }],
        },
        DesktopMessage::Threads {
            list: vec![ThreadSummary {
                thread_id: "t".into(),
                session_id: Some("s".into()),
                agent_id: "claude-acp".into(),
                title: "T".into(),
                workspace_id: "w".into(),
                updated_at: "2026-10-21T10:00:00+00:00".into(),
                status: ThreadStatus::Running,
                needs_attention: false,
                is_loaded: true,
            }],
        },
        DesktopMessage::ThreadSnapshot {
            thread_id: "t".into(),
            seq: 0,
            start_index: 0,
            entries: entries.clone(),
            has_more_before: false,
            config_options: Some(sample_config_options()),
            accepts_images: true,
        },
        DesktopMessage::ThreadSnapshot {
            thread_id: "t".into(),
            seq: 0,
            start_index: 0,
            entries: Vec::new(),
            has_more_before: false,
            config_options: None,
            accepts_images: false,
        },
        DesktopMessage::ThreadConfig {
            thread_id: "t".into(),
            options: sample_config_options(),
        },
        DesktopMessage::ThreadOlder {
            thread_id: "t".into(),
            start_index: 0,
            entries,
            has_more_before: false,
        },
        DesktopMessage::ThreadDelta {
            thread_id: "t".into(),
            seq: 1,
            op: DeltaOp::RemoveEntries { start: 1, end: 3 },
        },
        DesktopMessage::ThreadDelta {
            thread_id: "t".into(),
            seq: 2,
            op: DeltaOp::Status {
                status: ThreadStatus::WaitingAuthorization,
            },
        },
        DesktopMessage::ThreadDelta {
            thread_id: "t".into(),
            seq: 3,
            op: DeltaOp::Title {
                title: "New".into(),
            },
        },
        DesktopMessage::ThreadDeltas {
            thread_id: "t".into(),
            seq: 6,
            ops: vec![
                DeltaOp::AppendText {
                    index: 1,
                    text: " More.".into(),
                },
                DeltaOp::NewEntry {
                    entry: Entry::Thought {
                        markdown: "Hm".into(),
                    },
                },
                DeltaOp::Status {
                    status: ThreadStatus::Idle,
                },
            ],
        },
        DesktopMessage::ToolAuthorization {
            thread_id: "t".into(),
            request_id: "r".into(),
            tool_title: "Run".into(),
            tool_kind: "execute".into(),
            options: vec![PermissionOption {
                option_id: "o".into(),
                label: "Allow".into(),
                kind: PermissionOptionKind::AllowOnce,
            }],
            diff_preview: None,
        },
        DesktopMessage::ToolAuthorizationResolved {
            thread_id: "t".into(),
            request_id: "r".into(),
        },
        DesktopMessage::Elicitation {
            thread_id: "t".into(),
            elicitation_id: "e".into(),
            message: "Pick".into(),
            schema: serde_json::json!({ "type": "object", "properties": { "choice": { "type": "string", "enum": ["a", "b"] } }, "required": ["choice"] }),
        },
        DesktopMessage::ElicitationResolved {
            thread_id: "t".into(),
            elicitation_id: "e".into(),
        },
        DesktopMessage::Ack {
            client_msg_id: "m".into(),
            ok: true,
            error: None,
            thread_id: Some("t".into()),
        },
        DesktopMessage::Ack {
            client_msg_id: "m".into(),
            ok: false,
            error: Some(ErrorBody::new(ErrorCode::AgentNotFound, "No")),
            thread_id: None,
        },
        DesktopMessage::Error {
            code: ErrorCode::Internal,
            message: "Oops".into(),
            thread_id: Some("t".into()),
        },
    ];
    let lines = messages
        .iter()
        .map(|message| serde_json::to_string(message).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(path, lines).unwrap();
}

fn sample_config_options() -> Vec<ConfigOption> {
    vec![
        ConfigOption {
            config_id: "model".into(),
            name: "Model".into(),
            description: None,
            category: ConfigCategory::Model,
            kind: ConfigKind::Select {
                current_value: "opus".into(),
                options: vec![
                    ConfigChoice {
                        value: "opus".into(),
                        name: "Opus".into(),
                        description: None,
                        group: None,
                    },
                    ConfigChoice {
                        value: "sonnet".into(),
                        name: "Sonnet".into(),
                        description: Some("Faster".into()),
                        group: None,
                    },
                ],
            },
        },
        ConfigOption {
            config_id: "effort".into(),
            name: "Effort".into(),
            description: None,
            category: ConfigCategory::ThoughtLevel,
            kind: ConfigKind::Select {
                current_value: "high".into(),
                options: vec![ConfigChoice {
                    value: "high".into(),
                    name: "High".into(),
                    description: None,
                    group: None,
                }],
            },
        },
    ]
}

#[test]
fn config_options_use_the_wire_format() {
    let option = &sample_config_options()[0];
    assert_eq!(
        serde_json::to_value(option).unwrap(),
        json!({
            "config_id": "model",
            "name": "Model",
            "category": "model",
            "kind": "select",
            "current_value": "opus",
            "options": [
                { "value": "opus", "name": "Opus" },
                { "value": "sonnet", "name": "Sonnet", "description": "Faster" }
            ]
        })
    );
    let parsed: PhoneEnvelope = serde_json::from_value(json!({
        "type": "set_config_option", "client_msg_id": "c1", "thread_id": "t1", "config_id": "effort", "value": "low"
    }))
    .unwrap();
    assert_eq!(
        parsed.message,
        PhoneMessage::SetConfigOption {
            thread_id: "t1".into(),
            config_id: "effort".into(),
            value: json!("low")
        }
    );
}

#[test]
fn rejects_unknown_types_and_missing_message_ids() {
    assert!(
        serde_json::from_value::<PhoneEnvelope>(json!({ "type": "rm_rf", "client_msg_id": "m" }))
            .is_err()
    );
    assert!(serde_json::from_value::<PhoneEnvelope>(json!({ "type": "refresh" })).is_err());
}
