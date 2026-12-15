use super::*;
use pretty_assertions::assert_eq;

#[test]
fn splits_git_diffs_into_files() {
    let diff = "diff --git a/src/a.rs b/src/a.rs\nindex 1..2 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-old\n+new\ndiff --git a/gone.txt b/gone.txt\ndeleted file mode 100644\n--- a/gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\ndiff --git a/img.png b/img.png\nBinary files differ\n";
    let files = split_diff(diff);
    assert_eq!(
        files
            .iter()
            .map(|file| (file.path.as_str(), file.unified_diff.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("src/a.rs", "@@ -1 +1 @@\n-old\n+new"),
            ("gone.txt", "@@ -1 +0,0 @@\n-bye"),
            ("img.png", "")
        ]
    );
}

/// Captured from `git diff -M`, which GitHub and Bitbucket serve as is.
/// Covers a new file, a deleted file, a binary file, a pure rename, a
/// missing final newline, and the paths git quotes (non-ASCII, a quote
/// mark) or ends with a tab (a space, including one before `b/`).
#[test]
fn splits_real_git_output() {
    let diff = concat!(
        "diff --git a/added.txt b/added.txt\n",
        "new file mode 100644\n",
        "index 0000000..3e75765\n",
        "--- /dev/null\n",
        "+++ b/added.txt\n",
        "@@ -0,0 +1 @@\n",
        "+new\n",
        "diff --git \"a/caf\\303\\251.txt\" \"b/caf\\303\\251.txt\"\n",
        "index a9074c7..bf7243d 100644\n",
        "--- \"a/caf\\303\\251.txt\"\n",
        "+++ \"b/caf\\303\\251.txt\"\n",
        "@@ -1 +1 @@\n",
        "-caf\n",
        "+café au lait\n",
        "diff --git a/gone.txt b/gone.txt\n",
        "deleted file mode 100644\n",
        "index 3b1bafd..0000000\n",
        "--- a/gone.txt\n",
        "+++ /dev/null\n",
        "@@ -1 +0,0 @@\n",
        "-to delete\n",
        "diff --git a/img.bin b/img.bin\n",
        "index 6772730..9202842 100644\n",
        "Binary files a/img.bin and b/img.bin differ\n",
        "diff --git a/my dir/space file.txt b/my dir/space file.txt\n",
        "index 94954ab..363f0a5 100644\n",
        "--- a/my dir/space file.txt\t\n",
        "+++ b/my dir/space file.txt\t\n",
        "@@ -1,2 +1,3 @@\n",
        " hello\n",
        "+there\n",
        " world\n",
        "diff --git a/nonl.txt b/nonl.txt\n",
        "index 20cbb4d..0ba6e66 100644\n",
        "--- a/nonl.txt\n",
        "+++ b/nonl.txt\n",
        "@@ -1 +1 @@\n",
        "-no newline\n",
        "\\ No newline at end of file\n",
        "+no newline changed\n",
        "\\ No newline at end of file\n",
        "diff --git \"a/quote\\\"d.txt\" \"b/quote\\\"d.txt\"\n",
        "index 587be6b..975fbec 100644\n",
        "--- \"a/quote\\\"d.txt\"\n",
        "+++ \"b/quote\\\"d.txt\"\n",
        "@@ -1 +1 @@\n",
        "-x\n",
        "+y\n",
        "diff --git a/rename-me.txt b/renamed.txt\n",
        "similarity index 100%\n",
        "rename from rename-me.txt\n",
        "rename to renamed.txt\n",
        "diff --git a/weird b/thing.txt b/weird b/thing.txt\n",
        "index 422c2b7..0f7bc76 100644\n",
        "--- a/weird b/thing.txt\t\n",
        "+++ b/weird b/thing.txt\t\n",
        "@@ -1,2 +1,2 @@\n",
        " a\n",
        "-b\n",
        "+c\n",
    );
    let files = split_diff(diff);
    assert_eq!(
        files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        vec![
            "added.txt",
            "café.txt",
            "gone.txt",
            "img.bin",
            "my dir/space file.txt",
            "nonl.txt",
            "quote\"d.txt",
            "renamed.txt",
            "weird b/thing.txt",
        ]
    );
    let diff_of = |path: &str| {
        files
            .iter()
            .find(|file| file.path == path)
            .map(|file| file.unified_diff.as_str())
            .unwrap()
    };
    assert_eq!(diff_of("café.txt"), "@@ -1 +1 @@\n-caf\n+café au lait");
    assert_eq!(diff_of("gone.txt"), "@@ -1 +0,0 @@\n-to delete");
    assert_eq!(diff_of("img.bin"), "");
    assert_eq!(diff_of("renamed.txt"), "");
    assert_eq!(
        diff_of("nonl.txt"),
        "@@ -1 +1 @@\n-no newline\n\\ No newline at end of file\n+no newline changed\n\\ No newline at end of file"
    );
    assert_eq!(diff_of("weird b/thing.txt"), "@@ -1,2 +1,2 @@\n a\n-b\n+c");
    assert!(files.iter().all(|file| !file.truncated));
}

/// Bitbucket Cloud's `/diff` and GitHub's `.diff` carry `index` lines and
/// mode changes; a binary file sometimes comes as `GIT binary patch`.
#[test]
fn splits_host_shaped_git_diffs() {
    let diff = concat!(
        "diff --git a/src/app.ts b/src/app.ts\n",
        "index 3b18e51..a9c5c1f 100644\n",
        "--- a/src/app.ts\n",
        "+++ b/src/app.ts\n",
        "@@ -10,7 +10,7 @@ export function main() {\n",
        " const a = 1;\n",
        "-const b = 2;\n",
        "+const b = 3;\n",
        "diff --git a/script.sh b/script.sh\n",
        "old mode 100644\n",
        "new mode 100755\n",
        "diff --git a/docs/old.md b/docs/new.md\n",
        "similarity index 90%\n",
        "rename from docs/old.md\n",
        "rename to docs/new.md\n",
        "index 1111111..2222222 100644\n",
        "--- a/docs/old.md\n",
        "+++ b/docs/new.md\n",
        "@@ -1 +1 @@\n",
        "-Old\n",
        "+New\n",
        "diff --git a/logo.png b/logo.png\n",
        "new file mode 100644\n",
        "index 0000000..e69de29\n",
        "GIT binary patch\n",
        "literal 12\n",
        "TcmZQzWMXDuWnf@n00093\n",
        "\n",
        "literal 0\n",
        "HcmV?d00001\n",
    );
    let files = split_diff(diff);
    assert_eq!(
        files
            .iter()
            .map(|file| (file.path.as_str(), file.unified_diff.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (
                "src/app.ts",
                "@@ -10,7 +10,7 @@ export function main() {\n const a = 1;\n-const b = 2;\n+const b = 3;"
            ),
            ("script.sh", ""),
            ("docs/new.md", "@@ -1 +1 @@\n-Old\n+New"),
            ("logo.png", ""),
        ]
    );
}

/// What `gitlab_unified_diff` builds from GitLab's per-file hunks: always
/// `---`/`+++` lines, never quoted, no trailing tab after a space.
#[test]
fn splits_gitlab_reassembled_diffs() {
    let diff = concat!(
        "diff --git a/my dir/a b.txt b/my dir/a b.txt\n",
        "--- a/my dir/a b.txt\n",
        "+++ b/my dir/a b.txt\n",
        "@@ -1 +1 @@\n",
        "-x\n",
        "+y\n",
        "diff --git a/removed.txt b/removed.txt\n",
        "--- a/removed.txt\n",
        "+++ /dev/null\n",
        "@@ -1 +0,0 @@\n",
        "-gone\n",
        "diff --git a/old name.txt b/new name.txt\n",
        "--- a/old name.txt\n",
        "+++ b/new name.txt\n",
    );
    assert_eq!(
        split_diff(diff)
            .iter()
            .map(|file| (file.path.as_str(), file.unified_diff.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("my dir/a b.txt", "@@ -1 +1 @@\n-x\n+y"),
            ("removed.txt", "@@ -1 +0,0 @@\n-gone"),
            ("new name.txt", ""),
        ]
    );
}

#[test]
fn unquotes_git_paths() {
    assert_eq!(unquote("\"caf\\303\\251.txt\""), "café.txt");
    assert_eq!(unquote("\"tab\\there\\\\\\\"\""), "tab\there\\\"");
    assert_eq!(unquote("plain.txt"), "plain.txt");
    assert_eq!(git_line_new_path("a/x b/y b/x b/y"), "x b/y");
    assert_eq!(git_line_new_path("\"a/q\\\"\" \"b/q\\\"\""), "q\"");
}

#[test]
fn splits_plain_diffs_into_files() {
    let files = split_diff(
        "--- a/x.ts\n+++ b/x.ts\n@@ -1 +1 @@\n-a\n+b\n--- a/y.ts\n+++ b/y.ts\n@@ -2 +2 @@\n-c\n+d\n",
    );
    assert_eq!(
        files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        vec!["x.ts", "y.ts"]
    );
    assert_eq!(files[1].unified_diff, "@@ -2 +2 @@\n-c\n+d");
}

#[test]
fn diff_parts_stay_within_the_budget() {
    let file = |path: &str, lines: usize| PullRequestFile {
        path: path.into(),
        unified_diff: std::iter::once("@@ -1 +1 @@".to_string())
            .chain((0..lines).map(|i| format!("+line \"{i}\"")))
            .collect::<Vec<_>>()
            .join("\n"),
        truncated: false,
    };
    let budget = 2_000;
    let parts = diff_parts(
        vec![
            file("a", 10),
            file("b", 10),
            file("huge", 1_000),
            file("c", 10),
        ],
        budget,
    );
    assert!(parts.len() > 1);
    assert_eq!(parts.iter().filter(|(_, last)| *last).count(), 1);
    assert!(parts.last().is_some_and(|(_, last)| *last));
    for (files, _) in &parts {
        assert!(
            json_size(files) <= budget + files.len(),
            "{}",
            json_size(files)
        );
    }
    let huge = parts
        .iter()
        .flat_map(|(files, _)| files)
        .find(|file| file.path == "huge")
        .unwrap();
    assert!(huge.truncated);
    assert!(huge.unified_diff.starts_with("@@"));
    assert_eq!(diff_parts(Vec::new(), budget), vec![(Vec::new(), true)]);
}
