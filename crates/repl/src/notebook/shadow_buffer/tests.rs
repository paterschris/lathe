use super::*;

use gpui::TestAppContext;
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

fn cell_id(id: &str) -> CellId {
    CellId::new(id).expect("test cell id should be valid")
}

async fn test_project(cx: &mut TestAppContext) -> Entity<Project> {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
    });
    let fs = FakeFs::new(cx.executor());
    Project::test(fs, [] as [&std::path::Path; 0], cx).await
}

#[gpui::test]
async fn test_tracks_cell_sources(cx: &mut TestAppContext) {
    let project = test_project(cx).await;
    let cells = [
        code("one", &["import x\n", "\n", "x.load()"]),
        code("two", &["x.plot()"]),
    ];

    let shadow = cx.update(|cx| ShadowBuffer::new(&project, &cells, None, "#", cx));

    cx.update(|cx| {
        assert_eq!(
            shadow.source_for(&cell_id("one"), cx).as_deref(),
            Some("import x\n\nx.load()")
        );
        assert_eq!(
            shadow.source_for(&cell_id("two"), cx).as_deref(),
            Some("x.plot()")
        );
    });
}

/// The reason for anchoring rather than storing offsets: editing one cell must not
/// break every cell after it.
#[gpui::test]
async fn test_editing_one_cell_keeps_later_cells_addressable(cx: &mut TestAppContext) {
    let project = test_project(cx).await;
    let cells = [code("one", &["a = 1"]), code("two", &["b = 2"])];

    let shadow = cx.update(|cx| ShadowBuffer::new(&project, &cells, None, "#", cx));

    let range = cx
        .update(|cx| shadow.source_range(&cell_id("one"), cx))
        .expect("first cell should have a range");

    shadow.buffer().update(cx, |buffer, cx| {
        buffer.edit([(range, "a = 1\nimport a_much_longer_name_here")], None, cx);
    });

    cx.update(|cx| {
        assert_eq!(
            shadow.source_for(&cell_id("one"), cx).as_deref(),
            Some("a = 1\nimport a_much_longer_name_here"),
            "the edited cell should report its new text"
        );
        assert_eq!(
            shadow.source_for(&cell_id("two"), cx).as_deref(),
            Some("b = 2"),
            "the following cell should still resolve after the edit shifted it"
        );
    });
}

#[gpui::test]
async fn test_inserting_a_cell_keeps_the_document_parseable(cx: &mut TestAppContext) {
    let project = test_project(cx).await;
    let cells = [code("one", &["a = 1"]), code("two", &["b = 2"])];

    let mut shadow = cx.update(|cx| ShadowBuffer::new(&project, &cells, None, "#", cx));

    cx.update(|cx| {
        shadow.insert_code_cell(cell_id("inserted"), Some(&cell_id("one")), cx);
    });

    let sources = cx.update(|cx| {
        (
            shadow.source_for(&cell_id("one"), cx),
            shadow.source_for(&cell_id("inserted"), cx),
            shadow.source_for(&cell_id("two"), cx),
        )
    });

    assert_eq!(sources.0.as_deref(), Some("a = 1"));
    assert_eq!(sources.1.as_deref(), Some(""), "a new cell starts empty");
    assert_eq!(sources.2.as_deref(), Some("b = 2"));

    // An empty cell still exists. Dropping it here would delete it from the
    // notebook every time the source view round-trips.
    let parsed = cx.update(|cx| shadow.to_cells(cx));
    assert_eq!(
        parsed.len(),
        3,
        "the inserted empty cell must survive parsing: {parsed:?}"
    );
    assert_eq!(parsed[1].1, "", "and it is still empty");
}

/// Typing into a freshly inserted cell has to land in that cell, not in its
/// neighbours. This is the case the anchor biases exist for.
#[gpui::test]
async fn test_typing_into_an_inserted_cell_stays_in_it(cx: &mut TestAppContext) {
    let project = test_project(cx).await;
    let cells = [code("one", &["a = 1"]), code("two", &["b = 2"])];

    let mut shadow = cx.update(|cx| ShadowBuffer::new(&project, &cells, None, "#", cx));
    cx.update(|cx| {
        shadow.insert_code_cell(cell_id("inserted"), Some(&cell_id("one")), cx);
    });

    let range = cx
        .update(|cx| shadow.source_range(&cell_id("inserted"), cx))
        .expect("inserted cell should have a range");
    shadow.buffer().update(cx, |buffer, cx| {
        buffer.edit([(range, "c = 3")], None, cx);
    });

    cx.update(|cx| {
        assert_eq!(
            shadow.source_for(&cell_id("one"), cx).as_deref(),
            Some("a = 1")
        );
        assert_eq!(
            shadow.source_for(&cell_id("inserted"), cx).as_deref(),
            Some("c = 3")
        );
        assert_eq!(
            shadow.source_for(&cell_id("two"), cx).as_deref(),
            Some("b = 2")
        );
    });

    let parsed = cx.update(|cx| shadow.to_cells(cx));
    let sources: Vec<String> = parsed.into_iter().map(|(_, source)| source).collect();
    assert_eq!(
        sources,
        vec![
            "a = 1".to_string(),
            "c = 3".to_string(),
            "b = 2".to_string()
        ],
        "the inserted cell should appear between its neighbours"
    );
}

#[gpui::test]
async fn test_removing_a_cell_leaves_the_others_intact(cx: &mut TestAppContext) {
    let project = test_project(cx).await;
    let cells = [
        code("one", &["a = 1"]),
        code("two", &["b = 2"]),
        code("three", &["c = 3"]),
    ];

    let mut shadow = cx.update(|cx| ShadowBuffer::new(&project, &cells, None, "#", cx));
    cx.update(|cx| {
        shadow.remove_cell(&cell_id("two"), cx);
    });

    cx.update(|cx| {
        assert_eq!(
            shadow.source_for(&cell_id("one"), cx).as_deref(),
            Some("a = 1")
        );
        assert_eq!(shadow.source_for(&cell_id("two"), cx), None);
        assert_eq!(
            shadow.source_for(&cell_id("three"), cx).as_deref(),
            Some("c = 3")
        );
    });

    let sources: Vec<String> = cx
        .update(|cx| shadow.to_cells(cx))
        .into_iter()
        .map(|(_, source)| source)
        .collect();
    assert_eq!(sources, vec!["a = 1".to_string(), "c = 3".to_string()]);
}

#[gpui::test]
async fn test_rebuild_reflows_after_reordering(cx: &mut TestAppContext) {
    let project = test_project(cx).await;
    let cells = [code("one", &["a = 1"]), code("two", &["b = 2"])];

    let mut shadow = cx.update(|cx| ShadowBuffer::new(&project, &cells, None, "#", cx));

    let reordered = [code("two", &["b = 2"]), code("one", &["a = 1"])];
    cx.update(|cx| {
        shadow.rebuild(&reordered, cx);
    });

    let sources: Vec<String> = cx
        .update(|cx| shadow.to_cells(cx))
        .into_iter()
        .map(|(_, source)| source)
        .collect();
    assert_eq!(sources, vec!["b = 2".to_string(), "a = 1".to_string()]);

    cx.update(|cx| {
        assert_eq!(
            shadow.source_for(&cell_id("one"), cx).as_deref(),
            Some("a = 1")
        );
        assert_eq!(
            shadow.source_for(&cell_id("two"), cx).as_deref(),
            Some("b = 2")
        );
    });
}

/// Moving a cell must reorder the text and leave every other cell's anchors valid,
/// so only the moved cell's editor needs re-excerpting.
#[gpui::test]
async fn test_moving_a_cell_reorders_text_and_keeps_others_valid(cx: &mut TestAppContext) {
    let project = test_project(cx).await;
    let cells = [
        code("one", &["a = 1"]),
        code("two", &["b = 2"]),
        code("three", &["c = 3"]),
    ];

    let mut shadow = cx.update(|cx| ShadowBuffer::new(&project, &cells, None, "#", cx));

    // Move the last cell to the top.
    let new_range = cx.update(|cx| shadow.move_cell(&cell_id("three"), None, cx));
    assert!(
        new_range.is_some(),
        "a moved cell should report a new range"
    );

    let sources: Vec<String> = cx
        .update(|cx| shadow.to_cells(cx))
        .into_iter()
        .map(|(_, source)| source)
        .collect();
    assert_eq!(
        sources,
        vec![
            "c = 3".to_string(),
            "a = 1".to_string(),
            "b = 2".to_string()
        ]
    );

    cx.update(|cx| {
        for (id, expected) in [("one", "a = 1"), ("two", "b = 2"), ("three", "c = 3")] {
            assert_eq!(
                shadow.source_for(&cell_id(id), cx).as_deref(),
                Some(expected),
                "{id} should still resolve after the move"
            );
        }
    });
}

/// A move in the middle of the buffer, which exercises the separator handling that
/// a move to either end does not.
#[gpui::test]
async fn test_moving_a_cell_into_the_middle(cx: &mut TestAppContext) {
    let project = test_project(cx).await;
    let cells = [
        code("one", &["a = 1"]),
        code("two", &["b = 2"]),
        code("three", &["c = 3"]),
    ];

    let mut shadow = cx.update(|cx| ShadowBuffer::new(&project, &cells, None, "#", cx));
    cx.update(|cx| shadow.move_cell(&cell_id("one"), Some(&cell_id("two")), cx));

    let sources: Vec<String> = cx
        .update(|cx| shadow.to_cells(cx))
        .into_iter()
        .map(|(_, source)| source)
        .collect();
    assert_eq!(
        sources,
        vec![
            "b = 2".to_string(),
            "a = 1".to_string(),
            "c = 3".to_string()
        ]
    );
}

#[test]
fn test_sidecar_path_sits_beside_the_notebook() {
    let notebook = ProjectPath {
        worktree_id: project::WorktreeId::from_usize(0),
        path: RelPath::new_test("analysis/notes.ipynb").into_arc(),
    };

    let sidecar = SidecarPath::for_notebook(&notebook, "py").expect("should derive a path");

    assert_eq!(
        sidecar.project_path.path.as_unix_str(),
        "analysis/.notes.lathe.py",
        "the sidecar belongs next to the notebook so relative imports resolve"
    );
    assert_eq!(sidecar.project_path.worktree_id, notebook.worktree_id);
}

#[test]
fn test_sidecar_path_at_the_worktree_root() {
    let notebook = ProjectPath {
        worktree_id: project::WorktreeId::from_usize(0),
        path: RelPath::new_test("notes.ipynb").into_arc(),
    };

    let sidecar = SidecarPath::for_notebook(&notebook, "py").expect("should derive a path");
    assert_eq!(sidecar.project_path.path.as_unix_str(), ".notes.lathe.py");
}
