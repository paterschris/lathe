use super::messages::{fit_comments, git_line_new_path, unquote};
use super::repos::collect_reviewers;
use super::*;
use pretty_assertions::assert_eq;

mod diffs;

/// Writes one of each pull request message, built by the real conversion
/// code, for the app's schemas to check, and parses the phone messages
/// the app wrote:
/// `LATHE_COMPANION_PR_SAMPLES=<dir> cargo test -p lathe_companion -- --ignored pr_samples`.
#[test]
#[ignore]
fn pr_samples_match_the_app() {
    let Ok(dir) = std::env::var("LATHE_COMPANION_PR_SAMPLES") else {
        return;
    };
    let dir = std::path::Path::new(&dir);
    let summary = |number: u32| PullRequestSummary {
        number,
        title: "Fix the relay".into(),
        author: "octo".into(),
        state: PullRequestState::Open,
        source_branch: "fix".into(),
        target_branch: "main".into(),
        url: "https://github.com/o/r/pull/1".into(),
        updated_at: "2026-10-28T10:00:00Z".into(),
        is_draft: false,
        reviewers: number.is_multiple_of(2).then(|| {
            vec![
                PullRequestReviewer {
                    login: "me".into(),
                    verdict: None,
                    is_me: true,
                },
                PullRequestReviewer {
                    login: "them".into(),
                    verdict: Some(ReviewVerdict::RequestChanges),
                    is_me: false,
                },
            ]
        }),
    };
    let repo = |status: RepoStatus, message: Option<&str>| PullRequestRepo {
        repo_id: "r1".into(),
        name: "lathe".into(),
        host: matches!(status, RepoStatus::Loaded).then(|| "GitHub".into()),
        status,
        message: message.map(Into::into),
        authored: vec![summary(1)],
        others: vec![summary(2)],
        page: 1,
        may_have_more: true,
    };
    let mut desktop = list_parts(
        "w",
        PullRequestFilter::Open,
        true,
        vec![
            repo(RepoStatus::Loaded, None),
            repo(RepoStatus::NoHost, Some("Connect GitHub")),
            repo(RepoStatus::AuthExpired, Some("Reconnect")),
            repo(RepoStatus::Failed, Some("Could not load")),
        ],
    );
    let url = |path: &str| url::Url::parse(&format!("https://github.com/o/r/{path}")).unwrap();
    let detail = git::PullRequestDetail {
        number: 7,
        title: "Big change".into(),
        body: "x".repeat(MAX_BODY_CHARS + 10).into(),
        state: git::PullRequestState::Merged,
        author_login: "octo".into(),
        source_branch: "feature".into(),
        target_branch: "main".into(),
        head_sha: "abc123".into(),
        base_sha: "def456".into(),
        url: url("pull/7"),
        created_at: "2026-10-27T10:00:00Z".into(),
        updated_at: "2026-10-28T10:00:00Z".into(),
        is_draft: true,
        is_mergeable: Some(false),
        additions: 10,
        deletions: 2,
        changed_files: 3,
        commits: Some(4),
        behind_by: None,
        viewer_review: Some(git::PullRequestReviewVerdict::RequestChanges),
        reviewers: vec![
            git::PullRequestReviewer {
                login: "me".into(),
                verdict: None,
                is_me: true,
            },
            git::PullRequestReviewer {
                login: "them".into(),
                verdict: Some(git::PullRequestReviewVerdict::Approve),
                is_me: false,
            },
        ],
        checks: Some(git::PullRequestChecks {
            succeeded: 3,
            failed: 1,
            pending: 0,
            neutral: 2,
        }),
        viewer_is_author: Some(false),
    };
    let comment = |id: u64| git::PullRequestReviewComment {
        id: u64::MAX - id,
        author_login: "rev".into(),
        body: "y".repeat(2_000).into(),
        path: "src/my file.rs".into(),
        line: if id.is_multiple_of(2) { Some(3) } else { None },
        side: id.is_multiple_of(2).then_some(git::DiffCommentSide::Left),
        parent_id: if id.is_multiple_of(3) {
            Some(u64::MAX)
        } else {
            None
        },
        is_resolved: id.is_multiple_of(5),
        created_at: "2026-10-28T10:00:00Z".into(),
        url: url("pull/7#discussion_r1"),
    };
    desktop.push(detail_message(
        "w".into(),
        "r1".into(),
        detail,
        (0..200).map(comment).collect(),
    ));
    let files =
        split_diff("diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-a\n+b\n");
    for (part, (files, last)) in diff_parts(files, frame_budget()).into_iter().enumerate() {
        desktop.push(DesktopMessage::PullRequestDiff {
            workspace_id: "w".into(),
            repo_id: "r1".into(),
            number: 7,
            part: part as u32,
            last,
            files,
        });
    }
    desktop.push(DesktopMessage::PullRequestDiff {
        workspace_id: "w".into(),
        repo_id: "r1".into(),
        number: 8,
        part: 0,
        last: true,
        files: vec![PullRequestFile {
            path: "huge.rs".into(),
            unified_diff: "@@ -1 +1 @@".into(),
            truncated: true,
        }],
    });
    let lines = desktop
        .iter()
        .map(|message| serde_json::to_string(message).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(dir.join("desktop.jsonl"), lines).unwrap();

    // Phone messages the app's own schemas produced.
    let Ok(phone) = std::fs::read_to_string(dir.join("phone.jsonl")) else {
        return;
    };
    for line in phone.lines().filter(|line| !line.is_empty()) {
        let parsed = serde_json::from_str::<crate::protocol::PhoneEnvelope>(line);
        assert!(parsed.is_ok(), "Lathe can't parse {line}: {parsed:?}");
    }
}

/// Answers reviewers for odd numbers after `delay` and never for even ones.
struct SlowReviewHost {
    executor: BackgroundExecutor,
    delay: Duration,
}

#[async_trait::async_trait]
impl GitHostingProvider for SlowReviewHost {
    fn name(&self) -> String {
        "Slow".into()
    }
    fn base_url(&self) -> url::Url {
        url::Url::parse("https://slow.example").unwrap()
    }
    fn build_commit_permalink(
        &self,
        _: &ParsedGitRemote,
        _: git::BuildCommitPermalinkParams,
    ) -> url::Url {
        self.base_url()
    }
    fn build_permalink(&self, _: ParsedGitRemote, _: git::BuildPermalinkParams) -> url::Url {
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
    async fn pull_request_reviewers(
        &self,
        _: &ParsedGitRemote,
        number: u32,
        _: Option<GitHostAuth>,
        _: Arc<dyn HttpClient>,
    ) -> anyhow::Result<Vec<git::PullRequestReviewer>> {
        if number.is_multiple_of(2) {
            futures::future::pending::<()>().await;
        }
        self.executor.timer(self.delay).await;
        Ok(vec![git::PullRequestReviewer {
            login: format!("reviewer{number}").into(),
            verdict: Some(git::PullRequestReviewVerdict::Approve),
            is_me: false,
        }])
    }
}

#[gpui::test]
async fn list_reviewers_stop_at_the_time_limit(cx: &mut gpui::TestAppContext) {
    let executor = cx.executor();
    let host = Arc::new(SlowReviewHost {
        executor: executor.clone(),
        delay: Duration::from_millis(100),
    });
    let remote = || ParsedGitRemote {
        owner: "o".into(),
        repo: "r".into(),
    };
    let http_client: Arc<dyn HttpClient> = http_client::FakeHttpClient::with_404_response();

    // Every request answers within the limit.
    let task = executor.spawn(collect_reviewers(
        host.clone(),
        remote(),
        None,
        vec![1, 3, 5, 7, 9, 11, 13],
        http_client.clone(),
        executor.clone(),
        Duration::from_secs(4),
    ));
    executor.advance_clock(Duration::from_secs(1));
    let found = task.await;
    assert_eq!(found.len(), 7);
    assert_eq!(found[&13][0].login, "reviewer13");

    // A batch that never finishes is cut off at the limit, and later
    // batches aren't started; earlier batches' answers are kept.
    let task = executor.spawn(collect_reviewers(
        host,
        remote(),
        None,
        vec![1, 3, 5, 7, 9, 2, 11, 13],
        http_client,
        executor.clone(),
        Duration::from_secs(4),
    ));
    executor.advance_clock(Duration::from_secs(5));
    let found = task.await;
    let mut numbers = found.keys().copied().collect::<Vec<_>>();
    numbers.sort();
    assert_eq!(numbers, vec![1, 3, 5, 7, 9]);
}

#[test]
fn descriptions_that_escape_large_still_fit() {
    let detail = |body: String| git::PullRequestDetail {
        number: 1,
        title: "t".into(),
        body: body.into(),
        state: git::PullRequestState::Open,
        author_login: "a".into(),
        source_branch: "s".into(),
        target_branch: "t".into(),
        head_sha: "h".into(),
        base_sha: "b".into(),
        url: url::Url::parse("https://github.com/o/r/pull/1").unwrap(),
        created_at: String::new().into(),
        updated_at: String::new().into(),
        is_draft: false,
        is_mergeable: None,
        additions: 0,
        deletions: 0,
        changed_files: 0,
        commits: None,
        behind_by: None,
        viewer_review: None,
        reviewers: Vec::new(),
        checks: None,
        viewer_is_author: None,
    };
    // Each control character serializes as six bytes.
    let message = detail_message(
        "w".into(),
        "r".into(),
        detail("\u{1}".repeat(MAX_BODY_CHARS)),
        Vec::new(),
    );
    assert!(json_size(&message) <= frame_budget());
    let DesktopMessage::PullRequest { detail: sent, .. } = &message else {
        panic!()
    };
    assert!(
        sent.body
            .ends_with("_The rest of the description is on the host._")
    );

    let message = detail_message("w".into(), "r".into(), detail("Short.".into()), Vec::new());
    let DesktopMessage::PullRequest { detail: sent, .. } = &message else {
        panic!()
    };
    assert_eq!(sent.body, "Short.");
}

#[test]
fn keeps_the_newest_comments_that_fit() {
    let comment = |id: u32| ReviewComment {
        comment_id: id.to_string(),
        author: "a".into(),
        body: "x".repeat(100),
        path: "p".into(),
        line: Some(1),
        side: Some(DiffSide::New),
        parent_id: None,
        is_resolved: false,
        created_at: String::new(),
        url: String::new(),
    };
    let all = (0..10).map(comment).collect::<Vec<_>>();
    let one = json_size(&all[0]) + 1;
    let (kept, truncated) = fit_comments(all.clone(), one * 3);
    assert!(truncated);
    assert_eq!(
        kept.iter()
            .map(|c| c.comment_id.as_str())
            .collect::<Vec<_>>(),
        vec!["7", "8", "9"]
    );
    assert_eq!(fit_comments(all, usize::MAX).1, false);
}

#[test]
fn list_parts_split_large_workspaces() {
    let repo = |id: &str, count: u32| PullRequestRepo {
        repo_id: id.into(),
        name: id.into(),
        host: Some("GitHub".into()),
        status: RepoStatus::Loaded,
        message: None,
        authored: Vec::new(),
        others: (0..count)
            .map(|number| PullRequestSummary {
                number,
                title: "t".repeat(200),
                author: "a".into(),
                state: PullRequestState::Open,
                source_branch: "b".into(),
                target_branch: "main".into(),
                url: "https://example.com".into(),
                updated_at: String::new(),
                is_draft: false,
                reviewers: None,
            })
            .collect(),
        page: 1,
        may_have_more: false,
    };
    let repos = (0..12)
        .map(|i| repo(&format!("r{i}"), 50))
        .collect::<Vec<_>>();
    let parts = list_parts("w", PullRequestFilter::All, false, repos);
    assert!(parts.len() > 1);
    for message in &parts {
        assert!(json_size(message) <= crate::companion::MAX_FRAME_PLAINTEXT_BYTES);
    }
    assert!(matches!(
        parts.last(),
        Some(DesktopMessage::PullRequests { last: true, .. })
    ));
    assert!(matches!(
        parts.first(),
        Some(DesktopMessage::PullRequests {
            part: 0,
            last: false,
            ..
        })
    ));
}
