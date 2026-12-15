//! Host side of the Lathe API's `workspace` interface: reading, finding,
//! searching, editing and watching files in the folders open in Lathe.
//!
//! The UI layer does the work through [`super::lathe::LatheUiDelegate`];
//! this module checks capabilities and arguments and converts types.

use super::WasmState;
use super::lathe::{LatheCapability, LatheState, v0_2_0};
use anyhow::{Result, anyhow, bail};
use std::ops::Range;
use wasmtime::Store;

use v0_2_0::lathe::extension0_2_0::workspace as wit;

/// The largest file `read-file` returns, and the most new text one
/// `apply-edit` call may insert.
pub const MAX_FILE_BYTES: usize = 10 * 1024 * 1024;
/// The most files or matches `find-files` and `search-text` return.
pub const MAX_LISTED_FILES: u32 = 10_000;
/// The most files one `apply-edit` call may change.
pub const MAX_EDITED_FILES: usize = 100;
/// The most globs `watch-files` takes.
pub const MAX_WATCH_GLOBS: usize = 32;
/// The most changes one `on-files-changed` call lists.
pub const MAX_FILE_CHANGES: usize = 1_000;
/// The longest `line-text` of a search match, in characters.
pub const MAX_LINE_TEXT_CHARS: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LatheFileLocation {
    pub abs_path: String,
    /// Within its folder, with `/` separators.
    pub path: String,
    /// The absolute path of the open folder the file is in.
    pub folder: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatheFileContent {
    pub location: LatheFileLocation,
    /// With `\n` line endings.
    pub text: String,
    /// See [`text_version`].
    pub version: u64,
    pub dirty: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LatheSearchOptions {
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub include_ignored: bool,
    pub include_globs: Vec<String>,
    pub exclude_globs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatheSearchMatch {
    pub location: LatheFileLocation,
    /// Byte offsets into the file's text.
    pub range: Range<usize>,
    /// 1-based.
    pub line: u32,
    /// 1-based, in UTF-16 code units.
    pub column: u32,
    pub line_text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LatheSearchResults {
    pub matches: Vec<LatheSearchMatch>,
    pub limit_reached: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatheFileEdit {
    pub path: String,
    pub version: Option<u64>,
    pub edits: Vec<(Range<usize>, String)>,
}

/// Creating, copying, moving or deleting a file or folder; see the
/// `workspace` interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LatheFileOperation {
    CreateFile {
        path: String,
        text: String,
        overwrite: bool,
    },
    CreateFolder {
        path: String,
    },
    CopyFile {
        source: String,
        target: String,
        overwrite: bool,
    },
    Rename {
        source: String,
        target: String,
        overwrite: bool,
    },
    Delete {
        path: String,
        permanently: bool,
    },
}

impl LatheFileOperation {
    /// Checks the parts that don't need the files.
    pub fn validate(&self) -> Result<()> {
        let paths = match self {
            Self::CreateFile { path, text, .. } => {
                if text.len() > MAX_FILE_BYTES {
                    bail!(
                        "create-file takes up to {MAX_FILE_BYTES} bytes of text, got {}",
                        text.len()
                    );
                }
                vec![path]
            }
            Self::CreateFolder { path } | Self::Delete { path, .. } => vec![path],
            Self::CopyFile { source, target, .. } | Self::Rename { source, target, .. } => {
                vec![source, target]
            }
        };
        if paths.iter().any(|path| path.is_empty()) {
            bail!("the path is empty");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LatheFileChangeKind {
    Created,
    Changed,
    Deleted,
}

impl LatheFileChangeKind {
    /// What a file went through, overall, if it went through `self` and
    /// then `later`; `None` when it ends up where it started (created, then
    /// deleted).
    pub fn then(self, later: Self) -> Option<Self> {
        use LatheFileChangeKind::*;
        match (self, later) {
            (Created, Deleted) => None,
            (Created, _) => Some(Created),
            (Deleted, Created | Changed) => Some(Changed),
            (_, later) => Some(later),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatheFileChange {
    pub location: LatheFileLocation,
    pub kind: LatheFileChangeKind,
}

/// File changes waiting to be delivered, merged per file.
#[derive(Debug, Clone)]
pub struct PendingFileChanges {
    changes: std::collections::BTreeMap<String, LatheFileChange>,
    /// Set when a change was dropped because too many were waiting.
    truncated: bool,
    limit: usize,
}

/// Holds up to [`MAX_FILE_CHANGES`], what one delivery lists.
impl Default for PendingFileChanges {
    fn default() -> Self {
        Self::with_limit(MAX_FILE_CHANGES)
    }
}

impl PendingFileChanges {
    pub fn with_limit(limit: usize) -> Self {
        Self {
            changes: Default::default(),
            truncated: false,
            limit,
        }
    }

    /// Records that some changes were dropped before they got here.
    pub fn mark_truncated(&mut self) {
        self.truncated = true;
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && !self.truncated
    }

    /// Adds `change`, merged with any earlier change to the same file.
    /// Past the limit, new files are dropped and the batch marked
    /// truncated.
    pub fn push(&mut self, change: LatheFileChange) {
        use std::collections::btree_map::Entry;
        let at_capacity = self.changes.len() >= self.limit;
        match self.changes.entry(change.location.abs_path.clone()) {
            Entry::Occupied(mut entry) => match entry.get().kind.then(change.kind) {
                Some(kind) => entry.get_mut().kind = kind,
                None => {
                    entry.remove();
                }
            },
            Entry::Vacant(entry) => {
                if at_capacity {
                    self.truncated = true;
                } else {
                    entry.insert(change);
                }
            }
        }
    }

    pub fn extend(&mut self, other: PendingFileChanges) {
        self.truncated |= other.truncated;
        for change in other.changes.into_values() {
            self.push(change);
        }
    }

    /// The changes, sorted by absolute path, and whether any were dropped.
    pub fn into_batch(self) -> (Vec<LatheFileChange>, bool) {
        (self.changes.into_values().collect(), self.truncated)
    }
}

/// The version `read-file` reports and `apply-edit` checks: a hash of the
/// text, so it means the same thing whether the file was read from disk or
/// from an open buffer. It only needs to be stable within one run of Lathe.
pub fn text_version(text: &str) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = collections::FxHasher::default();
    text.hash(&mut hasher);
    hasher.finish()
}

/// The globs `find-files` and `watch-files` take, matched against a file's
/// path within its folder with `/` separators: `*` and `?` stay within one
/// path component and `**` crosses folders, and `\\` escapes on every
/// platform, so a glob means the same everywhere.
#[derive(Debug, Clone)]
pub struct WorkspaceGlobs(globset::GlobSet);

impl WorkspaceGlobs {
    pub fn new(globs: &[String]) -> Result<Self> {
        let mut set = globset::GlobSetBuilder::new();
        for glob in globs {
            set.add(
                globset::GlobBuilder::new(glob)
                    .literal_separator(true)
                    .backslash_escape(true)
                    .build()
                    .map_err(|error| anyhow!("invalid glob {glob:?}: {error}"))?,
            );
        }
        Ok(Self(set.build()?))
    }

    /// Whether `path`, within its folder and with `/` separators, matches.
    pub fn is_match(&self, path: &str) -> bool {
        self.0.is_match(path)
    }
}

fn validate_limit(limit: u32) -> Result<usize> {
    if limit == 0 || limit > MAX_LISTED_FILES {
        bail!("limit must be between 1 and {MAX_LISTED_FILES}, got {limit}");
    }
    Ok(limit as usize)
}

/// Checks `search-options` globs the way project search builds them.
fn validate_search_globs(globs: &[String]) -> Result<()> {
    util::paths::PathMatcher::new(globs, util::paths::PathStyle::local())
        .map_err(|error| anyhow!("invalid glob: {error}"))?;
    Ok(())
}

/// Checks the parts of an `apply-edit` call that don't need the files.
pub fn validate_file_edits(edits: &[LatheFileEdit]) -> Result<()> {
    if edits.is_empty() {
        bail!("apply-edit needs at least one file");
    }
    if edits.len() > MAX_EDITED_FILES {
        bail!(
            "apply-edit can change up to {MAX_EDITED_FILES} files at once, got {}",
            edits.len()
        );
    }
    let new_text = edits
        .iter()
        .flat_map(|file| &file.edits)
        .map(|(_, text)| text.len())
        .sum::<usize>();
    if new_text > MAX_FILE_BYTES {
        bail!("apply-edit can insert up to {MAX_FILE_BYTES} bytes at once, got {new_text}");
    }
    for file in edits {
        if file.path.is_empty() {
            bail!("a file edit has an empty path");
        }
    }
    Ok(())
}

impl LatheState {
    fn workspace_window(&self) -> Option<gpui::AnyWindowHandle> {
        self.action_window
    }
}

impl WasmState {
    /// Runs a file operation, with the checks every one of them shares with
    /// `apply-edit`. Returns where the file or folder now is, if anywhere.
    async fn file_operation(
        &mut self,
        operation: LatheFileOperation,
    ) -> Result<Option<LatheFileLocation>, String> {
        self.lathe
            .require(LatheCapability::WorkspaceWrite)
            .map_err(|error| error.to_string())?;
        if !self.lathe.running_command {
            return Err(
                "files can only be created, copied, moved or deleted while handling \
                 something the user did: a command, a view event or a status item click"
                    .into(),
            );
        }
        operation.validate().map_err(|error| error.to_string())?;
        let Some(ui) = self.host.lathe_ui() else {
            return Err("changing files is not available here".to_string());
        };
        let window = self.lathe.workspace_window();
        self.on_main_thread(async move |cx| ui.file_operation(operation, window, cx).await)
            .await
            .map_err(|error| format!("{error:#}"))
    }

    async fn created(
        &mut self,
        operation: LatheFileOperation,
    ) -> wasmtime::Result<Result<wit::FileLocation, String>> {
        Ok(self.file_operation(operation).await.and_then(|location| {
            location
                .map(to_wit_location)
                .ok_or_else(|| "the operation reported no location".to_string())
        }))
    }
}

fn to_wit_location(location: LatheFileLocation) -> wit::FileLocation {
    wit::FileLocation {
        abs_path: location.abs_path,
        path: location.path,
        folder: location.folder,
    }
}

fn to_wit_change(change: LatheFileChange) -> wit::FileChange {
    wit::FileChange {
        location: to_wit_location(change.location),
        kind: match change.kind {
            LatheFileChangeKind::Created => wit::FileChangeKind::Created,
            LatheFileChangeKind::Changed => wit::FileChangeKind::Changed,
            LatheFileChangeKind::Deleted => wit::FileChangeKind::Deleted,
        },
    }
}

impl wit::Host for WasmState {
    async fn read_file(
        &mut self,
        path: String,
    ) -> wasmtime::Result<Result<wit::FileContent, String>> {
        if let Err(error) = self.lathe.require(LatheCapability::WorkspaceRead) {
            return Ok(Err(error.to_string()));
        }
        let Some(ui) = self.host.lathe_ui() else {
            return Ok(Err("files are not available here".to_string()));
        };
        let window = self.lathe.workspace_window();
        let content = self
            .on_main_thread(async move |cx| ui.read_file(path, window, cx).await)
            .await;
        Ok(content
            .map(|content| wit::FileContent {
                location: to_wit_location(content.location),
                text: content.text,
                version: content.version,
                dirty: content.dirty,
            })
            .map_err(|error| format!("{error:#}")))
    }

    async fn find_files(
        &mut self,
        glob: String,
        limit: u32,
    ) -> wasmtime::Result<Result<Vec<wit::FileLocation>, String>> {
        if let Err(error) = self.lathe.require(LatheCapability::WorkspaceRead) {
            return Ok(Err(error.to_string()));
        }
        let limit = match validate_limit(limit)
            .and_then(|limit| WorkspaceGlobs::new(std::slice::from_ref(&glob)).map(|_| limit))
        {
            Ok(limit) => limit,
            Err(error) => return Ok(Err(error.to_string())),
        };
        let Some(ui) = self.host.lathe_ui() else {
            return Ok(Err("files are not available here".to_string()));
        };
        let window = self.lathe.workspace_window();
        let files = self
            .on_main_thread(async move |cx| ui.find_files(glob, limit, window, cx))
            .await;
        Ok(files
            .map(|files| files.into_iter().map(to_wit_location).collect())
            .map_err(|error| format!("{error:#}")))
    }

    async fn search_text(
        &mut self,
        query: String,
        options: wit::SearchOptions,
        limit: u32,
    ) -> wasmtime::Result<Result<wit::SearchResults, String>> {
        if let Err(error) = self.lathe.require(LatheCapability::WorkspaceRead) {
            return Ok(Err(error.to_string()));
        }
        let options = LatheSearchOptions {
            regex: options.regex,
            case_sensitive: options.case_sensitive,
            whole_word: options.whole_word,
            include_ignored: options.include_ignored,
            include_globs: options.include_globs,
            exclude_globs: options.exclude_globs,
        };
        let checked = validate_limit(limit).and_then(|limit| {
            if query.is_empty() {
                bail!("the search query is empty");
            }
            validate_search_globs(&options.include_globs)?;
            validate_search_globs(&options.exclude_globs)?;
            Ok(limit)
        });
        let limit = match checked {
            Ok(limit) => limit,
            Err(error) => return Ok(Err(error.to_string())),
        };
        let Some(ui) = self.host.lathe_ui() else {
            return Ok(Err("search is not available here".to_string()));
        };
        let window = self.lathe.workspace_window();
        let results = self
            .on_main_thread(async move |cx| ui.search_text(query, options, limit, window, cx).await)
            .await;
        Ok(results
            .map(|results| wit::SearchResults {
                matches: results
                    .matches
                    .into_iter()
                    .map(|found| wit::SearchMatch {
                        location: to_wit_location(found.location),
                        range: super::lathe::lathe::extension::buffers::ByteRange {
                            start: found.range.start as u64,
                            end: found.range.end as u64,
                        },
                        line: found.line,
                        column: found.column,
                        line_text: found.line_text,
                    })
                    .collect(),
                limit_reached: results.limit_reached,
            })
            .map_err(|error| format!("{error:#}")))
    }

    async fn apply_edit(
        &mut self,
        edits: Vec<wit::FileEdit>,
        save: bool,
    ) -> wasmtime::Result<Result<(), String>> {
        if let Err(error) = self.lathe.require(LatheCapability::WorkspaceWrite) {
            return Ok(Err(error.to_string()));
        }
        // Like starting agent threads: an extension only edits other files
        // while handling something the user did, never on its own.
        if !self.lathe.running_command {
            return Ok(Err(
                "files can only be edited while handling something the user did: \
                 a command, a view event or a status item click"
                    .into(),
            ));
        }
        let edits = edits
            .into_iter()
            .map(|file| LatheFileEdit {
                path: file.path,
                version: file.version,
                edits: file
                    .edits
                    .into_iter()
                    .map(|edit| {
                        (
                            edit.range.start as usize..edit.range.end as usize,
                            edit.text,
                        )
                    })
                    .collect(),
            })
            .collect::<Vec<_>>();
        if let Err(error) = validate_file_edits(&edits) {
            return Ok(Err(error.to_string()));
        }
        let Some(ui) = self.host.lathe_ui() else {
            return Ok(Err("editing files is not available here".to_string()));
        };
        let window = self.lathe.workspace_window();
        let result = self
            .on_main_thread(async move |cx| ui.apply_edit(edits, save, window, cx).await)
            .await;
        Ok(result.map_err(|error| format!("{error:#}")))
    }

    async fn create_file(
        &mut self,
        path: String,
        text: String,
        overwrite: bool,
    ) -> wasmtime::Result<Result<wit::FileLocation, String>> {
        self.created(LatheFileOperation::CreateFile {
            path,
            text,
            overwrite,
        })
        .await
    }

    async fn create_folder(
        &mut self,
        path: String,
    ) -> wasmtime::Result<Result<wit::FileLocation, String>> {
        self.created(LatheFileOperation::CreateFolder { path })
            .await
    }

    async fn copy_file(
        &mut self,
        source: String,
        target: String,
        overwrite: bool,
    ) -> wasmtime::Result<Result<wit::FileLocation, String>> {
        self.created(LatheFileOperation::CopyFile {
            source,
            target,
            overwrite,
        })
        .await
    }

    async fn rename_path(
        &mut self,
        source: String,
        target: String,
        overwrite: bool,
    ) -> wasmtime::Result<Result<wit::FileLocation, String>> {
        self.created(LatheFileOperation::Rename {
            source,
            target,
            overwrite,
        })
        .await
    }

    async fn delete_path(
        &mut self,
        path: String,
        mode: wit::DeleteMode,
    ) -> wasmtime::Result<Result<(), String>> {
        let operation = LatheFileOperation::Delete {
            path,
            permanently: matches!(mode, wit::DeleteMode::Permanently),
        };
        Ok(self.file_operation(operation).await.map(|_| ()))
    }

    async fn watch_files(&mut self, globs: Vec<String>) -> wasmtime::Result<Result<(), String>> {
        Ok(watch_files(&mut self.lathe, globs).map_err(|error| error.to_string()))
    }
}

fn watch_files(state: &mut LatheState, globs: Vec<String>) -> Result<()> {
    if !state.initializing {
        bail!("on_files_changed can only be called while the extension initializes");
    }
    if globs.is_empty() {
        bail!("on_files_changed needs at least one glob");
    }
    if globs.len() > MAX_WATCH_GLOBS {
        bail!(
            "on_files_changed takes up to {MAX_WATCH_GLOBS} globs, got {}",
            globs.len()
        );
    }
    WorkspaceGlobs::new(&globs)?;
    // No capability check: revoking `workspace:read` reloads the extension,
    // and failing here would break its startup. Dispatch checks the grant.
    state.file_watch_globs = Some(globs);
    Ok(())
}

/// Tells the extension which watched files changed. Does nothing for
/// extensions that don't implement `workspace-handler`.
pub(super) async fn dispatch_files_changed(
    store: &mut Store<WasmState>,
    changes: Vec<LatheFileChange>,
    truncated: bool,
) -> Result<()> {
    let Some(handler) = store.data_mut().lathe.workspace_handler.take() else {
        return Ok(());
    };
    let changes = changes.into_iter().map(to_wit_change).collect::<Vec<_>>();
    let result = handler
        .lathe_extension0_2_0_workspace_handler()
        .call_on_files_changed(&mut *store, &changes, truncated)
        .await;
    store.data_mut().lathe.workspace_handler = Some(handler);
    result
        .map_err(anyhow::Error::from)?
        .map_err(|error| anyhow!(error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use LatheFileChangeKind::*;

    #[test]
    fn test_change_kind_merging() {
        assert_eq!(Created.then(Changed), Some(Created));
        assert_eq!(Created.then(Deleted), None);
        assert_eq!(Deleted.then(Created), Some(Changed));
        assert_eq!(Changed.then(Deleted), Some(Deleted));
        assert_eq!(Changed.then(Changed), Some(Changed));
    }

    fn change(path: &str, kind: LatheFileChangeKind) -> LatheFileChange {
        LatheFileChange {
            location: LatheFileLocation {
                abs_path: format!("/root/{path}"),
                path: path.into(),
                folder: "/root".into(),
            },
            kind,
        }
    }

    #[test]
    fn test_pending_file_changes() {
        let mut pending = PendingFileChanges::default();
        assert!(pending.is_empty());
        pending.push(change("b.rs", Created));
        pending.push(change("b.rs", Changed));
        pending.push(change("a.rs", Created));
        pending.push(change("a.rs", Deleted));
        pending.push(change("c.rs", Changed));
        let (changes, truncated) = pending.into_batch();
        assert!(!truncated);
        assert_eq!(
            changes,
            vec![change("b.rs", Created), change("c.rs", Changed)]
        );

        let mut pending = PendingFileChanges::default();
        for index in 0..MAX_FILE_CHANGES + 5 {
            pending.push(change(&format!("{index:05}.rs"), Changed));
        }
        // A file already listed still merges once the batch is full.
        pending.push(change("00000.rs", Deleted));
        let (changes, truncated) = pending.into_batch();
        assert!(truncated);
        assert_eq!(changes.len(), MAX_FILE_CHANGES);
        assert_eq!(changes[0], change("00000.rs", Deleted));
    }

    #[test]
    fn test_workspace_globs() {
        let globs = |globs: &[&str]| {
            WorkspaceGlobs::new(
                &globs
                    .iter()
                    .map(|glob| glob.to_string())
                    .collect::<Vec<_>>(),
            )
            .unwrap()
        };
        let toml = globs(&["src/*.toml"]);
        assert!(toml.is_match("src/a.toml"));
        assert!(!toml.is_match("src/a/b.toml"));
        let rust = globs(&["**/*.rs"]);
        assert!(rust.is_match("main.rs"));
        assert!(rust.is_match("crates/foo/src/main.rs"));
        // A plain path is a glob like any other, not a prefix or suffix.
        assert!(!globs(&["src"]).is_match("src/main.rs"));
        assert!(!globs(&["main.rs"]).is_match("crates/foo/src/main.rs"));
        assert!(globs(&["src/**"]).is_match("src/a/b.rs"));
        // `\\` escapes everywhere.
        assert!(globs(&["\\*.rs"]).is_match("*.rs"));
        assert!(!globs(&["\\*.rs"]).is_match("a.rs"));
        assert!(WorkspaceGlobs::new(&["[".to_string()]).is_err());
    }

    #[test]
    fn test_validate_file_edits() {
        let edit = |path: &str| LatheFileEdit {
            path: path.into(),
            version: None,
            edits: vec![(0..0, "x".into())],
        };
        assert!(validate_file_edits(&[edit("a.rs")]).is_ok());
        assert!(validate_file_edits(&[]).is_err());
        assert!(validate_file_edits(&[edit("")]).is_err());
        assert!(validate_file_edits(&vec![edit("a.rs"); MAX_EDITED_FILES + 1]).is_err());
    }

    #[test]
    fn test_validate_file_operations() {
        assert!(
            LatheFileOperation::CreateFile {
                path: "a.rs".into(),
                text: String::new(),
                overwrite: false,
            }
            .validate()
            .is_ok()
        );
        assert!(
            LatheFileOperation::CreateFile {
                path: "a.rs".into(),
                text: "x".repeat(MAX_FILE_BYTES + 1),
                overwrite: false,
            }
            .validate()
            .is_err()
        );
        assert!(
            LatheFileOperation::Rename {
                source: "a.rs".into(),
                target: String::new(),
                overwrite: false,
            }
            .validate()
            .is_err()
        );
        assert!(
            LatheFileOperation::Delete {
                path: String::new(),
                permanently: false,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn test_watch_files_rules() {
        let mut state = LatheState::default();
        assert!(watch_files(&mut state, vec!["**/*.rs".into()]).is_err());
        state.initializing = true;
        assert!(watch_files(&mut state, Vec::new()).is_err());
        assert!(watch_files(&mut state, vec!["[".into()]).is_err());
        assert!(watch_files(&mut state, vec!["**/*.rs".into()]).is_ok());
        assert_eq!(state.file_watch_globs, Some(vec!["**/*.rs".to_string()]));
    }
}
