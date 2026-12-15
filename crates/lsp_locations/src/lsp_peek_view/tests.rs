use super::*;
use editor::test::editor_lsp_test_context::EditorLspTestContext;
use gpui::{TestAppContext, UpdateGlobal as _, point, size};
use indoc::indoc;
use language::Buffer;
use multi_buffer::PathKey;
use settings::{KeybindSource, KeymapFile, SettingsStore};
use workspace::Item as _;
use workspace::pane_group::SplitDirection;

mod closing;

const SOURCE: &str = indoc! {r#"
    fn main() {
        let aˇbc = 123;
        let xyz = abc;
    }
"#};

async fn references_cx(cx: &mut TestAppContext) -> EditorLspTestContext {
    let mut cx = EditorLspTestContext::new_rust(
        lsp::ServerCapabilities {
            references_provider: Some(lsp::OneOf::Left(true)),
            ..Default::default()
        },
        cx,
    )
    .await;
    cx.set_state(SOURCE);
    cx
}

fn init_vim(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| settings.vim_mode = Some(true));
        });
        let mut bindings = KeymapFile::load_asset_allow_partial_failure("keymaps/vim.json", cx)
            .expect("the bundled Vim keymap should parse");
        for binding in &mut bindings {
            binding.set_meta(KeybindSource::Vim.meta());
        }
        cx.bind_keys(bindings);
        vim::init(cx);
    });
}

fn respond_with(cx: &mut EditorLspTestContext, ranges: &'static [(u32, u32, u32)]) {
    cx.lsp
        .set_request_handler::<lsp::request::References, _, _>(async move |params, _| {
            let uri = params.text_document_position.text_document.uri;
            Ok(Some(
                ranges
                    .iter()
                    .map(|&(row, start, end)| lsp::Location {
                        uri: uri.clone(),
                        range: lsp::Range::new(
                            lsp::Position::new(row, start),
                            lsp::Position::new(row, end),
                        ),
                    })
                    .collect(),
            ))
        });
}

fn peek(cx: &mut EditorLspTestContext, kind: LspPickerKind) {
    let editor = cx.editor.downgrade();
    cx.update(|window, cx| open_for_editor(kind, editor, window, cx));
    cx.run_until_parked();
}

fn open_peek_view(cx: &mut EditorLspTestContext) -> Option<Entity<PeekView>> {
    let editor = cx.editor.clone();
    cx.update(|_, cx| {
        let addon = editor.read(cx).addon::<PeekAddon>()?;
        Some(addon.open.as_ref()?.view.clone())
    })
}

fn replace_with_multibuffer_editor(cx: &mut EditorLspTestContext) {
    let source_editor = cx.editor.clone();
    let workspace = cx.workspace.clone();
    let replacement = cx.update(|window, cx| {
        let source_multibuffer = source_editor.read(cx).buffer().clone();
        let source_buffer = source_multibuffer.read(cx).as_singleton()?;
        let source_end = source_buffer.read(cx).max_point();
        let secondary_buffer = cx.new(|cx| Buffer::local("fn secondary() {}", cx));
        let secondary_end = secondary_buffer.read(cx).max_point();
        let multibuffer = cx.new(|cx| {
            let mut multibuffer = MultiBuffer::new(Capability::ReadWrite);
            multibuffer.set_excerpts_for_path(
                PathKey::sorted(0),
                source_buffer,
                [Point::new(0, 0)..source_end],
                0,
                cx,
            );
            multibuffer.set_excerpts_for_path(
                PathKey::sorted(1),
                secondary_buffer,
                [Point::new(0, 0)..secondary_end],
                0,
                cx,
            );
            multibuffer
        });
        let project = workspace.read(cx).project().clone();
        let editor = cx.new(|cx| Editor::for_multibuffer(multibuffer, Some(project), window, cx));
        workspace.update(cx, |workspace, cx| {
            workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
        });
        Some(editor)
    });

    if let Some(replacement) = replacement {
        cx.editor = replacement;
    }
}

#[gpui::test]
async fn test_multiple_references_open_peek(cx: &mut TestAppContext) {
    let mut cx = references_cx(cx).await;
    respond_with(&mut cx, &[(1, 8, 11), (2, 14, 17)]);

    peek(&mut cx, LspPickerKind::References);

    let view = open_peek_view(&mut cx).expect("multiple references should open a peek");
    cx.update(|_, cx| {
        let view = view.read(cx);
        assert_eq!(view.matches.len(), 2);
        assert!(
            matches!(view.entries.first(), Some(Entry::Header(_))),
            "the list should start with the file header"
        );
        assert!(
            view.selected_location_match().is_some(),
            "the first location should be selected"
        );
    });
}

#[gpui::test]
async fn test_peek_opens_in_an_editor_pane_after_a_split(cx: &mut TestAppContext) {
    let mut cx = references_cx(cx).await;
    let workspace = cx.workspace.clone();
    cx.update(|window, cx| {
        let source_pane = workspace.read(cx).active_pane().clone();
        workspace.update(cx, |workspace, cx| {
            workspace.split_pane(source_pane, SplitDirection::Right, window, cx);
        });
    });
    respond_with(&mut cx, &[(1, 8, 11), (2, 14, 17)]);

    peek(&mut cx, LspPickerKind::References);

    assert!(
        open_peek_view(&mut cx).is_some(),
        "an editor in a split pane should retain its peek block"
    );
}

#[gpui::test]
async fn test_peek_opens_in_a_multibuffer_editor(cx: &mut TestAppContext) {
    let mut cx = references_cx(cx).await;
    replace_with_multibuffer_editor(&mut cx);
    let editor = cx.editor.clone();
    assert!(
        cx.update(|_, cx| !editor.read(cx).buffer().read(cx).is_singleton()),
        "the test editor should contain more than one excerpt"
    );
    respond_with(&mut cx, &[(1, 8, 11), (2, 14, 17)]);

    peek(&mut cx, LspPickerKind::References);

    assert!(
        open_peek_view(&mut cx).is_some(),
        "a multibuffer editor should retain its peek block"
    );
}

#[gpui::test]
async fn test_vim_j_selects_the_next_peek_location(cx: &mut TestAppContext) {
    init_vim(cx);
    let mut cx = references_cx(cx).await;
    respond_with(&mut cx, &[(1, 8, 11), (2, 14, 17)]);
    peek(&mut cx, LspPickerKind::References);

    let view = open_peek_view(&mut cx).expect("multiple references should open a peek");
    assert_eq!(
        cx.update(|_, cx| {
            view.read(cx)
                .selected_location_match()
                .map(|location_match| location_match.line_number)
        }),
        Some(2)
    );

    cx.simulate_keystroke("j");

    assert_eq!(
        cx.update(|_, cx| {
            view.read(cx)
                .selected_location_match()
                .map(|location_match| location_match.line_number)
        }),
        Some(3),
        "Vim's menu binding should move the peek selection instead of the editor cursor"
    );
}

#[gpui::test]
async fn test_single_result_is_peeked_rather_than_jumped_to(cx: &mut TestAppContext) {
    let mut cx = references_cx(cx).await;
    respond_with(&mut cx, &[(2, 14, 17)]);

    peek(&mut cx, LspPickerKind::References);

    let view = open_peek_view(&mut cx)
        .expect("a lone result should still peek, not navigate the editor away");
    cx.update(|_, cx| assert_eq!(view.read(cx).matches.len(), 1));
    // The cursor has not moved off its starting position.
    cx.assert_editor_state(SOURCE);
}

#[gpui::test]
async fn test_no_results_does_not_open_peek(cx: &mut TestAppContext) {
    let mut cx = references_cx(cx).await;
    cx.lsp
        .set_request_handler::<lsp::request::References, _, _>(async move |_params, _| {
            Ok(Some(Vec::new()))
        });

    peek(&mut cx, LspPickerKind::References);

    assert!(
        open_peek_view(&mut cx).is_none(),
        "an empty result should not open a peek"
    );
}

#[gpui::test]
async fn test_selection_moves_through_locations_and_wraps(cx: &mut TestAppContext) {
    let mut cx = references_cx(cx).await;
    respond_with(&mut cx, &[(1, 8, 11), (2, 14, 17)]);

    peek(&mut cx, LspPickerKind::References);
    let view = open_peek_view(&mut cx).expect("multiple references should open a peek");

    let selected_line = |cx: &mut EditorLspTestContext| {
        let view = view.clone();
        cx.update(|_, cx| {
            view.read(cx)
                .selected_location_match()
                .map(|location_match| location_match.line_number)
        })
    };

    assert_eq!(selected_line(&mut cx), Some(2));

    let step = |cx: &mut EditorLspTestContext, forward: bool| {
        let view = view.clone();
        cx.update(|_, cx| view.update(cx, |view, cx| view.select_step(forward, cx)));
    };

    step(&mut cx, true);
    assert_eq!(selected_line(&mut cx), Some(3));

    // Past the end, selection wraps back to the first location rather than
    // landing on the file header.
    step(&mut cx, true);
    assert_eq!(selected_line(&mut cx), Some(2));

    step(&mut cx, false);
    assert_eq!(selected_line(&mut cx), Some(3));
}

#[gpui::test]
async fn test_dragging_the_divider_resizes_and_clamps(cx: &mut TestAppContext) {
    let mut cx = references_cx(cx).await;
    respond_with(&mut cx, &[(1, 8, 11), (2, 14, 17)]);

    peek(&mut cx, LspPickerKind::References);
    let view = open_peek_view(&mut cx).expect("multiple references should open a peek");

    let fraction = |cx: &mut EditorLspTestContext| {
        let view = view.clone();
        cx.update(|_, cx| view.read(cx).list_width_fraction)
    };
    // The bounds are set in the same update as the drag: the layout pass
    // captures the real ones on every render, so a value written in its own
    // update would be overwritten before the drag ran.
    let drag_to = |cx: &mut EditorLspTestContext, x: f32| {
        let view = view.clone();
        cx.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.body_bounds = Bounds {
                    origin: point(px(100.), px(0.)),
                    size: size(px(1000.), px(400.)),
                };
                view.resize(px(x), cx);
            })
        });
    };

    // The row spans x 100..1100, so a divider at 800 leaves 300 of 1000 for
    // the list.
    drag_to(&mut cx, 800.);
    assert_eq!(fraction(&mut cx), 0.3);

    // Dragging past either end clamps rather than collapsing a pane.
    drag_to(&mut cx, 1099.);
    assert_eq!(fraction(&mut cx), MIN_LIST_WIDTH_FRACTION);
    drag_to(&mut cx, 101.);
    assert_eq!(fraction(&mut cx), MAX_LIST_WIDTH_FRACTION);
}

#[gpui::test]
async fn test_divider_width_is_remembered_by_later_peeks(cx: &mut TestAppContext) {
    let mut cx = references_cx(cx).await;
    respond_with(&mut cx, &[(1, 8, 11), (2, 14, 17)]);

    peek(&mut cx, LspPickerKind::References);
    let first = open_peek_view(&mut cx).expect("multiple references should open a peek");
    cx.update(|_, cx| {
        first.update(cx, |view, cx| {
            view.body_bounds = Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(1000.), px(400.)),
            };
            view.resize(px(700.), cx);
        })
    });
    assert_eq!(cx.update(|_, cx| first.read(cx).list_width_fraction), 0.3);

    peek(&mut cx, LspPickerKind::References);
    let second = open_peek_view(&mut cx).expect("re-invoking should leave a peek open");
    assert_eq!(
        cx.update(|_, cx| second.read(cx).list_width_fraction),
        0.3,
        "a new peek should open at the width the last one was dragged to"
    );
}
