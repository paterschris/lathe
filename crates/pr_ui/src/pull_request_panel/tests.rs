use super::*;
use git::repository::Worktree as GitWorktree;
use gpui::TestAppContext;
use project::{FakeFs, Project};
use serde_json::json;
use settings::SettingsStore;
use std::path::{Path, PathBuf};
use util::path;
use workspace::MultiWorkspace;

fn summary(number: u32, updated_at: &str) -> PullRequestSummary {
    PullRequestSummary {
        number,
        title: format!("PR {number}").into(),
        author_login: "octocat".into(),
        state: PullRequestState::Open,
        source_branch: "feature".into(),
        target_branch: "main".into(),
        url: "https://example.com/pull/1".parse().unwrap(),
        updated_at: updated_at.into(),
        is_draft: false,
    }
}

fn loaded(summaries: Vec<PullRequestSummary>) -> LoadedPullRequests {
    LoadedPullRequests {
        authored: Vec::new(),
        others: summaries,
        may_have_more: false,
    }
}

#[test]
fn first_load_flags_nothing() {
    let mut last_seen = HashMap::new();
    let mut updated = HashSet::default();
    note_updated_pull_requests(
        &mut last_seen,
        &mut updated,
        &loaded(vec![summary(1, "2026-09-14T10:00:00Z")]),
    );
    assert!(
        updated.is_empty(),
        "opening the panel should not flag every row"
    );
    assert_eq!(last_seen.len(), 1);
}

#[test]
fn only_a_moved_timestamp_flags_a_pull_request() {
    let mut last_seen = HashMap::new();
    let mut updated = HashSet::default();
    let first = loaded(vec![
        summary(1, "2026-09-14T10:00:00Z"),
        summary(2, "2026-09-14T10:00:00Z"),
    ]);
    note_updated_pull_requests(&mut last_seen, &mut updated, &first);

    // PR 1 changed, PR 2 came back identical.
    let second = loaded(vec![
        summary(1, "2026-09-14T11:30:00Z"),
        summary(2, "2026-09-14T10:00:00Z"),
    ]);
    note_updated_pull_requests(&mut last_seen, &mut updated, &second);

    assert!(updated.contains(&1));
    assert!(!updated.contains(&2), "an unchanged PR must not be flagged");
}

#[test]
fn a_flag_survives_later_refreshes_until_it_is_cleared() {
    let mut last_seen = HashMap::new();
    let mut updated = HashSet::default();
    note_updated_pull_requests(
        &mut last_seen,
        &mut updated,
        &loaded(vec![summary(1, "2026-09-14T10:00:00Z")]),
    );
    note_updated_pull_requests(
        &mut last_seen,
        &mut updated,
        &loaded(vec![summary(1, "2026-09-14T11:00:00Z")]),
    );
    assert!(updated.contains(&1));

    // A refresh that sees no further change must not clear the mark: the
    // user has still not opened it.
    note_updated_pull_requests(
        &mut last_seen,
        &mut updated,
        &loaded(vec![summary(1, "2026-09-14T11:00:00Z")]),
    );
    assert!(
        updated.contains(&1),
        "the indicator clears on open, not on the next refresh"
    );

    // Opening the PR is what clears it.
    updated.remove(&1);
    note_updated_pull_requests(
        &mut last_seen,
        &mut updated,
        &loaded(vec![summary(1, "2026-09-14T11:00:00Z")]),
    );
    assert!(!updated.contains(&1));

    // A change after that flags it again.
    note_updated_pull_requests(
        &mut last_seen,
        &mut updated,
        &loaded(vec![summary(1, "2026-09-14T12:00:00Z")]),
    );
    assert!(updated.contains(&1));
}

fn reviewer(
    login: &str,
    is_me: bool,
    verdict: Option<PullRequestReviewVerdict>,
) -> PullRequestReviewer {
    PullRequestReviewer {
        login: login.into(),
        verdict,
        is_me,
    }
}

fn reviewer_cache(
    entries: Vec<(u32, Vec<PullRequestReviewer>)>,
) -> HashMap<u32, (SharedString, Vec<PullRequestReviewer>)> {
    entries
        .into_iter()
        .map(|(number, reviewers)| {
            (
                number,
                (SharedString::from("2026-09-14T11:00:00Z"), reviewers),
            )
        })
        .collect()
}

#[test]
fn the_viewers_own_verdict_clears_the_updated_indicator() {
    let mut updated: HashSet<u32> = [1, 2, 3, 4, 5].into_iter().collect();
    let reviewers = reviewer_cache(vec![
        (
            1,
            vec![reviewer(
                "me",
                true,
                Some(PullRequestReviewVerdict::Approve),
            )],
        ),
        (
            2,
            vec![reviewer(
                "me",
                true,
                Some(PullRequestReviewVerdict::RequestChanges),
            )],
        ),
        (
            3,
            vec![reviewer(
                "me",
                true,
                Some(PullRequestReviewVerdict::Comment),
            )],
        ),
        (4, vec![reviewer("me", true, None)]),
        (
            5,
            vec![reviewer(
                "octocat",
                false,
                Some(PullRequestReviewVerdict::Approve),
            )],
        ),
    ]);

    clear_updated_for_own_verdict(&mut updated, &reviewers);

    assert!(!updated.contains(&1), "our approval clears the indicator");
    assert!(
        !updated.contains(&2),
        "our requested changes clear the indicator"
    );
    assert!(
        updated.contains(&3),
        "a comment-only review settles nothing"
    );
    assert!(updated.contains(&4), "a pending review is not a verdict");
    assert!(updated.contains(&5), "someone else's approval is not ours");
}

#[test]
fn a_pull_request_without_cached_reviewers_stays_flagged() {
    let mut updated: HashSet<u32> = [1].into_iter().collect();
    clear_updated_for_own_verdict(&mut updated, &reviewer_cache(vec![(1, Vec::new())]));
    assert!(updated.contains(&1));

    clear_updated_for_own_verdict(&mut updated, &HashMap::new());
    assert!(
        updated.contains(&1),
        "reviewers that have not loaded yet must not clear the indicator"
    );
}

#[gpui::test]
async fn sync_sections_groups_linked_worktrees_with_their_repository(cx: &mut TestAppContext) {
    cx.update(|cx| {
        zlog::init_test();
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        GitHostingProviderRegistry::default_global(cx);
    });

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/root"),
        json!({
            "offline-mode": { ".git": {} },
        }),
    )
    .await;
    fs.set_branch_name(Path::new(path!("/root/offline-mode/.git")), Some("master"));
    fs.insert_branches(
        Path::new(path!("/root/offline-mode/.git")),
        &["master", "pr12-review"],
    );

    // A linked worktree of `offline-mode`, checked out beside it. The git
    // store reports it as its own repository, so without grouping the panel
    // renders a second section titled `.pr12-review`.
    fs.add_linked_worktree_for_repo(
        Path::new(path!("/root/offline-mode/.git")),
        true,
        GitWorktree {
            path: PathBuf::from(path!("/root/.pr12-review")),
            ref_name: Some("refs/heads/pr12-review".into()),
            sha: "abc123".into(),
            is_main: false,
            is_bare: false,
        },
    )
    .await;

    let project = Project::test(
        fs,
        [
            path!("/root/offline-mode").as_ref(),
            path!("/root/.pr12-review").as_ref(),
        ],
        cx,
    )
    .await;
    project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;

    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = multi_workspace.read_with(cx, |workspace, _| workspace.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        PullRequestPanel::new(workspace, window, cx)
    });

    // Without this the test could pass vacuously: if the worktree never
    // registered as its own repository there would be one section anyway,
    // and the grouping below would never have run.
    let repository_count = project.read_with(cx, |project, cx| {
        project.git_store().read(cx).repositories().len()
    });
    assert_eq!(
        repository_count, 2,
        "the linked worktree must register as a separate repository for this \
         test to exercise the grouping at all"
    );

    let display_names = panel.read_with(cx, |panel, _| {
        panel
            .sections
            .iter()
            .map(|section| section.display_name.to_string())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        display_names,
        ["offline-mode"],
        "a linked worktree shares its repository's remote, so its pull requests \
         belong under the main checkout rather than in a section of their own"
    );
}

#[gpui::test]
async fn sync_sections_includes_each_open_repository(cx: &mut TestAppContext) {
    cx.update(|cx| {
        zlog::init_test();
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        GitHostingProviderRegistry::default_global(cx);
    });

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/root"),
        json!({
            "backend": { ".git": {} },
            "management-ui": { ".git": {} },
        }),
    )
    .await;

    let project = Project::test(
        fs,
        [
            path!("/root/backend").as_ref(),
            path!("/root/management-ui").as_ref(),
        ],
        cx,
    )
    .await;
    let scan_complete = project.read_with(cx, |project, cx| project.wait_for_initial_scan(cx));
    scan_complete.await;

    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = multi_workspace.read_with(cx, |workspace, _| workspace.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        PullRequestPanel::new(workspace, window, cx)
    });

    let display_names = panel.read_with(cx, |panel, _| {
        panel
            .sections
            .iter()
            .map(|section| section.display_name.to_string())
            .collect::<Vec<_>>()
    });
    assert_eq!(display_names, ["backend", "management-ui"]);

    let backend_id = panel.read_with(cx, |panel, _| panel.sections[0].id);
    panel.update(cx, |panel, cx| {
        panel.toggle_section_collapsed(backend_id, cx);
    });
    assert!(panel.read_with(cx, |panel, _| {
        panel.collapsed_sections.contains(&backend_id)
    }));

    panel.update(cx, |panel, cx| {
        panel.toggle_section_collapsed(backend_id, cx);
    });
    assert!(!panel.read_with(cx, |panel, _| {
        panel.collapsed_sections.contains(&backend_id)
    }));
}

/// A host that only has a name and a base URL, for matching sections.
struct NamedHost(&'static str);

#[async_trait::async_trait]
impl git::GitHostingProvider for NamedHost {
    fn name(&self) -> String {
        "Named".into()
    }
    fn base_url(&self) -> url::Url {
        url::Url::parse(self.0).unwrap()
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
}

#[gpui::test]
async fn reviewing_with_an_agent_marks_the_pull_request_read(cx: &mut TestAppContext) {
    cx.update(|cx| {
        zlog::init_test();
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        GitHostingProviderRegistry::default_global(cx);
    });

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/root"),
        json!({
            "backend": { ".git": {} },
            "management-ui": { ".git": {} },
        }),
    )
    .await;
    let project = Project::test(
        fs,
        [
            path!("/root/backend").as_ref(),
            path!("/root/management-ui").as_ref(),
        ],
        cx,
    )
    .await;
    let scan_complete = project.read_with(cx, |project, cx| project.wait_for_initial_scan(cx));
    scan_complete.await;

    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = multi_workspace.read_with(cx, |workspace, _| workspace.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        PullRequestPanel::new(workspace, window, cx)
    });

    // Both repositories have PR #7 updated since it was last seen; only the
    // backend is on the host.
    let remote = |repo: &str| ParsedGitRemote {
        owner: "acme".into(),
        repo: repo.to_string().into(),
    };
    let backend_id = panel.update(cx, |panel, _| {
        for (section, repo) in panel.sections.iter_mut().zip(["backend", "management-ui"]) {
            section.updated_since_seen.extend([7, 8]);
            section.host_context = Some((
                Arc::new(NamedHost("https://git.example"))
                    as Arc<dyn git::GitHostingProvider + Send + Sync>,
                remote(repo),
            ));
        }
        panel.sections[0].id
    });
    let updated = |panel: &Entity<PullRequestPanel>, cx: &mut gpui::VisualTestContext| {
        panel.read_with(cx, |panel, _| {
            panel
                .sections
                .iter()
                .map(|section| {
                    let mut numbers = section
                        .updated_since_seen
                        .iter()
                        .copied()
                        .collect::<Vec<_>>();
                    numbers.sort();
                    numbers
                })
                .collect::<Vec<_>>()
        })
    };

    // From the panel's own row: by repository.
    panel.update(cx, |panel, cx| {
        panel.mark_read_in_repository(backend_id, 8, cx)
    });
    assert_eq!(updated(&panel, cx), vec![vec![7], vec![7, 8]]);

    // From a pull request view: by host and remote, so another host or
    // repository with the same number keeps its indicator.
    panel.update(cx, |panel, cx| {
        panel.mark_read_for_remote("https://other.example/", &remote("backend"), 7, cx);
        panel.mark_read_for_remote("https://git.example/", &remote("backend"), 7, cx);
    });
    assert_eq!(updated(&panel, cx), vec![Vec::<u32>::new(), vec![7, 8]]);
}
