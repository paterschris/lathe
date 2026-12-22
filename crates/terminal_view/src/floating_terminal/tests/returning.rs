use super::*;

/// A terminal split into the bottom half of the center is alone in its pane,
/// so moving it out closes that pane. It has to come back somewhere the
/// workspace still lays out, and not by opening the terminal panel.
#[gpui::test]
async fn test_returning_a_terminal_whose_split_pane_closed(cx: &mut TestAppContext) {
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

    // One terminal in the original pane, then a second in a pane split off
    // below it, which is the arrangement that leaves an empty pane behind.
    for _ in 0..2 {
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
    }
    let terminal_view = source_window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                let terminal_view = workspace
                    .active_pane()
                    .read(cx)
                    .active_item()
                    .expect("two terminals were opened")
                    .downcast::<TerminalView>()
                    .expect("the item is a terminal");
                workspace.split_item(
                    SplitDirection::Down,
                    Box::new(terminal_view.clone()),
                    window,
                    cx,
                );
                terminal_view
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        workspace.read_with(cx, |workspace, _| workspace.panes().len()),
        2,
        "the terminal should be alone in a pane of its own"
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
    assert_eq!(
        workspace.read_with(cx, |workspace, _| workspace.panes().len()),
        1,
        "the emptied split pane should close with the move"
    );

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
        "a center terminal must not open the terminal panel on its way back"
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
        "the terminal should come back to a pane the workspace still lays out"
    );
}

/// Another project's windows are its own arrangement, so they are not
/// offered as somewhere to put this project's terminal.
#[gpui::test]
async fn test_a_window_from_another_project_is_not_offered(cx: &mut TestAppContext) {
    let (source_window, _workspace, _terminal_panel, terminal_view, _terminal) = setup(cx).await;

    let other_fs = FakeFs::new(cx.executor());
    let other_project = Project::test(other_fs, [], cx).await;
    let other_project_window =
        cx.add_window(|window, cx| MultiWorkspace::test_new(other_project, window, cx));
    let other_project_workspace = other_project_window
        .update(cx, |multi_workspace, _, _| {
            multi_workspace.workspace().clone()
        })
        .unwrap();
    let (floating_window, _) = open_floating_window(&other_project_workspace, cx).await;

    let labels = tab_menu_labels(source_window, &terminal_view, cx);
    assert!(
        !labels
            .iter()
            .any(|label| label.starts_with("Move to Window:")),
        "only this project's windows should be offered, got {labels:?}"
    );

    // It is still a floating window: the filter is the project, not the
    // kind of window.
    assert!(
        cx.update(|cx| workspace::floating_windows(cx))
            .iter()
            .any(|(candidate, _)| candidate.window_id() == floating_window.window_id()),
        "the other project's window should still be a floating window"
    );
}

/// The window a terminal was moved into may be showing something of its own,
/// which the return has no claim on.
#[gpui::test]
async fn test_a_window_keeps_its_own_items_when_a_moved_terminal_returns(cx: &mut TestAppContext) {
    let (source_window, workspace, terminal_panel, terminal_view, _terminal) = setup(cx).await;
    let (other_window, other_workspace) = open_floating_window(&workspace, cx).await;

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
    let started_in_place = other_workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_pane()
            .read(cx)
            .active_item()
            .expect("a terminal was started in the window")
            .item_id()
    });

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
    other_workspace.read_with(cx, |other_workspace, cx| {
        assert_eq!(other_workspace.active_pane().read(cx).items_len(), 2);
    });

    other_window
        .update(cx, |_, window, cx| return_from_window(window, cx))
        .unwrap();
    cx.run_until_parked();

    terminal_panel.read_with(cx, |panel, cx| {
        assert_eq!(
            panel.active_pane.read(cx).items_len(),
            1,
            "the moved terminal should be back in its source pane"
        );
    });
    assert!(
        other_window.update(cx, |_, _, _| ()).is_ok(),
        "a window still showing something of its own should stay open"
    );
    other_workspace.read_with(cx, |other_workspace, cx| {
        let remaining = other_workspace.active_pane().read(cx).items().next();
        assert_eq!(
            remaining.map(|item| item.item_id()),
            Some(started_in_place),
            "only the moved terminal should have left"
        );
    });
}

/// A floating window opened for some other item (an editor, say) can still
/// have a terminal started inside it. That terminal was never transferred,
/// so it has no workspace to be handed back to.
#[gpui::test]
async fn test_only_a_transferred_terminal_offers_to_return(cx: &mut TestAppContext) {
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

    let transferred_window =
        registered_floating_window(cx).expect("a floating terminal window was registered");
    assert!(
        tab_menu_labels(transferred_window, &terminal_view, cx)
            .contains(&"Return to Workspace".to_string()),
        "the moved terminal should offer to go back"
    );

    // A second floating window, built the way the editor's "Open in New
    // Window" builds one, with a terminal started in it directly.
    let (project, app_state) = workspace.read_with(cx, |workspace, _| {
        (workspace.project().clone(), workspace.app_state().clone())
    });
    let other_window = cx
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
    let other_workspace = other_window
        .update(cx, |multi_workspace, _, _| {
            multi_workspace.workspace().clone()
        })
        .unwrap();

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

    let started_in_place = other_workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_pane()
            .read(cx)
            .active_item()
            .expect("a terminal was started in the floating window")
            .downcast::<TerminalView>()
            .expect("the item is a terminal")
    });

    assert!(
        started_in_place.read_with(cx, |terminal_view, cx| terminal_view.is_floating(cx)),
        "the terminal is in a floating workspace"
    );
    let labels = tab_menu_labels(other_window, &started_in_place, cx);
    assert!(
        !labels.contains(&"Return to Workspace".to_string()),
        "a terminal that was never moved must not offer to go back, got {labels:?}"
    );
    assert!(
        !labels.contains(&"Move to New Window".to_string()),
        "a terminal already in a floating window must not be movable again, got {labels:?}"
    );
}
