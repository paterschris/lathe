use std::{ops::Range, path::Path, sync::Arc};

use client::{Client, RefreshLlmTokenListener, test::FakeServer};
use clock::FakeSystemClock;
use cloud_llm_client::{
    EditPredictionRejectReason, PredictEditsRequestTrigger,
    predict_edits_v4::{PredictEditsV4Request, PredictEditsV4Response},
};
use db::AppDatabase;
use feature_flags::{FeatureFlag as _, FeatureFlagAppExt as _, FeatureFlagsSettings};
use gpui::{
    App, AppContext as _, BorrowAppContext as _, Entity, Task, TestAppContext, UpdateGlobal as _,
    http_client::{self, FakeHttpClient, Method},
};
use indoc::indoc;
use language::{Anchor, Buffer, Point, ToOffset as _};
use parking_lot::Mutex;
use pretty_assertions::assert_eq;
use project::{FakeFs, Project};
use serde_json::json;
use settings::SettingsStore;
use util::path;

use super::*;
use crate::{
    EditPredictionJumpsFeatureFlag, EditPredictionModel, EditPredictionStore,
    prediction::EditPredictionResult,
};

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(AppDatabase::test_new());
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        // Structured requests must not depend on Zed's jumps rollout flag.
        SettingsStore::update_global(cx, |store, cx| {
            store.register_setting::<FeatureFlagsSettings>();
            store.update_user_settings(cx, |content| {
                content.feature_flags.get_or_insert_default().insert(
                    EditPredictionJumpsFeatureFlag::NAME.to_string(),
                    "off".to_string(),
                );
            });
        });
        cx.update_flags(false, vec![]);
    });
}

fn from_completion_edits(
    editor_edits: &[(Range<Anchor>, Arc<str>)],
    buffer: &Entity<Buffer>,
    cx: &App,
) -> Vec<(Range<usize>, Arc<str>)> {
    let buffer = buffer.read(cx);
    editor_edits
        .iter()
        .map(|(range, text)| {
            (
                range.start.to_offset(buffer)..range.end.to_offset(buffer),
                text.clone(),
            )
        })
        .collect()
}

struct StructuredServerRequest {
    headers: http_client::http::HeaderMap,
    body: serde_json::Value,
}

async fn make_structured_test_ep_store(
    provider: settings::EditPredictionProvider,
    cx: &mut TestAppContext,
) -> (
    Entity<EditPredictionStore>,
    Arc<Mutex<(u16, String)>>,
    Arc<Mutex<Vec<StructuredServerRequest>>>,
) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store: &mut SettingsStore, cx| {
            store.update_user_settings(cx, |settings| {
                let custom_settings = settings::CustomEditPredictionProviderSettingsContent {
                    api_url: Some("http://localhost:8794/predict".to_string()),
                    model: Some("local-structured".to_string()),
                    prompt_format: Some(settings::EditPredictionPromptFormatContent::Structured),
                    max_output_tokens: Some(64),
                    prediction_debounce: None,
                };
                let mut edit_predictions = settings::EditPredictionSettingsContent {
                    provider: Some(provider),
                    ..Default::default()
                };
                if provider == settings::EditPredictionProvider::Ollama {
                    edit_predictions.ollama = Some(settings::OllamaEditPredictionSettingsContent {
                        model: Some(settings::OllamaModelName("local-structured".to_string())),
                        api_url: custom_settings.api_url,
                        prompt_format: custom_settings.prompt_format,
                        max_output_tokens: custom_settings.max_output_tokens,
                        prediction_debounce: None,
                    });
                } else {
                    edit_predictions.open_ai_compatible_api = Some(custom_settings);
                }
                settings.project.all_languages.edit_predictions = Some(edit_predictions);
            });
        });
    });

    let response = Arc::new(Mutex::new((200, String::new())));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let http_client = FakeHttpClient::create({
        let response = response.clone();
        let requests = requests.clone();
        move |request| {
            let response = response.clone();
            let requests = requests.clone();
            let method = request.method().clone();
            let uri = request.uri().path().to_string();
            let headers = request.headers().clone();
            let mut body = request.into_body();
            async move {
                match (method, uri.as_str()) {
                    (Method::POST, "/predict") => {
                        let mut body_bytes = Vec::new();
                        body.read_to_end(&mut body_bytes)
                            .await
                            .expect("fake structured server should read request body");
                        let body: serde_json::Value = serde_json::from_slice(&body_bytes)
                            .expect("structured requests should be uncompressed JSON");
                        requests
                            .lock()
                            .push(StructuredServerRequest { headers, body });

                        let (status, body) = response.lock().clone();
                        Ok(http_client::Response::builder()
                            .status(status)
                            .body(body.into())
                            .unwrap())
                    }
                    _ => Ok(http_client::Response::builder()
                        .status(404)
                        .body("Not Found".to_string().into())
                        .unwrap()),
                }
            }
        }
    });

    cx.update(|cx| {
        cx.set_http_client(http_client.clone());
    });
    let client =
        cx.update(|cx| Client::new(Arc::new(FakeSystemClock::new()), http_client.clone(), cx));
    let user_store = cx.update(|cx| cx.new(|cx| client::UserStore::new(client.clone(), cx)));
    cx.update(|cx| {
        RefreshLlmTokenListener::register(client.clone(), user_store.clone(), cx);
    });
    let _server = FakeServer::for_client(42, &client, cx).await;

    let ep_store = cx.new(|cx| {
        let mut ep_store = EditPredictionStore::new(client, user_store, cx);
        ep_store.set_edit_prediction_model(EditPredictionModel::Zeta);
        ep_store
    });

    (ep_store, response, requests)
}

async fn structured_test_project(
    cx: &mut TestAppContext,
) -> (Entity<Project>, Entity<Buffer>, Entity<Buffer>) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/root",
        json!({
            "main.rs": "fn main() {\n    let total = add(1, 2);\n}\n",
            "math.rs": "fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
        }),
    )
    .await;
    let project = Project::test(fs, vec![path!("/root").as_ref()], cx).await;
    let mut buffers = Vec::new();
    for path in [path!("/root/main.rs"), path!("/root/math.rs")] {
        let buffer = project
            .update(cx, |project, cx| {
                let path = project.find_project_path(path, cx).unwrap();
                project.open_buffer(path, cx)
            })
            .await
            .unwrap();
        buffers.push(buffer);
    }
    let math_buffer = buffers.pop().unwrap();
    let main_buffer = buffers.pop().unwrap();
    (project, main_buffer, math_buffer)
}

async fn expect_structured_error(
    task: Task<Result<Option<EditPredictionResult>>>,
) -> anyhow::Error {
    match task.await {
        Ok(_) => panic!("expected the structured prediction request to fail"),
        Err(error) => error,
    }
}

fn request_structured_prediction(
    ep_store: &Entity<EditPredictionStore>,
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    cursor: Point,
    cx: &mut TestAppContext,
) -> Task<Result<Option<EditPredictionResult>>> {
    let cursor = buffer.read_with(cx, |buffer, _| buffer.anchor_before(cursor));
    ep_store.update(cx, |ep_store, cx| {
        ep_store.register_buffer(buffer, project, cx);
        ep_store.request_prediction(
            project,
            buffer,
            cursor,
            PredictEditsRequestTrigger::Other,
            cx,
        )
    })
}

#[gpui::test]
async fn test_structured_custom_server_cross_file_prediction(cx: &mut TestAppContext) {
    init_test(cx);
    let (project, main_buffer, math_buffer) = structured_test_project(cx).await;
    let (ep_store, response, requests) =
        make_structured_test_ep_store(settings::EditPredictionProvider::OpenAiCompatibleApi, cx)
            .await;
    *response.lock() = (
        200,
        serde_json::to_string(&PredictEditsV4Response {
            request_id: "structured-1".to_string(),
            patch: indoc! {"
                --- a/root/math.rs
                +++ b/root/math.rs
                @@ -1,3 +1,3 @@
                -fn add(a: i32, b: i32) -> i32 {
                +fn add(a: i64, b: i64) -> i64 {
                     a + b
                 }
            "}
            .to_string(),
            model_version: Some("local-structured-v1".to_string()),
        })
        .unwrap(),
    );

    let result =
        request_structured_prediction(&ep_store, &project, &main_buffer, Point::new(1, 14), cx)
            .await
            .unwrap()
            .expect("expected a structured prediction");

    let requests = std::mem::take(&mut *requests.lock());
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.headers["X-Zed-Predict-Edits-Mode"], "eager");
    assert_eq!(request.headers["X-Zed-Predict-Edits-Trigger"], "other");
    assert!(request.headers.get("Content-Encoding").is_none());
    let parsed: PredictEditsV4Request = serde_json::from_value(request.body.clone()).unwrap();
    assert_eq!(parsed.input.cursor_path.as_ref(), Path::new("root/main.rs"));
    assert_eq!(
        (
            parsed.input.cursor_position.row,
            parsed.input.cursor_position.column
        ),
        (1, 14)
    );
    let cursor_file = parsed
        .input
        .editable_context
        .iter()
        .find(|file| file.path.as_ref() == Path::new("root/main.rs"))
        .expect("editable context should include the cursor's file");
    assert!(
        cursor_file
            .excerpts
            .iter()
            .any(|excerpt| excerpt.text.contains("let total = add(1, 2);"))
    );
    assert!(request.body.get("prompt").is_none());

    let prediction = result.prediction;
    assert_eq!(prediction.id.0.as_ref(), "structured-1");
    assert_eq!(
        prediction.model_version.as_deref(),
        Some("local-structured-v1")
    );
    assert_eq!(prediction.buffer.entity_id(), math_buffer.entity_id());
    let edits = cx.update(|cx| from_completion_edits(&prediction.edits, &math_buffer, cx));
    assert_eq!(
        edits,
        vec![
            (10..13, "i64".into()),
            (18..21, "i64".into()),
            (26..29, "i64".into()),
        ]
    );
}

#[gpui::test]
async fn test_structured_custom_server_empty_patch_is_no_prediction(cx: &mut TestAppContext) {
    init_test(cx);
    let (project, main_buffer, _math_buffer) = structured_test_project(cx).await;
    let (ep_store, response, requests) =
        make_structured_test_ep_store(settings::EditPredictionProvider::OpenAiCompatibleApi, cx)
            .await;
    *response.lock() = (
        200,
        r#"{"request_id": "structured-empty", "patch": ""}"#.to_string(),
    );

    let result =
        request_structured_prediction(&ep_store, &project, &main_buffer, Point::new(1, 0), cx)
            .await
            .unwrap()
            .expect("an empty patch should still produce a result");

    assert_eq!(requests.lock().len(), 1);
    assert!(result.prediction.edits.is_empty());
    assert_eq!(
        result.reject_reason,
        Some(EditPredictionRejectReason::Empty)
    );
}

#[gpui::test]
async fn test_structured_custom_server_errors(cx: &mut TestAppContext) {
    init_test(cx);
    let (project, main_buffer, _math_buffer) = structured_test_project(cx).await;
    let (ep_store, response, _requests) =
        make_structured_test_ep_store(settings::EditPredictionProvider::OpenAiCompatibleApi, cx)
            .await;

    *response.lock() = (500, "model crashed".to_string());
    let error = expect_structured_error(request_structured_prediction(
        &ep_store,
        &project,
        &main_buffer,
        Point::new(1, 0),
        cx,
    ))
    .await;
    assert!(error.to_string().contains("500"), "{error:?}");
    assert!(error.to_string().contains("model crashed"), "{error:?}");

    *response.lock() = (200, "not json".to_string());
    let error = expect_structured_error(request_structured_prediction(
        &ep_store,
        &project,
        &main_buffer,
        Point::new(1, 0),
        cx,
    ))
    .await;
    assert!(
        error
            .to_string()
            .contains("Failed to parse structured edit prediction response"),
        "{error:?}"
    );
}

#[gpui::test]
async fn test_structured_prompt_format_rejected_for_ollama(cx: &mut TestAppContext) {
    init_test(cx);
    let (project, main_buffer, _math_buffer) = structured_test_project(cx).await;
    let (ep_store, _response, requests) =
        make_structured_test_ep_store(settings::EditPredictionProvider::Ollama, cx).await;

    let error = expect_structured_error(request_structured_prediction(
        &ep_store,
        &project,
        &main_buffer,
        Point::new(1, 0),
        cx,
    ))
    .await;
    assert!(
        error.to_string().contains("open_ai_compatible_api"),
        "{error:?}"
    );
    assert!(requests.lock().is_empty());
}

#[gpui::test]
async fn test_structured_custom_server_error_body_is_truncated(cx: &mut TestAppContext) {
    init_test(cx);
    let (project, main_buffer, _math_buffer) = structured_test_project(cx).await;
    let (ep_store, response, _requests) =
        make_structured_test_ep_store(settings::EditPredictionProvider::OpenAiCompatibleApi, cx)
            .await;

    *response.lock() = (404, "x".repeat(MAX_ERROR_BODY_CHARS * 4));
    let error = expect_structured_error(request_structured_prediction(
        &ep_store,
        &project,
        &main_buffer,
        Point::new(1, 0),
        cx,
    ))
    .await;
    let message = error.to_string();
    assert!(message.contains("404"), "{message}");
    assert!(
        message.len() < MAX_ERROR_BODY_CHARS * 2,
        "{}",
        message.len()
    );
}

async fn apply_patch(
    content: &str,
    patch: &str,
    structured: bool,
    cx: &mut TestAppContext,
) -> Result<String> {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/root"), json!({ "file": content }))
        .await;
    let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
    let (buffer, _snapshot, edits, _cursor_position) =
        prediction_edits_for_patch(patch, &project, structured, &mut cx.to_async())
            .await?
            .context("patch resolved to no file")?;
    buffer.update(cx, |buffer, cx| buffer.edit(edits, None, cx));
    Ok(buffer.read_with(cx, |buffer, _| buffer.text()))
}

#[gpui::test]
async fn test_structured_patch_refuses_context_free_hunks(cx: &mut TestAppContext) {
    init_test(cx);

    // A `diff -U0` insertion after line 1 has nothing to locate it by.
    let after_first_line = indoc! {"
        --- a/root/file
        +++ b/root/file
        @@ -1,0 +2 @@
        +middle
    "};
    assert!(
        apply_patch("one\ntwo\n", after_first_line, true, cx)
            .await
            .is_err()
    );
    // Hosted Zeta keeps upstream's behavior.
    assert_eq!(
        apply_patch("one\ntwo\n", after_first_line, false, cx)
            .await
            .unwrap(),
        "middle\none\ntwo\n"
    );

    // `-0,0` puts the insertion before the first line, so it can be located.
    let before_first_line = indoc! {"
        --- a/root/file
        +++ b/root/file
        @@ -0,0 +1 @@
        +first
    "};
    assert_eq!(
        apply_patch("one\ntwo\n", before_first_line, true, cx)
            .await
            .unwrap(),
        "first\none\ntwo\n"
    );

    // In an empty file the only place to insert is the start.
    let into_empty_file = indoc! {"
        --- a/root/file
        +++ b/root/file
        @@ -1,0 +1 @@
        +first
    "};
    assert_eq!(
        apply_patch("", into_empty_file, true, cx).await.unwrap(),
        "first\n"
    );
}

#[gpui::test]
async fn test_structured_patch_repeated_lines_use_line_number(cx: &mut TestAppContext) {
    init_test(cx);

    // The context (three "x" lines) also matches starting one line earlier, and
    // that earlier match hides this one from `match_indices`.
    let patch = indoc! {"
        --- a/root/file
        +++ b/root/file
        @@ -2,3 +2,4 @@
         x
         x
         x
        +y
    "};
    assert_eq!(
        apply_patch("x\nx\nx\nx\n", patch, true, cx).await.unwrap(),
        "x\nx\nx\nx\ny\n"
    );
    // Hosted Zeta keeps upstream's behavior: the single visible match.
    assert_eq!(
        apply_patch("x\nx\nx\nx\n", patch, false, cx).await.unwrap(),
        "x\nx\nx\ny\nx\n"
    );

    // Line numbers that point nowhere useful use the single visible match.
    let patch = indoc! {"
        --- a/root/file
        +++ b/root/file
        @@ -40,3 +40,4 @@
         x
         x
         x
        +y
    "};
    assert_eq!(
        apply_patch("x\nx\nx\nx\n", patch, true, cx).await.unwrap(),
        "x\nx\nx\ny\nx\n"
    );
}

#[gpui::test]
async fn test_structured_patch_stated_line_ending_inside_a_character(cx: &mut TestAppContext) {
    init_test(cx);

    // Checking for the context on the stated line ends partway through the emoji.
    let patch = indoc! {"
        --- a/root/file
        +++ b/root/file
        @@ -2,1 +2,2 @@
         a
        +b
    "};
    assert_eq!(
        apply_patch("a\n😀\n", patch, true, cx).await.unwrap(),
        "a\nb\n😀\n"
    );
}

#[gpui::test]
async fn test_structured_patch_ignores_overlapping_match_inside_a_line(cx: &mut TestAppContext) {
    init_test(cx);

    // "a\nba\n" also occurs starting at the second character of line 2,
    // overlapping the match on line 1. That occurrence isn't a line start, so
    // the single real match is used.
    let patch = indoc! {"
        --- a/root/file
        +++ b/root/file
        @@ -2,2 +2,3 @@
         a
         ba
        +c
    "};
    assert_eq!(
        apply_patch("a\nba\nba\n", patch, true, cx).await.unwrap(),
        "a\nba\nc\nba\n"
    );
}

#[gpui::test]
async fn test_structured_patch_refuses_context_free_hunks_it_cannot_place(cx: &mut TestAppContext) {
    init_test(cx);

    // Each of these has a context-free hunk that does not insert before the
    // first line, or headers that don't say where it goes.
    for patch in [
        indoc! {"
            --- a/root/file
            +++ b/root/file
            @@ -0,0 +0,0 @@
            @@ -1,0 +2 @@
            +inserted
        "},
        indoc! {"
            --- a/root/file
            +++ b/root/file
            @@ ... @@
            +first
            @@ -0,0 +1 @@
            +second
        "},
        indoc! {"
            --- a/root/file
            +++ b/root/file
            @@ -0,0 +1 @@
            +first
            @@ -2,0 +3 @@
            +third
        "},
    ] {
        assert!(
            apply_patch("one\ntwo\n", patch, true, cx).await.is_err(),
            "{patch}"
        );
    }

    // A context-free hunk is located by a header that inserts before the
    // first line, even when its counts claim more lines than follow.
    let patch = indoc! {"
        --- a/root/file
        +++ b/root/file
        @@ -0,0 +1,3 @@
        +first
    "};
    assert_eq!(
        apply_patch("one\ntwo\n", patch, true, cx).await.unwrap(),
        "first\none\ntwo\n"
    );
}

#[test]
fn test_all_hunks_start_before_first_line() {
    assert!(all_hunks_start_before_first_line(indoc! {"
        --- a/file
        +++ b/file
        @@ -0,0 +1 @@
        +first
    "}));
    assert!(!all_hunks_start_before_first_line(indoc! {"
        --- a/file
        +++ b/file
        @@ -1,0 +2 @@
        +second
    "}));
    assert!(!all_hunks_start_before_first_line(indoc! {"
        --- a/file
        +++ b/file
        +no header
    "}));
}
