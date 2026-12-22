//! Moving a terminal out of its workspace into its own native window, and
//! handing it back again.
//!
//! Editors are *cloned* into a floating window, but a terminal is
//! *transferred*: the same `TerminalView` entity, and therefore the same PTY,
//! process, scrollback and input state, is removed from its source pane and
//! re-added to the floating window. GPUI routes window-bound async work through
//! the most recently rendered window for an entity, so the terminal is never
//! mounted in two windows at once: every transfer removes before it adds.
//!
//! `FloatingWindowManager` owns the window's lifecycle and its close path, so
//! closing a floating terminal window hands the terminal back rather than
//! killing it. This module only supplies the return handler and remembers which
//! terminal belongs to which window.

use anyhow::{Context as _, Result, anyhow};
use collections::HashMap;
use gpui::{
    Action as _, App, AppContext as _, Entity, EntityId, Global, Task, WeakEntity, Window,
    WindowHandle, WindowId,
};
use util::ResultExt as _;
use workspace::{CloseWindow, FloatingWindowManager, MultiWorkspace, Pane, Workspace};

use crate::TerminalView;
use crate::terminal_panel::TerminalPanel;

/// A terminal that was moved into a floating window, and where it came from.
///
/// `FloatingWindowManager` records one source per window, but a window can be
/// given terminals from several places, and a window can also hold a terminal
/// that was simply started inside it. Only the moved ones have somewhere to go
/// back to, and each goes back to its own pane.
struct TransferredTerminal {
    view: WeakEntity<TerminalView>,
    source_window: WindowHandle<MultiWorkspace>,
    source_workspace: WeakEntity<Workspace>,
    source_pane: WeakEntity<Pane>,
    /// Whether the terminal was living in the terminal panel rather than in the
    /// center. Recorded on the way out because the pane it came from may be
    /// closed by the time it comes back, and it decides both where an orphaned
    /// terminal lands and whether the panel is revealed for it.
    from_terminal_panel: bool,
}

/// The moved terminals each floating window is currently holding.
#[derive(Default)]
struct TransferredTerminals(HashMap<WindowId, Vec<TransferredTerminal>>);

impl Global for TransferredTerminals {}

/// Whether `terminal_view` was moved into `window_id` and still has somewhere
/// to go back to.
///
/// A source workspace that has since closed leaves nothing to return to, so a
/// terminal whose source is gone reports false and stops offering a return it
/// cannot make.
pub(crate) fn is_transferred_terminal(
    window_id: WindowId,
    terminal_view: &WeakEntity<TerminalView>,
    cx: &App,
) -> bool {
    cx.try_global::<TransferredTerminals>()
        .and_then(|transferred| transferred.0.get(&window_id))
        .is_some_and(|terminals| {
            terminals.iter().any(|transferred| {
                transferred.view.entity_id() == terminal_view.entity_id()
                    && transferred.source_workspace.upgrade().is_some()
            })
        })
}

/// Where a terminal is being moved to.
pub(crate) enum MoveTarget {
    NewWindow,
    /// A floating window that is already open. Held by id and resolved at move
    /// time, because a menu entry naming a window outlives the listing it was
    /// built from and that window may have closed in between.
    ExistingWindow(WindowId),
}

/// Moves `terminal_view` out of the workspace it currently lives in and into a
/// floating window, either a new one or one that is already open.
///
/// The target window is resolved before the terminal is removed from its source
/// pane, so that a window that fails to open, or one that has closed since the
/// menu naming it was built, leaves the terminal exactly where it was.
pub(crate) fn move_terminal_to_window(
    terminal_view: Entity<TerminalView>,
    source_workspace: Entity<Workspace>,
    target: MoveTarget,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<()>> {
    let Some(source_window) = window.window_handle().downcast::<MultiWorkspace>() else {
        return Task::ready(Err(anyhow!("terminal's window is not a workspace window")));
    };
    let Some(source_pane) = source_workspace.read(cx).pane_for(&terminal_view) else {
        return Task::ready(Err(anyhow!("terminal is not in a pane")));
    };
    let from_terminal_panel = source_workspace
        .read(cx)
        .panel::<TerminalPanel>(cx)
        .is_some_and(|panel| {
            panel
                .read(cx)
                .panes()
                .iter()
                .any(|panel_pane| **panel_pane == source_pane)
        });

    let floating_window = match target {
        MoveTarget::NewWindow => {
            let project = source_workspace.read(cx).project().clone();
            let app_state = source_workspace.read(cx).app_state().clone();
            let options = (app_state.build_window_options)(None, cx);
            cx.open_window(options, |window, cx| {
                let workspace =
                    cx.new(|cx| Workspace::new_floating(project, app_state, window, cx));
                cx.new(|cx| MultiWorkspace::new(workspace, window, cx))
            })
        }
        MoveTarget::ExistingWindow(window_id) => Task::ready(
            workspace::floating_windows(cx)
                .into_iter()
                .find(|(candidate, _)| candidate.window_id() == window_id)
                .map(|(candidate, _)| candidate)
                .context("the window to move the terminal to is no longer open"),
        ),
    };

    // Opening a window is asynchronous, so the terminal only leaves its pane
    // once the target window exists.
    cx.spawn(async move |cx| {
        let floating_window = floating_window.await?;
        cx.update(|cx| {
            finish_move(
                terminal_view,
                source_workspace,
                source_window,
                source_pane,
                from_terminal_panel,
                floating_window,
                cx,
            )
        })
    })
}

fn finish_move(
    terminal_view: Entity<TerminalView>,
    source_workspace: Entity<Workspace>,
    source_window: WindowHandle<MultiWorkspace>,
    source_pane: Entity<Pane>,
    from_terminal_panel: bool,
    floating_window: WindowHandle<MultiWorkspace>,
    cx: &mut App,
) -> Result<()> {
    source_window.update(cx, |_, window, cx| {
        source_pane.update(cx, |pane, cx| {
            pane.remove_item(terminal_view.entity_id(), false, true, window, cx);
        });
    })?;

    floating_window.update(cx, |multi_workspace, window, cx| {
        multi_workspace.workspace().update(cx, |workspace, cx| {
            workspace.add_item_to_active_pane(
                Box::new(terminal_view.clone()),
                None,
                true,
                window,
                cx,
            );
        });
        window.activate_window();
    })?;

    let window_id = floating_window.window_id();
    cx.default_global::<TransferredTerminals>()
        .0
        .entry(window_id)
        .or_default()
        .push(TransferredTerminal {
            view: terminal_view.downgrade(),
            source_window,
            source_workspace: source_workspace.downgrade(),
            source_pane: source_pane.downgrade(),
            from_terminal_panel,
        });

    // A window that already has a registration keeps it: its return handler
    // hands back whatever this window is holding when it runs, so terminals
    // moved in later are covered by the handler registered for the first.
    let registration = if FloatingWindowManager::is_registered(window_id, cx) {
        Ok(())
    } else {
        FloatingWindowManager::register(
            floating_window,
            source_workspace.downgrade(),
            source_pane.downgrade(),
            move |cx: &mut App| {
                return_terminals(floating_window, cx);
                // The moves back are deferred until after the window has been
                // torn down, so they cannot report their outcome here; each
                // logs its own failures instead.
                Ok(())
            },
            cx,
        )
    };

    if let Err(error) = registration {
        remove_transfer(window_id, terminal_view.entity_id(), cx);
        return Err(error);
    }

    cx.on_window_closed(move |cx, closed_window_id| {
        if closed_window_id == window_id && cx.has_global::<TransferredTerminals>() {
            cx.global_mut::<TransferredTerminals>().0.remove(&window_id);
        }
    })
    .detach();

    Ok(())
}

/// Asks the floating window hosting this terminal to hand it back.
///
/// The return runs as part of the window's ordinary close path, so this is the
/// same command as closing the window.
pub(crate) fn return_from_window(window: &mut Window, cx: &mut App) {
    window.dispatch_action(CloseWindow.boxed_clone(), cx);
}

/// Drops one terminal's transfer record, leaving any others in that window.
fn remove_transfer(window_id: WindowId, terminal_view: EntityId, cx: &mut App) {
    let transferred = cx.default_global::<TransferredTerminals>();
    let emptied = {
        let Some(terminals) = transferred.0.get_mut(&window_id) else {
            return;
        };
        terminals.retain(|candidate| candidate.view.entity_id() != terminal_view);
        terminals.is_empty()
    };
    if emptied {
        transferred.0.remove(&window_id);
    }
}

/// Hands every terminal that was moved into `floating_window` back to the pane
/// it came from.
///
/// The records are taken out of the map first, because the window is on its way
/// out either way: a terminal whose source has closed is left to go through its
/// usual cleanup with the window rather than kept in a map nothing will read
/// again.
fn return_terminals(floating_window: WindowHandle<MultiWorkspace>, cx: &mut App) {
    let Some(transferred) = cx
        .default_global::<TransferredTerminals>()
        .0
        .remove(&floating_window.window_id())
    else {
        return;
    };

    for terminal in transferred {
        return_terminal(floating_window, terminal, cx);
    }
}

/// Puts a moved terminal back where it came from.
///
/// Deferred so that it runs after the close path has torn the floating window
/// down, keeping the terminal from being mounted in two windows at once. The
/// strong handle taken here keeps the terminal, and its process, alive across
/// that teardown.
fn return_terminal(
    floating_window: WindowHandle<MultiWorkspace>,
    transferred: TransferredTerminal,
    cx: &mut App,
) {
    let source_window = transferred.source_window;
    // With nothing to return, or nowhere to return it to, the window simply
    // closes and the terminal goes through its usual cleanup.
    let Some((terminal_view, source_workspace)) = transferred
        .view
        .upgrade()
        .zip(transferred.source_workspace.upgrade())
    else {
        return;
    };
    let source_pane = transferred.source_pane;
    let from_terminal_panel = transferred.from_terminal_panel;

    cx.defer(move |cx| {
        floating_window
            .update(cx, |multi_workspace, window, cx| {
                multi_workspace.workspace().update(cx, |workspace, cx| {
                    if let Some(pane) = workspace.pane_for(&terminal_view) {
                        // The pane closes with the terminal if that was all it
                        // held. A window that survives the return (because it
                        // has items of its own) would otherwise be left with an
                        // empty pane, which draws no tab bar and holds nothing,
                        // so the user has no way to get rid of it.
                        pane.update(cx, |pane, cx| {
                            pane.remove_item(terminal_view.entity_id(), false, true, window, cx);
                        });
                    }
                });
            })
            .ok();

        source_window
            .update(cx, |_, window, cx| {
                let terminal_panel = source_workspace.read(cx).panel::<TerminalPanel>(cx);
                let panel_owns_pane = |pane: &Entity<Pane>, cx: &App| {
                    terminal_panel
                        .as_ref()
                        .is_some_and(|panel| panel.read(cx).panes().contains(&pane))
                };
                // A pane that was emptied by the move may have been closed with
                // it, and adding to a pane the workspace no longer lays out
                // would put the terminal somewhere the user cannot see.
                let source_pane = source_pane.upgrade().filter(|pane| {
                    let workspace = source_workspace.read(cx);
                    workspace.panes().contains(pane) || panel_owns_pane(pane, cx)
                });
                // Revealing the terminal panel is only right for a terminal that
                // belongs in it. Doing it for a center terminal leaves an empty
                // dock open that the user has no way to close.
                let reveal_panel = match &source_pane {
                    Some(pane) => panel_owns_pane(pane, cx),
                    None => from_terminal_panel,
                };
                // With its pane gone, a panel terminal joins the panel's remaining
                // pane, while a center terminal falls through to the workspace's
                // active pane rather than being buried in a dock it never
                // belonged to.
                let pane = source_pane.or_else(|| {
                    terminal_panel
                        .as_ref()
                        .filter(|_| from_terminal_panel)
                        .map(|panel| panel.read(cx).active_pane.clone())
                });

                match pane {
                    Some(pane) => {
                        // The terminal goes back into its pane before the panel
                        // is revealed: a terminal panel that is activated while
                        // empty spawns a replacement shell.
                        pane.update(cx, |pane, cx| {
                            pane.add_item(Box::new(terminal_view), true, true, None, window, cx);
                        });
                        if reveal_panel {
                            source_workspace.update(cx, |workspace, cx| {
                                workspace.focus_panel::<TerminalPanel>(window, cx);
                            });
                        }
                    }
                    None => source_workspace.update(cx, |workspace, cx| {
                        workspace.add_item_to_active_pane(
                            Box::new(terminal_view),
                            None,
                            true,
                            window,
                            cx,
                        );
                    }),
                }
                window.activate_window();
            })
            .log_err();
    });
}

#[cfg(test)]
mod tests;
