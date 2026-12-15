use super::*;

fn account(id: &str) -> GitHostAccount {
    GitHostAccount {
        id: id.to_string(),
        username: format!("user-{id}"),
    }
}

#[test]
fn default_account_falls_back_to_first_when_unset_or_stale() {
    let mut host_accounts = HostAccounts {
        accounts: vec![account("a"), account("b")],
        default: Some("b".to_string()),
    };
    assert_eq!(host_accounts.default_account().unwrap().id, "b");
    host_accounts.default = Some("gone".to_string());
    assert_eq!(host_accounts.default_account().unwrap().id, "a");
    host_accounts.default = None;
    assert_eq!(host_accounts.default_account().unwrap().id, "a");
}

#[test]
fn legacy_account_keeps_its_original_keychain_entry() {
    assert_eq!(
        account_credential_url("github.com", LEGACY_ACCOUNT_ID),
        "https://github.com"
    );
    assert_eq!(
        account_credential_url("github.com", "abc"),
        "https://github.com/lathe-git-account/abc"
    );
}

#[gpui::test]
fn workspaces_resolve_their_own_account(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let mut index = AccountIndex::default();
        index.hosts.insert(
            "github.com".to_string(),
            HostAccounts {
                accounts: vec![account("work"), account("personal")],
                default: Some("work".to_string()),
            },
        );
        cx.set_global(GitHostConnections(index));

        let first = EntityId::from(1u64);
        let second = EntityId::from(2u64);
        WorkspaceGitHostAccounts::bind(first, "github.com", Some("personal".into()), cx);

        let active = |workspace, cx: &App| {
            active_account(cx, Some(workspace), "github.com").map(|account| account.id)
        };
        assert_eq!(active(first, cx).as_deref(), Some("personal"));
        assert_eq!(active(second, cx).as_deref(), Some("work"));

        // A pick whose account was removed falls back to the default.
        WorkspaceGitHostAccounts::bind(second, "github.com", Some("deleted".into()), cx);
        assert_eq!(active(second, cx).as_deref(), Some("work"));
        assert!(active_account(cx, Some(first), "gitlab.com").is_none());
    });
}

#[gpui::test]
fn cli_token_variable_matches_what_each_tool_reads(cx: &mut gpui::TestAppContext) {
    let host = |kind, host: &str| GitHost {
        kind,
        host: host.into(),
        display_name: host.into(),
    };
    cx.update(|_| {
        let variable = |git_host: GitHost| cli_token_variable(&git_host);
        assert_eq!(
            variable(host(GitHostAuthKind::GitHub, "github.com")),
            Some("GH_TOKEN")
        );
        assert_eq!(
            variable(host(GitHostAuthKind::GitHub, "acme.ghe.com")),
            Some("GH_TOKEN")
        );
        assert_eq!(
            variable(host(GitHostAuthKind::GitHub, "git.corp.example")),
            Some("GH_ENTERPRISE_TOKEN")
        );
        assert_eq!(
            variable(host(GitHostAuthKind::GitLab, "gitlab.example")),
            Some("GITLAB_TOKEN")
        );
        assert_eq!(
            variable(host(GitHostAuthKind::Bitbucket, "bitbucket.org")),
            None
        );
    });
}

struct FakeProvider {
    kind: GitHostAuthKind,
    host: &'static str,
    /// What each token can do, by `owner/repo`.
    access: HashMap<(&'static str, &'static str), RepositoryAccess>,
}

#[async_trait::async_trait]
impl GitHostingProvider for FakeProvider {
    fn name(&self) -> String {
        self.host.to_string()
    }

    fn base_url(&self) -> url::Url {
        url::Url::parse(&format!("https://{}", self.host)).unwrap()
    }

    fn build_commit_permalink(
        &self,
        _remote: &ParsedGitRemote,
        _params: crate::BuildCommitPermalinkParams,
    ) -> url::Url {
        self.base_url()
    }

    fn build_permalink(
        &self,
        _remote: ParsedGitRemote,
        _params: crate::BuildPermalinkParams,
    ) -> url::Url {
        self.base_url()
    }

    fn supports_avatars(&self) -> bool {
        false
    }

    fn format_line_number(&self, line: u32) -> String {
        line.to_string()
    }

    fn format_line_numbers(&self, start_line: u32, end_line: u32) -> String {
        format!("{start_line}-{end_line}")
    }

    fn parse_remote_url(&self, _url: &str) -> Option<ParsedGitRemote> {
        None
    }

    fn auth_kind(&self) -> Option<GitHostAuthKind> {
        Some(self.kind)
    }

    async fn repository_access(
        &self,
        remote: &ParsedGitRemote,
        auth: Option<GitHostAuth>,
        _http_client: Arc<dyn HttpClient>,
    ) -> Result<Option<RepositoryAccess>> {
        let Some(GitHostAuth::Bearer(token)) = auth else {
            return Ok(Some(RepositoryAccess::None));
        };
        let repository = format!("{}/{}", remote.owner, remote.repo);
        Ok(Some(
            self.access
                .iter()
                .find(|((access_token, access_repository), _)| {
                    *access_token == token && *access_repository == repository
                })
                .map_or(RepositoryAccess::None, |(_, access)| *access),
        ))
    }
}

/// Serves `(username, token)` for each account's keychain url.
struct FakeCredentials(HashMap<String, (String, String)>);

impl CredentialsProvider for FakeCredentials {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _cx: &'a AsyncApp,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        let credential = self
            .0
            .get(url)
            .map(|(username, token)| (username.clone(), token.clone().into_bytes()));
        Box::pin(async move { Ok(credential) })
    }

    fn write_credentials<'a>(
        &'a self,
        _url: &'a str,
        _username: &'a str,
        _password: &'a [u8],
        _cx: &'a AsyncApp,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async { Ok(()) })
    }

    fn delete_credentials<'a>(
        &'a self,
        _url: &'a str,
        _cx: &'a AsyncApp,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

#[gpui::test]
async fn agent_env_uses_each_repositorys_account(cx: &mut gpui::TestAppContext) {
    let github: Arc<dyn GitHostingProvider + Send + Sync> = Arc::new(FakeProvider {
        kind: GitHostAuthKind::GitHub,
        host: "github.com",
        access: HashMap::from_iter([
            (("work-token", "acme/private"), RepositoryAccess::Write),
            (("personal-token", "me/dotfiles"), RepositoryAccess::Write),
        ]),
    });
    let enterprise: Arc<dyn GitHostingProvider + Send + Sync> = Arc::new(FakeProvider {
        kind: GitHostAuthKind::GitHub,
        host: "git.corp.example",
        access: HashMap::default(),
    });
    let bitbucket: Arc<dyn GitHostingProvider + Send + Sync> = Arc::new(FakeProvider {
        kind: GitHostAuthKind::Bitbucket,
        host: "bitbucket.org",
        access: HashMap::default(),
    });

    cx.update(|cx| {
        let registry = GitHostingProviderRegistry::new();
        for provider in [&github, &enterprise, &bitbucket] {
            registry.register_hosting_provider(provider.clone());
        }
        GitHostingProviderRegistry::set_global(Arc::new(registry), cx);

        let credential = |host: &str, id: &str, token: &str| {
            (
                account_credential_url(host, id),
                (format!("user-{id}"), token.to_string()),
            )
        };
        cx.set_global(GlobalGitHostCredentials(Arc::new(FakeCredentials(
            HashMap::from_iter([
                credential("github.com", "work", "work-token"),
                credential("github.com", "personal", "personal-token"),
                credential("git.corp.example", "corp", "corp-token"),
                credential("bitbucket.org", "bb", "bb-secret"),
            ]),
        ))));

        let mut index = AccountIndex::default();
        index.hosts.insert(
            "github.com".to_string(),
            HostAccounts {
                accounts: vec![account("work"), account("personal")],
                default: Some("personal".to_string()),
            },
        );
        for (host, id) in [("git.corp.example", "corp"), ("bitbucket.org", "bb")] {
            index.hosts.insert(
                host.to_string(),
                HostAccounts {
                    accounts: vec![account(id)],
                    default: Some(id.to_string()),
                },
            );
        }
        cx.set_global(GitHostConnections(index));
    });

    let remote = |owner: &str, repo: &str| ParsedGitRemote {
        owner: owner.into(),
        repo: repo.into(),
    };
    let repositories = vec![
        // The active repository: only the work account can see it, so it
        // decides GH_TOKEN even though personal is the host default.
        (github.clone(), remote("acme", "private")),
        (github.clone(), remote("me", "dotfiles")),
        (enterprise.clone(), remote("platform", "service")),
        (bitbucket.clone(), remote("team", "app")),
    ];
    let env = cx
        .update(|cx| {
            cx.spawn(async move |cx| {
                cli_env_for_repositories(
                    cx,
                    None,
                    repositories,
                    Arc::new(http_client::BlockedHttpClient::new()),
                )
                .await
            })
        })
        .await;

    assert_eq!(
        env,
        HashMap::from_iter([
            ("GH_TOKEN".to_string(), "work-token".to_string()),
            ("GH_ENTERPRISE_TOKEN".to_string(), "corp-token".to_string()),
        ])
    );
}

#[test]
fn repository_uses_the_most_capable_account() {
    let host_accounts = HostAccounts {
        accounts: vec![account("work"), account("personal"), account("other")],
        default: Some("personal".to_string()),
    };
    let access = |pairs: &[(&str, RepositoryAccess)]| -> HashMap<String, RepositoryAccess> {
        pairs
            .iter()
            .map(|(id, access)| (id.to_string(), *access))
            .collect()
    };
    let pick = |access: &HashMap<String, RepositoryAccess>, workspace_pick: Option<&str>| {
        host_accounts
            .most_capable_account(access, workspace_pick)
            .map(|account| account.id.clone())
    };

    // A private org repository only the work account can see wins over
    // both the host default and the workspace's own pick.
    let org_repository = access(&[
        ("work", RepositoryAccess::Write),
        ("personal", RepositoryAccess::None),
        ("other", RepositoryAccess::None),
    ]);
    assert_eq!(pick(&org_repository, None).as_deref(), Some("work"));
    assert_eq!(
        pick(&org_repository, Some("personal")).as_deref(),
        Some("work")
    );

    // Pushing beats only reading.
    let fork = access(&[
        ("work", RepositoryAccess::Read),
        ("personal", RepositoryAccess::Write),
    ]);
    assert_eq!(pick(&fork, Some("work")).as_deref(), Some("personal"));

    // Equal access defers to the workspace pick, then the host default.
    let public = access(&[
        ("work", RepositoryAccess::Read),
        ("personal", RepositoryAccess::Read),
        ("other", RepositoryAccess::Read),
    ]);
    assert_eq!(pick(&public, Some("other")).as_deref(), Some("other"));
    assert_eq!(pick(&public, None).as_deref(), Some("personal"));

    // Nothing usable, or nothing known, leaves the choice to the workspace.
    let unreachable = access(&[("work", RepositoryAccess::None)]);
    assert_eq!(pick(&unreachable, None), None);
    assert_eq!(pick(&HashMap::default(), None), None);
}
