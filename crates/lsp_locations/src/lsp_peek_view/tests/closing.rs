use super::*;

#[gpui::test]
async fn test_cancel_closes_peek(cx: &mut TestAppContext) {
    let mut cx = references_cx(cx).await;
    respond_with(&mut cx, &[(1, 8, 11), (2, 14, 17)]);

    peek(&mut cx, LspPickerKind::References);
    let view = open_peek_view(&mut cx).expect("multiple references should open a peek");

    cx.update(|window, cx| {
        view.update(cx, |view, cx| view.cancel(&menu::Cancel, window, cx));
    });
    cx.run_until_parked();

    assert!(
        open_peek_view(&mut cx).is_none(),
        "cancelling should remove the peek block"
    );
    let editor = cx.editor.clone();
    assert!(
        cx.update(|window, cx| editor.read(cx).focus_handle(cx).is_focused(window)),
        "cancelling should return focus to the editor"
    );
}

#[gpui::test]
async fn test_cmd_click_opens_the_peek(cx: &mut TestAppContext) {
    cx.update(crate::init);
    let mut cx = EditorLspTestContext::new_rust(
        lsp::ServerCapabilities {
            definition_provider: Some(lsp::OneOf::Left(true)),
            ..Default::default()
        },
        cx,
    )
    .await;
    // The cursor sits on the *usage*: a definition that points back at the
    // cursor is filtered out before it ever reaches the peek.
    cx.set_state(indoc! {r#"
        fn main() {
            let abc = 123;
            let xyz = aˇbc;
        }
    "#});

    cx.lsp
        .set_request_handler::<lsp::request::GotoDefinition, _, _>(async move |params, _| {
            let uri = params.text_document_position_params.text_document.uri;
            Ok(Some(lsp::GotoDefinitionResponse::Scalar(lsp::Location {
                uri,
                range: lsp::Range::new(lsp::Position::new(1, 8), lsp::Position::new(1, 11)),
            })))
        });

    let screen_coord = cx
        .editor(|editor, _, cx| editor.pixel_position_of_cursor(cx))
        .unwrap();
    let secondary_modifiers = cx.read(gpui::Modifiers::secondary_key);
    cx.simulate_click(screen_coord, secondary_modifiers);
    cx.run_until_parked();

    let view = open_peek_view(&mut cx)
        .expect("cmd-click should peek the definition instead of navigating to it");
    cx.update(|_, cx| {
        let view = view.read(cx);
        assert_eq!(view.kind, LspPickerKind::Definition);
        assert_eq!(
            view.selected_location_match().map(|it| it.line_number),
            Some(2),
            "the peek should be showing the definition on row 1"
        );
    });
}

#[gpui::test]
async fn test_focusing_the_editor_dismisses_the_peek(cx: &mut TestAppContext) {
    let mut cx = references_cx(cx).await;
    respond_with(&mut cx, &[(1, 8, 11), (2, 14, 17)]);

    peek(&mut cx, LspPickerKind::References);
    assert!(open_peek_view(&mut cx).is_some());

    let editor = cx.editor.clone();
    cx.update(|window, cx| editor.read(cx).focus_handle(cx).focus(window, cx));
    cx.run_until_parked();

    assert!(
        open_peek_view(&mut cx).is_none(),
        "clicking back into the editor should dismiss the peek"
    );
}

#[gpui::test]
async fn test_confirm_navigates_and_closes_the_peek(cx: &mut TestAppContext) {
    let mut cx = references_cx(cx).await;
    respond_with(&mut cx, &[(1, 8, 11), (2, 14, 17)]);

    peek(&mut cx, LspPickerKind::References);
    let view = open_peek_view(&mut cx).expect("multiple references should open a peek");

    // Move off the first location so the jump is observable.
    cx.update(|_, cx| view.update(cx, |view, cx| view.select_step(true, cx)));
    cx.update(|window, cx| {
        view.update(cx, |view, cx| view.confirm(&menu::Confirm, window, cx));
    });
    cx.run_until_parked();

    assert!(
        open_peek_view(&mut cx).is_none(),
        "confirming should close the peek"
    );
    cx.assert_editor_state(indoc! {r#"
        fn main() {
            let abc = 123;
            let xyz = «abcˇ»;
        }
    "#});
}

/// Covers the "bring me to it" half of confirming: a location in a file that
/// is not the one being peeked has to open as a workspace item.
#[gpui::test]
async fn test_confirm_opens_a_location_in_another_file(cx: &mut TestAppContext) {
    let mut cx = references_cx(cx).await;

    let other_path = EditorLspTestContext::root_path()
        .join("dir")
        .join("other.rs");
    let workspace = cx.workspace.clone();
    let fs = cx.update(|_, cx| workspace.read(cx).project().read(cx).fs().clone());
    fs.as_fake()
        .insert_file(&other_path, b"fn other() {\n    let q = abc;\n}\n".to_vec())
        .await;
    cx.run_until_parked();

    let other_uri = lsp::Uri::from_file_path(&other_path).unwrap();
    cx.lsp
        .set_request_handler::<lsp::request::References, _, _>(move |params, _| {
            let this_uri = params.text_document_position.text_document.uri;
            let other_uri = other_uri.clone();
            async move {
                Ok(Some(vec![
                    lsp::Location {
                        uri: this_uri,
                        range: lsp::Range::new(lsp::Position::new(1, 8), lsp::Position::new(1, 11)),
                    },
                    lsp::Location {
                        uri: other_uri,
                        range: lsp::Range::new(
                            lsp::Position::new(1, 12),
                            lsp::Position::new(1, 15),
                        ),
                    },
                ]))
            }
        });

    peek(&mut cx, LspPickerKind::References);
    let view = open_peek_view(&mut cx).expect("two references should open a peek");

    // Select the reference in the other file, then confirm it.
    cx.update(|_, cx| view.update(cx, |view, cx| view.select_step(true, cx)));
    cx.update(|window, cx| {
        view.update(cx, |view, cx| view.confirm(&menu::Confirm, window, cx));
    });
    cx.run_until_parked();

    assert!(
        open_peek_view(&mut cx).is_none(),
        "confirming should close the peek"
    );
    let active_path = cx.update(|_, cx| {
        workspace
            .read(cx)
            .active_item(cx)
            .and_then(|item| item.act_as::<Editor>(cx))
            .and_then(|editor| {
                editor
                    .read(cx)
                    .buffer()
                    .read(cx)
                    .as_singleton()?
                    .read(cx)
                    .file()
                    .map(|file| file.path().as_unix_str().to_string())
            })
    });
    assert_eq!(
        active_path.as_deref(),
        Some("dir/other.rs"),
        "confirming a location in another file should open that file"
    );
}

#[gpui::test]
async fn test_reinvoking_replaces_the_open_peek(cx: &mut TestAppContext) {
    let mut cx = references_cx(cx).await;
    respond_with(&mut cx, &[(1, 8, 11), (2, 14, 17)]);

    peek(&mut cx, LspPickerKind::References);
    let first = open_peek_view(&mut cx).expect("multiple references should open a peek");

    peek(&mut cx, LspPickerKind::References);
    let second = open_peek_view(&mut cx).expect("re-invoking should leave a peek open");

    assert_ne!(
        first.entity_id(),
        second.entity_id(),
        "re-invoking should replace the previous peek rather than stack a second block"
    );
}
