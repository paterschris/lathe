use pretty_assertions::assert_eq;

use super::*;
use http_client::FakeHttpClient;

#[test]
fn test_github_list_filters_to_requested_reviewer() {
    // With `reviewer_is_me`, the provider first resolves the caller's login
    // via `/user`, then keeps only PRs whose `requested_reviewers` include it.
    let client: Arc<dyn HttpClient> = FakeHttpClient::create(|request| async move {
        let path = request.uri().path();
        let body = if path == "/user" {
            r#"{"login":"octocat"}"#
        } else if path.ends_with("/pulls") {
            r#"[
                {"number":1,"title":"Mine to review","state":"open",
                 "user":{"login":"alice"},
                 "requested_reviewers":[{"login":"octocat"}],
                 "head":{"ref":"a","sha":"a1"},"base":{"ref":"main","sha":"b1"},
                 "html_url":"https://github.com/owner/repo/pull/1","updated_at":"2026-01-02T00:00:00Z"},
                {"number":2,"title":"Not mine","state":"open",
                 "user":{"login":"bob"},
                 "requested_reviewers":[{"login":"carol"}],
                 "head":{"ref":"c","sha":"c1"},"base":{"ref":"main","sha":"b2"},
                 "html_url":"https://github.com/owner/repo/pull/2","updated_at":"2026-01-01T00:00:00Z"}
            ]"#
        } else {
            "[]"
        };
        Ok(http_client::Response::builder()
            .status(200)
            .body(body.into())
            .unwrap())
    });

    let remote = ParsedGitRemote {
        owner: "owner".into(),
        repo: "repo".into(),
    };
    let filter = PullRequestListFilter {
        states: Some(vec![PullRequestState::Open]),
        author: None,
        reviewer_is_me: true,
        author_is_me: false,
        limit: Some(50),
        page: None,
    };
    let summaries = futures::executor::block_on(Github::public_instance().list_pull_requests(
        &remote,
        filter,
        Some(GitHostAuth::Bearer("token".into())),
        client,
    ))
    .unwrap();

    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].number, 1);
    assert_eq!(summaries[0].title.to_string(), "Mine to review");
}

#[test]
fn test_github_reviewer_filter_includes_prs_i_already_voted_on() {
    // Submitting a review removes the viewer from `requested_reviewers`, and
    // reviewing unasked never puts them there, so PRs the viewer approved or
    // blocked come from the reviewed-by search instead. A comment-only review
    // and a dismissed approval don't count.
    let client: Arc<dyn HttpClient> = FakeHttpClient::create(|request| async move {
        let path = request.uri().path();
        let body = if path == "/user" {
            r#"{"login":"octocat"}"#
        } else if path == "/search/issues" {
            r#"{"items":[{"number":2},{"number":3},{"number":4},{"number":99}]}"#
        } else if path.ends_with("/pulls/2/reviews") {
            r#"[{"id":1,"user":{"login":"octocat"},"state":"COMMENTED"},
                {"id":2,"user":{"login":"OctoCat"},"state":"APPROVED"}]"#
        } else if path.ends_with("/pulls/3/reviews") {
            r#"[{"id":3,"user":{"login":"octocat"},"state":"COMMENTED"}]"#
        } else if path.ends_with("/pulls/4/reviews") {
            r#"[{"id":4,"user":{"login":"octocat"},"state":"APPROVED"},
                {"id":5,"user":{"login":"octocat"},"state":"DISMISSED"}]"#
        } else if path.ends_with("/pulls") {
            r#"[
                {"number":1,"title":"Awaiting me","state":"open",
                 "user":{"login":"alice"},
                 "requested_reviewers":[{"login":"octocat"}],
                 "head":{"ref":"a","sha":"a1"},"base":{"ref":"main","sha":"b1"},
                 "html_url":"https://github.com/owner/repo/pull/1","updated_at":"2026-01-04T00:00:00Z"},
                {"number":2,"title":"Approved unasked","state":"open",
                 "user":{"login":"bob"},
                 "requested_reviewers":[],
                 "head":{"ref":"c","sha":"c1"},"base":{"ref":"main","sha":"b2"},
                 "html_url":"https://github.com/owner/repo/pull/2","updated_at":"2026-01-03T00:00:00Z"},
                {"number":3,"title":"Only commented","state":"open",
                 "user":{"login":"bob"},
                 "requested_reviewers":[],
                 "head":{"ref":"d","sha":"d1"},"base":{"ref":"main","sha":"b3"},
                 "html_url":"https://github.com/owner/repo/pull/3","updated_at":"2026-01-02T00:00:00Z"},
                {"number":4,"title":"Approval dismissed","state":"open",
                 "user":{"login":"bob"},
                 "requested_reviewers":[],
                 "head":{"ref":"e","sha":"e1"},"base":{"ref":"main","sha":"b4"},
                 "html_url":"https://github.com/owner/repo/pull/4","updated_at":"2026-01-01T00:00:00Z"}
            ]"#
        } else {
            "[]"
        };
        Ok(http_client::Response::builder()
            .status(200)
            .body(body.into())
            .unwrap())
    });

    let remote = ParsedGitRemote {
        owner: "owner".into(),
        repo: "repo".into(),
    };
    let filter = PullRequestListFilter {
        states: Some(vec![PullRequestState::Open]),
        author: None,
        reviewer_is_me: true,
        author_is_me: false,
        limit: Some(50),
        page: None,
    };
    let summaries = futures::executor::block_on(Github::public_instance().list_pull_requests(
        &remote,
        filter,
        Some(GitHostAuth::Bearer("token".into())),
        client,
    ))
    .unwrap();

    let numbers: Vec<u32> = summaries.iter().map(|summary| summary.number).collect();
    assert_eq!(numbers, vec![1, 2]);
}

#[test]
fn test_github_list_filters_to_authenticated_author() {
    let client: Arc<dyn HttpClient> = FakeHttpClient::create(|request| async move {
        let path = request.uri().path();
        let body = if path == "/user" {
            r#"{"login":"OctoCat"}"#
        } else if path.ends_with("/pulls") {
            r#"[
                {"number":1,"title":"Mine","state":"open",
                 "user":{"login":"octocat"},
                 "requested_reviewers":[],
                 "head":{"ref":"a","sha":"a1"},"base":{"ref":"main","sha":"b1"},
                 "html_url":"https://github.com/owner/repo/pull/1","updated_at":"2026-01-02T00:00:00Z"},
                {"number":2,"title":"Theirs","state":"open",
                 "user":{"login":"alice"},
                 "requested_reviewers":[],
                 "head":{"ref":"c","sha":"c1"},"base":{"ref":"main","sha":"b2"},
                 "html_url":"https://github.com/owner/repo/pull/2","updated_at":"2026-01-01T00:00:00Z"}
            ]"#
        } else {
            "[]"
        };
        Ok(http_client::Response::builder()
            .status(200)
            .body(body.into())
            .unwrap())
    });

    let remote = ParsedGitRemote {
        owner: "owner".into(),
        repo: "repo".into(),
    };
    let filter = PullRequestListFilter {
        states: Some(vec![PullRequestState::Open]),
        author: None,
        reviewer_is_me: false,
        author_is_me: true,
        limit: Some(50),
        page: None,
    };
    let summaries = futures::executor::block_on(Github::public_instance().list_pull_requests(
        &remote,
        filter,
        Some(GitHostAuth::Bearer("token".into())),
        client,
    ))
    .unwrap();

    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].number, 1);
    assert_eq!(summaries[0].author_login.to_string(), "octocat");
}

#[test]
fn test_github_author_filter_errors_when_login_cannot_be_resolved() {
    let client: Arc<dyn HttpClient> = FakeHttpClient::create(|request| async move {
        let path = request.uri().path();
        let body = if path == "/user" { r#"{}"# } else { "[]" };
        Ok(http_client::Response::builder()
            .status(200)
            .body(body.into())
            .unwrap())
    });

    let remote = ParsedGitRemote {
        owner: "owner".into(),
        repo: "repo".into(),
    };
    let filter = PullRequestListFilter {
        states: Some(vec![PullRequestState::Open]),
        author: None,
        reviewer_is_me: false,
        author_is_me: true,
        limit: Some(50),
        page: None,
    };
    let error = futures::executor::block_on(Github::public_instance().list_pull_requests(
        &remote,
        filter,
        Some(GitHostAuth::Bearer("token".into())),
        client,
    ))
    .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("parsing authenticated GitHub user")
    );
}

#[test]
fn test_github_pull_request_reviewers_marks_viewer_and_pending() {
    let client: Arc<dyn HttpClient> = FakeHttpClient::create(|request| async move {
        let path = request.uri().path();
        let body = if path == "/user" {
            r#"{"login":"octocat"}"#
        } else if path.ends_with("/pulls/7") {
            r#"{"number":7,"title":"Reviewers","state":"open",
                "user":{"login":"alice"},
                "requested_reviewers":[{"login":"pending"}],
                "head":{"ref":"a","sha":"a1"},"base":{"ref":"main","sha":"b1"},
                "html_url":"https://github.com/owner/repo/pull/7","updated_at":"2026-01-02T00:00:00Z"}"#
        } else if path.ends_with("/pulls/7/reviews") {
            r#"[
                {"id":1,"user":{"login":"octocat"},"state":"APPROVED"},
                {"id":2,"user":{"login":"carol"},"state":"CHANGES_REQUESTED"}
            ]"#
        } else {
            "[]"
        };
        Ok(http_client::Response::builder()
            .status(200)
            .body(body.into())
            .unwrap())
    });

    let remote = ParsedGitRemote {
        owner: "owner".into(),
        repo: "repo".into(),
    };
    let reviewers = futures::executor::block_on(Github::public_instance().pull_request_reviewers(
        &remote,
        7,
        Some(GitHostAuth::Bearer("token".into())),
        client,
    ))
    .unwrap();

    assert_eq!(reviewers.len(), 3);
    assert_eq!(reviewers[0].login.to_string(), "octocat");
    assert_eq!(
        reviewers[0].verdict,
        Some(PullRequestReviewVerdict::Approve)
    );
    assert!(reviewers[0].is_me);
    assert_eq!(
        reviewers[1].verdict,
        Some(PullRequestReviewVerdict::RequestChanges)
    );
    assert_eq!(reviewers[2].login.to_string(), "pending");
    assert_eq!(reviewers[2].verdict, None);
    assert!(!reviewers[2].is_me);
}

#[test]
fn test_github_pull_request_reviewers_without_auth_does_not_mark_me() {
    let client: Arc<dyn HttpClient> = FakeHttpClient::create(|request| async move {
        let path = request.uri().path();
        let (status, body) = if path == "/user" {
            (401, r#"{"message":"bad credentials"}"#)
        } else if path.ends_with("/pulls/7") {
            (
                200,
                r#"{"number":7,"title":"Reviewers","state":"open",
                "user":{"login":"alice"},
                "requested_reviewers":[],
                "head":{"ref":"a","sha":"a1"},"base":{"ref":"main","sha":"b1"},
                "html_url":"https://github.com/owner/repo/pull/7","updated_at":"2026-01-02T00:00:00Z"}"#,
            )
        } else if path.ends_with("/pulls/7/reviews") {
            (
                200,
                r#"[{"id":1,"user":{"login":"octocat"},"state":"APPROVED"}]"#,
            )
        } else {
            (200, "[]")
        };
        Ok(http_client::Response::builder()
            .status(status)
            .body(body.into())
            .unwrap())
    });

    let remote = ParsedGitRemote {
        owner: "owner".into(),
        repo: "repo".into(),
    };
    let reviewers = futures::executor::block_on(
        Github::public_instance().pull_request_reviewers(&remote, 7, None, client),
    )
    .unwrap();

    assert_eq!(reviewers.len(), 1);
    assert_eq!(reviewers[0].login.to_string(), "octocat");
    assert!(!reviewers[0].is_me);
}
