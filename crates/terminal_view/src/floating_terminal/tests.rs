use super::*;
use crate::terminal_panel::TerminalPanel;
use gpui::{Entity, TestAppContext};
use project::{FakeFs, Project};
use settings::SettingsStore;
use task::RevealStrategy;
use terminal::{InteractivePromptKind, Terminal};
use workspace::item::Item as _;
use workspace::{SplitDirection, SplitMode};

mod open_windows;
mod returning;

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        crate::init(cx);
    });
}

/// Builds a workspace window holding a terminal panel with a single running
/// terminal in it.
async fn setup(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<MultiWorkspace>,
    Entity<Workspace>,
    Entity<TerminalPanel>,
    Entity<TerminalView>,
    Entity<Terminal>,
) {
    cx.executor().allow_parking();
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;
    let source_window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = source_window
        .update(cx, |multi_workspace, _, _| {
            multi_workspace.workspace().clone()
        })
        .unwrap();

    let terminal_panel = source_window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                let panel = cx.new(|cx| TerminalPanel::new(workspace, window, cx));
                workspace.add_panel(panel.clone(), window, cx);
                panel
            })
        })
        .unwrap();

    source_window
        .update(cx, |_, window, cx| {
            terminal_panel.update(cx, |panel, cx| {
                panel.add_terminal_shell(false, None, RevealStrategy::Always, window, cx)
            })
        })
        .unwrap()
        .await
        .unwrap();
    cx.run_until_parked();

    let (terminal_view, terminal) = terminal_panel.read_with(cx, |panel, cx| {
        let view = panel
            .active_pane
            .read(cx)
            .active_item()
            .expect("a terminal was added to the panel")
            .downcast::<TerminalView>()
            .expect("the panel's item is a terminal");
        let terminal = view.read(cx).terminal().clone();
        (view, terminal)
    });

    (
        source_window,
        workspace,
        terminal_panel,
        terminal_view,
        terminal,
    )
}

fn registered_floating_window(cx: &mut TestAppContext) -> Option<WindowHandle<MultiWorkspace>> {
    cx.update(|cx| {
        cx.try_global::<TransferredTerminals>()
            .and_then(|transferred| transferred.0.keys().copied().next())
            .and_then(|window_id| FloatingWindowManager::window_for(window_id, cx))
    })
}

#[gpui::test]
async fn test_move_terminal_to_new_window_transfers_the_same_terminal(cx: &mut TestAppContext) {
    let (source_window, workspace, terminal_panel, terminal_view, terminal) = setup(cx).await;

    source_window
        .update(cx, |_, window, cx| {
            move_terminal_to_window(
                terminal_view.clone(),
                workspace.clone(),
                MoveTarget::NewWindow,
                window,
                cx,
            )
        })
        .unwrap()
        .await
        .unwrap();
    cx.run_until_parked();

    terminal_panel.read_with(cx, |panel, cx| {
        assert_eq!(
            panel.active_pane.read(cx).items_len(),
            0,
            "the terminal should have left its source pane"
        );
    });

    let floating_window =
        registered_floating_window(cx).expect("a floating terminal window was registered");
    let floating_workspace = floating_window
        .update(cx, |multi_workspace, _, _| {
            multi_workspace.workspace().clone()
        })
        .unwrap();

    floating_workspace.read_with(cx, |floating_workspace, cx| {
        assert!(floating_workspace.is_floating());
        assert_eq!(floating_workspace.database_id(), None);
        let moved = floating_workspace
            .active_pane()
            .read(cx)
            .active_item()
            .expect("the terminal was added to the floating window")
            .downcast::<TerminalView>()
            .expect("the floating item is a terminal");
        assert_eq!(
            moved.entity_id(),
            terminal_view.entity_id(),
            "the same terminal view should be moved, not a new one"
        );
        assert_eq!(
            moved.read(cx).terminal().entity_id(),
            terminal.entity_id(),
            "the underlying terminal, and therefore its process, should be unchanged"
        );
        assert_eq!(
            moved.read(cx).workspace_id(),
            None,
            "a floating terminal must not claim persisted terminal ownership"
        );
    });
}

#[gpui::test]
async fn test_returning_a_floating_terminal_to_its_workspace(cx: &mut TestAppContext) {
    let (source_window, workspace, terminal_panel, terminal_view, terminal) = setup(cx).await;
    let source_workspace_id = terminal_view.read_with(cx, |view, _| view.workspace_id());

    source_window
        .update(cx, |_, window, cx| {
            move_terminal_to_window(
                terminal_view.clone(),
                workspace.clone(),
                MoveTarget::NewWindow,
                window,
                cx,
            )
        })
        .unwrap()
        .await
        .unwrap();
    cx.run_until_parked();

    let floating_window =
        registered_floating_window(cx).expect("a floating terminal window was registered");
    floating_window
        .update(cx, |_, window, cx| return_from_window(window, cx))
        .unwrap();
    cx.run_until_parked();

    terminal_panel.read_with(cx, |panel, cx| {
        let returned = panel
            .active_pane
            .read(cx)
            .active_item()
            .expect("the terminal returned to its source pane")
            .downcast::<TerminalView>()
            .expect("the returned item is a terminal");
        assert_eq!(returned.entity_id(), terminal_view.entity_id());
        assert_eq!(
            returned.read(cx).terminal().entity_id(),
            terminal.entity_id(),
            "returning must not restart the terminal's process"
        );
        assert_eq!(
            returned.read(cx).workspace_id(),
            source_workspace_id,
            "the returned terminal should be owned by its source workspace again"
        );
    });

    assert!(
        registered_floating_window(cx).is_none(),
        "the floating window should no longer be registered"
    );
}

/// With its source gone there is nothing to hand the terminal back to, so
/// the window has to close the ordinary way rather than refuse to close.
#[gpui::test]
async fn test_a_floating_terminal_closes_when_its_source_is_gone(cx: &mut TestAppContext) {
    let (source_window, workspace, _terminal_panel, terminal_view, _terminal) = setup(cx).await;

    source_window
        .update(cx, |_, window, cx| {
            move_terminal_to_window(
                terminal_view.clone(),
                workspace.clone(),
                MoveTarget::NewWindow,
                window,
                cx,
            )
        })
        .unwrap()
        .await
        .unwrap();
    cx.run_until_parked();

    let floating_window =
        registered_floating_window(cx).expect("a floating terminal window was registered");

    drop(workspace);
    source_window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();

    assert!(
        !tab_menu_labels(floating_window, &terminal_view, cx)
            .contains(&"Return to Workspace".to_string()),
        "with its source gone the terminal should stop offering a return it cannot make"
    );

    floating_window
        .update(cx, |multi_workspace, window, cx| {
            multi_workspace.close_window(&CloseWindow, window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    assert!(
        floating_window.update(cx, |_, _, _| ()).is_err(),
        "the floating window should have closed instead of holding a terminal it cannot return"
    );
    assert!(
        cx.update(|cx| !FloatingWindowManager::is_registered(floating_window.window_id(), cx)),
        "the closed window should no longer be registered"
    );
}

/// Step 3's acceptance criterion: the terminal's process and view state have
/// to come through a move and a return intact. The re-add path runs
/// `added_to_workspace`, which mutates the view, so this guards against that
/// path resetting anything.
///
/// The scrollback itself lives on the `Terminal` entity, which is moved
/// rather than recreated, so it is covered by asserting that entity's
/// identity. Its line count is deliberately not asserted: the grid reflows
/// when the terminal is rendered at the new window's size.
///
/// The awaiting-input indicator is the one piece of state a move does not
/// carry over, because the plan has the move focus the terminal and
/// `focus_in` clears that indicator, exactly as clicking the tab would.
#[gpui::test]
async fn test_a_move_and_return_preserves_terminal_state(cx: &mut TestAppContext) {
    let (source_window, workspace, terminal_panel, terminal_view, terminal) = setup(cx).await;

    source_window
        .update(cx, |_, _, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.write_output(b"scrollback one\nscrollback two\n", cx);
            });
            terminal_view.update(cx, |terminal_view, cx| {
                terminal_view.set_custom_title(Some("deploy watch".into()), cx);
                terminal_view
                    .set_awaiting_input_for_test(Some(InteractivePromptKind::Confirmation));
            });
        })
        .unwrap();
    cx.run_until_parked();

    // The shell's own pid, not `Terminal::pid`, which reports whichever
    // process is in the foreground and so moves as the shell runs commands.
    let shell_pid = |terminal: &Terminal| terminal.pid_getter().map(|pid| pid.fallback_pid());
    let shell_pid_before = terminal.read_with(cx, |terminal, _| shell_pid(terminal));
    assert!(
        shell_pid_before.is_some(),
        "the fixture terminal should have a live process to preserve"
    );

    source_window
        .update(cx, |_, window, cx| {
            move_terminal_to_window(
                terminal_view.clone(),
                workspace.clone(),
                MoveTarget::NewWindow,
                window,
                cx,
            )
        })
        .unwrap()
        .await
        .unwrap();
    cx.run_until_parked();

    let assert_preserved = |stage: &str, cx: &mut TestAppContext| {
        terminal_view.read_with(cx, |terminal_view, cx| {
            assert_eq!(
                terminal_view.terminal().entity_id(),
                terminal.entity_id(),
                "{stage}: the emulator holding the scrollback should be the same one"
            );
            assert_eq!(
                terminal_view.custom_title(),
                Some("deploy watch"),
                "{stage}: a renamed terminal should keep its name"
            );
            assert_eq!(
                terminal_view.awaiting_input(),
                None,
                "{stage}: focusing the moved terminal should clear its \
                 awaiting-input indicator, the same as clicking its tab"
            );
            assert_eq!(
                shell_pid(terminal.read(cx)),
                shell_pid_before,
                "{stage}: the shell process should be the same one"
            );
        });
    };

    assert_preserved("after the move", cx);

    // Output keeps flowing into the same terminal in its new window. Enough
    // lines to overflow the grid and grow the scrollback, since `total_lines`
    // does not move until the visible rows are full.
    let floating_window =
        registered_floating_window(cx).expect("a floating terminal window was registered");
    let lines_before_output = terminal.read_with(cx, |terminal, _| terminal.total_lines());
    floating_window
        .update(cx, |_, _, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.write_output(&b"still running\n".repeat(200), cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    terminal.read_with(cx, |terminal, _| {
        assert!(
            terminal.total_lines() > lines_before_output,
            "a moved terminal should still take output"
        );
    });

    floating_window
        .update(cx, |_, window, cx| return_from_window(window, cx))
        .unwrap();
    cx.run_until_parked();

    assert_preserved("after the return", cx);
    terminal_panel.read_with(cx, |panel, cx| {
        assert_eq!(
            panel.active_pane.read(cx).items_len(),
            1,
            "the return should leave exactly one terminal, not a duplicate"
        );
    });
}

fn tab_menu_labels(
    window: WindowHandle<MultiWorkspace>,
    terminal_view: &Entity<TerminalView>,
    cx: &mut TestAppContext,
) -> Vec<String> {
    window
        .update(cx, |_, window, cx| {
            terminal_view.update(cx, |terminal_view, cx| {
                terminal_view
                    .tab_extra_context_menu_actions(window, cx)
                    .into_iter()
                    .map(|(label, _)| label.to_string())
                    .collect()
            })
        })
        .unwrap()
}

/// Opens a second floating window the way "Open in New Window" does, with no
/// registration of its own, and returns it with its workspace.
async fn open_floating_window(
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
) -> (WindowHandle<MultiWorkspace>, Entity<Workspace>) {
    let (project, app_state) = workspace.read_with(cx, |workspace, _| {
        (workspace.project().clone(), workspace.app_state().clone())
    });
    let window = cx
        .update(|cx| {
            let options = (app_state.build_window_options)(None, cx);
            cx.open_window(options, |window, cx| {
                let workspace =
                    cx.new(|cx| Workspace::new_floating(project, app_state, window, cx));
                cx.new(|cx| MultiWorkspace::new(workspace, window, cx))
            })
        })
        .await
        .unwrap();
    let floating_workspace = window
        .update(cx, |multi_workspace, _, _| {
            multi_workspace.workspace().clone()
        })
        .unwrap();
    (window, floating_workspace)
}
