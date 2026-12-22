use super::diff_parsing::{parse_hunk_new_start, parse_hunk_old_start};
use super::{
    ParsedDiffLine, base_from_patch, iso_calendar_date, parse_unified_diff, reconstruct_file_texts,
};

/// Renders a parsed hunk back into marker-prefixed lines, so assertions read
/// like the diff they came from.
fn rendered(lines: &[ParsedDiffLine]) -> Vec<String> {
    lines
        .iter()
        .map(|line| match line {
            ParsedDiffLine::Context(text) => format!(" {text}"),
            ParsedDiffLine::Addition(text) => format!("+{text}"),
            ParsedDiffLine::Deletion(text) => format!("-{text}"),
        })
        .collect()
}

#[test]
fn parses_a_single_file_with_one_hunk() {
    let diff = concat!(
        "diff --git a/src/main.rs b/src/main.rs\n",
        "index 1234567..89abcde 100644\n",
        "--- a/src/main.rs\n",
        "+++ b/src/main.rs\n",
        "@@ -1,3 +1,4 @@\n",
        " fn main() {\n",
        "-    println!(\"old\");\n",
        "+    println!(\"new\");\n",
        "+    println!(\"extra\");\n",
        " }\n",
    );
    let files = parse_unified_diff(diff);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "src/main.rs");
    assert_eq!(files[0].hunks.len(), 1);
    assert_eq!(files[0].hunks[0].new_start, 1);
    assert_eq!(
        rendered(&files[0].hunks[0].lines),
        vec![
            " fn main() {",
            "-    println!(\"old\");",
            "+    println!(\"new\");",
            "+    println!(\"extra\");",
            " }",
        ]
    );
}

#[test]
fn parses_multiple_files_and_hunks() {
    let diff = concat!(
        "diff --git a/a.txt b/a.txt\n",
        "--- a/a.txt\n",
        "+++ b/a.txt\n",
        "@@ -1,1 +1,1 @@\n",
        "-one\n",
        "+ONE\n",
        "@@ -10,2 +10,2 @@\n",
        " ten\n",
        "-eleven\n",
        "+ELEVEN\n",
        "diff --git a/b.txt b/b.txt\n",
        "--- a/b.txt\n",
        "+++ b/b.txt\n",
        "@@ -5,1 +5,2 @@\n",
        " five\n",
        "+six\n",
    );
    let files = parse_unified_diff(diff);
    assert_eq!(
        files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        vec!["a.txt", "b.txt"]
    );
    assert_eq!(files[0].hunks.len(), 2);
    assert_eq!(files[0].hunks[0].new_start, 1);
    assert_eq!(files[0].hunks[1].new_start, 10);
    assert_eq!(files[1].hunks.len(), 1);
    assert_eq!(files[1].hunks[0].new_start, 5);
}

#[test]
fn parses_added_and_deleted_files() {
    let diff = concat!(
        "diff --git a/added.txt b/added.txt\n",
        "new file mode 100644\n",
        "--- /dev/null\n",
        "+++ b/added.txt\n",
        "@@ -0,0 +1,2 @@\n",
        "+first\n",
        "+second\n",
        "diff --git a/gone.txt b/gone.txt\n",
        "deleted file mode 100644\n",
        "--- a/gone.txt\n",
        "+++ /dev/null\n",
        "@@ -1,1 +0,0 @@\n",
        "-bye\n",
    );
    let files = parse_unified_diff(diff);
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].path, "added.txt");
    assert!(!files[0].deleted);
    assert_eq!(files[0].old_path, None);
    // A deletion has no `+++ b/` line, so it keeps its old path.
    assert_eq!(files[1].path, "gone.txt");
    assert!(files[1].deleted);
    assert_eq!(rendered(&files[1].hunks[0].lines), vec!["-bye"]);
}

#[test]
fn drops_no_newline_markers_and_tolerates_binary_files() {
    let diff = concat!(
        "diff --git a/bin.dat b/bin.dat\n",
        "Binary files a/bin.dat and b/bin.dat differ\n",
        "diff --git a/t.txt b/t.txt\n",
        "--- a/t.txt\n",
        "+++ b/t.txt\n",
        "@@ -1,1 +1,1 @@\n",
        "-old\n",
        "\\ No newline at end of file\n",
        "+new\n",
    );
    let files = parse_unified_diff(diff);
    assert_eq!(files.len(), 2);
    // The binary file is kept as an entry with no hunks rather than dropped,
    // so the file list still reflects everything the PR touches.
    assert_eq!(files[0].hunks.len(), 0);
    assert_eq!(rendered(&files[1].hunks[0].lines), vec!["-old", "+new"]);
}

#[test]
fn keeps_a_trailing_file_that_has_no_hunks() {
    let diff = concat!(
        "diff --git a/t.txt b/t.txt\n",
        "--- a/t.txt\n",
        "+++ b/t.txt\n",
        "@@ -1,1 +1,1 @@\n",
        "-old\n",
        "+new\n",
        "diff --git a/bin.dat b/bin.dat\n",
        "Binary files a/bin.dat and b/bin.dat differ\n",
    );
    let files = parse_unified_diff(diff);
    // The binary entry closes the diff with no hunk pending; it must still
    // survive the final flush.
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].hunks.len(), 1);
    assert_eq!(files[1].hunks.len(), 0);
}

#[test]
fn base_comes_from_the_patch_not_the_target_tip() {
    // The PR keeps postgis 13 while the target branch moved to 16 since the
    // branch was cut. The patch, diffed against the merge base, doesn't touch
    // the image line, so the base rebuilt from it doesn't either.
    let head = "version: \"3.5\"\n\nservices:\n  postgres:\n    image: postgis/postgis:13-3.1-alpine\n    command: postgres -c config_file=/etc/postgresql/postgresql.conf\n    ports:\n";
    let patch = "diff --git a/docker-compose.dev.yml b/docker-compose.dev.yml\n--- a/docker-compose.dev.yml\n+++ b/docker-compose.dev.yml\n@@ -1,8 +1,7 @@\n-version: '3.5'\n+version: \"3.5\"\n \n services:\n-\n   postgres:\n     image: postgis/postgis:13-3.1-alpine\n-    command: postgres -c 'max_connections=200'\n+    command: postgres -c config_file=/etc/postgresql/postgresql.conf\n     ports:\n";
    let files = parse_unified_diff(patch);
    let base = base_from_patch(head, &files[0].hunks).unwrap().unwrap();
    assert_eq!(
        base,
        "version: '3.5'\n\nservices:\n\n  postgres:\n    image: postgis/postgis:13-3.1-alpine\n    command: postgres -c 'max_connections=200'\n    ports:\n"
    );
}

#[test]
fn base_from_patch_handles_added_files_and_mismatches() {
    let added = parse_unified_diff(
        "diff --git a/n.rs b/n.rs\n--- /dev/null\n+++ b/n.rs\n@@ -0,0 +1,2 @@\n+a\n+b\n",
    );
    assert_eq!(base_from_patch("a\nb\n", &added[0].hunks), Some(None));
    // A patch that no longer matches the head gives up, so the caller can fetch.
    let stale = parse_unified_diff(
        "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n keep\n-old\n+new\n",
    );
    assert_eq!(
        base_from_patch("keep\nsomething else\n", &stale[0].hunks),
        None
    );
    // Lines outside the hunks are carried over; a later hunk keeps its offset.
    let two = parse_unified_diff(
        "diff --git a/y b/y\n--- a/y\n+++ b/y\n@@ -1 +1 @@\n-a\n+A\n@@ -4,2 +4,3 @@\n d\n+D\n e\n",
    );
    assert_eq!(
        base_from_patch("A\nb\nc\nd\nD\ne\nf", &two[0].hunks),
        Some(Some("a\nb\nc\nd\ne\nf".to_string()))
    );
}

#[test]
fn parse_unified_diff_handles_empty_input() {
    assert!(parse_unified_diff("").is_empty());
}

#[test]
fn parses_hunk_headers() {
    assert_eq!(parse_hunk_new_start("@@ -1,3 +1,4 @@"), Some(1));
    assert_eq!(
        parse_hunk_new_start("@@ -10,2 +25,7 @@ fn context()"),
        Some(25)
    );
    // A single-line hunk omits the count.
    assert_eq!(parse_hunk_new_start("@@ -1 +1 @@"), Some(1));
    assert_eq!(parse_hunk_new_start("not a hunk header"), None);
}

#[test]
fn reconstructs_base_and_head_text_from_a_patch() {
    let diff = concat!(
        "diff --git a/f.txt b/f.txt\n",
        "--- a/f.txt\n",
        "+++ b/f.txt\n",
        "@@ -1,3 +1,3 @@\n",
        " keep\n",
        "-drop\n",
        "+add\n",
        " tail\n",
    );
    let files = parse_unified_diff(diff);
    let rebuilt = reconstruct_file_texts(&files[0]);
    let (base, head, line_to_row) = (rebuilt.base_text, rebuilt.head_text, rebuilt.line_to_row);

    assert_eq!(base.as_deref(), Some("keep\ndrop\ntail\n"));
    assert_eq!(head, "keep\nadd\ntail\n");
    // New-file lines 1..=3 map onto consecutive rows of the reconstructed
    // buffer; deletions occupy no row on the new side.
    assert_eq!(line_to_row.get(&1), Some(&0));
    assert_eq!(line_to_row.get(&2), Some(&1));
    assert_eq!(line_to_row.get(&3), Some(&2));
}

#[test]
fn reconstructed_line_map_respects_hunk_offsets() {
    let diff = concat!(
        "diff --git a/f.txt b/f.txt\n",
        "--- a/f.txt\n",
        "+++ b/f.txt\n",
        "@@ -1,1 +1,1 @@\n",
        " top\n",
        "@@ -50,2 +50,2 @@\n",
        " fifty\n",
        "+fiftyone\n",
    );
    let files = parse_unified_diff(diff);
    let rebuilt = reconstruct_file_texts(&files[0]);
    let (head, line_to_row) = (rebuilt.head_text, rebuilt.line_to_row);

    // Only the hunks' own lines exist in the buffer, so rows stay dense even
    // though the file lines they represent are far apart.
    assert_eq!(head, "top\nfifty\nfiftyone\n");
    assert_eq!(line_to_row.get(&1), Some(&0));
    assert_eq!(line_to_row.get(&50), Some(&1));
    assert_eq!(line_to_row.get(&51), Some(&2));
    assert_eq!(line_to_row.get(&2), None);
}

#[test]
fn reconstruction_maps_old_side_lines_for_deletions() {
    let diff = concat!(
        "diff --git a/f.txt b/f.txt\n",
        "--- a/f.txt\n",
        "+++ b/f.txt\n",
        "@@ -10,3 +20,3 @@\n",
        " keep\n",
        "-gone\n",
        "+added\n",
        " tail\n",
    );
    let files = parse_unified_diff(diff);
    assert_eq!(files[0].hunks[0].old_start, 10);
    assert_eq!(files[0].hunks[0].new_start, 20);
    let rebuilt = reconstruct_file_texts(&files[0]);

    // Old side: lines 10, 11, 12 are keep/gone/tail, consecutive in the base.
    assert_eq!(rebuilt.old_line_to_row.get(&10), Some(&0));
    assert_eq!(rebuilt.old_line_to_row.get(&11), Some(&1));
    assert_eq!(rebuilt.old_line_to_row.get(&12), Some(&2));
    // New side skips the deletion and numbers from the hunk's own start.
    assert_eq!(rebuilt.line_to_row.get(&20), Some(&0));
    assert_eq!(rebuilt.line_to_row.get(&21), Some(&1));
    assert_eq!(rebuilt.line_to_row.get(&22), Some(&2));
    // A deleted line has no row on the new side at all.
    assert_eq!(rebuilt.head_text, "keep\nadded\ntail\n");
    assert_eq!(rebuilt.base_text.as_deref(), Some("keep\ngone\ntail\n"));
}

#[test]
fn parses_old_side_hunk_headers() {
    assert_eq!(parse_hunk_old_start("@@ -1,3 +1,4 @@"), Some(1));
    assert_eq!(
        parse_hunk_old_start("@@ -42,2 +25,7 @@ fn context()"),
        Some(42)
    );
    assert_eq!(parse_hunk_old_start("@@ -7 +7 @@"), Some(7));
    assert_eq!(parse_hunk_old_start("not a hunk header"), None);
}

#[test]
fn reconstructing_an_added_file_reports_no_base_text() {
    let diff = concat!(
        "diff --git a/new.txt b/new.txt\n",
        "--- /dev/null\n",
        "+++ b/new.txt\n",
        "@@ -0,0 +1,2 @@\n",
        "+one\n",
        "+two\n",
    );
    let files = parse_unified_diff(diff);
    let rebuilt = reconstruct_file_texts(&files[0]);
    let (base, head) = (rebuilt.base_text, rebuilt.head_text);
    assert_eq!(base, None);
    assert_eq!(head, "one\ntwo\n");
}

#[test]
fn iso_calendar_date_extracts_date_portion() {
    // Bitbucket-style timestamp with fractional seconds and offset.
    assert_eq!(
        iso_calendar_date("2026-05-19T12:34:56.789000+00:00").as_deref(),
        Some("2026-05-19")
    );
    // GitHub-style timestamp with a `Z` suffix.
    assert_eq!(
        iso_calendar_date("2026-01-04T05:06:07Z").as_deref(),
        Some("2026-01-04")
    );
    // A bare date is accepted as-is.
    assert_eq!(
        iso_calendar_date("2026-05-19").as_deref(),
        Some("2026-05-19")
    );
}

#[test]
fn iso_calendar_date_rejects_malformed_input() {
    assert_eq!(iso_calendar_date(""), None);
    assert_eq!(iso_calendar_date("not-a-date"), None);
    assert_eq!(iso_calendar_date("2026-5-9T00:00:00Z"), None);
    assert_eq!(iso_calendar_date("20260519"), None);
}

#[test]
fn header_like_lines_inside_a_hunk_stay_diff_lines() {
    let diff = concat!(
        "diff --git a/notes.md b/notes.md\n",
        "--- a/notes.md\n",
        "+++ b/notes.md\n",
        "@@ -1,2 +1,2 @@\n",
        "--- a/old heading\n",
        "+++ b/new heading\n",
        " tail\n",
    );
    let files = parse_unified_diff(diff);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "notes.md");
    assert_eq!(files[0].old_path.as_deref(), Some("notes.md"));
    assert_eq!(
        rendered(&files[0].hunks[0].lines),
        vec!["--- a/old heading", "+++ b/new heading", " tail"]
    );
}

#[test]
fn hunkless_entries_take_their_paths_from_the_git_header() {
    let diff = concat!(
        "diff --git a/old name.rs b/new name.rs\n",
        "similarity index 100%\n",
        "rename from old name.rs\n",
        "rename to new name.rs\n",
        "diff --git a/assets/b/logo.png b/assets/b/logo.png\n",
        "Binary files a/assets/b/logo.png and b/assets/b/logo.png differ\n",
        "diff --git a/added.bin b/added.bin\n",
        "new file mode 100644\n",
        "Binary files /dev/null and b/added.bin differ\n",
        "diff --git a/huge.json b/huge.json\n",
        "--- a/huge.json\n",
        "+++ b/huge.json\n",
        "Patch omitted by host\n",
    );
    let files = parse_unified_diff(diff);
    assert_eq!(files.len(), 4);

    assert_eq!(files[0].path, "new name.rs");
    assert_eq!(files[0].renamed_from(), Some("old name.rs"));
    assert!(!files[0].binary && !files[0].patch_omitted);

    // The path contains " b/", which the equal halves of the header resolve.
    assert_eq!(files[1].path, "assets/b/logo.png");
    assert_eq!(files[1].renamed_from(), None);
    assert!(files[1].binary);

    assert_eq!(files[2].path, "added.bin");
    assert_eq!(files[2].old_path, None);
    assert!(files[2].binary);

    assert_eq!(files[3].path, "huge.json");
    assert!(files[3].patch_omitted);
    assert!(files[3].hunks.is_empty());
}

mod build_diff;

#[test]
fn reveals_the_line_or_the_nearest_one_the_diff_shows() {
    use super::reveal_row;
    use collections::HashMap;

    let empty = HashMap::default();
    assert_eq!(
        reveal_row(true, &empty, Some(40)),
        39,
        "full files hold every line"
    );
    assert_eq!(reveal_row(true, &empty, None), 0);

    // A patch-only file holds new-file lines 10-12 and 50-51 as rows 0-4.
    let line_to_row: HashMap<u32, u32> = [(10, 0), (11, 1), (12, 2), (50, 3), (51, 4)]
        .into_iter()
        .collect();
    assert_eq!(reveal_row(false, &line_to_row, Some(11)), 1, "a shown line");
    assert_eq!(
        reveal_row(false, &line_to_row, Some(1)),
        0,
        "before every hunk"
    );
    assert_eq!(
        reveal_row(false, &line_to_row, Some(45)),
        3,
        "nearer the second hunk"
    );
    assert_eq!(
        reveal_row(false, &line_to_row, Some(31)),
        2,
        "a tie goes to the earlier row"
    );
    assert_eq!(reveal_row(false, &line_to_row, None), 0);
    assert_eq!(reveal_row(false, &empty, Some(7)), 0, "nothing shown");
}

#[test]
fn reveals_the_exact_file_before_a_looser_match() {
    use super::find_reveal_file;

    let paths = ["lib.rs", "src/lib.rs", "crates/app/src/main.rs"];
    assert_eq!(
        find_reveal_file(paths.iter().copied(), "src/lib.rs"),
        Some(1),
        "the exact path, not the root lib.rs listed first"
    );
    assert_eq!(find_reveal_file(paths.iter().copied(), "lib.rs"), Some(0));
    assert_eq!(
        find_reveal_file(paths.iter().copied(), "app/src/main.rs"),
        Some(2),
        "a suffix still finds a file when nothing matches exactly"
    );
    assert_eq!(find_reveal_file(paths.iter().copied(), "b.rs"), None);
}

#[gpui::test]
async fn finds_the_host_of_the_innermost_repository(cx: &mut gpui::TestAppContext) {
    use super::pull_request_host;
    use project::{FakeFs, Project};
    use serde_json::json;
    use std::path::Path;
    use util::path;

    cx.update(|cx| {
        zlog::init_test();
        let settings = settings::SettingsStore::test(cx);
        cx.set_global(settings);
        git::GitHostingProviderRegistry::default_global(cx);
        git_hosting_providers::init(cx);
    });
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/root"),
        json!({
            "app": {
                ".git": {},
                "src": { "main.rs": "" },
                "vendor": { "lib": { ".git": {}, "lib.rs": "" } },
            },
            "private": { ".git": {}, "notes.md": "" },
            "loose": { "a.rs": "" },
        }),
    )
    .await;
    fs.set_remote_for_repo(
        Path::new(path!("/root/app/.git")),
        "origin",
        "git@github.com:acme/app.git",
    );
    fs.set_remote_for_repo(
        Path::new(path!("/root/app/vendor/lib/.git")),
        "origin",
        "https://github.com/acme/lib",
    );
    fs.set_remote_for_repo(
        Path::new(path!("/root/private/.git")),
        "origin",
        "ssh://git@git.internal.example/acme/private.git",
    );
    let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
    project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;

    let host = |folder: &str, cx: &mut gpui::TestAppContext| {
        project.read_with(cx, |project, cx| {
            pull_request_host(project, Path::new(folder), cx)
                .map(|(provider, remote)| {
                    format!("{} {}/{}", provider.name(), remote.owner, remote.repo)
                })
                .map_err(|error| format!("{error:#}"))
        })
    };
    assert_eq!(host(path!("/root/app"), cx), Ok("GitHub acme/app".into()));
    assert_eq!(
        host(path!("/root/app/src"), cx),
        Ok("GitHub acme/app".into())
    );
    assert_eq!(
        host(path!("/root/app/vendor/lib"), cx),
        Ok("GitHub acme/lib".into()),
        "a nested checkout uses its own remote"
    );
    let unknown_host = host(path!("/root/private"), cx).expect_err("an unknown host");
    assert!(
        unknown_host.contains("git host Lathe knows"),
        "{unknown_host}"
    );
    let no_repository = host(path!("/root/loose"), cx).expect_err("no repository");
    assert!(
        no_repository.contains("isn't in a git repository"),
        "{no_repository}"
    );
}
