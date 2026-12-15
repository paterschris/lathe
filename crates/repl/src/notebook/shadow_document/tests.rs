use super::*;

fn code(id: &str, source: &[&str]) -> Cell {
    Cell::Code {
        id: CellId::new(id).expect("test cell id should be valid"),
        metadata: serde_json::from_str("{}").expect("empty metadata should parse"),
        execution_count: None,
        source: source.iter().map(|line| line.to_string()).collect(),
        outputs: Vec::new(),
    }
}

fn markdown(id: &str, source: &[&str]) -> Cell {
    Cell::Markdown {
        id: CellId::new(id).expect("test cell id should be valid"),
        metadata: serde_json::from_str("{}").expect("empty metadata should parse"),
        source: source.iter().map(|line| line.to_string()).collect(),
        attachments: None,
    }
}

#[test]
fn test_projects_cells_into_percent_format() {
    let cells = [
        code("one", &["import x\n", "\n", "x.load()"]),
        markdown("two", &["# Notes\n", "\n", "Some prose"]),
        code("three", &["x.plot()"]),
    ];

    let document = ShadowDocument::from_cells(&cells, "#");

    assert_eq!(
        document.text(),
        "# %%\n\
         import x\n\
         \n\
         x.load()\n\
         \n\
         # %% [markdown]\n\
         # # Notes\n\
         #\n\
         # Some prose\n\
         \n\
         # %%\n\
         x.plot()\n"
    );
}

/// The whole point of the projection: a code cell's range must contain exactly
/// that cell's source, so an editor excerpting the range shows the cell.
#[test]
fn test_code_cell_ranges_cover_exactly_the_cell_source() {
    let cells = [
        code("one", &["import x\n", "\n", "x.load()"]),
        markdown("two", &["# Notes"]),
        code("three", &["x.plot()"]),
    ];

    let document = ShadowDocument::from_cells(&cells, "#");

    let sources: Vec<&str> = document
        .cells()
        .iter()
        .filter(|cell| cell.cell_type == CellType::Code)
        .map(|cell| document.source_for(cell))
        .collect();

    assert_eq!(sources, vec!["import x\n\nx.load()", "x.plot()"]);

    let ids: Vec<String> = document
        .code_cell_ranges()
        .map(|(id, _)| id.to_string())
        .collect();
    assert_eq!(ids, vec!["one".to_string(), "three".to_string()]);
}

/// Names defined in one cell have to be visible to the next one in the projected
/// document, which is the reason for building it at all.
#[test]
fn test_code_cells_share_one_scope() {
    let cells = [
        code("one", &["import pandas as pd"]),
        code("two", &["pd.DataFrame()"]),
    ];

    let document = ShadowDocument::from_cells(&cells, "#");

    let import_position = document
        .text()
        .find("import pandas")
        .expect("import should be present");
    let use_position = document
        .text()
        .find("pd.DataFrame")
        .expect("use should be present");
    assert!(
        import_position < use_position,
        "the import must precede its use in the projected document:\n{}",
        document.text()
    );
}

#[test]
fn test_round_trips_through_percent_format() {
    let cells = [
        code("one", &["import x\n", "\n", "x.load()"]),
        markdown("two", &["# Notes\n", "\n", "Some prose"]),
        code("three", &["x.plot()"]),
    ];

    let document = ShadowDocument::from_cells(&cells, "#");
    let parsed = ShadowDocument::parse(document.text(), "#");

    assert_eq!(
        parsed,
        vec![
            ParsedCell {
                cell_type: CellType::Code,
                source: "import x\n\nx.load()".to_string(),
            },
            ParsedCell {
                cell_type: CellType::Markdown,
                source: "# Notes\n\nSome prose".to_string(),
            },
            ParsedCell {
                cell_type: CellType::Code,
                source: "x.plot()".to_string(),
            },
        ]
    );
}

#[test]
fn test_parses_markers_written_by_other_tools() {
    // jupytext writes markers with cell metadata, and some files omit the space
    // after the comment character.
    let text = "#%%\n\
                a = 1\n\
                \n\
                # %% [markdown]\n\
                # heading\n\
                \n\
                # %% tags=[\"skip\"]\n\
                b = 2\n";

    let parsed = ShadowDocument::parse(text, "#");

    assert_eq!(
        parsed,
        vec![
            ParsedCell {
                cell_type: CellType::Code,
                source: "a = 1".to_string(),
            },
            ParsedCell {
                cell_type: CellType::Markdown,
                source: "heading".to_string(),
            },
            ParsedCell {
                cell_type: CellType::Code,
                source: "b = 2".to_string(),
            },
        ]
    );
}

#[test]
fn test_parses_leading_code_without_a_marker() {
    let parsed = ShadowDocument::parse("a = 1\n\n# %%\nb = 2\n", "#");

    assert_eq!(
        parsed,
        vec![
            ParsedCell {
                cell_type: CellType::Code,
                source: "a = 1".to_string(),
            },
            ParsedCell {
                cell_type: CellType::Code,
                source: "b = 2".to_string(),
            },
        ]
    );
}

#[test]
fn test_blank_markdown_lines_do_not_gain_trailing_whitespace() {
    let cells = [markdown("one", &["a\n", "\n", "b"])];

    let document = ShadowDocument::from_cells(&cells, "#");

    assert!(
        !document.text().contains("# \n"),
        "a blank markdown line should be `#`, not `# `:\n{:?}",
        document.text()
    );
    assert_eq!(
        ShadowDocument::parse(document.text(), "#")[0].source,
        "a\n\nb"
    );
}

/// Regions have to tile the document with no gap and no overlap, because
/// inserting and removing cells works by editing exactly one region.
#[test]
fn test_regions_tile_the_document() {
    let cells = [
        code("one", &["import x\n", "\n", "x.load()"]),
        markdown("two", &["# Notes"]),
        code("three", &["x.plot()"]),
    ];

    let document = ShadowDocument::from_cells(&cells, "#");

    let mut expected_start = 0;
    for cell in document.cells() {
        assert_eq!(
            cell.region_range.start, expected_start,
            "region for {:?} should start where the previous one ended",
            cell.id
        );
        assert!(
            cell.region_range.start <= cell.source_range.start
                && cell.source_range.end <= cell.region_range.end,
            "source must sit inside its region for {:?}",
            cell.id
        );
        expected_start = cell.region_range.end;
    }
    assert_eq!(
        expected_start,
        document.text().len(),
        "regions should cover the whole document"
    );
}

/// Removing a cell's region must leave text that still parses into the remaining
/// cells, which is what makes incremental deletion safe.
#[test]
fn test_removing_a_region_leaves_a_well_formed_document() {
    let cells = [
        code("one", &["a = 1"]),
        markdown("two", &["# Notes"]),
        code("three", &["b = 2"]),
    ];

    let document = ShadowDocument::from_cells(&cells, "#");
    let middle = document.cells()[1].region_range.clone();

    let mut text = document.text().to_string();
    text.replace_range(middle, "");

    assert_eq!(
        ShadowDocument::parse(&text, "#"),
        vec![
            ParsedCell {
                cell_type: CellType::Code,
                source: "a = 1".to_string(),
            },
            ParsedCell {
                cell_type: CellType::Code,
                source: "b = 2".to_string(),
            },
        ]
    );
}

#[test]
fn test_reconcile_keeps_cells_that_line_up() {
    let existing = [CellType::Code, CellType::Markdown, CellType::Code];
    let parsed = vec![
        ParsedCell {
            cell_type: CellType::Code,
            source: "a = 1".into(),
        },
        ParsedCell {
            cell_type: CellType::Markdown,
            source: "# Notes".into(),
        },
        ParsedCell {
            cell_type: CellType::Code,
            source: "b = 2".into(),
        },
    ];

    let result = reconcile_cells(&existing, &parsed);

    assert!(
        result
            .iter()
            .all(|entry| matches!(entry, CellReconciliation::Kept { .. })),
        "unchanged structure should keep every cell, and with it their outputs: {result:?}"
    );
}

#[test]
fn test_reconcile_treats_a_type_change_as_a_new_cell() {
    let existing = [CellType::Code];
    let parsed = vec![ParsedCell {
        cell_type: CellType::Markdown,
        source: "# Notes".into(),
    }];

    assert_eq!(
        reconcile_cells(&existing, &parsed),
        vec![CellReconciliation::Added {
            cell_type: CellType::Markdown,
            source: "# Notes".into(),
        }],
        "a code cell's outputs would be meaningless carried onto prose"
    );
}

#[test]
fn test_reconcile_handles_added_and_removed_cells() {
    let existing = [CellType::Code, CellType::Code];

    let added = vec![
        ParsedCell {
            cell_type: CellType::Code,
            source: "a = 1".into(),
        },
        ParsedCell {
            cell_type: CellType::Code,
            source: "b = 2".into(),
        },
        ParsedCell {
            cell_type: CellType::Code,
            source: "c = 3".into(),
        },
    ];
    let result = reconcile_cells(&existing, &added);
    assert_eq!(result.len(), 3);
    assert!(matches!(result[2], CellReconciliation::Added { .. }));

    let removed = vec![ParsedCell {
        cell_type: CellType::Code,
        source: "a = 1".into(),
    }];
    let result = reconcile_cells(&existing, &removed);
    assert_eq!(
        result.len(),
        1,
        "the notebook shrinks to what the document holds"
    );
    assert!(matches!(
        result[0],
        CellReconciliation::Kept { index: 0, .. }
    ));
}

/// A cell with no content is still a cell. Dropping it on parse deleted empty cells
/// from the notebook every time the source view round-tripped, which is how it was
/// found: toggling the view took a 26 cell notebook to 25.
#[test]
fn test_empty_cells_survive_a_round_trip() {
    let cells = [
        code("one", &["a = 1"]),
        code("blank", &[""]),
        code("three", &["c = 3"]),
    ];

    let document = ShadowDocument::from_cells(&cells, "#");
    let parsed = ShadowDocument::parse(document.text(), "#");

    assert_eq!(parsed.len(), 3, "no cell should be lost: {parsed:?}");
    assert_eq!(parsed[1].source, "", "the middle cell is still empty");
}

#[test]
fn test_a_trailing_empty_cell_survives() {
    let cells = [code("one", &["a = 1"]), code("last", &[""])];

    let document = ShadowDocument::from_cells(&cells, "#");
    let parsed = ShadowDocument::parse(document.text(), "#");

    assert_eq!(
        parsed.len(),
        2,
        "a notebook ending in a blank cell keeps it"
    );
    assert_eq!(parsed[1].source, "");
}

#[test]
fn test_empty_notebook_projects_to_empty_text() {
    let document = ShadowDocument::from_cells(&[], "#");

    assert_eq!(document.text(), "");
    assert!(document.cells().is_empty());
    assert!(ShadowDocument::parse("", "#").is_empty());
}
