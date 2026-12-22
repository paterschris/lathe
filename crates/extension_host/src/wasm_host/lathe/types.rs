use super::*;

/// A permission an extension declares in `lathe_capabilities` in its
/// `extension.toml`. Lathe API calls that need an undeclared capability fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LatheCapability {
    /// Read the text, path, language and selections of the active buffer.
    BufferRead,
    /// Edit the active buffer and change its selections.
    BufferWrite,
    /// Receive an event when a file is opened.
    EventsOpen,
    /// Receive an event when a file is saved.
    EventsSave,
    /// Receive an event when a file's text changes.
    EventsChange,
    /// Set status bar text and show notifications.
    UiStatus,
    /// Ask the user for input from a command.
    UiPrompt,
    /// Run commands as tasks in a terminal.
    TasksSpawn,
    /// Show views the extension describes (API 0.2).
    UiViews,
    /// Highlight text in the editor (API 0.2).
    UiDecorations,
    /// Read the diagnostics language servers report (API 0.2).
    DiagnosticsRead,
    /// Start agent threads, after the user picks the agent (API 0.2).
    AgentThreads,
    /// Read, find, search and watch files in the open folders (API 0.2).
    WorkspaceRead,
    /// Edit files in the open folders, from user actions (API 0.2).
    WorkspaceWrite,
    /// Create, copy, move and delete files and folders in the open folders,
    /// from user actions (API 0.2).
    WorkspaceManage,
}

impl LatheCapability {
    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "buffer:read" => Ok(Self::BufferRead),
            "buffer:write" => Ok(Self::BufferWrite),
            "events:open" => Ok(Self::EventsOpen),
            "events:save" => Ok(Self::EventsSave),
            "events:change" => Ok(Self::EventsChange),
            "ui:status" => Ok(Self::UiStatus),
            "ui:prompt" => Ok(Self::UiPrompt),
            "tasks:spawn" => Ok(Self::TasksSpawn),
            "ui:views" => Ok(Self::UiViews),
            "ui:decorations" => Ok(Self::UiDecorations),
            "diagnostics:read" => Ok(Self::DiagnosticsRead),
            "agent:threads" => Ok(Self::AgentThreads),
            "workspace:read" => Ok(Self::WorkspaceRead),
            "workspace:write" => Ok(Self::WorkspaceWrite),
            "workspace:manage" => Ok(Self::WorkspaceManage),
            other => bail!("unknown Lathe capability {other:?}"),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::BufferRead => "buffer:read",
            Self::BufferWrite => "buffer:write",
            Self::EventsOpen => "events:open",
            Self::EventsSave => "events:save",
            Self::EventsChange => "events:change",
            Self::UiStatus => "ui:status",
            Self::UiPrompt => "ui:prompt",
            Self::TasksSpawn => "tasks:spawn",
            Self::UiViews => "ui:views",
            Self::UiDecorations => "ui:decorations",
            Self::DiagnosticsRead => "diagnostics:read",
            Self::AgentThreads => "agent:threads",
            Self::WorkspaceRead => "workspace:read",
            Self::WorkspaceWrite => "workspace:write",
            Self::WorkspaceManage => "workspace:manage",
        }
    }

    /// A short description for the Extensions page.
    pub fn label(self) -> &'static str {
        match self {
            Self::BufferRead => "Reads files",
            Self::BufferWrite => "Edits files",
            Self::EventsOpen => "Runs when files open",
            Self::EventsSave => "Runs on save",
            Self::EventsChange => "Runs as you type",
            Self::UiStatus => "Shows status",
            Self::UiPrompt => "Asks for input",
            Self::TasksSpawn => "Runs commands",
            Self::UiViews => "Shows views",
            Self::UiDecorations => "Highlights text",
            Self::DiagnosticsRead => "Reads problems",
            Self::AgentThreads => "Starts agent threads",
            Self::WorkspaceRead => "Reads project files",
            Self::WorkspaceWrite => "Edits project files",
            Self::WorkspaceManage => "Creates, moves and deletes project files",
        }
    }

    pub fn parse_all(names: &[Arc<str>]) -> Result<BTreeSet<Self>> {
        names.iter().map(|name| Self::parse(name)).collect()
    }
}

/// Which declared Lathe capabilities the user has allowed, per extension.
/// Persisted as `lathe-grants.json` in the extensions directory. An extension
/// only gets the capabilities it declares *and* the user has granted.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct LatheGrants {
    #[serde(default)]
    pub extensions: std::collections::BTreeMap<Arc<str>, BTreeSet<String>>,
}

impl LatheGrants {
    pub fn granted(&self, extension_id: &str) -> BTreeSet<LatheCapability> {
        self.extensions
            .get(extension_id)
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| LatheCapability::parse(name).ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn grant(
        &mut self,
        extension_id: Arc<str>,
        capabilities: impl IntoIterator<Item = LatheCapability>,
    ) {
        let entry = self.extensions.entry(extension_id).or_default();
        entry.extend(
            capabilities
                .into_iter()
                .map(|capability| capability.name().to_string()),
        );
    }

    pub fn revoke(&mut self, extension_id: &str) {
        self.extensions.remove(extension_id);
    }
}

/// Lets the host stop a running guest call. The store checks it at every
/// epoch tick (about every 100 ms); once set, the next check traps the call,
/// which leaves the instance unusable, so the extension must be reloaded.
#[derive(Debug, Clone, Default)]
pub struct InterruptHandle(Arc<std::sync::atomic::AtomicBool>);

impl InterruptHandle {
    pub fn interrupt(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether both handles belong to the same loaded instance.
    pub fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(crate) fn take(&self) -> bool {
        self.0.swap(false, std::sync::atomic::Ordering::SeqCst)
    }
}

/// A buffer event, as delivered to extensions that declared the matching
/// capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LatheBufferEvent {
    Opened,
    Saved,
    Changed,
    /// Lathe let go of the file's buffer. API 0.2 only.
    BufferClosed,
    /// The first editor tab showing the file appeared. API 0.2 only.
    TabOpened,
    /// The last editor tab showing the file closed. API 0.2 only.
    TabClosed,
}

impl LatheBufferEvent {
    pub fn capability(self) -> LatheCapability {
        match self {
            Self::Opened => LatheCapability::EventsOpen,
            Self::Saved => LatheCapability::EventsSave,
            Self::Changed => LatheCapability::EventsChange,
            // The other ends of, and finer views of, opening: no new permission.
            Self::BufferClosed | Self::TabOpened | Self::TabClosed => LatheCapability::EventsOpen,
        }
    }

    /// The 0.1 event, or `None` for events 0.1 has no word for.
    pub(super) fn to_wit(self) -> Option<WitBufferEvent> {
        match self {
            Self::Opened => Some(WitBufferEvent::Opened),
            Self::Saved => Some(WitBufferEvent::Saved),
            Self::Changed => Some(WitBufferEvent::Changed),
            Self::BufferClosed | Self::TabOpened | Self::TabClosed => None,
        }
    }

    /// The 0.2 file event, for events 0.1 has no word for.
    pub(super) fn to_wit_file_event(
        self,
    ) -> Option<v0_2_0::exports::lathe::extension0_2_0::file_handler::FileEvent> {
        use v0_2_0::exports::lathe::extension0_2_0::file_handler::FileEvent;
        match self {
            Self::BufferClosed => Some(FileEvent::BufferClosed),
            Self::TabOpened => Some(FileEvent::TabOpened),
            Self::TabClosed => Some(FileEvent::TabClosed),
            Self::Opened | Self::Saved | Self::Changed => None,
        }
    }
}

/// Shows the Lathe API's UI. Implemented by the UI layer and installed with
/// [`super::super::WasmHost::set_lathe_ui`].
pub trait LatheUiDelegate: Send + Sync + 'static {
    fn set_status_text(
        &self,
        extension_id: Arc<str>,
        text: Option<String>,
        tooltip: Option<String>,
        cx: &mut AsyncApp,
    );
    fn show_notification(
        &self,
        extension_name: Arc<str>,
        level: NotificationLevel,
        message: String,
        cx: &mut AsyncApp,
    );
    /// Opens a text prompt; the receiver yields `None` if it is dismissed.
    fn prompt_input(
        &self,
        extension_name: Arc<str>,
        label: String,
        placeholder: Option<String>,
        cx: &mut AsyncApp,
    ) -> Result<futures::channel::oneshot::Receiver<Option<String>>>;
    /// Starts a task in a terminal. `task.label` is already prefixed with the
    /// extension's name.
    fn spawn_task(&self, task: TaskSpec, cx: &mut AsyncApp) -> Result<()>;
    /// Stores or replaces one of an extension's views, already validated.
    fn update_view(
        &self,
        extension_id: Arc<str>,
        view_id: Arc<str>,
        view: super::super::lathe_views::LatheView,
        cx: &mut AsyncApp,
    );
    fn remove_view(&self, extension_id: Arc<str>, view_id: Arc<str>, cx: &mut AsyncApp);
    /// Shows, replaces or (with `None`) hides an extension's status item. It
    /// shares the extension's status bar slot with `set_status_text`.
    fn set_status_item(
        &self,
        extension_id: Arc<str>,
        item: Option<LatheStatusItem>,
        cx: &mut AsyncApp,
    );
    /// Opens a file in the focused window and moves the cursor if a row is set.
    fn open_location(&self, location: LatheLocation, cx: &mut AsyncApp) -> Result<()>;
    /// Opens a picker; the receiver yields the chosen item's id.
    fn quick_pick(
        &self,
        extension_name: Arc<str>,
        label: String,
        items: Vec<PickItem>,
        cx: &mut AsyncApp,
    ) -> Result<futures::channel::oneshot::Receiver<Option<String>>>;
    /// The folders open in the window the user is working in, as absolute
    /// paths.
    fn window_folders(&self, _cx: &mut AsyncApp) -> Vec<String> {
        Vec::new()
    }
    /// Opens the agent picker in `window`, the window the user action came
    /// from, or the active window when that isn't known; picking an agent
    /// starts a thread with it that begins with `prompt`.
    fn start_agent_thread(
        &self,
        _extension_name: Arc<str>,
        _title: String,
        _prompt: String,
        _window: Option<gpui::AnyWindowHandle>,
        _cx: &mut AsyncApp,
    ) -> Result<()> {
        bail!("agent threads are not available here")
    }
    /// Opens a pull request in Lathe's pull request view in `window`, the
    /// window the user action came from, or the active window when that
    /// isn't known.
    fn open_pull_request(
        &self,
        _location: LathePullRequestLocation,
        _window: Option<gpui::AnyWindowHandle>,
        _cx: &mut AsyncApp,
    ) -> Result<()> {
        bail!("pull requests can't be opened here")
    }
    /// Sends `workspace/executeCommand` to every running instance of the
    /// named language server that `extension_id` started, and resolves to
    /// how many accepted it.
    fn execute_language_server_command(
        &self,
        _extension_id: Arc<str>,
        _server: String,
        _command: String,
        _arguments: Vec<serde_json::Value>,
        _cx: &mut AsyncApp,
    ) -> gpui::Task<Result<u32>> {
        gpui::Task::ready(Err(anyhow!("language servers are not available here")))
    }
    /// Diagnostics from the named language servers (all when empty), in
    /// every local project. Fails rather than return more than
    /// [`MAX_LISTED_DIAGNOSTICS`].
    fn list_diagnostics(
        &self,
        _servers: Vec<String>,
        _cx: &mut AsyncApp,
    ) -> Result<Vec<LatheFileDiagnostics>> {
        bail!("diagnostics are not available here")
    }
    /// Reads a file in a folder open in a local window: an absolute path, or
    /// one relative to a folder of `window` (the active window when `None`).
    fn read_file(
        &self,
        _path: String,
        _window: Option<gpui::AnyWindowHandle>,
        _cx: &mut AsyncApp,
    ) -> gpui::Task<Result<LatheFileContent>> {
        gpui::Task::ready(Err(anyhow!("files are not available here")))
    }
    /// Files in `window`'s folders matching `glob`, at most `limit`.
    fn find_files(
        &self,
        _glob: String,
        _limit: usize,
        _window: Option<gpui::AnyWindowHandle>,
        _cx: &mut AsyncApp,
    ) -> Result<Vec<LatheFileLocation>> {
        bail!("files are not available here")
    }
    /// Searches `window`'s folders, returning at most `limit` matches.
    fn search_text(
        &self,
        _query: String,
        _options: LatheSearchOptions,
        _limit: usize,
        _window: Option<gpui::AnyWindowHandle>,
        _cx: &mut AsyncApp,
    ) -> gpui::Task<Result<LatheSearchResults>> {
        gpui::Task::ready(Err(anyhow!("search is not available here")))
    }
    /// Applies every edit or none; see `workspace.apply-edit`. Already
    /// checked with [`super::super::lathe_workspace::validate_file_edits`].
    fn apply_edit(
        &self,
        _edits: Vec<LatheFileEdit>,
        _save: bool,
        _window: Option<gpui::AnyWindowHandle>,
        _cx: &mut AsyncApp,
    ) -> gpui::Task<Result<()>> {
        gpui::Task::ready(Err(anyhow!("editing files is not available here")))
    }
    /// Creates, copies, moves or deletes a file or folder; see the
    /// `workspace` interface. Already checked with
    /// [`LatheFileOperation::validate`]. Returns where the file or folder
    /// now is, except after deleting.
    fn file_operation(
        &self,
        _operation: LatheFileOperation,
        _window: Option<gpui::AnyWindowHandle>,
        _cx: &mut AsyncApp,
    ) -> gpui::Task<Result<Option<LatheFileLocation>>> {
        gpui::Task::ready(Err(anyhow!("changing files is not available here")))
    }
}

/// The most diagnostics `list-diagnostics` returns in one call. Copying more
/// into the extension on every change would stall the editor.
pub const MAX_LISTED_DIAGNOSTICS: usize = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LatheDiagnosticSeverity {
    Error,
    Warning,
    Information,
    Hint,
}

/// One diagnostic, with 1-based lines and UTF-16 columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatheDiagnostic {
    pub line: u32,
    pub column: u32,
    pub end_line: u32,
    pub end_column: u32,
    pub severity: LatheDiagnosticSeverity,
    pub message: String,
    pub source: Option<String>,
    pub code: Option<String>,
    pub code_url: Option<String>,
}

/// One language server's diagnostics for one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatheFileDiagnostics {
    pub path: String,
    pub abs_path: String,
    pub project: String,
    pub server: String,
    pub diagnostics: Vec<LatheDiagnostic>,
}

/// What a command sees of the buffer it was run from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveBufferSnapshot {
    /// Changes whenever the buffer or its selections change.
    pub version: u64,
    pub path: Option<String>,
    pub abs_path: Option<String>,
    pub worktree_root: Option<String>,
    pub language: Option<String>,
    pub text: String,
    pub selections: Vec<Range<usize>>,
}

/// Gives a running command access to the editor it was run from. Implemented
/// by the UI layer, which knows which editor was focused.
pub trait LatheEditorDelegate: Send + Sync + 'static {
    /// Returns `Ok(None)` when the editor is not showing a single buffer.
    fn snapshot(&self, cx: &mut AsyncApp) -> Result<Option<ActiveBufferSnapshot>>;
    fn edit(
        &self,
        version: u64,
        edits: Vec<(Range<usize>, String)>,
        cx: &mut AsyncApp,
    ) -> Result<()>;
    fn select(&self, version: u64, ranges: Vec<Range<usize>>, cx: &mut AsyncApp) -> Result<()>;
    /// The file's (project path, absolute path), for file events. A closed
    /// file has no buffer, so `snapshot` returns `None` for it, but this still
    /// says where it was.
    fn file_paths(&self, _cx: &mut AsyncApp) -> (Option<String>, Option<String>) {
        (None, None)
    }
    /// Replaces one extension's decorations in `layer` for this buffer.
    /// Rejects a stale `version` and ranges outside the text.
    fn set_decorations(
        &self,
        _version: u64,
        _extension_id: Arc<str>,
        _layer: Arc<str>,
        _decorations: Vec<LatheDecoration>,
        _cx: &mut AsyncApp,
    ) -> Result<()> {
        bail!("decorations are not available here")
    }
    /// Where the buffer's file sits in its project, so settings can be read
    /// for it, including a trusted project's own settings file.
    fn settings_location(
        &self,
        _cx: &mut AsyncApp,
    ) -> Option<(settings::WorktreeId, Arc<util::rel_path::RelPath>)> {
        None
    }
}

/// Checks that `ranges` lie within `text`, on character boundaries, and, when
/// `disjoint` is set, that they are sorted and do not overlap.
pub fn validate_ranges<'a>(
    text: &str,
    ranges: impl IntoIterator<Item = &'a Range<usize>>,
    disjoint: bool,
) -> Result<()> {
    let mut previous_end = 0;
    for (index, range) in ranges.into_iter().enumerate() {
        if range.start > range.end {
            bail!("range {range:?} starts after it ends");
        }
        if range.end > text.len() {
            bail!(
                "range {range:?} is past the end of the buffer ({} bytes)",
                text.len()
            );
        }
        if !text.is_char_boundary(range.start) || !text.is_char_boundary(range.end) {
            bail!("range {range:?} is not on a character boundary");
        }
        if disjoint {
            if index > 0 && range.start < previous_end {
                bail!("ranges must be sorted and must not overlap, got {range:?}");
            }
            previous_end = range.end;
        }
    }
    Ok(())
}

/// A command registered by an extension while it initialized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatheCommand {
    pub id: Arc<str>,
    pub title: Arc<str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LatheDockSide {
    Left,
    Right,
    Bottom,
}

/// A panel registered by an extension while it initialized. It shows the
/// extension's view whose id is the panel's id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LathePanel {
    pub id: Arc<str>,
    pub title: Arc<str>,
    pub icon: Option<Arc<str>>,
    pub dock: LatheDockSide,
}

/// A preview registered by an extension while it initialized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LathePreview {
    pub id: Arc<str>,
    pub title: Arc<str>,
    pub file_suffixes: Arc<[Arc<str>]>,
}

impl LathePreview {
    pub fn matches(&self, file_name: &str) -> bool {
        self.file_suffixes
            .iter()
            .any(|suffix| file_name.ends_with(suffix.as_ref()))
    }
}

/// An extension's clickable status bar item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatheStatusItem {
    pub label: Arc<str>,
    pub icon: Option<Arc<str>>,
    pub tooltip: Option<Arc<str>>,
    pub tone: super::super::lathe_views::Tone,
}

/// Where a file to open is, as asked for by `open-location`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatheLocation {
    /// Absolute, or relative to a folder open in the window.
    pub path: String,
    /// 0-based, converted from the API's 1-based numbers.
    pub row: Option<u32>,
    pub column: Option<u32>,
}

/// A pull request to open, as asked for by `pull-requests.open`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LathePullRequestLocation {
    /// An absolute path in the repository's working directory.
    pub folder: String,
    pub number: u32,
    /// A changed file, relative to the repository root.
    pub path: Option<String>,
    /// 1-based, in the pull request's version of `path`.
    pub line: Option<u32>,
}

/// Changes to where an extension's UI appears, sent to the extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LatheSurfaceEvent {
    ViewShown(Arc<str>),
    ViewHidden(Arc<str>),
    StatusItemClicked,
    PreviewOpened {
        preview_id: Arc<str>,
        view_id: Arc<str>,
        path: Option<String>,
        abs_path: Option<String>,
    },
    PreviewChanged(Arc<str>),
    PreviewClosed(Arc<str>),
}

impl LatheSurfaceEvent {
    /// Clicks are something the user did, so the extension may open files
    /// and prompts while handling them.
    pub(super) fn is_user_action(&self) -> bool {
        matches!(self, Self::StatusItemClicked)
    }

    /// The capability an extension needs to receive this event.
    pub fn capability(&self) -> LatheCapability {
        match self {
            Self::StatusItemClicked => LatheCapability::UiStatus,
            _ => LatheCapability::UiViews,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LatheDecorationStyle {
    Background,
    Underline,
    WavyUnderline,
    Gutter,
}

/// One decoration, with byte offsets into the buffer text it was set against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatheDecoration {
    pub range: Range<usize>,
    pub style: LatheDecorationStyle,
    pub tone: super::super::lathe_views::Tone,
    pub message: Option<Arc<str>>,
}

/// Most decorations in one layer.
pub const MAX_DECORATIONS_PER_LAYER: usize = 5_000;
/// Most layers one extension may have on one buffer.
pub const MAX_DECORATION_LAYERS: usize = 8;
/// Longest decoration message, in characters.
pub const MAX_DECORATION_MESSAGE_CHARS: usize = 200;

/// Most panels one extension may register.
pub const MAX_PANELS_PER_EXTENSION: usize = 4;
/// Most previews one extension may register.
pub const MAX_PREVIEWS_PER_EXTENSION: usize = 8;
/// Most file suffixes one preview may match.
pub const MAX_PREVIEW_SUFFIXES: usize = 16;
pub(super) const MAX_TITLE_CHARS: usize = 100;
pub(super) const MAX_SUFFIX_CHARS: usize = 64;
