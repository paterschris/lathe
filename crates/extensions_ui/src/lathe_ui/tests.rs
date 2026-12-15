use super::*;
use crate::lathe_editor::ExtensionBufferDelegate;
use extension_host::wasm_host::lathe::LatheEditorDelegate as _;
use fs::FakeFs;
use gpui::TestAppContext;
use serde_json::json;
use settings::SettingsStore;
use std::path::Path;

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        editor::init(cx);
    });
}

#[derive(Clone, Default)]
struct Recorded(Arc<parking_lot::Mutex<Vec<(LatheBufferEvent, String)>>>);

impl Recorded {
    fn take(&self) -> Vec<(LatheBufferEvent, String)> {
        std::mem::take(&mut *self.0.lock())
    }
}

/// A sink that records events, and on `changed` edits the buffer the way an
/// extension's handler would, through the extension buffer delegate.
fn recording_sink(recorded: Recorded, wants_changes: bool) -> EventSink {
    let closed_recorded = recorded.clone();
    EventSink {
        wants: Arc::new(move |capability, _| {
            wants_changes || capability != LatheCapability::EventsChange
        }),
        dispatch: Arc::new(move |event, buffer, edited_by_extensions, cx| {
            recorded.0.lock().push((event, buffer.read(cx).text()));
            if event == LatheBufferEvent::Changed {
                let delegate =
                    ExtensionBufferDelegate::new(buffer.downgrade(), edited_by_extensions.clone());
                cx.spawn(async move |cx| {
                    let snapshot = delegate.snapshot(cx).unwrap().unwrap();
                    let end = snapshot.text.len();
                    delegate
                        .edit(snapshot.version, vec![(end..end, "!".into())], cx)
                        .unwrap();
                })
                .detach();
            }
        }),
        closed: Arc::new({
            let recorded = closed_recorded;
            move |path, _abs_path, _cx| {
                recorded
                    .0
                    .lock()
                    .push((LatheBufferEvent::BufferClosed, path.unwrap_or_default()))
            }
        }),
        edited_by_extensions: ExtensionEditedBuffers::default(),
    }
}

#[gpui::test]
async fn test_project_buffer_events(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", json!({ "notes.txt": "hello" }))
        .await;
    let project = Project::test(fs.clone(), [Path::new("/root")], cx).await;

    let recorded = Recorded::default();
    project.update(cx, |project, cx| {
        watch_project_buffers(project, recording_sink(recorded.clone(), true), cx)
    });

    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/root/notes.txt", cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        recorded.take(),
        vec![(LatheBufferEvent::Opened, "hello".into())]
    );

    buffer.update(cx, |buffer, cx| buffer.edit([(5..5, " w")], None, cx));
    cx.executor().advance_clock(CHANGE_DEBOUNCE / 2);
    buffer.update(cx, |buffer, cx| buffer.edit([(7..7, "orld")], None, cx));
    cx.executor().advance_clock(CHANGE_DEBOUNCE / 2);
    cx.run_until_parked();
    assert_eq!(recorded.take(), vec![], "still typing");

    cx.executor().advance_clock(CHANGE_DEBOUNCE);
    cx.run_until_parked();
    assert_eq!(
        recorded.take(),
        vec![(LatheBufferEvent::Changed, "hello world".into())],
        "one event once typing paused"
    );
    assert_eq!(
        buffer.read_with(cx, |buffer, _| buffer.text()),
        "hello world!"
    );

    cx.executor().advance_clock(CHANGE_DEBOUNCE * 2);
    cx.run_until_parked();
    assert_eq!(
        recorded.take(),
        vec![],
        "the extension's own edit is not reported back as a change"
    );

    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, ">")], None, cx));
    cx.executor().advance_clock(CHANGE_DEBOUNCE);
    cx.run_until_parked();
    assert_eq!(
        recorded.take(),
        vec![(LatheBufferEvent::Changed, ">hello world!".into())],
        "a user edit after the extension's edit is reported"
    );

    project
        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        .await
        .unwrap();
    cx.run_until_parked();
    let saved = recorded.take();
    assert!(
        saved
            .iter()
            .any(|(event, text)| *event == LatheBufferEvent::Saved && text.starts_with(">hello")),
        "{saved:?}"
    );

    // Closing the last handle to the file (its last tab) closes it.
    drop(buffer);
    cx.update(|_| {});
    cx.run_until_parked();
    assert_eq!(
        recorded.take(),
        vec![(LatheBufferEvent::BufferClosed, "notes.txt".into())],
        "closing reports the file's project path"
    );
}

#[gpui::test]
async fn test_no_change_tracking_without_listeners(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", json!({ "notes.txt": "hello" }))
        .await;
    let project = Project::test(fs.clone(), [Path::new("/root")], cx).await;
    let recorded = Recorded::default();
    project.update(cx, |project, cx| {
        watch_project_buffers(project, recording_sink(recorded.clone(), false), cx)
    });
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/root/notes.txt", cx)
        })
        .await
        .unwrap();
    recorded.take();

    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "x")], None, cx));
    cx.executor().advance_clock(CHANGE_DEBOUNCE * 2);
    cx.run_until_parked();
    assert_eq!(recorded.take(), vec![]);
}

#[gpui::test]
async fn test_prompt_delegate_answers(cx: &mut TestAppContext) {
    init_test(cx);
    let items = vec![
        PickItem {
            id: "a".into(),
            label: "Apple".into(),
            detail: None,
        },
        PickItem {
            id: "b".into(),
            label: "Banana".into(),
            detail: Some("yellow".into()),
        },
    ];

    let answer = |mut delegate: ExtensionPromptDelegate,
                  act: fn(
        &mut Picker<ExtensionPromptDelegate>,
        &mut Window,
        &mut Context<Picker<ExtensionPromptDelegate>>,
    ),
                  cx: &mut TestAppContext| {
        let (sender, receiver) = oneshot::channel();
        delegate.answer = Some(sender);
        let window = cx.add_window(|window, cx| Picker::uniform_list(delegate, window, cx));
        window
            .update(cx, |picker, window, cx| act(picker, window, cx))
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        receiver
    };

    let receiver = answer(
        ExtensionPromptDelegate::pick("Fruit".into(), items.clone()),
        |picker, window, cx| {
            picker.delegate.set_selected_index(1, window, cx);
            picker.delegate.confirm(false, window, cx);
        },
        cx,
    );
    assert_eq!(receiver.await.unwrap(), Some("b".into()));

    let receiver = answer(
        ExtensionPromptDelegate::input("Name".into()),
        |picker, window, cx| {
            picker
                .delegate
                .update_matches("Ada".into(), window, cx)
                .detach();
            picker.delegate.confirm(false, window, cx);
        },
        cx,
    );
    assert_eq!(receiver.await.unwrap(), Some("Ada".into()));

    let receiver = answer(
        ExtensionPromptDelegate::pick("Fruit".into(), items),
        |picker, window, cx| picker.delegate.dismissed(window, cx),
        cx,
    );
    assert_eq!(receiver.await.unwrap(), None);

    let receiver = answer(
        ExtensionPromptDelegate::input("Name".into()),
        |_, _, _| {},
        cx,
    );
    assert_eq!(
        receiver.await.unwrap_or(None),
        None,
        "closing the prompt without answering yields None"
    );
}

#[gpui::test]
async fn test_status_texts(cx: &mut TestAppContext) {
    init_test(cx);
    let status_texts = cx.new(|_| ExtensionStatusTexts::default());
    let views = cx.new(|_| ExtensionViews::default());
    let ui = LatheUi {
        status_texts: status_texts.downgrade(),
        views: views.downgrade(),
    };
    let mut async_cx = cx.to_async();
    ui.set_status_text("one".into(), Some("12 words".into()), None, &mut async_cx);
    ui.set_status_text(
        "two".into(),
        Some("ok".into()),
        Some("tip".into()),
        &mut async_cx,
    );
    ui.set_status_text("one".into(), None, None, &mut async_cx);
    status_texts.read_with(cx, |status_texts, _| {
        assert_eq!(
            status_texts.texts.iter().collect::<Vec<_>>(),
            vec![(
                &Arc::<str>::from("two"),
                &StatusEntry::Text {
                    text: "ok".into(),
                    tooltip: Some("tip".into()),
                }
            )]
        );
    });

    let item = LatheStatusItem {
        label: "3 TODOs".into(),
        icon: Some("check".into()),
        tooltip: None,
        tone: extension_host::wasm_host::lathe_views::Tone::Warning,
    };
    ui.set_status_item("two".into(), Some(item.clone()), &mut async_cx);
    status_texts.read_with(cx, |status_texts, _| {
        assert_eq!(
            status_texts.texts.get("two"),
            Some(&StatusEntry::Item(item.clone())),
            "a status item replaces the extension's status text"
        );
    });
    ui.set_status_item("two".into(), None, &mut async_cx);
    status_texts.read_with(cx, |status_texts, _| assert!(status_texts.texts.is_empty()));
}

#[gpui::test]
fn test_view_shown_and_hidden(cx: &mut TestAppContext) {
    let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let views = cx.new(|_| {
        ExtensionViews::with_surface_sink({
            let events = events.clone();
            Arc::new(move |extension_id, event, _| {
                events.lock().push((extension_id.to_string(), event))
            })
        })
    });
    let attach = |cx: &mut TestAppContext| {
        views.update(cx, |views, cx| {
            views.attach("ext".into(), "main".into(), cx)
        })
    };
    let detach = |cx: &mut TestAppContext| {
        views.update(cx, |views, cx| {
            views.detach("ext".into(), "main".into(), cx)
        })
    };
    attach(cx);
    attach(cx);
    detach(cx);
    assert_eq!(
        std::mem::take(&mut *events.lock()),
        vec![(
            "ext".to_string(),
            LatheSurfaceEvent::ViewShown("main".into())
        )],
        "only the first surface showing a view counts, and one is still open"
    );
    detach(cx);
    detach(cx);
    assert_eq!(
        std::mem::take(&mut *events.lock()),
        vec![(
            "ext".to_string(),
            LatheSurfaceEvent::ViewHidden("main".into())
        )],
        "hidden once, when the last surface closes; extra detaches are ignored"
    );
}
