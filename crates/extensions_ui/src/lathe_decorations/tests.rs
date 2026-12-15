use super::*;
use crate::lathe_editor::{ExtensionBufferDelegate, ExtensionEditedBuffers};
use extension_host::wasm_host::lathe::LatheEditorDelegate as _;
use gpui::{TestAppContext, WindowHandle};
use settings::SettingsStore;

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        editor::init(cx);
        init(cx);
    });
}

fn decoration(
    range: Range<usize>,
    style: LatheDecorationStyle,
    tone: Tone,
    message: Option<&str>,
) -> LatheDecoration {
    LatheDecoration {
        range,
        style,
        tone,
        message: message.map(Into::into),
    }
}

fn store(cx: &mut TestAppContext) -> Entity<ExtensionDecorations> {
    cx.update(|cx| cx.global::<GlobalExtensionDecorations>().0.clone())
}

fn set(
    buffer: &Entity<Buffer>,
    extension: &str,
    layer: &str,
    decorations: Vec<LatheDecoration>,
    cx: &mut TestAppContext,
) -> Result<()> {
    let store = store(cx);
    let result = store.update(cx, |store, cx| {
        store.set(buffer, extension.into(), layer.into(), decorations, cx)
    });
    cx.run_until_parked();
    result
}

/// Byte ranges of an editor's underline highlights for a (style, tone).
fn highlighted(
    editor: &WindowHandle<Editor>,
    style: LatheDecorationStyle,
    tone: Tone,
    cx: &mut TestAppContext,
) -> Vec<Range<usize>> {
    let key = HighlightKey::LatheExtension(key_index(style, tone));
    editor
        .update(cx, |editor, _, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            editor
                .text_highlights(key, cx)
                .map(|(_, ranges)| {
                    ranges
                        .iter()
                        .map(|range| {
                            editor::ToOffset::to_offset(&range.start, &snapshot).0
                                ..editor::ToOffset::to_offset(&range.end, &snapshot).0
                        })
                        .collect()
                })
                .unwrap_or_default()
        })
        .unwrap()
}

fn has_background(editor: &WindowHandle<Editor>, tone: Tone, cx: &mut TestAppContext) -> bool {
    let key = HighlightKey::LatheExtension(key_index(LatheDecorationStyle::Background, tone));
    editor
        .update(cx, |editor, _, _| editor.has_background_highlights(key))
        .unwrap()
}

fn messages(editor: &WindowHandle<Editor>, cx: &mut TestAppContext) -> Vec<String> {
    editor
        .update(cx, |editor, _, cx| {
            editor
                .all_inlays(cx)
                .into_iter()
                .filter(|inlay| matches!(inlay.id, InlayId::LatheExtension(_)))
                .map(|inlay| inlay.text().to_string())
                .collect()
        })
        .unwrap()
}

#[gpui::test]
async fn test_decorations_in_editors(cx: &mut TestAppContext) {
    init_test(cx);
    let buffer = cx.new(|cx| Buffer::local("let unused = 1;\nlet x = 2;\n", cx));
    let editor = cx.add_window(|window, cx| Editor::for_buffer(buffer.clone(), None, window, cx));
    cx.run_until_parked();

    set(
        &buffer,
        "lint",
        "warnings",
        vec![
            decoration(
                4..10,
                LatheDecorationStyle::WavyUnderline,
                Tone::Warning,
                Some("never read"),
            ),
            decoration(16..19, LatheDecorationStyle::Underline, Tone::Error, None),
            decoration(20..21, LatheDecorationStyle::Gutter, Tone::Accent, None),
        ],
        cx,
    )
    .unwrap();
    assert_eq!(
        highlighted(
            &editor,
            LatheDecorationStyle::WavyUnderline,
            Tone::Warning,
            cx
        ),
        vec![4..10]
    );
    assert_eq!(
        highlighted(&editor, LatheDecorationStyle::Underline, Tone::Error, cx),
        vec![16..19]
    );
    assert_eq!(messages(&editor, cx), vec!["  never read".to_string()]);
    let gutter_marks = editor
        .update(cx, |editor, _, cx| {
            let display = editor.display_snapshot(cx);
            let buffer = editor.buffer().read(cx).snapshot(cx);
            let all = buffer.anchor_before(editor::MultiBufferOffset(0))
                ..buffer.anchor_after(buffer.len());
            editor.gutter_highlights_in_range(all, &display, cx).len()
        })
        .unwrap();
    assert_eq!(gutter_marks, 1, "the gutter decoration is drawn");
    let style = editor
        .update(cx, |editor, _, cx| {
            editor
                .text_highlights(
                    HighlightKey::LatheExtension(key_index(
                        LatheDecorationStyle::WavyUnderline,
                        Tone::Warning,
                    )),
                    cx,
                )
                .map(|(style, _)| style)
        })
        .unwrap()
        .expect("the wavy underline is set");
    assert!(style.underline.is_some_and(|underline| underline.wavy));

    // Decorations are anchored: typing before them moves them along.
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "// hi\n")], None, cx));
    cx.run_until_parked();
    set(&buffer, "lint", "other", Vec::new(), cx).unwrap();
    assert_eq!(
        highlighted(
            &editor,
            LatheDecorationStyle::WavyUnderline,
            Tone::Warning,
            cx
        ),
        vec![10..16]
    );

    // An editor opened later shows the buffer's decorations too.
    let later = cx.add_window(|window, cx| Editor::for_buffer(buffer.clone(), None, window, cx));
    cx.run_until_parked();
    assert_eq!(
        highlighted(
            &later,
            LatheDecorationStyle::WavyUnderline,
            Tone::Warning,
            cx
        ),
        vec![10..16]
    );
    assert_eq!(messages(&later, cx), vec!["  never read".to_string()]);

    set(&buffer, "lint", "warnings", Vec::new(), cx).unwrap();
    for editor in [&editor, &later] {
        assert!(
            highlighted(
                editor,
                LatheDecorationStyle::WavyUnderline,
                Tone::Warning,
                cx
            )
            .is_empty()
        );
        assert!(
            messages(editor, cx).is_empty(),
            "clearing removes the messages"
        );
    }
}

#[gpui::test]
async fn test_layers_background_and_unload(cx: &mut TestAppContext) {
    init_test(cx);
    let buffer = cx.new(|cx| Buffer::local("abcdef", cx));
    let editor = cx.add_window(|window, cx| Editor::for_buffer(buffer.clone(), None, window, cx));
    cx.run_until_parked();

    set(
        &buffer,
        "a",
        "spell",
        vec![decoration(
            0..3,
            LatheDecorationStyle::Background,
            Tone::Success,
            None,
        )],
        cx,
    )
    .unwrap();
    assert!(has_background(&editor, Tone::Success, cx));

    for layer in 1..MAX_DECORATION_LAYERS {
        set(
            &buffer,
            "a",
            &format!("layer-{layer}"),
            vec![decoration(
                0..1,
                LatheDecorationStyle::Underline,
                Tone::Neutral,
                None,
            )],
            cx,
        )
        .unwrap();
    }
    let error = set(
        &buffer,
        "a",
        "one-too-many",
        vec![decoration(
            0..1,
            LatheDecorationStyle::Underline,
            Tone::Neutral,
            None,
        )],
        cx,
    )
    .unwrap_err();
    assert!(error.to_string().contains("at most"), "{error}");
    set(
        &buffer,
        "b",
        "own-layers",
        vec![decoration(
            3..6,
            LatheDecorationStyle::Underline,
            Tone::Error,
            None,
        )],
        cx,
    )
    .expect("the cap is per extension");

    let store = store(cx);
    store.update(cx, |store, cx| {
        store.retain_extensions(&HashSet::from_iter([Arc::<str>::from("b")]), cx)
    });
    cx.run_until_parked();
    assert!(
        !has_background(&editor, Tone::Success, cx),
        "an unloaded extension's decorations go away"
    );
    assert_eq!(
        highlighted(&editor, LatheDecorationStyle::Underline, Tone::Error, cx),
        vec![3..6]
    );
}

#[gpui::test]
async fn test_delegate_checks_version_and_ranges(cx: &mut TestAppContext) {
    init_test(cx);
    let buffer = cx.new(|cx| Buffer::local("hello", cx));
    let delegate =
        ExtensionBufferDelegate::new(buffer.downgrade(), ExtensionEditedBuffers::default());
    let mut async_cx = cx.to_async();
    let one = |range: Range<usize>| {
        vec![decoration(
            range,
            LatheDecorationStyle::Underline,
            Tone::Error,
            None,
        )]
    };

    let version = delegate.snapshot(&mut async_cx).unwrap().unwrap().version;
    let error = delegate
        .set_decorations(version, "ext".into(), "l".into(), one(0..99), &mut async_cx)
        .unwrap_err();
    assert!(format!("{error:#}").contains("past the end"), "{error:#}");
    delegate
        .set_decorations(version, "ext".into(), "l".into(), one(0..5), &mut async_cx)
        .expect("in bounds and current");
    delegate
        .set_decorations(version, "ext".into(), "l".into(), one(1..2), &mut async_cx)
        .expect("decorating doesn't use up the snapshot");

    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "x")], None, cx));
    let error = delegate
        .set_decorations(version, "ext".into(), "l".into(), one(0..1), &mut async_cx)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("changed since it was read"),
        "{error:#}"
    );
}
