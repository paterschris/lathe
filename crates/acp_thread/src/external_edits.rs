//! Review for edits that external agents write to files themselves.
//!
//! Agents that edit files with their own tools write straight to disk, so their changes
//! reach the editor as plain reloads, which would otherwise count as the user's. When
//! `agent.review_external_agent_edits` is on, a finished edit tool call that reports diffs
//! has each file's pre-edit text rebuilt from those diffs and handed to the action log,
//! which puts the change up for review like the Zed agent's edits.

use std::path::{Path, PathBuf};
use std::time::Duration;

use action_log::ActionLog;
use agent_client_protocol::v2::schema as acp_v2;
use agent_settings::AgentSettings;
use anyhow::{Context as _, Result, bail};
use collections::IndexMap;
use gpui::{App, AsyncApp, Context, Entity, Task, WeakEntity};
use language::Buffer;
use settings::Settings as _;
use text::LineEnding;

use crate::{
    AcpThread, AgentThreadEntry, ToolCall, ToolCallContent, ToolCallOrigin, ToolCallStatus,
};

/// How long to wait for a buffer to reload what an agent wrote.
const RELOAD_TIMEOUT: Duration = Duration::from_secs(5);
const RELOAD_POLL_INTERVAL: Duration = Duration::from_millis(50);
/// How long a file must stay unchanged after a reload before its edits are reviewed.
/// An agent reports an edit after writing it (1-30 ms later in practice), so this
/// gives the reports of every write a reload brought in time to arrive.
const QUIET_PERIOD: Duration = Duration::from_secs(1);
/// How long to keep waiting for a file that keeps changing to settle.
const MAX_SETTLE_TIME: Duration = Duration::from_secs(10);
/// How many times to try placing edits whose text the file doesn't hold yet.
const PLACE_ATTEMPTS: usize = 3;

/// The file doesn't hold an edit's new text, which happens when the edit's write
/// hasn't reloaded yet.
#[derive(Debug)]
struct ChangeNotFound;

impl std::fmt::Display for ChangeNotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the file doesn't contain the agent's change")
    }
}

impl std::error::Error for ChangeNotFound {}

enum Placement {
    Done,
    /// The file or the pending edits changed during the last check.
    Changed,
}

/// One replacement an agent reported for a file: `new_text` took the place of
/// `old_text`, which is `None` when the agent created the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReportedEdit {
    pub old_text: Option<String>,
    pub new_text: String,
    /// Whether the file existed when the tool call that made this edit was announced,
    /// before its write landed, if that was checked in time.
    pub file_existed: Option<bool>,
}

impl AcpThread {
    /// Puts the file changes reported by the external agent's tool call `id` up for
    /// review, once the call has finished. The connection calls this after applying
    /// each live (not replayed) tool call update.
    pub fn review_external_agent_edits(&mut self, id: &acp_v2::ToolCallId, cx: &mut Context<Self>) {
        if !AgentSettings::get_global(cx).review_external_agent_edits
            || self.reviewed_external_edits.contains(id)
            // Remote files can't be compared with what the agent wrote from here.
            || !self.project.read(cx).is_local()
        {
            return;
        }
        let Some(index) = self.index_for_tool_call(id) else {
            return;
        };
        let AgentThreadEntry::ToolCall(call) = &self.entries[index] else {
            return;
        };
        if call.origin == ToolCallOrigin::Native {
            return;
        }
        if is_unfinished_edit(call) {
            // Agents often announce an edit before they write the file. Tracking an open
            // file from then on records its reload exactly. Noting whether the file
            // exists before the write tells a creation from an overwrite whose old text
            // the agent didn't report.
            let mut paths_to_check = Vec::new();
            for location in &call.locations {
                let buffer = self
                    .project
                    .read(cx)
                    .project_path_for_absolute_path(&location.path, cx)
                    .and_then(|project_path| {
                        self.project.read(cx).get_open_buffer(&project_path, cx)
                    });
                if let Some(buffer) = buffer {
                    self.action_log.update(cx, |action_log, cx| {
                        action_log.agent_will_write_file(buffer, cx)
                    });
                }
                // Recorded per call, so what one call found never speaks for a later
                // call to the same path, even when the first one never finished. Each
                // path is checked the first time the call names it, before its write
                // can land; `None` until the check finishes.
                let paths = self
                    .external_edit_paths_existed
                    .entry(id.clone())
                    .or_default();
                if !paths.contains_key(&location.path) {
                    paths.insert(location.path.clone(), None);
                    paths_to_check.push(location.path.clone());
                }
            }
            if !paths_to_check.is_empty() {
                let fs = self.project.read(cx).fs().clone();
                let id = id.clone();
                cx.spawn(async move |this, cx| {
                    for path in paths_to_check {
                        // A read error counts as existing, so the file is never taken
                        // for a creation that Reject would delete.
                        let existed = !matches!(fs.metadata(&path).await, Ok(None));
                        let recorded = this.update(cx, |thread, _| {
                            thread
                                .external_edit_paths_existed
                                .get_mut(&id)
                                .map(|paths| {
                                    // Once any check found the file, it existed: a
                                    // stale check never makes it look new.
                                    let found = paths.get(&path) == Some(&Some(true));
                                    paths.insert(path, Some(existed || found))
                                })
                                .is_some()
                        });
                        // The call's edits were already taken for review, or it ended.
                        if !matches!(recorded, Ok(true)) {
                            break;
                        }
                    }
                })
                .detach();
            }
            return;
        }
        match call.underlying_status() {
            ToolCallStatus::Completed => {}
            ToolCallStatus::Failed | ToolCallStatus::Rejected | ToolCallStatus::Canceled => {
                self.external_edit_paths_existed.remove(id);
                return;
            }
            _ => return,
        }
        let existed = self.external_edit_paths_existed.get(id);
        let mut edits_by_path = IndexMap::<PathBuf, Vec<ReportedEdit>>::default();
        for content in &call.structured_content {
            if let ToolCallContent::LegacyDiff { source, .. } = content {
                edits_by_path
                    .entry(source.path.clone())
                    .or_default()
                    .push(ReportedEdit {
                        old_text: source.old_text.clone(),
                        new_text: source.new_text.clone(),
                        file_existed: existed
                            .and_then(|paths| paths.get(&source.path).copied().flatten()),
                    });
            }
        }
        // Agents often finish a call first and send its diffs in a later update.
        if edits_by_path.is_empty() {
            return;
        }
        self.reviewed_external_edits.insert(id.clone());
        self.external_edit_paths_existed.remove(id);

        // Files the agent wrote through the editor (`fs/write_text_file`) are already
        // tracked as its edits; the action log leaves those as they are.
        for (path, edits) in edits_by_path {
            // Edits that land before the file reloads are undone together, since the
            // reload brings them all at once.
            if let Some(pending) = self.pending_external_edits.get_mut(&path) {
                pending.extend(edits);
                continue;
            }
            self.pending_external_edits.insert(path.clone(), edits);
            let review = review_file(self.project.clone(), path.clone(), cx);
            cx.spawn(async move |_: WeakEntity<AcpThread>, _: &mut AsyncApp| {
                if let Err(error) = review.await {
                    log::info!(
                        "Not reviewing the agent's change to {}: {error:#}",
                        path.display()
                    );
                }
            })
            .detach();
        }
    }
}

impl AcpThread {
    /// Checks again whether the files of the external agent's edit call `id` exist,
    /// for a call about to be allowed: a file created while it waited for permission
    /// existed before its write. Returns the check, which the permission answer waits
    /// for, or `None` when there's nothing to check.
    pub(crate) fn check_files_again_before_write(
        &mut self,
        id: &acp_v2::ToolCallId,
        cx: &mut Context<Self>,
    ) -> Option<Task<()>> {
        if !AgentSettings::get_global(cx).review_external_agent_edits
            || !self.project.read(cx).is_local()
        {
            return None;
        }
        let (_, call) = self.tool_call(id)?;
        let recorded = self.external_edit_paths_existed.get(id);
        // A call already checked as an edit is checked again even if its kind or
        // locations changed since, so nothing it recorded goes stale.
        if call.origin == ToolCallOrigin::Native
            || (call.reported_kind != Some(acp_v2::ToolKind::Edit) && recorded.is_none())
        {
            return None;
        }
        let mut paths: Vec<PathBuf> = call
            .locations
            .iter()
            .map(|location| location.path.clone())
            .chain(recorded.into_iter().flat_map(|paths| paths.keys().cloned()))
            .collect();
        paths.sort();
        paths.dedup();
        // A file already found existing stays that way, so it needn't be checked.
        paths.retain(|path| recorded.and_then(|paths| paths.get(path)) != Some(&Some(true)));
        if paths.is_empty() {
            return None;
        }
        let fs = self.project.read(cx).fs().clone();
        let id = id.clone();
        Some(cx.spawn(async move |this, cx| {
            for path in paths {
                // A read error counts as existing, as in the first check.
                let existed = !matches!(fs.metadata(&path).await, Ok(None));
                this.update(cx, |thread, _| {
                    let paths = thread
                        .external_edit_paths_existed
                        .entry(id.clone())
                        .or_default();
                    let found = paths.get(&path) == Some(&Some(true));
                    paths.insert(path, Some(existed || found));
                })
                .ok();
            }
        }))
    }
}

/// Whether `call` is an edit the agent announced but hasn't finished.
fn is_unfinished_edit(call: &ToolCall) -> bool {
    call.reported_kind == Some(acp_v2::ToolKind::Edit)
        && matches!(
            call.underlying_status(),
            ToolCallStatus::Pending | ToolCallStatus::InProgress
        )
}

impl AcpThread {
    /// Keeps the history of the user's edits that tells an external agent's writes on
    /// disk from those edits while reviewing them is on, and drops it otherwise. It must
    /// be on before the agent writes, since the reload can arrive before the agent
    /// reports the edit.
    pub(crate) fn sync_user_update_recording(
        action_log: &Entity<ActionLog>,
        project: &Entity<project::Project>,
        cx: &mut App,
    ) {
        let record = AgentSettings::get_global(cx).review_external_agent_edits
            && project.read(cx).is_local();
        action_log.update(cx, |action_log, cx| {
            action_log.set_record_user_updates(record, cx)
        });
    }

    /// Whether an external agent's edit to `path` is still running, so its write may
    /// not have reloaded yet.
    ///
    /// Only the current turn counts: a call left unfinished in an earlier turn, or
    /// replayed from history, won't write anything now.
    fn has_unfinished_edit_to(&self, path: &Path) -> bool {
        self.entries
            .iter()
            .rev()
            .take_while(|entry| !matches!(entry, AgentThreadEntry::UserMessage(_)))
            .any(|entry| {
                matches!(entry, AgentThreadEntry::ToolCall(call)
                    if call.origin != ToolCallOrigin::Native
                        && !self.reviewed_external_edits.contains(&call.id)
                        && is_unfinished_edit(call)
                        && call.locations.iter().any(|location| location.path == path))
            })
    }

    /// Keeps the edits of tool call `id` out of review, for calls replayed from history,
    /// so later updates to them don't put old edits up for review.
    pub fn skip_external_agent_edits(&mut self, id: &acp_v2::ToolCallId) {
        self.reviewed_external_edits.insert(id.clone());
    }
}

/// Waits for the file at `path` to reload, then reviews every edit reported for it
/// by then. The pending edits stay in `pending_external_edits` until this ends, so
/// edits reported meanwhile join this review instead of starting another.
fn review_file(
    project: Entity<project::Project>,
    path: PathBuf,
    cx: &mut Context<AcpThread>,
) -> Task<Result<()>> {
    cx.spawn(async move |this, cx| {
        let result = review_pending_edits(&this, &project, &path, cx).await;
        // Later edits start a new review.
        let dropped = this
            .update(cx, |thread, _| {
                if result.is_err() {
                    thread.pending_external_edits.remove(&path)
                } else {
                    None
                }
            })
            .ok()
            .flatten()
            .map_or(0, |edits| edits.len());
        if let Err(error) = &result
            && dropped > 0
        {
            log::warn!(
                "Dropping {dropped} reported edit(s) to {}: {error:#}",
                path.display()
            );
        }
        result
    })
}

async fn review_pending_edits(
    this: &WeakEntity<AcpThread>,
    project: &Entity<project::Project>,
    path: &Path,
    cx: &mut AsyncApp,
) -> Result<()> {
    let open = project.update(cx, |project, cx| {
        let project_path = project
            .project_path_for_absolute_path(path, cx)
            .context("the file is outside the project")?;
        anyhow::Ok(project.open_buffer(project_path, cx))
    })?;
    let buffer = open.await?;
    let fs = project.read_with(cx, |project, _| project.fs().clone());
    let mut attempt = 0;
    let mut settling = Duration::ZERO;
    loop {
        wait_for_reload(&buffer, fs.as_ref(), path, cx).await?;
        // A write that reached this reload may not be reported yet, and another may be
        // on its way. Only review once the file has stayed the same for a while.
        // Versions also catch a change that was later undone.
        let settled_version = buffer.read_with(cx, |buffer, _| buffer.version());
        let pending_count = this.read_with(cx, |thread, _| {
            thread.pending_external_edits.get(path).map_or(0, Vec::len)
        })?;
        // Time spent waiting for an edit call to finish is time the file may still be
        // about to change, so it doesn't count against the file's own settling.
        let waiting_for_edit =
            this.read_with(cx, |thread, _| thread.has_unfinished_edit_to(path))?;
        cx.background_executor().timer(QUIET_PERIOD).await;
        if !waiting_for_edit {
            settling += QUIET_PERIOD;
            if settling > MAX_SETTLE_TIME {
                bail!("the file kept changing");
            }
        }
        wait_for_reload(&buffer, fs.as_ref(), path, cx).await?;
        let placement = this.update(cx, |thread, cx| {
            let edits = thread
                .pending_external_edits
                .get(path)
                .context("no edits to review")?;
            if buffer.read(cx).version() != settled_version
                || edits.len() != pending_count
                || thread.has_unfinished_edit_to(path)
            {
                return Ok(Placement::Changed);
            }
            // Only the first edit can be a creation, so its call says whether the file
            // existed.
            let file_existed = edits.first().and_then(|edit| edit.file_existed);
            let before = text_before_edits(&buffer.read(cx).text(), edits, file_existed)?;
            thread.pending_external_edits.remove(path);
            thread.action_log.update(cx, |action_log, cx| {
                action_log.agent_wrote_file(buffer.clone(), before, cx)
            });
            anyhow::Ok(Placement::Done)
        })?;
        match placement {
            Ok(Placement::Done) => return Ok(()),
            Ok(Placement::Changed) => {}
            // The file may not have reloaded a newer edit yet.
            Err(error) if error.is::<ChangeNotFound>() => {
                attempt += 1;
                if attempt >= PLACE_ATTEMPTS {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// Waits until `buffer` holds what is on disk at `path`, which the agent just wrote.
async fn wait_for_reload(
    buffer: &Entity<Buffer>,
    fs: &dyn project::Fs,
    path: &Path,
    cx: &mut AsyncApp,
) -> Result<()> {
    let mut waited = Duration::ZERO;
    loop {
        let bytes = fs.load_bytes(path).await?;
        let (text, is_dirty, encoding) = buffer.read_with(cx, |buffer, _| {
            (buffer.text(), buffer.is_dirty(), buffer.encoding())
        });
        // Decode the way the buffer's reload does, which drops a byte order mark and
        // reads files that aren't UTF-8.
        let mut on_disk = encoding.decode(&bytes).0.into_owned();
        LineEnding::normalize(&mut on_disk);
        if text == on_disk {
            return Ok(());
        }
        if is_dirty {
            bail!("the file has unsaved changes, so it can't reload the agent's version");
        }
        if waited >= RELOAD_TIMEOUT {
            bail!("the file didn't reload the agent's version");
        }
        cx.background_executor().timer(RELOAD_POLL_INTERVAL).await;
        waited += RELOAD_POLL_INTERVAL;
    }
}

/// Rebuilds a file's text from before `edits` by undoing them, latest first, on
/// `current`. Returns `None` when the edits created the file.
///
/// `file_existed` says whether the file existed before the agent's write, when it's
/// known: agents that don't negotiate diffs send no old text for every write, even one
/// that replaced an existing file, so only a file that didn't exist is a creation.
///
/// Each edit's new text must appear exactly once, or the edit can't be placed.
pub(crate) fn text_before_edits(
    current: &str,
    edits: &[ReportedEdit],
    file_existed: Option<bool>,
) -> Result<Option<String>> {
    let mut text = current.to_string();
    for (index, edit) in edits.iter().enumerate().rev() {
        let mut new_text = edit.new_text.clone();
        LineEnding::normalize(&mut new_text);
        // Agents that read files as raw UTF-8 report the byte order mark at the start
        // of a file, which the buffer doesn't hold. Anywhere else, U+FEFF is content.
        if let Some(rest) = new_text.strip_prefix(BYTE_ORDER_MARK)
            && text.starts_with(rest)
        {
            if text.contains(new_text.as_str()) {
                bail!("the agent's change appears more than once in the file");
            }
            new_text = rest.to_string();
        }
        let Some(old_text) = &edit.old_text else {
            // Creating the file must be the first edit and leave exactly its text.
            if index == 0 && new_text == text && file_existed == Some(false) {
                return Ok(None);
            }
            bail!("the agent didn't report the file's old text");
        };
        let mut old_text = old_text.clone();
        LineEnding::normalize(&mut old_text);
        if new_text.is_empty() {
            if old_text.is_empty() {
                continue;
            }
            // A deletion can only be placed when it emptied the file.
            if text.is_empty() {
                text = without_byte_order_mark(old_text);
                continue;
            }
            bail!("can't tell where the agent deleted text");
        }
        let start = text
            .find(new_text.as_str())
            .ok_or_else(|| anyhow::Error::new(ChangeNotFound))?;
        // Look for another occurrence, including one that overlaps this one.
        let next_char = text[start..].chars().next().map_or(1, char::len_utf8);
        if text[start + next_char..].contains(new_text.as_str()) {
            bail!("the agent's change appears more than once in the file");
        }
        if start == 0 {
            old_text = without_byte_order_mark(old_text);
        }
        text.replace_range(start..start + new_text.len(), &old_text);
    }
    Ok(Some(text))
}

const BYTE_ORDER_MARK: char = '\u{feff}';

/// Drops the byte order mark from text that starts the file.
fn without_byte_order_mark(text: String) -> String {
    match text.strip_prefix(BYTE_ORDER_MARK) {
        Some(rest) => rest.to_string(),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(old_text: Option<&str>, new_text: &str) -> ReportedEdit {
        ReportedEdit {
            old_text: old_text.map(Into::into),
            new_text: new_text.into(),
            file_existed: None,
        }
    }

    #[test]
    fn test_text_before_edits() {
        // One snippet replacement.
        assert_eq!(
            text_before_edits("a\nB\nc\n", &[edit(Some("b"), "B")], Some(true)).unwrap(),
            Some("a\nb\nc\n".into())
        );
        // Whole-file old and new text.
        assert_eq!(
            text_before_edits("x\ny\n", &[edit(Some("x\n"), "x\ny\n")], Some(true)).unwrap(),
            Some("x\n".into())
        );
        // Several edits are undone latest first, so a later edit can build on an earlier one.
        assert_eq!(
            text_before_edits(
                "one TWO three\n",
                &[edit(Some("two"), "Two"), edit(Some("Two"), "TWO")],
                Some(true)
            )
            .unwrap(),
            Some("one two three\n".into())
        );
        // Reported Windows line endings match the buffer's normalized text.
        assert_eq!(
            text_before_edits("a\nB\nc\n", &[edit(Some("a\r\nb"), "a\r\nB")], Some(true)).unwrap(),
            Some("a\nb\nc\n".into())
        );
        // A byte order mark the agent read from the file isn't in the buffer.
        assert_eq!(
            text_before_edits(
                "A\nb\n",
                &[edit(Some("\u{feff}a"), "\u{feff}A")],
                Some(true)
            )
            .unwrap(),
            Some("a\nb\n".into())
        );
        assert_eq!(
            text_before_edits("new\n", &[edit(None, "\u{feff}new\n")], Some(false)).unwrap(),
            None
        );
        // U+FEFF anywhere but the start of the file is content, and stays.
        assert_eq!(
            text_before_edits("prefix B\n", &[edit(Some("\u{feff}b"), "B")], Some(true)).unwrap(),
            Some("prefix \u{feff}b\n".into())
        );
        assert_eq!(
            text_before_edits(
                "prefix \u{feff}B\n",
                &[edit(Some("\u{feff}b"), "\u{feff}B")],
                Some(true)
            )
            .unwrap(),
            Some("prefix \u{feff}b\n".into())
        );
        // Text at the start that also appears later with a real U+FEFF is ambiguous.
        assert!(
            text_before_edits(
                "A\nx \u{feff}A\n",
                &[edit(Some("\u{feff}a"), "\u{feff}A")],
                Some(true)
            )
            .is_err()
        );
        // A created file, also when the agent edited it again before it was reviewed.
        assert_eq!(
            text_before_edits("new\n", &[edit(None, "new\n")], Some(false)).unwrap(),
            None
        );
        assert_eq!(
            text_before_edits(
                "NEW\n",
                &[edit(None, "new\n"), edit(Some("new"), "NEW")],
                Some(false)
            )
            .unwrap(),
            None
        );
        // An emptied file.
        assert_eq!(
            text_before_edits("", &[edit(Some("gone\n"), "")], Some(true)).unwrap(),
            Some("gone\n".into())
        );

        // Edits that can't be placed.
        assert!(text_before_edits("B B\n", &[edit(Some("b"), "B")], Some(true)).is_err());
        // Overlapping occurrences are ambiguous too.
        assert!(text_before_edits("}\n}\n}\n", &[edit(Some("}\nx"), "}\n}")], Some(true)).is_err());
        assert!(text_before_edits("a\n", &[edit(Some("b"), "B")], Some(true)).is_err());
        assert!(text_before_edits("a\nc\n", &[edit(Some("b\n"), "")], Some(true)).is_err());
        // No old text only means a creation when the file didn't exist before, and an
        // agent that sends no old text may have overwritten an existing file.
        assert!(text_before_edits("other\n", &[edit(None, "new\n")], Some(false)).is_err());
        assert!(text_before_edits("other\n", &[edit(None, "other\n")], Some(true)).is_err());
        assert!(text_before_edits("other\n", &[edit(None, "other\n")], None).is_err());
    }
}
