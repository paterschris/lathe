use super::pairing::pairing_web_link;
use super::*;
use crypto_box::{
    SalsaBox, SecretKey,
    aead::{Aead as _, OsRng},
};
use ed25519_dalek::SigningKey;
use futures::channel::mpsc;
use gpui::TestAppContext;

pub(crate) struct FakePhone {
    pub signing: SigningKey,
    pub box_secret: SecretKey,
    device_id: String,
}

impl FakePhone {
    pub fn new() -> Self {
        let mut id = [0u8; 6];
        crypto::fill_random(&mut id);
        Self {
            signing: SigningKey::generate(&mut OsRng),
            box_secret: SecretKey::generate(&mut OsRng),
            // Shaped like the app's ids: 12 alphanumerics, not tied to a key.
            device_id: id.iter().map(|byte| format!("{byte:02x}")).collect(),
        }
    }

    pub fn device_id(&self) -> String {
        self.device_id.clone()
    }

    /// `token` is the base64url value from the QR link. The app re-encodes
    /// it as standard base64 before sealing.
    fn sealed_request(&self, desktop: &PublicKey, token: &str) -> String {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let token = STANDARD.encode(crypto::decode_either(token).unwrap());
        let request = json!({
            "type": "pair_request",
            "token": token,
            "device_id": self.device_id(),
            "device_name": "Test phone",
            "device_box_pk": STANDARD.encode(self.box_secret.public_key().as_bytes()),
            "device_sign_pk": STANDARD.encode(self.signing.verifying_key().as_bytes()),
        });
        STANDARD.encode(
            desktop
                .seal(&mut OsRng, request.to_string().as_bytes())
                .unwrap(),
        )
    }

    pub fn open(&self, desktop: &PublicKey, frame: &Value) -> Value {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let nonce: [u8; 24] = STANDARD
            .decode(frame["nonce"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let ciphertext = STANDARD
            .decode(frame["ciphertext"].as_str().unwrap())
            .unwrap();
        let plaintext = SalsaBox::new(desktop, &self.box_secret)
            .decrypt(&nonce.into(), ciphertext.as_slice())
            .unwrap();
        serde_json::from_slice(&plaintext).unwrap()
    }
}

pub(crate) fn connected_companion(
    cx: &mut TestAppContext,
) -> (
    Entity<Companion>,
    mpsc::UnboundedReceiver<String>,
    Arc<Identity>,
) {
    cx.update(|cx| {
        let settings_store = settings::SettingsStore::test(cx);
        cx.set_global(settings_store);
        cx.set_global(db::AppDatabase::test_new());
    });
    let identity = Arc::new(Identity::generate());
    let (connection, outgoing) = RelayConnection::for_test();
    let (_events_tx, events) = mpsc::unbounded();
    let companion = cx.new(|cx| {
        let mut companion = Companion::new(ReleaseChannel::Dev, Vec::new());
        companion.identity = Some(identity.clone());
        companion.attach(connection, events, cx);
        companion.handle_relay_event(RelayEvent::Connected, cx);
        companion
    });
    (companion, outgoing, identity)
}

pub(crate) fn add_paired(
    companion: &Entity<Companion>,
    phone: &FakePhone,
    cx: &mut TestAppContext,
) {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    companion.update(cx, |companion, _| {
        companion.devices.push(PairedDevice {
            device_id: phone.device_id(),
            name: "Test phone".into(),
            sign_public_key: STANDARD.encode(phone.signing.verifying_key().as_bytes()),
            box_public_key: STANDARD.encode(phone.box_secret.public_key().as_bytes()),
            paired_at: 0,
            muted_workspaces: Vec::new(),
        });
    });
}

/// Delivers a message from the phone the way the relay would.
pub(crate) fn phone_says(
    companion: &Entity<Companion>,
    phone: &FakePhone,
    desktop: &PublicKey,
    seq: u64,
    message: Value,
    cx: &mut TestAppContext,
) {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use crypto_box::aead::AeadCore as _;
    let nonce = SalsaBox::generate_nonce(&mut OsRng);
    let ciphertext = SalsaBox::new(desktop, &phone.box_secret)
        .encrypt(&nonce, message.to_string().as_bytes())
        .unwrap();
    companion.update(cx, |companion, cx| {
        companion.handle_relay_message(
            json!({
                "type": "frame",
                "device_id": phone.device_id(),
                "seq": seq,
                "nonce": STANDARD.encode(nonce),
                "ciphertext": STANDARD.encode(ciphertext),
            }),
            cx,
        )
    });
}

pub(crate) fn drain(outgoing: &mut mpsc::UnboundedReceiver<String>) -> Vec<Value> {
    let mut messages = Vec::new();
    while let Ok(message) = outgoing.try_recv() {
        messages.push(serde_json::from_str(&message).unwrap());
    }
    messages
}

fn query_param(payload: &str, key: &str) -> String {
    let query = payload.split_once('?').unwrap().1;
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(name, _)| name == key)
        .unwrap()
        .1
        .into_owned()
}

#[gpui::test]
async fn pairs_a_phone_end_to_end(cx: &mut TestAppContext) {
    let (companion, mut outgoing, identity) = connected_companion(cx);
    assert_eq!(drain(&mut outgoing), [json!({ "type": "list_devices" })]);

    companion
        .update(cx, |companion, cx| companion.start_pairing(cx))
        .unwrap();
    assert_eq!(
        drain(&mut outgoing),
        [json!({ "type": "pairing_open", "ttl_seconds": 300 })]
    );
    let payload = companion.read_with(cx, |companion, _| match companion.pairing() {
        Some(PairingState::WaitingForScan { qr_payload, .. }) => qr_payload.clone(),
        other => panic!("unexpected pairing state {other:?}"),
    });
    assert!(payload.starts_with("lathe-companion://pair?v=1&"));
    assert_eq!(query_param(&payload, "desktop_id"), identity.desktop_id());

    // The phone only knows what the QR code told it.
    let desktop_box =
        PublicKey::from_bytes(crypto::decode_key(&query_param(&payload, "desktop_pk")).unwrap());
    let phone = FakePhone::new();
    let sealed = phone.sealed_request(&desktop_box, &query_param(&payload, "token"));
    companion.update(cx, |companion, cx| {
        companion.handle_relay_message(
            json!({ "type": "sealed", "device_id": phone.device_id(), "ciphertext": sealed }),
            cx,
        )
    });
    companion.read_with(cx, |companion, _| match companion.pairing() {
        Some(PairingState::AwaitingApproval(request)) => {
            assert_eq!(request.device_name, "Test phone");
            assert_eq!(request.device_id, phone.device_id());
        }
        other => panic!("unexpected pairing state {other:?}"),
    });

    companion
        .update(cx, |companion, cx| companion.respond_to_pairing(true, cx))
        .unwrap();
    let sent = drain(&mut outgoing);
    assert_eq!(sent[0]["type"], "authorize_device");
    assert_eq!(sent[0]["device_id"], json!(phone.device_id()));
    assert_eq!(sent[1]["device_id"], json!(phone.device_id()));
    assert!(sent[1]["seq"].as_u64().unwrap() >= 1);
    assert_eq!(
        phone.open(&identity.box_public_key(), &sent[1]),
        json!({
            "type": "pair_accepted",
            "desktop_name": desktop_name(ReleaseChannel::Dev),
            "channel": "dev",
        })
    );
    assert_eq!(sent[2], json!({ "type": "pairing_close" }));
    companion.read_with(cx, |companion, _| {
        assert_eq!(companion.devices().len(), 1);
    });
}

#[test]
fn web_links_carry_the_pairing_in_the_fragment() {
    let payload = "lathe-companion://pair?v=1&relay=wss%3A%2F%2Fcompanion.lathe-ide.com&desktop_id=abc&token=t0k&name=Lathe%20Beta";
    assert_eq!(
        pairing_web_link("wss://companion.lathe-ide.com", payload).as_deref(),
        Some(
            "https://companion.lathe-ide.com/pair#v=1&relay=wss%3A%2F%2Fcompanion.lathe-ide.com&desktop_id=abc&token=t0k&name=Lathe%20Beta"
        )
    );
    // A local relay keeps its port and plain http.
    assert_eq!(
        pairing_web_link("ws://localhost:8799/v1/connect?x=1", payload).as_deref(),
        Some(
            "http://localhost:8799/pair#v=1&relay=wss%3A%2F%2Fcompanion.lathe-ide.com&desktop_id=abc&token=t0k&name=Lathe%20Beta"
        )
    );
    assert_eq!(pairing_web_link("https://not-a-relay", payload), None);
    assert_eq!(
        pairing_web_link("wss://companion.lathe-ide.com", "no query"),
        None
    );
}

#[gpui::test]
async fn a_new_code_replaces_the_old_one(cx: &mut TestAppContext) {
    let (companion, mut outgoing, identity) = connected_companion(cx);
    let payload = |companion: &Entity<Companion>, cx: &mut TestAppContext| {
        companion.read_with(cx, |companion, _| match companion.pairing() {
            Some(PairingState::WaitingForScan { qr_payload, .. }) => qr_payload.clone(),
            other => panic!("unexpected pairing state {other:?}"),
        })
    };
    companion
        .update(cx, |companion, cx| companion.start_pairing(cx))
        .unwrap();
    let first = payload(&companion, cx);
    companion
        .update(cx, |companion, cx| companion.start_pairing(cx))
        .unwrap();
    let second = payload(&companion, cx);
    assert_ne!(query_param(&first, "token"), query_param(&second, "token"));
    // Each code reopens pairing on the relay for its full window.
    let opened = drain(&mut outgoing)
        .into_iter()
        .filter(|message| message["type"] == "pairing_open")
        .count();
    assert_eq!(opened, 2);

    // A phone that scanned the old code is turned away.
    let phone = FakePhone::new();
    let sealed = phone.sealed_request(&identity.box_public_key(), &query_param(&first, "token"));
    companion.update(cx, |companion, cx| {
        companion.handle_relay_message(
            json!({ "type": "sealed", "device_id": phone.device_id(), "ciphertext": sealed }),
            cx,
        )
    });
    assert_eq!(payload(&companion, cx), second);
}

#[gpui::test]
async fn ignores_pairing_requests_with_the_wrong_token(cx: &mut TestAppContext) {
    let (companion, mut outgoing, identity) = connected_companion(cx);
    companion
        .update(cx, |companion, cx| companion.start_pairing(cx))
        .unwrap();
    drain(&mut outgoing);
    let phone = FakePhone::new();
    let sealed = phone.sealed_request(&identity.box_public_key(), "Z3Vlc3NlZA");
    companion.update(cx, |companion, cx| {
        companion.handle_relay_message(
            json!({ "type": "sealed", "device_id": phone.device_id(), "ciphertext": sealed }),
            cx,
        )
    });
    companion.read_with(cx, |companion, _| {
        assert!(matches!(
            companion.pairing(),
            Some(PairingState::WaitingForScan { .. })
        ));
    });
}

#[gpui::test]
async fn decrypts_frames_from_paired_phones_only(cx: &mut TestAppContext) {
    let (companion, mut outgoing, identity) = connected_companion(cx);
    let phone = FakePhone::new();
    add_paired(&companion, &phone, cx);
    let received = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _subscription = cx.update(|cx| {
        let received = received.clone();
        cx.subscribe(&companion, move |_, event: &CompanionEvent, _| {
            if let CompanionEvent::PhoneMessage { message, .. } = event {
                received.lock().unwrap().push(message.clone());
            }
        })
    });

    let encrypt = |message: &Value| {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let nonce = SalsaBox::generate_nonce(&mut OsRng);
        let ciphertext = SalsaBox::new(&identity.box_public_key(), &phone.box_secret)
            .encrypt(&nonce, message.to_string().as_bytes())
            .unwrap();
        (STANDARD.encode(nonce), STANDARD.encode(ciphertext))
    };
    use crypto_box::aead::AeadCore as _;
    let (nonce, ciphertext) = encrypt(&json!({ "type": "cancel", "thread_id": "t1" }));
    let frame = |device_id: &str, seq: u64| json!({ "type": "frame", "device_id": device_id, "seq": seq, "nonce": nonce, "ciphertext": ciphertext });
    companion.update(cx, |companion, cx| {
        companion.handle_relay_message(frame(&phone.device_id(), 1), cx);
        companion.handle_relay_message(frame("someone-else", 1), cx);
        // A relay replaying an old frame doesn't get it delivered twice.
        companion.handle_relay_message(frame(&phone.device_id(), 1), cx);
    });
    assert_eq!(
        *received.lock().unwrap(),
        [json!({ "type": "cancel", "thread_id": "t1" })]
    );

    // After the phone reconnects its counter starts over.
    companion.update(cx, |companion, cx| {
        companion.handle_relay_message(
            json!({ "type": "presence", "device_id": phone.device_id(), "online": true }),
            cx,
        );
        companion.handle_relay_message(frame(&phone.device_id(), 1), cx);
    });
    assert_eq!(received.lock().unwrap().len(), 2);

    companion
        .update(cx, |companion, _| {
            companion.send_to_device(&phone.device_id(), &json!({ "type": "hello" }))
        })
        .unwrap();
    let sent = drain(&mut outgoing);
    let frame = sent.last().unwrap();
    assert_eq!(frame["device_id"], json!(phone.device_id()));
    assert_eq!(
        phone.open(&identity.box_public_key(), frame),
        json!({ "type": "hello" })
    );
}

#[gpui::test]
async fn refuses_frames_too_large_for_the_relay(cx: &mut TestAppContext) {
    let (companion, mut outgoing, _) = connected_companion(cx);
    let phone = FakePhone::new();
    add_paired(&companion, &phone, cx);
    drain(&mut outgoing);
    let result = companion.update(cx, |companion, _| {
        companion.send_to_device(
            &phone.device_id(),
            &json!({ "type": "thread_snapshot", "padding": "x".repeat(MAX_FRAME_PLAINTEXT_BYTES) }),
        )
    });
    assert!(result.is_err());
    assert!(drain(&mut outgoing).is_empty());
}

#[test]
fn push_titles_are_trimmed_and_capped() {
    let push = || json!({ "type": "push", "kind": "finished", "thread_id": "t1" });
    assert_eq!(with_title(push(), None), push());
    assert_eq!(with_title(push(), Some("   ")), push());
    assert_eq!(
        with_title(push(), Some(" Fix login ")),
        json!({ "type": "push", "kind": "finished", "thread_id": "t1", "title": "Fix login" })
    );
    let long = "é".repeat(MAX_PUSH_TITLE_CHARS + 5);
    let capped = with_title(push(), Some(&long))["title"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(capped.chars().count(), MAX_PUSH_TITLE_CHARS);
    assert!(capped.ends_with('\u{2026}'));
}

#[gpui::test]
async fn leaves_phones_that_muted_a_workspace_out_of_its_pushes(cx: &mut TestAppContext) {
    let (companion, mut outgoing, _) = connected_companion(cx);
    let quiet = FakePhone::new();
    let loud = FakePhone::new();
    add_paired(&companion, &quiet, cx);
    add_paired(&companion, &loud, cx);
    drain(&mut outgoing);

    // Nobody muted it: one push for every phone.
    companion.read_with(cx, |companion, _| {
        companion.push("finished", "t1", None, Some("ws"))
    });
    assert_eq!(
        drain(&mut outgoing),
        [json!({ "type": "push", "kind": "finished", "thread_id": "t1" })]
    );

    // One phone muted it: the push is addressed to the other only.
    companion.update(cx, |companion, cx| {
        companion.set_muted_workspaces(&quiet.device_id(), vec!["ws".into()], cx)
    });
    companion.read_with(cx, |companion, _| {
        companion.push("finished", "t1", None, Some("ws"));
        companion.push_terminal("term", None, Some("ws"));
        companion.push("finished", "t2", None, Some("other"));
    });
    assert_eq!(
        drain(&mut outgoing),
        [
            json!({ "type": "push", "kind": "finished", "thread_id": "t1", "device_id": loud.device_id() }),
            json!({ "type": "push", "kind": "terminal_input", "terminal_id": "term", "device_id": loud.device_id() }),
            json!({ "type": "push", "kind": "finished", "thread_id": "t2" }),
        ]
    );

    // Both muted it: nothing goes out.
    companion.update(cx, |companion, cx| {
        companion.set_muted_workspaces(&loud.device_id(), vec!["ws".into()], cx)
    });
    companion.read_with(cx, |companion, _| {
        companion.push("finished", "t1", None, Some("ws"))
    });
    assert!(drain(&mut outgoing).is_empty());
}

#[gpui::test]
async fn reconciles_devices_with_the_relay(cx: &mut TestAppContext) {
    let (companion, mut outgoing, _) = connected_companion(cx);
    let phone = FakePhone::new();
    companion.update(cx, |companion, cx| {
        companion.devices.push(PairedDevice {
            device_id: phone.device_id(),
            name: "Kept".into(),
            sign_public_key: "c2lnbg==".into(),
            box_public_key: "Ym94".into(),
            paired_at: 0,
            muted_workspaces: Vec::new(),
        });
        companion.handle_relay_message(
            json!({ "type": "devices", "list": [
                { "device_id": "stranger", "name": "Unknown", "online": true, "has_push": false }
            ]}),
            cx,
        );
    });
    let sent = drain(&mut outgoing);
    assert!(sent.contains(&json!({ "type": "revoke_device", "device_id": "stranger" })));
    assert!(
        sent.iter()
            .any(|message| message["type"] == "authorize_device"
                && message["device_id"] == json!(phone.device_id()))
    );
}
