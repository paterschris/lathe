//! Connects live agent threads to paired phones: sends the thread list and
//! transcripts, applies what phones ask for, and triggers pushes.

use crate::{
    Companion, CompanionEvent, CompanionSettings, CompanionThreads, CompanionThreadsEvent,
    activity,
    crypto::encode_url_safe,
    entries,
    protocol::{
        AgentSummary, ConfigCategory, ConfigChoice, ConfigKind, ConfigOption, DeltaOp,
        DesktopMessage, Entry, ErrorBody, ErrorCode, FEATURE_CLOSE_THREADS,
        FEATURE_IMAGE_ATTACHMENTS, FEATURE_MUTED_WORKSPACES, FEATURE_PULL_REQUESTS,
        FEATURE_TERMINALS, FEATURE_THREAD_DELTAS, PROTOCOL_VERSION, PhoneEnvelope, PhoneMessage,
        ThreadStatus, ThreadSummary, WorkspaceSummary,
    },
    terminals::{Terminals, TerminalsEvent},
};
use acp_thread::{AcpThread, AcpThreadEvent, ElicitationEntryId, SelectedPermissionOutcome};
use agent_client_protocol::v2::schema as acp;
use agent_ui::{
    Agent, AgentInitialContent, AgentPanel, AgentThreadSource, ConversationView,
    CreateThreadOptions,
    thread_metadata_store::{ThreadId, ThreadMetadata, ThreadMetadataStore},
};
use collections::{BTreeSet, HashMap, HashSet};
use gpui::{
    App, AppContext as _, Context, Entity, Global, SharedString, Subscription, Task, WeakEntity,
};
use project::DisableAiSettings;
use release_channel::ReleaseChannel;
use settings::{Settings as _, SettingsStore};
use sha2::{Digest as _, Sha256};
use std::{collections::VecDeque, sync::Arc, time::Duration};
use util::{ResultExt as _, path_list::PathList};
use workspace::MultiWorkspace;

mod attachments;
mod config_options;
mod phone_requests;
mod terminal_sync;
mod thread_actions;
mod thread_events;
mod workspaces;

use attachments::{ImageSupport, TakenUploads, Uploads, accepts_images, image_blocks};
use config_options::{config_value, convert_config_options, phone_config_options};
use workspaces::{AiOff, available_agents, load_in_background, workspace_list};
pub(crate) use workspaces::{open_workspace, open_workspace_paths, workspace_id};

/// Entries a snapshot or `load_older` page carries. Older ones load on demand.
const PAGE_SIZE: usize = 50;
/// Room for a snapshot's own fields around its entries.
const PAGE_OVERHEAD_BYTES: usize = 1024;
/// The most threads listed, newest first.
const MAX_LISTED_THREADS: usize = 100;
/// Streaming text updates an entry many times a second; batching them keeps the
/// relay traffic to about ten frames a second per thread.
const ENTRY_FLUSH_DELAY: Duration = Duration::from_millis(100);
const LIST_FLUSH_DELAY: Duration = Duration::from_millis(500);
/// Entries at the end of a thread compared on every flush, whether or not an
/// event marked them. Lathe reveals streamed agent text gradually, appending to
/// the message after the update that brought it, and that reveal raises no
/// event of its own.
const TAIL_ENTRIES: usize = 2;
const LOAD_TIMEOUT: Duration = Duration::from_secs(20);
/// External agents launch a process before their first turn.
const NEW_THREAD_TIMEOUT: Duration = Duration::from_secs(30);
/// Message ids remembered per phone. A relay that replays an old frame with a
/// higher `seq` still can't make Lathe act on it twice.
const REMEMBERED_MESSAGES: usize = 512;
/// The app's limit for thread names.
const MAX_TITLE_CHARS: usize = 200;

struct GlobalBridge(#[allow(dead_code)] Entity<Bridge>);

impl Global for GlobalBridge {}

pub(crate) fn init(cx: &mut App) {
    let (Some(companion), Some(threads)) = (Companion::global(cx), CompanionThreads::global(cx))
    else {
        return;
    };
    let bridge = cx.new(|cx| Bridge::new(companion, threads, cx));
    cx.set_global(GlobalBridge(bridge));
}

pub(crate) struct Bridge {
    companion: Entity<Companion>,
    threads: Entity<CompanionThreads>,
    watched: HashMap<acp::SessionId, Subscription>,
    streams: HashMap<acp::SessionId, Stream>,
    statuses: HashMap<acp::SessionId, ThreadStatus>,
    seen_messages: HashMap<String, VecDeque<String>>,
    /// Phones whose last `subscribe` accepted `thread_deltas`.
    batching: HashSet<String>,
    /// Pictures each phone has uploaded and not sent yet.
    uploads: HashMap<String, Uploads>,
    image_support: ImageSupport,
    pending_loads: HashMap<acp::SessionId, Vec<PendingSubscribe>>,
    pending_new_threads: HashMap<ThreadId, PendingNewThread>,
    terminals: Option<Entity<Terminals>>,
    /// The phones following each terminal's screen.
    terminal_subscribers: HashMap<String, HashSet<String>>,
    list_flush: Option<Task<()>>,
    /// As of the last settings change, to tell when the thread list changed with it.
    ai_off: AiOff,
    keep_awake: Option<keep_awake::Assertion>,
    _subscriptions: Vec<Subscription>,
}

/// A thread started from a phone, acked once it has a session the phone can
/// subscribe to.
struct PendingNewThread {
    device_id: String,
    client_msg_id: String,
    /// The first message, when it has pictures and so wasn't sent with the
    /// thread.
    held: Option<HeldMessage>,
    _held_observation: Option<Subscription>,
    _timeout: Task<()>,
}

/// A first message waiting for its thread's session, with what it takes to
/// send it from the thread's own view, as typing it at the desk would.
struct HeldMessage {
    text: String,
    uploads: TakenUploads,
    view: WeakEntity<ConversationView>,
    panel: WeakEntity<AgentPanel>,
    window: gpui::WindowHandle<MultiWorkspace>,
}

struct PendingSubscribe {
    device_id: String,
    client_msg_id: String,
    thread_id: String,
    _timeout: Task<()>,
}

/// A thread at least one phone is following.
struct Stream {
    thread_id: String,
    seq: u64,
    sent: Vec<Entry>,
    dirty: BTreeSet<usize>,
    removed_from: Option<usize>,
    subscribers: HashSet<String>,
    flush: Option<Task<()>>,
    /// Both a rename and the agent's own title update report the same title.
    last_title: Option<String>,
    /// A change reports its options twice: in the reply to the change and as
    /// the agent's own update.
    last_config: Option<Vec<ConfigOption>>,
}

impl Bridge {
    fn new(
        companion: Entity<Companion>,
        threads: Entity<CompanionThreads>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.subscribe(&companion, |this, _, event, cx| {
                this.handle_companion_event(event, cx)
            }),
            cx.subscribe(&threads, |this, _, event, cx| {
                this.handle_threads_event(event, cx)
            }),
        ];
        let mut subscriptions = subscriptions;
        if let Some(store) = ThreadMetadataStore::try_global(cx) {
            subscriptions.push(cx.observe(&store, |this, _, cx| this.complete_new_threads(cx)));
        }
        subscriptions.push(cx.observe_global::<SettingsStore>(|this, cx| {
            let ai_off = AiOff::current(cx);
            if this.ai_off != ai_off {
                this.ai_off = ai_off;
                this.schedule_list_flush(cx);
            }
        }));
        let terminals = Terminals::global(cx);
        if let Some(terminals) = &terminals {
            subscriptions.push(cx.subscribe(terminals, |this, _, event, cx| {
                this.handle_terminals_event(event, cx)
            }));
        }
        let mut this = Self {
            companion,
            threads,
            watched: HashMap::default(),
            streams: HashMap::default(),
            statuses: HashMap::default(),
            seen_messages: HashMap::default(),
            batching: HashSet::default(),
            uploads: HashMap::default(),
            image_support: attachments::load_image_support(cx),
            pending_loads: HashMap::default(),
            pending_new_threads: HashMap::default(),
            terminals,
            terminal_subscribers: HashMap::default(),
            list_flush: None,
            ai_off: AiOff::current(cx),
            keep_awake: None,
            _subscriptions: subscriptions,
        };
        let live = this
            .threads
            .read(cx)
            .top_level_threads()
            .map(|(session_id, _, _)| session_id.clone())
            .collect::<Vec<_>>();
        for session_id in live {
            this.watch(&session_id, cx);
        }
        this
    }

    fn send(&self, device_id: &str, message: &DesktopMessage, cx: &mut Context<Self>) {
        let Some(value) = serde_json::to_value(message).log_err() else {
            return;
        };
        self.companion
            .update(cx, |companion, _| {
                companion.send_to_device(device_id, &value)
            })
            .log_err();
    }

    fn broadcast(&self, message: &DesktopMessage, cx: &mut Context<Self>) {
        let devices = self.online_devices(cx);
        for device_id in devices {
            self.send(&device_id, message, cx);
        }
    }

    fn online_devices(&self, cx: &App) -> Vec<String> {
        self.companion.read(cx).online_devices().cloned().collect()
    }

    fn ack(
        &self,
        device_id: &str,
        client_msg_id: &str,
        result: Result<(), ErrorBody>,
        cx: &mut Context<Self>,
    ) {
        self.ack_with_thread(device_id, client_msg_id, result.map(|()| None), cx);
    }

    fn ack_with_thread(
        &self,
        device_id: &str,
        client_msg_id: &str,
        result: Result<Option<String>, ErrorBody>,
        cx: &mut Context<Self>,
    ) {
        let (ok, error, thread_id) = match result {
            Ok(thread_id) => (true, None, thread_id),
            Err(error) => (false, Some(error), None),
        };
        self.send(
            device_id,
            &DesktopMessage::Ack {
                client_msg_id: client_msg_id.to_string(),
                ok,
                error,
                thread_id,
            },
            cx,
        );
    }

    fn handle_companion_event(&mut self, event: &CompanionEvent, cx: &mut Context<Self>) {
        match event {
            CompanionEvent::DeviceOnline(device_id) => self.greet(device_id, cx),
            CompanionEvent::DeviceOffline(device_id) => self.forget_device(device_id, cx),
            CompanionEvent::DeviceRemoved(device_id) => {
                self.uploads.remove(device_id);
                self.forget_device(device_id, cx)
            }
            CompanionEvent::PhoneMessage { device_id, message } => {
                self.handle_phone_message(device_id, message, cx)
            }
            CompanionEvent::Changed => {}
        }
    }

    fn greet(&mut self, device_id: &str, cx: &mut Context<Self>) {
        let channel = ReleaseChannel::try_global(cx).unwrap_or(ReleaseChannel::Dev);
        let hello = DesktopMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            lathe_version: release_channel::AppVersion::global(cx).to_string(),
            channel: channel.dev_name().to_string(),
            desktop_name: crate::companion::desktop_name(channel),
            features: vec![
                FEATURE_PULL_REQUESTS.to_string(),
                FEATURE_CLOSE_THREADS.to_string(),
                FEATURE_TERMINALS.to_string(),
                FEATURE_MUTED_WORKSPACES.to_string(),
                FEATURE_THREAD_DELTAS.to_string(),
                FEATURE_IMAGE_ATTACHMENTS.to_string(),
            ],
        };
        self.send(device_id, &hello, cx);
        self.send_lists(device_id, cx);
        self.send_terminals(device_id, cx);
        self.send_pending_prompts(device_id, None, cx);
    }

    fn forget_device(&mut self, device_id: &str, cx: &mut Context<Self>) {
        self.seen_messages.remove(device_id);
        self.streams.retain(|_, stream| {
            stream.subscribers.remove(device_id);
            !stream.subscribers.is_empty()
        });
        let watched = self
            .terminal_subscribers
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        for terminal_id in watched {
            self.unfollow_terminal(device_id, &terminal_id, cx);
        }
        // Pending loads stay: a phone that drops and reconnects while its
        // thread loads still gets the answer, and the timeout clears the rest.
        // Uploads stay too: phones drop the connection whenever the app
        // leaves the screen, and a picture shouldn't have to be sent twice
        // for that. They expire on their own.
    }

    fn send_lists(&self, device_id: &str, cx: &mut Context<Self>) {
        let threads = self.thread_list(cx);
        let workspaces = workspace_list(&threads, &self.image_support, cx);
        self.send(
            device_id,
            &DesktopMessage::Workspaces { list: workspaces },
            cx,
        );
        self.send(
            device_id,
            &DesktopMessage::Threads {
                list: threads.into_iter().map(|(summary, _)| summary).collect(),
            },
            cx,
        );
    }

    fn schedule_list_flush(&mut self, cx: &mut Context<Self>) {
        if self.list_flush.is_some() {
            return;
        }
        self.list_flush = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LIST_FLUSH_DELAY).await;
            this.update(cx, |this, cx| {
                this.list_flush = None;
                for device_id in this.online_devices(cx) {
                    this.send_lists(&device_id, cx);
                }
            })
            .log_err();
        }));
    }

    /// Threads the phone can list, newest first, with the folders each belongs
    /// to.
    fn thread_list(&self, cx: &App) -> Vec<(ThreadSummary, PathList)> {
        let Some(store) = ThreadMetadataStore::try_global(cx) else {
            return Vec::new();
        };
        let threads = self.threads.read(cx);
        let ai_off = AiOff::current(cx);
        let mut metadata = store
            .read(cx)
            .entries()
            .filter(|metadata| !metadata.archived && !metadata.is_draft())
            .filter(|metadata| !ai_off.hides(metadata.folder_paths()))
            .collect::<Vec<_>>();
        metadata.sort_by_key(|metadata| std::cmp::Reverse(metadata.updated_at));
        metadata
            .into_iter()
            .take(MAX_LISTED_THREADS)
            .map(|metadata| {
                let live_status = metadata
                    .session_id
                    .as_ref()
                    .and_then(|session_id| threads.status(session_id));
                let status = live_status.unwrap_or(ThreadStatus::Idle);
                let summary = ThreadSummary {
                    thread_id: metadata.thread_id.to_key_string(),
                    session_id: metadata.session_id.as_ref().map(|id| id.0.to_string()),
                    agent_id: metadata.agent_id.0.to_string(),
                    title: metadata
                        .title_override
                        .clone()
                        .or_else(|| metadata.title.clone())
                        .map(|title| title.to_string())
                        .unwrap_or_else(|| "New Thread".into()),
                    workspace_id: workspace_id(metadata.folder_paths()),
                    updated_at: metadata.updated_at.to_rfc3339(),
                    status,
                    needs_attention: status.needs_attention(),
                    is_loaded: live_status.is_some(),
                };
                (summary, metadata.folder_paths().clone())
            })
            .collect()
    }

    fn thread_metadata(&self, thread_id: &str, cx: &App) -> Option<ThreadMetadata> {
        let store = ThreadMetadataStore::try_global(cx)?;
        store
            .read(cx)
            .entries()
            .find(|metadata| metadata.thread_id.to_key_string() == thread_id)
            .cloned()
    }

    fn live_thread(
        &self,
        thread_id: &str,
        cx: &App,
    ) -> Option<(acp::SessionId, Entity<AcpThread>)> {
        let session_id = self.thread_metadata(thread_id, cx)?.session_id?;
        let thread = self.threads.read(cx).thread(&session_id)?;
        Some((session_id, thread))
    }
}

/// The text `new` adds to the end of `old`, when both are the same kind of
/// streamed message and nothing before the end changed.
fn appended_text<'a>(old: &Entry, new: &'a Entry) -> Option<&'a str> {
    match (old, new) {
        (Entry::AssistantMessage { markdown: old }, Entry::AssistantMessage { markdown: new })
        | (Entry::Thought { markdown: old }, Entry::Thought { markdown: new }) => {
            new.strip_prefix(old.as_str())
        }
        _ => None,
    }
}

/// Where a page ending at `end` starts: at most `PAGE_SIZE` entries, and no
/// more than fit in one frame. Always at least one entry, which `fit` keeps
/// small enough on its own.
fn page_start(entries: &[Entry], end: usize) -> usize {
    let budget = crate::companion::MAX_FRAME_PLAINTEXT_BYTES - PAGE_OVERHEAD_BYTES;
    let mut start = end;
    let mut used = 0;
    while start > 0 && end - start < PAGE_SIZE {
        let size = entries::entry_size(&entries[start - 1]) + 1;
        if start < end && used + size > budget {
            break;
        }
        used += size;
        start -= 1;
    }
    start
}

fn not_loaded() -> ErrorBody {
    ErrorBody::new(ErrorCode::ThreadNotFound, "Open the thread first.")
}

mod keep_awake {
    /// Keeps the Mac from idle-sleeping while held, through `caffeinate`, which
    /// also exits on its own if Lathe dies.
    pub struct Assertion {
        // Held only so dropping the assertion kills the process.
        #[cfg(target_os = "macos")]
        _caffeinate: util::command::Child,
    }

    impl Assertion {
        #[cfg(target_os = "macos")]
        pub fn acquire() -> anyhow::Result<Self> {
            use util::command::{Stdio, new_command};
            let child = new_command("/usr/bin/caffeinate")
                .args(["-i", "-w", &std::process::id().to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()?;
            Ok(Self { _caffeinate: child })
        }

        #[cfg(not(target_os = "macos"))]
        pub fn acquire() -> anyhow::Result<Self> {
            anyhow::bail!("keeping the computer awake is only supported on macOS")
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod off_tests {
    use super::*;
    use acp_thread::{AgentConnection as _, StubAgentConnection};
    use gpui::TestAppContext;
    use project::{FakeFs, Project};
    use std::{path::Path, rc::Rc};
    use util::path;

    #[gpui::test]
    async fn ignores_threads_while_the_companion_is_off(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            crate::init_threads(cx);
        });
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let connection = Rc::new(StubAgentConnection::new());
        let _thread = cx
            .update(|cx| {
                connection.new_session(project, PathList::new(&[Path::new(path!("/test"))]), cx)
            })
            .await
            .unwrap();
        cx.run_until_parked();
        let threads = cx.update(|cx| CompanionThreads::global(cx).unwrap());
        threads.read_with(cx, |threads, _| {
            assert_eq!(threads.top_level_threads().count(), 0)
        });
    }
}
