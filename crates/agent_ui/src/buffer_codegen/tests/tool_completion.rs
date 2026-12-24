use super::*;

// Regression test: a second rewrite tool use with a *shorter* replacement_text
// than the first would cause an index-out-of-bounds panic because the
// chars_read_so_far counter was shared across all tool use IDs.
#[gpui::test]
async fn test_tool_completion_rejects_multiple_rewrite_tool_calls(cx: &mut TestAppContext) {
    let (_buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion(&codegen, cx);

    events_tx
        .unbounded_send(rewrite_tool_use("tool_1", "longer replacement text", true))
        .unwrap();
    events_tx
        .unbounded_send(rewrite_tool_use("tool_2", "short", true))
        .unwrap();
    drop(events_tx);
    cx.run_until_parked();

    let error = codegen.read_with(cx, |codegen, _cx| match &codegen.status {
        CodegenStatus::Error(error) => Some(error.to_string()),
        _ => None,
    });
    assert_eq!(
        error.as_deref(),
        Some("Inline assistant called `rewrite_section` multiple times")
    );
}

#[gpui::test]
async fn test_tool_completion_ignores_non_tool_events(cx: &mut TestAppContext) {
    let (buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion(&codegen, cx);

    events_tx
        .unbounded_send(LanguageModelCompletionEvent::Queued { position: 1 })
        .unwrap();
    events_tx
        .unbounded_send(LanguageModelCompletionEvent::Started)
        .unwrap();
    events_tx
        .unbounded_send(LanguageModelCompletionEvent::StartMessage {
            message_id: "message_1".into(),
        })
        .unwrap();
    events_tx
        .unbounded_send(LanguageModelCompletionEvent::ReasoningDetails(
            serde_json::json!({ "encrypted_content": "reasoning" }),
        ))
        .unwrap();
    events_tx
        .unbounded_send(LanguageModelCompletionEvent::Text(
            "I'll update the section.".into(),
        ))
        .unwrap();
    events_tx
        .unbounded_send(rewrite_tool_use("tool_1", "replace", false))
        .unwrap();
    events_tx
        .unbounded_send(LanguageModelCompletionEvent::Thinking {
            text: "Finishing the rewrite".into(),
            signature: None,
        })
        .unwrap();
    events_tx
        .unbounded_send(LanguageModelCompletionEvent::RedactedThinking {
            data: "redacted".into(),
        })
        .unwrap();
    events_tx
        .unbounded_send(LanguageModelCompletionEvent::UsageUpdate(TokenUsage {
            output_tokens: 1,
            ..TokenUsage::default()
        }))
        .unwrap();
    events_tx
        .unbounded_send(rewrite_tool_use("tool_1", "replacement", true))
        .unwrap();
    events_tx
        .unbounded_send(LanguageModelCompletionEvent::Stop(StopReason::EndTurn))
        .unwrap();
    drop(events_tx);
    cx.run_until_parked();

    assert_eq!(
        buffer.read_with(cx, |buffer, cx| buffer.snapshot(cx).text()),
        "replacement"
    );
    assert!(codegen.read_with(cx, |codegen, _cx| matches!(
        &codegen.status,
        CodegenStatus::Done
    )));
}

#[gpui::test]
async fn test_tool_completion_errors_when_stopped_without_tool_call(cx: &mut TestAppContext) {
    let (_buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion(&codegen, cx);

    events_tx
        .unbounded_send(LanguageModelCompletionEvent::ReasoningDetails(
            serde_json::json!([]),
        ))
        .unwrap();
    events_tx
        .unbounded_send(LanguageModelCompletionEvent::Stop(StopReason::EndTurn))
        .unwrap();
    drop(events_tx);
    cx.run_until_parked();

    let error = codegen.read_with(cx, |codegen, _cx| match &codegen.status {
        CodegenStatus::Error(error) => Some(error.to_string()),
        _ => None,
    });
    assert_eq!(
        error.as_deref(),
        Some(
            "Inline assistant stopped before completing `rewrite_section` or \
                 `failure_message` (EndTurn)"
        )
    );
}

#[gpui::test]
async fn test_tool_completion_errors_on_eof_without_tool_call(cx: &mut TestAppContext) {
    let (_buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion(&codegen, cx);

    drop(events_tx);
    cx.run_until_parked();

    let error = codegen.read_with(cx, |codegen, _cx| match &codegen.status {
        CodegenStatus::Error(error) => Some(error.to_string()),
        _ => None,
    });
    assert_eq!(
        error.as_deref(),
        Some(
            "Inline assistant response ended without completing `rewrite_section` or \
                 `failure_message`"
        )
    );
}

#[gpui::test]
async fn test_tool_completion_accepts_failure_message(cx: &mut TestAppContext) {
    let (_buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion(&codegen, cx);

    events_tx
        .unbounded_send(failure_tool_use("The selection cannot be rewritten.", true))
        .unwrap();
    events_tx
        .unbounded_send(LanguageModelCompletionEvent::Stop(StopReason::EndTurn))
        .unwrap();
    drop(events_tx);
    cx.run_until_parked();

    assert!(codegen.read_with(cx, |codegen, _cx| matches!(
        &codegen.status,
        CodegenStatus::Done
    )));
    assert_eq!(
        codegen.read_with(cx, |codegen, _cx| codegen.current_failure()),
        Some("The selection cannot be rewritten.".into())
    );
}

#[gpui::test]
async fn test_tool_completion_errors_on_invalid_tool_json(cx: &mut TestAppContext) {
    let (_buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion(&codegen, cx);

    events_tx
        .unbounded_send(LanguageModelCompletionEvent::ToolUseJsonParseError {
            id: "tool_1".into(),
            tool_name: REWRITE_SECTION_TOOL_NAME.into(),
            raw_input: r#"{"replacement_text":"#.into(),
            json_parse_error: "EOF while parsing a string".into(),
        })
        .unwrap();
    drop(events_tx);
    cx.run_until_parked();

    let error = codegen.read_with(cx, |codegen, _cx| match &codegen.status {
        CodegenStatus::Error(error) => Some(error.to_string()),
        _ => None,
    });
    assert_eq!(
        error.as_deref(),
        Some(
            "Invalid input for inline assistant tool `rewrite_section`: \
                 EOF while parsing a string"
        )
    );
}

#[gpui::test]
async fn test_tool_completion_errors_when_incomplete_rewrite_stops(cx: &mut TestAppContext) {
    let (_buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion(&codegen, cx);

    events_tx
        .unbounded_send(rewrite_tool_use("tool_1", "partial", false))
        .unwrap();
    events_tx
        .unbounded_send(LanguageModelCompletionEvent::Stop(StopReason::MaxTokens))
        .unwrap();
    drop(events_tx);
    cx.run_until_parked();

    let error = codegen.read_with(cx, |codegen, _cx| match &codegen.status {
        CodegenStatus::Error(error) => Some(error.to_string()),
        _ => None,
    });
    assert_eq!(
        error.as_deref(),
        Some(
            "Inline assistant stopped before completing `rewrite_section` \
                 (MaxTokens)"
        )
    );
}

#[gpui::test]
async fn test_tool_completion_errors_when_incomplete_rewrite_reaches_eof(cx: &mut TestAppContext) {
    let (_buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion(&codegen, cx);

    events_tx
        .unbounded_send(rewrite_tool_use("tool_1", "partial", false))
        .unwrap();
    drop(events_tx);
    cx.run_until_parked();

    let error = codegen.read_with(cx, |codegen, _cx| match &codegen.status {
        CodegenStatus::Error(error) => Some(error.to_string()),
        _ => None,
    });
    assert_eq!(
        error.as_deref(),
        Some("Inline assistant response ended before completing `rewrite_section`")
    );
}
