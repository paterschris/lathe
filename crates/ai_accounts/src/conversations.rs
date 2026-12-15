use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};

use crate::*;

/// A single past conversation belonging to an account. Used by the Manage
/// AI Accounts modal to surface per-account history without exposing the
/// raw on-disk files.
#[derive(Clone, Debug)]
pub struct ConversationSummary {
    /// Stable ID for the conversation. For Claude Code, the JSONL filename
    /// (without extension); for Codex, the session JSON filename.
    pub id: String,
    /// First user message (truncated) when available, otherwise a fallback
    /// derived from the project path or file name.
    pub title: String,
    /// For agents that store conversations per-project (Claude Code), the
    /// encoded project path so the user can see where the thread originated.
    pub project_hint: Option<String>,
    /// Filesystem mtime, used for sorting most-recent first.
    pub last_modified: Option<DateTime<Utc>>,
}

/// Returns the shell command a user can paste into a terminal to resume
/// the given past conversation. Per-agent command shapes:
///   * Claude Code: `claude --resume <id>`
///   * Codex CLI:   `codex exec resume <id>`
///   * Gemini CLI:  `gemini --resume <id>` (must run from the original
///                  project's cwd — Gemini scopes sessions by project hash)
/// Returns `None` for agents whose resume CLI isn't known.
pub fn resume_command(agent_id: &str, conversation_id: &str) -> Option<String> {
    match agent_id {
        "claude-acp" => Some(format!("claude --resume {conversation_id}")),
        "codex-acp" => Some(format!("codex exec resume {conversation_id}")),
        "gemini" => Some(format!("gemini --resume {conversation_id}")),
        _ => None,
    }
}

/// Copies one conversation's on-disk transcript from one account's config dir
/// into another's, so the agent spawned for `to_config_dir` can load it by
/// session id. Agents only look for transcripts under their own config dir,
/// so switching accounts mid-thread needs this. An existing copy is
/// overwritten because the account being switched away from holds the newest
/// turns. Returns `false` when there is nothing to carry: no transcript was
/// written yet, or the layout is [`TranscriptLayout::None`].
pub fn carry_conversation_to_account(
    layout: TranscriptLayout,
    session_id: &str,
    from_config_dir: &Path,
    to_config_dir: &Path,
) -> Result<bool> {
    if session_id.is_empty()
        || session_id
            .chars()
            .any(|character| !(character.is_ascii_alphanumeric() || character == '-'))
    {
        return Err(anyhow!("unexpected session id {session_id:?}"));
    }
    let transcripts = match layout {
        TranscriptLayout::ClaudeProjects => claude_transcript_paths(from_config_dir, session_id),
        TranscriptLayout::CodexSessions => codex_transcript_paths(from_config_dir, session_id),
        TranscriptLayout::None => Vec::new(),
    };
    for source in &transcripts {
        let relative = source.strip_prefix(from_config_dir)?;
        let destination = to_config_dir.join(relative);
        copy_recursively(source, &destination).with_context(|| {
            format!("copying {} to {}", source.display(), destination.display())
        })?;
    }
    Ok(!transcripts.is_empty())
}

/// Claude Code keeps `projects/<encoded cwd>/<session id>.jsonl`, plus a
/// sibling `<session id>/` dir holding subagent transcripts and large tool
/// results the main transcript refers to.
fn claude_transcript_paths(config_dir: &Path, session_id: &str) -> Vec<PathBuf> {
    let Ok(project_entries) = std::fs::read_dir(config_dir.join("projects")) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for project_entry in project_entries.flatten() {
        let transcript = project_entry.path().join(format!("{session_id}.jsonl"));
        if transcript.is_file() {
            paths.push(transcript);
            let sidecar = project_entry.path().join(session_id);
            if sidecar.is_dir() {
                paths.push(sidecar);
            }
        }
    }
    paths
}

fn codex_transcript_paths(config_dir: &Path, session_id: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    walk_jsonl_files(&config_dir.join("sessions"), &mut |path| {
        let is_match = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| stem.starts_with("rollout-") && stem.ends_with(session_id));
        if is_match {
            paths.push(path.to_path_buf());
        }
    });
    paths
}

fn copy_recursively(source: &Path, destination: &Path) -> Result<()> {
    if source.is_dir() {
        std::fs::create_dir_all(destination)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            copy_recursively(&entry.path(), &destination.join(entry.file_name()))?;
        }
    } else {
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(source, destination)?;
    }
    Ok(())
}

/// Whether [`list_conversations`] can read this agent's on-disk history.
pub fn has_conversation_history(agent_id: &str) -> bool {
    matches!(
        agent_id,
        CLAUDE_CODE_AGENT_ID | CODEX_AGENT_ID | GEMINI_AGENT_ID
    )
}

/// Lists conversations stored on disk in the given account's config dir.
/// Returns an empty `Vec` for agents whose history format hasn't been
/// implemented yet — currently only Claude Code is parsed; Codex and Gemini
/// are stubbed and return empty.
pub fn list_conversations(account: &AiAccount) -> Vec<ConversationSummary> {
    match account.agent_id.as_str() {
        "claude-acp" => list_claude_conversations(&account.config_dir),
        "codex-acp" => list_codex_conversations(&account.config_dir),
        "gemini" => list_gemini_conversations(&account.config_dir),
        _ => Vec::new(),
    }
}

fn list_claude_conversations(config_dir: &Path) -> Vec<ConversationSummary> {
    let projects_dir = config_dir.join("projects");
    let Ok(project_entries) = std::fs::read_dir(&projects_dir) else {
        return Vec::new();
    };

    let mut summaries: Vec<ConversationSummary> = Vec::new();
    for project_entry in project_entries.flatten() {
        let project_path = project_entry.path();
        if !project_path.is_dir() {
            continue;
        }
        let project_hint = project_entry.file_name().to_string_lossy().into_owned();

        let Ok(session_entries) = std::fs::read_dir(&project_path) else {
            continue;
        };
        for session_entry in session_entries.flatten() {
            let session_path = session_entry.path();
            if session_path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                continue;
            }
            let id = session_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let last_modified = session_entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .map(DateTime::<Utc>::from);
            let title = claude_first_user_message(&session_path).unwrap_or_else(|| id.clone());
            summaries.push(ConversationSummary {
                id,
                title,
                project_hint: Some(project_hint.clone()),
                last_modified,
            });
        }
    }

    summaries.sort_by_key(|s| std::cmp::Reverse(s.last_modified));
    summaries
}

/// Reads the first line of a Claude Code JSONL session file and extracts the
/// first user message text, truncated for display. Returns `None` on any
/// parse failure — caller falls back to the session ID.
fn claude_first_user_message(path: &Path) -> Option<String> {
    use std::io::{BufRead, BufReader};
    let file = std::fs::File::open(path).ok()?;
    let reader = BufReader::new(file);
    for line in reader.lines().take(20).flatten() {
        let value: serde_json::Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if value.get("type").and_then(|t| t.as_str()) != Some("user") {
            continue;
        }
        let content = value
            .get("message")
            .and_then(|m| m.get("content"))
            .or_else(|| value.get("content"))?;
        let Some(text) = extract_text_from_content(content) else {
            continue;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        return Some(truncate_title(trimmed, 80));
    }
    None
}

/// Walks `<CODEX_HOME>/sessions/` (date-partitioned by year/month/day in
/// recent Codex versions, flat in older ones) for `rollout-*.jsonl` files.
/// Each file is one conversation; the first line is a `session_meta`
/// record carrying the conversation `id`, `cwd`, and start `timestamp`.
fn list_codex_conversations(config_dir: &Path) -> Vec<ConversationSummary> {
    let sessions_dir = config_dir.join("sessions");
    let mut summaries: Vec<ConversationSummary> = Vec::new();
    walk_jsonl_files(&sessions_dir, &mut |path| {
        if let Some(summary) = parse_codex_session(path) {
            summaries.push(summary);
        }
    });
    summaries.sort_by_key(|s| std::cmp::Reverse(s.last_modified));
    summaries
}

/// Recursively walks `dir` and invokes `found` for each `.jsonl` file. Bails
/// silently on any IO error so missing or unreadable subdirectories don't
/// poison the rest of the walk.
fn walk_jsonl_files(dir: &Path, found: &mut dyn FnMut(&Path)) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_jsonl_files(&path, found);
        } else if path.extension().and_then(|s| s.to_str()) == Some("jsonl") {
            found(&path);
        }
    }
}

fn parse_codex_session(path: &Path) -> Option<ConversationSummary> {
    use std::io::{BufRead, BufReader};
    let file = std::fs::File::open(path).ok()?;
    let mut lines = BufReader::new(file).lines();

    let meta_line = lines.next()?.ok()?;
    let meta: serde_json::Value = serde_json::from_str(&meta_line).ok()?;

    // RolloutLine is `{ timestamp, type, payload }` after serde-flatten.
    // The first line must be session_meta or this isn't a Codex rollout we recognize.
    if meta.get("type").and_then(|t| t.as_str()) != Some("session_meta") {
        return None;
    }
    let payload = meta.get("payload")?;
    let session_id = payload
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| {
            // Filename fallback: `rollout-<timestamp>-<uuid>.jsonl`.
            path.file_stem()
                .and_then(|s| s.to_str())
                .and_then(extract_uuid_suffix)
        })?;
    let project_hint = payload
        .get("cwd")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let timestamp = meta
        .get("timestamp")
        .and_then(|t| t.as_str())
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .map(|dt| dt.with_timezone(&Utc));

    let title = first_codex_user_text(&mut lines).unwrap_or_else(|| session_id.clone());

    Some(ConversationSummary {
        id: session_id,
        title,
        project_hint,
        last_modified: timestamp,
    })
}

fn first_codex_user_text<I>(lines: &mut I) -> Option<String>
where
    I: Iterator<Item = std::io::Result<String>>,
{
    for line in lines.take(50) {
        let Ok(line) = line else { continue };
        let value: serde_json::Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if value.get("type").and_then(|t| t.as_str()) != Some("response_item") {
            continue;
        }
        let payload = match value.get("payload") {
            Some(p) => p,
            None => continue,
        };
        if payload.get("role").and_then(|r| r.as_str()) != Some("user") {
            continue;
        }
        let text = payload
            .get("content")
            .and_then(extract_text_from_content)
            .or_else(|| {
                payload
                    .get("text")
                    .and_then(|t| t.as_str())
                    .map(str::to_string)
            });
        if let Some(text) = text {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(truncate_title(trimmed, 80));
            }
        }
    }
    None
}

/// Extracts text from a content field that may be a string or an array of
/// `{ "type": "input_text", "text": "..." }` parts. Used by both Claude and
/// Codex parsers.
fn extract_text_from_content(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(parts) => {
            let joined: String = parts
                .iter()
                .filter_map(|part| part.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join(" ");
            if joined.is_empty() {
                None
            } else {
                Some(joined)
            }
        }
        _ => None,
    }
}

/// Walks `<config_dir>/tmp/<project-id>/chats/` for `session-*.json` files.
/// Despite the `.json` extension, these are JSONL — one record per line, with
/// the first line carrying `type: "metadata"` and subsequent `type: "user"`
/// or `type: "model"` records. Auto-saved by ChatRecordingService on every
/// turn (not just `/chat save`), so this captures the full session log.
fn list_gemini_conversations(config_dir: &Path) -> Vec<ConversationSummary> {
    // GEMINI_CLI_HOME makes the CLI store everything under `<config_dir>/.gemini`,
    // so the per-project chat logs live at `<config_dir>/.gemini/tmp/...`.
    let tmp_dir = config_dir.join(".gemini").join("tmp");
    let mut summaries: Vec<ConversationSummary> = Vec::new();
    let Ok(project_entries) = std::fs::read_dir(&tmp_dir) else {
        return Vec::new();
    };

    for project_entry in project_entries.flatten() {
        let project_path = project_entry.path();
        if !project_path.is_dir() {
            continue;
        }
        let project_hint = project_entry.file_name().to_string_lossy().into_owned();
        let chats_dir = project_path.join("chats");
        let Ok(session_entries) = std::fs::read_dir(&chats_dir) else {
            continue;
        };
        for session_entry in session_entries.flatten() {
            let session_path = session_entry.path();
            let stem = match session_path.file_stem().and_then(|s| s.to_str()) {
                Some(stem) if stem.starts_with("session-") => stem,
                _ => continue,
            };
            if session_path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Some(summary) = parse_gemini_session(&session_path, stem, &project_hint) {
                summaries.push(summary);
            }
        }
    }

    summaries.sort_by_key(|s| std::cmp::Reverse(s.last_modified));
    summaries
}

fn parse_gemini_session(
    path: &Path,
    stem: &str,
    project_hint: &str,
) -> Option<ConversationSummary> {
    use std::io::{BufRead, BufReader};
    let file = std::fs::File::open(path).ok()?;
    let mut lines = BufReader::new(file).lines();

    let meta_line = lines.next()?.ok()?;
    let meta: serde_json::Value = serde_json::from_str(&meta_line).ok()?;

    // Defensive — bail if the first line isn't a metadata record. Shape can
    // evolve, so we don't assume too much beyond the type tag.
    if meta.get("type").and_then(|t| t.as_str()) != Some("metadata") {
        return None;
    }

    let session_id = stem.trim_start_matches("session-").to_string();
    let timestamp = meta
        .get("startTime")
        .and_then(|t| t.as_str())
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .map(|dt| dt.with_timezone(&Utc));

    let title = first_gemini_user_text(&mut lines).unwrap_or_else(|| session_id.clone());

    Some(ConversationSummary {
        id: session_id,
        title,
        project_hint: Some(project_hint.to_string()),
        last_modified: timestamp,
    })
}

fn first_gemini_user_text<I>(lines: &mut I) -> Option<String>
where
    I: Iterator<Item = std::io::Result<String>>,
{
    for line in lines.take(50) {
        let Ok(line) = line else { continue };
        let value: serde_json::Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if value.get("type").and_then(|t| t.as_str()) != Some("user") {
            continue;
        }
        let content = match value.get("content") {
            Some(c) => c,
            None => continue,
        };
        if let Some(text) = extract_text_from_content(content) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(truncate_title(trimmed, 80));
            }
        }
    }
    None
}

/// Pulls the trailing UUID-like segment off `rollout-<timestamp>-<uuid>`.
/// Codex timestamps embed hyphens (date AND time-with-hyphen-separators), so
/// the simple "split on last hyphen" trick doesn't work — we look for the
/// last 5 hyphen-separated groups (the canonical UUID shape) instead.
fn extract_uuid_suffix(stem: &str) -> Option<String> {
    let parts: Vec<&str> = stem.split('-').collect();
    if parts.len() < 5 {
        return None;
    }
    Some(parts[parts.len() - 5..].join("-"))
}

fn truncate_title(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = (&mut chars).take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

#[cfg(test)]
mod tests;
