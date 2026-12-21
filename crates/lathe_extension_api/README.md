# lathe_extension_api

Lathe-only APIs for [Lathe](https://github.com/paterschris/lathe) extensions.
Use it together with `zed_extension_api` (0.6 or newer): your extension stays
a normal Zed extension and gains commands, buffer access, buffer events and a
little UI when it runs in Lathe.

```toml
[dependencies]
lathe_extension_api = "0.1"
zed_extension_api = "0.7"
```

```rust
use zed_extension_api as zed;

struct InsertDate;

impl zed::Extension for InsertDate {
    fn new() -> Self {
        lathe_extension_api::register_command("insert-date", "Insert Date", || {
            let Some(buffer) = lathe_extension_api::active_buffer()? else {
                return Ok(());
            };
            buffer.edit(buffer.selections.iter().map(|range| (range.clone(), "2026-11-05".into())))
        })
        .expect("registering insert-date");
        InsertDate
    }
}

zed::register_extension!(InsertDate);
```

## extension.toml

An extension that uses this crate only works in Lathe, and must list the
permissions it needs. Put both keys above the first `[table]`.

```toml
requires = ["lathe"]
lathe_capabilities = ["buffer:read", "buffer:write"]
```

Lathe asks the user to allow these when the extension is installed, and users
can revoke them at any time. A call that needs a capability the extension did
not declare, or the user did not allow, returns an error.

| Capability | Allows |
|---|---|
| `buffer:read` | `active_buffer()`: text, path, language and selections |
| `buffer:write` | `ActiveBuffer::edit`, `ActiveBuffer::select` |
| `events:open` | receiving `BufferEvent::Opened` |
| `events:save` | receiving `BufferEvent::Saved` |
| `events:change` | receiving `BufferEvent::Changed` (after typing pauses) |
| `ui:status` | `set_status_text`, `show_notification` |
| `ui:prompt` | `prompt_input`, `quick_pick` (only while a command runs) |
| `tasks:spawn` | `spawn_task`: run a command in a terminal tab |
| `diagnostics:read` | `list_diagnostics`, `on_diagnostics_changed` (API 0.2) |
| `agent:threads` | `start_agent_thread` (API 0.2) |
| `workspace:read` | `read_file`, `find_files`, `search_text`, `on_files_changed` (API 0.2) |
| `workspace:write` | `apply_edit` (only while handling something the user did; API 0.2) |
| `workspace:manage` | `create_file`, `create_folder`, `copy_file`, `rename_path`, `delete_path` (only while handling something the user did; API 0.2) |

## API

- `register_command(id, title, handler)`: call from `zed::Extension::new`.
  Shown in the command palette as `<Extension Name>: <title>`; bind it with
  `["extension::RunCommand", { "extension_id": "...", "command": "..." }]`.
- `active_buffer() -> Option<ActiveBuffer>`: the file the command was run
  from, or the file an event is about. Offsets are UTF-8 byte offsets.
- `ActiveBuffer::edit(edits)`: one undoable change; ranges must not overlap.
  Edits against a snapshot that is no longer current are rejected, so read
  again with `active_buffer()` and retry.
- `ActiveBuffer::select(ranges)`: commands only.
- `on_buffer_event(handler)`: receives the events you declared. Handlers get
  two seconds; a handler that runs longer is stopped, and after three in a
  row the extension's events are paused until it is reinstalled or rebuilt.
- `set_status_text`, `show_notification`, `prompt_input`, `quick_pick`.
- `spawn_task(&TaskSpec)`: runs a command as a Lathe task and returns as soon
  as it starts, so it is safe from event handlers. A task with the same label
  as one still running waits for it, then reuses its terminal.
- `extension_settings_json()`: your extension's section of
  `"extension_settings": { "<id>": ... }`, as JSON. Needs no capability.
  Resolved for the file the command or event is about: a trusted project's
  `.zed/settings.json` overrides the user's settings for its own files;
  untrusted projects' settings are never seen.
- `ActiveBuffer::abs_path` / `worktree_root`: absolute locations for files on
  this machine, for building command lines.

## Views (API 0.2, alpha)

0.2 is an alpha: try it with `lathe_extension_api = "=0.2.0-alpha.7"`. It can
still change between alphas, and an extension built against one alpha may
need rebuilding for the next. It needs Lathe 1.20 beta or newer; 0.1 stays
the stable choice.

0.2 adds views: a small UI the extension describes and Lathe draws with its
own components, so it follows the theme. It needs the `ui:views` capability.

```rust
use lathe_extension_api::{TextStyle, Tone, ViewBuilder, ViewEvent};

let mut view = ViewBuilder::column();
view.text("Results", TextStyle::Heading)
    .text_input("filter", "", Some("Filter"))
    .checkbox("hidden", "Show hidden", false)
    .scrolling(|list| {
        list.list_item("a", "first.rs", Some("2 KB"))
            .list_item("b", "second.rs", None);
    })
    .badge("2", Tone::Accent);
lathe_extension_api::update_view("results", &view.build())?;

lathe_extension_api::on_view_event(|view_id, element_id, event| {
    match event {
        ViewEvent::Clicked => { /* a button or list item */ }
        ViewEvent::Toggled(on) => { /* a checkbox, or a tree item's arrow */ }
        ViewEvent::InputChanged(text) => { /* sent after typing pauses */ }
        ViewEvent::Submitted(text) => { /* Enter in a text input */ }
        ViewEvent::MenuChosen(entry) => { /* a list item's right-click menu */ }
        ViewEvent::Selected(value) => { /* a dropdown option */ }
    }
    Ok(())
});
```

- Nodes: column, row, scroll, text (with a style and a theme color), button,
  list item (selected, disabled, indent, an expand arrow for trees, and a
  right-click menu via `.menu(...)`), text input, checkbox, select
  (dropdown), progress (bar or spinner), markdown, badge, icon, divider,
  spacer, virtual list, and image.
- Each update replaces the whole view. `remove_view` forgets it.
- Ids of buttons, list items, inputs, checkboxes, selects and virtual lists
  must be unique within a view. Lathe refuses views that are malformed or
  too big (2,000 nodes, nesting 16 deep, 32 views per extension).
- While the user is typing in an input, a new value from the extension
  doesn't overwrite what they've typed.
- Markdown links open only for `http`, `https` and `mailto`.
- A scroll area scrolls sideways too, so long rows aren't cut off.

### Images

An image node shows SVG, PNG, JPEG or WebP bytes, for example a diagram a
tool rendered (new in 0.2.0-alpha.6):

```rust
view.image(svg_bytes, ImageFormat::Svg, Some("Sequence diagram"));
```

- It's drawn at its own size, shrunk to fit the width it's given and keeping
  its shape. As a direct child of a scroll it keeps its full size and the user
  scrolls to see all of it.
- Lathe decodes an image once and redraws it only when its bytes change, so
  sending the same image with every update is cheap. While a changed image
  decodes, the old one stays on screen.
- The images in a view can add up to 8 MB. When an image can't be decoded,
  Lathe shows its alt text, or the error if there's none.
- An extension that uses images won't load in a Lathe build from before them.
  Extensions built with earlier alphas keep working.

### Long lists

A virtual list holds up to 1,000,000 rows without sending them. Lathe asks
for the rows on screen, at most 100 at a time, and keeps them until you
change the list's `revision`:

```rust
view.virtual_list("files", files.len() as u32, revision);

lathe_extension_api::on_provide_rows(|_view_id, _list_id, start, count| {
    Ok((start..(start + count).min(total))
        .map(|index| lathe_extension_api::list_row(&format!("file-{index}"), "name.rs", None))
        .collect())
});
```

Row events use the row's id as the element id, so keep row ids distinct
from the view's other ids.

### Where UI appears

A CSV preview, start to finish:

```rust
lathe_extension_api::register_preview("csv", "CSV Preview", &[".csv"])?;

fn draw(view_id: &str) -> lathe_extension_api::Result<()> {
    let Some(buffer) = lathe_extension_api::active_buffer()? else { return Ok(()) };
    let mut view = ViewBuilder::column();
    view.text(&format!("{} rows", buffer.text.lines().count()), TextStyle::Heading);
    lathe_extension_api::update_view(view_id, &view.build())
}

lathe_extension_api::on_surface_event(|event| match event {
    SurfaceEvent::PreviewOpened(file) => draw(&file.view_id),
    SurfaceEvent::PreviewChanged(view_id) => draw(view_id),
    _ => Ok(()),
});
```

- `register_preview(id, title, suffixes)` adds a file preview. Users open
  it from the button in the editor's toolbar or the command palette
  ("<Extension Name>: <title>") on a matching file, and it shows in a tab
  beside the editor, which stays open for editing. Each preview arrives as
  `SurfaceEvent::PreviewOpened` with a view id to fill in. Edits to the file
  arrive as `PreviewChanged` once typing pauses (your own edits don't). In
  both, `active_buffer()` returns the file (with `buffer:read`). Closing the
  tab sends `PreviewClosed` and Lathe drops the view. Open previews come back
  after a restart, once your extension has loaded.
- `register_panel(id, title, icon, dock)` adds a dock panel showing the
  view with the same id. It gets a dock button of its own on the side you
  ask for, and users can move it to another dock. Users open it from that
  button or the palette ("<Extension Name>: Toggle <title>"), and can
  combine it with other extension panels, which makes them tabs of one
  panel. Its view gets `ViewShown` when the panel opens and `ViewHidden`
  when it closes or another tab is picked, so you can skip work while
  nobody's looking.
- Both are called from `zed::Extension::new`. Registering always works;
  they only appear while the user allows `ui:views`.
- `set_status_item(Some(&StatusItem { .. }))` puts a clickable item in the
  status bar (needs `ui:status`). Clicks arrive as
  `SurfaceEvent::StatusItemClicked`.
- `on_surface_event` also gets `ViewShown` and `ViewHidden`, so you can do
  work only while someone is looking.
- `on_file_event` hears files come and go, at two levels (needs
  `events:open`):
  - **Tabs:** `TabOpened` when the first editor tab showing a file appears,
    `TabClosed` when the last one closes. Moving a tab sends neither. Use
    these to follow what the user has open; during `TabOpened`,
    `active_buffer()` returns the file.
  - **Buffers:** `BufferClosed` is the other end of `BufferEvent::Opened`.
    Lathe also loads files nobody has a tab for (go to definition, search,
    language servers) and can keep one loaded after its tabs close.
  - When your extension loads, it gets `Opened` and `TabOpened` for what's
    already open, so lists built from them start out complete.
- `open_location(path, line, column)` opens a file (absolute, or relative to
  a folder in the window) with 1-based line and column. It only works while
  handling something the user did: a command, a view event or a status item
  click.

## Decorations (API 0.2, alpha)

Highlights, underlines, gutter marks and short end-of-line messages in the
editor. They're anchored to the text, so they move with edits, and every
editor showing the file draws them. Needs `ui:decorations` (and `buffer:read`
to get the buffer).

```rust
use lathe_extension_api::{DecorationStyle, Tone, decoration};

let Some(buffer) = lathe_extension_api::active_buffer()? else { return Ok(()) };
let todos = buffer
    .text
    .match_indices("TODO")
    .map(|(start, found)| {
        decoration(start..start + found.len(), DecorationStyle::WavyUnderline, Tone::Warning, Some("todo"))
    })
    .collect::<Vec<_>>();
buffer.set_decorations("todos", &todos)?;
```

Each call replaces the layer you name; an empty list clears it. Limits:
5,000 decorations per layer, 8 layers per file, 200-character messages.
Decorating doesn't use up the snapshot, so you can still edit afterwards.

## Diagnostics (API 0.2, alpha)

Read the errors, warnings and hints language servers report, for every file
in the folders open in Lathe (not only open tabs), and hear when they change.
Needs `diagnostics:read`. New in 0.2.0-alpha.2; Lathe 1.28 and older won't
load an extension that declares it.

```rust
use lathe_extension_api::Severity;

// Call this from `Extension::new`, like `register_command`. Pass server
// names (from `[language_servers.*]` in an extension.toml, or e.g.
// "rust-analyzer") to read only theirs, or nothing for every server.
lathe_extension_api::on_diagnostics_changed(|servers| {
    if !servers.iter().any(|server| server == "my-linter") {
        return Ok(());
    }
    for file in lathe_extension_api::list_diagnostics(&["my-linter"])? {
        let errors = file
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == Severity::Error)
            .count();
        // file.path, file.abs_path, file.project, file.server ...
    }
    Ok(())
})?;
```

Lines and columns are 1-based. Columns count UTF-16 code units, the way
language servers do, which matches `open_location`'s byte columns on ASCII
lines. `list_diagnostics` fails rather than return more than 20,000
diagnostics; name fewer servers then.

Changes are batched: the handler runs once things settle for half a second
(or two seconds into a burst that doesn't settle), with the names of the
servers whose diagnostics changed. It gets two seconds from when it starts,
like file event handlers. A handler that runs out of time is stopped and
the extension reloaded, and the reloaded extension gets the changes it
missed. Timing out three times in a row pauses the extension's events. Waiting for a command of yours that's still running
doesn't count, and changes that arrive meanwhile come in one later call.

`execute_language_server_command` sends `workspace/executeCommand` to your
extension's own language servers, those under `[language_servers.*]` in its
`extension.toml`. It needs no capability. Only servers your extension started
get the command, even if another server has the same name.

## Workspace (API 0.2, alpha)

Work with files beyond the one a command or event is about: read them, find
them, search them, edit several at once, and hear when they change on disk.
Reading, finding, searching and watching need `workspace:read`; editing
needs `workspace:write`. New in 0.2.0-alpha.4; older Lathe builds won't load
an extension that declares either.

```rust
use lathe_extension_api::{FileEdit, SearchOptions};

// In a command or view event handler:
let results = lathe_extension_api::search_text(
    "TODO",
    &SearchOptions {
        regex: false,
        case_sensitive: true,
        whole_word: true,
        include_ignored: false,
        include_globs: vec!["**/*.rs".into()],
        exclude_globs: Vec::new(),
    },
    1_000,
)?;
let mut edits = Vec::new();
for path in ["src/a.rs", "src/b.rs"] {
    let file = lathe_extension_api::read_file(path)?;
    if let Some(start) = file.text.find("TODO") {
        edits.push(FileEdit {
            path: path.into(),
            version: Some(file.version),
            edits: vec![(start..start + 4, "DONE".into())],
        });
    }
}
lathe_extension_api::apply_edit(&edits, false)?;
```

- **Which files.** Paths are absolute, or relative to a folder open in the
  window the user is working in, and must be inside a folder open in a Lathe
  window on this machine. Files covered by the `private_files` setting (like
  `.env`), `..`, and symlinks that lead outside the folder or to a private
  file are refused. Reading, searching, editing and copying also refuse
  files with more than one name (hard links), since their other names could
  be private or elsewhere. Renaming and deleting one is allowed: that
  changes only the name you gave, never the file's contents or its other
  names. Some package managers, pnpm first among them, hard-link
  everything they install in `node_modules`, so expect reads of those
  files to be refused.
  Remote projects aren't covered yet. Results give each file's
  `abs_path`, its `path` within its folder, and the `folder`.
- **`read_file(path)`** returns the text with `\n` line endings, a
  `version`, and whether it has unsaved changes. A file open in Lathe is read
  with those changes; any other file comes from disk without opening it. Up
  to 10 MB, UTF-8 only.
- **`find_files(glob, limit)`** lists files in the window's folders whose
  path matches, leaving out git-ignored and private files. Up to 10,000.
- **`search_text(query, options, limit)`** runs Lathe's project search on
  the window's folders. Each match has a byte range into the file's text (as
  `read_file` returns it), a 1-based line, a 1-based UTF-16 column, and the
  line's text (cut to 500 characters). Up to 10,000; `limit_reached` says
  there were more. Files with more than one name are left out without
  saying so: counting them would reveal what they hold, one search at a
  time. `read_file` on one fails with a clear error. Big projects can take a while, so search from a command
  or view event, not an event handler, which gets two seconds.
- **`apply_edit(edits, save)`** changes up to 100 files at once, all or
  nothing: if any path is refused, any `version` is stale or any range is
  invalid, no file changes. Each file's edits are one undo step there. With
  `save` the files are saved; without it they keep unsaved changes and open
  in background tabs, so the user sees them. It only works while handling
  something the user did, like `open_location`. The files must exist; create
  new ones with `create_file`.
- **Creating, copying, moving and deleting** (new in 0.2.0-alpha.5) need
  `workspace:manage`, a capability of their own so users are asked again
  before an extension can delete or move files. They follow the same path
  rules and, like `apply_edit`, only work while handling something the user
  did. Both paths of a copy must be in one Lathe window's folders, and a
  move must stay within one open folder. Something already at the path a file is created, copied
  or moved to is refused unless you pass `overwrite`, and even then only a
  file without unsaved changes is replaced, never a folder. Files Lathe
  doesn't scan (`file_scan_exclusions`), such as those in `.git`, are
  refused however the path reaches them. A relative path that's in several
  open folders is refused, so use an absolute path. A relative path to
  something new is placed in the folder holding the nearest existing folder
  above it; when several open folders do, it's refused too.
  - **`create_file(path, text, overwrite)`** creates a file and any missing
    folders above it. Up to 10 MB of text.
  - **`create_folder(path)`** creates a folder and any missing folders above
    it; one already there is fine.
  - **`copy_file(source, target, overwrite)`** copies a file, creating any
    missing folders above `target`. Folders are refused.
  - **`rename_path(source, target, overwrite)`** renames or moves a file or
    folder within its open folder. Open tabs follow and keep their unsaved
    changes. A replaced file goes to the trash once the move is done, and
    stays where it was if the move fails. A folder holding private files is refused, as
    is a move that changes whether Lathe scans something in the folder, or
    moving a folder into itself.
  - **`delete_path(path, mode)`** deletes a file or folder with everything in
    it, `DeleteMode::Trash` to the system trash or `DeleteMode::Permanently`
    for good. It's refused when anything it would delete has unsaved changes
    or is private. A folder holding one Lathe doesn't scan, such as a nested
    repository's `.git`, can only go to the trash. A symlink is deleted
    itself, not what it points to.
- **`on_files_changed(globs, handler)`** (from `Extension::new`) hears about
  files created, changed or deleted on disk, by Lathe or anything else, in
  every folder open in Lathe, whose path within its folder matches one of up
  to 32 globs. Git-ignored and private files are left out. Changes come in
  batches once they pause for 300 ms (two seconds into a burst that doesn't
  settle), merged per file. A batch lists up to 1,000 files; past that the
  handler's second argument is `true`, so look again at what you track. The
  handler gets two seconds and follows the same timeout rules as
  diagnostics handlers. It can read files, but not edit them.

## Agent threads (API 0.2, alpha)

Hand a task to an agent: `start_agent_thread(title, prompt)` asks the user
which agent to use (Lathe's own, or one of their external agents, the same
picker as reviewing a pull request with an agent), then opens a new thread
with it that starts with `prompt`. Needs `agent:threads`. New in
0.2.0-alpha.3; older Lathe builds won't load an extension that declares it.

```rust
// In a view event or command handler:
lathe_extension_api::start_agent_thread(
    "Fix the failing test",
    "Run `cargo test -p parser` and fix what fails. Don't commit.",
)?;
```

The picker names your extension and the title, and nothing starts if the user
dismisses it. Like `open_location`, it only works while handling something the
user did, and the picker opens in the window where they did it, even if they
have switched windows since. Titles are up to 100 characters, prompts up to 100,000. Put
everything the agent needs in the prompt: it starts with nothing else.

## Pull requests (API 0.2, alpha)

Open a pull request in Lathe's pull request view, scrolled to a changed file
and line once its diff loads. Lathe finds the host from the remotes of the
repository holding `folder`, an absolute path such as one of
`window_folders()`. Needs no capability. New in 0.2.0-alpha.7; older Lathe
builds won't load an extension that uses it.

```rust
// In a view event or command handler:
lathe_extension_api::open_pull_request(
    "/Users/me/code/app",
    67,
    Some("src/parser.rs"),
    Some(120),
)?;
```

`line` is 1-based, in the pull request's version of the file. The diff only
holds the changed parts of most files, so a line outside them scrolls to the
nearest line it shows. A file the pull request doesn't change gets a notice
instead. Like `open_location`, it only works while handling something the user
did, and opens in the window where they did it.

## Panels and windows (API 0.2, alpha)

A panel is one view shared by every Lathe window. To show something per
folder (a project's issues, its setup), draw it for `window_folders()`, the
absolute paths of the folders open in the window the user is working in, and
redraw when the user switches windows:

```rust
lathe_extension_api::on_window_changed(|| {
    let folders = lathe_extension_api::window_folders()?;
    lathe_extension_api::update_view("main", &draw_for(&folders))
});
```

A window that isn't active keeps showing what the panel last drew while it
was, so each window shows its own folders. Window changes are sent to
extensions that registered a panel. Both need `ui:views`. New in
0.2.0-alpha.3.

## Testing

The wasm exports are only compiled for `wasm32`, so `cargo test` runs your
extension's own unit tests natively. Build and package the extension with
Lathe's extension CLI (`zed-extension`, package `extension_cli`).

## Sharing your extension

Three ways, from least to most setup:

- **Archive URL.** Package it with `zed-extension`, host the `.tar.gz`
  anywhere, and send people the link. They paste it into the search box on
  Lathe's Extensions page.
- **Git URL.** People paste your repository's URL into the same box. Lathe
  clones and builds it, which needs Rust on their machine.
- **The Lathe registry.** Open a pull request to
  [lathe-extensions](https://github.com/paterschris/lathe-extensions). The
  maintainer reviews it, and once it's merged your extension shows up on
  everyone's Extensions page. The steps are in its
  [CONTRIBUTING.md](https://github.com/paterschris/lathe-extensions/blob/main/CONTRIBUTING.md).

Every way asks the user to allow your `lathe_capabilities` before installing.
