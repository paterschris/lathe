use super::*;

impl Bridge {
    pub(super) fn handle_phone_message(
        &mut self,
        device_id: &str,
        message: &serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        let envelope = match serde_json::from_value::<PhoneEnvelope>(message.clone()) {
            Ok(envelope) => envelope,
            Err(error) => {
                log::warn!("companion: couldn't parse a phone message: {error}");
                if let Some(client_msg_id) = message["client_msg_id"].as_str() {
                    self.ack(
                        device_id,
                        client_msg_id,
                        Err(ErrorBody::new(
                            ErrorCode::BadMessage,
                            "Lathe doesn't understand this request. Update Lathe or the app.",
                        )),
                        cx,
                    );
                }
                return;
            }
        };

        let seen = self.seen_messages.entry(device_id.to_string()).or_default();
        if seen.contains(&envelope.client_msg_id) {
            log::warn!(
                "companion: ignored a repeated message {}",
                envelope.client_msg_id
            );
            return;
        }
        seen.push_back(envelope.client_msg_id.clone());
        if seen.len() > REMEMBERED_MESSAGES {
            seen.pop_front();
        }

        let client_msg_id = envelope.client_msg_id;
        let result = match envelope.message {
            PhoneMessage::Subscribe {
                thread_id, accepts, ..
            } => {
                // Every subscribe says it again, so an app downgraded in
                // place stops getting what it no longer reads.
                if accepts
                    .iter()
                    .any(|feature| feature == FEATURE_THREAD_DELTAS)
                {
                    self.batching.insert(device_id.to_string());
                } else {
                    self.batching.remove(device_id);
                }
                // A deferred subscribe acks once the thread has loaded.
                match self.subscribe(device_id, &client_msg_id, &thread_id, cx) {
                    Ok(true) => return,
                    Ok(false) => Ok(()),
                    Err(error) => Err(error),
                }
            }
            PhoneMessage::Unsubscribe { thread_id } => {
                self.streams.retain(|_, stream| {
                    if stream.thread_id == thread_id {
                        stream.subscribers.remove(device_id);
                    }
                    !stream.subscribers.is_empty()
                });
                Ok(())
            }
            PhoneMessage::Refresh {} => {
                self.send_lists(device_id, cx);
                self.send_pending_prompts(device_id, None, cx);
                self.send_terminals(device_id, cx);
                Ok(())
            }
            PhoneMessage::LoadOlder {
                thread_id,
                before_index,
            } => self.load_older(device_id, &thread_id, before_index, cx),
            PhoneMessage::SendMessage {
                thread_id,
                text,
                attachments,
            } => self.send_message(device_id, &thread_id, text, &attachments, cx),
            PhoneMessage::AttachmentChunk {
                attachment_id,
                index,
                total,
                mime_type,
                data,
            } => self.receive_attachment_chunk(
                device_id,
                attachment_id,
                index,
                total,
                &mime_type,
                &data,
                cx,
            ),
            PhoneMessage::Authorize {
                thread_id,
                request_id,
                option_id,
            } => self.authorize(&thread_id, &request_id, &option_id, cx),
            PhoneMessage::RespondElicitation {
                thread_id,
                elicitation_id,
                value,
            } => self.respond_elicitation(&thread_id, &elicitation_id, value, cx),
            PhoneMessage::Cancel { thread_id } => match self.live_thread(&thread_id, cx) {
                Some((_, thread)) => {
                    thread.update(cx, |thread, cx| thread.cancel(cx)).detach();
                    Ok(())
                }
                None => Err(not_loaded()),
            },
            PhoneMessage::RenameThread { thread_id, title } => self.rename(&thread_id, &title, cx),
            PhoneMessage::CloseThreads { thread_ids } => self.close_threads(&thread_ids, cx),
            PhoneMessage::SetConfigOption {
                thread_id,
                config_id,
                value,
            } => {
                match self.set_config_option(
                    device_id,
                    &client_msg_id,
                    &thread_id,
                    &config_id,
                    &value,
                    cx,
                ) {
                    // Acked once the agent has applied it.
                    Ok(()) => return,
                    Err(error) => Err(error),
                }
            }
            PhoneMessage::NewThread {
                workspace_id,
                agent_id,
                text,
                attachments,
            } => {
                match self.new_thread(
                    device_id,
                    &client_msg_id,
                    &workspace_id,
                    &agent_id,
                    text,
                    &attachments,
                    cx,
                ) {
                    // Acked once the thread has started.
                    Ok(()) => return,
                    Err(error) => Err(error),
                }
            }
            message @ (PhoneMessage::ListPullRequests { .. }
            | PhoneMessage::GetPullRequest { .. }
            | PhoneMessage::GetPullRequestDiff { .. }
            | PhoneMessage::SubmitReview { .. }
            | PhoneMessage::ReplyReviewComment { .. }
            | PhoneMessage::CreateReviewComment { .. }) => {
                // Acked once the host has answered, after any replies.
                let task = crate::pull_requests::handle(message, cx);
                let device_id = device_id.to_string();
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    this.update(cx, |this, cx| {
                        let result = result.map(|messages| {
                            for message in &messages {
                                this.send(&device_id, message, cx);
                            }
                        });
                        this.ack(&device_id, &client_msg_id, result, cx);
                    })
                    .log_err();
                })
                .detach();
                return;
            }
            PhoneMessage::SubscribeTerminal { terminal_id } => {
                self.follow_terminal(device_id, &terminal_id, cx)
            }
            PhoneMessage::UnsubscribeTerminal { terminal_id } => {
                self.unfollow_terminal(device_id, &terminal_id, cx);
                Ok(())
            }
            PhoneMessage::RenameTerminal { terminal_id, title } => {
                let title = title.trim();
                if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS {
                    Err(ErrorBody::new(
                        ErrorCode::BadMessage,
                        format!("A terminal name has to be 1 to {MAX_TITLE_CHARS} characters."),
                    ))
                } else {
                    match &self.terminals {
                        Some(terminals) => terminals.update(cx, |terminals, cx| {
                            terminals.rename(&terminal_id, title, cx)
                        }),
                        None => Err(ErrorBody::new(
                            ErrorCode::TerminalNotFound,
                            "That terminal closed.",
                        )),
                    }
                }
            }
            PhoneMessage::TerminalInput {
                terminal_id,
                text,
                key,
            } => match &self.terminals {
                Some(terminals) => terminals.update(cx, |terminals, cx| {
                    terminals.input(&terminal_id, text, key, cx)
                }),
                None => Err(ErrorBody::new(
                    ErrorCode::TerminalNotFound,
                    "That terminal closed.",
                )),
            },
            PhoneMessage::SetMutedWorkspaces { workspace_ids } => {
                let device_id = device_id.to_string();
                self.companion.update(cx, |companion, cx| {
                    companion.set_muted_workspaces(&device_id, workspace_ids, cx)
                });
                Ok(())
            }
            PhoneMessage::Unpair {} => {
                self.ack(device_id, &client_msg_id, Ok(()), cx);
                let device_id = device_id.to_string();
                self.companion
                    .update(cx, |companion, cx| companion.revoke(&device_id, cx));
                return;
            }
        };
        self.ack(device_id, &client_msg_id, result, cx);
    }

    /// Returns `Ok(true)` when the thread is loading and the ack will follow.
    pub(super) fn subscribe(
        &mut self,
        device_id: &str,
        client_msg_id: &str,
        thread_id: &str,
        cx: &mut Context<Self>,
    ) -> Result<bool, ErrorBody> {
        let metadata = self.thread_metadata(thread_id, cx).ok_or_else(|| {
            ErrorBody::new(ErrorCode::ThreadNotFound, "This thread no longer exists.")
        })?;
        let session_id = metadata.session_id.clone().ok_or_else(|| {
            ErrorBody::new(ErrorCode::ThreadNotFound, "This thread hasn't started yet.")
        })?;

        if self.threads.read(cx).thread(&session_id).is_some() {
            self.start_stream(device_id, &session_id, thread_id, cx);
            return Ok(false);
        }

        log::info!("companion: phone {device_id} opened thread {thread_id}, loading it in Lathe");
        if !load_in_background(&metadata, cx) {
            log::info!("companion: no open window shows the project of thread {thread_id}");
            return Err(ErrorBody::new(
                ErrorCode::WorkspaceNotOpen,
                "Open this project in Lathe to see the thread.",
            ));
        }
        let timeout = cx.spawn({
            let session_id = session_id.clone();
            let client_msg_id = client_msg_id.to_string();
            async move |this, cx| {
                cx.background_executor().timer(LOAD_TIMEOUT).await;
                this.update(cx, |this, cx| {
                    this.fail_pending_load(&session_id, &client_msg_id, cx)
                })
                .log_err();
            }
        });
        self.pending_loads
            .entry(session_id)
            .or_default()
            .push(PendingSubscribe {
                device_id: device_id.to_string(),
                client_msg_id: client_msg_id.to_string(),
                thread_id: thread_id.to_string(),
                _timeout: timeout,
            });
        Ok(true)
    }

    pub(super) fn complete_pending_loads(
        &mut self,
        session_id: &acp::SessionId,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.pending_loads.remove(session_id) else {
            return;
        };
        log::info!(
            "companion: thread for session {session_id} loaded for {} request(s)",
            pending.len()
        );
        for pending in pending {
            self.start_stream(&pending.device_id, session_id, &pending.thread_id, cx);
            self.ack(&pending.device_id, &pending.client_msg_id, Ok(()), cx);
        }
    }

    fn fail_pending_load(
        &mut self,
        session_id: &acp::SessionId,
        client_msg_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.pending_loads.get_mut(session_id) else {
            return;
        };
        let Some(index) = pending
            .iter()
            .position(|pending| pending.client_msg_id == client_msg_id)
        else {
            return;
        };
        let failed = pending.remove(index);
        log::warn!(
            "companion: thread {} didn't load within {}s",
            failed.thread_id,
            LOAD_TIMEOUT.as_secs()
        );
        if pending.is_empty() {
            self.pending_loads.remove(session_id);
        }
        self.ack(
            &failed.device_id,
            &failed.client_msg_id,
            Err(ErrorBody::new(
                ErrorCode::ThreadNotFound,
                "Lathe couldn't open this thread.",
            )),
            cx,
        );
    }

    fn start_stream(
        &mut self,
        device_id: &str,
        session_id: &acp::SessionId,
        thread_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(thread) = self.threads.read(cx).thread(session_id) else {
            return;
        };
        self.watch(session_id, cx);
        if !self.streams.contains_key(session_id) {
            let last_title = self.display_title(session_id, cx);
            let sent = {
                let thread = thread.read(cx);
                thread
                    .entries()
                    .iter()
                    .map(|entry| entries::entry(thread, entry, cx))
                    .collect()
            };
            self.streams.insert(
                session_id.clone(),
                Stream {
                    thread_id: thread_id.to_string(),
                    seq: 0,
                    sent,
                    dirty: BTreeSet::default(),
                    removed_from: None,
                    subscribers: HashSet::default(),
                    flush: None,
                    last_title,
                    last_config: None,
                },
            );
        } else {
            // Bring the cache up to date so this phone's snapshot matches the
            // deltas the others are about to get. Every entry is compared, not
            // just the marked ones, so a resubscribe (the phone's Refresh) also
            // repairs anything the cache missed.
            if let Some(stream) = self.streams.get_mut(session_id) {
                let sent = stream.sent.len();
                stream.dirty.extend(0..sent);
            }
            self.flush_entries(session_id, cx);
        }
        let Some(stream) = self.streams.get_mut(session_id) else {
            return;
        };
        stream.subscribers.insert(device_id.to_string());
        let start_index = page_start(&stream.sent, stream.sent.len());
        let config_options = phone_config_options(thread.read(cx), cx);
        stream.last_config = config_options.clone();
        let snapshot = DesktopMessage::ThreadSnapshot {
            thread_id: thread_id.to_string(),
            seq: stream.seq,
            start_index,
            entries: stream.sent[start_index..].to_vec(),
            has_more_before: start_index > 0,
            config_options,
            accepts_images: accepts_images(thread.read(cx)),
        };
        self.send(device_id, &snapshot, cx);
        self.send_pending_prompts(device_id, Some(session_id), cx);
    }

    pub(super) fn load_older(
        &mut self,
        device_id: &str,
        thread_id: &str,
        before_index: usize,
        cx: &mut Context<Self>,
    ) -> Result<(), ErrorBody> {
        let stream = self
            .streams
            .values()
            .find(|stream| stream.thread_id == thread_id && stream.subscribers.contains(device_id))
            .ok_or_else(|| ErrorBody::new(ErrorCode::ThreadNotFound, "Open the thread first."))?;
        let end = before_index.min(stream.sent.len());
        let start_index = page_start(&stream.sent, end);
        let message = DesktopMessage::ThreadOlder {
            thread_id: thread_id.to_string(),
            start_index,
            entries: stream.sent[start_index..end].to_vec(),
            has_more_before: start_index > 0,
        };
        self.send(device_id, &message, cx);
        Ok(())
    }

    pub(super) fn send_message(
        &mut self,
        device_id: &str,
        thread_id: &str,
        text: String,
        attachments: &[String],
        cx: &mut Context<Self>,
    ) -> Result<(), ErrorBody> {
        let (_, thread) = self.live_thread(thread_id, cx).ok_or_else(not_loaded)?;
        if !attachments.is_empty() && !accepts_images(thread.read(cx)) {
            return Err(thread_actions::no_pictures());
        }
        let mut message = image_blocks(self.take_uploads(device_id, attachments, cx)?);
        if !text.is_empty() || message.is_empty() {
            message.push(text.into());
        }
        let submission = thread.update(cx, |thread, cx| thread.send(message, cx));
        cx.spawn(async move |_, _| {
            submission.response.await.log_err();
        })
        .detach();
        Ok(())
    }
}
