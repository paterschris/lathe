use super::*;

#[gpui::test]
async fn test_moving_a_terminal_into_an_already_open_window(cx: &mut TestAppContext) {
    let (source_window, workspace, terminal_panel, terminal_view, terminal) = setup(cx).await;
    let (other_window, other_workspace) = open_floating_window(&workspace, cx).await;

    assert!(
        tab_menu_labels(source_window, &terminal_view, cx)
            .iter()
            .any(|label| label.starts_with("Move to Window:")),
        "an open additional window should be offered as a destination"
    );

    source_window
        .update(cx, |_, window, cx| {
            move_terminal_to_window(
                terminal_view.clone(),
                workspace.clone(),
                MoveTarget::ExistingWindow(other_window.window_id()),
                window,
                cx,
            )
        })
        .unwrap()
        .await
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        cx.update(|cx| cx.windows()).len(),
        2,
        "moving into an open window should not open another one"
    );
    other_workspace.read_with(cx, |other_workspace, cx| {
        let moved = other_workspace
            .active_pane()
            .read(cx)
            .active_item()
            .expect("the terminal was added to the window that was already open")
            .downcast::<TerminalView>()
            .expect("the item is a terminal");
        assert_eq!(moved.entity_id(), terminal_view.entity_id());
        assert_eq!(
            moved.read(cx).terminal().entity_id(),
            terminal.entity_id(),
            "moving into an open window must not restart the process"
        );
    });
    terminal_panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.active_pane.read(cx).items_len(), 0);
    });
    assert!(
        tab_menu_labels(other_window, &terminal_view, cx)
            .contains(&"Return to Workspace".to_string()),
        "a terminal moved into an existing window should still offer to go back"
    );

    other_window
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
    });
    assert!(
        other_window.update(cx, |_, _, _| ()).is_err(),
        "a window left holding nothing should close behind the returned terminal"
    );
}

/// A terminal that was in the center, not in the terminal panel, has to come
/// back to the center. Revealing the panel for it would leave an empty dock
/// open that the user cannot get rid of.
#[gpui::test]
async fn test_returning_a_center_terminal_leaves_the_panel_alone(cx: &mut TestAppContext) {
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
    source_window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                let panel = cx.new(|cx| TerminalPanel::new(workspace, window, cx));
                workspace.add_panel(panel, window, cx);
            })
        })
        .unwrap();
    source_window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                TerminalPanel::add_center_terminal(workspace, window, cx, |project, cx| {
                    project.create_terminal_shell(None, cx)
                })
            })
        })
        .unwrap()
        .await
        .unwrap();
    cx.run_until_parked();

    let terminal_view = workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_pane()
            .read(cx)
            .active_item()
            .expect("a terminal was opened in the center")
            .downcast::<TerminalView>()
            .expect("the center item is a terminal")
    });
    assert!(
        !workspace.read_with(cx, |workspace, cx| workspace
            .bottom_dock()
            .read(cx)
            .is_open()),
        "the terminal panel starts closed in this fixture"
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

    let floating_window =
        registered_floating_window(cx).expect("a floating terminal window was registered");
    floating_window
        .update(cx, |_, window, cx| return_from_window(window, cx))
        .unwrap();
    cx.run_until_parked();

    assert!(
        !workspace.read_with(cx, |workspace, cx| workspace
            .bottom_dock()
            .read(cx)
            .is_open()),
        "returning a center terminal must not open the terminal panel"
    );
    let landed_in_the_center = workspace.read_with(cx, |workspace, cx| {
        workspace.panes().iter().any(|pane| {
            pane.read(cx)
                .items()
                .any(|item| item.item_id() == terminal_view.entity_id())
        })
    });
    assert!(
        landed_in_the_center,
        "the terminal should be back in a pane that is still part of the workspace"
    );
}

/// A terminal given a pane of its own inside the window it was moved to, and
/// then handed back, must not leave that pane behind. An empty pane draws no
/// tab bar and holds nothing, so there is nothing for the user to close.
#[gpui::test]
async fn test_returning_a_terminal_does_not_leave_an_empty_pane_behind(cx: &mut TestAppContext) {
    let (source_window, workspace, _terminal_panel, terminal_view, _terminal) = setup(cx).await;
    let (other_window, other_workspace) = open_floating_window(&workspace, cx).await;

    // The window has something of its own, so it survives the return.
    other_window
        .update(cx, |_, window, cx| {
            other_workspace.update(cx, |workspace, cx| {
                TerminalPanel::add_center_terminal(workspace, window, cx, |project, cx| {
                    project.create_terminal_shell(None, cx)
                })
            })
        })
        .unwrap()
        .await
        .unwrap();
    cx.run_until_parked();

    source_window
        .update(cx, |_, window, cx| {
            move_terminal_to_window(
                terminal_view.clone(),
                workspace.clone(),
                MoveTarget::ExistingWindow(other_window.window_id()),
                window,
                cx,
            )
        })
        .unwrap()
        .await
        .unwrap();
    cx.run_until_parked();

    // Split the moved terminal into a pane of its own, the way dragging it
    // into the bottom half of the window does.
    other_window
        .update(cx, |_, window, cx| {
            other_workspace.update(cx, |workspace, cx| {
                workspace.active_pane().update(cx, |pane, cx| {
                    pane.split(SplitDirection::Down, SplitMode::MovePane, window, cx);
                });
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        other_workspace.read_with(cx, |workspace, _| workspace.panes().len()),
        2,
        "the terminal should now have a pane of its own"
    );

    other_window
        .update(cx, |_, window, cx| return_from_window(window, cx))
        .unwrap();
    cx.run_until_parked();

    assert!(
        other_window.update(cx, |_, _, _| ()).is_ok(),
        "the window still holds a terminal of its own, so it stays open"
    );
    let empty_panes = other_workspace.read_with(cx, |workspace, cx| {
        workspace
            .panes()
            .iter()
            .filter(|pane| pane.read(cx).items_len() == 0)
            .count()
    });
    assert_eq!(
        empty_panes, 0,
        "the pane the terminal vacated should have closed with it, \
         not been left as a blank section the user cannot get rid of"
    );
}

/// The panel's own terminal, moved out and back, has to end up in a pane the
/// panel actually lays out, and leave the dock in a state that matches what
/// it is holding.
#[gpui::test]
async fn test_panel_state_across_a_move_and_return(cx: &mut TestAppContext) {
    let (source_window, workspace, terminal_panel, terminal_view, _terminal) = setup(cx).await;

    let dock_open = |cx: &mut TestAppContext| {
        workspace.read_with(cx, |workspace, cx| {
            workspace.bottom_dock().read(cx).is_open()
        })
    };
    let panel_lays_out_its_active_pane = |cx: &mut TestAppContext| {
        terminal_panel.read_with(cx, |panel, _| {
            panel.panes().contains(&&panel.active_pane.clone())
        })
    };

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

    assert!(
        panel_lays_out_its_active_pane(cx),
        "the returned terminal must be in a pane the panel renders"
    );
    assert!(
        dock_open(cx),
        "the dock should be showing the terminal it was given back"
    );
}
