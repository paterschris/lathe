use super::*;

use editor::{Editor, EditorMode, MultiBuffer, PathKey, SizingBehavior};
use gpui::{AppContext as _, TestAppContext};
use multi_buffer::{ExcerptRange, MultiBufferPoint};
use nbformat::v4::Cell;
use project::{FakeFs, Project};
use settings::SettingsStore;

fn code(id: &str, source: &[&str]) -> Cell {
    Cell::Code {
        id: CellId::new(id).expect("test cell id should be valid"),
        metadata: serde_json::from_str("{}").expect("empty metadata should parse"),
        execution_count: None,
        source: source.iter().map(|line| line.to_string()).collect(),
        outputs: Vec::new(),
    }
}

async fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
    });
}

#[gpui::test]
async fn test_cell_editor_over_an_excerpt_shows_one_cell(cx: &mut TestAppContext) {
    init(cx).await;

    let document = ShadowDocument::from_cells(
        &[
            code(
                "one",
                &["import pandas as pd\n", "\n", "frame = pd.DataFrame()"],
            ),
            code("two", &["frame.head()"]),
        ],
        "#",
    );

    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [] as [&std::path::Path; 0], cx).await;

    // The shared document the language server would see, registered with the
    // project rather than detached like today's per-cell buffers.
    let shadow_buffer = project.update(cx, |project, cx| {
        project.create_local_buffer(document.text(), None, true, cx)
    });

    let second_cell = document
        .cells()
        .iter()
        .find(|cell| cell.id.to_string() == "two")
        .expect("second cell should exist")
        .clone();

    let (cell_editor, expected_source) = cx.update(|cx| {
        let snapshot = shadow_buffer.read(cx).snapshot();
        let range = snapshot.offset_to_point(second_cell.source_range.start)
            ..snapshot.offset_to_point(second_cell.source_range.end);

        let multi_buffer = cx.new(|cx| {
            let mut multi_buffer = MultiBuffer::new(language::Capability::ReadWrite);
            multi_buffer.set_excerpt_ranges_for_path(
                PathKey::for_buffer(&shadow_buffer, cx),
                shadow_buffer.clone(),
                &snapshot,
                vec![ExcerptRange::new(range)],
                cx,
            );
            multi_buffer
        });

        (multi_buffer, document.source_for(&second_cell).to_string())
    });

    let cx = cx.add_empty_window();
    let editor = cx.update(|window, cx| {
        cx.new(|cx| {
            Editor::new(
                EditorMode::Full {
                    scale_ui_elements_with_buffer_font_size: false,
                    show_active_line_background: false,
                    sizing_behavior: SizingBehavior::SizeByContent,
                },
                cell_editor,
                // The project the detached per-cell buffers never had.
                Some(project.clone()),
                window,
                cx,
            )
        })
    });

    let shown = cx.update(|_window, cx| editor.read(cx).text(cx));
    assert_eq!(
        shown, expected_source,
        "an editor over one excerpt should show exactly that cell"
    );
    assert!(
        !shown.contains("import pandas"),
        "it must not show the neighbouring cell: {shown:?}"
    );
}

#[gpui::test]
async fn test_editing_a_cell_reaches_the_shared_buffer(cx: &mut TestAppContext) {
    init(cx).await;

    let document = ShadowDocument::from_cells(
        &[
            code("one", &["import pandas as pd"]),
            code("two", &["frame.head()"]),
        ],
        "#",
    );

    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [] as [&std::path::Path; 0], cx).await;
    let shadow_buffer = project.update(cx, |project, cx| {
        project.create_local_buffer(document.text(), None, true, cx)
    });

    let second_cell = document
        .cells()
        .iter()
        .find(|cell| cell.id.to_string() == "two")
        .expect("second cell should exist")
        .clone();

    let multi_buffer = cx.update(|cx| {
        let snapshot = shadow_buffer.read(cx).snapshot();
        let range = snapshot.offset_to_point(second_cell.source_range.start)
            ..snapshot.offset_to_point(second_cell.source_range.end);
        cx.new(|cx| {
            let mut multi_buffer = MultiBuffer::new(language::Capability::ReadWrite);
            multi_buffer.set_excerpt_ranges_for_path(
                PathKey::for_buffer(&shadow_buffer, cx),
                shadow_buffer.clone(),
                &snapshot,
                vec![ExcerptRange::new(range)],
                cx,
            );
            multi_buffer
        })
    });

    let cx = cx.add_empty_window();
    let editor = cx.update(|window, cx| {
        cx.new(|cx| {
            Editor::new(
                EditorMode::Full {
                    scale_ui_elements_with_buffer_font_size: false,
                    show_active_line_background: false,
                    sizing_behavior: SizingBehavior::SizeByContent,
                },
                multi_buffer,
                Some(project.clone()),
                window,
                cx,
            )
        })
    });

    // `Editor::set_text` asserts a singleton buffer, so an excerpt-backed cell
    // editor has to go through the multibuffer edit path. This is the path real
    // typing takes, and the property under test is that it reaches the shared
    // buffer at all.
    cx.update(|_window, cx| {
        editor.update(cx, |editor, cx| {
            let end = editor.buffer().read(cx).read(cx).max_point();
            editor.buffer().update(cx, |buffer, cx| {
                buffer.edit(
                    [(MultiBufferPoint::zero()..end, "frame.describe()")],
                    None,
                    cx,
                );
            });
        })
    });

    let shared_text = cx.update(|_window, cx| shadow_buffer.read(cx).text());
    assert!(
        shared_text.contains("frame.describe()"),
        "the edit should land in the shared buffer a language server reads:\n{shared_text}"
    );
    assert!(
        shared_text.contains("import pandas as pd"),
        "the other cell must be untouched:\n{shared_text}"
    );
}
