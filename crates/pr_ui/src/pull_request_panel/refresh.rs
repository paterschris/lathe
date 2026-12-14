//! Loading pull requests: syncing sections with the git store, refreshing, paging and review enrichment.

use super::*;

impl PullRequestPanel {
    /// Reconciles the sections with the workspace's repositories: existing
    /// sections keep their loaded pull requests, repositories that have gone
    /// away drop out, and newly opened ones start loading immediately.
    pub(super) fn sync_sections(&mut self, cx: &mut Context<Self>) {
        let repositories: Vec<(Entity<Repository>, SharedString)> =
            pull_request_repositories(self.project.read(cx), cx)
                .into_iter()
                .map(|entry| (entry.repository, entry.label))
                .collect();

        let mut existing: HashMap<RepositoryId, RepoSection> = std::mem::take(&mut self.sections)
            .into_iter()
            .map(|section| (section.id, section))
            .collect();

        let mut added = Vec::new();
        let mut sections = Vec::with_capacity(repositories.len());
        for (repository, display_name) in repositories {
            let id = repository.read(cx).id;
            match existing.remove(&id) {
                Some(mut section) => {
                    section.display_name = display_name;
                    section.repository = repository;
                    sections.push(section);
                }
                None => {
                    added.push(sections.len());
                    sections.push(RepoSection::new(id, display_name, repository));
                }
            }
        }
        self.sections = sections;
        self.collapsed_sections
            .retain(|id| self.sections.iter().any(|section| section.id == *id));
        self.section_heights
            .retain(|id, _| self.sections.iter().any(|section| section.id == *id));

        for index in added {
            self.refresh_section(index, RefreshMode::Interactive, cx);
        }
        self.clamp_selection();
        cx.notify();
    }

    pub(super) fn on_git_store_event(
        &mut self,
        _: Entity<GitStore>,
        event: &GitStoreEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            GitStoreEvent::RepositoryAdded | GitStoreEvent::RepositoryRemoved(_) => {
                self.sync_sections(cx);
            }
            // At launch a repository is present before its remote URLs are
            // scanned, so the first resolve sees no remote and parks in NoHost;
            // retry once the repository updates so the section populates without
            // a manual refresh. Gated on the repository still having no remotes
            // at all, because this event fires on ordinary git activity and
            // re-resolving would read the keychain every time.
            GitStoreEvent::RepositoryUpdated(id, _, _) => {
                if let Some(index) = self.section_index(*id)
                    && self.sections[index].awaiting_remotes
                {
                    self.refresh_section(index, RefreshMode::Interactive, cx);
                }
            }
            _ => {}
        }
    }

    /// Rebuilds the auto-refresh timer from the current settings and
    /// visibility. Dropping the previous task cancels it, which is how the
    /// timer pauses while the panel is hidden.
    pub(super) fn restart_auto_refresh(&mut self, cx: &mut Context<Self>) {
        self._auto_refresh_task = None;
        if !self.active {
            return;
        }
        let settings = PullRequestPanelSettings::get_global(cx);
        if !settings.auto_refresh {
            return;
        }
        let interval = settings.auto_refresh_interval;
        self._auto_refresh_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(interval).await;
                if this
                    .update(cx, |this, cx| this.background_refresh_all(cx))
                    .is_err()
                {
                    return;
                }
            }
        }));
    }

    pub(super) fn refresh_all(&mut self, cx: &mut Context<Self>) {
        for index in 0..self.sections.len() {
            self.refresh_section(index, RefreshMode::Interactive, cx);
        }
    }

    /// Timer-driven reload of every section. Unlike `refresh_all` this leaves
    /// whatever is on screen in place until new results actually arrive.
    pub(super) fn background_refresh_all(&mut self, cx: &mut Context<Self>) {
        for index in 0..self.sections.len() {
            self.refresh_section(index, RefreshMode::Background, cx);
        }
    }

    pub(super) fn refresh_section(
        &mut self,
        index: usize,
        mode: RefreshMode,
        cx: &mut Context<Self>,
    ) {
        let filter = self.filter;
        let reviewing = self.reviewing;
        let sort = self.sort;
        // The registry is installed at startup; contexts without it (headless
        // tests) have no hosts to query, so there is nothing to refresh.
        let Some(registry) = GitHostingProviderRegistry::try_global(cx) else {
            return;
        };
        let http_client = cx.http_client();
        let workspace_id = self.workspace.entity_id();
        let Some(section) = self.sections.get_mut(index) else {
            return;
        };
        let id = section.id;
        let candidates = section.remote_candidates(cx);

        // A background pass only has something to protect when results are
        // already displayed. Any other state (never loaded, previously failed,
        // still loading) has nothing to lose, so it takes the interactive path
        // and gets a normal load, which doubles as automatic recovery from a
        // transient failure.
        let preserve = mode == RefreshMode::Background
            && matches!(section.state, LoadState::Loaded(_))
            && !section.loading_more;
        if mode == RefreshMode::Background && section.loading_more {
            // A "Load more" request is in flight and owns `_load_task`.
            // Starting a refresh here would cancel it and drop the page the
            // user explicitly asked for.
            return;
        }

        section.awaiting_remotes = candidates.is_empty();

        if candidates.is_empty() {
            if preserve {
                return;
            }
            section.loaded_pages = 0;
            section.loading_more = false;
            section.rows.clear();
            section.host_context = None;
            section._load_task = None;
            section.state = LoadState::NoHost {
                reason: "This repository has no origin or upstream remote, so there is no host to query."
                    .into(),
                connect_host: None,
            };
            self.clamp_selection();
            cx.notify();
            return;
        }

        // Re-fetch exactly as many pages as are on screen, so a background
        // refresh of a list the user has paged through does not silently
        // shrink it back to the first page.
        let pages = if preserve {
            section.loaded_pages.max(1)
        } else {
            section.loaded_pages = 0;
            section.loading_more = false;
            section.rows.clear();
            section.background_failure = None;
            section.state = LoadState::Loading;
            1
        };

        section._load_task = Some(cx.spawn(async move |this, cx| {
            let result = load_pull_request_pages(
                candidates,
                registry,
                filter.states(),
                reviewing,
                pages,
                http_client,
                workspace_id,
                cx,
            )
            .await;
            this.update(cx, |this, cx| {
                let Some(index) = this.section_index(id) else {
                    return;
                };
                if let Some(section) = this.sections.get_mut(index) {
                    match result {
                        Ok(LoadOutcome::Loaded {
                            provider,
                            remote,
                            loaded,
                        }) => {
                            section.host_context = Some((provider, remote));
                            section.background_failure = None;
                            section.loaded_pages = pages;
                            section.note_loaded(&loaded);
                            section.state = LoadState::Loaded(loaded);
                        }
                        Ok(LoadOutcome::NoHost {
                            reason,
                            connect_host,
                        }) => {
                            if !preserve {
                                section.host_context = None;
                                section.state = LoadState::NoHost {
                                    reason,
                                    connect_host,
                                };
                            }
                        }
                        Err(error) => {
                            // A background failure is deliberately silent: the
                            // already-displayed list stays exactly as it is
                            // rather than being replaced by an error panel. The
                            // next manual refresh surfaces the real message.
                            if preserve {
                                log::warn!(
                                    "background pull request refresh failed, keeping previous results: {error:#}"
                                );
                                section.background_failure = Some(
                                    match error.downcast_ref::<git::PullRequestAuthError>() {
                                        Some(auth_error) => BackgroundFailure::AuthExpired {
                                            host: auth_error.host.clone(),
                                        },
                                        None => BackgroundFailure::Other(
                                            FailureMessage::from_error(&error),
                                        ),
                                    },
                                );
                                cx.notify();
                                return;
                            }
                            section.host_context = None;
                            section.state = match error.downcast_ref::<git::PullRequestAuthError>()
                            {
                                Some(auth_error) => LoadState::AuthExpired {
                                    host: auth_error.host.clone(),
                                },
                                None => LoadState::Failed(FailureMessage::from_error(&error)),
                            };
                        }
                    }
                    section.rebuild_rows(sort);
                }
                this.clamp_selection();
                this.start_review_enrichment(id, cx);
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Fetches the page after the last one loaded in `index`'s section and
    /// appends it. Only the unauthored partition grows: the "Created by you"
    /// section is a separate, already-complete query.
    pub(super) fn load_more(&mut self, index: usize, cx: &mut Context<Self>) {
        let filter = self.filter;
        let reviewing = self.reviewing;
        let sort = self.sort;
        // The registry is installed at startup; contexts without it (headless
        // tests) have no hosts to query, so there is nothing to refresh.
        let Some(registry) = GitHostingProviderRegistry::try_global(cx) else {
            return;
        };
        let http_client = cx.http_client();
        let workspace_id = self.workspace.entity_id();
        let Some(section) = self.sections.get_mut(index) else {
            return;
        };
        if section.loading_more || !matches!(section.state, LoadState::Loaded(_)) {
            return;
        }
        let id = section.id;
        let next_page = section.loaded_pages + 1;
        let candidates = section.remote_candidates(cx);
        if candidates.is_empty() {
            return;
        }
        section.loading_more = true;
        section._load_task = Some(cx.spawn(async move |this, cx| {
            let result = load_pull_requests(
                candidates,
                registry,
                filter.states(),
                reviewing,
                next_page,
                http_client,
                workspace_id,
                cx,
            )
            .await;
            this.update(cx, |this, cx| {
                let Some(index) = this.section_index(id) else {
                    return;
                };
                let mut failure = None;
                if let Some(section) = this.sections.get_mut(index) {
                    section.loading_more = false;
                    match result {
                        Ok(LoadOutcome::Loaded { loaded, .. }) => {
                            section.loaded_pages = next_page;
                            if let LoadState::Loaded(existing) = &mut section.state {
                                // The authored partition is re-queried whole on
                                // every page, so keep the copy already displayed
                                // and only extend the paged partition. Filter by
                                // number to stay idempotent if the host repeats a
                                // row across page boundaries.
                                let seen: HashSet<u32> = existing
                                    .authored
                                    .iter()
                                    .chain(existing.others.iter())
                                    .map(|summary| summary.number)
                                    .collect();
                                existing.others.extend(
                                    loaded
                                        .others
                                        .into_iter()
                                        .filter(|summary| !seen.contains(&summary.number)),
                                );
                                existing.may_have_more = loaded.may_have_more;
                            }
                            section.rebuild_rows(sort);
                        }
                        Ok(LoadOutcome::NoHost { .. }) => {}
                        Err(error) => failure = Some(error),
                    }
                }
                match failure {
                    // A failed "load more" keeps the rows already on screen;
                    // replacing them with an error would lose the user's place.
                    Some(error) => {
                        this.surface_error("Could not load more pull requests", &error, cx)
                    }
                    None => {
                        this.clamp_selection();
                        this.start_review_enrichment(id, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// After a load, fetch each PR's reviewers in the background so rows can be
    /// tinted and rolled up. Only PRs whose cached entry is missing or stale
    /// (the host reported a newer `updated_at`) are fetched, so an ordinary
    /// refresh of an unchanged list costs no requests at all.
    pub(super) fn start_review_enrichment(&mut self, id: RepositoryId, cx: &mut Context<Self>) {
        let http_client = cx.http_client();
        let workspace_id = self.workspace.entity_id();
        let Some(index) = self.section_index(id) else {
            return;
        };
        let Some(section) = self.sections.get_mut(index) else {
            return;
        };
        let (freshness, numbers) = {
            let LoadState::Loaded(loaded) = &section.state else {
                return;
            };
            let mut freshness: HashMap<u32, SharedString> = HashMap::new();
            for summary in loaded.authored.iter().chain(loaded.others.iter()) {
                freshness.insert(summary.number, summary.updated_at.clone());
            }
            (freshness, loaded.numbers())
        };
        // Drop cache entries for PRs no longer in the list so the map cannot
        // grow without bound as the user pages and refilters.
        section
            .reviewers
            .retain(|number, _| freshness.contains_key(number));

        let stale: Vec<u32> = numbers
            .into_iter()
            .filter(|number| match section.reviewers.get(number) {
                Some((cached_at, _)) => freshness
                    .get(number)
                    .is_some_and(|current| current != cached_at),
                None => true,
            })
            .collect();
        if stale.is_empty() {
            return;
        }

        let Some((provider, remote)) = section.host_context.as_ref() else {
            return;
        };
        let provider = provider.clone();
        let remote = ParsedGitRemote {
            owner: remote.owner.clone(),
            repo: remote.repo.clone(),
        };
        section._enrich_task = Some(cx.spawn(async move |this, cx| {
            let auth = git::git_host_credentials::auth_for_repository(
                cx,
                Some(workspace_id),
                provider.clone(),
                &remote,
                http_client.clone(),
            )
            .await
            .ok()
            .flatten();
            // Process in small chunks so a large list doesn't fire dozens of
            // simultaneous requests at the host.
            for chunk in stale.chunks(5) {
                let results = futures::future::join_all(chunk.iter().map(|&number| {
                    let provider = provider.clone();
                    let remote = ParsedGitRemote {
                        owner: remote.owner.clone(),
                        repo: remote.repo.clone(),
                    };
                    let auth = auth.clone();
                    let http_client = http_client.clone();
                    async move {
                        let reviewers = provider
                            .pull_request_reviewers(&remote, number, auth, http_client)
                            .await
                            .unwrap_or_default();
                        (number, reviewers)
                    }
                }))
                .await;
                let alive = this
                    .update(cx, |this, cx| {
                        let Some(index) = this.section_index(id) else {
                            return;
                        };
                        if let Some(section) = this.sections.get_mut(index) {
                            for (number, reviewers) in results {
                                let updated_at = freshness
                                    .get(&number)
                                    .cloned()
                                    .unwrap_or_else(|| SharedString::from(""));
                                section.reviewers.insert(number, (updated_at, reviewers));
                            }
                            // Reviewer lists are what tell us the viewer has
                            // already ruled on a PR, so the indicator can only
                            // be resolved once they land.
                            section.clear_updated_for_own_verdict();
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }
}
