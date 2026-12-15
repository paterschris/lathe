use super::*;

pub fn watch_project_buffers(project: &mut Project, sink: EventSink, cx: &mut Context<Project>) {
    let buffer_store = project.buffer_store().clone();
    // Shared between the buffer store subscription and each buffer's
    // subscription, all on the main thread.
    let watched = Rc::new(RefCell::new(HashMap::<
        text::BufferId,
        (Subscription, Option<Task<()>>),
    >::default()));

    // Where each watched file was, for `closed`: by then the buffer is gone.
    let locations = Rc::new(RefCell::new(HashMap::<
        text::BufferId,
        (Option<String>, Option<String>),
    >::default()));

    cx.subscribe(&buffer_store, move |_project, _buffer_store, event, cx| {
        match event {
            BufferStoreEvent::BufferAdded(buffer) => {
                // Only files: untitled buffers and other scratch text are not
                // reported.
                if buffer.read(cx).file().is_none() {
                    return;
                }
                let location = crate::lathe_editor::file_location(buffer.read(cx), cx);
                locations.borrow_mut().insert(
                    buffer.read(cx).remote_id(),
                    (location.path, location.abs_path),
                );
                send(&sink, LatheBufferEvent::Opened, buffer, cx);
                let buffer_id = buffer.read(cx).remote_id();
                let subscription = cx.subscribe(buffer, {
                    let watched = watched.clone();
                    let sink = sink.clone();
                    move |_project, buffer, event, cx| {
                        on_buffer_event(&buffer, event, &watched, &sink, cx)
                    }
                });
                watched.borrow_mut().insert(buffer_id, (subscription, None));
            }
            BufferStoreEvent::BufferDropped(buffer_id) => {
                watched.borrow_mut().remove(buffer_id);
                sink.edited_by_extensions.forget(*buffer_id);
                let location = locations.borrow_mut().remove(buffer_id);
                if let Some((path, abs_path)) = location
                    && (sink.wants)(LatheCapability::EventsOpen, cx)
                {
                    (sink.closed)(path, abs_path, cx);
                }
            }
            _ => {}
        }
    })
    .detach();
}

pub(super) fn send(
    sink: &EventSink,
    event: LatheBufferEvent,
    buffer: &Entity<Buffer>,
    cx: &mut App,
) {
    if (sink.wants)(event.capability(), cx) {
        (sink.dispatch)(event, buffer, &sink.edited_by_extensions, cx);
    }
}

pub(super) fn on_buffer_event(
    buffer: &Entity<Buffer>,
    event: &BufferEvent,
    watched: &Rc<RefCell<HashMap<text::BufferId, (Subscription, Option<Task<()>>)>>>,
    sink: &EventSink,
    cx: &mut Context<Project>,
) {
    match event {
        BufferEvent::Saved => send(sink, LatheBufferEvent::Saved, buffer, cx),
        BufferEvent::Edited { .. } => {
            if !(sink.wants)(LatheCapability::EventsChange, cx) {
                return;
            }
            let buffer_id = buffer.read(cx).remote_id();
            let weak_buffer = buffer.downgrade();
            let sink = sink.clone();
            let debounce = cx.spawn(async move |_project, cx| {
                cx.background_executor().timer(CHANGE_DEBOUNCE).await;
                cx.update(|cx| {
                    let Some(buffer) = weak_buffer.upgrade() else {
                        return;
                    };
                    if sink
                        .edited_by_extensions
                        .is_unchanged_since_extension_edit(buffer.read(cx))
                    {
                        return;
                    }
                    send(&sink, LatheBufferEvent::Changed, &buffer, cx);
                });
            });
            if let Some((_, pending)) = watched.borrow_mut().get_mut(&buffer_id) {
                *pending = Some(debounce);
            }
        }
        _ => {}
    }
}
