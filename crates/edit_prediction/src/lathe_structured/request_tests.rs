use std::{ops::Range, path::Path, sync::Arc};

use anyhow::Result;
use client::{Client, RefreshLlmTokenListener, test::FakeServer};
use clock::FakeSystemClock;
use cloud_llm_client::{
    EditPredictionRejectReason, PredictEditsRequestTrigger,
    predict_edits_v4::{PredictEditsV4Request, PredictEditsV4Response},
};
use futures::AsyncReadExt as _;
use gpui::{
    App, AppContext as _, BorrowAppContext as _, Entity, Task, TestAppContext,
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

use super::{super::MAX_ERROR_BODY_CHARS, init_test};
use crate::{EditPredictionModel, EditPredictionStore, prediction::EditPredictionResult};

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
