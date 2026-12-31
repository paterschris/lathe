use super::*;

impl Bridge {
    pub(super) fn handle_threads_event(
        &mut self,
        event: &CompanionThreadsEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            CompanionThreadsEvent::ThreadAdded(session_id) => {
                self.watch(session_id, cx);
                self.complete_pending_loads(session_id, cx);
                self.schedule_list_flush(cx);
            }
            CompanionThreadsEvent::ThreadRemoved(session_id) => {
                self.watched.remove(session_id);
                self.streams.remove(session_id);
                self.statuses.remove(session_id);
                self.update_keep_awake(cx);
                self.schedule_list_flush(cx);
            }
            CompanionThreadsEvent::StatusChanged { session_id, status } => {
                self.status_changed(session_id, *status, cx)
            }
            CompanionThreadsEvent::TitleChanged(session_id) => {
                if let Some(title) = self.display_title(session_id, cx) {
                    self.send_title(session_id, title, cx);
                }
                self.schedule_list_flush(cx);
            }
        }
    }

    pub(super) fn watch(&mut self, session_id: &acp::SessionId, cx: &mut Context<Self>) {
        let Some(thread) = self.threads.read(cx).thread(session_id) else {
            return;
        };
        if thread.read(cx).parent_session_id().is_some() || self.watched.contains_key(session_id) {
            return;
        }
        let subscription = cx.subscribe(&thread, {
            let session_id = session_id.clone();
            move |this, thread, event, cx| this.handle_thread_event(&session_id, &thread, event, cx)
        });
        self.watched.insert(session_id.clone(), subscription);
        self.learn_image_support(&thread, cx);
        if let Some(status) = self.threads.read(cx).status(session_id) {
            self.statuses.insert(session_id.clone(), status);
        }
    }

    pub(super) fn status_changed(
        &mut self,
        session_id: &acp::SessionId,
        status: ThreadStatus,
        cx: &mut Context<Self>,
    ) {
        if !self.watched.contains_key(session_id) {
            return;
        }
        let previous = self.statuses.insert(session_id.clone(), status);
        self.send_delta(session_id, DeltaOp::Status { status }, cx);
        self.schedule_list_flush(cx);
        self.update_keep_awake(cx);

        let kind = match status {
            ThreadStatus::WaitingAuthorization => "needs_authorization",
            ThreadStatus::WaitingInput => "needs_input",
            ThreadStatus::Error => "error",
            ThreadStatus::Idle if previous == Some(ThreadStatus::Running) => "finished",
            ThreadStatus::Idle | ThreadStatus::Running => return,
        };
        // Someone looking at the thread on their phone already sees this.
        let watched_on_phone = self
            .streams
            .get(session_id)
            .is_some_and(|stream| !stream.subscribers.is_empty());
        // Nor does someone working in Lathe.
        if watched_on_phone || activity::is_active(cx) {
            return;
        }
        if let Some(thread_id) = CompanionThreads::thread_id(session_id, cx) {
            // Its title for the notification, and its workspace, so phones
            // that muted it are left out.
            let metadata = self.thread_metadata(&thread_id, cx);
            let title = metadata.as_ref().and_then(|metadata| metadata.title());
            let workspace_id = metadata.map(|metadata| workspace_id(metadata.folder_paths()));
            self.companion.read(cx).push(
                kind,
                &thread_id,
                title.as_deref(),
                workspace_id.as_deref(),
            );
        }
    }

    pub(super) fn handle_thread_event(
        &mut self,
        session_id: &acp::SessionId,
        thread: &Entity<AcpThread>,
        event: &AcpThreadEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            AcpThreadEvent::NewEntry => {
                let index = thread.read(cx).entries().len().saturating_sub(1);
                self.mark_dirty(
                    session_id,
                    |stream| {
                        stream.dirty.insert(index);
                    },
                    cx,
                );
            }
            AcpThreadEvent::EntryUpdated(index) => {
                let index = *index;
                self.mark_dirty(
                    session_id,
                    |stream| {
                        stream.dirty.insert(index);
                    },
                    cx,
                );
            }
            AcpThreadEvent::EntriesRemoved(range) => {
                let start = range.start;
                self.mark_dirty(
                    session_id,
                    |stream| {
                        stream.removed_from =
                            Some(stream.removed_from.map_or(start, |from| from.min(start)));
                    },
                    cx,
                );
            }
            AcpThreadEvent::ToolAuthorizationRequested(request_id) => {
                let Some(thread_id) = CompanionThreads::thread_id(session_id, cx) else {
                    return;
                };
                let thread = thread.read(cx);
                if let Some(request) = thread.permission_request(*request_id) {
                    let message = entries::tool_authorization(&thread_id, thread, request, cx);
                    self.broadcast(&message, cx);
                }
            }
            AcpThreadEvent::ToolAuthorizationReceived(request_id) => {
                let Some(thread_id) = CompanionThreads::thread_id(session_id, cx) else {
                    return;
                };
                let request_id = serde_json::to_value(request_id)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_string))
                    .unwrap_or_default();
                self.broadcast(
                    &DesktopMessage::ToolAuthorizationResolved {
                        thread_id,
                        request_id,
                    },
                    cx,
                );
            }
            AcpThreadEvent::ElicitationRequested(id) => {
                let Some(thread_id) = CompanionThreads::thread_id(session_id, cx) else {
                    return;
                };
                let message = thread
                    .read(cx)
                    .elicitation(id)
                    .and_then(|(_, elicitation)| {
                        entries::elicitation_prompt(&thread_id, elicitation)
                    });
                if let Some(message) = message {
                    self.broadcast(&message, cx);
                }
            }
            AcpThreadEvent::ConfigOptionsUpdated(options) => {
                let options = convert_config_options(options);
                self.send_config(session_id, options, cx);
            }
            AcpThreadEvent::ElicitationResponded(id) => {
                let Some(thread_id) = CompanionThreads::thread_id(session_id, cx) else {
                    return;
                };
                self.broadcast(
                    &DesktopMessage::ElicitationResolved {
                        thread_id,
                        elicitation_id: id.0.to_string(),
                    },
                    cx,
                );
            }
            AcpThreadEvent::PromptCapabilitiesUpdated => self.learn_image_support(thread, cx),
            _ => {}
        }
    }

    pub(super) fn mark_dirty(
        &mut self,
        session_id: &acp::SessionId,
        mark: impl FnOnce(&mut Stream),
        cx: &mut Context<Self>,
    ) {
        let Some(stream) = self.streams.get_mut(session_id) else {
            return;
        };
        mark(stream);
        if stream.flush.is_some() {
            return;
        }
        let session_id = session_id.clone();
        stream.flush = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ENTRY_FLUSH_DELAY).await;
            this.update(cx, |this, cx| this.flush_entries(&session_id, cx))
                .log_err();
        }));
    }

    pub(super) fn flush_entries(&mut self, session_id: &acp::SessionId, cx: &mut Context<Self>) {
        let Some(thread) = self.threads.read(cx).thread(session_id) else {
            return;
        };
        let Some(stream) = self.streams.get_mut(session_id) else {
            return;
        };
        stream.flush = None;
        let thread = thread.read(cx);
        let current = thread.entries();
        // Each op with the shorter form a `thread_deltas` phone gets, if any.
        let mut ops: Vec<(DeltaOp, Option<DeltaOp>)> = Vec::new();
        let tail_start = current.len().saturating_sub(TAIL_ENTRIES);
        stream
            .dirty
            .extend(tail_start..current.len().min(stream.sent.len()));

        if let Some(from) = stream.removed_from.take()
            && from < stream.sent.len()
        {
            ops.push((
                DeltaOp::RemoveEntries {
                    start: from,
                    end: stream.sent.len(),
                },
                None,
            ));
            stream.sent.truncate(from);
        }
        for index in std::mem::take(&mut stream.dirty) {
            if index >= stream.sent.len() || index >= current.len() {
                continue;
            }
            let entry = entries::entry(thread, &current[index], cx);
            if entry != stream.sent[index] {
                let appended =
                    appended_text(&stream.sent[index], &entry).map(|text| DeltaOp::AppendText {
                        index,
                        text: text.to_string(),
                    });
                stream.sent[index] = entry.clone();
                ops.push((DeltaOp::UpdateEntry { index, entry }, appended));
            }
        }
        for index in stream.sent.len()..current.len() {
            let entry = entries::entry(thread, &current[index], cx);
            stream.sent.push(entry.clone());
            ops.push((DeltaOp::NewEntry { entry }, None));
        }
        // Keep looking while the agent works or its text is still being
        // revealed (which can run past the turn's last event), and once more
        // after anything changed.
        let keep_looking = !ops.is_empty()
            || thread.is_revealing_text()
            || thread.foreground_activity().is_active();

        self.send_deltas(session_id, ops, cx);
        if keep_looking {
            self.mark_dirty(session_id, |_| {}, cx);
        }
    }

    pub(super) fn send_config(
        &mut self,
        session_id: &acp::SessionId,
        options: Vec<ConfigOption>,
        cx: &mut Context<Self>,
    ) {
        let Some(stream) = self.streams.get_mut(session_id) else {
            return;
        };
        if stream.last_config.as_ref() == Some(&options) {
            return;
        }
        stream.last_config = Some(options.clone());
        let message = DesktopMessage::ThreadConfig {
            thread_id: stream.thread_id.clone(),
            options,
        };
        let subscribers = stream.subscribers.iter().cloned().collect::<Vec<_>>();
        for device_id in subscribers {
            self.send(&device_id, &message, cx);
        }
    }

    pub(super) fn send_title(
        &mut self,
        session_id: &acp::SessionId,
        title: String,
        cx: &mut Context<Self>,
    ) {
        let Some(stream) = self.streams.get_mut(session_id) else {
            return;
        };
        if stream.last_title.as_ref() == Some(&title) {
            return;
        }
        stream.last_title = Some(title.clone());
        self.send_delta(session_id, DeltaOp::Title { title }, cx);
    }

    fn send_delta(&mut self, session_id: &acp::SessionId, op: DeltaOp, cx: &mut Context<Self>) {
        self.send_deltas(session_id, vec![(op, None)], cx);
    }

    /// Sends ops in order, each taking the next seq. A phone that accepts
    /// `thread_deltas` gets them in one message, using each op's shorter form
    /// where there is one; any other phone gets a `thread_delta` per op.
    fn send_deltas(
        &mut self,
        session_id: &acp::SessionId,
        ops: Vec<(DeltaOp, Option<DeltaOp>)>,
        cx: &mut Context<Self>,
    ) {
        let Some(stream) = self.streams.get_mut(session_id) else {
            return;
        };
        if ops.is_empty() {
            return;
        }
        let first_seq = stream.seq + 1;
        stream.seq += ops.len() as u64;
        let thread_id = stream.thread_id.clone();
        let (batching, single): (Vec<String>, Vec<String>) = stream
            .subscribers
            .iter()
            .cloned()
            .partition(|device_id| self.batching.contains(device_id));

        if !single.is_empty() {
            let messages = ops
                .iter()
                .zip(first_seq..)
                .map(|((op, _), seq)| DesktopMessage::ThreadDelta {
                    thread_id: thread_id.clone(),
                    seq,
                    op: op.clone(),
                })
                .collect::<Vec<_>>();
            for device_id in &single {
                for message in &messages {
                    self.send(device_id, message, cx);
                }
            }
        }
        if !batching.is_empty() {
            let message = DesktopMessage::ThreadDeltas {
                thread_id,
                seq: first_seq + ops.len() as u64 - 1,
                ops: ops
                    .into_iter()
                    .map(|(op, short)| short.unwrap_or(op))
                    .collect(),
            };
            for device_id in &batching {
                self.send(device_id, &message, cx);
            }
        }
    }
}
