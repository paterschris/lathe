use std::sync::Arc;

use super::super::diff_multibuffer::{build_diff_multibuffer, unpatched_base_revision};
use super::super::{DiffBuildContext, parse_unified_diff};
use anyhow::{Result, anyhow};
use collections::HashMap;
use git::{
    BuildCommitPermalinkParams, BuildPermalinkParams, DiffCommentSide, GitHostAuth,
    GitHostingProvider, GitHostingProviderRegistry, ParsedGitRemote, PullRequestReviewComment,
};
use gpui::{TestAppContext, http_client::HttpClient};
use project::{FakeFs, Project};
use serde_json::json;
use settings::SettingsStore;
use util::path;

/// Serves file content by `(path, revision)`; anything absent fails to load.
struct FakeHost {
    files: HashMap<(&'static str, &'static str), Vec<u8>>,
}

#[async_trait::async_trait]
impl GitHostingProvider for FakeHost {
    fn name(&self) -> String {
        "Fake".into()
    }
    fn base_url(&self) -> url::Url {
        url::Url::parse("https://fake.example").unwrap()
    }
    fn build_commit_permalink(
        &self,
        _: &ParsedGitRemote,
        _: BuildCommitPermalinkParams,
    ) -> url::Url {
        self.base_url()
    }
    fn build_permalink(&self, _: ParsedGitRemote, _: BuildPermalinkParams) -> url::Url {
        self.base_url()
    }
    fn supports_avatars(&self) -> bool {
        false
    }
    fn format_line_number(&self, line: u32) -> String {
        line.to_string()
    }
    fn format_line_numbers(&self, start: u32, end: u32) -> String {
        format!("{start}-{end}")
    }
    fn parse_remote_url(&self, _: &str) -> Option<ParsedGitRemote> {
        None
    }
    async fn merge_base(
        &self,
        _: &ParsedGitRemote,
        _: &str,
        _: &str,
        _: Option<GitHostAuth>,
        _: Arc<dyn HttpClient>,
    ) -> Result<Option<String>> {
        Ok(Some("merge".to_string()))
    }
    async fn get_file_content(
        &self,
        _: &ParsedGitRemote,
        path: &str,
        revision: &str,
        _: Option<GitHostAuth>,
        _: Arc<dyn HttpClient>,
    ) -> Result<String> {
        let bytes = self
            .files
            .iter()
            .find(|((file_path, file_revision), _)| {
                *file_path == path && *file_revision == revision
            })
            .map(|(_, bytes)| bytes.clone())
            .ok_or_else(|| anyhow!("404 for {path} at {revision}"))?;
        Ok(String::from_utf8(bytes)?)
    }
}

#[gpui::test]
async fn patch_omitted_files_are_diffed_and_unshowable_ones_are_listed(cx: &mut TestAppContext) {
    cx.update(|cx| {
        zlog::init_test();
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        GitHostingProviderRegistry::default_global(cx);
    });
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/root"), json!({ "README.md": "" }))
        .await;
    let project = Project::test(fs, [path!("/root").as_ref()], cx).await;

    let diff = concat!(
        "diff --git a/big.txt b/big.txt\n",
        "--- a/big.txt\n",
        "+++ b/big.txt\n",
        "Patch omitted by host\n",
        "diff --git a/gone.txt b/gone.txt\n",
        "--- a/gone.txt\n",
        "+++ /dev/null\n",
        "Patch omitted by host\n",
        "diff --git a/image.png b/image.png\n",
        "--- a/image.png\n",
        "+++ b/image.png\n",
        "Patch omitted by host\n",
        "diff --git a/old.rs b/new.rs\n",
        "similarity index 100%\n",
        "rename from old.rs\n",
        "rename to new.rs\n",
        "diff --git a/missing.txt b/missing.txt\n",
        "--- a/missing.txt\n",
        "+++ b/missing.txt\n",
        "Patch omitted by host\n",
    );
    let files = parse_unified_diff(diff);
    let host = FakeHost {
        files: HashMap::from_iter([
            (("big.txt", "merge"), b"a\nb\nc\n".to_vec()),
            // The target branch moved on; reading the base here would show
            // the target's change as if this pull request made it.
            (("big.txt", "tip"), b"a\nb\nc\ntarget-only\n".to_vec()),
            (("big.txt", "head"), b"a\nB\nc\n".to_vec()),
            (("gone.txt", "merge"), b"bye\n".to_vec()),
            (("image.png", "merge"), vec![0x89, 0x50, 0xff]),
            (("image.png", "head"), vec![0x89, 0x50, 0xfe]),
        ]),
    };
    let mut build_context = DiffBuildContext {
        provider: Arc::new(host),
        remote: ParsedGitRemote {
            owner: "o".into(),
            repo: "r".into(),
        },
        head_sha: Some("head".to_string()),
        base_sha: Some("tip".to_string()),
        unpatched_base: None,
        auth: None,
        http_client: gpui::http_client::FakeHttpClient::with_404_response(),
    };
    build_context.unpatched_base = unpatched_base_revision(&files, &build_context).await;
    assert_eq!(build_context.unpatched_base.as_deref(), Some("merge"));

    let comments = vec![PullRequestReviewComment {
        id: 1,
        author_login: "reviewer".into(),
        body: "why remove this?".into(),
        path: "gone.txt".into(),
        line: Some(1),
        side: Some(DiffCommentSide::Left),
        parent_id: None,
        is_resolved: false,
        created_at: "2026-12-14T00:00:00Z".into(),
        url: url::Url::parse("https://fake.example/c/1").unwrap(),
    }];
    let mut async_cx = cx.to_async();
    let built = build_diff_multibuffer(&files, &comments, &build_context, project, &mut async_cx)
        .await
        .unwrap();

    let shown: Vec<&str> = built
        .file_maps
        .iter()
        .map(|map| map.path.as_str())
        .collect();
    assert_eq!(shown, vec!["big.txt", "gone.txt"]);
    cx.update(|cx| {
        let big_base = built.file_maps[0]
            .diff
            .as_ref()
            .and_then(|diff| diff.read(cx).base_text_string(cx));
        assert_eq!(big_base.as_deref(), Some("a\nb\nc\n"));
        let gone_base = built.file_maps[1]
            .diff
            .as_ref()
            .and_then(|diff| diff.read(cx).base_text_string(cx));
        assert_eq!(gone_base.as_deref(), Some("bye\n"));
    });

    let skipped: Vec<(String, String)> = built
        .skipped
        .iter()
        .map(|skipped| (skipped.path.to_string(), skipped.reason.to_string()))
        .collect();
    assert_eq!(skipped.len(), 3, "{skipped:?}");
    assert_eq!(
        skipped[0],
        ("image.png".to_string(), "binary file".to_string())
    );
    assert_eq!(
        skipped[1],
        (
            "new.rs".to_string(),
            "renamed from old.rs without changes".to_string()
        )
    );
    assert_eq!(skipped[2].0, "missing.txt");
    assert!(
        skipped[2].1.starts_with("couldn't load: "),
        "{}",
        skipped[2].1
    );
}
