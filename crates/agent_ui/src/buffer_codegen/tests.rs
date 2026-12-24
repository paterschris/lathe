mod autoindent;
mod tool_completion;
mod tool_completion_rejections;

use super::*;
use futures::{
    Stream,
    stream::{self},
};
use gpui::TestAppContext;
use indoc::indoc;
use language::{Buffer, Point};
use language_model::fake_provider::FakeLanguageModelProvider;
use language_model::{
    LanguageModelCompletionError, LanguageModelCompletionEvent, LanguageModelRegistry,
    LanguageModelToolUse, StopReason, TokenUsage,
};
use languages::rust_lang;
use rand::prelude::*;
use settings::SettingsStore;
use std::{future, sync::Arc};

#[gpui::test]
async fn test_inactive_codegen_alternative(cx: &mut TestAppContext) {
    init_test(cx);

    let text = indoc! {"
            fn main() {
                let x = 0;
            }
        "};
    let buffer = cx.new(|cx| Buffer::local(text, cx).with_language(rust_lang(), cx));
    let buffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx));
    let range = buffer.read_with(cx, |buffer, cx| {
        let snapshot = buffer.snapshot(cx);
        snapshot.anchor_before(Point::new(1, 0))..snapshot.anchor_after(Point::new(1, 14))
    });
    let prompt_builder = Arc::new(PromptBuilder::new(None).unwrap());
    let codegen = cx.new(|cx| {
        CodegenAlternative::new(
            buffer.clone(),
            range.clone(),
            false,
            prompt_builder,
            Uuid::new_v4(),
            cx,
        )
    });

    let chunks_tx = simulate_response_stream(&codegen, cx);
    chunks_tx
        .unbounded_send("let mut x = 0;\nx += 1;".to_string())
        .unwrap();
    drop(chunks_tx);
    cx.run_until_parked();

    // The codegen is inactive, so the buffer doesn't get modified.
    assert_eq!(
        buffer.read_with(cx, |buffer, cx| buffer.snapshot(cx).text()),
        text
    );

    // Activating the codegen applies the changes.
    codegen.update(cx, |codegen, cx| codegen.set_active(true, cx));
    assert_eq!(
        buffer.read_with(cx, |buffer, cx| buffer.snapshot(cx).text()),
        indoc! {"
                fn main() {
                    let mut x = 0;
                    x += 1;
                }
            "}
    );

    // Deactivating the codegen undoes the changes.
    codegen.update(cx, |codegen, cx| codegen.set_active(false, cx));
    cx.run_until_parked();
    assert_eq!(
        buffer.read_with(cx, |buffer, cx| buffer.snapshot(cx).text()),
        text
    );
}

// When not streaming tool calls, we strip backticks as part of parsing the model's
// plain text response. This is a regression test for a bug where we stripped
// backticks incorrectly.
#[gpui::test]
async fn test_allows_model_to_output_backticks(cx: &mut TestAppContext) {
    init_test(cx);
    let text = "- Improved; `cmd+click` behavior. Now requires `cmd` to be pressed before the click starts or it doesn't run. ([#44579](https://github.com/zed-industries/zed/pull/44579); thanks [Zachiah](https://github.com/Zachiah))";
    let buffer = cx.new(|cx| Buffer::local("", cx));
    let buffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx));
    let range = buffer.read_with(cx, |buffer, cx| {
        let snapshot = buffer.snapshot(cx);
        snapshot.anchor_before(Point::new(0, 0))..snapshot.anchor_after(Point::new(0, 0))
    });
    let prompt_builder = Arc::new(PromptBuilder::new(None).unwrap());
    let codegen = cx.new(|cx| {
        CodegenAlternative::new(
            buffer.clone(),
            range.clone(),
            true,
            prompt_builder,
            Uuid::new_v4(),
            cx,
        )
    });

    let events_tx = simulate_tool_based_completion(&codegen, cx);
    let chunk_len = text.find('`').unwrap();
    events_tx
        .unbounded_send(rewrite_tool_use("tool_1", &text[..chunk_len], false))
        .unwrap();
    events_tx
        .unbounded_send(rewrite_tool_use("tool_1", &text, true))
        .unwrap();
    events_tx
        .unbounded_send(LanguageModelCompletionEvent::Stop(StopReason::EndTurn))
        .unwrap();
    drop(events_tx);
    cx.run_until_parked();

    assert_eq!(
        buffer.read_with(cx, |buffer, cx| buffer.snapshot(cx).text()),
        text
    );
}

#[gpui::test]
async fn test_start_clears_previous_failure(cx: &mut TestAppContext) {
    let (_buffer, codegen) = new_tool_based_codegen(cx);
    cx.update(|cx| AgentSettings::register(cx));
    let events_tx = simulate_tool_based_completion(&codegen, cx);

    events_tx
        .unbounded_send(failure_tool_use("Cannot rewrite selection", true))
        .unwrap();
    drop(events_tx);
    cx.run_until_parked();
    assert_eq!(
        codegen.read_with(cx, |codegen, _cx| codegen.current_failure()),
        Some("Cannot rewrite selection".into())
    );

    codegen.update(cx, |codegen, cx| {
        codegen
            .start(
                "Rewrite the selection".into(),
                Task::ready(None).shared(),
                LanguageModelRegistry::read_global(cx)
                    .default_model()
                    .unwrap(),
                cx,
            )
            .unwrap();
    });

    assert_eq!(
        codegen.read_with(cx, |codegen, _cx| codegen.current_failure()),
        None
    );
}

#[gpui::test]
async fn test_strip_invalid_spans_from_codeblock() {
    assert_chunks("Lorem ipsum dolor", "Lorem ipsum dolor").await;
    assert_chunks("```\nLorem ipsum dolor", "Lorem ipsum dolor").await;
    assert_chunks("```\nLorem ipsum dolor\n```", "Lorem ipsum dolor").await;
    assert_chunks(
        "```html\n```js\nLorem ipsum dolor\n```\n```",
        "```js\nLorem ipsum dolor\n```",
    )
    .await;
    assert_chunks("``\nLorem ipsum dolor\n```", "``\nLorem ipsum dolor\n```").await;
    assert_chunks("Lorem<|CURSOR|> ipsum", "Lorem ipsum").await;
    assert_chunks("Lorem ipsum", "Lorem ipsum").await;
    assert_chunks("```\n<|CURSOR|>Lorem ipsum\n```", "Lorem ipsum").await;

    async fn assert_chunks(text: &str, expected_text: &str) {
        for chunk_size in 1..=text.len() {
            let actual_text = StripInvalidSpans::new(chunks(text, chunk_size))
                .map(|chunk| chunk.unwrap())
                .collect::<String>()
                .await;
            assert_eq!(
                actual_text, expected_text,
                "failed to strip invalid spans, chunk size: {}",
                chunk_size
            );
        }
    }

    fn chunks(text: &str, size: usize) -> impl Stream<Item = Result<String>> {
        stream::iter(
            text.chars()
                .collect::<Vec<_>>()
                .chunks(size)
                .map(|chunk| Ok(chunk.iter().collect::<String>()))
                .collect::<Vec<_>>(),
        )
    }
}

fn init_test(cx: &mut TestAppContext) {
    cx.update(LanguageModelRegistry::test);
    cx.set_global(cx.update(SettingsStore::test));
}

fn new_tool_based_codegen(
    cx: &mut TestAppContext,
) -> (Entity<MultiBuffer>, Entity<CodegenAlternative>) {
    init_test(cx);
    let buffer = cx.new(|cx| Buffer::local("", cx));
    let buffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx));
    let range = buffer.read_with(cx, |buffer, cx| {
        let snapshot = buffer.snapshot(cx);
        snapshot.anchor_before(Point::new(0, 0))..snapshot.anchor_after(Point::new(0, 0))
    });
    let prompt_builder = Arc::new(PromptBuilder::new(None).unwrap());
    let codegen = cx.new(|cx| {
        CodegenAlternative::new(
            buffer.clone(),
            range,
            true,
            prompt_builder,
            Uuid::new_v4(),
            cx,
        )
    });
    (buffer, codegen)
}

fn simulate_response_stream(
    codegen: &Entity<CodegenAlternative>,
    cx: &mut TestAppContext,
) -> mpsc::UnboundedSender<String> {
    let (chunks_tx, chunks_rx) = mpsc::unbounded();
    let model = FakeLanguageModelProvider::default().model("fake");
    codegen.update(cx, |codegen, cx| {
        codegen.generation = codegen.handle_stream(
            model,
            /* strip_invalid_spans: */ false,
            future::ready(Ok(LanguageModelTextStream {
                message_id: None,
                stream: chunks_rx.map(Ok).boxed(),
                last_token_usage: Arc::new(Mutex::new(TokenUsage::default())),
            })),
            cx,
        );
    });
    chunks_tx
}

fn simulate_tool_based_completion_results(
    codegen: &Entity<CodegenAlternative>,
    cx: &mut TestAppContext,
) -> mpsc::UnboundedSender<Result<LanguageModelCompletionEvent, LanguageModelCompletionError>> {
    let (events_tx, events_rx) = mpsc::unbounded();
    let model = FakeLanguageModelProvider::default().model("fake");
    codegen.update(cx, |codegen, cx| {
        codegen.generation =
            codegen.handle_completion(model, Task::ready(Ok(events_rx.boxed())), cx);
    });
    events_tx
}

fn simulate_tool_based_completion(
    codegen: &Entity<CodegenAlternative>,
    cx: &mut TestAppContext,
) -> mpsc::UnboundedSender<LanguageModelCompletionEvent> {
    let (events_tx, events_rx) = mpsc::unbounded();
    let model = FakeLanguageModelProvider::default().model("fake");
    codegen.update(cx, |codegen, cx| {
        let completion_stream = Task::ready(Ok(
            events_rx.map(Ok).boxed() as LanguageModelCompletionStream
        ));
        codegen.generation = codegen.handle_completion(model, completion_stream, cx);
    });
    events_tx
}

fn failure_tool_use(message: &str, is_input_complete: bool) -> LanguageModelCompletionEvent {
    let input = FailureMessageInput {
        message: message.into(),
    };
    LanguageModelCompletionEvent::ToolUse(LanguageModelToolUse {
        id: "failure_tool".into(),
        name: FAILURE_MESSAGE_TOOL_NAME.into(),
        raw_input: serde_json::to_string(&input).unwrap(),
        input: language_model::LanguageModelToolUseInput::Json(
            serde_json::to_value(&input).unwrap(),
        ),
        is_input_complete,
        thought_signature: None,
    })
}

fn rewrite_tool_use(
    id: &str,
    replacement_text: &str,
    is_complete: bool,
) -> LanguageModelCompletionEvent {
    let input = RewriteSectionInput {
        replacement_text: replacement_text.into(),
    };
    LanguageModelCompletionEvent::ToolUse(LanguageModelToolUse {
        id: id.into(),
        name: REWRITE_SECTION_TOOL_NAME.into(),
        raw_input: serde_json::to_string(&input).unwrap(),
        input: language_model::LanguageModelToolUseInput::Json(
            serde_json::to_value(&input).unwrap(),
        ),
        is_input_complete: is_complete,
        thought_signature: None,
    })
}
