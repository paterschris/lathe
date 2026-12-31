//! Lathe's `"structured"` prompt format for the `open_ai_compatible_api`
//! provider. Kept out of upstream files so merges from Zed stay small.

use std::{ops::Range, sync::Arc};

use anyhow::{Context as _, Result};
use cloud_llm_client::{
    PredictEditsRequestTrigger,
    predict_edits_v3::{
        PREDICT_EDITS_MODE_HEADER_NAME, PREDICT_EDITS_TRIGGER_HEADER_NAME, PredictEditsMode,
    },
    predict_edits_v4::{PredictEditsV4Request, PredictEditsV4Response},
};
use edit_prediction_types::PredictedCursorPosition;
use futures::AsyncReadExt as _;
use gpui::{App, AsyncApp, Entity, http_client};
use language::{
    Anchor, Buffer, BufferSnapshot, EditPredictionPromptFormat, OffsetRangeExt as _, Point,
    TextBufferSnapshot,
    language_settings::{OpenAiCompatibleEditPredictionSettings, all_language_settings},
};
use project::Project;
use serde::Serialize;
use settings::EditPredictionProvider;
use zeta_prompt::{
    ContextSource, RelatedFile,
    udiff::{DiffLine, FileStatus, Hunk},
};

use crate::{
    EditPredictionModel, Zeta2RawConfig,
    udiff::{locate_hunk, prediction_edits_for_single_file_diff_with_locator},
};

/// How much of an error response body to include in the error message, since a
/// misconfigured URL can return a whole HTML page.
const MAX_ERROR_BODY_CHARS: usize = 1024;

/// Whether to request editable context, which the structured format always
/// needs: the server has opted into returning patches that may edit elsewhere,
/// while the jumps feature flag only gates Zed's cloud rollout.
pub(crate) fn uses_structured_custom_server(model: EditPredictionModel, cx: &App) -> bool {
    let settings = &all_language_settings(None, cx).edit_predictions;
    matches!(model, EditPredictionModel::Zeta)
        && settings.provider == EditPredictionProvider::OpenAiCompatibleApi
        && settings
            .open_ai_compatible_api
            .as_ref()
            .is_some_and(|settings| {
                settings.prompt_format == EditPredictionPromptFormat::Structured
            })
}

/// Whether `custom_server_settings` select the structured format. The registry
/// already refuses it for Ollama; this guards any other way of getting here.
pub(crate) fn uses_structured_format(
    provider: EditPredictionProvider,
    custom_server_settings: Option<&OpenAiCompatibleEditPredictionSettings>,
) -> Result<bool> {
    let structured = custom_server_settings
        .is_some_and(|settings| settings.prompt_format == EditPredictionPromptFormat::Structured);
    anyhow::ensure!(
        !structured || provider == EditPredictionProvider::OpenAiCompatibleApi,
        "the \"structured\" edit prediction prompt format is only supported by the open_ai_compatible_api provider"
    );
    Ok(structured)
}

/// Whether to send a V4 (`Zeta3PromptInput`) request. A structured custom
/// server always gets one, whatever `allow_jump` says; any other custom server
/// gets a text prompt, as upstream.
pub(crate) fn sends_v4_request(
    allow_jump: bool,
    custom_server_settings: &Option<OpenAiCompatibleEditPredictionSettings>,
    raw_config: &Option<Zeta2RawConfig>,
) -> bool {
    match custom_server_settings {
        Some(settings) => settings.prompt_format == EditPredictionPromptFormat::Structured,
        None => allow_jump && raw_config.is_none(),
    }
}

/// The body of a structured request: what Zed's hosted model receives, plus
/// definitions the hosted model's request leaves out.
#[derive(Serialize)]
struct StructuredRequest {
    #[serde(flatten)]
    request: PredictEditsV4Request,
    /// Definitions of symbols near the cursor, for reference only.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    related_files: Vec<RelatedFile>,
}

impl StructuredRequest {
    fn new(input: zeta_prompt::Zeta3PromptInput, mut related_files: Vec<RelatedFile>) -> Self {
        // The cursor's file is already in the editable context in full.
        related_files.retain(|file| file.path != input.cursor_path);
        for file in &mut related_files {
            for excerpt in &mut file.excerpts {
                excerpt.context_source = ContextSource::Lsp;
            }
        }
        Self {
            request: PredictEditsV4Request { input },
            related_files,
        }
    }
}

/// Sends a request for the `"structured"` prompt format.
///
/// The request is a `POST` to `api_url` with a JSON body shaped like
/// [`PredictEditsV4Request`] (the fields of `zeta_prompt::Zeta3PromptInput`,
/// uncompressed) plus `related_files`, an `Authorization: Bearer <key>` header
/// when an API key is configured, and the `X-Zed-Predict-Edits-Mode` (`eager` or `subtle`) and
/// `X-Zed-Predict-Edits-Trigger` headers. All paths in the request are
/// project-relative paths whose first component is the worktree name, and the
/// cursor column counts UTF-8 bytes.
///
/// The server must reply with a 2xx status and a JSON body shaped like
/// [`PredictEditsV4Response`]: `{"request_id": "...", "patch": "...",
/// "model_version": "..."}` (`model_version` is optional). `patch` is a
/// unified diff that modifies one existing file, which may differ from the
/// cursor's file, using the same paths as the request (prefixed with `a/` and
/// `b/`, which unprefixed paths in a worktree named `a` or `b` would be
/// mistaken for, and double-quoted if they contain whitespace, quotes or
/// backslashes). Hunks are located by their context lines; line numbers in
/// `@@` headers only break ties. Added text may contain `<|user_cursor|>`
/// to place the cursor after the prediction is accepted. An empty `patch`
/// means no prediction.
pub(crate) async fn send_structured_custom_server_request(
    settings: &OpenAiCompatibleEditPredictionSettings,
    input: zeta_prompt::Zeta3PromptInput,
    related_files: Vec<RelatedFile>,
    trigger: PredictEditsRequestTrigger,
    mode: PredictEditsMode,
    api_key: Option<Arc<str>>,
    http_client: &Arc<dyn http_client::HttpClient>,
) -> Result<PredictEditsV4Response> {
    let request_body = serde_json::to_string(&StructuredRequest::new(input, related_files))?;
    let mut http_request_builder = http_client::Request::builder()
        .method(http_client::Method::POST)
        .uri(settings.api_url.as_ref())
        .header("Content-Type", "application/json")
        .header(PREDICT_EDITS_MODE_HEADER_NAME, mode.as_ref())
        .header(PREDICT_EDITS_TRIGGER_HEADER_NAME, trigger.as_ref());

    if let Some(api_key) = api_key {
        http_request_builder =
            http_request_builder.header("Authorization", format!("Bearer {}", api_key));
    }

    let http_request = http_request_builder.body(http_client::AsyncBody::from(request_body))?;

    let mut response = http_client.send(http_request).await?;
    let status = response.status();
    let mut body = String::new();
    response.body_mut().read_to_string(&mut body).await?;

    if !status.is_success() {
        anyhow::bail!(
            "custom server error: {} - {}",
            status,
            util::truncate_and_trailoff(&body, MAX_ERROR_BODY_CHARS)
        );
    }

    serde_json::from_str(&body).context("Failed to parse structured edit prediction response")
}

/// Resolves a V4 patch into buffer edits. Structured patches come from servers
/// outside Zed, so they are matched more strictly than hosted Zeta's (see
/// [`locate_structured_hunk`]).
pub(crate) async fn prediction_edits_for_patch(
    patch: &str,
    project: &Entity<Project>,
    structured: bool,
    cx: &mut AsyncApp,
) -> Result<
    Option<(
        Entity<Buffer>,
        BufferSnapshot,
        Vec<(Range<Anchor>, Arc<str>)>,
        Option<PredictedCursorPosition>,
    )>,
> {
    if !structured {
        return prediction_edits_for_single_file_diff_with_locator(
            patch,
            project,
            &locate_hunk,
            cx,
        )
        .await;
    }

    let context_free_hunks_allowed = all_hunks_start_before_first_line(patch);
    let locator = |hunk: &mut Hunk,
                   buffer: &TextBufferSnapshot,
                   ranges: &[Range<Anchor>],
                   status: FileStatus| {
        locate_structured_hunk(hunk, buffer, ranges, status, context_free_hunks_allowed)
    };
    prediction_edits_for_single_file_diff_with_locator(patch, project, &locator, cx).await
}

/// Like [`locate_hunk`], with two differences for patches from outside Zed:
///
/// - A hunk with no context or removed lines (such as a `diff -U0` insertion)
///   has nothing to locate it by, so it is refused unless the file is empty or
///   `context_free_hunks_allowed` (see [`all_hunks_start_before_first_line`]).
/// - When the context also matches one line earlier (runs of identical lines),
///   `str::match_indices` skips the overlapping match on the hunk's own line,
///   so that match is searched for before falling back to [`locate_hunk`].
fn locate_structured_hunk(
    hunk: &mut Hunk,
    buffer: &TextBufferSnapshot,
    ranges: &[Range<Anchor>],
    status: FileStatus,
    context_free_hunks_allowed: bool,
) -> Result<usize> {
    if status != FileStatus::Created && hunk.context.is_empty() {
        anyhow::ensure!(
            buffer.is_empty() || context_free_hunks_allowed,
            "Hunk has no context or removed lines to locate it by"
        );
        return Ok(0);
    }

    let located = locate_hunk(hunk, buffer, ranges, status);
    let Some(expected_row) = hunk.start_line else {
        return located;
    };
    if let Ok(offset) = located
        && buffer.offset_to_point(offset).row == expected_row
    {
        return located;
    }
    match overlapping_match_on_row(buffer, ranges, &hunk.context, expected_row) {
        Some(offset) => Ok(offset),
        None => located,
    }
}

/// Returns the start of `expected_row` if `context` occurs there, whether or
/// not that occurrence overlaps an earlier one.
fn overlapping_match_on_row(
    buffer: &TextBufferSnapshot,
    ranges: &[Range<Anchor>],
    context: &str,
    expected_row: u32,
) -> Option<usize> {
    if context.is_empty() || expected_row > buffer.max_point().row {
        return None;
    }
    let start = buffer.point_to_offset(Point::new(expected_row, 0));
    let end = start + context.len();
    // A context without a trailing newline can only match at the end of the file.
    let complete = context.ends_with('\n') || end == buffer.len();
    let in_range = ranges.iter().any(|range| {
        let range = range.to_offset(buffer);
        range.start <= start && end <= range.end
    });
    if !complete || !in_range {
        return None;
    }
    // The context can't match if it would end inside a multi-byte character,
    // and reading up to such an offset panics.
    if end > buffer.len() || buffer.clip_offset(end, text::Bias::Left) != end {
        return None;
    }
    let mut remaining = context;
    for chunk in buffer.text_for_range(start..end) {
        remaining = remaining.strip_prefix(chunk)?;
    }
    remaining.is_empty().then_some(start)
}

/// Whether every hunk header in `patch` puts its hunk before the first line
/// (`@@ -0,0 ...`), the only place a hunk with no context or removed lines can
/// be located in a non-empty file. The parser turns both `@@ -0,0` and
/// `@@ -1,0` (insert after the first line) into start line 0, so this reads the
/// header text. It looks at the whole patch rather than matching each header to
/// the parser's hunks, which would have to repeat the parser's rules for
/// skipped and header-like lines; a patch mixing such an insertion with other
/// hunks is refused, which is safe.
fn all_hunks_start_before_first_line(patch: &str) -> bool {
    let mut headers = patch
        .lines()
        .filter(|line| matches!(DiffLine::parse(line), DiffLine::HunkHeader(_)))
        .peekable();
    headers.peek().is_some() && headers.all(|header| raw_old_start(header) == Some(0))
}

fn raw_old_start(header: &str) -> Option<u32> {
    let old_range = header
        .strip_prefix("@@")?
        .split_whitespace()
        .next()?
        .strip_prefix('-')?;
    old_range.split(',').next()?.parse().ok()
}

#[cfg(test)]
#[path = "lathe_structured/tests.rs"]
mod tests;
