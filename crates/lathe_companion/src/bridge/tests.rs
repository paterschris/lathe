use super::workspaces::workspace_name;
use super::*;
use crate::companion::tests::{FakePhone, add_paired, connected_companion, drain, phone_says};
use acp_thread::{AgentConnection as _, PermissionOptions, StubAgentConnection};
use agent_client_protocol::v1::schema as acp_v1;
use agent_ui::thread_metadata_store::ThreadId;
use gpui::{TestAppContext, UpdateGlobal as _};
use project::{FakeFs, Project, WorktreePaths};
use serde_json::{Value, json};
use std::{path::Path, rc::Rc};
use util::path;

mod attachments;
mod phone_driven;

struct Harness {
    bridge: Entity<Bridge>,
    companion: Entity<Companion>,
    outgoing: futures::channel::mpsc::UnboundedReceiver<String>,
    identity: Arc<crate::crypto::Identity>,
    phone: FakePhone,
    seq: u64,
}

impl Harness {
    /// Everything the phone received since the last call, decrypted.
    fn received(&mut self) -> Vec<Value> {
        drain(&mut self.outgoing)
            .into_iter()
            .filter(|message| message["type"] == "frame")
            .map(|frame| self.phone.open(&self.identity.box_public_key(), &frame))
            .collect()
    }

    /// Messages sent to the relay itself, such as pushes.
    fn split(&mut self) -> (Vec<Value>, Vec<Value>) {
        let all = drain(&mut self.outgoing);
        let (frames, relay): (Vec<_>, Vec<_>) = all
            .into_iter()
            .partition(|message| message["type"] == "frame");
        let frames = frames
            .into_iter()
            .map(|frame| self.phone.open(&self.identity.box_public_key(), &frame))
            .collect();
        (frames, relay)
    }

    fn say(&mut self, message: Value, cx: &mut TestAppContext) {
        self.seq += 1;
        phone_says(
            &self.companion,
            &self.phone,
            &self.identity.box_public_key(),
            self.seq,
            message,
            cx,
        );
        cx.run_until_parked();
    }
}

fn of_type<'a>(messages: &'a [Value], kind: &str) -> Vec<&'a Value> {
    messages
        .iter()
        .filter(|message| message["type"] == kind)
        .collect()
}

/// A bridge over the threads so far, with one phone online.
fn connect_phone(
    companion: Entity<Companion>,
    outgoing: futures::channel::mpsc::UnboundedReceiver<String>,
    identity: Arc<crate::crypto::Identity>,
    cx: &mut TestAppContext,
) -> Harness {
    let threads = cx.update(|cx| CompanionThreads::global(cx).unwrap());
    let bridge = cx.new(|cx| Bridge::new(companion.clone(), threads, cx));
    let phone = FakePhone::new();
    add_paired(&companion, &phone, cx);
    let mut harness = Harness {
        bridge,
        companion,
        outgoing,
        identity,
        phone,
        seq: 0,
    };
    drain(&mut harness.outgoing);

    let device_id = harness.phone.device_id();
    harness.companion.update(cx, |companion, cx| {
        companion.handle_relay_message(
            json!({ "type": "presence", "device_id": device_id, "online": true }),
            cx,
        )
    });
    cx.run_until_parked();
    harness
}

/// Lathe reveals streamed agent text gradually, appending to the message
/// after the update that brought it, without an event. The phone must still
/// end up with all of it, and a resubscribe (Refresh) must repair a cache
/// that missed some.
/// A bridge with one online phone and one saved, live thread the phone
/// hasn't subscribed to yet. Returns the thread's key.
async fn streaming_thread(
    cx: &mut TestAppContext,
) -> (Harness, Rc<StubAgentConnection>, Entity<AcpThread>, String) {
    streaming_thread_with(StubAgentConnection::new(), cx).await
}

async fn streaming_thread_with(
    connection: StubAgentConnection,
    cx: &mut TestAppContext,
) -> (Harness, Rc<StubAgentConnection>, Entity<AcpThread>, String) {
    let (companion, outgoing, identity) = connected_companion(cx);
    cx.update(|cx| {
        crate::tests::enable_companion_for_test(cx);
        crate::init_threads(cx);
        ThreadMetadataStore::init_global(cx);
        release_channel::init_test(semver::Version::new(1, 2, 3), ReleaseChannel::Dev, cx);
    });
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;

    let connection = Rc::new(connection);
    let folders = PathList::new(&[Path::new(path!("/test"))]);
    let thread = cx
        .update(|cx| connection.clone().new_session(project, folders.clone(), cx))
        .await
        .unwrap();
    let session_id = thread.read_with(cx, |thread, _| thread.session_id().clone());
    let thread_id = ThreadId::new();
    // The store reloads from disk on startup, which would replace a thread
    // saved before the reload finishes.
    cx.update(|cx| ThreadMetadataStore::global(cx).read(cx).reload_task())
        .await;
    cx.update(|cx| {
        ThreadMetadataStore::global(cx).update(cx, |store, cx| {
            store.save(
                ThreadMetadata {
                    thread_id,
                    session_id: Some(session_id.clone()),
                    agent_id: project::AgentId("claude-acp".into()),
                    title: Some("Fix the relay".into()),
                    title_override: None,
                    updated_at: chrono::Utc::now(),
                    created_at: None,
                    interacted_at: None,
                    workspace_id: None,
                    worktree_paths: WorktreePaths::from_folder_paths(&folders),
                    remote_connection: None,
                    archived: false,
                },
                cx,
            )
        })
    });
    cx.run_until_parked();

    let harness = connect_phone(companion, outgoing, identity, cx);
    (harness, connection, thread, thread_id.to_key_string())
}

#[gpui::test]
async fn threads_leave_the_phone_while_ai_is_turned_off(cx: &mut TestAppContext) {
    let (mut harness, _connection, _thread, thread_id) = streaming_thread(cx).await;
    let listed = |harness: &mut Harness| {
        let messages = harness.received();
        of_type(&messages, "threads").last().map(|message| {
            message["list"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|thread| thread["thread_id"].as_str().unwrap_or_default().to_string())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(listed(&mut harness), Some(vec![thread_id.clone()]));

    let set_disable_ai = |disabled: bool, cx: &mut TestAppContext| {
        cx.update(|cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.project.disable_ai = Some(settings::SaturatingBool(disabled));
                });
            });
        });
        cx.executor().advance_clock(LIST_FLUSH_DELAY);
        cx.run_until_parked();
    };

    set_disable_ai(true, cx);
    assert_eq!(listed(&mut harness), Some(Vec::new()));

    set_disable_ai(false, cx);
    assert_eq!(listed(&mut harness), Some(vec![thread_id]));
}

#[gpui::test]
async fn text_revealed_without_an_event_reaches_the_phone(cx: &mut TestAppContext) {
    let (mut harness, connection, thread, thread_key) = streaming_thread(cx).await;
    harness.say(
        json!({ "type": "subscribe", "client_msg_id": "m1", "thread_id": thread_key }),
        cx,
    );
    drain(&mut harness.outgoing);

    // A message long enough that Lathe reveals it over several flushes.
    let full =
        "Hello, this reply is revealed a little at a time, the way Lathe streams agent text.";
    connection.set_next_prompt_updates(vec![acp_v1::SessionUpdate::AgentMessageChunk(
        acp_v1::ContentChunk::new(full.into()),
    )]);
    harness.say(json!({ "type": "send_message", "client_msg_id": "m2", "thread_id": thread_key, "text": "Hi" }), cx);
    let last_text = |messages: &[Value]| {
        messages
            .iter()
            .rev()
            .find_map(|message| match message["type"].as_str() {
                Some("thread_delta") => message["op"]["entry"]["markdown"]
                    .as_str()
                    .map(str::to_string),
                Some("thread_snapshot") => message["entries"]
                    .as_array()?
                    .iter()
                    .rev()
                    .find_map(|entry| entry["markdown"].as_str().map(str::to_string)),
                _ => None,
            })
    };
    // The rest of the reveal raises no event; the phone still gets all of it.
    for _ in 0..20 {
        cx.executor().advance_clock(ENTRY_FLUSH_DELAY);
        cx.run_until_parked();
    }
    let received = harness.received();
    assert_eq!(last_text(&received).as_deref(), Some(full));

    // Text that changes with no event and no reveal running isn't seen by a
    // flush; a resubscribe (the phone's Refresh) repairs it anyway.
    thread.update(cx, |thread, cx| {
        let markdown = thread
            .entries()
            .iter()
            .rev()
            .find_map(|entry| match entry {
                acp_thread::AgentThreadEntry::AssistantMessage(message) => {
                    message.chunks.last().and_then(|chunk| match chunk {
                        acp_thread::AssistantMessageChunk::Message { block, .. } => {
                            block.markdowns().last().cloned()
                        }
                        _ => None,
                    })
                }
                _ => None,
            })
            .expect("an agent message");
        markdown.update(cx, |markdown, cx| markdown.append(" Done.", cx));
    });
    cx.executor().advance_clock(ENTRY_FLUSH_DELAY * 4);
    cx.run_until_parked();
    harness.say(json!({ "type": "subscribe", "client_msg_id": "m3", "thread_id": thread_key, "since_seq": 0 }), cx);
    let received = harness.received();
    assert_eq!(last_text(&received), Some(format!("{full} Done.")));
}

/// A phone that accepts `thread_deltas` gets one message per flush, with
/// text added to a message as `append_text`, and the ops add up to the
/// whole reply with no gap in seq.
#[gpui::test]
async fn batched_deltas_append_streamed_text(cx: &mut TestAppContext) {
    let (mut harness, connection, thread, thread_key) = streaming_thread(cx).await;
    harness.say(
        json!({ "type": "subscribe", "client_msg_id": "m1", "thread_id": thread_key, "accepts": [FEATURE_THREAD_DELTAS] }),
        cx,
    );
    let received = harness.received();
    let snapshot = of_type(&received, "thread_snapshot")[0];
    let mut seq = snapshot["seq"].as_u64().unwrap();
    let mut entries = snapshot["entries"].as_array().unwrap().clone();
    // Applies the batches the way the app does; returns how many ops were appends.
    let mut apply = |received: &[Value]| {
        assert!(of_type(received, "thread_delta").is_empty());
        let mut appends = 0;
        for batch in of_type(received, "thread_deltas") {
            let ops = batch["ops"].as_array().unwrap();
            for op in ops {
                let index = op["index"].as_u64().unwrap_or_default() as usize;
                match op["kind"].as_str().unwrap() {
                    "new_entry" => entries.push(op["entry"].clone()),
                    "update_entry" => entries[index] = op["entry"].clone(),
                    "append_text" => {
                        appends += 1;
                        let text = format!(
                            "{}{}",
                            entries[index]["markdown"].as_str().unwrap(),
                            op["text"].as_str().unwrap()
                        );
                        entries[index]["markdown"] = json!(text);
                    }
                    _ => {}
                }
            }
            seq += ops.len() as u64;
            assert_eq!(batch["seq"].as_u64(), Some(seq));
        }
        let last = entries
            .iter()
            .rev()
            .find_map(|entry| entry["markdown"].as_str().map(str::to_string));
        (appends, last)
    };

    let full =
        "Hello, this reply is revealed a little at a time, the way Lathe streams agent text.";
    connection.set_next_prompt_updates(vec![acp_v1::SessionUpdate::AgentMessageChunk(
        acp_v1::ContentChunk::new(full.into()),
    )]);
    harness.say(json!({ "type": "send_message", "client_msg_id": "m2", "thread_id": thread_key, "text": "Hi" }), cx);
    for _ in 0..20 {
        cx.executor().advance_clock(ENTRY_FLUSH_DELAY);
        cx.run_until_parked();
    }
    assert_eq!(apply(&harness.received()).1.as_deref(), Some(full));

    // More text on the same message goes out as only the new part.
    let (session_id, index) = thread.update(cx, |thread, cx| {
        let index = thread.entries().len() - 1;
        let acp_thread::AgentThreadEntry::AssistantMessage(message) = &thread.entries()[index]
        else {
            panic!("an agent message");
        };
        let Some(acp_thread::AssistantMessageChunk::Message { block, .. }) = message.chunks.last()
        else {
            panic!("a message chunk");
        };
        let markdown = block.markdowns().last().cloned().unwrap();
        markdown.update(cx, |markdown, cx| markdown.append(" Done.", cx));
        (thread.session_id().clone(), index)
    });
    harness.bridge.update(cx, |bridge, cx| {
        bridge.mark_dirty(
            &session_id,
            |stream| {
                stream.dirty.insert(index);
            },
            cx,
        )
    });
    cx.executor().advance_clock(ENTRY_FLUSH_DELAY * 2);
    cx.run_until_parked();
    let received = harness.received();
    let (appends, last) = apply(&received);
    assert_eq!(appends, 1);
    assert_eq!(last, Some(format!("{full} Done.")));
    let append = &of_type(&received, "thread_deltas")[0]["ops"][0];
    assert_eq!(append["text"], json!(" Done."));
}

fn select(
    id: &str,
    category: Option<acp::SessionConfigOptionCategory>,
    values: &[&str],
) -> acp::SessionConfigOption {
    let options = values
        .iter()
        .map(|value| acp::SessionConfigSelectOption::new(value.to_string(), value.to_uppercase()))
        .collect::<Vec<_>>();
    let mut option = acp::SessionConfigOption::select(
        id.to_string(),
        id.to_uppercase(),
        values[0].to_string(),
        options,
    );
    option.category = category;
    option
}

#[test]
fn only_model_and_effort_reach_the_phone() {
    let options = convert_config_options(&[
        select(
            "model",
            Some(acp::SessionConfigOptionCategory::Model),
            &["opus", "sonnet"],
        ),
        select(
            "effort",
            Some(acp::SessionConfigOptionCategory::ThoughtLevel),
            &["low", "high"],
        ),
        // Some modes skip permission prompts, so they stay on the desk.
        select(
            "mode",
            Some(acp::SessionConfigOptionCategory::Mode),
            &["default", "bypassPermissions"],
        ),
        select("uncategorized", None, &["a"]),
    ]);
    assert_eq!(
        options
            .iter()
            .map(|option| option.config_id.as_str())
            .collect::<Vec<_>>(),
        ["model", "effort"]
    );
    assert_eq!(options[1].category, ConfigCategory::ThoughtLevel);
    assert_eq!(
        options[0].kind,
        ConfigKind::Select {
            current_value: "opus".into(),
            options: vec![
                ConfigChoice {
                    value: "opus".into(),
                    name: "OPUS".into(),
                    description: None,
                    group: None
                },
                ConfigChoice {
                    value: "sonnet".into(),
                    name: "SONNET".into(),
                    description: None,
                    group: None
                },
            ],
        }
    );
}

#[test]
fn only_offered_values_are_passed_on() {
    let options = convert_config_options(&[select(
        "effort",
        Some(acp::SessionConfigOptionCategory::ThoughtLevel),
        &["low", "high"],
    )]);
    let effort = &options[0];
    assert_eq!(
        config_value(effort, &json!("high")).ok(),
        Some(acp::SessionConfigOptionValue::id("high"))
    );
    assert!(config_value(effort, &json!("max")).is_err());
    assert!(config_value(effort, &json!(true)).is_err());
    assert!(config_value(effort, &json!(null)).is_err());
}

#[test]
fn pages_stay_within_one_frame() {
    let big = |index: usize| Entry::AssistantMessage {
        markdown: format!("{index}{}", "x".repeat(40_000)),
    };
    let entries = (0..120).map(big).collect::<Vec<_>>();
    let start = page_start(&entries, entries.len());
    let page = &entries[start..];
    let size: usize = page.iter().map(entries::entry_size).sum();
    assert!(
        size <= crate::companion::MAX_FRAME_PLAINTEXT_BYTES,
        "{size}"
    );
    assert!(page.len() >= 3 && page.len() < PAGE_SIZE, "{}", page.len());

    let small = (0..120)
        .map(|index| Entry::UserMessage {
            text: index.to_string(),
        })
        .collect::<Vec<_>>();
    assert_eq!(page_start(&small, small.len()), 120 - PAGE_SIZE);
    assert_eq!(page_start(&small, 10), 0);
    assert_eq!(page_start(&small, 0), 0);
}

#[test]
fn workspace_ids_are_stable_and_distinct() {
    let first = PathList::new(&[Path::new("/a")]);
    let second = PathList::new(&[Path::new("/b")]);
    assert_eq!(workspace_id(&first), workspace_id(&first.clone()));
    assert_ne!(workspace_id(&first), workspace_id(&second));
    assert_eq!(
        workspace_name(&PathList::new(&[
            Path::new("/code/lathe"),
            Path::new("/code/app")
        ])),
        "lathe, app"
    );
}
