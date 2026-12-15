use super::*;

fn entry(id: &str, version: &str, provides: &[ExtensionProvides]) -> StaticIndexEntry {
    StaticIndexEntry {
        id: id.into(),
        name: format!("{id} name"),
        version: version.into(),
        description: Some(format!("does {id} things")),
        authors: vec![],
        repository: format!("https://example.com/{id}"),
        schema_version: Some(1),
        wasm_api_version: None,
        lathe_api_version: None,
        requires: vec![],
        lathe_capabilities: vec![],
        provides: provides.iter().copied().collect(),
        download_url: format!("https://example.com/{id}-{version}.tar.gz"),
        sha256: "00".into(),
        published_at: DateTime::<Utc>::default(),
    }
}

#[test]
fn test_later_index_wins_on_collision() {
    let entries = collect_registry_entries([
        (
            Arc::from("https://a.example/index.json"),
            StaticIndex {
                schema: 1,
                extensions: vec![entry("shared", "1.0.0", &[]), entry("only-a", "1.0.0", &[])],
            },
        ),
        (
            Arc::from("https://b.example/index.json"),
            StaticIndex {
                schema: 1,
                extensions: vec![entry("shared", "2.0.0", &[])],
            },
        ),
    ]);

    let shared = &entries["shared"];
    assert_eq!(shared.index_url.as_ref(), "https://b.example/index.json");
    assert_eq!(shared.entry.version.as_ref(), "2.0.0");
    assert_eq!(
        entries["only-a"].index_url.as_ref(),
        "https://a.example/index.json"
    );
}

#[test]
fn test_registry_replaces_zed_extension() {
    let zed = vec![
        entry("shared", "1.0.0", &[]).to_metadata(),
        entry("zed-only", "1.0.0", &[]).to_metadata(),
    ];
    let registry = vec![entry("shared", "9.0.0", &[]).to_metadata()];

    let merged = merge_extension_lists(zed, registry);
    let versions = merged
        .iter()
        .map(|extension| (extension.id.as_ref(), extension.manifest.version.as_ref()))
        .collect::<Vec<_>>();
    assert_eq!(versions, vec![("shared", "9.0.0"), ("zed-only", "1.0.0")]);
}

#[test]
fn test_entry_matching() {
    let themes = entry("nice-theme", "1.0.0", &[ExtensionProvides::Themes]);

    assert!(themes.matches(None, None));
    assert!(themes.matches(Some("NICE"), None));
    assert!(themes.matches(Some("things"), None));
    assert!(!themes.matches(Some("rust"), None));
    assert!(themes.matches(Some("id:nice-theme"), None));
    assert!(!themes.matches(Some("id:nice"), None));

    let themes_filter = BTreeSet::from_iter([ExtensionProvides::Themes]);
    let languages_filter = BTreeSet::from_iter([ExtensionProvides::Languages]);
    assert!(themes.matches(None, Some(&themes_filter)));
    assert!(!themes.matches(None, Some(&languages_filter)));
}

#[test]
fn test_verify_sha256() {
    let expected = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    assert!(verify_sha256(b"hello", expected).is_ok());
    assert!(verify_sha256(b"hello", &expected.to_uppercase()).is_ok());
    assert!(verify_sha256(b"hellO", expected).is_err());
}

#[test]
fn test_static_index_parses_minimal_entry_with_publisher_fields() {
    let index: StaticIndex = serde_json::from_str(
        r#"{
                "schema": 1,
                "generated_at": "2026-11-05T00:00:00Z",
                "extensions": [{
                    "source_commit": "26322c69362fae37951b921379a16c557a2216dc",
                    "id": "insert-date",
                    "name": "Insert Date",
                    "version": "0.1.0",
                    "repository": "https://github.com/example/insert-date",
                    "download_url": "https://example.com/insert-date-0.1.0.tar.gz",
                    "sha256": "abc",
                    "published_at": "2026-11-05T00:00:00Z"
                }]
            }"#,
    )
    .expect("minimal index should parse");
    assert_eq!(index.extensions.len(), 1);
    assert!(index.extensions[0].provides.is_empty());
}

#[gpui::test]
async fn test_static_index_cache(cx: &mut gpui::TestAppContext) {
    use http_client::{FakeHttpClient, Response};
    use parking_lot::Mutex;

    const URL: &str = "https://registry.example/index.json";

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Server {
        Serve,
        Offline,
    }

    let server = Arc::new(Mutex::new(Server::Serve));
    let seen_if_none_match = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let http_client = FakeHttpClient::create({
        let server = server.clone();
        let seen_if_none_match = seen_if_none_match.clone();
        move |request| {
            let server = *server.lock();
            let if_none_match = request
                .headers()
                .get(http_client::http::header::IF_NONE_MATCH)
                .and_then(|value| value.to_str().ok())
                .map(ToOwned::to_owned);
            seen_if_none_match.lock().push(if_none_match.clone());
            async move {
                if server == Server::Offline {
                    anyhow::bail!("connection refused");
                }
                if if_none_match.as_deref() == Some("\"v1\"") {
                    return Ok(Response::builder().status(304).body(AsyncBody::empty())?);
                }
                let body = serde_json::to_string(&StaticIndex {
                    schema: STATIC_INDEX_SCHEMA,
                    extensions: vec![entry("cached", "1.0.0", &[])],
                })?;
                Ok(Response::builder()
                    .header("etag", "\"v1\"")
                    .body(body.into())?)
            }
        }
    });

    let fs = fs::FakeFs::new(cx.executor());
    let cache_dir = Path::new("/extensions/registry-cache");

    let fetch = || fetch_static_index(http_client.as_ref(), fs.as_ref(), cache_dir, URL, None);

    let index = fetch().await.expect("first fetch downloads the index");
    assert_eq!(index.extensions[0].id.as_ref(), "cached");

    let index = fetch().await.expect("second fetch revalidates");
    assert_eq!(index.extensions[0].id.as_ref(), "cached");

    *server.lock() = Server::Offline;
    let index = fetch()
        .await
        .expect("offline fetch falls back to the cache");
    assert_eq!(index.extensions[0].id.as_ref(), "cached");

    assert_eq!(
        *seen_if_none_match.lock(),
        vec![None, Some("\"v1\"".to_string()), Some("\"v1\"".to_string())]
    );

    let other_url_fails = fetch_static_index(
        http_client.as_ref(),
        fs.as_ref(),
        cache_dir,
        "https://other.example/index.json",
        None,
    )
    .await;
    assert!(other_url_fails.is_err(), "no cache exists for another URL");
}

#[gpui::test]
async fn test_install_hash_only_sent_to_lathe_proxy(cx: &mut gpui::TestAppContext) {
    use http_client::{FakeHttpClient, Response};
    use parking_lot::Mutex;

    let seen = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
    let http_client = FakeHttpClient::create({
        let seen = seen.clone();
        move |request| {
            seen.lock().push((
                request.uri().to_string(),
                request
                    .headers()
                    .get("x-lathe-install")
                    .and_then(|value| value.to_str().ok())
                    .map(ToOwned::to_owned),
            ));
            async move {
                let body = serde_json::to_string(&StaticIndex {
                    schema: STATIC_INDEX_SCHEMA,
                    extensions: Vec::new(),
                })?;
                Ok(Response::builder().body(body.into())?)
            }
        }
    });
    let fs = fs::FakeFs::new(cx.executor());
    let cache_dir = Path::new("/extensions/registry-cache");
    let hash = install_hash("test-install");

    for url in [
        "https://updates.lathe-ide.com/extensions/index.json",
        "https://paterschris.github.io/lathe-extensions/index.json",
    ] {
        fetch_static_index(
            http_client.as_ref(),
            fs.as_ref(),
            cache_dir,
            url,
            Some(&hash),
        )
        .await
        .expect("fetch succeeds");
    }

    assert_eq!(
        *seen.lock(),
        vec![
            (
                "https://updates.lathe-ide.com/extensions/index.json".to_string(),
                Some(hash.clone())
            ),
            (
                "https://paterschris.github.io/lathe-extensions/index.json".to_string(),
                None
            ),
        ]
    );
    assert_eq!(
        hash,
        format!("{:x}", Sha256::digest(b"lathe-update-ping-v1test-install")),
        "matches the hash update checks send"
    );
}

#[test]
fn test_origins_treat_zed_api_as_default() {
    let mut origins = InstallOrigins::default();
    origins.set(
        "a".into(),
        InstallOrigin::Registry {
            index_url: "https://a.example/index.json".into(),
        },
        vec!["lathe".into()],
    );
    assert_eq!(origins.extensions.len(), 1);
    assert_eq!(origins.requires("a"), &[Arc::<str>::from("lathe")]);

    let round_tripped: InstallOrigins =
        serde_json::from_str(&serde_json::to_string(&origins).unwrap()).unwrap();
    assert_eq!(round_tripped, origins);

    origins.set("a".into(), InstallOrigin::ZedApi, vec![]);
    assert!(origins.extensions.is_empty());
    assert_eq!(origins.get("missing"), InstallOrigin::ZedApi);
    assert!(origins.requires("missing").is_empty());
}

#[test]
fn test_validate_git_url() {
    for valid in [
        "https://github.com/example/ext",
        "https://github.com/example/ext.git",
        "ssh://git@github.com/example/ext.git",
        "git@github.com:example/ext.git",
    ] {
        assert!(
            validate_git_url(valid).is_ok(),
            "{valid} should be accepted"
        );
    }
    for invalid in [
        "/Users/me/ext",
        "./ext",
        "file:///Users/me/ext",
        "http://insecure.example/ext",
        "--upload-pack=touch /tmp/x",
        "ext.git",
        "https://github.com/a b",
        "git@:path",
    ] {
        assert!(
            validate_git_url(invalid).is_err(),
            "{invalid} should be rejected"
        );
    }
}

#[test]
fn test_git_checkout_dir_name() {
    let https = git_checkout_dir_name("https://github.com/example/my-ext.git");
    assert!(https.starts_with("my-ext-"), "{https}");
    let scp = git_checkout_dir_name("git@github.com:example/my-ext.git");
    assert!(scp.starts_with("my-ext-"), "{scp}");
    assert_ne!(https, scp, "different URLs get different checkouts");
    assert_eq!(
        git_checkout_dir_name("https://github.com/example/my-ext.git"),
        https,
        "the name is stable"
    );
    assert!(!git_checkout_dir_name("https://x.example/../..").contains(".."));
}

#[test]
fn test_unsupported_requirements_are_skipped() {
    let mut lathe_only = entry("lathe-only", "1.0.0", &[]);
    lathe_only.requires = vec!["lathe".into()];
    let mut future = entry("future", "1.0.0", &[]);
    future.requires = vec!["lathe".into(), "lathe-api-9".into()];
    let mut future_capability = entry("future-capability", "1.0.0", &[]);
    future_capability.lathe_capabilities = vec!["buffer:delete".into()];

    let entries = collect_registry_entries([(
        Arc::from("https://a.example/index.json"),
        StaticIndex {
            schema: 1,
            extensions: vec![
                lathe_only,
                future,
                future_capability,
                entry("plain", "1.0.0", &[]),
            ],
        },
    )]);

    assert!(entries["lathe-only"].entry.is_lathe_only());
    assert!(!entries["plain"].entry.is_lathe_only());
    assert!(!entries.contains_key("future"));
    assert!(!entries.contains_key("future-capability"));
    assert_eq!(
        unsupported_requirements(&["lathe".into(), "x".into()]),
        vec![Arc::<str>::from("x")]
    );
}
