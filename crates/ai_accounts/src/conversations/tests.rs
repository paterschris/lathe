use super::*;

#[test]
fn truncate_title_keeps_short_strings_intact() {
    assert_eq!(truncate_title("hello", 10), "hello");
}

#[test]
fn truncate_title_appends_ellipsis_when_cut() {
    assert_eq!(truncate_title("abcdefghij", 5), "abcde…");
}

#[test]
fn truncate_title_counts_chars_not_bytes() {
    // Multi-byte characters: each "é" is 2 bytes but 1 char. Truncation
    // is char-aware so we don't slice through a multi-byte boundary.
    assert_eq!(truncate_title("éééééé", 3), "ééé…");
}

#[test]
fn list_conversations_returns_empty_for_unimplemented_agents() {
    let codex = AiAccount::new("codex-acp", "work", PathBuf::from("/nonexistent"));
    assert!(list_conversations(&codex).is_empty());
    let gemini = AiAccount::new("gemini", "default", PathBuf::from("/nonexistent"));
    assert!(list_conversations(&gemini).is_empty());
    let unknown = AiAccount::new("nope", "x", PathBuf::from("/nonexistent"));
    assert!(list_conversations(&unknown).is_empty());
}

#[test]
fn list_conversations_returns_empty_when_projects_dir_missing() {
    // Claude Code accounts whose config dir doesn't exist (or doesn't
    // contain a `projects/` subdir) should produce zero conversations
    // rather than an error.
    let claude = AiAccount::new("claude-acp", "personal", PathBuf::from("/nonexistent"));
    assert!(list_conversations(&claude).is_empty());
}

#[test]
fn extract_uuid_suffix_pulls_trailing_uuid() {
    // Codex filename shape: `rollout-<timestamp>-<uuid>`
    // where timestamp itself contains hyphens (date + hyphen-separated time).
    assert_eq!(
        extract_uuid_suffix("rollout-2025-05-07T17-24-21-5973b6c0-94b8-487b-a530-2aeb6098ae0e"),
        Some("5973b6c0-94b8-487b-a530-2aeb6098ae0e".to_string())
    );
}

#[test]
fn extract_uuid_suffix_returns_none_for_short_input() {
    assert!(extract_uuid_suffix("not-enough").is_none());
}

#[test]
fn extract_text_from_content_handles_string() {
    let v = serde_json::Value::String("hello world".into());
    assert_eq!(extract_text_from_content(&v), Some("hello world".into()));
}

#[test]
fn extract_text_from_content_joins_array_parts() {
    let v: serde_json::Value = serde_json::json!([
        {"type": "input_text", "text": "hello"},
        {"type": "input_text", "text": "world"},
    ]);
    assert_eq!(extract_text_from_content(&v), Some("hello world".into()));
}

#[test]
fn extract_text_from_content_returns_none_when_array_has_no_text() {
    let v: serde_json::Value = serde_json::json!([
        {"type": "image_ref", "url": "..."},
    ]);
    assert!(extract_text_from_content(&v).is_none());
}

#[test]
fn list_codex_conversations_returns_empty_when_sessions_dir_missing() {
    let codex = AiAccount::new("codex-acp", "work", PathBuf::from("/nonexistent"));
    assert!(list_conversations(&codex).is_empty());
}

#[test]
fn list_gemini_conversations_returns_empty_when_tmp_dir_missing() {
    let gemini = AiAccount::new("gemini", "default", PathBuf::from("/nonexistent"));
    assert!(list_conversations(&gemini).is_empty());
}

#[test]
fn resume_command_uses_correct_per_agent_shape() {
    assert_eq!(
        resume_command("claude-acp", "abc-123"),
        Some("claude --resume abc-123".into())
    );
    assert_eq!(
        resume_command("codex-acp", "abc-123"),
        Some("codex exec resume abc-123".into())
    );
    assert_eq!(
        resume_command("gemini", "abc-123"),
        Some("gemini --resume abc-123".into())
    );
}

#[test]
fn resume_command_returns_none_for_unknown_agent() {
    assert!(resume_command("nope", "abc-123").is_none());
}

fn write_file(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
    std::fs::write(path, contents).expect("write file");
}

#[test]
fn carry_conversation_copies_codex_rollout_to_same_relative_path() {
    let root = tempfile::tempdir().expect("tempdir");
    let from = root.path().join("work");
    let to = root.path().join("personal");
    let session_id = "01a13696-573d-7741-abbc-f16801d52361";
    let relative = format!("sessions/2026/10/13/rollout-2026-10-13T14-46-24-{session_id}.jsonl");
    write_file(&from.join(&relative), "newest");
    write_file(&to.join(&relative), "stale");
    write_file(
        &from.join("sessions/2026/10/13/rollout-2026-10-13T09-00-00-other.jsonl"),
        "other",
    );

    let carried =
        carry_conversation_to_account(TranscriptLayout::CodexSessions, session_id, &from, &to)
            .expect("carry");

    assert!(carried);
    assert_eq!(
        std::fs::read_to_string(to.join(&relative)).expect("read copy"),
        "newest"
    );
    assert!(
        !to.join("sessions/2026/10/13/rollout-2026-10-13T09-00-00-other.jsonl")
            .exists()
    );
}

#[test]
fn carry_conversation_copies_claude_transcript_and_sidecar_dir() {
    let root = tempfile::tempdir().expect("tempdir");
    let from = root.path().join("work");
    let to = root.path().join("personal");
    let session_id = "5973b6c0-94b8-487b-a530-2aeb6098ae0e";
    let project = "projects/-Users-someone-code-app";
    write_file(&from.join(format!("{project}/{session_id}.jsonl")), "turns");
    write_file(
        &from.join(format!("{project}/{session_id}/subagents/agent-1.jsonl")),
        "subagent",
    );

    let carried =
        carry_conversation_to_account(TranscriptLayout::ClaudeProjects, session_id, &from, &to)
            .expect("carry");

    assert!(carried);
    assert!(to.join(format!("{project}/{session_id}.jsonl")).is_file());
    assert!(
        to.join(format!("{project}/{session_id}/subagents/agent-1.jsonl"))
            .is_file()
    );
}

#[test]
fn carry_conversation_reports_nothing_to_carry() {
    let root = tempfile::tempdir().expect("tempdir");
    let from = root.path().join("work");
    let to = root.path().join("personal");
    let session_id = "5973b6c0-94b8-487b-a530-2aeb6098ae0e";
    assert!(
        !carry_conversation_to_account(TranscriptLayout::CodexSessions, session_id, &from, &to)
            .expect("carry")
    );
    write_file(
        &from.join(format!("projects/-a/{session_id}.jsonl")),
        "turns",
    );
    assert!(
        !carry_conversation_to_account(TranscriptLayout::None, session_id, &from, &to)
            .expect("carry"),
        "an unknown layout must not guess at files to copy"
    );
}

#[test]
fn carry_conversation_rejects_path_like_session_ids() {
    let root = tempfile::tempdir().expect("tempdir");
    let result = carry_conversation_to_account(
        TranscriptLayout::ClaudeProjects,
        "../escape",
        root.path(),
        root.path(),
    );
    assert!(result.is_err());
}
