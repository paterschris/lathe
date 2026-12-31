use super::*;

impl Bridge {
    pub(super) fn authorize(
        &mut self,
        thread_id: &str,
        request_id: &str,
        option_id: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), ErrorBody> {
        let (_, thread) = self.live_thread(thread_id, cx).ok_or_else(not_loaded)?;
        let not_found = || {
            ErrorBody::new(
                ErrorCode::RequestNotFound,
                "This request was already answered.",
            )
        };
        let (id, kind) = {
            let thread = thread.read(cx);
            let request = thread
                .pending_permission_requests()
                .find(|request| entries::request_id(request) == request_id)
                .ok_or_else(not_found)?;
            let option = entries::permission_options(request)
                .into_iter()
                .find(|option| option.option_id == option_id)
                .ok_or_else(not_found)?;
            (request.id, option.kind)
        };
        // Standing rules change what agents may do without asking, so they're
        // only set at the desk.
        let kind = match kind {
            crate::protocol::PermissionOptionKind::AllowOnce => {
                acp::PermissionOptionKind::AllowOnce
            }
            crate::protocol::PermissionOptionKind::RejectOnce => {
                acp::PermissionOptionKind::RejectOnce
            }
            crate::protocol::PermissionOptionKind::AllowAlways
            | crate::protocol::PermissionOptionKind::RejectAlways => {
                return Err(ErrorBody::new(
                    ErrorCode::Unsupported,
                    "\"Always\" choices can only be made in Lathe.",
                ));
            }
        };
        let outcome = SelectedPermissionOutcome::new(
            acp::PermissionOptionId::new(option_id.to_string()),
            kind,
        );
        thread.update(cx, |thread, cx| {
            thread.authorize_permission_request(id, outcome, cx)
        });
        Ok(())
    }

    /// Changes the model or effort of one thread. Unlike the desk's
    /// selector, this doesn't make the value the default for new threads.
    pub(super) fn set_config_option(
        &mut self,
        device_id: &str,
        client_msg_id: &str,
        thread_id: &str,
        config_id: &str,
        value: &serde_json::Value,
        cx: &mut Context<Self>,
    ) -> Result<(), ErrorBody> {
        let (session_id, thread) = self.live_thread(thread_id, cx).ok_or_else(not_loaded)?;
        let unavailable = || {
            ErrorBody::new(
                ErrorCode::BadMessage,
                "That setting can't be changed from the phone.",
            )
        };
        let provider = {
            let thread = thread.read(cx);
            thread
                .connection()
                .session_config_options(thread.session_id(), cx)
        }
        .ok_or_else(unavailable)?;
        let option = convert_config_options(&provider.config_options())
            .into_iter()
            .find(|option| option.config_id == config_id)
            .ok_or_else(unavailable)?;
        let value = config_value(&option, value)?;
        log::info!("companion: phone {device_id} set {config_id} on thread {thread_id}");
        let task =
            provider.set_config_option(acp::SessionConfigId::new(config_id.to_string()), value, cx);
        let device_id = device_id.to_string();
        let client_msg_id = client_msg_id.to_string();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| match result {
                Ok(options) => {
                    this.send_config(&session_id, convert_config_options(&options), cx);
                    this.ack(&device_id, &client_msg_id, Ok(()), cx);
                }
                Err(error) => {
                    log::warn!("companion: the agent refused a setting change: {error:#}");
                    this.ack(
                        &device_id,
                        &client_msg_id,
                        Err(ErrorBody::new(
                            ErrorCode::Internal,
                            format!("The agent didn't accept the change: {error}"),
                        )),
                        cx,
                    );
                }
            })
            .log_err();
        })
        .detach();
        Ok(())
    }

    pub(super) fn new_thread(
        &mut self,
        device_id: &str,
        client_msg_id: &str,
        workspace_id: &str,
        agent_id: &str,
        text: String,
        attachments: &[String],
        cx: &mut Context<Self>,
    ) -> Result<(), ErrorBody> {
        let text = text.trim().to_string();
        if text.is_empty() && attachments.is_empty() {
            return Err(ErrorBody::new(
                ErrorCode::BadMessage,
                "Write a first message for the thread.",
            ));
        }
        self.check_uploads(device_id, attachments)?;
        if !attachments.is_empty() && self.image_support.get(agent_id) == Some(&false) {
            return Err(no_pictures());
        }
        let (_, workspace, window) = open_workspace_paths(cx)
            .into_iter()
            .find(|(paths, _, _)| self::workspace_id(paths) == workspace_id)
            .ok_or_else(|| {
                ErrorBody::new(
                    ErrorCode::WorkspaceNotOpen,
                    "Open this project in Lathe to start a thread.",
                )
            })?;
        // Whether an agent takes pictures is only certain once its session
        // exists, so a message with pictures waits for that instead of going
        // out with the thread.
        let initial_content = attachments
            .is_empty()
            .then(|| AgentInitialContent::ContentBlock {
                blocks: vec![text.clone().into()],
                auto_submit: true,
            });
        let holding = !attachments.is_empty();
        let window_handle = window;
        let (created, place) = window
            .update(cx, |_, window, cx| -> Result<_, ErrorBody> {
                let workspace = workspace.upgrade().ok_or_else(|| {
                    ErrorBody::new(ErrorCode::WorkspaceNotOpen, "That Lathe window closed.")
                })?;
                let panel = workspace.read(cx).panel::<AgentPanel>(cx).ok_or_else(|| {
                    ErrorBody::new(
                        ErrorCode::WorkspaceNotOpen,
                        "This project has no agent panel open.",
                    )
                })?;
                let available = available_agents(&workspace, cx);
                let agent = available
                    .into_iter()
                    .find(|(agent, _)| agent.id().0.as_ref() == agent_id)
                    .map(|(agent, _)| agent)
                    .ok_or_else(|| {
                        ErrorBody::new(
                            ErrorCode::AgentNotFound,
                            "That agent isn't available in this project.",
                        )
                    })?;
                // Created alongside the panel's other threads, so the thread
                // showing on the desk stays put.
                let created = panel.update(cx, |panel, cx| {
                    panel.create_thread_with_options(
                        CreateThreadOptions {
                            agent: Some(agent),
                            initial_content,
                            ..CreateThreadOptions::default()
                        },
                        AgentThreadSource::AgentPanel,
                        window,
                        cx,
                    )
                });
                let place = if holding {
                    let view = panel
                        .read(cx)
                        .conversation_view_for_id(&created, cx)
                        .ok_or_else(|| {
                            ErrorBody::new(
                                ErrorCode::Internal,
                                "The thread didn't open. Check Lathe.",
                            )
                        })?;
                    Some((view.downgrade(), panel.downgrade()))
                } else {
                    None
                };
                Ok((created, place))
            })
            .map_err(|_| {
                ErrorBody::new(ErrorCode::WorkspaceNotOpen, "That Lathe window closed.")
            })??;
        log::info!(
            "companion: phone {device_id} started thread {} with {agent_id}",
            created.to_key_string()
        );
        let held = match place {
            Some((view, panel)) => Some(HeldMessage {
                text,
                uploads: self.take_uploads(device_id, attachments, cx)?,
                view,
                panel,
                window: window_handle,
            }),
            None => None,
        };
        self.await_new_thread(device_id, client_msg_id, created, held, cx);
        Ok(())
    }

    /// Acks the phone once the thread has started, sending a held first
    /// message on the way.
    pub(super) fn await_new_thread(
        &mut self,
        device_id: &str,
        client_msg_id: &str,
        created: ThreadId,
        held: Option<HeldMessage>,
        cx: &mut Context<Self>,
    ) {
        let timeout = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NEW_THREAD_TIMEOUT).await;
            this.update(cx, |this, cx| {
                let Some(pending) = this.pending_new_threads.remove(&created) else {
                    return;
                };
                log::warn!(
                    "companion: thread {} didn't start within {}s",
                    created.to_key_string(),
                    NEW_THREAD_TIMEOUT.as_secs()
                );
                if let Some(held) = pending.held {
                    this.abandon_held_message(&pending.device_id, created, held, cx);
                }
                this.ack(
                    &pending.device_id,
                    &pending.client_msg_id,
                    Err(ErrorBody::new(
                        ErrorCode::Internal,
                        "The agent didn't start. Check Lathe.",
                    )),
                    cx,
                );
            })
            .log_err();
        });
        let held_observation = held
            .as_ref()
            .and_then(|held| held.view.upgrade())
            .map(|view| {
                cx.observe(&view, move |this, _, cx| {
                    this.schedule_held_message(created, cx)
                })
            });
        let is_holding = held.is_some();
        self.pending_new_threads.insert(
            created,
            PendingNewThread {
                device_id: device_id.to_string(),
                client_msg_id: client_msg_id.to_string(),
                _timeout: timeout,
                _held_observation: held_observation,
                held,
            },
        );
        if is_holding {
            self.schedule_held_message(created, cx);
        }
        self.complete_new_threads(cx);
    }

    fn schedule_held_message(&mut self, thread_id: ThreadId, cx: &mut Context<Self>) {
        // The view reports its session from inside its window's update, where
        // that window can't be updated again, so the message goes out from a
        // task of its own.
        cx.spawn(async move |this, cx| {
            this.update(cx, |this, cx| this.submit_held_message(thread_id, cx))
                .log_err();
        })
        .detach();
    }

    /// Sends a new thread's first message once its agent has a session, or
    /// refuses it and removes the empty thread if the agent takes no pictures.
    fn submit_held_message(&mut self, thread_id: ThreadId, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_new_threads.get_mut(&thread_id) else {
            return;
        };
        let Some(thread_view) = pending
            .held
            .as_ref()
            .and_then(|held| held.view.upgrade())
            .and_then(|view| view.read(cx).root_thread_view())
        else {
            return;
        };
        let Some(held) = pending.held.take() else {
            return;
        };
        pending._held_observation = None;

        let device_id = pending.device_id.clone();

        let failure = if accepts_images(thread_view.read(cx).thread.read(cx)) {
            let mut blocks = image_blocks(held.uploads);
            if !held.text.is_empty() {
                blocks.push(held.text.into());
            }
            held.window
                .update(cx, |_, window, cx| {
                    thread_view.update(cx, |thread_view, cx| {
                        thread_view
                            .message_editor
                            .update(cx, |editor, cx| editor.set_message(blocks, window, cx));
                        thread_view.send(window, cx);
                    })
                })
                .err()
                .map(|_| ErrorBody::new(ErrorCode::WorkspaceNotOpen, "That Lathe window closed."))
        } else {
            self.abandon_held_message(&device_id, thread_id, held, cx);
            Some(no_pictures())
        };
        if let Some(error) = failure
            && let Some(pending) = self.pending_new_threads.remove(&thread_id)
        {
            self.ack(&pending.device_id, &pending.client_msg_id, Err(error), cx);
        }
    }

    /// Removes the empty thread a held message was for and gives the phone
    /// its pictures back, to send to another agent without uploading again.
    fn abandon_held_message(
        &mut self,
        device_id: &str,
        thread_id: ThreadId,
        held: HeldMessage,
        cx: &mut Context<Self>,
    ) {
        self.restore_uploads(device_id, held.uploads, cx);
        held.window
            .update(cx, |_, window, cx| {
                held.panel.update(cx, |panel, cx| {
                    panel.remove_thread_without_activating_draft(thread_id, window, cx)
                })
            })
            .log_err();
    }

    /// A new thread is ready for the phone once it has a session: before that
    /// it can't be subscribed to.
    pub(super) fn complete_new_threads(&mut self, cx: &mut Context<Self>) {
        if self.pending_new_threads.is_empty() {
            return;
        }
        let Some(store) = ThreadMetadataStore::try_global(cx) else {
            return;
        };
        let started = self
            .pending_new_threads
            .keys()
            .filter(|thread_id| {
                store
                    .read(cx)
                    .entry(**thread_id)
                    .is_some_and(|metadata| metadata.session_id.is_some())
            })
            .copied()
            .collect::<Vec<_>>();
        for thread_id in started {
            if let Some(pending) = self.pending_new_threads.remove(&thread_id) {
                self.ack_with_thread(
                    &pending.device_id,
                    &pending.client_msg_id,
                    Ok(Some(thread_id.to_key_string())),
                    cx,
                );
            }
        }
        self.schedule_list_flush(cx);
    }

    /// Renames the thread the way the sidebar does: through the thread's view
    /// wherever one is open, which also updates its title editor and saves the
    /// rename, and straight to the saved title otherwise.
    /// Archives the threads the way Lathe's archive view does: only the thread
    /// is put away. Unlike archiving from the sidebar, no worktree or workspace
    /// is removed, which a phone can't see to confirm. Threads already gone are
    /// skipped, so a repeat after a reconnect is harmless.
    pub(super) fn close_threads(
        &mut self,
        thread_ids: &[String],
        cx: &mut Context<Self>,
    ) -> Result<(), ErrorBody> {
        if thread_ids.is_empty() || thread_ids.len() > MAX_LISTED_THREADS {
            return Err(ErrorBody::new(
                ErrorCode::BadMessage,
                "Pick between 1 and 100 threads to close.",
            ));
        }
        let store = ThreadMetadataStore::try_global(cx).ok_or_else(|| {
            ErrorBody::new(ErrorCode::Internal, "Lathe's thread list isn't available.")
        })?;
        let ids = thread_ids
            .iter()
            .filter_map(|thread_id| self.thread_metadata(thread_id, cx))
            .filter(|metadata| !metadata.archived)
            .map(|metadata| metadata.thread_id)
            .collect::<Vec<_>>();
        log::info!("companion: phone closed {} thread(s)", ids.len());
        store.update(cx, |store, cx| {
            for thread_id in ids {
                store.archive(thread_id, None, cx);
            }
        });
        self.schedule_list_flush(cx);
        Ok(())
    }

    pub(super) fn rename(
        &mut self,
        thread_id: &str,
        title: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), ErrorBody> {
        let title = title.trim();
        if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS {
            return Err(ErrorBody::new(
                ErrorCode::BadMessage,
                format!("A thread name has to be 1 to {MAX_TITLE_CHARS} characters."),
            ));
        }
        let metadata = self.thread_metadata(thread_id, cx).ok_or_else(|| {
            ErrorBody::new(ErrorCode::ThreadNotFound, "This thread no longer exists.")
        })?;
        let title = SharedString::from(title.to_string());
        // The store notifies any open thread view, which updates its title editor.
        if let Some(store) = ThreadMetadataStore::try_global(cx) {
            store.update(cx, |store, cx| {
                store.set_title_override(metadata.thread_id, title.clone(), cx)
            });
        }
        if let Some(session_id) = &metadata.session_id {
            self.send_title(session_id, title.to_string(), cx);
        }
        self.schedule_list_flush(cx);
        Ok(())
    }

    /// The name the phone shows: the user's rename when there is one,
    /// otherwise the agent's title.
    pub(super) fn display_title(&self, session_id: &acp::SessionId, cx: &App) -> Option<String> {
        let store = ThreadMetadataStore::try_global(cx)?;
        let renamed = store
            .read(cx)
            .entry_by_session(session_id)
            .and_then(|metadata| metadata.title_override.clone());
        renamed
            .or_else(|| self.threads.read(cx).thread(session_id)?.read(cx).title())
            .map(|title| title.to_string())
    }

    pub(super) fn respond_elicitation(
        &mut self,
        thread_id: &str,
        elicitation_id: &str,
        value: serde_json::Map<String, serde_json::Value>,
        cx: &mut Context<Self>,
    ) -> Result<(), ErrorBody> {
        let (_, thread) = self.live_thread(thread_id, cx).ok_or_else(not_loaded)?;
        let id = ElicitationEntryId(Arc::from(elicitation_id));
        if thread.read(cx).elicitation(&id).is_none() {
            return Err(ErrorBody::new(
                ErrorCode::RequestNotFound,
                "This question was already answered.",
            ));
        }
        let content = serde_json::from_value(serde_json::Value::Object(value)).map_err(|_| {
            ErrorBody::new(ErrorCode::BadMessage, "The answer doesn't match the form.")
        })?;
        let response = acp::CreateElicitationResponse::new(acp::ElicitationAction::Accept(
            acp::ElicitationAcceptAction::new().content(Some(content)),
        ));
        thread.update(cx, |thread, cx| {
            thread.respond_to_elicitation(&id, response, cx)
        });
        Ok(())
    }

    /// Prompts waiting for an answer. Sent to every phone, not only those
    /// following the thread, so a push tap or a reconnect shows the sheet.
    pub(super) fn send_pending_prompts(
        &self,
        device_id: &str,
        only: Option<&acp::SessionId>,
        cx: &mut Context<Self>,
    ) {
        let mut messages = Vec::new();
        for (session_id, thread, _) in self.threads.read(cx).top_level_threads() {
            if only.is_some_and(|only| only != session_id) {
                continue;
            }
            let (Some(thread), Some(thread_id)) = (
                thread.upgrade(),
                CompanionThreads::thread_id(session_id, cx),
            ) else {
                continue;
            };
            let thread = thread.read(cx);
            for request in thread.pending_permission_requests() {
                messages.push(entries::tool_authorization(&thread_id, thread, request, cx));
            }
            messages.extend(entries::pending_elicitations(&thread_id, thread));
        }
        for message in messages {
            self.send(device_id, &message, cx);
        }
    }

    pub(super) fn update_keep_awake(&mut self, cx: &mut Context<Self>) {
        let wanted = cfg!(target_os = "macos")
            && CompanionSettings::get_global(cx).keep_awake_while_agents_run
            && !self.companion.read(cx).devices().is_empty()
            && self
                .statuses
                .values()
                .any(|status| *status != ThreadStatus::Idle && *status != ThreadStatus::Error);
        if wanted && self.keep_awake.is_none() {
            self.keep_awake = keep_awake::Assertion::acquire().log_err();
        } else if !wanted {
            self.keep_awake = None;
        }
    }
}

pub(super) fn no_pictures() -> ErrorBody {
    ErrorBody::new(ErrorCode::Unsupported, "This agent doesn't take pictures.")
}
