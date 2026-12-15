use super::*;

/// The viewer's current verdict from their chronological review history: the most
/// recent approving or blocking review wins; comment-only and pending entries
/// don't change a prior verdict; a later DISMISSED clears it.
pub(crate) fn viewer_verdict_from_reviews(
    reviews: &[GithubReview],
    login: &str,
) -> Option<PullRequestReviewVerdict> {
    let mut verdict = None;
    for review in reviews {
        let is_viewer = review
            .user
            .as_ref()
            .is_some_and(|user| user.login.eq_ignore_ascii_case(login));
        if !is_viewer {
            continue;
        }
        match review.state.as_str() {
            "APPROVED" => verdict = Some(PullRequestReviewVerdict::Approve),
            "CHANGES_REQUESTED" => verdict = Some(PullRequestReviewVerdict::RequestChanges),
            "DISMISSED" => verdict = None,
            _ => {}
        }
    }
    verdict
}

/// The id of the viewer's own review that currently produces `verdict`, so it can
/// be dismissed to retract that verdict. Mirrors `viewer_verdict_from_reviews`:
/// the latest approving/blocking review wins and a later DISMISSED clears it, so
/// this returns an id only when the viewer's effective verdict still matches.
pub(crate) fn viewer_review_id_to_dismiss(
    reviews: &[GithubReview],
    login: &str,
    verdict: PullRequestReviewVerdict,
) -> Option<u64> {
    let mut current: Option<(u64, PullRequestReviewVerdict)> = None;
    for review in reviews {
        let is_viewer = review
            .user
            .as_ref()
            .is_some_and(|user| user.login.eq_ignore_ascii_case(login));
        if !is_viewer {
            continue;
        }
        match review.state.as_str() {
            "APPROVED" => current = Some((review.id, PullRequestReviewVerdict::Approve)),
            "CHANGES_REQUESTED" => {
                current = Some((review.id, PullRequestReviewVerdict::RequestChanges))
            }
            "DISMISSED" => current = None,
            _ => {}
        }
    }
    current
        .filter(|(_, current_verdict)| *current_verdict == verdict)
        .map(|(id, _)| id)
}

/// The full reviewer list: everyone who submitted a review (with their latest
/// verdict, in first-seen order) plus still-requested reviewers as pending
/// (`verdict: None`). `viewer_login` marks the authenticated user's own entry.
pub(crate) fn build_github_reviewers(
    reviews: &[GithubReview],
    requested: &[SharedString],
    viewer_login: Option<&str>,
) -> Vec<PullRequestReviewer> {
    let mut ordered: Vec<(String, Option<PullRequestReviewVerdict>)> = Vec::new();
    for review in reviews {
        let Some(user) = review.user.as_ref() else {
            continue;
        };
        if !ordered
            .iter()
            .any(|(login, _)| login.eq_ignore_ascii_case(&user.login))
        {
            ordered.push((user.login.clone(), None));
        }
        if let Some(entry) = ordered
            .iter_mut()
            .find(|(login, _)| login.eq_ignore_ascii_case(&user.login))
        {
            match review.state.as_str() {
                "APPROVED" => entry.1 = Some(PullRequestReviewVerdict::Approve),
                "CHANGES_REQUESTED" => entry.1 = Some(PullRequestReviewVerdict::RequestChanges),
                "DISMISSED" => entry.1 = None,
                _ => {}
            }
        }
    }
    for login in requested {
        if !ordered
            .iter()
            .any(|(existing, _)| existing.eq_ignore_ascii_case(login))
        {
            ordered.push((login.to_string(), None));
        }
    }
    ordered
        .into_iter()
        .map(|(login, verdict)| PullRequestReviewer {
            is_me: viewer_login.is_some_and(|viewer| viewer.eq_ignore_ascii_case(&login)),
            login: login.into(),
            verdict,
        })
        .collect()
}

pub(crate) enum GithubMethod {
    Get,
    Post,
    Put,
    Patch,
}

/// Builds the `Authorization` header value for a GitHub API request. Falls back
/// to the `GITHUB_TOKEN` environment variable when no stored credential is
/// supplied, preserving the previous headless/CI behavior.
pub(crate) fn github_auth_header(auth: &Option<GitHostAuth>) -> Option<String> {
    match auth {
        Some(GitHostAuth::Bearer(token)) => Some(format!("Bearer {token}")),
        // GitHub authenticates with bearer tokens; Basic credentials belong to
        // other hosts and are not applicable here.
        Some(GitHostAuth::Basic { .. }) => None,
        None => std::env::var("GITHUB_TOKEN")
            .ok()
            .filter(|token| !token.is_empty())
            .map(|token| format!("Bearer {token}")),
    }
}

pub(crate) fn github_request(
    method: GithubMethod,
    url: &str,
    accept: &str,
    auth: &Option<GitHostAuth>,
    json_body: Option<Vec<u8>>,
) -> Result<Request<AsyncBody>> {
    let builder = match method {
        GithubMethod::Get => Request::get(url),
        GithubMethod::Post => Request::post(url),
        GithubMethod::Put => Request::put(url),
        GithubMethod::Patch => Request::patch(url),
    };
    let mut builder = builder
        .header("Accept", accept)
        .header("User-Agent", "Lathe")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .follow_redirects(http_client::RedirectPolicy::FollowAll);
    if let Some(value) = github_auth_header(auth) {
        builder = builder.header("Authorization", value);
    }
    let request = match json_body {
        Some(body) => builder
            .header("Content-Type", "application/json")
            .body(AsyncBody::from(body))?,
        None => builder.body(AsyncBody::default())?,
    };
    Ok(request)
}

pub(crate) async fn github_send(
    client: &Arc<dyn HttpClient>,
    request: Request<AsyncBody>,
    context: &str,
) -> Result<Vec<u8>> {
    let mut response = client
        .send(request)
        .await
        .with_context(|| format!("error while {context}"))?;
    let mut bytes = Vec::new();
    response.body_mut().read_to_end(&mut bytes).await?;
    if response.status().as_u16() == 401 {
        return Err(PullRequestAuthError {
            host: "github.com".into(),
        }
        .into());
    }
    if !response.status().is_success() {
        bail!(
            "{context} failed ({}): {}",
            response.status().as_u16(),
            github_error_message(&bytes)
        );
    }
    Ok(bytes)
}

/// GitHub's top-level `message` on a 422 is just "Validation Failed"; the
/// actionable reason (e.g. "No commits between main and feature") lives in
/// `errors[].message`, so prefer those and fall back to the raw body.
pub(super) fn github_error_message(bytes: &[u8]) -> String {
    #[derive(Deserialize)]
    struct GithubErrorBody {
        message: Option<String>,
        #[serde(default)]
        errors: Vec<GithubErrorDetail>,
    }
    #[derive(Deserialize)]
    struct GithubErrorDetail {
        message: Option<String>,
    }

    let Ok(body) = serde_json::from_slice::<GithubErrorBody>(bytes) else {
        return String::from_utf8_lossy(bytes).into_owned();
    };
    let details = body
        .errors
        .into_iter()
        .filter_map(|error| error.message)
        .collect::<Vec<_>>();
    if !details.is_empty() {
        details.join("; ")
    } else if let Some(message) = body.message {
        message
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// Maps a [`PullRequestListFilter`] to GitHub's single-valued `state` query
/// parameter. GitHub has no "merged" state (merged PRs are closed with a
/// `merged_at`), so merged is folded into closed and refined client-side.
pub(crate) fn github_list_state(filter: &PullRequestListFilter) -> &'static str {
    match &filter.states {
        None => "all",
        Some(states) => {
            let wants_open = states.contains(&PullRequestState::Open);
            let wants_closed = states.contains(&PullRequestState::Closed)
                || states.contains(&PullRequestState::Merged);
            match (wants_open, wants_closed) {
                (true, false) => "open",
                (false, true) => "closed",
                _ => "all",
            }
        }
    }
}
