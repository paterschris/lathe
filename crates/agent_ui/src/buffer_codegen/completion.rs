use super::*;

impl CodegenAlternative {
    pub(super) fn handle_completion(
        &mut self,
        model: LanguageModel,
        completion_stream: Task<
            Result<LanguageModelCompletionStream, LanguageModelCompletionError>,
        >,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        self.diff = Diff::default();
        self.status = CodegenStatus::Pending;

        cx.notify();
        // Leaving this in generation so that STOP equivalent events are respected even
        // while we're still pre-processing the completion event
        cx.spawn(async move |codegen, cx| {
            let finish_with_status = |status: CodegenStatus, cx: &mut AsyncApp| {
                let _ = codegen.update(cx, |this, cx| {
                    this.status = status;
                    cx.emit(CodegenEvent::Finished);
                    cx.notify();
                });
            };

            let mut completion_events = match completion_stream.await {
                Ok(events) => events,
                Err(err) => {
                    finish_with_status(CodegenStatus::Error(err.into()), cx);
                    return;
                }
            };

            enum ToolUseOutput {
                Rewrite {
                    text: String,
                },
                Failure {
                    message: String,
                    is_input_complete: bool,
                },
            }

            struct RewriteState {
                tool_use_id: LanguageModelToolUseId,
                chars_read: usize,
                is_input_complete: bool,
            }

            let rewrite_state: Arc<Mutex<Option<RewriteState>>> = Arc::new(Mutex::new(None));
            let process_rewrite_state = rewrite_state.clone();
            let process_tool_use =
                move |tool_use: LanguageModelToolUse| -> Result<Option<ToolUseOutput>> {
                    match tool_use.name.as_ref() {
                        REWRITE_SECTION_TOOL_NAME => {
                            let input = match tool_use.input.parse::<RewriteSectionInput>() {
                                Ok(input) => input,
                                Err(_) if !tool_use.is_input_complete => return Ok(None),
                                Err(error) => {
                                    return Err(error.context(format!(
                                        "invalid input for `{REWRITE_SECTION_TOOL_NAME}` tool"
                                    )));
                                }
                            };
                            let mut rewrite_state = process_rewrite_state.lock();
                            if let Some(state) = rewrite_state.as_ref()
                                && state.tool_use_id != tool_use.id
                            {
                                return Err(anyhow!(
                                    "Inline assistant called `{REWRITE_SECTION_TOOL_NAME}` \
                                     multiple times"
                                ));
                            }
                            let state = rewrite_state.get_or_insert_with(|| RewriteState {
                                tool_use_id: tool_use.id,
                                chars_read: 0,
                                is_input_complete: false,
                            });
                            let Some(text_slice) = input.replacement_text.get(state.chars_read..)
                            else {
                                return Ok(None);
                            };
                            let text = text_slice.to_string();
                            state.chars_read = input.replacement_text.len();
                            state.is_input_complete |= tool_use.is_input_complete;
                            Ok(Some(ToolUseOutput::Rewrite { text }))
                        }
                        FAILURE_MESSAGE_TOOL_NAME => {
                            let mut input = match tool_use.input.parse::<FailureMessageInput>() {
                                Ok(input) => input,
                                Err(_) if !tool_use.is_input_complete => return Ok(None),
                                Err(error) => {
                                    return Err(error.context(format!(
                                        "invalid input for `{FAILURE_MESSAGE_TOOL_NAME}` tool"
                                    )));
                                }
                            };
                            Ok(Some(ToolUseOutput::Failure {
                                message: std::mem::take(&mut input.message),
                                is_input_complete: tool_use.is_input_complete,
                            }))
                        }
                        _ => Ok(None),
                    }
                };

            let mut message_id = None;
            let mut failure_started = false;
            let mut failure_complete = false;
            let last_token_usage = Arc::new(Mutex::new(TokenUsage::default()));

            let first_text = loop {
                let Some(event) = completion_events.next().await else {
                    if failure_complete {
                        finish_with_status(CodegenStatus::Done, cx);
                    } else {
                        finish_with_status(
                            CodegenStatus::Error(anyhow!(
                                "Inline assistant response ended without completing \
                                 `{REWRITE_SECTION_TOOL_NAME}` or `{FAILURE_MESSAGE_TOOL_NAME}`"
                            )),
                            cx,
                        );
                    }
                    return;
                };

                match event {
                    Ok(LanguageModelCompletionEvent::StartMessage { message_id: id }) => {
                        message_id = Some(id);
                    }
                    Ok(LanguageModelCompletionEvent::ToolUse(tool_use)) => {
                        let output = match process_tool_use(tool_use) {
                            Ok(output) => output,
                            Err(error) => {
                                finish_with_status(CodegenStatus::Error(error), cx);
                                return;
                            }
                        };
                        if let Some(output) = output {
                            match output {
                                ToolUseOutput::Rewrite { text } => {
                                    if failure_started {
                                        finish_with_status(
                                            CodegenStatus::Error(anyhow!(
                                                "Inline assistant called \
                                                 `{REWRITE_SECTION_TOOL_NAME}` after \
                                                 `{FAILURE_MESSAGE_TOOL_NAME}`"
                                            )),
                                            cx,
                                        );
                                        return;
                                    }
                                    break text;
                                }
                                ToolUseOutput::Failure {
                                    message,
                                    is_input_complete,
                                } => {
                                    failure_started = true;
                                    failure_complete |= is_input_complete;
                                    if is_input_complete
                                        && codegen
                                            .update(cx, |this, cx| {
                                                this.failure = Some(message);
                                                cx.notify();
                                            })
                                            .is_err()
                                    {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    Ok(LanguageModelCompletionEvent::UsageUpdate(token_usage)) => {
                        *last_token_usage.lock() = token_usage;
                    }
                    Ok(LanguageModelCompletionEvent::Stop(reason)) => {
                        if !failure_complete {
                            finish_with_status(
                                CodegenStatus::Error(anyhow!(
                                    "Inline assistant stopped before completing \
                                     `{REWRITE_SECTION_TOOL_NAME}` or \
                                     `{FAILURE_MESSAGE_TOOL_NAME}` ({reason:?})"
                                )),
                                cx,
                            );
                        } else if matches!(reason, StopReason::MaxTokens | StopReason::Refusal(_)) {
                            finish_with_status(
                                CodegenStatus::Error(anyhow!(
                                    "Inline assistant response was interrupted ({reason:?})"
                                )),
                                cx,
                            );
                        } else {
                            finish_with_status(CodegenStatus::Done, cx);
                        }
                        return;
                    }
                    Ok(LanguageModelCompletionEvent::ToolUseJsonParseError {
                        tool_name,
                        json_parse_error,
                        ..
                    }) => {
                        finish_with_status(
                            CodegenStatus::Error(anyhow!(
                                "Invalid input for inline assistant tool \
                                 `{tool_name}`: {json_parse_error}"
                            )),
                            cx,
                        );
                        return;
                    }
                    Ok(
                        LanguageModelCompletionEvent::Queued { .. }
                        | LanguageModelCompletionEvent::Started
                        | LanguageModelCompletionEvent::Text(_)
                        | LanguageModelCompletionEvent::Thinking { .. }
                        | LanguageModelCompletionEvent::RedactedThinking { .. }
                        | LanguageModelCompletionEvent::ReasoningDetails(_)
                        | LanguageModelCompletionEvent::InputTransformations(_)
                        | LanguageModelCompletionEvent::Compaction(_),
                    ) => {}
                    Err(error) => {
                        finish_with_status(CodegenStatus::Error(error.into()), cx);
                        return;
                    }
                }
            };

            let move_last_token_usage = last_token_usage.clone();
            let move_rewrite_state = rewrite_state.clone();

            let remaining_text_stream = completion_events.filter_map(move |e| {
                let process_tool_use = process_tool_use.clone();
                let last_token_usage = move_last_token_usage.clone();
                let rewrite_state = move_rewrite_state.clone();
                async move {
                    match e {
                        Ok(LanguageModelCompletionEvent::ToolUse(tool_use)) => {
                            let output = match process_tool_use(tool_use) {
                                Ok(Some(output)) => output,
                                Ok(None) => return None,
                                Err(error) => return Some(Err(error.into())),
                            };
                            match output {
                                ToolUseOutput::Rewrite { text } => Some(Ok(text)),
                                ToolUseOutput::Failure { .. } => Some(Err(anyhow!(
                                    "Inline assistant called `{FAILURE_MESSAGE_TOOL_NAME}` \
                                     after starting `{REWRITE_SECTION_TOOL_NAME}`"
                                )
                                .into())),
                            }
                        }
                        Ok(LanguageModelCompletionEvent::UsageUpdate(token_usage)) => {
                            *last_token_usage.lock() = token_usage;
                            None
                        }
                        Ok(LanguageModelCompletionEvent::ToolUseJsonParseError {
                            tool_name,
                            json_parse_error,
                            ..
                        }) => Some(Err(anyhow!(
                            "Invalid input for inline assistant tool \
                             `{tool_name}`: {json_parse_error}"
                        )
                        .into())),
                        Ok(LanguageModelCompletionEvent::Stop(reason)) => {
                            let rewrite_complete = rewrite_state
                                .lock()
                                .as_ref()
                                .is_some_and(|state| state.is_input_complete);
                            if !rewrite_complete {
                                Some(Err(anyhow!(
                                    "Inline assistant stopped before completing \
                                         `{REWRITE_SECTION_TOOL_NAME}` ({reason:?})"
                                )
                                .into()))
                            } else if matches!(
                                reason,
                                StopReason::MaxTokens | StopReason::Refusal(_)
                            ) {
                                Some(Err(anyhow!(
                                    "Inline assistant response was interrupted ({reason:?})"
                                )
                                .into()))
                            } else {
                                None
                            }
                        }
                        Ok(
                            LanguageModelCompletionEvent::Queued { .. }
                            | LanguageModelCompletionEvent::Started
                            | LanguageModelCompletionEvent::Text(_)
                            | LanguageModelCompletionEvent::Thinking { .. }
                            | LanguageModelCompletionEvent::RedactedThinking { .. }
                            | LanguageModelCompletionEvent::StartMessage { .. }
                            | LanguageModelCompletionEvent::ReasoningDetails(_)
                            | LanguageModelCompletionEvent::InputTransformations(_)
                            | LanguageModelCompletionEvent::Compaction(_),
                        ) => None,
                        Err(error) => Some(Err(error)),
                    }
                }
            });
            let completion_status = futures::stream::once(async move {
                if rewrite_state
                    .lock()
                    .as_ref()
                    .is_some_and(|state| state.is_input_complete)
                {
                    None
                } else {
                    Some(Err(anyhow!(
                        "Inline assistant response ended before completing \
                         `{REWRITE_SECTION_TOOL_NAME}`"
                    )
                    .into()))
                }
            })
            .filter_map(futures::future::ready);
            let text_stream = Box::pin(
                futures::stream::once(async { Ok(first_text) })
                    .chain(remaining_text_stream)
                    .chain(completion_status),
            );

            let language_model_text_stream = LanguageModelTextStream {
                message_id: message_id,
                stream: text_stream,
                last_token_usage,
            };

            let Some(task) = codegen
                .update(cx, move |codegen, cx| {
                    codegen.handle_stream(
                        model,
                        /* strip_invalid_spans: */ false,
                        async { Ok(language_model_text_stream) },
                        cx,
                    )
                })
                .ok()
            else {
                return;
            };

            task.await;
        })
    }
}
