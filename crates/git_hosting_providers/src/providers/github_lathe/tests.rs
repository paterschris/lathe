use pretty_assertions::assert_eq;

use super::*;
use http_client::FakeHttpClient;

#[test]
fn oversized_diff_falls_back_to_per_file_patches() {
    let client: Arc<dyn HttpClient> = FakeHttpClient::create(|request| async move {
        let accept = request
            .headers()
            .get("Accept")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let (status, body) = if accept.contains("diff") {
            (
                406,
                r#"{"message":"Sorry, the diff exceeded the maximum number of lines (20000)"}"#,
            )
        } else {
            (
                200,
                r#"[
                    {"filename":"src/main.rs","status":"modified","patch":"@@ -1 +1 @@\n-old\n+new"},
                    {"filename":"new.txt","status":"added","patch":"@@ -0,0 +1 @@\n+hi"},
                    {"filename":"gone.txt","status":"removed","patch":"@@ -1 +0,0 @@\n-bye"},
                    {"filename":"renamed.rs","previous_filename":"original.rs","status":"renamed","changes":0},
                    {"filename":"logo.png","status":"modified","changes":0},
                    {"filename":"huge.json","status":"modified","changes":48000}
                ]"#,
            )
        };
        Ok(http_client::Response::builder()
            .status(status)
            .body(body.into())
            .unwrap())
    });
    let remote = ParsedGitRemote {
        owner: "acme".into(),
        repo: "widgets".into(),
    };
    let diff = futures::executor::block_on(Github::public_instance().get_pull_request_diff(
        &remote,
        54,
        Some(GitHostAuth::Bearer("token".into())),
        client,
    ))
    .unwrap();
    assert_eq!(
        diff,
        concat!(
            "diff --git a/src/main.rs b/src/main.rs\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1 +1 @@\n-old\n+new\n",
            "diff --git a/new.txt b/new.txt\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+hi\n",
            "diff --git a/gone.txt b/gone.txt\n--- a/gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\n",
            "diff --git a/original.rs b/renamed.rs\n--- a/original.rs\n+++ b/renamed.rs\n",
            "diff --git a/logo.png b/logo.png\n--- a/logo.png\n+++ b/logo.png\n",
            "diff --git a/huge.json b/huge.json\n--- a/huge.json\n+++ b/huge.json\n",
            "Patch omitted by host\n",
        )
    );
}

#[test]
fn auth_failure_on_the_diff_is_not_retried_per_file() {
    let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let client: Arc<dyn HttpClient> = FakeHttpClient::create({
        let requests = requests.clone();
        move |_request| {
            let requests = requests.clone();
            async move {
                requests.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(http_client::Response::builder()
                    .status(401)
                    .body(r#"{"message":"Bad credentials"}"#.into())
                    .unwrap())
            }
        }
    });
    let remote = ParsedGitRemote {
        owner: "acme".into(),
        repo: "widgets".into(),
    };
    let error = futures::executor::block_on(
        Github::public_instance().get_pull_request_diff(&remote, 54, None, client),
    )
    .unwrap_err();
    assert!(error.downcast_ref::<PullRequestAuthError>().is_some());
    assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn per_file_fallback_pages_until_a_short_page() {
    let pages = Arc::new(std::sync::Mutex::new(Vec::new()));
    let client: Arc<dyn HttpClient> = FakeHttpClient::create({
        let pages = pages.clone();
        move |request| {
            let pages = pages.clone();
            async move {
                let uri = request.uri().to_string();
                if !uri.contains("/files?") {
                    return Ok(http_client::Response::builder()
                        .status(406)
                        .body(r#"{"message":"too large"}"#.into())
                        .unwrap());
                }
                let page: usize = uri
                    .rsplit("page=")
                    .next()
                    .and_then(|page| page.parse().ok())
                    .unwrap();
                pages.lock().unwrap().push(page);
                let count = if page == 1 { 100 } else { 1 };
                let files = (0..count)
                    .map(|index| {
                        format!(
                            r#"{{"filename":"p{page}_{index}.txt","status":"added","patch":"@@ -0,0 +1 @@\n+x"}}"#
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                Ok(http_client::Response::builder()
                    .status(200)
                    .body(format!("[{files}]").into())
                    .unwrap())
            }
        }
    });
    let remote = ParsedGitRemote {
        owner: "acme".into(),
        repo: "widgets".into(),
    };
    let diff = futures::executor::block_on(
        Github::public_instance().get_pull_request_diff(&remote, 54, None, client),
    )
    .unwrap();
    assert_eq!(*pages.lock().unwrap(), vec![1, 2]);
    assert_eq!(diff.matches("diff --git ").count(), 101);
    assert!(diff.contains("+++ b/p2_0.txt\n"));
}

#[test]
fn merge_base_comes_from_the_compare_endpoint() {
    let client: Arc<dyn HttpClient> = FakeHttpClient::create(|request| async move {
        assert!(
            request
                .uri()
                .path()
                .ends_with("/repos/acme/widgets/compare/base123...head456")
        );
        Ok(http_client::Response::builder()
            .status(200)
            .body(r#"{"merge_base_commit":{"sha":"mergebase789"}}"#.into())
            .unwrap())
    });
    let remote = ParsedGitRemote {
        owner: "acme".into(),
        repo: "widgets".into(),
    };
    let merge_base = futures::executor::block_on(
        Github::public_instance().merge_base(&remote, "base123", "head456", None, client),
    )
    .unwrap();
    assert_eq!(merge_base.as_deref(), Some("mergebase789"));
}

fn github_repository_access(status: u16, body: &'static str) -> Option<RepositoryAccess> {
    let client: Arc<dyn HttpClient> = FakeHttpClient::create(move |_request| async move {
        Ok(http_client::Response::builder()
            .status(status)
            .body(body.into())
            .unwrap())
    });
    let remote = ParsedGitRemote {
        owner: "acme".into(),
        repo: "widgets".into(),
    };
    futures::executor::block_on(Github::public_instance().repository_access(
        &remote,
        Some(GitHostAuth::Bearer("token".into())),
        client,
    ))
    .unwrap()
}

#[test]
fn test_repository_access_reads_push_permission() {
    assert_eq!(
        github_repository_access(
            200,
            r#"{"permissions":{"admin":false,"push":true,"pull":true}}"#
        ),
        Some(RepositoryAccess::Write)
    );
    assert_eq!(
        github_repository_access(
            200,
            r#"{"permissions":{"admin":false,"push":false,"pull":true}}"#
        ),
        Some(RepositoryAccess::Read)
    );
}

#[test]
fn test_repository_access_treats_hidden_private_repository_as_no_access() {
    assert_eq!(
        github_repository_access(404, r#"{"message":"Not Found"}"#),
        Some(RepositoryAccess::None)
    );
    assert_eq!(
        github_repository_access(401, r#"{"message":"Bad credentials"}"#),
        Some(RepositoryAccess::None)
    );
}

#[test]
fn test_github_send_maps_401_to_auth_error() {
    let client: Arc<dyn HttpClient> = FakeHttpClient::create(|_request| async move {
        Ok(http_client::Response::builder()
            .status(401)
            .body("Bad credentials".into())
            .unwrap())
    });
    let request = Request::get("https://api.github.com/user")
        .body(AsyncBody::empty())
        .unwrap();

    let error = futures::executor::block_on(github_send(&client, request, "load user"))
        .expect_err("a 401 response should be an error");
    let auth_error = error
        .downcast_ref::<PullRequestAuthError>()
        .expect("a 401 should map to PullRequestAuthError");
    assert_eq!(auth_error.host.as_ref(), "github.com");
}

#[test]
fn test_github_send_non_401_failure_is_generic() {
    let client: Arc<dyn HttpClient> = FakeHttpClient::create(|_request| async move {
        Ok(http_client::Response::builder()
            .status(500)
            .body("boom".into())
            .unwrap())
    });
    let request = Request::get("https://api.github.com/user")
        .body(AsyncBody::empty())
        .unwrap();

    let error = futures::executor::block_on(github_send(&client, request, "load user"))
        .expect_err("a 500 response should be an error");
    assert!(
        error.downcast_ref::<PullRequestAuthError>().is_none(),
        "non-401 failures should not be treated as an auth error"
    );
}

#[test]
fn test_github_error_message_prefers_validation_details() {
    let body = br#"{"message":"Validation Failed","errors":[{"resource":"PullRequest","code":"custom","message":"No commits between main and feature"}],"status":"422"}"#;
    assert_eq!(
        github_error_message(body),
        "No commits between main and feature"
    );
    assert_eq!(
        github_error_message(br#"{"message":"Not Found"}"#),
        "Not Found"
    );
    assert_eq!(github_error_message(b"boom"), "boom");
}

#[test]
fn test_pull_request_auth_error_survives_context() {
    // The UI downcasts to PullRequestAuthError after intermediate layers
    // wrap the error with `.context()`; anyhow must preserve the concrete
    // type through that wrapping for the reconnect prompt to appear.
    let error: anyhow::Error = PullRequestAuthError {
        host: "github.com".into(),
    }
    .into();
    let wrapped = error
        .context("listing pull requests")
        .context("refreshing pull request panel");
    let auth_error = wrapped
        .downcast_ref::<PullRequestAuthError>()
        .expect("auth error should survive context wrapping");
    assert_eq!(auth_error.host.as_ref(), "github.com");
}

#[test]
fn test_github_pull_request_into_summary() {
    let json = r#"{
        "number": 42,
        "title": "Add device flow",
        "body": "Body text",
        "state": "open",
        "draft": true,
        "user": { "login": "octocat" },
        "head": { "ref": "feature", "sha": "aaa111" },
        "base": { "ref": "main", "sha": "bbb222" },
        "html_url": "https://github.com/owner/repo/pull/42",
        "updated_at": "2026-01-02T03:04:05Z"
    }"#;
    let pr: GithubPullRequest = serde_json::from_str(json).unwrap();
    let state = pr.pull_request_state();
    let summary = pr.into_summary(state).unwrap();

    assert_eq!(summary.number, 42);
    assert_eq!(summary.title.to_string(), "Add device flow");
    assert_eq!(summary.author_login.to_string(), "octocat");
    assert_eq!(summary.state, PullRequestState::Open);
    assert_eq!(summary.source_branch.to_string(), "feature");
    assert_eq!(summary.target_branch.to_string(), "main");
    assert_eq!(
        summary.url.as_str(),
        "https://github.com/owner/repo/pull/42"
    );
    assert_eq!(summary.updated_at.to_string(), "2026-01-02T03:04:05Z");
    assert!(summary.is_draft);
}

#[test]
fn test_github_pull_request_into_detail_merged_with_stats() {
    // `merged_at` present must win over a `state` of "closed".
    let json = r#"{
        "number": 7,
        "title": "Ship it",
        "body": "Detailed body",
        "state": "closed",
        "user": { "login": "octocat" },
        "head": { "ref": "topic", "sha": "headsha" },
        "base": { "ref": "main", "sha": "basesha" },
        "html_url": "https://github.com/owner/repo/pull/7",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-03T00:00:00Z",
        "merged_at": "2026-01-03T00:00:00Z",
        "mergeable": true,
        "additions": 12,
        "deletions": 3,
        "changed_files": 2,
        "commits": 4
    }"#;
    let pr: GithubPullRequest = serde_json::from_str(json).unwrap();
    let detail = pr.into_detail().unwrap();

    assert_eq!(detail.state, PullRequestState::Merged);
    assert_eq!(detail.body.to_string(), "Detailed body");
    assert_eq!(detail.head_sha.to_string(), "headsha");
    assert_eq!(detail.base_sha.to_string(), "basesha");
    assert_eq!(detail.is_mergeable, Some(true));
    assert_eq!(detail.additions, 12);
    assert_eq!(detail.deletions, 3);
    assert_eq!(detail.changed_files, 2);
    assert_eq!(detail.created_at.to_string(), "2026-01-01T00:00:00Z");
    assert_eq!(detail.commits, Some(4));
}

#[test]
fn test_github_pull_request_missing_optional_fields_default() {
    // No `user`, no `body`, no stats: mapper must not panic and must default.
    let json = r#"{
        "number": 1,
        "title": "Minimal",
        "state": "closed",
        "head": { "ref": "h", "sha": "hs" },
        "base": { "ref": "b", "sha": "bs" },
        "html_url": "https://github.com/owner/repo/pull/1",
        "updated_at": "2026-01-01T00:00:00Z"
    }"#;
    let pr: GithubPullRequest = serde_json::from_str(json).unwrap();
    let detail = pr.into_detail().unwrap();

    assert_eq!(detail.state, PullRequestState::Closed);
    assert_eq!(detail.author_login.to_string(), "");
    assert_eq!(detail.body.to_string(), "");
    assert_eq!(detail.is_mergeable, None);
    assert_eq!(detail.additions, 0);
    assert!(!detail.is_draft);
}

#[test]
fn test_github_review_comment_into_comment() {
    let json = r#"{
        "id": 9001,
        "user": { "login": "reviewer" },
        "body": "Nit: rename this",
        "path": "src/main.rs",
        "line": 120,
        "side": "LEFT",
        "created_at": "2026-01-04T05:06:07Z",
        "html_url": "https://github.com/owner/repo/pull/7#discussion_r9001"
    }"#;
    let comment: GithubReviewComment = serde_json::from_str(json).unwrap();
    let mapped = comment.into_comment().unwrap();
    assert_eq!(mapped.side, Some(DiffCommentSide::Left));

    assert_eq!(mapped.id, 9001);
    assert_eq!(mapped.author_login.to_string(), "reviewer");
    assert_eq!(mapped.body.to_string(), "Nit: rename this");
    assert_eq!(mapped.path.to_string(), "src/main.rs");
    assert_eq!(mapped.line, Some(120));
    assert_eq!(
        mapped.url.as_str(),
        "https://github.com/owner/repo/pull/7#discussion_r9001"
    );
}

#[test]
fn test_api_base_uses_the_dedicated_api_host_for_github_dot_com() {
    let github = Github::public_instance();

    assert_eq!(github.api_base().unwrap(), "https://api.github.com");
}

#[test]
fn test_api_base_uses_the_instance_itself_for_enterprise() {
    let github = Github::new(
        "GitHub Enterprise",
        Url::parse("https://github.acme.com").unwrap(),
    );

    assert_eq!(github.api_base().unwrap(), "https://github.acme.com/api/v3");
}

#[test]
fn test_api_base_treats_the_api_subdomain_of_another_host_as_enterprise() {
    let github = Github::new(
        "Lookalike",
        Url::parse("https://api.github.com.evil.test").unwrap(),
    );

    assert_eq!(
        github.api_base().unwrap(),
        "https://api.github.com.evil.test/api/v3"
    );
}

#[test]
fn test_api_base_errors_when_the_base_url_has_no_host() {
    let github = Github::new("Hostless", Url::parse("mailto:nobody@example.com").unwrap());

    let message = github
        .api_base()
        .expect_err("a URL without a host has no API base")
        .to_string();
    assert_eq!(message, "GitHub base URL has no host");
}

// An Enterprise instance is only reachable at the scheme and port it is
// actually served on, so both have to survive into the API base.
#[test]
fn test_api_base_keeps_a_non_default_port() {
    let github = Github::new(
        "GitHub Enterprise",
        Url::parse("https://github.acme.com:8443").unwrap(),
    );

    assert_eq!(
        github.api_base().unwrap(),
        "https://github.acme.com:8443/api/v3"
    );
}

#[test]
fn test_api_base_keeps_a_plain_http_scheme() {
    let github = Github::new(
        "GitHub Enterprise",
        Url::parse("http://github.internal").unwrap(),
    );

    assert_eq!(github.api_base().unwrap(), "http://github.internal/api/v3");
}

// github.com always serves its API from the dedicated host over HTTPS, so
// the public instance keeps that fixed base regardless of the URL it was
// built from.
#[test]
fn test_api_base_ignores_scheme_and_port_for_github_dot_com() {
    let github = Github::new("GitHub", Url::parse("http://github.com:8080").unwrap());

    assert_eq!(github.api_base().unwrap(), "https://api.github.com");
}
