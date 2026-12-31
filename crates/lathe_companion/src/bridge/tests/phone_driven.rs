use super::*;

#[gpui::test]
async fn follows_and_drives_a_thread_from_the_phone(cx: &mut TestAppContext) {
    let (companion, outgoing, identity) = connected_companion(cx);
    cx.update(|cx| {
        crate::tests::enable_companion_for_test(cx);
        crate::init_threads(cx);
        ThreadMetadataStore::init_global(cx);
        release_channel::init_test(semver::Version::new(1, 2, 3), ReleaseChannel::Dev, cx);
    });
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;

    let tool_call_id = acp::ToolCallId::new("1");
    let connection = Rc::new(StubAgentConnection::new().with_permission_requests(
        HashMap::from_iter([(
            tool_call_id.clone(),
            PermissionOptions::Flat(vec![
                acp::PermissionOption::new("once", "Allow", acp::PermissionOptionKind::AllowOnce),
                acp::PermissionOption::new(
                    "always",
                    "Always allow",
                    acp::PermissionOptionKind::AllowAlways,
                ),
            ]),
        )]),
    ));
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

    // Connecting gets the phone the full picture.
    let device_id = harness.phone.device_id();
    harness.companion.update(cx, |companion, cx| {
        companion.handle_relay_message(
            json!({ "type": "presence", "device_id": device_id, "online": true }),
            cx,
        )
    });
    cx.run_until_parked();
    let received = harness.received();
    assert_eq!(received[0]["type"], "hello");
    assert_eq!(received[0]["lathe_version"], "1.2.3");
    assert_eq!(
        received[0]["features"],
        json!([
            "pull_requests",
            "close_threads",
            "terminals",
            "muted_workspaces",
            "thread_deltas",
            "image_attachments"
        ])
    );
    let workspaces = of_type(&received, "workspaces");
    assert_eq!(workspaces[0]["list"][0]["name"], "test");
    let listed = &of_type(&received, "threads")[0]["list"][0];
    assert_eq!(listed["thread_id"], json!(thread_id.to_key_string()));
    assert_eq!(listed["title"], "Fix the relay");
    assert_eq!(listed["is_loaded"], true);
    assert_eq!(listed["status"], "idle");
    assert_eq!(
        listed["workspace_id"],
        workspaces[0]["list"][0]["workspace_id"]
    );

    let thread_key = thread_id.to_key_string();
    harness.say(
        json!({ "type": "subscribe", "client_msg_id": "m1", "thread_id": thread_key }),
        cx,
    );
    let received = harness.received();
    assert_eq!(
        of_type(&received, "thread_snapshot")[0],
        &json!({ "type": "thread_snapshot", "thread_id": thread_key, "seq": 0, "start_index": 0, "entries": [], "has_more_before": false, "accepts_images": true })
    );
    assert_eq!(
        of_type(&received, "ack")[0],
        &json!({ "type": "ack", "client_msg_id": "m1", "ok": true })
    );

    // Renaming sticks as a user title, reaches subscribers as a delta, and
    // shows in the next thread list.
    harness.say(json!({ "type": "rename_thread", "client_msg_id": "r1", "thread_id": thread_key, "title": "  Relay ping fix  " }), cx);
    cx.executor().advance_clock(LIST_FLUSH_DELAY * 2);
    cx.run_until_parked();
    let received = harness.received();
    assert_eq!(
        of_type(&received, "ack")[0],
        &json!({ "type": "ack", "client_msg_id": "r1", "ok": true })
    );
    assert_eq!(
        of_type(&received, "thread_delta")[0]["op"],
        json!({ "kind": "title", "title": "Relay ping fix" })
    );
    assert_eq!(
        of_type(&received, "threads").last().unwrap()["list"][0]["title"],
        "Relay ping fix"
    );
    cx.update(|cx| {
        let store = ThreadMetadataStore::global(cx);
        let metadata = store.read(cx).entry(thread_id).unwrap();
        assert_eq!(metadata.title_override.as_deref(), Some("Relay ping fix"));
    });
    harness.say(json!({ "type": "rename_thread", "client_msg_id": "r2", "thread_id": thread_key, "title": "x".repeat(201) }), cx);
    harness.say(json!({ "type": "rename_thread", "client_msg_id": "r3", "thread_id": "missing", "title": "Name" }), cx);
    let codes = harness
        .received()
        .iter()
        .filter(|message| message["type"] == "ack")
        .map(|ack| ack["error"]["code"].clone())
        .collect::<Vec<_>>();
    assert_eq!(codes, [json!("bad_message"), json!("thread_not_found")]);

    // The phone sends a message; the agent asks for permission.
    connection.set_next_prompt_updates(vec![acp_v1::SessionUpdate::ToolCall(
        acp_v1::ToolCall::new(acp_v1::ToolCallId::new("1"), "Edit relay.rs")
            .kind(acp_v1::ToolKind::Edit),
    )]);
    harness.say(json!({ "type": "send_message", "client_msg_id": "m2", "thread_id": thread_key, "text": "Fix it" }), cx);
    cx.executor().advance_clock(ENTRY_FLUSH_DELAY * 2);
    cx.run_until_parked();
    let (received, relay) = harness.split();
    assert_eq!(of_type(&received, "ack")[0]["ok"], true);
    let ops = of_type(&received, "thread_delta")
        .iter()
        .map(|delta| delta["op"].clone())
        .collect::<Vec<_>>();
    assert!(
        ops.contains(
            &json!({ "kind": "new_entry", "entry": { "kind": "user_message", "text": "Fix it" } })
        ),
        "{ops:#?}"
    );
    assert!(
        ops.iter()
            .any(|op| op["entry"]["kind"] == "tool_call"
                && op["entry"]["title"] == "Edit relay.rs"),
        "{ops:#?}"
    );
    assert!(
        ops.contains(&json!({ "kind": "status", "status": "waiting_authorization" })),
        "{ops:#?}"
    );
    let seqs = of_type(&received, "thread_delta")
        .iter()
        .map(|delta| delta["seq"].as_u64().unwrap())
        .collect::<Vec<_>>();
    // The rename above was seq 1, so these continue from 2 without gaps.
    assert_eq!(
        seqs,
        (2..2 + seqs.len() as u64).collect::<Vec<_>>(),
        "deltas must be contiguous"
    );
    let prompt = of_type(&received, "tool_authorization")[0].clone();
    assert_eq!(prompt["tool_title"], "Edit relay.rs");
    assert_eq!(prompt["options"].as_array().unwrap().len(), 2);
    // The phone is watching, so no push.
    assert!(of_type(&relay, "push").is_empty());

    // Standing rules stay on the desktop.
    let request_id = prompt["request_id"].clone();
    harness.say(json!({ "type": "authorize", "client_msg_id": "m3", "thread_id": thread_key, "request_id": request_id, "option_id": "always" }), cx);
    let received = harness.received();
    assert_eq!(of_type(&received, "ack")[0]["error"]["code"], "unsupported");

    harness.say(json!({ "type": "authorize", "client_msg_id": "m4", "thread_id": thread_key, "request_id": request_id, "option_id": "once" }), cx);
    cx.executor().advance_clock(ENTRY_FLUSH_DELAY * 2);
    cx.run_until_parked();
    let received = harness.received();
    assert_eq!(
        of_type(&received, "ack")[0],
        &json!({ "type": "ack", "client_msg_id": "m4", "ok": true })
    );
    assert_eq!(
        of_type(&received, "tool_authorization_resolved")[0]["request_id"],
        request_id
    );
    thread.read_with(cx, |thread, _| {
        assert_eq!(thread.pending_permission_requests().count(), 0)
    });

    // A replayed message is ignored rather than acted on twice.
    harness.seq += 1;
    phone_says(
        &harness.companion,
        &harness.phone,
        &harness.identity.box_public_key(),
        harness.seq,
        json!({ "type": "authorize", "client_msg_id": "m4", "thread_id": thread_key, "request_id": request_id, "option_id": "once" }),
        cx,
    );
    cx.run_until_parked();
    assert!(harness.received().is_empty());

    // Once nobody is watching, the next stop is pushed.
    harness.say(
        json!({ "type": "unsubscribe", "client_msg_id": "m5", "thread_id": thread_key }),
        cx,
    );
    harness.received();
    harness.bridge.update(cx, |bridge, cx| {
        bridge.status_changed(&session_id, ThreadStatus::Running, cx);
        bridge.status_changed(&session_id, ThreadStatus::Idle, cx);
    });
    let (_, relay) = harness.split();
    assert_eq!(
        of_type(&relay, "push"),
        [
            &json!({ "type": "push", "kind": "finished", "thread_id": thread_key, "title": "Relay ping fix" })
        ]
    );

    // Once the phone mutes the thread's workspace, its stops aren't pushed.
    let workspace = harness.bridge.read_with(cx, |bridge, cx| {
        workspace_id(
            bridge
                .thread_metadata(&thread_key, cx)
                .unwrap()
                .folder_paths(),
        )
    });
    harness.say(json!({ "type": "set_muted_workspaces", "client_msg_id": "w1", "workspace_ids": [workspace] }), cx);
    assert_eq!(of_type(&harness.received(), "ack")[0]["ok"], true);
    harness.bridge.update(cx, |bridge, cx| {
        bridge.status_changed(&session_id, ThreadStatus::Running, cx);
        bridge.status_changed(&session_id, ThreadStatus::Idle, cx);
    });
    let (_, relay) = harness.split();
    assert!(of_type(&relay, "push").is_empty());
    harness.say(
        json!({ "type": "set_muted_workspaces", "client_msg_id": "w2", "workspace_ids": [] }),
        cx,
    );
    harness.received();

    // Closing archives the thread, as Lathe's archive does, and it leaves the
    // phone's list. Closing it again, or one that doesn't exist, is fine.
    harness.say(
        json!({ "type": "close_threads", "client_msg_id": "c1", "thread_ids": [thread_key, "missing"] }),
        cx,
    );
    cx.executor().advance_clock(LIST_FLUSH_DELAY * 2);
    cx.run_until_parked();
    let received = harness.received();
    assert_eq!(
        of_type(&received, "ack")[0],
        &json!({ "type": "ack", "client_msg_id": "c1", "ok": true })
    );
    assert_eq!(
        of_type(&received, "threads").last().unwrap()["list"],
        json!([])
    );
    cx.update(|cx| {
        let store = ThreadMetadataStore::global(cx);
        assert!(store.read(cx).entry(thread_id).unwrap().archived);
    });
    harness.say(
        json!({ "type": "close_threads", "client_msg_id": "c2", "thread_ids": [thread_key] }),
        cx,
    );
    harness.say(
        json!({ "type": "close_threads", "client_msg_id": "c3", "thread_ids": [] }),
        cx,
    );
    let codes = harness
        .received()
        .iter()
        .filter(|message| message["type"] == "ack")
        .map(|ack| {
            (
                ack["client_msg_id"].clone(),
                ack["ok"].clone(),
                ack["error"]["code"].clone(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        codes,
        [
            (json!("c2"), json!(true), Value::Null),
            (json!("c3"), json!(false), json!("bad_message"))
        ]
    );
}

#[gpui::test]
async fn answers_unknown_requests_with_errors(cx: &mut TestAppContext) {
    let (companion, outgoing, identity) = connected_companion(cx);
    cx.update(|cx| {
        crate::init_threads(cx);
        ThreadMetadataStore::init_global(cx);
    });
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

    harness.say(
        json!({ "type": "subscribe", "client_msg_id": "m1", "thread_id": "missing" }),
        cx,
    );
    harness.say(json!({ "type": "new_thread", "client_msg_id": "m2", "workspace_id": "w", "agent_id": "a", "text": "hi" }), cx);
    harness.say(json!({ "type": "new_thread", "client_msg_id": "m4", "workspace_id": "w", "agent_id": "a", "text": "   " }), cx);
    harness.say(
        json!({ "type": "launch_missiles", "client_msg_id": "m3" }),
        cx,
    );
    harness.say(json!({ "type": "list_pull_requests", "client_msg_id": "p1", "workspace_id": "w", "filter": "open", "reviewing": false }), cx);
    harness.say(json!({ "type": "get_pull_request_diff", "client_msg_id": "p2", "workspace_id": "w", "repo_id": "r", "number": 1 }), cx);
    harness.say(
        json!({ "type": "reply_review_comment", "client_msg_id": "p3", "workspace_id": "w", "repo_id": "r", "number": 1, "comment_id": "x", "body": "hi" }),
        cx,
    );
    harness.say(json!({ "type": "submit_review", "client_msg_id": "p4", "workspace_id": "w", "repo_id": "r", "number": 1, "verdict": "merge" }), cx);
    harness.say(
        json!({ "type": "create_review_comment", "client_msg_id": "p5", "workspace_id": "w", "repo_id": "r", "number": 1, "path": "src/a.rs", "line": 3, "side": "new", "body": "Why?" }),
        cx,
    );
    harness.say(
        json!({ "type": "create_review_comment", "client_msg_id": "p6", "workspace_id": "w", "repo_id": "r", "number": 1, "path": "src/a.rs", "line": 3, "side": "new", "body": "  " }),
        cx,
    );
    harness.say(
        json!({ "type": "create_review_comment", "client_msg_id": "p7", "workspace_id": "w", "repo_id": "r", "number": 1, "path": "src/a.rs", "line": 3, "side": "middle", "body": "Why?" }),
        cx,
    );
    let codes = harness
        .received()
        .iter()
        .map(|ack| (ack["client_msg_id"].clone(), ack["error"]["code"].clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        codes,
        [
            (json!("m1"), json!("thread_not_found")),
            (json!("m2"), json!("workspace_not_open")),
            (json!("m4"), json!("bad_message")),
            (json!("m3"), json!("bad_message")),
            (json!("p1"), json!("workspace_not_open")),
            (json!("p2"), json!("workspace_not_open")),
            (json!("p3"), json!("bad_message")),
            (json!("p4"), json!("bad_message")),
            (json!("p5"), json!("workspace_not_open")),
            (json!("p6"), json!("bad_message")),
            (json!("p7"), json!("bad_message")),
        ]
    );
}

#[gpui::test]
async fn acks_a_new_thread_once_it_has_a_session(cx: &mut TestAppContext) {
    let (companion, outgoing, identity) = connected_companion(cx);
    cx.update(|cx| {
        crate::init_threads(cx);
        ThreadMetadataStore::init_global(cx);
    });
    cx.update(|cx| ThreadMetadataStore::global(cx).read(cx).reload_task())
        .await;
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

    // What `new_thread` leaves behind after asking the panel for a thread.
    let thread_id = ThreadId::new();
    let device_id = harness.phone.device_id();
    harness.bridge.update(cx, |bridge, _| {
        bridge.pending_new_threads.insert(
            thread_id,
            PendingNewThread {
                device_id,
                client_msg_id: "n1".into(),
                held: None,
                _held_observation: None,
                _timeout: Task::ready(()),
            },
        );
    });
    let save = |session_id: Option<acp::SessionId>, cx: &mut TestAppContext| {
        cx.update(|cx| {
            ThreadMetadataStore::global(cx).update(cx, |store, cx| {
                store.save(
                    ThreadMetadata {
                        thread_id,
                        session_id,
                        agent_id: project::AgentId("claude-acp".into()),
                        title: None,
                        title_override: None,
                        updated_at: chrono::Utc::now(),
                        created_at: None,
                        interacted_at: None,
                        workspace_id: None,
                        worktree_paths: WorktreePaths::from_folder_paths(&PathList::new(&[
                            Path::new(path!("/test")),
                        ])),
                        remote_connection: None,
                        archived: false,
                    },
                    cx,
                )
            })
        });
        cx.run_until_parked();
    };

    // A draft without a session can't be subscribed to yet.
    save(None, cx);
    assert!(
        harness
            .received()
            .iter()
            .all(|message| message["type"] != "ack")
    );

    save(Some(acp::SessionId::new("s1")), cx);
    let received = harness.received();
    let ack = received
        .iter()
        .find(|message| message["type"] == "ack")
        .unwrap();
    assert_eq!(
        ack,
        &json!({ "type": "ack", "client_msg_id": "n1", "ok": true, "thread_id": thread_id.to_key_string() })
    );
    harness.bridge.read_with(cx, |bridge, _| {
        assert!(bridge.pending_new_threads.is_empty())
    });
}
