use super::*;

#[gpui::test]
async fn test_tool_completion_errors_when_interrupted_after_complete_rewrite(
    cx: &mut TestAppContext,
) {
    let (_buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion(&codegen, cx);

    events_tx
        .unbounded_send(rewrite_tool_use("tool_1", "replacement", true))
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
        Some("Inline assistant response was interrupted (MaxTokens)")
    );
}

#[gpui::test]
async fn test_tool_completion_errors_when_interrupted_after_failure_message(
    cx: &mut TestAppContext,
) {
    let (_buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion(&codegen, cx);

    events_tx
        .unbounded_send(failure_tool_use("The selection cannot be rewritten.", true))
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
        Some("Inline assistant response was interrupted (MaxTokens)")
    );
}

#[gpui::test]
async fn test_tool_completion_requires_failure_message_to_complete(cx: &mut TestAppContext) {
    let (_buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion(&codegen, cx);

    events_tx
        .unbounded_send(failure_tool_use("Partial failure", false))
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
    assert_eq!(
        codegen.read_with(cx, |codegen, _cx| codegen.current_failure()),
        None
    );
}

#[gpui::test]
async fn test_tool_completion_rejects_failure_after_rewrite(cx: &mut TestAppContext) {
    let (_buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion(&codegen, cx);

    events_tx
        .unbounded_send(rewrite_tool_use("tool_1", "replacement", true))
        .unwrap();
    events_tx
        .unbounded_send(failure_tool_use("Cannot rewrite selection", true))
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
            "Inline assistant called `failure_message` after starting \
                 `rewrite_section`"
        )
    );
}

#[gpui::test]
async fn test_tool_completion_rejects_rewrite_after_failure(cx: &mut TestAppContext) {
    let (_buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion(&codegen, cx);

    events_tx
        .unbounded_send(failure_tool_use("Cannot rewrite selection", true))
        .unwrap();
    events_tx
        .unbounded_send(rewrite_tool_use("tool_1", "replacement", true))
        .unwrap();
    drop(events_tx);
    cx.run_until_parked();

    let error = codegen.read_with(cx, |codegen, _cx| match &codegen.status {
        CodegenStatus::Error(error) => Some(error.to_string()),
        _ => None,
    });
    assert_eq!(
        error.as_deref(),
        Some("Inline assistant called `rewrite_section` after `failure_message`")
    );
}

#[gpui::test]
async fn test_tool_completion_rejects_rewrite_after_partial_failure(cx: &mut TestAppContext) {
    let (buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion(&codegen, cx);

    events_tx
        .unbounded_send(failure_tool_use("Cannot rewrite", false))
        .unwrap();
    events_tx
        .unbounded_send(rewrite_tool_use("tool_1", "replacement", true))
        .unwrap();
    drop(events_tx);
    cx.run_until_parked();

    let error = codegen.read_with(cx, |codegen, _cx| match &codegen.status {
        CodegenStatus::Error(error) => Some(error.to_string()),
        _ => None,
    });
    assert_eq!(
        error.as_deref(),
        Some("Inline assistant called `rewrite_section` after `failure_message`")
    );
    assert_eq!(
        buffer.read_with(cx, |buffer, cx| buffer.snapshot(cx).text()),
        ""
    );
}

#[gpui::test]
async fn test_tool_completion_propagates_stream_error_before_rewrite(cx: &mut TestAppContext) {
    let (_buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion_results(&codegen, cx);

    events_tx
        .unbounded_send(Err(anyhow!("provider stream failed").into()))
        .unwrap();
    drop(events_tx);
    cx.run_until_parked();

    let error = codegen.read_with(cx, |codegen, _cx| match &codegen.status {
        CodegenStatus::Error(error) => Some(error.to_string()),
        _ => None,
    });
    assert_eq!(error.as_deref(), Some("provider stream failed"));
}

#[gpui::test]
async fn test_tool_completion_propagates_stream_error_after_rewrite(cx: &mut TestAppContext) {
    let (_buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion_results(&codegen, cx);

    events_tx
        .unbounded_send(Ok(rewrite_tool_use("tool_1", "replacement", true)))
        .unwrap();
    events_tx
        .unbounded_send(Err(anyhow!("provider stream failed").into()))
        .unwrap();
    drop(events_tx);
    cx.run_until_parked();

    let error = codegen.read_with(cx, |codegen, _cx| match &codegen.status {
        CodegenStatus::Error(error) => Some(error.to_string()),
        _ => None,
    });
    assert_eq!(error.as_deref(), Some("provider stream failed"));
}

#[gpui::test]
async fn test_tool_completion_errors_on_invalid_tool_input(cx: &mut TestAppContext) {
    let (_buffer, codegen) = new_tool_based_codegen(cx);
    let events_tx = simulate_tool_based_completion(&codegen, cx);

    events_tx
        .unbounded_send(LanguageModelCompletionEvent::ToolUse(
            LanguageModelToolUse {
                id: "tool_1".into(),
                name: REWRITE_SECTION_TOOL_NAME.into(),
                raw_input: r#"{"replacement_text":42}"#.into(),
                input: language_model::LanguageModelToolUseInput::Json(
                    serde_json::json!({ "replacement_text": 42 }),
                ),
                is_input_complete: true,
                thought_signature: None,
            },
        ))
        .unwrap();
    drop(events_tx);
    cx.run_until_parked();

    let error = codegen.read_with(cx, |codegen, _cx| match &codegen.status {
        CodegenStatus::Error(error) => Some(error.to_string()),
        _ => None,
    });
    assert!(
        error
            .as_deref()
            .is_some_and(|error| error.starts_with("invalid input for `rewrite_section` tool"))
    );
}
