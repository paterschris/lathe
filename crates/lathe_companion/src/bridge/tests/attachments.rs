use super::*;
use crate::bridge::attachments::{MAX_ATTACHMENT_BYTES, MAX_MESSAGE_ATTACHMENTS, UPLOAD_TIMEOUT};
use base64::{Engine as _, engine::general_purpose::STANDARD};

/// A one pixel PNG.
const PICTURE: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

/// The picture as two `attachment_chunk` messages.
fn picture_chunks(attachment_id: &str) -> [Value; 2] {
    let bytes = STANDARD.decode(PICTURE).unwrap();
    let (first, second) = bytes.split_at(bytes.len() / 2);
    [(0, first), (1, second)].map(|(index, piece)| {
        json!({
            "type": "attachment_chunk",
            "client_msg_id": format!("{attachment_id}-{index}"),
            "attachment_id": attachment_id,
            "index": index,
            "total": 2,
            "mime_type": "image/png",
            "data": STANDARD.encode(piece),
        })
    })
}

fn upload(harness: &mut Harness, attachment_id: &str, cx: &mut TestAppContext) {
    for chunk in picture_chunks(attachment_id) {
        harness.say(chunk, cx);
    }
}

/// The error code of each ack since the last call, `null` for a success.
fn ack_codes(harness: &mut Harness) -> Vec<Value> {
    harness
        .received()
        .iter()
        .filter(|message| message["type"] == "ack")
        .map(|ack| ack["error"]["code"].clone())
        .collect()
}

fn sent_images(thread: &Entity<AcpThread>, cx: &mut TestAppContext) -> Vec<(String, String)> {
    thread.read_with(cx, |thread, _| {
        thread
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                acp_thread::AgentThreadEntry::UserMessage(message) => Some(message),
                _ => None,
            })
            .flat_map(|message| message.content.source_blocks().iter())
            .filter_map(|block| match block {
                acp::ContentBlock::Image(image) => {
                    Some((image.mime_type.to_string(), image.data.to_string()))
                }
                _ => None,
            })
            .collect()
    })
}

#[gpui::test]
async fn sends_uploaded_pictures_with_a_message(cx: &mut TestAppContext) {
    let (mut harness, _connection, thread, thread_key) = streaming_thread(cx).await;
    harness.say(
        json!({ "type": "subscribe", "client_msg_id": "m1", "thread_id": thread_key }),
        cx,
    );
    let received = harness.received();
    assert_eq!(
        of_type(&received, "thread_snapshot")[0]["accepts_images"],
        true
    );

    upload(&mut harness, "a1", cx);
    harness.say(
        json!({
            "type": "send_message", "client_msg_id": "m2", "thread_id": thread_key,
            "text": "What is this?", "attachments": ["a1"]
        }),
        cx,
    );
    assert_eq!(
        ack_codes(&mut harness),
        [Value::Null, Value::Null, Value::Null]
    );
    assert_eq!(
        sent_images(&thread, cx),
        [("image/png".to_string(), PICTURE.to_string())]
    );
    harness
        .bridge
        .read_with(cx, |bridge, _| assert!(bridge.uploads.is_empty()));

    // A picture is sent once: the same id again is gone.
    harness.say(
        json!({
            "type": "send_message", "client_msg_id": "m3", "thread_id": thread_key,
            "text": "", "attachments": ["a1"]
        }),
        cx,
    );
    assert_eq!(ack_codes(&mut harness), [json!("attachment_not_found")]);
}

#[gpui::test]
async fn sends_a_picture_without_text(cx: &mut TestAppContext) {
    let (mut harness, _connection, thread, thread_key) = streaming_thread(cx).await;
    upload(&mut harness, "a1", cx);
    harness.say(
        json!({
            "type": "send_message", "client_msg_id": "m1", "thread_id": thread_key,
            "text": "", "attachments": ["a1"]
        }),
        cx,
    );
    assert_eq!(
        ack_codes(&mut harness),
        [Value::Null, Value::Null, Value::Null]
    );
    assert_eq!(sent_images(&thread, cx).len(), 1);
}

#[gpui::test]
async fn refuses_pictures_it_cannot_use(cx: &mut TestAppContext) {
    let (mut harness, _connection, thread, thread_key) = streaming_thread(cx).await;
    let [first, second] = picture_chunks("a1");

    // Half an upload isn't a picture yet.
    harness.say(first.clone(), cx);
    harness.say(
        json!({
            "type": "send_message", "client_msg_id": "m1", "thread_id": thread_key,
            "text": "Look", "attachments": ["a1"]
        }),
        cx,
    );
    assert_eq!(
        ack_codes(&mut harness),
        [Value::Null, json!("attachment_not_found")]
    );

    // A piece out of order drops the upload, and so does starting it over.
    let mut skipped = second.clone();
    skipped["client_msg_id"] = json!("skipped");
    skipped["index"] = json!(2);
    skipped["total"] = json!(3);
    harness.say(skipped, cx);
    let mut late = second;
    late["client_msg_id"] = json!("late");
    harness.say(late, cx);
    assert_eq!(
        ack_codes(&mut harness),
        [json!("bad_message"), json!("attachment_not_found")]
    );

    let mut text_file = first.clone();
    text_file["client_msg_id"] = json!("text");
    text_file["mime_type"] = json!("text/plain");
    harness.say(text_file, cx);
    let mut not_base64 = first.clone();
    not_base64["client_msg_id"] = json!("garbage");
    not_base64["data"] = json!("not base64!");
    harness.say(not_base64, cx);
    let mut too_big = first;
    too_big["client_msg_id"] = json!("big");
    too_big["attachment_id"] = json!("big");
    too_big["data"] = json!(STANDARD.encode(vec![0u8; MAX_ATTACHMENT_BYTES + 1]));
    harness.say(too_big, cx);
    assert_eq!(
        ack_codes(&mut harness),
        [
            json!("bad_message"),
            json!("bad_message"),
            json!("bad_message")
        ]
    );
    harness
        .bridge
        .read_with(cx, |bridge, _| assert!(bridge.uploads.is_empty()));

    // Too many pictures, or one twice, sends nothing and keeps the uploads.
    let attachment_ids = (0..=MAX_MESSAGE_ATTACHMENTS)
        .map(|index| format!("p{index}"))
        .collect::<Vec<_>>();
    for attachment_id in &attachment_ids {
        upload(&mut harness, attachment_id, cx);
    }
    harness.received();
    harness.say(
        json!({
            "type": "send_message", "client_msg_id": "m2", "thread_id": thread_key,
            "text": "", "attachments": attachment_ids
        }),
        cx,
    );
    harness.say(
        json!({
            "type": "send_message", "client_msg_id": "m3", "thread_id": thread_key,
            "text": "", "attachments": ["p0", "p0"]
        }),
        cx,
    );
    harness.say(
        json!({
            "type": "send_message", "client_msg_id": "m4", "thread_id": "missing",
            "text": "", "attachments": ["p0"]
        }),
        cx,
    );
    assert_eq!(
        ack_codes(&mut harness),
        [
            json!("bad_message"),
            json!("bad_message"),
            json!("thread_not_found")
        ]
    );
    assert!(sent_images(&thread, cx).is_empty());
    harness.say(
        json!({
            "type": "send_message", "client_msg_id": "m5", "thread_id": thread_key,
            "text": "", "attachments": ["p0", "p1"]
        }),
        cx,
    );
    assert_eq!(ack_codes(&mut harness), [Value::Null]);
    assert_eq!(sent_images(&thread, cx).len(), 2);
}

#[gpui::test]
async fn drops_unsent_pictures_after_a_while(cx: &mut TestAppContext) {
    let (mut harness, _connection, _thread, thread_key) = streaming_thread(cx).await;
    upload(&mut harness, "a1", cx);
    cx.executor().advance_clock(UPLOAD_TIMEOUT / 2);
    upload(&mut harness, "a2", cx);
    // The second upload restarted the wait for both.
    cx.executor().advance_clock(UPLOAD_TIMEOUT / 2);
    cx.run_until_parked();
    harness
        .bridge
        .read_with(cx, |bridge, _| assert!(!bridge.uploads.is_empty()));

    cx.executor().advance_clock(UPLOAD_TIMEOUT);
    cx.run_until_parked();
    harness
        .bridge
        .read_with(cx, |bridge, _| assert!(bridge.uploads.is_empty()));
    harness.received();
    harness.say(
        json!({
            "type": "send_message", "client_msg_id": "m1", "thread_id": thread_key,
            "text": "Look", "attachments": ["a1"]
        }),
        cx,
    );
    assert_eq!(ack_codes(&mut harness), [json!("attachment_not_found")]);
}

#[gpui::test]
async fn keeps_pictures_while_the_phone_is_away(cx: &mut TestAppContext) {
    let (mut harness, _connection, thread, thread_key) = streaming_thread(cx).await;
    let [first, second] = picture_chunks("a1");
    harness.say(first, cx);
    let device_id = harness.phone.device_id();
    for online in [false, true] {
        harness.companion.update(cx, |companion, cx| {
            companion.handle_relay_message(
                json!({ "type": "presence", "device_id": device_id, "online": online }),
                cx,
            )
        });
        cx.run_until_parked();
    }
    harness.received();

    // The upload carries on where it stopped. A piece whose ack was lost
    // with the connection can be sent again.
    harness.say(second.clone(), cx);
    let mut again = second;
    again["client_msg_id"] = json!("again");
    harness.say(again, cx);
    harness.say(
        json!({
            "type": "send_message", "client_msg_id": "m1", "thread_id": thread_key,
            "text": "Look", "attachments": ["a1"]
        }),
        cx,
    );
    assert_eq!(
        ack_codes(&mut harness),
        [Value::Null, Value::Null, Value::Null]
    );
    assert_eq!(
        sent_images(&thread, cx),
        [("image/png".to_string(), PICTURE.to_string())]
    );

    upload(&mut harness, "a2", cx);
    harness.say(json!({ "type": "unpair", "client_msg_id": "u1" }), cx);
    harness
        .bridge
        .read_with(cx, |bridge, _| assert!(bridge.uploads.is_empty()));
}

#[gpui::test]
async fn keeps_pictures_from_an_agent_that_takes_none(cx: &mut TestAppContext) {
    let connection = StubAgentConnection::new()
        .with_prompt_capabilities(watch::Receiver::constant(acp::PromptCapabilities::new()));
    let (mut harness, _connection, thread, thread_key) =
        streaming_thread_with(connection, cx).await;
    harness.say(
        json!({ "type": "subscribe", "client_msg_id": "m1", "thread_id": thread_key }),
        cx,
    );
    let received = harness.received();
    assert_eq!(
        of_type(&received, "thread_snapshot")[0].get("accepts_images"),
        None
    );

    upload(&mut harness, "a1", cx);
    harness.say(
        json!({
            "type": "send_message", "client_msg_id": "m2", "thread_id": thread_key,
            "text": "Look", "attachments": ["a1"]
        }),
        cx,
    );
    assert_eq!(
        ack_codes(&mut harness),
        [Value::Null, Value::Null, json!("unsupported")]
    );
    assert!(sent_images(&thread, cx).is_empty());
}

#[gpui::test]
async fn remembers_which_agents_take_pictures(cx: &mut TestAppContext) {
    let (harness, _connection, _thread, _thread_key) = streaming_thread(cx).await;
    harness.bridge.read_with(cx, |bridge, cx| {
        assert_eq!(bridge.image_support.get("stub"), Some(&true));
        // Saved, for the next time Lathe starts.
        assert_eq!(
            crate::bridge::attachments::load_image_support(cx).get("stub"),
            Some(&true)
        );
    });

    let (mut harness, _connection, _thread, _thread_key) = streaming_thread_with(
        StubAgentConnection::new()
            .with_prompt_capabilities(watch::Receiver::constant(acp::PromptCapabilities::new())),
        cx,
    )
    .await;
    harness.bridge.read_with(cx, |bridge, _| {
        assert_eq!(bridge.image_support.get("stub"), Some(&false))
    });

    // A new thread with pictures for that agent is refused before anything
    // is created, and the pictures stay for another agent.
    upload(&mut harness, "a1", cx);
    harness.say(
        json!({
            "type": "new_thread", "client_msg_id": "n1", "workspace_id": "w", "agent_id": "stub",
            "text": "Look", "attachments": ["a1"]
        }),
        cx,
    );
    assert_eq!(
        ack_codes(&mut harness),
        [Value::Null, Value::Null, json!("unsupported")]
    );
    let device_id = harness.phone.device_id();
    harness.bridge.read_with(cx, |bridge, _| {
        assert_eq!(
            bridge.check_uploads(&device_id, &["a1".to_string()]),
            Ok(())
        )
    });
}

/// A phone starts a thread with a picture in a real agent panel. Returns the
/// phone's ack, the pictures the agent was sent, whether Lathe kept the
/// thread, and whether the phone's upload is still there to send again.
async fn first_message_with_a_picture(
    connection: StubAgentConnection,
    cx: &mut TestAppContext,
) -> (Value, usize, bool, bool) {
    agent_ui::test_support::init_test(cx);
    let (companion, outgoing, identity) = connected_companion(cx);
    cx.update(|cx| {
        crate::tests::enable_companion_for_test(cx);
        crate::init_threads(cx);
        agent::ThreadStore::init_global(cx);
        ThreadMetadataStore::init_global(cx);
        language_model::LanguageModelRegistry::test(cx);
    });
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/project"), json!({ "src": {} }))
        .await;
    cx.update(|cx| <dyn fs::Fs>::set_global(fs.clone(), cx));
    let project = Project::test(fs, [path!("/project").as_ref()], cx).await;
    cx.update(|cx| ThreadMetadataStore::global(cx).read(cx).reload_task())
        .await;
    let mut harness = connect_phone(companion, outgoing, identity, cx);

    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let window = cx.update(|window, _| window.window_handle().downcast::<MultiWorkspace>());
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        let panel = cx.new(|cx| AgentPanel::test_new(workspace, window, cx));
        workspace.add_panel(panel.clone(), window, cx);
        panel
    });
    agent_ui::test_support::set_stub_agent_connection(connection);

    // As `new_thread` does for a message with pictures: the thread starts
    // empty and the message is held.
    let thread_id = panel.update_in(cx, |panel, window, cx| {
        panel.create_thread_with_options(
            CreateThreadOptions {
                agent: Some(Agent::Stub),
                ..CreateThreadOptions::default()
            },
            AgentThreadSource::AgentPanel,
            window,
            cx,
        )
    });
    let view = panel.read_with(cx, |panel, cx| {
        panel.conversation_view_for_id(&thread_id, cx).cloned()
    });
    let device_id = harness.phone.device_id();
    upload(&mut harness, "a1", cx);
    harness.received();
    harness.bridge.update(cx, |bridge, cx| {
        let held = HeldMessage {
            text: "What is this?".into(),
            uploads: bridge
                .take_uploads(&device_id, &["a1".to_string()], cx)
                .unwrap(),
            view: view.unwrap().downgrade(),
            panel: panel.downgrade(),
            window: window.unwrap(),
        };
        bridge.await_new_thread(&device_id, "n1", thread_id, Some(held), cx)
    });
    cx.run_until_parked();

    let acks = harness
        .received()
        .into_iter()
        .filter(|message| message["type"] == "ack")
        .collect::<Vec<_>>();
    assert_eq!(acks.len(), 1, "{acks:#?}");
    let view = panel.read_with(cx, |panel, cx| {
        panel.conversation_view_for_id(&thread_id, cx).cloned()
    });
    let pictures = view
        .as_ref()
        .and_then(|view| view.read_with(cx, |view, _| view.root_thread_view()))
        .map(|thread_view| {
            let thread = thread_view.read_with(cx, |thread_view, _| thread_view.thread.clone());
            sent_images(&thread, cx).len()
        })
        .unwrap_or(0);
    let kept = view.is_some()
        && cx.update(|_, cx| {
            ThreadMetadataStore::global(cx)
                .read(cx)
                .entry(thread_id)
                .is_some()
        });
    let restored = harness.bridge.read_with(cx, |bridge, _| {
        bridge
            .check_uploads(&device_id, &["a1".to_string()])
            .is_ok()
    });
    (acks[0].clone(), pictures, kept, restored)
}

#[gpui::test]
async fn sends_a_new_threads_pictures_once_the_agent_takes_them(cx: &mut TestAppContext) {
    let (ack, pictures, kept, restored) =
        first_message_with_a_picture(StubAgentConnection::new(), cx).await;
    assert_eq!(ack["ok"], true, "{ack:#?}");
    assert!(ack["thread_id"].is_string(), "{ack:#?}");
    assert_eq!(pictures, 1);
    assert!(kept);
    assert!(!restored);
}

#[gpui::test]
async fn refuses_a_new_threads_pictures_when_the_agent_takes_none(cx: &mut TestAppContext) {
    let connection = StubAgentConnection::new()
        .with_prompt_capabilities(watch::Receiver::constant(acp::PromptCapabilities::new()));
    let (ack, pictures, kept, restored) = first_message_with_a_picture(connection, cx).await;
    assert_eq!(ack["error"]["code"], "unsupported", "{ack:#?}");
    assert_eq!(pictures, 0);
    assert!(!kept);
    assert!(restored);
}
