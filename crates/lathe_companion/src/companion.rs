//! Connection to the relay, paired phones, and the pairing handshake.

use crate::{
    CompanionSettings,
    connection::{RelayConnection, RelayEvent},
    crypto::{self, Identity},
};
use anyhow::{Context as _, Result, anyhow};
use collections::{HashMap, HashSet};
use crypto_box::PublicKey;
use db::kvp::KeyValueStore;
use futures::{StreamExt as _, channel::mpsc::UnboundedReceiver};
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, EventEmitter, Global, Task};
use release_channel::ReleaseChannel;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use settings::Settings as _;
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use util::ResultExt as _;

mod pairing;
mod persistence;

use pairing::authorize_message;
pub(crate) use persistence::desktop_name;
use persistence::{
    COMPUTER_NAME, load_devices, load_or_create_identity, prefetch_computer_name, save_devices,
};

const PAIRING_WINDOW: Duration = Duration::from_secs(300);
/// The relay rejects messages over 256 KiB, and encryption plus base64 grows a
/// message by about a third, so plaintext has to stay well under that.
pub const MAX_FRAME_PLAINTEXT_BYTES: usize = 160 * 1024;
const DEVICES_NAMESPACE: &str = "lathe_companion_devices";

#[derive(Clone, Debug, PartialEq)]
pub enum ConnectionStatus {
    Off,
    Connecting,
    Connected,
    Reconnecting { error: Option<String> },
    Stopped { reason: String },
    Failed { error: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PairedDevice {
    pub device_id: String,
    pub name: String,
    /// Base64 Ed25519 key the relay checks the phone's sign-in against. Kept
    /// locally so a relay that lost its storage can be re-taught.
    pub sign_public_key: String,
    /// Base64 X25519 key frames to this phone are encrypted to.
    pub box_public_key: String,
    /// Seconds since the Unix epoch.
    pub paired_at: u64,
    /// Workspaces this phone gets no pushes for, as it last sent with
    /// `set_muted_workspaces`. Kept with the device because pushes go out
    /// while the phone is offline, after Lathe may have restarted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub muted_workspaces: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PairingRequest {
    pub device_id: String,
    pub device_name: String,
    sign_public_key: String,
    box_public_key: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PairingState {
    WaitingForScan {
        qr_payload: String,
        /// The same pairing as an https link, for sharing to a phone: Android's
        /// Messages and Chrome don't open `lathe-companion://` links.
        web_link: Option<String>,
        expires_at: SystemTime,
    },
    AwaitingApproval(PairingRequest),
    Paired {
        device_name: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum CompanionEvent {
    Changed,
    DeviceOnline(String),
    DeviceOffline(String),
    DeviceRemoved(String),
    /// An authenticated, decrypted message from a paired phone.
    PhoneMessage {
        device_id: String,
        message: Value,
    },
}

#[derive(Deserialize)]
struct SealedPairRequest {
    #[serde(rename = "type")]
    kind: String,
    token: String,
    device_id: String,
    device_name: String,
    device_box_pk: String,
    device_sign_pk: String,
}

pub struct Companion {
    identity: Option<Arc<Identity>>,
    connection: Option<RelayConnection>,
    status: ConnectionStatus,
    devices: Vec<PairedDevice>,
    online: HashSet<String>,
    pairing: Option<PairingState>,
    pairing_token: Option<Vec<u8>>,
    last_sent_seq: u64,
    last_received_seq: HashMap<String, u64>,
    channel: ReleaseChannel,
    _settings_subscription: Option<gpui::Subscription>,
    _start: Option<Task<()>>,
    _events: Option<Task<()>>,
}

struct GlobalCompanion(Entity<Companion>);

impl Global for GlobalCompanion {}

impl EventEmitter<CompanionEvent> for Companion {}

pub(crate) fn init(cx: &mut App) {
    let channel = ReleaseChannel::try_global(cx).unwrap_or(ReleaseChannel::Dev);
    let companion = cx.new(|cx| {
        let mut companion = Companion::new(channel, load_devices(channel, cx));
        let mut enabled = CompanionSettings::get_global(cx).enabled;
        let mut relay_url = CompanionSettings::get_global(cx).relay_url.clone();
        companion._settings_subscription = Some(cx.observe_global::<settings::SettingsStore>(
            move |this: &mut Companion, cx| {
                let settings = CompanionSettings::get_global(cx);
                if settings.enabled != enabled || settings.relay_url != relay_url {
                    enabled = settings.enabled;
                    relay_url = settings.relay_url.clone();
                    this.restart(cx);
                }
            },
        ));
        companion.restart(cx);
        companion
    });
    cx.set_global(GlobalCompanion(companion));
}

impl Companion {
    fn new(channel: ReleaseChannel, devices: Vec<PairedDevice>) -> Self {
        Self {
            identity: None,
            connection: None,
            status: ConnectionStatus::Off,
            devices,
            online: HashSet::default(),
            pairing: None,
            pairing_token: None,
            last_sent_seq: 0,
            last_received_seq: HashMap::default(),
            channel,
            _settings_subscription: None,
            _start: None,
            _events: None,
        }
    }

    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalCompanion>()
            .map(|global| global.0.clone())
    }

    pub fn status(&self) -> &ConnectionStatus {
        &self.status
    }

    pub fn devices(&self) -> &[PairedDevice] {
        &self.devices
    }

    pub fn is_online(&self, device_id: &str) -> bool {
        self.online.contains(device_id)
    }

    pub fn pairing(&self) -> Option<&PairingState> {
        self.pairing.as_ref()
    }

    pub fn online_devices(&self) -> impl Iterator<Item = &String> {
        self.online.iter()
    }

    /// Asks the relay to notify phones that registered for `kind`. The relay
    /// sends fixed text under the thread's `title`, so the title is the only
    /// thing about the thread that leaves this machine, never its messages.
    /// Phones that muted `workspace_id` are left out.
    pub fn push(
        &self,
        kind: &str,
        thread_id: &str,
        title: Option<&str>,
        workspace_id: Option<&str>,
    ) {
        let push = json!({ "type": "push", "kind": kind, "thread_id": thread_id });
        self.push_to_unmuted(with_title(push, title), workspace_id);
    }

    /// Asks the relay to tell phones a terminal is waiting for input. The
    /// relay sends fixed text under the terminal's `title`, so nothing else
    /// about the terminal leaves this machine but its random id. Phones that
    /// muted `workspace_id` are left out.
    pub fn push_terminal(
        &self,
        terminal_id: &str,
        title: Option<&str>,
        workspace_id: Option<&str>,
    ) {
        let push = json!({ "type": "push", "kind": "terminal_input", "terminal_id": terminal_id });
        self.push_to_unmuted(with_title(push, title), workspace_id);
    }

    /// One push for every phone when none muted the workspace (the relay
    /// keeps its per-hour count low); otherwise one per phone that didn't,
    /// addressed with `device_id`. The workspace never reaches the relay.
    fn push_to_unmuted(&self, push: Value, workspace_id: Option<&str>) {
        let (muted, listening): (Vec<_>, Vec<_>) = self.devices.iter().partition(|device| {
            workspace_id.is_some_and(|id| device.muted_workspaces.iter().any(|muted| muted == id))
        });
        if listening.is_empty() {
            return;
        }
        if muted.is_empty() {
            self.send(push);
            return;
        }
        for device in listening {
            let mut addressed = push.clone();
            addressed["device_id"] = json!(device.device_id);
            self.send(addressed);
        }
    }

    /// Records the workspaces a phone wants no pushes for.
    pub fn set_muted_workspaces(
        &mut self,
        device_id: &str,
        workspace_ids: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(device) = self
            .devices
            .iter_mut()
            .find(|device| device.device_id == device_id)
        else {
            return;
        };
        if device.muted_workspaces == workspace_ids {
            return;
        }
        device.muted_workspaces = workspace_ids;
        save_devices(self.channel, &self.devices, cx);
    }

    fn set_all_offline(&mut self, cx: &mut Context<Self>) {
        for device_id in self.online.drain().collect::<Vec<_>>() {
            cx.emit(CompanionEvent::DeviceOffline(device_id));
        }
    }

    fn restart(&mut self, cx: &mut Context<Self>) {
        self.connection = None;
        self._events = None;
        self.set_all_offline(cx);
        self.pairing = None;
        self.pairing_token = None;
        let settings = CompanionSettings::get_global(cx).clone();
        if !settings.enabled {
            self._start = None;
            self.set_status(ConnectionStatus::Off, cx);
            return;
        }

        // Only when enabled: the name is only needed for pairing, and spawning a
        // process on every launch would also break deterministic app tests.
        if COMPUTER_NAME.get().is_none() {
            prefetch_computer_name(cx);
        }
        self.set_status(ConnectionStatus::Connecting, cx);
        let channel = self.channel;
        self._start = Some(cx.spawn(async move |this, cx| {
            let identity = match load_or_create_identity(channel, cx).await {
                Ok(identity) => Arc::new(identity),
                Err(error) => {
                    log::error!("companion: couldn't load the desktop identity: {error:#}");
                    this.update(cx, |this, cx| {
                        this.set_status(
                            ConnectionStatus::Failed {
                                error: format!("Couldn't access the keychain: {error:#}"),
                            },
                            cx,
                        )
                    })
                    .ok();
                    return;
                }
            };
            this.update(cx, |this, cx| {
                match RelayConnection::start(&settings.relay_url, identity.clone(), cx) {
                    Ok((connection, events)) => {
                        this.identity = Some(identity);
                        this.attach(connection, events, cx);
                    }
                    Err(error) => this.set_status(
                        ConnectionStatus::Failed {
                            error: format!("{error:#}"),
                        },
                        cx,
                    ),
                }
            })
            .ok();
        }));
    }

    fn attach(
        &mut self,
        connection: RelayConnection,
        mut events: UnboundedReceiver<RelayEvent>,
        cx: &mut Context<Self>,
    ) {
        self.connection = Some(connection);
        self._events = Some(cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                if this
                    .update(cx, |this, cx| this.handle_relay_event(event, cx))
                    .is_err()
                {
                    return;
                }
            }
        }));
    }

    fn set_status(&mut self, status: ConnectionStatus, cx: &mut Context<Self>) {
        if self.status != status {
            self.status = status;
            cx.emit(CompanionEvent::Changed);
            cx.notify();
        }
    }

    fn send(&self, message: Value) {
        if let Some(connection) = &self.connection {
            connection.send(&message);
        }
    }

    fn handle_relay_event(&mut self, event: RelayEvent, cx: &mut Context<Self>) {
        match event {
            RelayEvent::Connected => {
                log::info!("companion: connected to the relay");
                self.set_status(ConnectionStatus::Connected, cx);
                self.send(json!({ "type": "list_devices" }));
            }
            RelayEvent::Disconnected { error } => {
                self.set_all_offline(cx);
                self.set_status(ConnectionStatus::Reconnecting { error }, cx);
            }
            RelayEvent::Stopped { reason } => {
                self.set_all_offline(cx);
                self.set_status(ConnectionStatus::Stopped { reason }, cx);
            }
            RelayEvent::Message(message) => self.handle_relay_message(message, cx),
        }
    }

    pub(crate) fn handle_relay_message(&mut self, message: Value, cx: &mut Context<Self>) {
        match message["type"].as_str() {
            Some("devices") => self.reconcile_devices(&message["list"], cx),
            Some("presence") => {
                let Some(device_id) = message["device_id"].as_str() else {
                    return;
                };
                // Phones count frame `seq` per connection, so a phone that
                // reconnected starts over at 1.
                self.last_received_seq.remove(device_id);
                if !self
                    .devices
                    .iter()
                    .any(|device| device.device_id == device_id)
                {
                    return;
                }
                if message["online"].as_bool() == Some(true) {
                    // Every new connection gets the full state, even when the
                    // phone already had another one open.
                    log::info!("companion: phone {device_id} connected");
                    self.online.insert(device_id.to_string());
                    cx.emit(CompanionEvent::DeviceOnline(device_id.to_string()));
                } else if self.online.remove(device_id) {
                    log::info!("companion: phone {device_id} disconnected");
                    cx.emit(CompanionEvent::DeviceOffline(device_id.to_string()));
                }
                cx.emit(CompanionEvent::Changed);
                cx.notify();
            }
            Some("sealed") => {
                if let Err(error) = self.handle_pairing_request(&message, cx) {
                    log::warn!("companion: ignored a pairing request: {error:#}");
                }
            }
            Some("frame") => {
                if let Err(error) = self.handle_frame(&message, cx) {
                    log::warn!("companion: dropped a frame: {error:#}");
                }
            }
            Some("error") => log::warn!("companion: relay reported {}", message),
            other => log::debug!("companion: ignoring relay message {other:?}"),
        }
    }

    /// The local list is the source of truth because it holds the keys frames
    /// are encrypted with. The relay is re-taught phones it forgot, and told to
    /// drop phones this desktop can't talk to.
    fn reconcile_devices(&mut self, list: &Value, cx: &mut Context<Self>) {
        let Some(list) = list.as_array() else {
            return;
        };
        let mut known_to_relay = HashSet::default();
        for entry in list {
            let Some(device_id) = entry["device_id"].as_str() else {
                continue;
            };
            known_to_relay.insert(device_id.to_string());
            if !self
                .devices
                .iter()
                .any(|device| device.device_id == device_id)
            {
                self.send(json!({ "type": "revoke_device", "device_id": device_id }));
                continue;
            }
            if entry["online"].as_bool() == Some(true) && self.online.insert(device_id.to_string())
            {
                cx.emit(CompanionEvent::DeviceOnline(device_id.to_string()));
            }
        }
        for device in &self.devices {
            if !known_to_relay.contains(&device.device_id) {
                self.send(authorize_message(device));
            }
        }
        cx.emit(CompanionEvent::Changed);
        cx.notify();
    }

    /// Encrypts a message for one paired phone and sends it if the relay is up.
    pub fn send_to_device(&mut self, device_id: &str, message: &Value) -> Result<()> {
        let identity = self.identity.as_ref().context("no desktop identity")?;
        let device = self
            .devices
            .iter()
            .find(|device| device.device_id == device_id)
            .context("unknown device")?;
        let box_key = PublicKey::from_bytes(crypto::decode_key(&device.box_public_key)?);
        let plaintext = message.to_string();
        // An oversized frame doesn't fail on its own: the relay or Cloudflare
        // drops the whole connection, taking every phone's session with it.
        if plaintext.len() > MAX_FRAME_PLAINTEXT_BYTES {
            return Err(anyhow!(
                "a {} message of {} bytes is too large for the relay",
                message["type"],
                plaintext.len()
            ));
        }
        let (nonce, ciphertext) = identity.encrypt_for(&box_key, plaintext.as_bytes())?;
        let seq = self.next_seq();
        self.send(json!({
            "type": "frame",
            "device_id": device_id,
            "seq": seq,
            "nonce": nonce,
            "ciphertext": ciphertext,
        }));
        Ok(())
    }

    /// Phones drop frames whose `seq` isn't above the last one they saw on
    /// their connection, and a phone's connection outlives a Lathe restart.
    /// Seeding from the clock keeps a restarted Lathe ahead of the old counter.
    fn next_seq(&mut self) -> u64 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or_default();
        self.last_sent_seq = (self.last_sent_seq + 1).max(now);
        self.last_sent_seq
    }

    fn handle_frame(&mut self, message: &Value, cx: &mut Context<Self>) -> Result<()> {
        let identity = self.identity.as_ref().context("no desktop identity")?;
        let device_id = message["device_id"]
            .as_str()
            .context("frame has no sender")?;
        let seq = message["seq"].as_u64().context("frame has no seq")?;
        if self
            .last_received_seq
            .get(device_id)
            .is_some_and(|last| seq <= *last)
        {
            return Err(anyhow!("replayed frame {seq} from {device_id}"));
        }
        let device = self
            .devices
            .iter()
            .find(|device| device.device_id == device_id)
            .context("frame from a device that isn't paired")?;
        let box_key = PublicKey::from_bytes(crypto::decode_key(&device.box_public_key)?);
        let plaintext = identity.decrypt_from(
            &box_key,
            message["nonce"].as_str().context("frame has no nonce")?,
            message["ciphertext"]
                .as_str()
                .context("frame has no ciphertext")?,
        )?;
        let message = serde_json::from_slice(&plaintext).context("frame is not JSON")?;
        self.last_received_seq.insert(device_id.to_string(), seq);
        cx.emit(CompanionEvent::PhoneMessage {
            device_id: device_id.to_string(),
            message,
        });
        Ok(())
    }
}

/// Longest title a push carries, in characters. The phone shows one line.
const MAX_PUSH_TITLE_CHARS: usize = 100;

/// Adds a trimmed, length-capped `title` to a push, when there is one.
fn with_title(mut push: Value, title: Option<&str>) -> Value {
    let Some(title) = title.map(str::trim).filter(|title| !title.is_empty()) else {
        return push;
    };
    let title = if title.chars().count() > MAX_PUSH_TITLE_CHARS {
        let mut capped: String = title.chars().take(MAX_PUSH_TITLE_CHARS - 1).collect();
        capped.push('\u{2026}');
        capped
    } else {
        title.to_string()
    };
    push["title"] = json!(title);
    push
}

#[cfg(test)]
pub(crate) mod tests;
