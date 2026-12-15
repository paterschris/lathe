//! Pull requests for paired phones: lists, details, diffs and reviews for the
//! repositories in open workspaces, through the accounts connected in Lathe,
//! the same way the pull request panel loads them. No host token leaves Lathe.

use crate::{
    bridge::open_workspace,
    crypto::encode_url_safe,
    protocol::{
        DesktopMessage, DiffSide, ErrorBody, ErrorCode, PhoneMessage, PullRequestChecks,
        PullRequestDetail, PullRequestFile, PullRequestFilter, PullRequestRepo,
        PullRequestReviewer, PullRequestState, PullRequestSummary, RepoStatus, ReviewComment,
        ReviewVerdict,
    },
};
use collections::HashMap;
use futures::FutureExt as _;
use git::{GitHostAuth, GitHostingProvider, GitHostingProviderRegistry, ParsedGitRemote};
use gpui::{
    App, AsyncApp, BackgroundExecutor, Entity, EntityId, SharedString, Task,
    http_client::HttpClient,
};
use pr_ui::pull_request_loader::{
    LoadOutcome, failure_summary, load_pull_requests, pull_request_repositories, remote_candidates,
};
use project::git_store::Repository;
use sha2::{Digest as _, Sha256};
use std::{sync::Arc, time::Duration};
use util::ResultExt as _;

mod messages;
mod repos;

use messages::{detail_message, diff_parts, host_verdict, split_diff, summary, verdict};
use repos::{
    connect, find_repo, host_error, list_parts, list_repo, repo_not_found, reviewer,
    workspace_repos,
};

/// Room for a message's own fields around what it carries.
const FRAME_OVERHEAD_BYTES: usize = 1024;
/// A description longer than this is cut; the rest is on the host.
const MAX_BODY_CHARS: usize = 32 * 1024;
/// The longest host error passed on to the phone.
const MAX_ERROR_CHARS: usize = 300;
const NO_HOSTS: &str = "Lathe has no git hosts set up.";
/// How long a list waits for reviewers before going without them.
const REVIEWER_TIME_LIMIT: Duration = Duration::from_secs(4);
/// Reviewer requests in flight at once, as in the panel.
const REVIEWER_BATCH: usize = 5;

fn frame_budget() -> usize {
    crate::companion::MAX_FRAME_PLAINTEXT_BYTES - FRAME_OVERHEAD_BYTES
}

/// Answers one of the pull request messages with the messages to send before
/// its ack, or the error to ack with. Any other message is a bug in the caller.
pub(crate) fn handle(
    message: PhoneMessage,
    cx: &mut App,
) -> Task<Result<Vec<DesktopMessage>, ErrorBody>> {
    // Absent only without the git hosting setup (tests); every host call then fails.
    let registry = GitHostingProviderRegistry::try_global(cx);
    let http_client = cx.http_client();
    match message {
        PhoneMessage::ListPullRequests {
            workspace_id,
            filter,
            reviewing,
            repo_id,
            page,
        } => {
            let repos = match workspace_repos(&workspace_id, cx) {
                Ok(repos) => repos,
                Err(error) => return Task::ready(Err(error)),
            };
            let repos = match &repo_id {
                Some(repo_id) => match repos.into_iter().find(|repo| &repo.repo_id == repo_id) {
                    Some(repo) => vec![repo],
                    None => return Task::ready(Err(repo_not_found())),
                },
                None => repos,
            };
            let page = page.unwrap_or(1).max(1);
            // One task per repository, so a slow host doesn't hold up the rest.
            let tasks = repos
                .into_iter()
                .map(|repo| {
                    let registry = registry.clone();
                    let http_client = http_client.clone();
                    cx.spawn(async move |cx| {
                        list_repo(
                            repo,
                            registry.as_ref(),
                            filter,
                            reviewing,
                            page,
                            &http_client,
                            cx,
                        )
                        .await
                    })
                })
                .collect::<Vec<_>>();
            cx.spawn(async move |_| {
                let listed = futures::future::join_all(tasks).await;
                Ok(list_parts(&workspace_id, filter, reviewing, listed))
            })
        }
        PhoneMessage::GetPullRequest {
            workspace_id,
            repo_id,
            number,
        } => {
            let repo = match find_repo(&workspace_id, &repo_id, cx) {
                Ok(repo) => repo,
                Err(error) => return Task::ready(Err(error)),
            };
            cx.spawn(async move |cx| {
                let host = connect(&repo, registry.as_ref(), &http_client, cx).await?;
                let detail = host
                    .provider
                    .get_pull_request(&host.remote, number, host.auth.clone(), http_client.clone())
                    .await
                    .map_err(host_error)?;
                // Comments are extra; a host that fails them still shows the pull request.
                let comments = host
                    .provider
                    .get_pull_request_comments(&host.remote, number, host.auth, http_client)
                    .await
                    .log_err()
                    .unwrap_or_default();
                Ok(vec![detail_message(
                    workspace_id,
                    repo_id,
                    detail,
                    comments,
                )])
            })
        }
        PhoneMessage::GetPullRequestDiff {
            workspace_id,
            repo_id,
            number,
        } => {
            let repo = match find_repo(&workspace_id, &repo_id, cx) {
                Ok(repo) => repo,
                Err(error) => return Task::ready(Err(error)),
            };
            cx.spawn(async move |cx| {
                let host = connect(&repo, registry.as_ref(), &http_client, cx).await?;
                let diff = host
                    .provider
                    .get_pull_request_diff(&host.remote, number, host.auth, http_client)
                    .await
                    .map_err(host_error)?;
                let files = split_diff(&diff);
                Ok(diff_parts(files, frame_budget())
                    .into_iter()
                    .enumerate()
                    .map(|(part, (files, last))| DesktopMessage::PullRequestDiff {
                        workspace_id: workspace_id.clone(),
                        repo_id: repo_id.clone(),
                        number,
                        part: part as u32,
                        last,
                        files,
                    })
                    .collect())
            })
        }
        PhoneMessage::SubmitReview {
            workspace_id,
            repo_id,
            number,
            verdict,
            body,
        } => {
            let repo = match find_repo(&workspace_id, &repo_id, cx) {
                Ok(repo) => repo,
                Err(error) => return Task::ready(Err(error)),
            };
            let body = body
                .map(|body| body.trim().to_string())
                .filter(|body| !body.is_empty());
            cx.spawn(async move |cx| {
                let host = connect(&repo, registry.as_ref(), &http_client, cx).await?;
                host.provider
                    .submit_review(
                        &host.remote,
                        number,
                        host_verdict(verdict),
                        body.map(SharedString::from),
                        host.auth,
                        http_client,
                    )
                    .await
                    .map_err(host_error)?;
                Ok(Vec::new())
            })
        }
        PhoneMessage::ReplyReviewComment {
            workspace_id,
            repo_id,
            number,
            comment_id,
            body,
        } => {
            let Ok(comment_id) = comment_id.parse::<u64>() else {
                return Task::ready(Err(ErrorBody::new(
                    ErrorCode::BadMessage,
                    "That comment id isn't one Lathe gave out.",
                )));
            };
            let body = body.trim().to_string();
            if body.is_empty() {
                return Task::ready(Err(ErrorBody::new(
                    ErrorCode::BadMessage,
                    "A reply needs some text.",
                )));
            }
            let repo = match find_repo(&workspace_id, &repo_id, cx) {
                Ok(repo) => repo,
                Err(error) => return Task::ready(Err(error)),
            };
            cx.spawn(async move |cx| {
                let host = connect(&repo, registry.as_ref(), &http_client, cx).await?;
                host.provider
                    .post_review_comment(
                        &host.remote,
                        number,
                        comment_id,
                        body.into(),
                        host.auth,
                        http_client,
                    )
                    .await
                    .map_err(host_error)?;
                Ok(Vec::new())
            })
        }
        PhoneMessage::CreateReviewComment {
            workspace_id,
            repo_id,
            number,
            path,
            line,
            side,
            body,
        } => {
            let body = body.trim().to_string();
            if body.is_empty() || path.is_empty() || line == 0 {
                return Task::ready(Err(ErrorBody::new(
                    ErrorCode::BadMessage,
                    "An inline comment needs a file, a line and some text.",
                )));
            }
            let repo = match find_repo(&workspace_id, &repo_id, cx) {
                Ok(repo) => repo,
                Err(error) => return Task::ready(Err(error)),
            };
            cx.spawn(async move |cx| {
                let host = connect(&repo, registry.as_ref(), &http_client, cx).await?;
                // Anchor to the head as the host sees it now, not as the phone last
                // loaded it: GitHub refuses a comment on a commit that isn't the head's.
                let head = host
                    .provider
                    .get_pull_request(&host.remote, number, host.auth.clone(), http_client.clone())
                    .await
                    .map_err(host_error)?
                    .head_sha;
                host.provider
                    .create_review_comment(
                        &host.remote,
                        number,
                        git::NewReviewComment {
                            commit_id: head,
                            path: path.into(),
                            line,
                            side: match side {
                                DiffSide::New => git::DiffCommentSide::Right,
                                DiffSide::Old => git::DiffCommentSide::Left,
                            },
                            body: body.into(),
                        },
                        host.auth,
                        http_client,
                    )
                    .await
                    .map_err(host_error)?;
                Ok(Vec::new())
            })
        }
        _ => Task::ready(Err(ErrorBody::new(
            ErrorCode::Internal,
            "Not a pull request message.",
        ))),
    }
}

fn expired_message(host: &str) -> String {
    format!("The {host} account connected in Lathe has expired. Reconnect it in Lathe.")
}

fn json_size<T: serde::Serialize>(value: &T) -> usize {
    serde_json::to_string(value).map_or(0, |json| json.len())
}

#[cfg(test)]
mod tests;
