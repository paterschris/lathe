use pretty_assertions::assert_eq;

use super::*;
use http_client::FakeHttpClient;

#[test]
fn test_repository_permissions_take_the_strongest_entry() {
    let access = |json: &str| {
        serde_json::from_str::<BitbucketRepositoryPermissions>(json)
            .unwrap()
            .access()
    };
    assert_eq!(
        access(r#"{"values":[{"permission":"read"},{"permission":"admin"}]}"#),
        Some(RepositoryAccess::Write)
    );
    assert_eq!(
        access(r#"{"values":[{"permission":"read"}]}"#),
        Some(RepositoryAccess::Read)
    );
    assert_eq!(access(r#"{"values":[]}"#), None);
}

#[test]
fn test_repository_access_falls_back_to_visibility() {
    // The permissions endpoint lists nothing (a public repository), and the
    // repository itself loads, so the account can read it.
    let client: Arc<dyn HttpClient> = FakeHttpClient::create(|request| async move {
        let body = if request.uri().path().contains("/user/permissions/") {
            r#"{"values":[]}"#
        } else {
            r#"{"mainbranch":{"name":"main"}}"#
        };
        Ok(http_client::Response::builder()
            .status(200)
            .body(body.into())
            .unwrap())
    });
    let remote = ParsedGitRemote {
        owner: "acme".into(),
        repo: "widgets".into(),
    };
    let access = futures::executor::block_on(Bitbucket::public_instance().repository_access(
        &remote,
        Some(GitHostAuth::Basic {
            username: "user".into(),
            secret: "secret".into(),
        }),
        client,
    ))
    .unwrap();
    assert_eq!(access, Some(RepositoryAccess::Read));
}

#[test]
fn test_bitbucket_send_maps_401_to_auth_error() {
    let client: Arc<dyn HttpClient> = FakeHttpClient::create(|_request| async move {
        Ok(http_client::Response::builder()
            .status(401)
            .body("Unauthorized".into())
            .unwrap())
    });
    let request = Request::get("https://api.bitbucket.org/2.0/user")
        .body(AsyncBody::empty())
        .unwrap();

    let error = futures::executor::block_on(bitbucket_send(&client, request, "load user"))
        .expect_err("a 401 response should be an error");
    let auth_error = error
        .downcast_ref::<PullRequestAuthError>()
        .expect("a 401 should map to PullRequestAuthError");
    assert_eq!(auth_error.host.as_ref(), "bitbucket.org");
}

#[test]
fn test_bitbucket_send_non_401_failure_is_generic() {
    let client: Arc<dyn HttpClient> = FakeHttpClient::create(|_request| async move {
        Ok(http_client::Response::builder()
            .status(500)
            .body("boom".into())
            .unwrap())
    });
    let request = Request::get("https://api.bitbucket.org/2.0/user")
        .body(AsyncBody::empty())
        .unwrap();

    let error = futures::executor::block_on(bitbucket_send(&client, request, "load user"))
        .expect_err("a 500 response should be an error");
    assert!(
        error.downcast_ref::<PullRequestAuthError>().is_none(),
        "non-401 failures should not be treated as an auth error"
    );
}

#[test]
fn test_bitbucket_pull_request_into_summary() {
    let json = r#"{
        "id": 42,
        "title": "Add device flow",
        "state": "OPEN",
        "draft": true,
        "author": { "nickname": "octocat", "display_name": "Octo Cat" },
        "source": { "branch": { "name": "feature" }, "commit": { "hash": "aaa111" } },
        "destination": { "branch": { "name": "main" }, "commit": { "hash": "bbb222" } },
        "links": { "html": { "href": "https://bitbucket.org/owner/repo/pull-requests/42" } },
        "updated_on": "2026-01-02T03:04:05Z",
        "summary": { "raw": "Body text" }
    }"#;
    let pr: BitbucketPullRequest = serde_json::from_str(json).unwrap();
    let state = pr.pull_request_state();
    let summary = pr.into_summary(state).unwrap();

    assert_eq!(summary.number, 42);
    assert_eq!(summary.title.to_string(), "Add device flow");
    // nickname is preferred over display_name.
    assert_eq!(summary.author_login.to_string(), "octocat");
    assert_eq!(summary.state, PullRequestState::Open);
    assert_eq!(summary.source_branch.to_string(), "feature");
    assert_eq!(summary.target_branch.to_string(), "main");
    assert_eq!(
        summary.url.as_str(),
        "https://bitbucket.org/owner/repo/pull-requests/42"
    );
    assert!(summary.is_draft);
}

#[test]
fn test_bitbucket_pull_request_into_detail_defaults_unsupported_fields() {
    let json = r#"{
        "id": 7,
        "title": "Ship it",
        "state": "MERGED",
        "author": { "display_name": "Octo Cat" },
        "source": { "branch": { "name": "topic" }, "commit": { "hash": "headsha" } },
        "destination": { "branch": { "name": "main" }, "commit": { "hash": "basesha" } },
        "links": { "html": { "href": "https://bitbucket.org/owner/repo/pull-requests/7" } },
        "updated_on": "2026-01-03T00:00:00Z",
        "created_on": "2026-01-01T00:00:00Z",
        "summary": { "raw": "Detailed body" }
    }"#;
    let pr: BitbucketPullRequest = serde_json::from_str(json).unwrap();
    let detail = pr.into_detail().unwrap();

    assert_eq!(detail.state, PullRequestState::Merged);
    assert_eq!(detail.body.to_string(), "Detailed body");
    assert_eq!(detail.head_sha.to_string(), "headsha");
    assert_eq!(detail.base_sha.to_string(), "basesha");
    // display_name is used when nickname is absent.
    assert_eq!(detail.author_login.to_string(), "Octo Cat");
    assert_eq!(detail.created_at.to_string(), "2026-01-01T00:00:00Z");
    // Bitbucket Cloud does not report these on the PR object.
    assert_eq!(detail.is_mergeable, None);
    assert_eq!(detail.additions, 0);
    assert_eq!(detail.deletions, 0);
    assert_eq!(detail.changed_files, 0);
    // The commit count comes from a separate request in `get_pull_request`.
    assert_eq!(detail.commits, None);
}

#[test]
fn test_bitbucket_viewer_review_from_participants() {
    let json = r#"{
        "id": 9,
        "title": "Tinted buttons",
        "state": "OPEN",
        "links": { "html": { "href": "https://bitbucket.org/owner/repo/pull-requests/9" } },
        "participants": [
            { "user": { "uuid": "{approver}" }, "approved": true, "state": "approved" },
            { "user": { "uuid": "{blocker}" }, "approved": false, "state": "changes_requested" },
            { "user": { "uuid": "{lurker}" }, "approved": false, "state": null }
        ]
    }"#;
    let pr: BitbucketPullRequest = serde_json::from_str(json).unwrap();

    assert_eq!(
        pr.viewer_review("{approver}"),
        Some(PullRequestReviewVerdict::Approve)
    );
    assert_eq!(
        pr.viewer_review("{blocker}"),
        Some(PullRequestReviewVerdict::RequestChanges)
    );
    // A participant who has neither approved nor blocked has no verdict.
    assert_eq!(pr.viewer_review("{lurker}"), None);
    // An account that is not a participant has no verdict.
    assert_eq!(pr.viewer_review("{stranger}"), None);
}

#[test]
fn test_bitbucket_pull_request_state_mapping() {
    let cases = [
        ("OPEN", PullRequestState::Open),
        ("MERGED", PullRequestState::Merged),
        ("DECLINED", PullRequestState::Closed),
        ("SUPERSEDED", PullRequestState::Closed),
    ];
    for (raw_state, expected) in cases {
        let json = format!(
            r#"{{
                "id": 1,
                "title": "t",
                "state": "{raw_state}",
                "links": {{ "html": {{ "href": "https://bitbucket.org/o/r/pull-requests/1" }} }}
            }}"#
        );
        let pr: BitbucketPullRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(pr.pull_request_state(), expected, "state {raw_state}");
    }
}

#[test]
fn test_bitbucket_comment_into_comment_prefers_to_line() {
    let json = r#"{
        "id": 9001,
        "user": { "nickname": "reviewer" },
        "content": { "raw": "Nit: rename this" },
        "created_on": "2026-01-04T05:06:07Z",
        "inline": { "path": "src/main.rs", "to": 120, "from": 110 },
        "links": { "html": { "href": "https://bitbucket.org/o/r/pull-requests/7/_/diff#comment-9001" } }
    }"#;
    let comment: BitbucketComment = serde_json::from_str(json).unwrap();
    let mapped = comment.into_comment().unwrap();

    assert_eq!(mapped.id, 9001);
    assert_eq!(mapped.author_login.to_string(), "reviewer");
    assert_eq!(mapped.body.to_string(), "Nit: rename this");
    assert_eq!(mapped.path.to_string(), "src/main.rs");
    // `to` is preferred over `from`: an unchanged line counts in the changed file.
    assert_eq!(mapped.line, Some(120));
    assert_eq!(mapped.side, Some(DiffCommentSide::Right));
}

#[test]
fn test_bitbucket_comment_on_removed_line_is_on_the_left() {
    let json = r#"{
        "id": 9002,
        "content": { "raw": "Why drop this?" },
        "inline": { "path": "src/main.rs", "from": 110 }
    }"#;
    let comment: BitbucketComment = serde_json::from_str(json).unwrap();
    let mapped = comment.into_comment().unwrap();
    assert_eq!(mapped.line, Some(110));
    assert_eq!(mapped.side, Some(DiffCommentSide::Left));
}

#[test]
fn test_bitbucket_comment_without_html_link_falls_back() {
    // No links and no inline anchor: must not panic; URL falls back to the host root.
    let json = r#"{
        "id": 5,
        "user": { "display_name": "Someone" },
        "content": { "raw": "General feedback" },
        "created_on": "2026-01-04T05:06:07Z"
    }"#;
    let comment: BitbucketComment = serde_json::from_str(json).unwrap();
    let mapped = comment.into_comment().unwrap();

    assert_eq!(mapped.author_login.to_string(), "Someone");
    assert_eq!(mapped.path.to_string(), "");
    assert_eq!(mapped.line, None);
    assert_eq!(mapped.side, None);
    assert_eq!(mapped.url.as_str(), "https://bitbucket.org/");
}
