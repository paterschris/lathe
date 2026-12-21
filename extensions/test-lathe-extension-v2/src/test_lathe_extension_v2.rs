use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use lathe_extension_api::{
    DecorationStyle, DockSide, ImageFormat, StatusItem, SurfaceEvent, TextStyle, Tone, ViewBuilder,
    ViewEvent,
};

const FILE_COUNT: u32 = 250;
use zed_extension_api as zed;

struct TestLatheExtensionV2;

#[derive(Default)]
struct State {
    count: u32,
    filter: String,
    submitted: Option<String>,
    show_hidden: bool,
    menu_choice: Option<String>,
    sort: Option<String>,
    shown: bool,
    /// What happened when the extension tried to open a file from a
    /// `view-shown` event, which is not something the user did.
    open_from_event: Option<String>,
}

fn counter_view(state: &State) -> lathe_extension_api::View {
    let mut view = ViewBuilder::column();
    view.text("Counter", TextStyle::Heading)
        .text(&format!("Clicked {} times", state.count), TextStyle::Body)
        .nested(true, |row| {
            row.button("increment", "Add One", Some("plus"))
                .button("open", "Open main.rs", None)
                .spacer()
                .badge(&state.count.to_string(), Tone::Accent);
        })
        .text_input("filter", &state.filter, Some("Filter"))
        .checkbox("hidden", "Show hidden", state.show_hidden)
        .list_item("todo", "A TODO", None)
        .menu(&[("done", "Mark Done"), ("skip", "Skip")])
        .select(
            "sort",
            &[("name", "Name"), ("size", "Size")],
            state.sort.as_deref(),
        )
        .progress(None, Some("Working"))
        .virtual_list("files", FILE_COUNT, 0)
        .markdown("**Bold** and [a link](https://lathe-ide.com)")
        .image(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="2"/>"#.to_vec(),
            ImageFormat::Svg,
            Some("A box"),
        )
        .toned_text(
            &format!(
                "filter={} submitted={} hidden={} menu={} sort={} shown={} open_from_event={}",
                state.filter,
                state.submitted.as_deref().unwrap_or("-"),
                state.show_hidden,
                state.menu_choice.as_deref().unwrap_or("-"),
                state.sort.as_deref().unwrap_or("-"),
                state.shown,
                state.open_from_event.as_deref().unwrap_or("-"),
            ),
            TextStyle::Muted,
            Tone::Neutral,
        );
    view.build()
}

/// A preview of the file being opened or changed, which `active_buffer()`
/// returns during those events.
fn preview_view(view_id: &str, title: &str) -> lathe_extension_api::Result<()> {
    let rows = lathe_extension_api::active_buffer()?
        .map(|buffer| buffer.text.lines().count().to_string())
        .unwrap_or_else(|| "-".into());
    let mut view = ViewBuilder::column();
    view.text(&format!("{title} {rows} rows"), TextStyle::Body);
    lathe_extension_api::update_view(view_id, &view.build())
}

impl zed::Extension for TestLatheExtensionV2 {
    fn new() -> Self {
        let state = Rc::new(RefCell::new(State::default()));

        lathe_extension_api::register_panel("counter", "Counter", Some("plus"), DockSide::Right)
            .expect("registering the counter panel");
        lathe_extension_api::register_preview("csv", "CSV Preview", &[".csv", ".tsv"])
            .expect("registering the csv preview");

        // A 0.1 API call from a 0.2 extension.
        lathe_extension_api::register_command("show-counter", "Show Counter", {
            let state = state.clone();
            move || {
                lathe_extension_api::set_status_item(Some(&StatusItem {
                    label: "Counter".into(),
                    icon: Some("plus".into()),
                    tooltip: Some("Open the counter".into()),
                    tone: Tone::Accent,
                }))?;
                lathe_extension_api::update_view("counter", &counter_view(&state.borrow()))
            }
        })
        .expect("registering show-counter");

        lathe_extension_api::register_command("hide-counter", "Hide Counter", || {
            lathe_extension_api::set_status_item(None)?;
            lathe_extension_api::remove_view("counter")?;
            // Removing again is not an error.
            lathe_extension_api::remove_view("counter")
        })
        .expect("registering hide-counter");

        lathe_extension_api::register_command("decorate", "Decorate TODOs", || {
            let Some(buffer) = lathe_extension_api::active_buffer()? else {
                return Err("decorations need a buffer".into());
            };
            let decorations = buffer
                .text
                .match_indices("TODO")
                .map(|(start, found)| {
                    lathe_extension_api::decoration(
                        start..start + found.len(),
                        DecorationStyle::WavyUnderline,
                        Tone::Warning,
                        Some("todo"),
                    )
                })
                .collect::<Vec<_>>();
            buffer.set_decorations("todos", &decorations)
        })
        .expect("registering decorate");

        lathe_extension_api::on_file_event(|event, file| {
            // A file event isn't something the user did, so this must fail.
            let agent_from_event =
                match lathe_extension_api::start_agent_thread("From an event", "Do something.") {
                    Ok(()) => "allowed",
                    Err(_) => "refused",
                };
            let pull_request_from_event =
                match lathe_extension_api::open_pull_request("/work/lathe", 1, None, None) {
                    Ok(()) => "allowed",
                    Err(_) => "refused",
                };
            let mut view = ViewBuilder::column();
            view.text(
                &format!(
                    "{event:?} {} active_buffer={}",
                    file.path.as_deref().unwrap_or("-"),
                    lathe_extension_api::active_buffer()?.is_some()
                ),
                TextStyle::Body,
            )
            .text(
                &format!("agent_from_event={agent_from_event}"),
                TextStyle::Body,
            )
            .text(
                &format!("pull_request_from_event={pull_request_from_event}"),
                TextStyle::Body,
            );
            lathe_extension_api::update_view("file-events", &view.build())
        });

        lathe_extension_api::on_diagnostics_changed(|servers| {
            if servers == ["hang"] {
                // Never returns; the host must interrupt it.
                loop {
                    std::hint::spin_loop();
                }
            }
            let names = servers.iter().map(String::as_str).collect::<Vec<_>>();
            let files = lathe_extension_api::list_diagnostics(&names)?;
            let mut view = ViewBuilder::column();
            view.text(&format!("changed {}", servers.join(",")), TextStyle::Body);
            for file in &files {
                for diagnostic in &file.diagnostics {
                    view.text(
                        &format!(
                            "{} {} {}:{} {:?} {}",
                            file.server,
                            file.path,
                            diagnostic.line,
                            diagnostic.column,
                            diagnostic.severity,
                            diagnostic.message
                        ),
                        TextStyle::Body,
                    );
                }
            }
            lathe_extension_api::update_view("diagnostics", &view.build())
        })
        .expect("listening for diagnostics");

        lathe_extension_api::register_command("list-diagnostics", "List Diagnostics", || {
            lathe_extension_api::list_diagnostics(&[]).map(|_| ())
        })
        .expect("registering list-diagnostics");

        lathe_extension_api::register_command("listen-late", "Listen Late", || {
            lathe_extension_api::on_diagnostics_changed(|_| Ok(()))
        })
        .expect("registering listen-late");

        lathe_extension_api::on_window_changed(|| {
            let folders = lathe_extension_api::window_folders()?;
            let mut view = ViewBuilder::column();
            view.text(&folders.join(", "), TextStyle::Body);
            lathe_extension_api::update_view("window", &view.build())
        });

        lathe_extension_api::register_command("workspace-read", "Workspace Read", || {
            let file = lathe_extension_api::read_file("a.rs")?;
            let found = lathe_extension_api::find_files("**/*.rs", 100)?;
            let results = lathe_extension_api::search_text(
                "TODO",
                &lathe_extension_api::SearchOptions {
                    regex: false,
                    case_sensitive: true,
                    whole_word: false,
                    include_ignored: false,
                    include_globs: Vec::new(),
                    exclude_globs: Vec::new(),
                },
                100,
            )?;
            let mut view = ViewBuilder::column();
            view.text(
                &format!(
                    "read {} {:?} dirty={}",
                    file.location.path, file.text, file.dirty
                ),
                TextStyle::Body,
            );
            let paths = found
                .iter()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>();
            view.text(&format!("found {}", paths.join(",")), TextStyle::Body);
            for found in &results.matches {
                view.text(
                    &format!(
                        "match {} {}..{} {}:{} {:?}",
                        found.location.path,
                        found.range.start,
                        found.range.end,
                        found.line,
                        found.column,
                        found.line_text
                    ),
                    TextStyle::Body,
                );
            }
            lathe_extension_api::update_view("workspace", &view.build())
        })
        .expect("registering workspace-read");

        lathe_extension_api::register_command("workspace-edit", "Workspace Edit", || {
            // Replace the first TODO in a.rs and b.rs with DONE, checking
            // that neither changed since it was read.
            let mut edits = Vec::new();
            for path in ["a.rs", "b.rs"] {
                let file = lathe_extension_api::read_file(path)?;
                let start = file
                    .text
                    .find("TODO")
                    .ok_or_else(|| format!("no TODO in {path}"))?;
                edits.push(lathe_extension_api::FileEdit {
                    path: path.to_string(),
                    version: Some(file.version),
                    edits: vec![(start..start + 4, "DONE".to_string())],
                });
            }
            lathe_extension_api::apply_edit(&edits, false)
        })
        .expect("registering workspace-edit");

        lathe_extension_api::register_command(
            "workspace-edit-stale",
            "Workspace Edit Stale",
            || {
                // b.rs is fine, but a.rs has a made-up version: nothing changes.
                let b = lathe_extension_api::read_file("b.rs")?;
                lathe_extension_api::apply_edit(
                    &[
                        lathe_extension_api::FileEdit {
                            path: "b.rs".to_string(),
                            version: Some(b.version),
                            edits: vec![(0..0, "// stale\n".to_string())],
                        },
                        lathe_extension_api::FileEdit {
                            path: "a.rs".to_string(),
                            version: Some(1),
                            edits: vec![(0..0, "// stale\n".to_string())],
                        },
                    ],
                    false,
                )
            },
        )
        .expect("registering workspace-edit-stale");

        lathe_extension_api::register_command("workspace-save", "Workspace Save", || {
            lathe_extension_api::apply_edit(
                &[lathe_extension_api::FileEdit {
                    path: "b.rs".to_string(),
                    version: None,
                    edits: vec![(0..0, "// saved\n".to_string())],
                }],
                true,
            )
        })
        .expect("registering workspace-save");

        lathe_extension_api::register_command("workspace-files", "Workspace Files", || {
            let created = lathe_extension_api::create_file("new.rs", "fn new() {}\n", false)?;
            let folder = lathe_extension_api::create_folder("dir")?;
            let copied = lathe_extension_api::copy_file("a.rs", "dir/a.rs", true)?;
            let moved = lathe_extension_api::rename_path("dir", "moved", false)?;
            lathe_extension_api::delete_path("moved", lathe_extension_api::DeleteMode::Trash)?;
            lathe_extension_api::delete_path(
                "new.rs",
                lathe_extension_api::DeleteMode::Permanently,
            )?;
            let mut view = ViewBuilder::column();
            for location in [created, folder, copied, moved] {
                view.text(&location.path, TextStyle::Body);
            }
            lathe_extension_api::update_view("workspace-files", &view.build())
        })
        .expect("registering workspace-files");

        lathe_extension_api::register_command("workspace-read-private", "Read Private", || {
            lathe_extension_api::read_file(".env").map(|_| ())
        })
        .expect("registering workspace-read-private");

        lathe_extension_api::register_command("workspace-read-outside", "Read Outside", || {
            lathe_extension_api::read_file("../outside.rs").map(|_| ())
        })
        .expect("registering workspace-read-outside");

        lathe_extension_api::on_files_changed(&["**/*.rs"], |changes, truncated| {
            if changes.len() == 1 && changes[0].location.path == "hang.rs" {
                // Never returns; the host must interrupt it. Redelivered
                // with other changes, it's handled like any other.
                loop {
                    std::hint::spin_loop();
                }
            }
            let mut view = ViewBuilder::column();
            view.text(&format!("truncated={truncated}"), TextStyle::Body);
            for change in changes {
                view.text(
                    &format!("{:?} {}", change.kind, change.location.path),
                    TextStyle::Body,
                );
                if change.location.path == "edit-from-event.rs" {
                    // Not something the user did, so Lathe must refuse.
                    let result = lathe_extension_api::apply_edit(
                        &[lathe_extension_api::FileEdit {
                            path: "a.rs".to_string(),
                            version: None,
                            edits: vec![(0..0, "x".to_string())],
                        }],
                        false,
                    );
                    view.text(&format!("edit from event: {result:?}"), TextStyle::Body);
                    let result = lathe_extension_api::delete_path(
                        "a.rs",
                        lathe_extension_api::DeleteMode::Trash,
                    );
                    view.text(&format!("delete from event: {result:?}"), TextStyle::Body);
                }
            }
            lathe_extension_api::update_view("files-changed", &view.build())
        })
        .expect("watching files");

        lathe_extension_api::register_command("ask-agent", "Ask Agent", || {
            lathe_extension_api::start_agent_thread("Fix the TODOs", "Find and fix every TODO.")
        })
        .expect("registering ask-agent");

        lathe_extension_api::register_command("ask-agent-badly", "Ask Agent Badly", || {
            lathe_extension_api::start_agent_thread("", "No title")
        })
        .expect("registering ask-agent-badly");

        lathe_extension_api::register_command("open-pull-request", "Open Pull Request", || {
            lathe_extension_api::open_pull_request(
                "/work/lathe",
                67,
                Some("crates/pr_ui/src/pr_ui.rs"),
                Some(12),
            )
        })
        .expect("registering open-pull-request");

        for (id, folder, line) in [
            ("open-pull-request-relative", "work/lathe", Some(3)),
            ("open-pull-request-line-zero", "/work/lathe", Some(0)),
            ("open-pull-request-elsewhere", "/elsewhere", None),
        ] {
            lathe_extension_api::register_command(id, id, move || {
                lathe_extension_api::open_pull_request(folder, 1, Some("a.rs"), line)
            })
            .expect("registering a bad open-pull-request");
        }

        lathe_extension_api::register_command("command-own-server", "Command Own Server", || {
            let accepted = lathe_extension_api::execute_language_server_command(
                "test-lathe-server",
                "test.run",
                r#"["a", 1]"#,
            )?;
            if accepted != 2 {
                return Err(format!("expected 2 instances, got {accepted}"));
            }
            Ok(())
        })
        .expect("registering command-own-server");

        lathe_extension_api::register_command(
            "command-other-server",
            "Command Other Server",
            || {
                lathe_extension_api::execute_language_server_command(
                    "rust-analyzer",
                    "test.run",
                    "",
                )
                .map(|_| ())
            },
        )
        .expect("registering command-other-server");

        lathe_extension_api::on_provide_rows(|view_id, list_id, start, count| {
            if (view_id, list_id) != ("counter", "files") {
                return Err(format!("unexpected list {view_id}/{list_id}"));
            }
            // Asked for one row: send two, which Lathe must refuse.
            if count == 1 {
                return Ok(vec![
                    lathe_extension_api::list_row("extra-a", "a", None),
                    lathe_extension_api::list_row("extra-b", "b", None),
                ]);
            }
            Ok((start..(start + count).min(FILE_COUNT))
                .map(|index| {
                    lathe_extension_api::list_row(
                        &format!("file-{index}"),
                        &format!("file {index}.rs"),
                        None,
                    )
                })
                .collect())
        });

        lathe_extension_api::register_command("bad-view", "Bad View", || {
            // Node 1 lists node 0 as its child: a cycle the host must refuse.
            let mut view = ViewBuilder::column();
            view.nested(false, |_| {});
            let mut view = view.build();
            view.nodes[1].children.push(0);
            lathe_extension_api::update_view("broken", &view)
        })
        .expect("registering bad-view");

        let previews = Rc::new(RefCell::new(HashMap::<String, String>::new()));
        lathe_extension_api::on_surface_event({
            let state = state.clone();
            move |event| {
                match event {
                    SurfaceEvent::ViewShown(view_id) if view_id == "counter" => {
                        let mut state = state.borrow_mut();
                        state.shown = true;
                        state.open_from_event =
                            Some(match lathe_extension_api::open_location("x", None, None) {
                                Ok(()) => "allowed".into(),
                                Err(_) => "refused".into(),
                            });
                    }
                    SurfaceEvent::ViewHidden(view_id) if view_id == "counter" => {
                        state.borrow_mut().shown = false;
                    }
                    SurfaceEvent::StatusItemClicked => {
                        return lathe_extension_api::open_location("src/main.rs", Some(3), Some(2));
                    }
                    SurfaceEvent::PreviewOpened(file) => {
                        let title = format!(
                            "{} {}",
                            file.preview_id,
                            file.path.as_deref().unwrap_or("-")
                        );
                        previews
                            .borrow_mut()
                            .insert(file.view_id.clone(), title.clone());
                        return preview_view(&file.view_id, &title);
                    }
                    SurfaceEvent::PreviewChanged(view_id) => {
                        let Some(title) = previews.borrow().get(view_id).cloned() else {
                            return Err(format!("change for unknown preview {view_id}"));
                        };
                        return preview_view(view_id, &title);
                    }
                    // Lathe has already dropped the preview's view.
                    SurfaceEvent::PreviewClosed(view_id) => {
                        previews.borrow_mut().remove(view_id);
                        return Ok(());
                    }
                    other => return Err(format!("unexpected surface event {other:?}")),
                }
                lathe_extension_api::update_view("counter", &counter_view(&state.borrow()))
            }
        });

        lathe_extension_api::on_view_event(move |view_id, element_id, event| {
            if view_id != "counter" {
                return Err(format!("unexpected view {view_id}"));
            }
            {
                let mut state = state.borrow_mut();
                match (element_id, event) {
                    ("increment", ViewEvent::Clicked) => state.count += 1,
                    ("open", ViewEvent::Clicked) => {
                        lathe_extension_api::open_location("/abs/notes.md", None, None)?
                    }
                    ("filter", ViewEvent::InputChanged(text)) => state.filter = text.clone(),
                    ("filter", ViewEvent::Submitted(text)) => state.submitted = Some(text.clone()),
                    ("hidden", ViewEvent::Toggled(on)) => state.show_hidden = *on,
                    ("todo", ViewEvent::MenuChosen(entry)) => {
                        state.menu_choice = Some(entry.clone())
                    }
                    ("sort", ViewEvent::Selected(value)) => state.sort = Some(value.clone()),
                    _ => return Err(format!("unexpected event {element_id}: {event:?}")),
                }
            }
            lathe_extension_api::update_view("counter", &counter_view(&state.borrow()))
        });
        TestLatheExtensionV2
    }
}

zed::register_extension!(TestLatheExtensionV2);
