use crate::{
    Event, ExtensionIndex, ExtensionIndexEntry, ExtensionIndexLanguageEntry,
    ExtensionIndexThemeEntry, ExtensionManifest, ExtensionStore, GrammarManifestEntry,
    MAX_REMOTE_SYNC_ATTEMPTS, MAX_REMOTE_SYNC_RETRY_DELAY, RELOAD_DEBOUNCE_DURATION,
    REMOTE_SYNC_TIMEOUT, SchemaVersion,
    headless_host::{
        ExtensionVersion, HeadlessExtensionStore, LoadedExtension, STALE_UPLOAD_TTL,
        hash_directory_contents, remove_stale_uploads,
    },
    load_plugin_queries, remote_sync_retry_delay,
};
use async_compression::futures::bufread::GzipEncoder;
use async_trait::async_trait;
use client::{AnyProtoClient, TypedEnvelope, proto};
use collections::{BTreeMap, HashMap, HashSet};
use extension::{
    BuildTaskTemplate, CodeLabel, Command, Completion, ContextServerConfiguration,
    DebugAdapterBinary, DebugRequest, DebugScenario, DebugTaskDefinition, Extension,
    ExtensionHostProxy, ExtensionLanguageServerProxy as _, KeyValueStoreDelegate, LibManifestEntry,
    ProjectDelegate, SlashCommand, SlashCommandArgumentCompletion, SlashCommandOutput,
    StartDebuggingRequestArgumentsRequest, Symbol, WorktreeDelegate,
};
use fs::{FakeFs, Fs, RealFs, RemoveOptions};
use futures::{AsyncReadExt, FutureExt, StreamExt, io::BufReader};
use gpui::{
    AppContext as _, BackgroundExecutor, BorrowAppContext as _, Entity, EntityId, TaskExt,
    TestAppContext,
};
use http_client::{FakeHttpClient, Response};
use language::{
    BinaryStatus, FakeLspAdapter, Language, LanguageConfig, LanguageMatcher, LanguageName,
    LanguageRegistry, QueryFiles,
};
use language_extension::LspAccess;
use lsp::LanguageServerName;
use parking_lot::Mutex;
use project::{DEFAULT_COMPLETION_CONTEXT, Project};
use release_channel::AppVersion;
use remote::{ConnectionState, RemoteClient, RemoteClientEvent, RemoteConnectionOptions};
use reqwest_client::ReqwestClient;
use serde_json::json;
use settings::SettingsStore;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};
use task::{SpawnInTerminal, ZedDebugConfig};
use theme::ThemeRegistry;
use util::{rel_path::rel_path_buf, test::TempTree};

fn managed_resources(cx: &mut gpui::App) -> Entity<managed_resources::ManagedResourceStore> {
    cx.new(|_| {
        managed_resources::ManagedResourceStore::new(Default::default(), |_, _| {
            gpui::Task::ready(managed_resources::ResourcePermission::Allowed)
        })
    })
}

#[cfg(test)]
#[ctor::ctor(unsafe)]
fn init_logger() {
    zlog::init_test();
}

#[gpui::test]
async fn test_load_plugin_queries(executor: BackgroundExecutor) {
    let fs = FakeFs::new(executor);
    fs.insert_tree(
        "/queries",
        json!({
            "highlights.scm": "highlight query",
            "outline.scm": "outline query",
            "highlights_extra.scm": "ignored query",
            "locals.scm": "unrelated query",
        }),
    )
    .await;

    let queries = load_plugin_queries(
        fs.clone(),
        Path::new("/queries"),
        Some(QueryFiles::HIGHLIGHTS),
    )
    .await;
    assert_eq!(queries.highlights.as_deref(), Some("highlight query"));
    assert!(queries.outline.is_none());
    assert!(queries.brackets.is_none());

    let queries = load_plugin_queries(fs, Path::new("/queries"), None).await;
    assert_eq!(queries.highlights.as_deref(), Some("highlight query"));
    assert_eq!(queries.outline.as_deref(), Some("outline query"));
    assert!(queries.brackets.is_none());
}

fn remote_sync_entry(id: &str, manifest_body: &str) -> ExtensionIndexEntry {
    let manifest = format!(
        r#"
        id = "{id}"
        name = "{id}"
        version = "1.0.0"
        schema_version = 0

        {manifest_body}
        "#
    );

    ExtensionIndexEntry {
        manifest: Arc::new(toml::from_str(&manifest).unwrap()),
        dev: false,
        disabled: false,
    }
}

fn remote_sync_language_entry(extension: &str, path: &str) -> ExtensionIndexLanguageEntry {
    ExtensionIndexLanguageEntry {
        extension: extension.into(),
        path: path.into(),
        matcher: LanguageMatcher::default().into(),
        hidden: false,
        grammar: None,
        query_files: None,
    }
}

fn remote_sync_extension_ids(index: &ExtensionIndex) -> Vec<String> {
    let mut extensions = index
        .extensions_to_sync_to_remote()
        .into_entries()
        .map(|(id, _)| id.to_string())
        .collect::<Vec<_>>();

    extensions.sort();

    extensions
}

#[test]
fn remote_sync_includes_language_dependencies() {
    let index = ExtensionIndex {
        extensions: [
            (
                "bar-language".into(),
                remote_sync_entry("bar-language", r#"languages = ["languages/bar"]"#),
            ),
            (
                "foo-lsp".into(),
                remote_sync_entry(
                    "foo-lsp",
                    r#"
                    [language_servers.foo]
                    language = "Foo"
                    "#,
                ),
            ),
            (
                "foo-language".into(),
                remote_sync_entry("foo-language", r#"languages = ["languages/foo"]"#),
            ),
        ]
        .into_iter()
        .collect(),
        languages: [
            (
                "Bar".into(),
                remote_sync_language_entry("bar-language", "languages/bar"),
            ),
            (
                "Foo".into(),
                remote_sync_language_entry("foo-language", "languages/foo"),
            ),
        ]
        .into_iter()
        .collect(),
        themes: BTreeMap::default(),
        icon_themes: BTreeMap::default(),
    };

    assert_eq!(
        remote_sync_extension_ids(&index),
        ["foo-language", "foo-lsp"]
    );
}

#[test]
fn remote_sync_keeps_shared_language_dependency_once() {
    let index = ExtensionIndex {
        extensions: [
            (
                "aaa-lsp".into(),
                remote_sync_entry(
                    "aaa-lsp",
                    r#"
                    [language_servers.aaa]
                    language = "Foo"
                    "#,
                ),
            ),
            (
                "bbb-lsp".into(),
                remote_sync_entry(
                    "bbb-lsp",
                    r#"
                    [language_servers.bbb]
                    language = "Foo"
                    "#,
                ),
            ),
            (
                "zzz-language".into(),
                remote_sync_entry("zzz-language", r#"languages = ["languages/foo"]"#),
            ),
        ]
        .into_iter()
        .collect(),
        languages: [(
            "Foo".into(),
            remote_sync_language_entry("zzz-language", "languages/foo"),
        )]
        .into_iter()
        .collect(),
        themes: BTreeMap::default(),
        icon_themes: BTreeMap::default(),
    };

    assert_eq!(
        remote_sync_extension_ids(&index),
        ["aaa-lsp", "bbb-lsp", "zzz-language"]
    );
}

#[test]
fn remote_sync_keeps_remote_loadable_extensions_without_language_dependency() {
    let index = ExtensionIndex {
        extensions: [(
            "foo".into(),
            remote_sync_entry(
                "foo",
                r#"
                [language_servers.foo]
                language = "Foo"
                "#,
            ),
        )]
        .into_iter()
        .collect(),
        languages: BTreeMap::default(),
        themes: BTreeMap::default(),
        icon_themes: BTreeMap::default(),
    };

    assert_eq!(remote_sync_extension_ids(&index), ["foo"]);
}

#[test]
fn remote_sync_keeps_debug_adapters() {
    let index = ExtensionIndex {
        extensions: [(
            "foo".into(),
            remote_sync_entry(
                "foo",
                r#"
                [debug_adapters.foo]
                "#,
            ),
        )]
        .into_iter()
        .collect(),
        languages: BTreeMap::default(),
        themes: BTreeMap::default(),
        icon_themes: BTreeMap::default(),
    };

    assert_eq!(remote_sync_extension_ids(&index), ["foo"]);
}

#[gpui::test]
async fn test_extension_store(cx: &mut TestAppContext) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    let http_client = FakeHttpClient::with_200_response();

    fs.insert_tree(
        "/the-extension-dir",
        json!({
            "installed": {
                "zed-monokai": {
                    "extension.json": r#"{
                        "id": "zed-monokai",
                        "name": "Zed Monokai",
                        "version": "2.0.0",
                        "themes": {
                            "Monokai Dark": "themes/monokai.json",
                            "Monokai Light": "themes/monokai.json",
                            "Monokai Pro Dark": "themes/monokai-pro.json",
                            "Monokai Pro Light": "themes/monokai-pro.json"
                        }
                    }"#,
                    "themes": {
                        "monokai.json": r#"{
                            "name": "Monokai",
                            "author": "Someone",
                            "themes": [
                                {
                                    "name": "Monokai Dark",
                                    "appearance": "dark",
                                    "style": {}
                                },
                                {
                                    "name": "Monokai Light",
                                    "appearance": "light",
                                    "style": {}
                                }
                            ]
                        }"#,
                        "monokai-pro.json": r#"{
                            "name": "Monokai Pro",
                            "author": "Someone",
                            "themes": [
                                {
                                    "name": "Monokai Pro Dark",
                                    "appearance": "dark",
                                    "style": {}
                                },
                                {
                                    "name": "Monokai Pro Light",
                                    "appearance": "light",
                                    "style": {}
                                }
                            ]
                        }"#,
                    }
                },
                "zed-ruby": {
                    "extension.json": r#"{
                        "id": "zed-ruby",
                        "name": "Zed Ruby",
                        "version": "1.0.0",
                        "grammars": {
                            "ruby": "grammars/ruby.wasm",
                            "embedded_template": "grammars/embedded_template.wasm"
                        },
                        "languages": {
                            "ruby": "languages/ruby",
                            "erb": "languages/erb"
                        }
                    }"#,
                    "grammars": {
                        "ruby.wasm": "",
                        "embedded_template.wasm": "",
                    },
                    "languages": {
                        "ruby": {
                            "config.toml": r#"
                                name = "Ruby"
                                grammar = "ruby"
                                path_suffixes = ["rb"]
                            "#,
                            "highlights.scm": "",
                            "outline.scm": "",
                        },
                        "erb": {
                            "config.toml": r#"
                                name = "ERB"
                                grammar = "embedded_template"
                                path_suffixes = ["erb"]
                            "#,
                            "highlights.scm": "",
                        }
                    },
                }
            }
        }),
    )
    .await;

    let mut expected_index = ExtensionIndex {
        extensions: [
            (
                "zed-ruby".into(),
                ExtensionIndexEntry {
                    manifest: Arc::new(ExtensionManifest {
                        id: "zed-ruby".into(),
                        name: "Zed Ruby".into(),
                        version: "1.0.0".into(),
                        schema_version: SchemaVersion::ZERO,
                        description: None,
                        authors: Vec::new(),
                        repository: None,
                        themes: Default::default(),
                        icon_themes: Vec::new(),
                        lib: Default::default(),
                        languages: vec![
                            rel_path_buf("languages/erb"),
                            rel_path_buf("languages/ruby"),
                        ],
                        grammars: [
                            ("embedded_template".into(), GrammarManifestEntry::default()),
                            ("ruby".into(), GrammarManifestEntry::default()),
                        ]
                        .into_iter()
                        .collect(),
                        language_servers: BTreeMap::default(),
                        context_servers: BTreeMap::default(),
                        slash_commands: BTreeMap::default(),
                        snippets: None,
                        capabilities: Vec::new(),
                        debug_adapters: Default::default(),
                        debug_locators: Default::default(),
                        language_model_providers: BTreeMap::default(),
                    }),
                    dev: false,
                    disabled: false,
                },
            ),
            (
                "zed-monokai".into(),
                ExtensionIndexEntry {
                    manifest: Arc::new(ExtensionManifest {
                        id: "zed-monokai".into(),
                        name: "Zed Monokai".into(),
                        version: "2.0.0".into(),
                        schema_version: SchemaVersion::ZERO,
                        description: None,
                        authors: vec![],
                        repository: None,
                        themes: vec![
                            rel_path_buf("themes/monokai-pro.json"),
                            rel_path_buf("themes/monokai.json"),
                        ],
                        icon_themes: Vec::new(),
                        lib: Default::default(),
                        languages: Default::default(),
                        grammars: BTreeMap::default(),
                        language_servers: BTreeMap::default(),
                        context_servers: BTreeMap::default(),
                        slash_commands: BTreeMap::default(),
                        snippets: None,
                        capabilities: Vec::new(),
                        debug_adapters: Default::default(),
                        debug_locators: Default::default(),
                        language_model_providers: BTreeMap::default(),
                    }),
                    dev: false,
                    disabled: false,
                },
            ),
        ]
        .into_iter()
        .collect(),
        languages: [
            (
                "ERB".into(),
                ExtensionIndexLanguageEntry {
                    extension: "zed-ruby".into(),
                    path: "languages/erb".into(),
                    grammar: Some("embedded_template".into()),
                    hidden: false,
                    matcher: (LanguageMatcher {
                        path_suffixes: vec!["erb".into()],
                        first_line_pattern: None,
                        ..LanguageMatcher::default()
                    })
                    .into(),
                    query_files: Some(QueryFiles::HIGHLIGHTS),
                },
            ),
            (
                "Ruby".into(),
                ExtensionIndexLanguageEntry {
                    extension: "zed-ruby".into(),
                    path: "languages/ruby".into(),
                    grammar: Some("ruby".into()),
                    hidden: false,
                    matcher: (LanguageMatcher {
                        path_suffixes: vec!["rb".into()],
                        first_line_pattern: None,
                        ..LanguageMatcher::default()
                    })
                    .into(),
                    query_files: Some(QueryFiles::HIGHLIGHTS | QueryFiles::OUTLINE),
                },
            ),
        ]
        .into_iter()
        .collect(),
        themes: [
            (
                "Monokai Dark".into(),
                ExtensionIndexThemeEntry {
                    extension: "zed-monokai".into(),
                    path: "themes/monokai.json".into(),
                },
            ),
            (
                "Monokai Light".into(),
                ExtensionIndexThemeEntry {
                    extension: "zed-monokai".into(),
                    path: "themes/monokai.json".into(),
                },
            ),
            (
                "Monokai Pro Dark".into(),
                ExtensionIndexThemeEntry {
                    extension: "zed-monokai".into(),
                    path: "themes/monokai-pro.json".into(),
                },
            ),
            (
                "Monokai Pro Light".into(),
                ExtensionIndexThemeEntry {
                    extension: "zed-monokai".into(),
                    path: "themes/monokai-pro.json".into(),
                },
            ),
        ]
        .into_iter()
        .collect(),
        icon_themes: BTreeMap::default(),
    };

    let proxy = Arc::new(ExtensionHostProxy::new());
    let theme_registry = Arc::new(ThemeRegistry::new(Box::new(())));
    theme_extension::init(proxy.clone(), theme_registry.clone(), cx.executor());
    let language_registry = Arc::new(LanguageRegistry::test(cx.executor()));
    language_extension::init(LspAccess::Noop, proxy.clone(), language_registry.clone());

    let store = cx.new(|cx| {
        ExtensionStore::new(
            PathBuf::from("/the-extension-dir"),
            None,
            proxy.clone(),
            fs.clone(),
            http_client.clone(),
            http_client.clone(),
            None,
            managed_resources(cx),
            cx,
        )
    });

    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    store.read_with(cx, |store, _| {
        let index = &store.extension_index;
        assert_eq!(index.extensions, expected_index.extensions);

        for ((actual_key, actual_language), (expected_key, expected_language)) in
            index.languages.iter().zip(expected_index.languages.iter())
        {
            assert_eq!(actual_key, expected_key);
            assert_eq!(actual_language.grammar, expected_language.grammar);
            assert_eq!(actual_language.matcher, expected_language.matcher);
            assert_eq!(actual_language.hidden, expected_language.hidden);
        }
        assert_eq!(index.themes, expected_index.themes);

        assert_eq!(
            language_registry.language_names(),
            [
                LanguageName::new_static("ERB"),
                LanguageName::new_static("Plain Text"),
                LanguageName::new_static("Ruby"),
            ]
        );
        assert_eq!(
            theme_registry.list_names(),
            [
                "Monokai Dark",
                "Monokai Light",
                "Monokai Pro Dark",
                "Monokai Pro Light",
                "One Dark",
            ]
        );
    });

    fs.insert_tree(
        "/the-extension-dir/installed/zed-gruvbox",
        json!({
            "extension.json": r#"{
                "id": "zed-gruvbox",
                "name": "Zed Gruvbox",
                "version": "1.0.0",
                "themes": {
                    "Gruvbox": "themes/gruvbox.json"
                }
            }"#,
            "themes": {
                "gruvbox.json": r#"{
                    "name": "Gruvbox",
                    "author": "Someone Else",
                    "themes": [
                        {
                            "name": "Gruvbox",
                            "appearance": "dark",
                            "style": {}
                        }
                    ]
                }"#,
            }
        }),
    )
    .await;

    expected_index.extensions.insert(
        "zed-gruvbox".into(),
        ExtensionIndexEntry {
            manifest: Arc::new(ExtensionManifest {
                id: "zed-gruvbox".into(),
                name: "Zed Gruvbox".into(),
                version: "1.0.0".into(),
                schema_version: SchemaVersion::ZERO,
                description: None,
                authors: vec![],
                repository: None,
                themes: vec![rel_path_buf("themes/gruvbox.json")],
                icon_themes: Vec::new(),
                lib: Default::default(),
                languages: Default::default(),
                grammars: BTreeMap::default(),
                language_servers: BTreeMap::default(),
                context_servers: BTreeMap::default(),
                slash_commands: BTreeMap::default(),
                snippets: None,
                capabilities: Vec::new(),
                debug_adapters: Default::default(),
                debug_locators: Default::default(),
                language_model_providers: BTreeMap::default(),
            }),
            dev: false,
            disabled: false,
        },
    );
    expected_index.themes.insert(
        "Gruvbox".into(),
        ExtensionIndexThemeEntry {
            extension: "zed-gruvbox".into(),
            path: "themes/gruvbox.json".into(),
        },
    );

    let _ = store.update(cx, |store, cx| store.reload(None, cx));

    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    store.read_with(cx, |store, _| {
        let index = &store.extension_index;

        for ((actual_key, actual_language), (expected_key, expected_language)) in
            index.languages.iter().zip(expected_index.languages.iter())
        {
            assert_eq!(actual_key, expected_key);
            assert_eq!(actual_language.grammar, expected_language.grammar);
            assert_eq!(actual_language.matcher, expected_language.matcher);
            assert_eq!(actual_language.hidden, expected_language.hidden);
        }

        assert_eq!(index.extensions, expected_index.extensions);
        assert_eq!(index.themes, expected_index.themes);

        assert_eq!(
            theme_registry.list_names(),
            [
                "Gruvbox",
                "Monokai Dark",
                "Monokai Light",
                "Monokai Pro Dark",
                "Monokai Pro Light",
                "One Dark",
            ]
        );
    });

    let prev_fs_metadata_call_count = fs.metadata_call_count();
    let prev_fs_read_dir_call_count = fs.read_dir_call_count();

    // Create new extension store, as if Zed were restarting.
    drop(store);
    let store = cx.new(|cx| {
        ExtensionStore::new(
            PathBuf::from("/the-extension-dir"),
            None,
            proxy,
            fs.clone(),
            http_client.clone(),
            http_client.clone(),
            None,
            managed_resources(cx),
            cx,
        )
    });

    cx.executor().run_until_parked();
    store.read_with(cx, |store, _| {
        assert_eq!(store.extension_index.extensions, expected_index.extensions);
        assert_eq!(store.extension_index.themes, expected_index.themes);
        assert_eq!(
            store.extension_index.icon_themes,
            expected_index.icon_themes
        );

        for ((actual_key, actual_language), (expected_key, expected_language)) in store
            .extension_index
            .languages
            .iter()
            .zip(expected_index.languages.iter())
        {
            assert_eq!(actual_key, expected_key);
            assert_eq!(actual_language.grammar, expected_language.grammar);
            assert_eq!(actual_language.matcher, expected_language.matcher);
            assert_eq!(actual_language.hidden, expected_language.hidden);
        }

        assert_eq!(
            language_registry.language_names(),
            [
                LanguageName::new_static("ERB"),
                LanguageName::new_static("Plain Text"),
                LanguageName::new_static("Ruby"),
            ]
        );
        assert_eq!(
            language_registry.grammar_names(),
            ["embedded_template".into(), "ruby".into()]
        );
        assert_eq!(
            theme_registry.list_names(),
            [
                "Gruvbox",
                "Monokai Dark",
                "Monokai Light",
                "Monokai Pro Dark",
                "Monokai Pro Light",
                "One Dark",
            ]
        );

        // The on-disk manifest limits the number of FS calls that need to be made
        // on startup.
        assert_eq!(fs.read_dir_call_count(), prev_fs_read_dir_call_count);
        assert_eq!(fs.metadata_call_count(), prev_fs_metadata_call_count + 2);
    });

    store.update(cx, |store, cx| {
        store
            .uninstall_extension("zed-ruby".into(), cx)
            .detach_and_log_err(cx);
    });

    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    expected_index.extensions.remove("zed-ruby");
    expected_index.languages.remove("Ruby");
    expected_index.languages.remove("ERB");

    store.read_with(cx, |store, _| {
        assert_eq!(store.extension_index.extensions, expected_index.extensions);
        assert_eq!(store.extension_index.themes, expected_index.themes);
        assert_eq!(
            store.extension_index.icon_themes,
            expected_index.icon_themes
        );

        for ((actual_key, actual_language), (expected_key, expected_language)) in store
            .extension_index
            .languages
            .iter()
            .zip(expected_index.languages.iter())
        {
            assert_eq!(actual_key, expected_key);
            assert_eq!(actual_language.grammar, expected_language.grammar);
            assert_eq!(actual_language.matcher, expected_language.matcher);
            assert_eq!(actual_language.hidden, expected_language.hidden);
        }

        assert_eq!(
            language_registry.language_names(),
            [LanguageName::new_static("Plain Text")]
        );
        assert_eq!(language_registry.grammar_names(), []);
    });
}

#[gpui::test]
async fn test_extension_store_with_test_extension(cx: &mut TestAppContext) {
    init_test(cx);
    cx.executor().allow_parking();

    let executor = cx.executor();
    async fn await_or_timeout<T>(
        executor: &BackgroundExecutor,
        what: &'static str,
        seconds: u64,
        future: impl std::future::Future<Output = T>,
    ) -> T {
        let timeout = executor.timer(std::time::Duration::from_secs(seconds));

        futures::select! {
            output = future.fuse() => output,
            _ = futures::FutureExt::fuse(timeout) => panic!(
            "[test_extension_store_with_test_extension] timed out after {seconds}s while {what}"
        )
        }
    }

    let root_dir = util::dev_repo_root().expect("test extension requires a repository checkout");
    let cache_dir = root_dir.join("target");
    let test_extension_id = "test-extension";
    let test_extension_dir = root_dir.join("extensions").join(test_extension_id);

    let fs = RealFs::new(None, cx.executor());
    let extensions_tree = TempTree::new(json!({
        "installed": {},
        "work": {}
    }));
    let project_dir = TempTree::new(json!({
        "test.gleam": ""
    }));

    let extensions_dir = extensions_tree.path().canonicalize().unwrap();
    let project_dir = project_dir.path().canonicalize().unwrap();

    let project = await_or_timeout(
        &executor,
        "awaiting Project::test",
        5,
        Project::test(fs.clone(), [project_dir.as_path()], cx),
    )
    .await;

    let proxy = Arc::new(ExtensionHostProxy::new());
    let theme_registry = Arc::new(ThemeRegistry::new(Box::new(())));
    theme_extension::init(proxy.clone(), theme_registry.clone(), cx.executor());
    let language_registry = project.read_with(cx, |project, _cx| project.languages().clone());
    let lsp_store_id = project.read_with(cx, |project, _| project.lsp_store().entity_id());
    language_extension::init(
        LspAccess::ViaLspStore(
            project
                .update(cx, |project, _| project.lsp_store())
                .downgrade(),
        ),
        proxy.clone(),
        language_registry.clone(),
    );

    let (mut status_updates, _status_updates_subscription) =
        language_registry.language_server_binary_statuses();

    struct FakeLanguageServerVersion {
        version: String,
        binary_contents: String,
        http_request_count: usize,
    }

    let language_server_version = Arc::new(Mutex::new(FakeLanguageServerVersion {
        version: "v1.2.3".into(),
        binary_contents: "the-binary-contents".into(),
        http_request_count: 0,
    }));

    let extension_client = FakeHttpClient::create({
        let language_server_version = language_server_version.clone();
        move |request| {
            let language_server_version = language_server_version.clone();
            async move {
                let version = language_server_version.lock().version.clone();
                let binary_contents = language_server_version.lock().binary_contents.clone();

                let github_releases_uri = "https://api.github.com/repos/gleam-lang/gleam/releases";
                let asset_download_uri =
                    format!("https://fake-download.example.com/gleam-{version}");

                let uri = request.uri().to_string();
                if uri == github_releases_uri {
                    language_server_version.lock().http_request_count += 1;
                    Ok(Response::new(
                        json!([
                            {
                                "tag_name": version,
                                "prerelease": false,
                                "tarball_url": "",
                                "zipball_url": "",
                                "assets": [
                                    {
                                        "name": format!("gleam-{version}-aarch64-apple-darwin.tar.gz"),
                                        "browser_download_url": asset_download_uri
                                    },
                                    {
                                        "name": format!("gleam-{version}-x86_64-unknown-linux-musl.tar.gz"),
                                        "browser_download_url": asset_download_uri
                                    },
                                    {
                                        "name": format!("gleam-{version}-aarch64-unknown-linux-musl.tar.gz"),
                                        "browser_download_url": asset_download_uri
                                    },
                                    {
                                        "name": format!("gleam-{version}-x86_64-pc-windows-msvc.tar.gz"),
                                        "browser_download_url": asset_download_uri
                                    }
                                ]
                            }
                        ])
                        .to_string()
                        .into(),
                    ))
                } else if uri == asset_download_uri {
                    language_server_version.lock().http_request_count += 1;
                    let mut bytes = Vec::<u8>::new();
                    let mut archive = async_tar::Builder::new(&mut bytes);
                    let mut header = async_tar::Header::new_gnu();
                    header.set_size(binary_contents.len() as u64);
                    archive
                        .append_data(&mut header, "gleam", binary_contents.as_bytes())
                        .await
                        .unwrap();
                    archive.into_inner().await.unwrap();
                    let mut gzipped_bytes = Vec::new();
                    let mut encoder = GzipEncoder::new(BufReader::new(bytes.as_slice()));
                    encoder.read_to_end(&mut gzipped_bytes).await.unwrap();
                    Ok(Response::new(gzipped_bytes.into()))
                } else {
                    Ok(Response::builder().status(404).body("not found".into())?)
                }
            }
        }
    });
    let user_agent = cx.update(|cx| {
        format!(
            "Zed/{} ({}; {})",
            AppVersion::global(cx),
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    });
    let builder_client =
        Arc::new(ReqwestClient::user_agent(&user_agent).expect("Could not create HTTP client"));

    let extension_store = cx.new(|cx| {
        ExtensionStore::new(
            extensions_dir.clone(),
            Some(cache_dir),
            proxy,
            fs.clone(),
            extension_client.clone(),
            builder_client,
            None,
            managed_resources(cx),
            cx,
        )
    });

    // Ensure that debounces fire.
    let mut events = cx.events(&extension_store);
    let executor = cx.executor();
    let _task = cx.executor().spawn(async move {
        while let Some(event) = events.next().await {
            if let Event::StartedReloading = event {
                executor.advance_clock(RELOAD_DEBOUNCE_DURATION);
            }
        }
    });

    extension_store.update(cx, |_, cx| {
        cx.subscribe(&extension_store, |_, _, event, _| {
            if matches!(event, Event::ExtensionFailedToLoad(_)) {
                panic!("extension failed to load");
            }
        })
        .detach();
    });

    let mut extension_events = cx.events(&cx.update(|cx| {
        extension::ExtensionEvents::try_global(cx)
            .expect("ExtensionEvents should be initialized in tests")
    }));

    let executor = cx.executor();
    await_or_timeout(
        &executor,
        "awaiting install_dev_extension",
        60,
        extension_store.update(cx, |store, cx| {
            store.install_dev_extension(test_extension_dir.clone(), cx)
        }),
    )
    .await
    .unwrap();

    await_or_timeout(
        &executor,
        "awaiting ExtensionsInstalledChanged",
        10,
        async {
            while let Some(event) = extension_events.next().await {
                if matches!(event, extension::Event::ExtensionsInstalledChanged) {
                    return;
                }
            }

            panic!(
                "[test_extension_store_with_test_extension] extension event stream ended before ExtensionsInstalledChanged"
            );
        },
    )
    .await;

    let mut fake_servers = language_registry.register_fake_lsp_server(
        LanguageServerName("gleam".into()),
        lsp::ServerCapabilities {
            completion_provider: Some(Default::default()),
            ..Default::default()
        },
        None,
    );
    cx.executor().run_until_parked();

    let mut project_events = cx.events(&project);
    let buffer_path = project_dir.join("test.gleam");
    let (buffer, _handle) = await_or_timeout(
        &executor,
        "awaiting open_local_buffer_with_lsp",
        5,
        project.update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(buffer_path.clone(), cx)
        }),
    )
    .await
    .unwrap();
    cx.executor().run_until_parked();

    let buffer_remote_id = buffer.read_with(cx, |buffer, _cx| buffer.remote_id());

    let fake_server = await_or_timeout(
        &executor,
        "awaiting first fake server spawn",
        10,
        fake_servers.next(),
    )
    .await
    .unwrap();

    let work_dir = extensions_dir.join(format!("work/{test_extension_id}"));
    let expected_server_path = work_dir.join("gleam-v1.2.3/gleam");
    let expected_binary_contents = language_server_version.lock().binary_contents.clone();

    // check that IO operations in extension work correctly
    assert!(work_dir.join("dir-created-with-rel-path").exists());
    assert!(work_dir.join("dir-created-with-abs-path").exists());
    assert!(work_dir.join("file-created-with-abs-path").exists());
    assert!(work_dir.join("file-created-with-rel-path").exists());

    assert_eq!(fake_server.binary.path, expected_server_path);
    assert_eq!(fake_server.binary.arguments, [OsString::from("lsp")]);
    assert_eq!(
        await_or_timeout(
            &executor,
            "awaiting fs.load(expected_server_path)",
            5,
            fs.load(&expected_server_path)
        )
        .await
        .unwrap(),
        expected_binary_contents
    );
    assert_eq!(language_server_version.lock().http_request_count, 2);
    assert_eq!(
        [
            await_or_timeout(
                &executor,
                "awaiting status_updates #1",
                5,
                status_updates.next()
            )
            .await
            .unwrap(),
            await_or_timeout(
                &executor,
                "awaiting status_updates #2",
                5,
                status_updates.next()
            )
            .await
            .unwrap(),
            await_or_timeout(
                &executor,
                "awaiting status_updates #3",
                5,
                status_updates.next()
            )
            .await
            .unwrap(),
            await_or_timeout(
                &executor,
                "awaiting status_updates #4",
                5,
                status_updates.next()
            )
            .await
            .unwrap(),
        ],
        [
            (
                Some(lsp_store_id),
                LanguageServerName::new_static("gleam"),
                BinaryStatus::Starting
            ),
            (
                Some(lsp_store_id),
                LanguageServerName::new_static("gleam"),
                BinaryStatus::CheckingForUpdate
            ),
            (
                Some(lsp_store_id),
                LanguageServerName::new_static("gleam"),
                BinaryStatus::Downloading
            ),
            (
                Some(lsp_store_id),
                LanguageServerName::new_static("gleam"),
                BinaryStatus::None
            )
        ]
    );

    // The extension creates custom labels for completion items.
    fake_server.set_request_handler::<lsp::request::Completion, _, _>(|_, _| async move {
        Ok(Some(lsp::CompletionResponse::Array(vec![
            lsp::CompletionItem {
                label: "foo".into(),
                kind: Some(lsp::CompletionItemKind::FUNCTION),
                detail: Some("fn() -> Result(Nil, Error)".into()),
                ..Default::default()
            },
            lsp::CompletionItem {
                label: "bar.baz".into(),
                kind: Some(lsp::CompletionItemKind::FUNCTION),
                detail: Some("fn(List(a)) -> a".into()),
                ..Default::default()
            },
            lsp::CompletionItem {
                label: "Quux".into(),
                kind: Some(lsp::CompletionItemKind::CONSTRUCTOR),
                detail: Some("fn(String) -> T".into()),
                ..Default::default()
            },
            lsp::CompletionItem {
                label: "my_string".into(),
                kind: Some(lsp::CompletionItemKind::CONSTANT),
                detail: Some("String".into()),
                ..Default::default()
            },
        ])))
    });

    // `register_fake_lsp_server` can yield a server instance before the client has fully registered
    // the buffer with the project LSP plumbing. Wait for the project to observe that registration
    // before issuing requests like completion.
    await_or_timeout(
        &executor,
        "awaiting LanguageServerBufferRegistered",
        5,
        async {
            while let Some(event) = project_events.next().await {
                if let project::Event::LanguageServerBufferRegistered { buffer_id, .. } = event {
                    if buffer_id == buffer_remote_id {
                        return;
                    }
                }
            }

            panic!(
                "[test_extension_store_with_test_extension] project event stream ended before buffer registration for {}",
                buffer_path.display()
            );
        },
    )
    .await;

    let completion_labels = await_or_timeout(
        &executor,
        "awaiting completions",
        5,
        project.update(cx, |project, cx| {
            project.completions(&buffer, 0, DEFAULT_COMPLETION_CONTEXT, cx)
        }),
    )
    .await
    .unwrap()
    .into_iter()
    .flat_map(|response| response.completions)
    .map(|c| c.label.text)
    .collect::<Vec<_>>();
    assert_eq!(
        completion_labels,
        [
            "foo: fn() -> Result(Nil, Error)".to_string(),
            "bar.baz: fn(List(a)) -> a".to_string(),
            "Quux: fn(String) -> T".to_string(),
            "my_string: String".to_string(),
        ]
    );

    // Simulate a new version of the language server being released
    language_server_version.lock().version = "v2.0.0".into();
    language_server_version.lock().binary_contents = "the-new-binary-contents".into();
    language_server_version.lock().http_request_count = 0;

    // Start a new instance of the language server.
    project.update(cx, |project, cx| {
        project.restart_language_servers_for_buffers(vec![buffer.clone()], HashSet::default(), cx)
    });
    cx.executor().run_until_parked();

    // The extension has cached the binary path, and does not attempt
    // to reinstall it.
    let fake_server = await_or_timeout(
        &executor,
        "awaiting second fake server spawn",
        5,
        fake_servers.next(),
    )
    .await
    .unwrap();
    assert_eq!(fake_server.binary.path, expected_server_path);
    assert_eq!(
        await_or_timeout(
            &executor,
            "awaiting fs.load(expected_server_path) after restart",
            5,
            fs.load(&expected_server_path)
        )
        .await
        .unwrap(),
        expected_binary_contents
    );
    assert_eq!(language_server_version.lock().http_request_count, 0);

    // Reload the extension, clearing its cache. Its language server comes
    // back for the open buffer without being restarted by hand: stopping it
    // for the reload must not count as the user stopping it.
    await_or_timeout(
        &executor,
        "awaiting extension_store.reload(test-extension)",
        5,
        extension_store.update(cx, |store, cx| {
            store.reload(Some("test-extension".into()), cx)
        }),
    )
    .await;
    cx.executor().run_until_parked();

    // The extension re-fetches the latest version of the language server.
    let fake_server = await_or_timeout(
        &executor,
        "awaiting third fake server spawn",
        5,
        fake_servers.next(),
    )
    .await
    .unwrap();
    let new_expected_server_path =
        extensions_dir.join(format!("work/{test_extension_id}/gleam-v2.0.0/gleam"));
    let expected_binary_contents = language_server_version.lock().binary_contents.clone();
    assert_eq!(fake_server.binary.path, new_expected_server_path);
    assert_eq!(fake_server.binary.arguments, [OsString::from("lsp")]);
    assert_eq!(
        await_or_timeout(
            &executor,
            "awaiting fs.load(new_expected_server_path)",
            5,
            fs.load(&new_expected_server_path)
        )
        .await
        .unwrap(),
        expected_binary_contents
    );

    // The old language server directory has been cleaned up.
    assert!(
        await_or_timeout(
            &executor,
            "awaiting fs.metadata(expected_server_path)",
            5,
            fs.metadata(&expected_server_path)
        )
        .await
        .unwrap()
        .is_none()
    );

    // A server the user stopped stays stopped when its extension reloads.
    project
        .update(cx, |project, cx| {
            project.lsp_store().update(cx, |lsp_store, cx| {
                lsp_store.stop_language_servers_for_buffers(
                    vec![buffer.clone()],
                    HashSet::default(),
                    cx,
                )
            })
        })
        .await
        .unwrap();
    cx.executor().run_until_parked();
    await_or_timeout(
        &executor,
        "awaiting extension_store.reload(test-extension) after a user stop",
        5,
        extension_store.update(cx, |store, cx| {
            store.reload(Some("test-extension".into()), cx)
        }),
    )
    .await;
    cx.executor().run_until_parked();
    // Loading the extension does real file system and wasm work, so a server
    // can start after the executor parks. Wait before concluding it didn't.
    let restarted_server = futures::select! {
        server = fake_servers.next().fuse() => server.is_some(),
        _ = executor.timer(std::time::Duration::from_secs(2)).fuse() => false,
    };
    assert!(
        !restarted_server,
        "reloading the extension restarted a server the user stopped"
    );
}

#[gpui::test]
async fn test_removing_language_server_via_workspaces_lets_it_start_again(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        util::path!("/project"),
        json!({ "main.rs": "fn main() {}" }),
    )
    .await;
    let project = Project::test(fs, [Path::new(util::path!("/project"))], cx).await;
    let language_registry = project.read_with(cx, |project, _| project.languages().clone());
    language_registry.add(Arc::new(Language::new(
        LanguageConfig {
            name: "Rust".into(),
            matcher: Arc::new(LanguageMatcher {
                path_suffixes: vec!["rs".into()],
                ..LanguageMatcher::default()
            }),
            ..LanguageConfig::default()
        },
        None,
    )));
    let mut fake_servers = language_registry.register_fake_lsp(
        "Rust",
        FakeLspAdapter {
            name: "extension-server",
            ..FakeLspAdapter::default()
        },
    );

    let proxy = Arc::new(ExtensionHostProxy::new());
    let lsp_store = project.read_with(cx, |project, _| project.lsp_store());
    language_extension::init(
        LspAccess::ViaWorkspaces(Arc::new(move |_| Ok(vec![lsp_store.clone()]))),
        proxy.clone(),
        language_registry.clone(),
    );

    let (_buffer, _handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(util::path!("/project/main.rs"), cx)
        })
        .await
        .unwrap();
    fake_servers
        .next()
        .await
        .expect("the server should start for the open buffer");
    cx.executor().run_until_parked();

    // Unloading the extension removes its adapter and shuts its server down
    // in every workspace's LSP store.
    cx.update(|cx| {
        proxy.remove_language_server(
            &LanguageName::new_static("Rust"),
            &LanguageServerName::new_static("extension-server"),
            cx,
        )
    })
    .await
    .unwrap();
    cx.executor().run_until_parked();
    assert_eq!(
        project.read_with(cx, |project, cx| project
            .language_server_statuses(cx)
            .count()),
        0,
        "removing the language server should stop it"
    );

    // The reloaded extension registers its adapter again, and the server
    // starts for the open buffer on its own.
    language_registry.register_fake_lsp_adapter(
        "Rust",
        FakeLspAdapter {
            name: "extension-server",
            ..FakeLspAdapter::default()
        },
    );
    cx.executor().run_until_parked();
    assert!(
        fake_servers.try_recv().is_ok(),
        "the server should start again once its adapter is back"
    );
}

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        extension::init(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        gpui_tokio::init(cx);
    });
}

#[gpui::test]
async fn test_register_remote_client_syncs_only_the_new_client(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (store, _fs) = create_extension_store(cx);
    insert_remote_sync_index_entry(&store, cx);

    let (opts_a, _counter_a, sync_count_a) = setup_mock_remote(cx, server_cx);
    let (opts_b, _counter_b, sync_count_b) = setup_mock_remote(cx, server_cx);

    let client_a = RemoteClient::connect_mock(opts_a, cx).await;
    let client_b = RemoteClient::connect_mock(opts_b, cx).await;

    store.update(cx, |store, cx| {
        store.register_remote_client(client_a.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(
        sync_count_a.load(Ordering::SeqCst),
        1,
        "registering a client should sync extensions to it once"
    );
    assert_eq!(sync_count_b.load(Ordering::SeqCst), 0);

    store.update(cx, |store, cx| {
        store.register_remote_client(client_b.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(
        sync_count_a.load(Ordering::SeqCst),
        1,
        "registering a new client should not re-sync already-registered clients"
    );
    assert_eq!(
        sync_count_b.load(Ordering::SeqCst),
        1,
        "registering a client should sync extensions to it once"
    );

    store.update(cx, |store, cx| {
        store.register_remote_client(client_a.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(
        sync_count_a.load(Ordering::SeqCst),
        1,
        "re-registering an already-registered client should be a no-op"
    );
}

#[gpui::test]
async fn test_register_remote_client_resyncs_extensions_on_reconnect(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (store, _fs) = create_extension_store(cx);
    insert_remote_sync_index_entry(&store, cx);

    let (opts, _counter, sync_count) = setup_mock_remote(cx, server_cx);
    let (other_opts, _other_counter, other_sync_count) = setup_mock_remote(cx, server_cx);
    let client = RemoteClient::connect_mock(opts, cx).await;
    let other_client = RemoteClient::connect_mock(other_opts, cx).await;
    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx);
        store.register_remote_client(other_client.clone(), cx);
    });
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        1,
        "registering a remote client should sync extensions to it once"
    );
    assert_eq!(other_sync_count.load(Ordering::SeqCst), 1);

    client.update(cx, |_client, cx| {
        cx.emit(RemoteClientEvent::Reconnected);
    });
    cx.run_until_parked();

    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        2,
        "reconnecting should re-sync extensions to the remote client"
    );
    assert_eq!(
        other_sync_count.load(Ordering::SeqCst),
        1,
        "reconnecting one client should not re-sync other clients"
    );
}

#[gpui::test]
async fn test_register_remote_client_retries_failed_sync(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (store, _fs) = create_extension_store(cx);
    insert_remote_sync_index_entry(&store, cx);

    let (opts, _counter, sync_count) = setup_mock_remote_with_failures(cx, server_cx, 1);
    let client = RemoteClient::connect_mock(opts, cx).await;

    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        1,
        "registering a client should attempt an initial sync"
    );

    cx.executor().advance_clock(remote_sync_retry_delay(0));
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        2,
        "a failed sync should be retried after the retry delay"
    );

    cx.executor().advance_clock(remote_sync_retry_delay(1));
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        2,
        "a successful sync should not be retried"
    );
}

#[gpui::test]
async fn test_persistent_sync_failure_retries_with_capped_backoff(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (store, _fs) = create_extension_store(cx);
    insert_remote_sync_index_entry(&store, cx);

    let (opts, _counter, sync_count) = setup_mock_remote_with_failures(cx, server_cx, usize::MAX);
    let client = RemoteClient::connect_mock(opts, cx).await;

    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(sync_count.load(Ordering::SeqCst), 1);

    advance_through_sync_backoff(cx);
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        9,
        "every backoff period should trigger exactly one retry"
    );

    assert_eq!(remote_sync_retry_delay(8), MAX_REMOTE_SYNC_RETRY_DELAY);
    cx.executor().advance_clock(MAX_REMOTE_SYNC_RETRY_DELAY);
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        MAX_REMOTE_SYNC_ATTEMPTS,
        "a persistently failing sync should keep retrying once per capped backoff period until the attempt limit"
    );

    cx.executor().advance_clock(MAX_REMOTE_SYNC_RETRY_DELAY);
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        MAX_REMOTE_SYNC_ATTEMPTS,
        "after the attempt limit is reached, retries should pause until the next change"
    );

    client.update(cx, |_client, cx| {
        cx.emit(RemoteClientEvent::Reconnected);
    });
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        MAX_REMOTE_SYNC_ATTEMPTS + 1,
        "a connection change should resume syncing after retries were exhausted"
    );
}

#[gpui::test]
async fn test_register_remote_client_drops_stale_retry_after_successful_sync(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (store, _fs) = create_extension_store(cx);

    let (opts, _counter, sync_count) = setup_mock_remote_with_failures(cx, server_cx, 1);
    let client = RemoteClient::connect_mock(opts, cx).await;

    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        1,
        "registering a client should attempt an initial sync"
    );

    client.update(cx, |_client, cx| {
        cx.emit(RemoteClientEvent::Reconnected);
    });
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        2,
        "reconnecting should trigger a sync"
    );

    cx.executor().advance_clock(remote_sync_retry_delay(0));
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        2,
        "a pending retry should be dropped once a later sync succeeded"
    );
}

#[gpui::test]
async fn test_register_remote_client_keeps_subscription_across_disconnect(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (store, _fs) = create_extension_store(cx);

    let (opts, _counter, sync_count) = setup_mock_remote_with_failures(cx, server_cx, 1);
    let client = RemoteClient::connect_mock(opts, cx).await;

    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        1,
        "registering a client should attempt an initial sync"
    );

    client.update(cx, |_client, cx| {
        cx.emit(RemoteClientEvent::Disconnected {
            server_not_running: false,
        });
    });
    cx.run_until_parked();

    store.read_with(cx, |store, _cx| {
        assert_eq!(
            store.remote_clients.len(),
            1,
            "a disconnected client should stay registered so a later reconnect can resync"
        );
    });

    client.update(cx, |_client, cx| {
        cx.emit(RemoteClientEvent::Reconnected);
    });
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        2,
        "reconnecting after a disconnect should resync the client"
    );
}

#[gpui::test]
async fn test_register_remote_client_release_evicts_client(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (store, _fs) = create_extension_store(cx);

    let (opts, _counter, _sync_count) = setup_mock_remote(cx, server_cx);
    let client = RemoteClient::connect_mock(opts, cx).await;

    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(
        store.read_with(cx, |store, _cx| store.remote_clients.len()),
        1
    );

    cx.update(move |_cx| drop(client));
    cx.run_until_parked();

    store.read_with(cx, |store, _cx| {
        assert_eq!(
            store.remote_clients.len(),
            0,
            "a released client should be evicted along with its subscriptions and reconciler"
        );
    });
}

#[gpui::test]
async fn test_register_remote_client_resyncs_after_simulated_reconnect(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (store, _fs) = create_extension_store(cx);

    let (opts, _counter, sync_count) = setup_mock_remote(cx, server_cx);
    let client = RemoteClient::connect_mock(opts, cx).await;

    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(sync_count.load(Ordering::SeqCst), 1);

    client
        .update(cx, |client, cx| client.simulate_disconnect(cx))
        .detach();
    cx.run_until_parked();

    let mut reconnected_and_resynced = false;
    for _ in 0..30 {
        cx.executor().advance_clock(Duration::from_secs(10));
        cx.run_until_parked();
        let connected = client.read_with(cx, |client, _cx| {
            client.connection_state() == ConnectionState::Connected
        });
        if connected && sync_count.load(Ordering::SeqCst) >= 2 {
            reconnected_and_resynced = true;
            break;
        }
    }
    assert!(
        reconnected_and_resynced,
        "a simulated disconnect should reconnect and resync without deadlocking the reconciler"
    );
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        2,
        "a real reconnect should trigger exactly one resync"
    );
}

#[gpui::test]
async fn test_headless_sync_extensions_notifications(cx: &mut TestAppContext) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/extensions/foo-dev",
        json!({
            "extension.toml": r#"
id = "foo-dev"
name = "foo-dev"
version = "1.0.0"
schema_version = 1
languages = ["languages/foo"]
"#,
            "languages": {
                "foo": {
                    "config.toml": r#"
name = "Foo"
grammar = "foo"
path_suffixes = ["foo"]
"#
                }
            }
        }),
    )
    .await;

    let store = cx.update(|cx| {
        HeadlessExtensionStore::new(
            fs.clone(),
            FakeHttpClient::with_200_response(),
            PathBuf::from("/extensions"),
            Arc::new(ExtensionHostProxy::new()),
            managed_resources(cx),
            cx,
        )
    });

    let installed_changed_count = Arc::new(AtomicUsize::new(0));
    cx.update(|cx| {
        let extension_events = extension::ExtensionEvents::try_global(cx)
            .expect("ExtensionEvents should be initialized in tests");
        let installed_changed_count = installed_changed_count.clone();
        cx.subscribe(&extension_events, move |_, event, _cx| {
            if matches!(event, extension::Event::ExtensionsInstalledChanged) {
                installed_changed_count.fetch_add(1, Ordering::SeqCst);
            }
        })
        .detach();
    });

    let dev_extension = || {
        vec![ExtensionVersion {
            id: "foo-dev".to_string(),
            version: "1.0.0".to_string(),
            dev: true,
            content_fingerprint: None,
        }]
    };

    let missing = store
        .update(cx, |store, cx| store.sync_extensions(dev_extension(), cx))
        .await
        .unwrap();
    cx.run_until_parked();
    assert_eq!(missing.len(), 1, "dev extensions should always be re-sent");
    assert_eq!(
        installed_changed_count.load(Ordering::SeqCst),
        1,
        "loading a not-yet-loaded extension should notify"
    );

    let missing = store
        .update(cx, |store, cx| store.sync_extensions(dev_extension(), cx))
        .await
        .unwrap();
    cx.run_until_parked();
    assert_eq!(missing.len(), 1, "dev extensions should always be re-sent");
    assert_eq!(
        installed_changed_count.load(Ordering::SeqCst),
        1,
        "re-syncing an unchanged dev extension should not reload it or notify"
    );

    fs.insert_file(
        "/extensions/foo-dev/languages/foo/config.toml",
        br#"
name = "Foo"
grammar = "foo"
path_suffixes = ["foo", "foo2"]
"#
        .to_vec(),
    )
    .await;

    let missing = store
        .update(cx, |store, cx| store.sync_extensions(dev_extension(), cx))
        .await
        .unwrap();
    cx.run_until_parked();
    assert_eq!(missing.len(), 1, "dev extensions should always be re-sent");
    assert_eq!(
        installed_changed_count.load(Ordering::SeqCst),
        2,
        "reloading a dev extension whose content changed should notify"
    );

    store
        .update(cx, |store, cx| store.sync_extensions(Vec::new(), cx))
        .await
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        installed_changed_count.load(Ordering::SeqCst),
        3,
        "unloading an extension should notify"
    );
}

#[gpui::test]
async fn test_headless_sync_skips_dev_extension_with_matching_fingerprint(cx: &mut TestAppContext) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/extensions/foo-dev",
        json!({
            "extension.toml": r#"
id = "foo-dev"
name = "foo-dev"
version = "1.0.0"
schema_version = 1
languages = ["languages/foo"]
"#,
            "languages": {
                "foo": {
                    "config.toml": "name = \"Foo\"\ngrammar = \"foo\"\npath_suffixes = [\"foo\"]\n"
                }
            }
        }),
    )
    .await;

    let store = cx.update(|cx| {
        HeadlessExtensionStore::new(
            fs.clone(),
            FakeHttpClient::with_200_response(),
            PathBuf::from("/extensions"),
            Arc::new(ExtensionHostProxy::new()),
            managed_resources(cx),
            cx,
        )
    });

    let dev_extension = |content_fingerprint: Option<u64>| {
        vec![ExtensionVersion {
            id: "foo-dev".to_string(),
            version: "1.0.0".to_string(),
            dev: true,
            content_fingerprint,
        }]
    };

    let missing = store
        .update(cx, |store, cx| {
            store.sync_extensions(dev_extension(None), cx)
        })
        .await
        .unwrap();
    assert_eq!(
        missing.len(),
        1,
        "a dev extension without a client fingerprint should be re-requested"
    );

    let fingerprint = store
        .read_with(cx, |store, _cx| {
            store
                .loaded_extensions
                .get("foo-dev")
                .and_then(|loaded| loaded.content_fingerprint)
        })
        .expect("loading a dev extension should record its content fingerprint");

    let missing = store
        .update(cx, |store, cx| {
            store.sync_extensions(dev_extension(Some(fingerprint)), cx)
        })
        .await
        .unwrap();
    assert_eq!(
        missing.len(),
        0,
        "a dev extension whose fingerprint matches the loaded content should not be re-requested"
    );

    let missing = store
        .update(cx, |store, cx| {
            store.sync_extensions(dev_extension(Some(fingerprint.wrapping_add(1))), cx)
        })
        .await
        .unwrap();
    assert_eq!(
        missing.len(),
        1,
        "a dev extension whose fingerprint differs from the loaded content should be re-requested"
    );
}

#[gpui::test]
async fn test_headless_sync_extensions_reports_failed_load_as_missing_again(
    cx: &mut TestAppContext,
) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/extensions", json!({})).await;

    let store = cx.update(|cx| {
        HeadlessExtensionStore::new(
            fs.clone(),
            FakeHttpClient::with_200_response(),
            PathBuf::from("/extensions"),
            Arc::new(ExtensionHostProxy::new()),
            managed_resources(cx),
            cx,
        )
    });

    let broken_extension = || {
        vec![ExtensionVersion {
            id: "broken".to_string(),
            version: "1.0.0".to_string(),
            dev: false,
            content_fingerprint: None,
        }]
    };

    let missing = store
        .update(cx, |store, cx| {
            store.sync_extensions(broken_extension(), cx)
        })
        .await
        .unwrap();
    assert_eq!(
        missing.len(),
        1,
        "a failed load should be reported as missing"
    );

    let loaded_count = store.read_with(cx, |store, _cx| store.loaded_extensions.len());
    assert_eq!(
        loaded_count, 0,
        "a failed load should not mark the extension as loaded"
    );

    let missing = store
        .update(cx, |store, cx| {
            store.sync_extensions(broken_extension(), cx)
        })
        .await
        .unwrap();
    assert_eq!(
        missing.len(),
        1,
        "an extension that failed to load should be reported as missing on the next sync too"
    );
}

#[gpui::test]
async fn test_headless_sync_uninstall_failure_does_not_block_other_extensions(
    cx: &mut TestAppContext,
) {
    init_test(cx);

    let extension_files = |id: &str| {
        json!({
            "extension.toml": format!(
                "id = \"{id}\"\nname = \"{id}\"\nversion = \"1.0.0\"\nschema_version = 1\nlanguages = [\"languages/lang\"]\n"
            ),
            "languages": {
                "lang": {
                    "config.toml": format!(
                        "name = \"{id}-lang\"\ngrammar = \"{id}\"\npath_suffixes = [\"{id}\"]\n"
                    )
                }
            }
        })
    };

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/extensions",
        json!({
            "ext-a": extension_files("ext-a"),
            "ext-b": extension_files("ext-b"),
            "ext-c": extension_files("ext-c"),
        }),
    )
    .await;

    let store = cx.update(|cx| {
        HeadlessExtensionStore::new(
            fs.clone(),
            FakeHttpClient::with_200_response(),
            PathBuf::from("/extensions"),
            Arc::new(ExtensionHostProxy::new()),
            managed_resources(cx),
            cx,
        )
    });

    let extension = |id: &str| ExtensionVersion {
        id: id.to_string(),
        version: "1.0.0".to_string(),
        dev: false,
        content_fingerprint: None,
    };

    store
        .update(cx, |store, cx| {
            store.sync_extensions(vec![extension("ext-a"), extension("ext-b")], cx)
        })
        .await
        .unwrap();

    fs.set_remove_dir_error("/extensions/ext-a", "simulated removal failure".to_string());

    let missing = store
        .update(cx, |store, cx| {
            store.sync_extensions(vec![extension("ext-b"), extension("ext-c")], cx)
        })
        .await
        .unwrap();
    assert_eq!(
        missing.len(),
        0,
        "a failed removal should not fail the sync or block loading new extensions"
    );

    store.read_with(cx, |store, _cx| {
        let mut ids = store.loaded_extensions.keys().cloned().collect::<Vec<_>>();
        ids.sort();
        assert_eq!(
            ids,
            vec![Arc::<str>::from("ext-b"), Arc::<str>::from("ext-c")],
            "the extension whose files failed to be removed should still be evicted, and the new extension loaded"
        );
    });
}

#[gpui::test]
async fn test_extension_index_change_sync_failure_is_retried(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (store, fs) = create_extension_store(cx);

    let (opts, counter, sync_count) = setup_mock_remote(cx, server_cx);
    let client = RemoteClient::connect_mock(opts, cx).await;

    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(sync_count.load(Ordering::SeqCst), 1);

    counter.update(server_cx, |counter, _cx| counter.failures_remaining = 1);

    insert_remote_relevant_extension(&fs, "sync-ext").await;
    store.update(cx, |store, cx| drop(store.reload(None, cx)));
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        2,
        "an extension index change should sync extensions to registered clients"
    );

    cx.executor().advance_clock(remote_sync_retry_delay(0));
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        3,
        "a failed index-change sync should be retried after the retry delay"
    );

    cx.executor().advance_clock(remote_sync_retry_delay(1));
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        3,
        "a successful retry should not be retried again"
    );
}

#[gpui::test]
async fn test_register_remote_client_reconnect_does_not_start_parallel_retry_chain(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (store, _fs) = create_extension_store(cx);

    let (opts, _counter, sync_count) = setup_mock_remote_with_failures(cx, server_cx, usize::MAX);
    let client = RemoteClient::connect_mock(opts, cx).await;

    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(sync_count.load(Ordering::SeqCst), 1);

    client.update(cx, |_client, cx| {
        cx.emit(RemoteClientEvent::Reconnected);
    });
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        2,
        "reconnecting should attempt a sync even while a retry is pending"
    );

    cx.executor().advance_clock(remote_sync_retry_delay(0));
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        3,
        "after a reconnect, each backoff period should trigger exactly one retry, not one per chain"
    );

    cx.executor().advance_clock(remote_sync_retry_delay(1));
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        4,
        "retries should stay serialized in a single chain"
    );
}

#[gpui::test]
async fn test_index_change_during_backoff_neither_preempts_nor_resets_it(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (store, fs) = create_extension_store(cx);

    let (opts, _counter, sync_count) = setup_mock_remote_with_failures(cx, server_cx, usize::MAX);
    let client = RemoteClient::connect_mock(opts, cx).await;

    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(sync_count.load(Ordering::SeqCst), 1);

    insert_remote_relevant_extension(&fs, "sync-ext").await;
    store.update(cx, |store, cx| drop(store.reload(None, cx)));
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        1,
        "an index change should not preempt the pending backoff timer"
    );

    cx.executor().advance_clock(remote_sync_retry_delay(0));
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        2,
        "the pending retry should fire on schedule and pick up the index change"
    );

    cx.executor().advance_clock(remote_sync_retry_delay(0));
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        2,
        "an index change should not reset the backoff chain to the initial delay"
    );

    cx.executor().advance_clock(remote_sync_retry_delay(1));
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        3,
        "the backoff chain should continue growing across index changes"
    );
}

#[gpui::test]
async fn test_index_change_after_exhaustion_triggers_single_attempt(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (store, fs) = create_extension_store(cx);

    let (opts, _counter, sync_count) = setup_mock_remote_with_failures(cx, server_cx, usize::MAX);
    let client = RemoteClient::connect_mock(opts, cx).await;

    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx)
    });
    cx.run_until_parked();

    advance_through_sync_backoff(cx);
    cx.executor().advance_clock(MAX_REMOTE_SYNC_RETRY_DELAY);
    cx.run_until_parked();
    assert_eq!(sync_count.load(Ordering::SeqCst), MAX_REMOTE_SYNC_ATTEMPTS);

    insert_remote_relevant_extension(&fs, "sync-ext").await;
    store.update(cx, |store, cx| drop(store.reload(None, cx)));
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        MAX_REMOTE_SYNC_ATTEMPTS + 1,
        "after exhaustion, an index change should trigger exactly one attempt"
    );

    cx.executor().advance_clock(MAX_REMOTE_SYNC_RETRY_DELAY);
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        MAX_REMOTE_SYNC_ATTEMPTS + 1,
        "a failed post-exhaustion attempt should park again instead of restarting the chain"
    );

    client.update(cx, |_client, cx| {
        cx.emit(RemoteClientEvent::Reconnected);
    });
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        MAX_REMOTE_SYNC_ATTEMPTS + 2,
        "a reconnect should restart the retry chain after exhaustion"
    );

    cx.executor().advance_clock(remote_sync_retry_delay(0));
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        MAX_REMOTE_SYNC_ATTEMPTS + 3,
        "the restarted chain should retry with the initial delay"
    );
}

#[gpui::test]
async fn test_remote_sync_failed_install_is_retried(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (store, _fs) = create_extension_store(cx);

    store.update(cx, |store, _cx| {
        for id in ["bar-lsp", "foo-lsp"] {
            let mut entry = remote_sync_entry(
                id,
                r#"
                [language_servers.foo]
                language = "Foo"
                "#,
            );
            entry.dev = true;
            store
                .extension_index
                .extensions
                .insert(Arc::from(id), entry);
        }
    });

    let (opts, _counter, sync_count, install_count) =
        setup_mock_remote_with_install_failures(cx, server_cx, 1);
    let client = RemoteClient::connect_mock(opts, cx).await;

    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(sync_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        install_count.load(Ordering::SeqCst),
        2,
        "one failed install should not prevent installing the remaining extensions"
    );

    cx.executor().advance_clock(remote_sync_retry_delay(0));
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        2,
        "a sync with a failed extension install should be retried"
    );
    assert_eq!(
        install_count.load(Ordering::SeqCst),
        4,
        "the retried sync should reattempt all missing installs"
    );

    cx.executor().advance_clock(remote_sync_retry_delay(1));
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        2,
        "a sync whose installs all succeeded should not be retried"
    );
}

#[gpui::test]
async fn test_unchanged_dev_extension_is_not_reuploaded_on_resync(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (store, _fs) = create_extension_store(cx);

    let insert_dev_entry = |store: &Entity<ExtensionStore>, cx: &mut TestAppContext, body: &str| {
        let mut entry = remote_sync_entry("foo-lsp", body);
        entry.dev = true;
        store.update(cx, |store, _cx| {
            store
                .extension_index
                .extensions
                .insert(Arc::from("foo-lsp"), entry);
        });
    };
    insert_dev_entry(&store, cx, "[language_servers.foo]\nlanguage = \"Foo\"");

    let (opts, _counter, sync_count, install_count) =
        setup_mock_remote_tracking_fingerprints(cx, server_cx);
    let client = RemoteClient::connect_mock(opts, cx).await;

    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(sync_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        install_count.load(Ordering::SeqCst),
        1,
        "the initial sync should upload the dev extension"
    );

    client.update(cx, |_client, cx| {
        cx.emit(RemoteClientEvent::Reconnected);
    });
    cx.run_until_parked();
    assert_eq!(sync_count.load(Ordering::SeqCst), 2);
    assert_eq!(
        install_count.load(Ordering::SeqCst),
        1,
        "a resync with unchanged dev extension content should not re-upload it"
    );

    insert_dev_entry(
        &store,
        cx,
        "[language_servers.foo]\nlanguage = \"Foo\"\n\n[language_servers.bar]\nlanguage = \"Bar\"",
    );
    client.update(cx, |_client, cx| {
        cx.emit(RemoteClientEvent::Reconnected);
    });
    cx.run_until_parked();
    assert_eq!(sync_count.load(Ordering::SeqCst), 3);
    assert_eq!(
        install_count.load(Ordering::SeqCst),
        2,
        "changed dev extension content should be re-uploaded"
    );
}

#[gpui::test]
async fn test_remote_sync_hang_times_out_and_is_retried(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (store, _fs) = create_extension_store(cx);

    let (opts, _counter, sync_count) = setup_mock_remote_hanging(cx, server_cx);
    let client = RemoteClient::connect_mock(opts, cx).await;

    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        1,
        "registering a client should attempt an initial sync"
    );

    cx.executor().advance_clock(REMOTE_SYNC_TIMEOUT);
    cx.run_until_parked();
    cx.executor().advance_clock(remote_sync_retry_delay(0));
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        2,
        "a hung sync should time out and be retried"
    );
}

#[gpui::test]
async fn test_headless_failed_reload_keeps_other_extensions_languages(cx: &mut TestAppContext) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/extensions",
        json!({
            "ext-a": {
                "extension.toml": r#"
id = "ext-a"
name = "ext-a"
version = "1.0.0"
schema_version = 1
languages = ["languages/shared"]
"#,
                "languages": {
                    "shared": {
                        "config.toml": "name = \"Shared\"\ngrammar = \"shared\"\npath_suffixes = [\"shared\"]\n"
                    }
                }
            },
            "ext-b": {
                "extension.toml": r#"
id = "ext-b"
name = "ext-b"
version = "1.0.0"
schema_version = 1
languages = ["languages/foo"]
"#,
                "languages": {
                    "foo": {
                        "config.toml": "name = \"Foo\"\ngrammar = \"foo\"\npath_suffixes = [\"foo\"]\n"
                    }
                }
            }
        }),
    )
    .await;

    let language_registry = Arc::new(LanguageRegistry::test(cx.executor()));
    let proxy = Arc::new(ExtensionHostProxy::new());
    language_extension::init(LspAccess::Noop, proxy.clone(), language_registry.clone());

    let store = cx.update(|cx| {
        HeadlessExtensionStore::new(
            fs.clone(),
            FakeHttpClient::with_200_response(),
            PathBuf::from("/extensions"),
            proxy,
            managed_resources(cx),
            cx,
        )
    });

    let extensions = || {
        vec![
            ExtensionVersion {
                id: "ext-a".to_string(),
                version: "1.0.0".to_string(),
                dev: false,
                content_fingerprint: None,
            },
            ExtensionVersion {
                id: "ext-b".to_string(),
                version: "1.0.0".to_string(),
                dev: true,
                content_fingerprint: None,
            },
        ]
    };

    store
        .update(cx, |store, cx| store.sync_extensions(extensions(), cx))
        .await
        .unwrap();
    assert_eq!(
        language_registry.language_names(),
        vec![
            LanguageName::new("Foo"),
            LanguageName::new("Plain Text"),
            LanguageName::new("Shared"),
        ],
    );

    fs.insert_tree(
        "/extensions/ext-b/languages",
        json!({
            "shared": {
                "config.toml": "name = \"Shared\"\ngrammar = \"shared\"\npath_suffixes = [\"shared\"]\n"
            },
            "broken": {
                "config.toml": "not valid toml ["
            }
        }),
    )
    .await;
    fs.insert_file(
        "/extensions/ext-b/extension.toml",
        br#"
id = "ext-b"
name = "ext-b"
version = "1.0.0"
schema_version = 1
languages = ["languages/foo", "languages/shared", "languages/broken"]
"#
        .to_vec(),
    )
    .await;

    let missing = store
        .update(cx, |store, cx| store.sync_extensions(extensions(), cx))
        .await
        .unwrap();
    assert_eq!(
        missing.len(),
        1,
        "a failed dev extension reload should be reported as missing"
    );
    assert_eq!(
        language_registry.language_names(),
        vec![
            LanguageName::new("Foo"),
            LanguageName::new("Plain Text"),
            LanguageName::new("Shared"),
        ],
        "a failed reload of one extension should not deregister languages owned by other extensions"
    );
}

#[gpui::test]
async fn test_headless_dev_reload_deregisters_dropped_languages(cx: &mut TestAppContext) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/extensions/foo-dev",
        json!({
            "extension.toml": r#"
id = "foo-dev"
name = "foo-dev"
version = "1.0.0"
schema_version = 1
languages = ["languages/foo", "languages/bar"]
"#,
            "languages": {
                "foo": {
                    "config.toml": "name = \"Foo\"\ngrammar = \"foo\"\npath_suffixes = [\"foo\"]\n"
                },
                "bar": {
                    "config.toml": "name = \"Bar\"\ngrammar = \"bar\"\npath_suffixes = [\"bar\"]\n"
                }
            }
        }),
    )
    .await;

    let language_registry = Arc::new(LanguageRegistry::test(cx.executor()));
    let proxy = Arc::new(ExtensionHostProxy::new());
    language_extension::init(LspAccess::Noop, proxy.clone(), language_registry.clone());

    let store = cx.update(|cx| {
        HeadlessExtensionStore::new(
            fs.clone(),
            FakeHttpClient::with_200_response(),
            PathBuf::from("/extensions"),
            proxy,
            managed_resources(cx),
            cx,
        )
    });

    let dev_extension = || {
        vec![ExtensionVersion {
            id: "foo-dev".to_string(),
            version: "1.0.0".to_string(),
            dev: true,
            content_fingerprint: None,
        }]
    };

    store
        .update(cx, |store, cx| store.sync_extensions(dev_extension(), cx))
        .await
        .unwrap();
    assert_eq!(
        language_registry.language_names(),
        vec![
            LanguageName::new("Bar"),
            LanguageName::new("Foo"),
            LanguageName::new("Plain Text"),
        ],
    );

    fs.insert_file(
        "/extensions/foo-dev/extension.toml",
        br#"
id = "foo-dev"
name = "foo-dev"
version = "1.0.0"
schema_version = 1
languages = ["languages/foo"]
"#
        .to_vec(),
    )
    .await;

    store
        .update(cx, |store, cx| store.sync_extensions(dev_extension(), cx))
        .await
        .unwrap();
    assert_eq!(
        language_registry.language_names(),
        vec![LanguageName::new("Foo"), LanguageName::new("Plain Text")],
        "a dev reload that drops a language should deregister it"
    );
    store.read_with(cx, |store, _cx| {
        assert_eq!(
            store
                .loaded_extensions
                .get("foo-dev")
                .map(|extension| extension.languages.len()),
            Some(1)
        );
    });
}

#[gpui::test]
async fn test_headless_uninstall_restores_surviving_extensions_language_config(
    cx: &mut TestAppContext,
) {
    init_test(cx);

    let shared_language_extension = |id: &str, suffix: &str| {
        json!({
            "extension.toml": format!(
                "id = \"{id}\"\nname = \"{id}\"\nversion = \"1.0.0\"\nschema_version = 1\nlanguages = [\"languages/shared\"]\n"
            ),
            "languages": {
                "shared": {
                    "config.toml": format!(
                        "name = \"Shared\"\ngrammar = \"shared\"\npath_suffixes = [\"{suffix}\"]\n"
                    )
                }
            }
        })
    };

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/extensions",
        json!({
            "ext-a": shared_language_extension("ext-a", "shared-a"),
            "ext-c": shared_language_extension("ext-c", "shared-c"),
        }),
    )
    .await;

    let language_registry = Arc::new(LanguageRegistry::test(cx.executor()));
    let proxy = Arc::new(ExtensionHostProxy::new());
    language_extension::init(LspAccess::Noop, proxy.clone(), language_registry.clone());

    let store = cx.update(|cx| {
        HeadlessExtensionStore::new(
            fs.clone(),
            FakeHttpClient::with_200_response(),
            PathBuf::from("/extensions"),
            proxy,
            managed_resources(cx),
            cx,
        )
    });

    let extension = |id: &str| ExtensionVersion {
        id: id.to_string(),
        version: "1.0.0".to_string(),
        dev: false,
        content_fingerprint: None,
    };

    store
        .update(cx, |store, cx| {
            store.sync_extensions(vec![extension("ext-a"), extension("ext-c")], cx)
        })
        .await
        .unwrap();

    store
        .update(cx, |store, cx| {
            store.sync_extensions(vec![extension("ext-a")], cx)
        })
        .await
        .unwrap();
    assert_eq!(
        language_registry.language_name_for_extension("shared-a"),
        Some(LanguageName::new("Shared")),
        "uninstalling an extension should restore the surviving extension's config for a shared language"
    );
    assert_eq!(
        language_registry.language_name_for_extension("shared-c"),
        None,
        "the uninstalled extension's config should no longer be registered"
    );
}

#[gpui::test]
async fn test_headless_failed_reload_restores_previous_language_config(cx: &mut TestAppContext) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/extensions/foo-dev",
        json!({
            "extension.toml": r#"
id = "foo-dev"
name = "foo-dev"
version = "1.0.0"
schema_version = 1
languages = ["languages/foo"]
"#,
            "languages": {
                "foo": {
                    "config.toml": "name = \"Foo\"\ngrammar = \"foo\"\npath_suffixes = [\"foo\"]\n"
                }
            }
        }),
    )
    .await;

    let language_registry = Arc::new(LanguageRegistry::test(cx.executor()));
    let proxy = Arc::new(ExtensionHostProxy::new());
    language_extension::init(LspAccess::Noop, proxy.clone(), language_registry.clone());

    let store = cx.update(|cx| {
        HeadlessExtensionStore::new(
            fs.clone(),
            FakeHttpClient::with_200_response(),
            PathBuf::from("/extensions"),
            proxy,
            managed_resources(cx),
            cx,
        )
    });

    let dev_extension = || {
        vec![ExtensionVersion {
            id: "foo-dev".to_string(),
            version: "1.0.0".to_string(),
            dev: true,
            content_fingerprint: None,
        }]
    };

    store
        .update(cx, |store, cx| store.sync_extensions(dev_extension(), cx))
        .await
        .unwrap();
    assert_eq!(
        language_registry.language_name_for_extension("foo"),
        Some(LanguageName::new("Foo")),
    );

    fs.insert_tree(
        "/extensions/foo-dev/languages",
        json!({
            "foo": {
                "config.toml": "name = \"Foo\"\ngrammar = \"foo\"\npath_suffixes = [\"foo2\"]\n"
            },
            "broken": {
                "config.toml": "not valid toml ["
            }
        }),
    )
    .await;
    fs.insert_file(
        "/extensions/foo-dev/extension.toml",
        br#"
id = "foo-dev"
name = "foo-dev"
version = "1.0.0"
schema_version = 1
languages = ["languages/foo", "languages/broken"]
"#
        .to_vec(),
    )
    .await;

    let missing = store
        .update(cx, |store, cx| store.sync_extensions(dev_extension(), cx))
        .await
        .unwrap();
    assert_eq!(
        missing.len(),
        1,
        "a failed dev extension reload should be reported as missing"
    );
    assert_eq!(
        language_registry.language_name_for_extension("foo"),
        Some(LanguageName::new("Foo")),
        "a failed reload should restore the previously registered language config"
    );
    assert_eq!(
        language_registry.language_name_for_extension("foo2"),
        None,
        "the failed reload's partially applied language config should be rolled back"
    );
    store.read_with(cx, |store, _cx| {
        let loaded = store
            .loaded_extensions
            .get("foo-dev")
            .expect("a failed reload should keep the extension loaded");
        assert_eq!(
            loaded.version.as_ref(),
            "1.0.0",
            "a failed reload should keep the previously loaded version"
        );
        assert_eq!(
            loaded.languages.len(),
            1,
            "a failed reload should not duplicate or drop language registrations"
        );
    });
}

#[gpui::test]
async fn test_headless_failed_reinstall_restores_previous_registrations(cx: &mut TestAppContext) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/extensions/foo-dev",
        json!({
            "extension.toml": r#"
id = "foo-dev"
name = "foo-dev"
version = "1.0.0"
schema_version = 1
languages = ["languages/foo"]
"#,
            "languages": {
                "foo": {
                    "config.toml": "name = \"Foo\"\ngrammar = \"foo\"\npath_suffixes = [\"foo\"]\n"
                }
            }
        }),
    )
    .await;
    fs.insert_tree(
        "/staged/foo-dev",
        json!({
            "extension.toml": r#"
id = "foo-dev"
name = "foo-dev"
version = "1.0.0"
schema_version = 1
languages = ["languages/foo"]
"#,
            "languages": {
                "foo": {
                    "config.toml": "not valid toml ["
                }
            }
        }),
    )
    .await;

    let language_registry = Arc::new(LanguageRegistry::test(cx.executor()));
    let proxy = Arc::new(ExtensionHostProxy::new());
    language_extension::init(LspAccess::Noop, proxy.clone(), language_registry.clone());

    let store = cx.update(|cx| {
        HeadlessExtensionStore::new(
            fs.clone(),
            FakeHttpClient::with_200_response(),
            PathBuf::from("/extensions"),
            proxy,
            managed_resources(cx),
            cx,
        )
    });

    let dev_extension = ExtensionVersion {
        id: "foo-dev".to_string(),
        version: "1.0.0".to_string(),
        dev: true,
        content_fingerprint: None,
    };

    store
        .update(cx, |store, cx| {
            store.sync_extensions(vec![dev_extension.clone()], cx)
        })
        .await
        .unwrap();
    assert_eq!(
        language_registry.language_name_for_extension("foo"),
        Some(LanguageName::new("Foo")),
    );

    let install_result = store
        .update(cx, |store, cx| {
            store.install_extension(dev_extension, PathBuf::from("/staged/foo-dev"), cx)
        })
        .await;
    assert!(
        install_result.is_err(),
        "installing a broken extension should fail"
    );

    assert_eq!(
        language_registry.language_name_for_extension("foo"),
        Some(LanguageName::new("Foo")),
        "a failed reinstall should leave the previous registrations untouched"
    );
    store.read_with(cx, |store, _cx| {
        assert_eq!(
            store
                .loaded_extensions
                .get("foo-dev")
                .map(|extension| extension.languages.len()),
            Some(1),
            "a failed reinstall should keep the previously loaded languages"
        );
        assert_eq!(
            store
                .loaded_extensions
                .get("foo-dev")
                .map(|extension| extension.version.as_ref()),
            Some("1.0.0"),
            "a failed reinstall should keep the previous version loaded"
        );
    });
    assert!(
        fs.is_dir(Path::new("/extensions/foo-dev")).await,
        "a failed reinstall should not touch the installed files"
    );
    assert!(
        !fs.is_dir(Path::new("/staged/foo-dev")).await,
        "a failed reinstall should clean up the staged upload"
    );
}

#[gpui::test]
async fn test_remove_stale_uploads_removes_only_stale_entries(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/uploads/stale-upload",
        json!({
            "extension.toml": "id = \"stale\""
        }),
    )
    .await;
    fs.set_next_mtime(SystemTime::now() + STALE_UPLOAD_TTL * 2);
    fs.insert_tree(
        "/uploads/far-future-upload",
        json!({
            "extension.toml": "id = \"future\""
        }),
    )
    .await;
    fs.set_next_mtime(SystemTime::now());
    fs.insert_tree(
        "/uploads/fresh-upload",
        json!({
            "extension.toml": "id = \"fresh\""
        }),
    )
    .await;

    let fs_trait_object = fs.clone() as Arc<dyn Fs>;
    remove_stale_uploads(&fs_trait_object, Path::new("/uploads")).await;

    assert!(
        !fs.is_dir(Path::new("/uploads/stale-upload")).await,
        "an upload directory older than the TTL should be removed"
    );
    assert!(
        !fs.is_dir(Path::new("/uploads/far-future-upload")).await,
        "an upload directory with an mtime far in the future should be treated as stale"
    );
    assert!(
        fs.is_dir(Path::new("/uploads/fresh-upload")).await,
        "a recently modified upload directory should be kept"
    );
}

#[gpui::test]
async fn test_headless_dev_reload_replaces_registrations(cx: &mut TestAppContext) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/extensions", json!({})).await;

    let language_registry = Arc::new(LanguageRegistry::test(cx.executor()));
    let proxy = Arc::new(ExtensionHostProxy::new());
    language_extension::init(LspAccess::Noop, proxy.clone(), language_registry.clone());

    let store = cx.update(|cx| {
        HeadlessExtensionStore::new(
            fs.clone(),
            FakeHttpClient::with_200_response(),
            PathBuf::from("/extensions"),
            proxy,
            managed_resources(cx),
            cx,
        )
    });

    let loaded_extension = || LoadedExtension {
        version: "1.0.0".into(),
        languages: vec![(
            LanguageName::new("Foo"),
            LanguageConfig {
                name: LanguageName::new("Foo"),
                ..LanguageConfig::default()
            },
        )],
        language_servers: vec![(
            LanguageServerName("foo-lsp".into()),
            LanguageName::new("Foo"),
        )],
        debug_adapters: Vec::new(),
        debug_locators: Vec::new(),
        wasm_extension: Some(Arc::new(FakeExtension)),
        content_fingerprint: None,
    };
    let foo = LanguageName::new("Foo");

    let removal_tasks = store.update(cx, |store, cx| {
        store.commit_extension("foo-ext".into(), Some(loaded_extension()), cx)
    });
    assert_eq!(
        removal_tasks.len(),
        0,
        "the first load should not stop any language servers"
    );
    assert_eq!(language_registry.lsp_adapters(&foo).len(), 1);
    assert_eq!(
        language_registry.language_names(),
        vec![LanguageName::new("Foo"), LanguageName::new("Plain Text")],
    );

    for _ in 0..2 {
        let removal_tasks = store.update(cx, |store, cx| {
            store.commit_extension("foo-ext".into(), Some(loaded_extension()), cx)
        });
        assert_eq!(
            removal_tasks.len(),
            1,
            "a reload should stop the previously running language server"
        );
        for removal in removal_tasks {
            removal.await.unwrap();
        }
        assert_eq!(
            language_registry.lsp_adapters(&foo).len(),
            1,
            "a reload should not accumulate duplicate language server registrations"
        );
        assert_eq!(
            language_registry.language_names(),
            vec![LanguageName::new("Foo"), LanguageName::new("Plain Text")],
            "a reload should not accumulate duplicate language registrations"
        );
    }

    let removal_tasks = store.update(cx, |store, cx| {
        store.commit_extension("foo-ext".into(), None, cx)
    });
    assert_eq!(removal_tasks.len(), 1);
    for removal in removal_tasks {
        removal.await.unwrap();
    }
    assert_eq!(
        language_registry.lsp_adapters(&foo).len(),
        0,
        "an uninstall should deregister the language server"
    );
    assert_eq!(
        language_registry.language_names(),
        vec![LanguageName::new("Plain Text")],
        "an uninstall should deregister the language"
    );
}

#[gpui::test]
async fn test_headless_install_failure_after_removing_old_files_evicts_extension(
    cx: &mut TestAppContext,
) {
    init_test(cx);

    let extension_files = |suffix: &str| {
        json!({
            "extension.toml": r#"
id = "foo"
name = "foo"
version = "1.0.0"
schema_version = 1
languages = ["languages/foo"]
"#,
            "languages": {
                "foo": {
                    "config.toml": format!(
                        "name = \"Foo\"\ngrammar = \"foo\"\npath_suffixes = [\"{suffix}\"]\n"
                    )
                }
            }
        })
    };

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/extensions/foo", extension_files("foo"))
        .await;
    fs.insert_tree("/staged/foo", extension_files("foo2")).await;

    let store = cx.update(|cx| {
        HeadlessExtensionStore::new(
            fs.clone(),
            FakeHttpClient::with_200_response(),
            PathBuf::from("/extensions"),
            Arc::new(ExtensionHostProxy::new()),
            managed_resources(cx),
            cx,
        )
    });

    let extension = || ExtensionVersion {
        id: "foo".to_string(),
        version: "1.0.0".to_string(),
        dev: false,
        content_fingerprint: None,
    };

    store
        .update(cx, |store, cx| store.sync_extensions(vec![extension()], cx))
        .await
        .unwrap();
    store.read_with(cx, |store, _cx| {
        assert_eq!(
            store
                .loaded_extensions
                .get("foo")
                .map(|extension| extension.version.as_ref()),
            Some("1.0.0")
        );
    });

    fs.set_remove_dir_error("/extensions/foo", "simulated removal failure".to_string());
    let install_result = store
        .update(cx, |store, cx| {
            store.install_extension(extension(), PathBuf::from("/staged/foo"), cx)
        })
        .await;
    assert!(
        install_result.is_err(),
        "an install whose removal step failed should report the error"
    );

    store.read_with(cx, |store, _cx| {
        assert_eq!(
            store
                .loaded_extensions
                .get("foo")
                .map(|extension| extension.version.as_ref()),
            None,
            "a failed install after destructive operations started should evict the extension"
        );
    });

    let missing = store
        .update(cx, |store, cx| store.sync_extensions(vec![extension()], cx))
        .await
        .unwrap();
    assert_eq!(
        missing.len(),
        0,
        "a later sync should reload the evicted extension from the intact installed files"
    );
    store.read_with(cx, |store, _cx| {
        assert_eq!(
            store
                .loaded_extensions
                .get("foo")
                .map(|extension| extension.version.as_ref()),
            Some("1.0.0"),
            "a later sync should repair the evicted extension"
        );
    });
}

#[gpui::test]
async fn test_headless_failed_install_cleanup_is_retried_on_later_syncs(cx: &mut TestAppContext) {
    init_test(cx);

    let extension_files = |suffix: &str| {
        json!({
            "extension.toml": r#"
id = "foo"
name = "foo"
version = "1.0.0"
schema_version = 1
languages = ["languages/foo"]
"#,
            "languages": {
                "foo": {
                    "config.toml": format!(
                        "name = \"Foo\"\ngrammar = \"foo\"\npath_suffixes = [\"{suffix}\"]\n"
                    )
                }
            }
        })
    };

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/extensions/foo", extension_files("foo"))
        .await;
    fs.insert_tree("/staged/foo", extension_files("foo2")).await;

    let store = cx.update(|cx| {
        HeadlessExtensionStore::new(
            fs.clone(),
            FakeHttpClient::with_200_response(),
            PathBuf::from("/extensions"),
            Arc::new(ExtensionHostProxy::new()),
            managed_resources(cx),
            cx,
        )
    });

    let extension = || ExtensionVersion {
        id: "foo".to_string(),
        version: "1.0.0".to_string(),
        dev: false,
        content_fingerprint: None,
    };

    store
        .update(cx, |store, cx| store.sync_extensions(vec![extension()], cx))
        .await
        .unwrap();

    fs.set_remove_dir_error("/extensions/foo", "simulated removal failure".to_string());
    let install_result = store
        .update(cx, |store, cx| {
            store.install_extension(extension(), PathBuf::from("/staged/foo"), cx)
        })
        .await;
    assert!(
        install_result.is_err(),
        "an install whose removal step failed should report the error"
    );

    store
        .update(cx, |store, cx| store.sync_extensions(Vec::new(), cx))
        .await
        .unwrap();
    assert!(
        fs.is_dir(Path::new("/extensions/foo")).await,
        "the cleanup retry should leave the files while removal keeps failing"
    );

    fs.clear_remove_dir_error("/extensions/foo");
    store
        .update(cx, |store, cx| store.sync_extensions(Vec::new(), cx))
        .await
        .unwrap();
    assert!(
        !fs.is_dir(Path::new("/extensions/foo")).await,
        "a later sync should retry and complete the cleanup of a failed install"
    );
}

#[gpui::test]
async fn test_headless_unchanged_reinstall_skips_reload(cx: &mut TestAppContext) {
    init_test(cx);

    let extension_files = |suffix: &str| {
        json!({
            "extension.toml": r#"
id = "foo-dev"
name = "foo-dev"
version = "1.0.0"
schema_version = 1
languages = ["languages/foo"]
"#,
            "languages": {
                "foo": {
                    "config.toml": format!(
                        "name = \"Foo\"\ngrammar = \"foo\"\npath_suffixes = [\"{suffix}\"]\n"
                    )
                }
            }
        })
    };

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/extensions/foo-dev", extension_files("foo"))
        .await;
    fs.insert_tree("/staged/foo-dev", extension_files("foo"))
        .await;

    let store = cx.update(|cx| {
        HeadlessExtensionStore::new(
            fs.clone(),
            FakeHttpClient::with_200_response(),
            PathBuf::from("/extensions"),
            Arc::new(ExtensionHostProxy::new()),
            managed_resources(cx),
            cx,
        )
    });

    let installed_changed_count = Arc::new(AtomicUsize::new(0));
    cx.update(|cx| {
        let extension_events = extension::ExtensionEvents::try_global(cx)
            .expect("ExtensionEvents should be initialized in tests");
        let installed_changed_count = installed_changed_count.clone();
        cx.subscribe(&extension_events, move |_, event, _cx| {
            if matches!(event, extension::Event::ExtensionsInstalledChanged) {
                installed_changed_count.fetch_add(1, Ordering::SeqCst);
            }
        })
        .detach();
    });

    let dev_extension = || ExtensionVersion {
        id: "foo-dev".to_string(),
        version: "1.0.0".to_string(),
        dev: true,
        content_fingerprint: None,
    };

    store
        .update(cx, |store, cx| {
            store.sync_extensions(vec![dev_extension()], cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    assert_eq!(installed_changed_count.load(Ordering::SeqCst), 1);

    store
        .update(cx, |store, cx| {
            store.install_extension(dev_extension(), PathBuf::from("/staged/foo-dev"), cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        installed_changed_count.load(Ordering::SeqCst),
        1,
        "reinstalling identical content should not reload the extension or notify"
    );
    assert!(
        !fs.is_dir(Path::new("/staged/foo-dev")).await,
        "a skipped install should clean up the staged upload"
    );
    assert!(
        fs.is_dir(Path::new("/extensions/foo-dev")).await,
        "a skipped install should leave the installed files untouched"
    );
    store.read_with(cx, |store, _cx| {
        assert_eq!(
            store
                .loaded_extensions
                .get("foo-dev")
                .map(|extension| extension.version.as_ref()),
            Some("1.0.0"),
            "a skipped install should keep the extension loaded"
        );
    });

    fs.insert_tree("/staged/foo-dev", extension_files("foo2"))
        .await;
    store
        .update(cx, |store, cx| {
            store.install_extension(dev_extension(), PathBuf::from("/staged/foo-dev"), cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        installed_changed_count.load(Ordering::SeqCst),
        2,
        "reinstalling changed content should reload the extension and notify"
    );
}

#[gpui::test]
async fn test_headless_failed_uninstall_is_retried_on_later_syncs(cx: &mut TestAppContext) {
    init_test(cx);

    let extension_files = |id: &str| {
        json!({
            "extension.toml": format!(
                "id = \"{id}\"\nname = \"{id}\"\nversion = \"1.0.0\"\nschema_version = 1\nlanguages = [\"languages/lang\"]\n"
            ),
            "languages": {
                "lang": {
                    "config.toml": format!(
                        "name = \"{id}-lang\"\ngrammar = \"{id}\"\npath_suffixes = [\"{id}\"]\n"
                    )
                }
            }
        })
    };

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/extensions",
        json!({
            "ext-a": extension_files("ext-a"),
            "ext-b": extension_files("ext-b"),
            "ext-c": extension_files("ext-c"),
        }),
    )
    .await;

    let store = cx.update(|cx| {
        HeadlessExtensionStore::new(
            fs.clone(),
            FakeHttpClient::with_200_response(),
            PathBuf::from("/extensions"),
            Arc::new(ExtensionHostProxy::new()),
            managed_resources(cx),
            cx,
        )
    });

    let extension = |id: &str| ExtensionVersion {
        id: id.to_string(),
        version: "1.0.0".to_string(),
        dev: false,
        content_fingerprint: None,
    };

    store
        .update(cx, |store, cx| {
            store.sync_extensions(
                vec![extension("ext-a"), extension("ext-b"), extension("ext-c")],
                cx,
            )
        })
        .await
        .unwrap();

    fs.set_remove_dir_error("/extensions/ext-a", "simulated removal failure".to_string());
    fs.set_remove_dir_error("/extensions/ext-c", "simulated removal failure".to_string());
    store
        .update(cx, |store, cx| {
            store.sync_extensions(vec![extension("ext-b")], cx)
        })
        .await
        .unwrap();
    store.read_with(cx, |store, _cx| {
        assert_eq!(
            store.loaded_extensions.keys().cloned().collect::<Vec<_>>(),
            vec![Arc::<str>::from("ext-b")],
            "failed removals should still evict the extensions"
        );
    });
    assert!(
        fs.is_dir(Path::new("/extensions/ext-a")).await,
        "a failed removal should leave the files on disk"
    );

    let missing = store
        .update(cx, |store, cx| {
            store.sync_extensions(vec![extension("ext-b"), extension("ext-c")], cx)
        })
        .await
        .unwrap();
    assert_eq!(
        missing.len(),
        0,
        "an extension pending removal that the client re-requests should be reloaded from the intact files instead"
    );
    store.read_with(cx, |store, _cx| {
        let mut ids = store.loaded_extensions.keys().cloned().collect::<Vec<_>>();
        ids.sort();
        assert_eq!(
            ids,
            vec![Arc::<str>::from("ext-b"), Arc::<str>::from("ext-c")]
        );
    });
    assert!(
        fs.is_dir(Path::new("/extensions/ext-a")).await,
        "a removal that keeps failing should keep the files on disk"
    );

    fs.clear_remove_dir_error("/extensions/ext-a");
    store
        .update(cx, |store, cx| {
            store.sync_extensions(vec![extension("ext-b"), extension("ext-c")], cx)
        })
        .await
        .unwrap();
    assert!(
        !fs.is_dir(Path::new("/extensions/ext-a")).await,
        "a later sync should retry and complete the failed removal"
    );
}

#[gpui::test]
async fn test_index_change_without_remote_relevant_extensions_does_not_sync(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    let (store, fs) = create_extension_store(cx);

    let (opts, _counter, sync_count) = setup_mock_remote(cx, server_cx);
    let client = RemoteClient::connect_mock(opts, cx).await;

    store.update(cx, |store, cx| {
        store.register_remote_client(client.clone(), cx)
    });
    cx.run_until_parked();
    assert_eq!(sync_count.load(Ordering::SeqCst), 1);

    fs.insert_tree(
        "/extensions/installed/plain-ext",
        json!({
            "extension.toml": "id = \"plain-ext\"\nname = \"plain-ext\"\nversion = \"1.0.0\"\nschema_version = 1\n",
        }),
    )
    .await;
    store.update(cx, |store, cx| drop(store.reload(None, cx)));
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        1,
        "an index change that does not affect remote-synced extensions should not trigger a sync"
    );

    insert_remote_relevant_extension(&fs, "sync-ext").await;
    store.update(cx, |store, cx| drop(store.reload(None, cx)));
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    cx.run_until_parked();
    assert_eq!(
        sync_count.load(Ordering::SeqCst),
        2,
        "an index change that affects remote-synced extensions should trigger a sync"
    );
}

#[gpui::test]
async fn test_uninstalling_extension_restores_surviving_extensions_language(
    cx: &mut TestAppContext,
) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    let language_registry = Arc::new(LanguageRegistry::test(cx.executor()));
    let proxy = Arc::new(ExtensionHostProxy::new());
    language_extension::init(LspAccess::Noop, proxy.clone(), language_registry.clone());

    insert_language_extension(&fs, "ext-a", "Shared", "shared-a").await;
    insert_language_extension(&fs, "ext-b", "Shared", "shared-b").await;

    let store = create_extension_store_with(fs.clone(), proxy, cx);
    assert_eq!(
        language_registry.language_name_for_extension("shared-b"),
        Some(LanguageName::new("Shared")),
        "the extension scanned last should own the language in the index"
    );

    fs.remove_dir(
        Path::new("/extensions/installed/ext-b"),
        RemoveOptions {
            recursive: true,
            ignore_if_not_exists: false,
        },
    )
    .await
    .unwrap();
    store.update(cx, |store, cx| drop(store.reload(None, cx)));
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    cx.run_until_parked();

    assert_eq!(
        language_registry.language_name_for_extension("shared-a"),
        Some(LanguageName::new("Shared")),
        "uninstalling the owning extension should re-register the language from the surviving extension"
    );
    assert_eq!(
        language_registry.language_name_for_extension("shared-b"),
        None,
        "the uninstalled extension's language config should be gone"
    );
}

#[gpui::test]
async fn test_extension_reload_removes_dropped_semantic_token_rules(cx: &mut TestAppContext) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    let language_registry = Arc::new(LanguageRegistry::test(cx.executor()));
    let proxy = Arc::new(ExtensionHostProxy::new());
    language_extension::init(LspAccess::Noop, proxy.clone(), language_registry.clone());
    insert_language_extension(&fs, "ext-a", "Shared", "shared").await;
    fs.insert_tree(
        "/extensions/installed/ext-a/languages/lang",
        json!({ "semantic_token_rules.json": "[]" }),
    )
    .await;
    let store = create_extension_store_with(fs.clone(), proxy, cx);
    cx.update(|cx| {
        assert!(
            cx.global::<SettingsStore>()
                .language_semantic_token_rules("Shared")
                .is_some()
        );
    });

    fs.remove_file(
        Path::new("/extensions/installed/ext-a/languages/lang/semantic_token_rules.json"),
        RemoveOptions {
            recursive: false,
            ignore_if_not_exists: false,
        },
    )
    .await
    .unwrap();
    store.update(cx, |store, cx| drop(store.reload(Some("ext-a".into()), cx)));
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    cx.run_until_parked();

    assert_eq!(
        language_registry.language_name_for_extension("shared"),
        Some(LanguageName::new("Shared")),
    );
    cx.update(|cx| {
        assert!(
            cx.global::<SettingsStore>()
                .language_semantic_token_rules("Shared")
                .is_none()
        );
    });
}

#[gpui::test]
async fn test_rejected_readded_language_keeps_native_semantic_token_rules(cx: &mut TestAppContext) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    let language_registry = Arc::new(LanguageRegistry::test(cx.executor()));
    let proxy = Arc::new(ExtensionHostProxy::new());
    language_extension::init(LspAccess::Noop, proxy.clone(), language_registry.clone());

    language_registry.register_test_language(LanguageConfig {
        name: LanguageName::new("Shared"),
        matcher: Arc::new(LanguageMatcher {
            path_suffixes: vec!["builtin".into()],
            ..LanguageMatcher::default()
        }),
        ..LanguageConfig::default()
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, _cx| {
            store.set_language_semantic_token_rules(
                "Shared".into(),
                settings::SemanticTokenRules::default(),
            );
        });
    });
    insert_language_extension(&fs, "ext-a", "Shared", "shadowed-a").await;
    insert_language_extension(&fs, "ext-b", "Shared", "shadowed-b").await;
    let store = create_extension_store_with(fs.clone(), proxy, cx);

    fs.remove_dir(
        Path::new("/extensions/installed/ext-b"),
        RemoveOptions {
            recursive: true,
            ignore_if_not_exists: false,
        },
    )
    .await
    .unwrap();
    store.update(cx, |store, cx| drop(store.reload(None, cx)));
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    cx.run_until_parked();

    assert_eq!(
        language_registry.language_name_for_extension("builtin"),
        Some(LanguageName::new("Shared")),
    );
    cx.update(|cx| {
        assert!(
            cx.global::<SettingsStore>()
                .language_semantic_token_rules("Shared")
                .is_some(),
            "re-adding a language that a native language shadows must keep the native rules"
        );
    });
}

#[gpui::test]
async fn test_extension_cannot_shadow_language_registered_outside_extensions(
    cx: &mut TestAppContext,
) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    let language_registry = Arc::new(LanguageRegistry::test(cx.executor()));
    let proxy = Arc::new(ExtensionHostProxy::new());
    language_extension::init(LspAccess::Noop, proxy.clone(), language_registry.clone());

    language_registry.register_test_language(LanguageConfig {
        name: LanguageName::new("Shared"),
        matcher: Arc::new(LanguageMatcher {
            path_suffixes: vec!["builtin".into()],
            ..LanguageMatcher::default()
        }),
        ..LanguageConfig::default()
    });

    let store = create_extension_store_with(fs.clone(), proxy, cx);

    insert_language_extension(&fs, "ext-a", "Shared", "shadowed").await;
    store.update(cx, |store, cx| drop(store.reload(None, cx)));
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    cx.run_until_parked();

    assert_eq!(
        language_registry.language_name_for_extension("builtin"),
        Some(LanguageName::new("Shared")),
        "an extension must not replace a language registered outside of extensions"
    );
    assert_eq!(
        language_registry.language_name_for_extension("shadowed"),
        None,
        "the shadowing extension's language config should not be registered"
    );

    fs.remove_dir(
        Path::new("/extensions/installed/ext-a"),
        RemoveOptions {
            recursive: true,
            ignore_if_not_exists: false,
        },
    )
    .await
    .unwrap();
    store.update(cx, |store, cx| drop(store.reload(None, cx)));
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    cx.run_until_parked();

    assert_eq!(
        language_registry.language_name_for_extension("builtin"),
        Some(LanguageName::new("Shared")),
        "uninstalling the shadowing extension must not remove the language it never registered"
    );
}

#[gpui::test]
async fn test_headless_extension_cannot_shadow_language_registered_outside_extensions(
    cx: &mut TestAppContext,
) {
    init_test(cx);

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/extensions/ext-a",
        json!({
            "extension.toml": r#"
id = "ext-a"
name = "ext-a"
version = "1.0.0"
schema_version = 1
languages = ["languages/shared"]
"#,
            "languages": {
                "shared": {
                    "config.toml": "name = \"Shared\"\npath_suffixes = [\"shadowed\"]\n"
                }
            }
        }),
    )
    .await;

    let language_registry = Arc::new(LanguageRegistry::test(cx.executor()));
    let proxy = Arc::new(ExtensionHostProxy::new());
    language_extension::init(LspAccess::Noop, proxy.clone(), language_registry.clone());

    language_registry.register_test_language(LanguageConfig {
        name: LanguageName::new("Shared"),
        matcher: Arc::new(LanguageMatcher {
            path_suffixes: vec!["builtin".into()],
            ..LanguageMatcher::default()
        }),
        ..LanguageConfig::default()
    });

    let store = cx.update(|cx| {
        HeadlessExtensionStore::new(
            fs.clone(),
            FakeHttpClient::with_200_response(),
            PathBuf::from("/extensions"),
            proxy,
            managed_resources(cx),
            cx,
        )
    });

    let extension = || {
        vec![ExtensionVersion {
            id: "ext-a".to_string(),
            version: "1.0.0".to_string(),
            dev: false,
            content_fingerprint: None,
        }]
    };

    store
        .update(cx, |store, cx| store.sync_extensions(extension(), cx))
        .await
        .unwrap();
    assert_eq!(
        language_registry.language_name_for_extension("builtin"),
        Some(LanguageName::new("Shared")),
        "an extension must not replace a language registered outside of extensions"
    );
    assert_eq!(
        language_registry.language_name_for_extension("shadowed"),
        None,
        "the shadowing extension's language config should not be registered"
    );

    store
        .update(cx, |store, cx| store.sync_extensions(Vec::new(), cx))
        .await
        .unwrap();
    assert_eq!(
        language_registry.language_name_for_extension("builtin"),
        Some(LanguageName::new("Shared")),
        "unloading the shadowing extension must not remove the language it never registered"
    );
}

#[gpui::test]
async fn test_hash_directory_contents_hashes_symlinks_by_target(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/targets",
        json!({
            "target-1": "one",
            "target-2": "two",
        }),
    )
    .await;
    fs.insert_tree(
        "/dir",
        json!({
            "file.txt": "contents",
        }),
    )
    .await;
    fs.insert_symlink("/dir/link", PathBuf::from("/targets/target-1"))
        .await;

    let fs_trait_object = fs.clone() as Arc<dyn Fs>;
    let first = hash_directory_contents(&fs_trait_object, Path::new("/dir"))
        .await
        .unwrap();
    let second = hash_directory_contents(&fs_trait_object, Path::new("/dir"))
        .await
        .unwrap();
    assert_eq!(
        first, second,
        "fingerprinting a directory containing a symlink should be deterministic"
    );

    fs.insert_symlink("/dir/link", PathBuf::from("/targets/target-2"))
        .await;
    let third = hash_directory_contents(&fs_trait_object, Path::new("/dir"))
        .await
        .unwrap();
    assert_ne!(
        first, third,
        "changing a symlink's target should change the fingerprint"
    );
}

struct SyncRequestCounter {
    sync_count: Arc<AtomicUsize>,
    failures_remaining: usize,
    installed_fingerprints: HashMap<String, Option<u64>>,
}

fn setup_mock_remote(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) -> (
    RemoteConnectionOptions,
    Entity<SyncRequestCounter>,
    Arc<AtomicUsize>,
) {
    setup_mock_remote_with_failures(cx, server_cx, 0)
}

fn setup_mock_remote_with_failures(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
    failures: usize,
) -> (
    RemoteConnectionOptions,
    Entity<SyncRequestCounter>,
    Arc<AtomicUsize>,
) {
    let sync_count = Arc::new(AtomicUsize::new(0));
    let counter = server_cx.new(|_| SyncRequestCounter {
        sync_count: sync_count.clone(),
        failures_remaining: failures,
        installed_fingerprints: HashMap::default(),
    });
    let (opts, server_client, _) = RemoteClient::fake_server(cx, server_cx);
    register_server_handlers(&server_client, counter.clone());
    (opts, counter, sync_count)
}

fn setup_mock_remote_with_install_failures(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
    failures: usize,
) -> (
    RemoteConnectionOptions,
    Entity<SyncRequestCounter>,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    let sync_count = Arc::new(AtomicUsize::new(0));
    let install_count = Arc::new(AtomicUsize::new(0));
    let counter = server_cx.new(|_| SyncRequestCounter {
        sync_count: sync_count.clone(),
        failures_remaining: failures,
        installed_fingerprints: HashMap::default(),
    });
    let (opts, server_client, _) = RemoteClient::fake_server(cx, server_cx);
    register_ping_handler(&server_client, &counter);
    register_sync_handler(
        &server_client,
        &counter,
        SyncHandlerBehavior {
            fail_from_counter: false,
            echo_missing_extensions: true,
        },
    );
    server_client.add_request_handler::<proto::InstallExtension, SyncRequestCounter, _, _>(
        counter.downgrade(),
        {
            let install_count = install_count.clone();
            move |counter, _envelope: TypedEnvelope<proto::InstallExtension>, mut cx| {
                let install_count = install_count.clone();
                async move {
                    install_count.fetch_add(1, Ordering::SeqCst);
                    let should_fail = counter.update(&mut cx, |counter, _cx| {
                        if counter.failures_remaining > 0 {
                            counter.failures_remaining -= 1;
                            true
                        } else {
                            false
                        }
                    });
                    anyhow::ensure!(!should_fail, "simulated install failure");
                    Ok(proto::Ack {})
                }
            }
        },
    );
    (opts, counter, sync_count, install_count)
}

fn setup_mock_remote_tracking_fingerprints(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) -> (
    RemoteConnectionOptions,
    Entity<SyncRequestCounter>,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    let sync_count = Arc::new(AtomicUsize::new(0));
    let install_count = Arc::new(AtomicUsize::new(0));
    let counter = server_cx.new(|_| SyncRequestCounter {
        sync_count: sync_count.clone(),
        failures_remaining: 0,
        installed_fingerprints: HashMap::default(),
    });
    let (opts, server_client, _) = RemoteClient::fake_server(cx, server_cx);
    register_ping_handler(&server_client, &counter);
    server_client.add_request_handler::<proto::SyncExtensions, SyncRequestCounter, _, _>(
        counter.downgrade(),
        |counter, envelope: TypedEnvelope<proto::SyncExtensions>, mut cx| async move {
            let missing_extensions = counter.update(&mut cx, |counter, _cx| {
                counter.sync_count.fetch_add(1, Ordering::SeqCst);
                envelope
                    .payload
                    .extensions
                    .into_iter()
                    .filter(|extension| {
                        let installed = counter
                            .installed_fingerprints
                            .get(&extension.id)
                            .copied()
                            .flatten();
                        extension.content_fingerprint.is_none()
                            || installed != extension.content_fingerprint
                    })
                    .collect()
            });
            Ok(proto::SyncExtensionsResponse {
                missing_extensions,
                tmp_dir: "/remote-tmp".to_string(),
            })
        },
    );
    server_client.add_request_handler::<proto::InstallExtension, SyncRequestCounter, _, _>(
        counter.downgrade(),
        {
            let install_count = install_count.clone();
            move |counter, envelope: TypedEnvelope<proto::InstallExtension>, mut cx| {
                let install_count = install_count.clone();
                async move {
                    install_count.fetch_add(1, Ordering::SeqCst);
                    if let Some(extension) = envelope.payload.extension {
                        counter.update(&mut cx, |counter, _cx| {
                            counter
                                .installed_fingerprints
                                .insert(extension.id, extension.content_fingerprint);
                        });
                    }
                    Ok(proto::Ack {})
                }
            }
        },
    );
    (opts, counter, sync_count, install_count)
}

fn setup_mock_remote_hanging(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) -> (
    RemoteConnectionOptions,
    Entity<SyncRequestCounter>,
    Arc<AtomicUsize>,
) {
    let sync_count = Arc::new(AtomicUsize::new(0));
    let counter = server_cx.new(|_| SyncRequestCounter {
        sync_count: sync_count.clone(),
        failures_remaining: 0,
        installed_fingerprints: HashMap::default(),
    });
    let (opts, server_client, _) = RemoteClient::fake_server(cx, server_cx);
    register_ping_handler(&server_client, &counter);
    server_client.add_request_handler::<proto::SyncExtensions, SyncRequestCounter, _, _>(
        counter.downgrade(),
        |counter, _envelope: TypedEnvelope<proto::SyncExtensions>, mut cx| async move {
            counter.update(&mut cx, |counter, _cx| {
                counter.sync_count.fetch_add(1, Ordering::SeqCst)
            });
            drop(counter);
            futures::future::pending::<()>().await;
            Ok(proto::SyncExtensionsResponse {
                missing_extensions: Vec::new(),
                tmp_dir: String::new(),
            })
        },
    );
    (opts, counter, sync_count)
}

fn register_ping_handler(server_client: &AnyProtoClient, counter: &Entity<SyncRequestCounter>) {
    server_client.add_request_handler::<proto::Ping, SyncRequestCounter, _, _>(
        counter.downgrade(),
        |_counter, _envelope: TypedEnvelope<proto::Ping>, _cx| async move { Ok(proto::Ack {}) },
    );
}

fn register_server_handlers(server_client: &AnyProtoClient, counter: Entity<SyncRequestCounter>) {
    register_ping_handler(server_client, &counter);
    register_sync_handler(
        server_client,
        &counter,
        SyncHandlerBehavior {
            fail_from_counter: true,
            echo_missing_extensions: false,
        },
    );
}

#[derive(Clone, Copy)]
struct SyncHandlerBehavior {
    fail_from_counter: bool,
    echo_missing_extensions: bool,
}

fn register_sync_handler(
    server_client: &AnyProtoClient,
    counter: &Entity<SyncRequestCounter>,
    behavior: SyncHandlerBehavior,
) {
    server_client.add_request_handler::<proto::SyncExtensions, SyncRequestCounter, _, _>(
        counter.downgrade(),
        move |counter, envelope: TypedEnvelope<proto::SyncExtensions>, mut cx| async move {
            let should_fail = counter.update(&mut cx, |counter, _cx| {
                counter.sync_count.fetch_add(1, Ordering::SeqCst);
                if behavior.fail_from_counter && counter.failures_remaining > 0 {
                    counter.failures_remaining -= 1;
                    true
                } else {
                    false
                }
            });
            anyhow::ensure!(!should_fail, "simulated sync failure");
            Ok(proto::SyncExtensionsResponse {
                missing_extensions: if behavior.echo_missing_extensions {
                    envelope.payload.extensions
                } else {
                    Vec::new()
                },
                tmp_dir: "/remote-tmp".to_string(),
            })
        },
    );
}

fn create_extension_store(cx: &mut TestAppContext) -> (Entity<ExtensionStore>, Arc<FakeFs>) {
    let fs = FakeFs::new(cx.executor());
    let store = create_extension_store_with(fs.clone(), Arc::new(ExtensionHostProxy::new()), cx);
    (store, fs)
}

fn insert_remote_sync_index_entry(store: &Entity<ExtensionStore>, cx: &mut TestAppContext) {
    store.update(cx, |store, _cx| {
        store.extension_index.extensions.insert(
            Arc::from("foo-lsp"),
            remote_sync_entry(
                "foo-lsp",
                r#"
                [language_servers.foo]
                language = "Foo"
                "#,
            ),
        );
    });
}

fn advance_through_sync_backoff(cx: &mut TestAppContext) {
    for attempts in 0..8 {
        cx.executor()
            .advance_clock(remote_sync_retry_delay(attempts));
        cx.run_until_parked();
    }
}

fn create_extension_store_with(
    fs: Arc<FakeFs>,
    proxy: Arc<ExtensionHostProxy>,
    cx: &mut TestAppContext,
) -> Entity<ExtensionStore> {
    let http_client = FakeHttpClient::with_200_response();

    let store = cx.new(|cx| {
        ExtensionStore::new(
            PathBuf::from("/extensions"),
            None,
            proxy,
            fs,
            http_client.clone(),
            http_client,
            None,
            managed_resources(cx),
            cx,
        )
    });
    cx.run_until_parked();
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    cx.run_until_parked();

    store
}

async fn insert_remote_relevant_extension(fs: &Arc<FakeFs>, id: &str) {
    fs.insert_tree(
        format!("/extensions/installed/{id}"),
        json!({
            "extension.toml": format!(
                "id = \"{id}\"\nname = \"{id}\"\nversion = \"1.0.0\"\nschema_version = 1\n\n[language_servers.{id}-lsp]\nlanguage = \"{id}-lang\"\n"
            ),
        }),
    )
    .await;
}

async fn insert_language_extension(fs: &Arc<FakeFs>, id: &str, language: &str, suffix: &str) {
    fs.insert_tree(
        format!("/extensions/installed/{id}"),
        json!({
            "extension.toml": format!(
                "id = \"{id}\"\nname = \"{id}\"\nversion = \"1.0.0\"\nschema_version = 1\nlanguages = [\"languages/lang\"]\n"
            ),
            "languages": {
                "lang": {
                    "config.toml": format!(
                        "name = \"{language}\"\npath_suffixes = [\"{suffix}\"]\n"
                    )
                }
            }
        }),
    )
    .await;
}

struct FakeExtension;

#[async_trait]
impl Extension for FakeExtension {
    fn manifest(&self) -> Arc<ExtensionManifest> {
        Arc::new(ExtensionManifest {
            id: "fake-extension".into(),
            name: "Fake Extension".to_string(),
            version: "1.0.0".into(),
            schema_version: SchemaVersion(1),
            description: None,
            repository: None,
            authors: Vec::new(),
            lib: LibManifestEntry::default(),
            themes: Vec::new(),
            icon_themes: Vec::new(),
            languages: Vec::new(),
            grammars: BTreeMap::default(),
            language_servers: BTreeMap::default(),
            context_servers: BTreeMap::default(),
            slash_commands: BTreeMap::default(),
            snippets: None,
            capabilities: Vec::new(),
            debug_adapters: BTreeMap::default(),
            debug_locators: BTreeMap::default(),
            language_model_providers: BTreeMap::default(),
        })
    }

    fn work_dir(&self) -> Arc<Path> {
        Arc::from(Path::new("/fake-extension-work-dir"))
    }

    async fn language_server_command(
        &self,
        _language_server_id: LanguageServerName,
        _language_name: LanguageName,
        _worktree: Arc<dyn WorktreeDelegate>,
        _language_server_status_source: EntityId,
    ) -> anyhow::Result<Command> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn language_server_initialization_options(
        &self,
        _language_server_id: LanguageServerName,
        _language_name: LanguageName,
        _worktree: Arc<dyn WorktreeDelegate>,
        _language_server_status_source: EntityId,
    ) -> anyhow::Result<Option<String>> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn language_server_workspace_configuration(
        &self,
        _language_server_id: LanguageServerName,
        _worktree: Arc<dyn WorktreeDelegate>,
        _language_server_status_source: EntityId,
    ) -> anyhow::Result<Option<String>> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn language_server_initialization_options_schema(
        &self,
        _language_server_id: LanguageServerName,
        _worktree: Arc<dyn WorktreeDelegate>,
        _language_server_status_source: EntityId,
    ) -> anyhow::Result<Option<String>> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn language_server_workspace_configuration_schema(
        &self,
        _language_server_id: LanguageServerName,
        _worktree: Arc<dyn WorktreeDelegate>,
        _language_server_status_source: EntityId,
    ) -> anyhow::Result<Option<String>> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn language_server_additional_initialization_options(
        &self,
        _language_server_id: LanguageServerName,
        _target_language_server_id: LanguageServerName,
        _worktree: Arc<dyn WorktreeDelegate>,
        _language_server_status_source: EntityId,
    ) -> anyhow::Result<Option<String>> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn language_server_additional_workspace_configuration(
        &self,
        _language_server_id: LanguageServerName,
        _target_language_server_id: LanguageServerName,
        _worktree: Arc<dyn WorktreeDelegate>,
        _language_server_status_source: EntityId,
    ) -> anyhow::Result<Option<String>> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn labels_for_completions(
        &self,
        _language_server_id: LanguageServerName,
        _completions: Vec<Completion>,
    ) -> anyhow::Result<Vec<Option<CodeLabel>>> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn labels_for_symbols(
        &self,
        _language_server_id: LanguageServerName,
        _symbols: Vec<Symbol>,
    ) -> anyhow::Result<Vec<Option<CodeLabel>>> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn complete_slash_command_argument(
        &self,
        _command: SlashCommand,
        _arguments: Vec<String>,
    ) -> anyhow::Result<Vec<SlashCommandArgumentCompletion>> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn run_slash_command(
        &self,
        _command: SlashCommand,
        _arguments: Vec<String>,
        _worktree: Option<Arc<dyn WorktreeDelegate>>,
    ) -> anyhow::Result<SlashCommandOutput> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn context_server_command(
        &self,
        _context_server_id: Arc<str>,
        _project: Arc<dyn ProjectDelegate>,
    ) -> anyhow::Result<Command> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn context_server_configuration(
        &self,
        _context_server_id: Arc<str>,
        _project: Arc<dyn ProjectDelegate>,
    ) -> anyhow::Result<Option<ContextServerConfiguration>> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn suggest_docs_packages(&self, _provider: Arc<str>) -> anyhow::Result<Vec<String>> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn index_docs(
        &self,
        _provider: Arc<str>,
        _package_name: Arc<str>,
        _kv_store: Arc<dyn KeyValueStoreDelegate>,
    ) -> anyhow::Result<()> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn get_dap_binary(
        &self,
        _dap_name: Arc<str>,
        _config: DebugTaskDefinition,
        _user_installed_path: Option<PathBuf>,
        _worktree: Arc<dyn WorktreeDelegate>,
    ) -> anyhow::Result<DebugAdapterBinary> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn dap_request_kind(
        &self,
        _dap_name: Arc<str>,
        _config: serde_json::Value,
    ) -> anyhow::Result<StartDebuggingRequestArgumentsRequest> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn dap_config_to_scenario(
        &self,
        _config: ZedDebugConfig,
    ) -> anyhow::Result<DebugScenario> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn dap_locator_create_scenario(
        &self,
        _locator_name: String,
        _build_config_template: BuildTaskTemplate,
        _resolved_label: String,
        _debug_adapter_name: String,
    ) -> anyhow::Result<Option<DebugScenario>> {
        anyhow::bail!("not supported by FakeExtension")
    }

    async fn run_dap_locator(
        &self,
        _locator_name: String,
        _config: SpawnInTerminal,
    ) -> anyhow::Result<DebugRequest> {
        anyhow::bail!("not supported by FakeExtension")
    }
}

async fn packaged_extension_archive(id: &str, version: &str, extra_manifest: &str) -> Vec<u8> {
    let manifest = format!(
        "id = \"{id}\"\nname = \"{id}\"\nversion = \"{version}\"\nschema_version = 1\n{extra_manifest}"
    );
    let mut bytes = Vec::<u8>::new();
    let mut archive = async_tar::Builder::new(&mut bytes);
    let mut header = async_tar::Header::new_gnu();
    header.set_size(manifest.len() as u64);
    header.set_mode(0o644);
    archive
        .append_data(&mut header, "extension.toml", manifest.as_bytes())
        .await
        .unwrap();
    archive.into_inner().await.unwrap();
    let mut gzipped_bytes = Vec::new();
    let mut encoder = GzipEncoder::new(BufReader::new(bytes.as_slice()));
    encoder.read_to_end(&mut gzipped_bytes).await.unwrap();
    gzipped_bytes
}

#[gpui::test]
async fn test_install_from_static_registry_and_archive_url(cx: &mut TestAppContext) {
    use crate::registry::InstallOrigin;
    use sha2::{Digest as _, Sha256};

    init_test(cx);
    // Archives are unpacked on the real filesystem.
    cx.executor().allow_parking();

    const INDEX_URL: &str = "https://registry.example/index.json";
    const GOOD_ARCHIVE_URL: &str = "https://registry.example/good-0.2.0.tar.gz";
    const BAD_ARCHIVE_URL: &str = "https://registry.example/tampered-0.1.0.tar.gz";
    const LOOSE_ARCHIVE_URL: &str = "https://elsewhere.example/loose.tar.gz";
    const FUTURE_ARCHIVE_URL: &str = "https://elsewhere.example/future.tar.gz";

    let good_archive = packaged_extension_archive("good", "0.2.0", "").await;
    let tampered_archive = packaged_extension_archive("tampered", "0.1.0", "").await;
    let loose_archive =
        packaged_extension_archive("loose", "1.0.0", "requires = [\"lathe\"]\n").await;
    let future_archive =
        packaged_extension_archive("future", "1.0.0", "requires = [\"lathe-api-99\"]\n").await;
    let good_sha256 = format!("{:x}", Sha256::digest(&good_archive));
    let tampered_listed_sha256 = format!("{:x}", Sha256::digest(b"something else"));

    let index = json!({
        "schema": 1,
        "extensions": [
            {
                "id": "good",
                "name": "Good",
                "version": "0.2.0",
                "description": "A well-behaved extension",
                "repository": "https://github.com/example/good",
                "schema_version": 1,
                "provides": ["themes"],
                "download_url": GOOD_ARCHIVE_URL,
                "sha256": good_sha256,
                "published_at": "2026-11-05T00:00:00Z"
            },
            {
                "id": "tampered",
                "name": "Tampered",
                "version": "0.1.0",
                "repository": "https://github.com/example/tampered",
                "schema_version": 1,
                "download_url": BAD_ARCHIVE_URL,
                "sha256": tampered_listed_sha256,
                "published_at": "2026-11-05T00:00:00Z"
            }
        ]
    })
    .to_string();

    let http_client = FakeHttpClient::create(move |request| {
        let index = index.clone();
        let good_archive = good_archive.clone();
        let tampered_archive = tampered_archive.clone();
        let loose_archive = loose_archive.clone();
        let future_archive = future_archive.clone();
        async move {
            let body = match request.uri().to_string().as_str() {
                INDEX_URL => index.into_bytes(),
                GOOD_ARCHIVE_URL => good_archive,
                BAD_ARCHIVE_URL => tampered_archive,
                LOOSE_ARCHIVE_URL => loose_archive,
                FUTURE_ARCHIVE_URL => future_archive,
                // Includes the Zed API, so this also covers a registry staying
                // usable while the Zed API is unreachable.
                _ => return Ok(Response::builder().status(404).body("not found".into())?),
            };
            Ok(Response::new(body.into()))
        }
    });

    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.extension.extension_registries = Some(vec![INDEX_URL.to_string()]);
            });
        });
    });

    let extensions_tree = TempTree::new(json!({ "installed": {}, "work": {} }));
    let extensions_dir = extensions_tree.path().canonicalize().unwrap();
    let fs = RealFs::new(None, cx.executor());
    let store = cx.new(|cx| {
        ExtensionStore::new(
            extensions_dir.clone(),
            None,
            Arc::new(ExtensionHostProxy::new()),
            fs.clone(),
            http_client.clone(),
            http_client.clone(),
            None,
            managed_resources(cx),
            cx,
        )
    });
    settle_reload(&store, cx).await;

    let listed = store
        .update(cx, |store, cx| store.fetch_extensions(None, None, cx))
        .await
        .expect("registry listing should succeed even though the Zed API fails");
    let listed_ids = listed
        .iter()
        .map(|extension| extension.id.as_ref())
        .collect::<Vec<_>>();
    assert_eq!(listed_ids, vec!["good", "tampered"]);

    let filtered = store
        .update(cx, |store, cx| {
            store.fetch_extensions(Some("well-behaved"), None, cx)
        })
        .await
        .unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].id.as_ref(), "good");

    let install = store.update(cx, |store, cx| {
        store.install_or_upgrade_extension(
            "good".into(),
            "0.2.0".into(),
            crate::ExtensionOperation::Install,
            cx,
        )
    });
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    install
        .await
        .expect("installing from the registry should succeed");
    settle_reload(&store, cx).await;

    let install = store.update(cx, |store, cx| {
        store.install_or_upgrade_extension(
            "tampered".into(),
            "0.1.0".into(),
            crate::ExtensionOperation::Install,
            cx,
        )
    });
    let error = install
        .await
        .expect_err("a checksum mismatch should fail the install");
    assert!(
        format!("{error:#}").contains("checksum mismatch"),
        "unexpected error: {error:#}"
    );

    let install = store.update(cx, |store, cx| {
        store.install_extension_from_archive_url(LOOSE_ARCHIVE_URL.parse().unwrap(), cx)
    });
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    let installed_id = install.await.expect("archive URL install should succeed");
    assert_eq!(installed_id.as_ref(), "loose");

    let install = store.update(cx, |store, cx| {
        store.install_extension_from_archive_url(FUTURE_ARCHIVE_URL.parse().unwrap(), cx)
    });
    let error = install
        .await
        .expect_err("an unsupported requirement should fail the install");
    assert!(
        format!("{error:#}").contains("lathe-api-99"),
        "unexpected error: {error:#}"
    );
    settle_reload(&store, cx).await;

    store.read_with(cx, |store, _| {
        let installed = store
            .extension_index
            .extensions
            .keys()
            .map(|id| id.as_ref())
            .collect::<Vec<_>>();
        assert_eq!(installed, vec!["good", "loose"]);
        assert_eq!(
            store.install_origins.get("good"),
            InstallOrigin::Registry {
                index_url: INDEX_URL.into()
            }
        );
        assert_eq!(
            store.install_origins.get("loose"),
            InstallOrigin::ArchiveUrl {
                url: LOOSE_ARCHIVE_URL.into()
            }
        );
        assert!(store.is_lathe_only("loose"));
        assert!(!store.is_lathe_only("good"));
    });

    let persisted =
        crate::registry::InstallOrigins::load(fs.as_ref(), &extensions_dir.join("origins.json"))
            .await;
    assert_eq!(persisted.extensions.len(), 2);

    let uninstall = store.update(cx, |store, cx| store.uninstall_extension("good".into(), cx));
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    uninstall.await.unwrap();
    settle_reload(&store, cx).await;
    store.read_with(cx, |store, _| {
        assert_eq!(store.install_origins.get("good"), InstallOrigin::ZedApi);
        assert!(!store.extension_index.extensions.contains_key("good"));
    });
}

async fn settle_reload(store: &Entity<ExtensionStore>, cx: &mut TestAppContext) {
    let reload = store.update(cx, |store, cx| store.reload(None, cx));
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    reload.await;
    cx.run_until_parked();
}

#[gpui::test]
fn test_extension_registries_default_survives_unrelated_user_settings(cx: &mut TestAppContext) {
    use crate::extension_settings::ExtensionSettings;
    use settings::Settings as _;

    cx.update(|cx| {
        let mut store = SettingsStore::new(cx, &settings::default_settings());
        store
            .set_user_settings(r#"{ "suggest_extensions": false }"#, cx)
            .result()
            .unwrap();
        cx.set_global(store);
        ExtensionSettings::register(cx);

        let registries = &ExtensionSettings::get_global(cx).extension_registries;
        assert_eq!(
            registries
                .iter()
                .map(|url| url.as_ref())
                .collect::<Vec<_>>(),
            vec!["https://updates.lathe-ide.com/extensions/index.json"]
        );

        cx.update_global::<SettingsStore, _>(|store, cx| {
            store
                .set_user_settings(r#"{ "extension_registries": [] }"#, cx)
                .result()
                .unwrap();
        });
        assert!(
            ExtensionSettings::get_global(cx)
                .extension_registries
                .is_empty(),
            "an explicit empty list turns the default off"
        );
    });
}

#[gpui::test]
async fn test_lathe_extension_commands(cx: &mut TestAppContext) {
    init_test(cx);
    cx.executor().allow_parking();

    let (store, _extensions_dir) = install_lathe_test_extension("test-lathe-extension", cx).await;

    let commands = store.read_with(cx, |store, _| {
        store
            .lathe_commands()
            .map(|(manifest, command)| {
                (
                    manifest.id.to_string(),
                    command.id.to_string(),
                    command.title.to_string(),
                )
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(
        commands,
        vec![
            (
                "test-lathe-extension".to_string(),
                "count-runs".to_string(),
                "Count Runs".to_string()
            ),
            (
                "test-lathe-extension".to_string(),
                "always-fails".to_string(),
                "Always Fails".to_string()
            ),
            (
                "test-lathe-extension".to_string(),
                "upcase-selections".to_string(),
                "Upcase Selections".to_string()
            ),
            (
                "test-lathe-extension".to_string(),
                "ask".to_string(),
                "Ask".to_string()
            ),
            (
                "test-lathe-extension".to_string(),
                "run-task".to_string(),
                "Run Task".to_string()
            ),
        ]
    );

    let run = |command: &'static str, cx: &mut TestAppContext| {
        store.update(cx, |store, cx| {
            store.run_lathe_command("test-lathe-extension", command.into(), None, None, cx)
        })
    };

    run("count-runs", cx).await.expect("first run succeeds");
    let error = run("count-runs", cx)
        .await
        .expect_err("guest state persists between calls");
    assert!(format!("{error:#}").contains("ran 2 times"), "{error:#}");

    let error = run("always-fails", cx).await.expect_err("guest error");
    assert!(
        format!("{error:#}").contains("this command always fails"),
        "{error:#}"
    );

    let error = run("not-registered", cx)
        .await
        .expect_err("unknown command");
    assert!(format!("{error:#}").contains("no command"), "{error:#}");

    let error = store
        .update(cx, |store, cx| {
            store.run_lathe_command("not-installed", "count-runs".into(), None, None, cx)
        })
        .await
        .expect_err("unknown extension");
    assert!(format!("{error:#}").contains("not installed"), "{error:#}");

    let error = run("upcase-selections", cx)
        .await
        .expect_err("no editor was passed");
    assert!(
        format!("{error:#}").contains("no active buffer"),
        "{error:#}"
    );

    assert!(
        store.read_with(cx, |store, _| store.is_lathe_only("test-lathe-extension")),
        "a dev-installed extension using the Lathe API is Lathe-only"
    );

    let capabilities = store.read_with(cx, |store, _| {
        store.lathe_capabilities("test-lathe-extension")
    });
    assert_eq!(
        capabilities.map(|capabilities| capabilities.iter().map(|c| c.name()).collect::<Vec<_>>()),
        Some(vec![
            "buffer:read",
            "buffer:write",
            "events:save",
            "events:change",
            "ui:status",
            "ui:prompt",
            "tasks:spawn"
        ])
    );

    let editor = Arc::new(FakeLatheEditor::new("héllo wörld", vec![0..6, 13..13]));
    store
        .update(cx, |store, cx| {
            store.run_lathe_command(
                "test-lathe-extension",
                "upcase-selections".into(),
                Some(editor.clone()),
                None,
                cx,
            )
        })
        .await
        .expect("upcase-selections succeeds against the fake editor");
    assert_eq!(editor.text(), ">HÉLLO wörld");
    assert_eq!(editor.edit_count(), 2, "the stale edit was rejected");

    let ui = Arc::new(FakeLatheUi::default());
    store.read_with(cx, |store, _| store.wasm_host.set_lathe_ui(ui.clone()));

    *ui.prompt_answer.lock() = Some("Ada".into());
    *ui.pick_answer.lock() = Some("blue".into());
    run("ask", cx).await.expect("ask succeeds");
    assert_eq!(
        *ui.notifications.lock(),
        vec!["Test Lathe Extension: Ada likes blue"]
    );
    assert_eq!(ui.last_pick_labels(), vec!["Red", "Blue"]);

    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|settings, cx| {
            settings.update_user_settings(cx, |content| {
                content
                    .project
                    .extension_settings
                    .insert("test-lathe-extension".into(), json!({ "mode": "strict" }));
            });
        });
    });
    let editor = Arc::new(FakeLatheEditor::new("abc", vec![0..0]));
    store
        .update(cx, |store, cx| {
            store.run_lathe_command(
                "test-lathe-extension",
                "run-task".into(),
                Some(editor.clone()),
                None,
                cx,
            )
        })
        .await
        .expect("run-task succeeds");
    let tasks = std::mem::take(&mut *ui.tasks.lock());
    assert_eq!(tasks.len(), 1, "the relative-cwd task was refused");
    let task = &tasks[0];
    assert_eq!(task.label, "Test Lathe Extension: echo");
    assert_eq!(task.command, "echo");
    assert_eq!(
        task.args,
        vec![
            "/project/dir/file.txt".to_string(),
            "/project".to_string(),
            r#"{"mode":"strict"}"#.to_string(),
        ]
    );
    assert_eq!(task.env, vec![("FROM".to_string(), "lathe".to_string())]);

    use crate::wasm_host::lathe::LatheBufferEvent;
    let dispatch = |event: LatheBufferEvent, text: &str, cx: &mut TestAppContext| {
        let buffer = Arc::new(FakeLatheEditor::new(text, vec![]));
        store.update(cx, |store, cx| {
            store.dispatch_lathe_buffer_event(event, buffer, cx)
        })
    };

    dispatch(LatheBufferEvent::Saved, "one two three", cx).await;
    assert_eq!(
        ui.status_text("test-lathe-extension"),
        Some(("3 words".to_string(), Some("dir/file.txt".to_string())))
    );

    // A targeted event only reaches the extension it names: how Lathe tells
    // a newly loaded extension about files that were already open.
    let dispatch_to = |only: &'static str, text: &str, cx: &mut TestAppContext| {
        let buffer = Arc::new(FakeLatheEditor::new(text, vec![]));
        store.update(cx, |store, cx| {
            store.dispatch_lathe_buffer_event_to(LatheBufferEvent::Saved, buffer, Some(only), cx)
        })
    };
    dispatch_to("some-other-extension", "a b c d e", cx).await;
    assert_eq!(
        ui.status_text("test-lathe-extension"),
        Some(("3 words".to_string(), Some("dir/file.txt".to_string()))),
        "an event for another extension doesn't arrive"
    );
    dispatch_to("test-lathe-extension", "a b c d e", cx).await;
    assert_eq!(
        ui.status_text("test-lathe-extension"),
        Some(("5 words".to_string(), Some("dir/file.txt".to_string())))
    );

    dispatch(LatheBufferEvent::Changed, "typing", cx).await;
    let (status, _) = ui.status_text("test-lathe-extension").unwrap();
    assert!(
        status.contains("prompts can only be shown while a command runs"),
        "event handlers must not open prompts: {status}"
    );

    let status_before = ui.status_text("test-lathe-extension");
    dispatch(LatheBufferEvent::Opened, "not declared", cx).await;
    dispatch(LatheBufferEvent::Saved, "", cx).await;
    assert_eq!(
        ui.status_text("test-lathe-extension"),
        Some(("0 words".to_string(), Some("dir/file.txt".to_string()))),
        "events:open is not declared, so only the save reached the extension"
    );
    assert_ne!(ui.status_text("test-lathe-extension"), status_before);

    for strike in 1..=crate::LATHE_EVENT_MAX_STRIKES {
        let instance_before = lathe_instance(&store, cx);
        let delivery = dispatch(LatheBufferEvent::Changed, "hang", cx);
        cx.executor().advance_clock(crate::LATHE_EVENT_TIMEOUT);
        let paused = delivery.await;
        // Let the guest reach an epoch check so the interrupt traps it.
        for _ in 0..20 {
            store.read_with(cx, |store, _| store.wasm_host.increment_epoch_for_test());
            std::thread::sleep(Duration::from_millis(5));
        }
        // The hung handler was interrupted and the extension reloaded; once that
        // finishes, the extension answers calls again instead of being stuck.
        wait_for_new_lathe_instance(&store, instance_before, cx);
        let error = run("always-fails", cx)
            .await
            .expect_err("the reloaded extension runs commands again");
        assert!(
            format!("{error:#}").contains("this command always fails"),
            "{error:#}"
        );
        let expected = if strike == crate::LATHE_EVENT_MAX_STRIKES {
            vec![(
                Arc::<str>::from("test-lathe-extension"),
                Arc::<str>::from("Test Lathe Extension"),
            )]
        } else {
            Vec::new()
        };
        assert_eq!(paused, expected, "after {strike} timeouts");
    }
    assert!(
        store.read_with(cx, |store, _| store
            .are_lathe_events_paused("test-lathe-extension")),
        "the pause survives the reloads that follow an interrupt"
    );

    // Revoking reloads the extension without its Lathe capabilities.
    let instance_before = lathe_instance(&store, cx);
    let revoke = store.update(cx, |store, cx| {
        store.revoke_lathe_capabilities("test-lathe-extension".into(), cx)
    });
    wait_for_new_lathe_instance(&store, instance_before, cx);
    revoke.await.unwrap();
    let needing_consent = store.read_with(cx, |store, _| {
        store
            .lathe_capabilities_needing_consent("test-lathe-extension")
            .into_iter()
            .map(|capability| capability.name())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        needing_consent,
        vec![
            "buffer:read",
            "buffer:write",
            "events:save",
            "events:change",
            "ui:status",
            "ui:prompt",
            "tasks:spawn"
        ]
    );
    let editor = Arc::new(FakeLatheEditor::new("abc", vec![0..1]));
    let error = store
        .update(cx, |store, cx| {
            store.run_lathe_command(
                "test-lathe-extension",
                "upcase-selections".into(),
                Some(editor.clone()),
                None,
                cx,
            )
        })
        .await
        .expect_err("buffer access was revoked");
    assert!(format!("{error:#}").contains("buffer:read"), "{error:#}");
    assert_eq!(editor.text(), "abc");

    let instance_before = lathe_instance(&store, cx);
    let grant = store.update(cx, |store, cx| {
        store.grant_lathe_capabilities(
            "test-lathe-extension".into(),
            vec![
                crate::wasm_host::lathe::LatheCapability::BufferRead,
                crate::wasm_host::lathe::LatheCapability::BufferWrite,
            ],
            cx,
        )
    });
    wait_for_new_lathe_instance(&store, instance_before, cx);
    grant.await.unwrap();
    store
        .update(cx, |store, cx| {
            store.run_lathe_command(
                "test-lathe-extension",
                "upcase-selections".into(),
                Some(editor.clone()),
                None,
                cx,
            )
        })
        .await
        .expect("buffer access was granted again");
    assert!(editor.text().starts_with(">A"), "{}", editor.text());
}

#[derive(Default)]
struct FakeLatheUi {
    statuses: Mutex<HashMap<Arc<str>, (String, Option<String>)>>,
    notifications: Mutex<Vec<String>>,
    prompt_answer: Mutex<Option<String>>,
    pick_answer: Mutex<Option<String>>,
    pick_labels: Mutex<Vec<String>>,
    tasks: Mutex<Vec<crate::wasm_host::lathe::TaskSpec>>,
    views: Mutex<HashMap<(Arc<str>, Arc<str>), crate::wasm_host::lathe_views::LatheView>>,
    status_items: Mutex<HashMap<Arc<str>, crate::wasm_host::lathe::LatheStatusItem>>,
    opened: Mutex<Vec<crate::wasm_host::lathe::LatheLocation>>,
    diagnostics: Mutex<Vec<crate::wasm_host::lathe::LatheFileDiagnostics>>,
    server_commands: Mutex<Vec<(Arc<str>, String, String, Vec<serde_json::Value>)>>,
    /// When set, the next language server command waits for it, like a slow
    /// server would.
    server_command_gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
    agent_threads: Mutex<Vec<(Arc<str>, String, String)>>,
    agent_thread_windows: Mutex<Vec<Option<gpui::AnyWindowHandle>>>,
    opened_pull_requests: Mutex<Vec<crate::wasm_host::lathe::LathePullRequestLocation>>,
    window_folders: Mutex<Vec<String>>,
    /// Files `read-file` and friends see, by path within the one folder
    /// `/project`.
    files: Mutex<std::collections::BTreeMap<String, String>>,
    /// Each `apply-edit` call that got through: whether it saved, and the
    /// window it came from.
    applied_edits: Mutex<Vec<(bool, Option<gpui::AnyWindowHandle>)>>,
    file_operations: Mutex<Vec<crate::wasm_host::lathe::LatheFileOperation>>,
}

impl FakeLatheUi {
    fn fake_location(path: &str) -> crate::wasm_host::lathe::LatheFileLocation {
        crate::wasm_host::lathe::LatheFileLocation {
            abs_path: format!("/project/{path}"),
            path: path.to_string(),
            folder: "/project".to_string(),
        }
    }

    fn status_text(&self, extension_id: &str) -> Option<(String, Option<String>)> {
        self.statuses.lock().get(extension_id).cloned()
    }

    fn last_pick_labels(&self) -> Vec<String> {
        self.pick_labels.lock().clone()
    }
}

impl crate::wasm_host::lathe::LatheUiDelegate for FakeLatheUi {
    fn set_status_text(
        &self,
        extension_id: Arc<str>,
        text: Option<String>,
        tooltip: Option<String>,
        _cx: &mut gpui::AsyncApp,
    ) {
        let mut statuses = self.statuses.lock();
        match text {
            Some(text) => {
                statuses.insert(extension_id, (text, tooltip));
            }
            None => {
                statuses.remove(&extension_id);
            }
        }
    }

    fn show_notification(
        &self,
        extension_name: Arc<str>,
        _level: crate::wasm_host::lathe::NotificationLevel,
        message: String,
        _cx: &mut gpui::AsyncApp,
    ) {
        self.notifications
            .lock()
            .push(format!("{extension_name}: {message}"));
    }

    fn prompt_input(
        &self,
        _extension_name: Arc<str>,
        _label: String,
        _placeholder: Option<String>,
        _cx: &mut gpui::AsyncApp,
    ) -> anyhow::Result<futures::channel::oneshot::Receiver<Option<String>>> {
        let (sender, receiver) = futures::channel::oneshot::channel();
        sender.send(self.prompt_answer.lock().clone()).ok();
        Ok(receiver)
    }

    fn update_view(
        &self,
        extension_id: Arc<str>,
        view_id: Arc<str>,
        view: crate::wasm_host::lathe_views::LatheView,
        _cx: &mut gpui::AsyncApp,
    ) {
        self.views.lock().insert((extension_id, view_id), view);
    }

    fn remove_view(&self, extension_id: Arc<str>, view_id: Arc<str>, _cx: &mut gpui::AsyncApp) {
        self.views.lock().remove(&(extension_id, view_id));
    }

    fn set_status_item(
        &self,
        extension_id: Arc<str>,
        item: Option<crate::wasm_host::lathe::LatheStatusItem>,
        _cx: &mut gpui::AsyncApp,
    ) {
        match item {
            Some(item) => self.status_items.lock().insert(extension_id, item),
            None => self.status_items.lock().remove(&extension_id),
        };
    }

    fn open_location(
        &self,
        location: crate::wasm_host::lathe::LatheLocation,
        _cx: &mut gpui::AsyncApp,
    ) -> anyhow::Result<()> {
        self.opened.lock().push(location);
        Ok(())
    }

    fn spawn_task(
        &self,
        task: crate::wasm_host::lathe::TaskSpec,
        _cx: &mut gpui::AsyncApp,
    ) -> anyhow::Result<()> {
        self.tasks.lock().push(task);
        Ok(())
    }

    fn quick_pick(
        &self,
        _extension_name: Arc<str>,
        _label: String,
        items: Vec<crate::wasm_host::lathe::PickItem>,
        _cx: &mut gpui::AsyncApp,
    ) -> anyhow::Result<futures::channel::oneshot::Receiver<Option<String>>> {
        *self.pick_labels.lock() = items.into_iter().map(|item| item.label).collect();
        let (sender, receiver) = futures::channel::oneshot::channel();
        sender.send(self.pick_answer.lock().clone()).ok();
        Ok(receiver)
    }

    fn start_agent_thread(
        &self,
        extension_name: Arc<str>,
        title: String,
        prompt: String,
        window: Option<gpui::AnyWindowHandle>,
        _cx: &mut gpui::AsyncApp,
    ) -> anyhow::Result<()> {
        self.agent_threads
            .lock()
            .push((extension_name, title, prompt));
        self.agent_thread_windows.lock().push(window);
        Ok(())
    }

    fn open_pull_request(
        &self,
        location: crate::wasm_host::lathe::LathePullRequestLocation,
        _window: Option<gpui::AnyWindowHandle>,
        _cx: &mut gpui::AsyncApp,
    ) -> anyhow::Result<()> {
        // Stands in for a folder that isn't in any repository open here.
        if location.folder == "/elsewhere" {
            anyhow::bail!("/elsewhere isn't in a git repository open in this window");
        }
        self.opened_pull_requests.lock().push(location);
        Ok(())
    }

    fn execute_language_server_command(
        &self,
        extension_id: Arc<str>,
        server: String,
        command: String,
        arguments: Vec<serde_json::Value>,
        cx: &mut gpui::AsyncApp,
    ) -> gpui::Task<anyhow::Result<u32>> {
        self.server_commands
            .lock()
            .push((extension_id, server, command, arguments));
        let gate = self.server_command_gate.lock().take();
        cx.background_spawn(async move {
            if let Some(gate) = gate {
                gate.await.ok();
            }
            Ok(2)
        })
    }

    fn window_folders(&self, _cx: &mut gpui::AsyncApp) -> Vec<String> {
        self.window_folders.lock().clone()
    }

    fn list_diagnostics(
        &self,
        servers: Vec<String>,
        _cx: &mut gpui::AsyncApp,
    ) -> anyhow::Result<Vec<crate::wasm_host::lathe::LatheFileDiagnostics>> {
        Ok(self
            .diagnostics
            .lock()
            .iter()
            .filter(|file| servers.is_empty() || servers.contains(&file.server))
            .cloned()
            .collect())
    }

    fn read_file(
        &self,
        path: String,
        _window: Option<gpui::AnyWindowHandle>,
        _cx: &mut gpui::AsyncApp,
    ) -> gpui::Task<anyhow::Result<crate::wasm_host::lathe::LatheFileContent>> {
        let result = self
            .files
            .lock()
            .get(&path)
            .cloned()
            .map(|text| crate::wasm_host::lathe::LatheFileContent {
                location: Self::fake_location(&path),
                version: crate::wasm_host::lathe_workspace::text_version(&text),
                text,
                dirty: false,
            })
            .ok_or_else(|| anyhow::anyhow!("{path} does not exist"));
        gpui::Task::ready(result)
    }

    fn find_files(
        &self,
        glob: String,
        limit: usize,
        _window: Option<gpui::AnyWindowHandle>,
        _cx: &mut gpui::AsyncApp,
    ) -> anyhow::Result<Vec<crate::wasm_host::lathe::LatheFileLocation>> {
        let glob = globset::Glob::new(&glob)?.compile_matcher();
        Ok(self
            .files
            .lock()
            .keys()
            .filter(|path| glob.is_match(path.as_str()))
            .take(limit)
            .map(|path| Self::fake_location(path))
            .collect())
    }

    fn search_text(
        &self,
        query: String,
        _options: crate::wasm_host::lathe::LatheSearchOptions,
        limit: usize,
        _window: Option<gpui::AnyWindowHandle>,
        _cx: &mut gpui::AsyncApp,
    ) -> gpui::Task<anyhow::Result<crate::wasm_host::lathe::LatheSearchResults>> {
        let mut results = crate::wasm_host::lathe::LatheSearchResults::default();
        for (path, text) in self.files.lock().iter() {
            for (start, _) in text.match_indices(&query) {
                if results.matches.len() == limit {
                    results.limit_reached = true;
                    break;
                }
                let line = text[..start].matches('\n').count() as u32 + 1;
                let line_start = text[..start].rfind('\n').map_or(0, |index| index + 1);
                let line_end = text[start..]
                    .find('\n')
                    .map_or(text.len(), |index| start + index);
                results
                    .matches
                    .push(crate::wasm_host::lathe::LatheSearchMatch {
                        location: Self::fake_location(path),
                        range: start..start + query.len(),
                        line,
                        column: (start - line_start) as u32 + 1,
                        line_text: text[line_start..line_end].to_string(),
                    });
            }
        }
        gpui::Task::ready(Ok(results))
    }

    fn apply_edit(
        &self,
        edits: Vec<crate::wasm_host::lathe::LatheFileEdit>,
        save: bool,
        window: Option<gpui::AnyWindowHandle>,
        _cx: &mut gpui::AsyncApp,
    ) -> gpui::Task<anyhow::Result<()>> {
        let mut files = self.files.lock();
        // Check everything before changing anything, like the real one.
        for edit in &edits {
            let Some(text) = files.get(&edit.path) else {
                return gpui::Task::ready(Err(anyhow::anyhow!("{} does not exist", edit.path)));
            };
            if edit.version.is_some_and(|version| {
                version != crate::wasm_host::lathe_workspace::text_version(text)
            }) {
                return gpui::Task::ready(Err(anyhow::anyhow!(
                    "{} changed since it was read",
                    edit.path
                )));
            }
        }
        for edit in edits {
            let text = files.get_mut(&edit.path).expect("checked above");
            for (range, new_text) in edit.edits.into_iter().rev() {
                text.replace_range(range, &new_text);
            }
        }
        self.applied_edits.lock().push((save, window));
        gpui::Task::ready(Ok(()))
    }

    fn file_operation(
        &self,
        operation: crate::wasm_host::lathe::LatheFileOperation,
        _window: Option<gpui::AnyWindowHandle>,
        _cx: &mut gpui::AsyncApp,
    ) -> gpui::Task<anyhow::Result<Option<crate::wasm_host::lathe::LatheFileLocation>>> {
        use crate::wasm_host::lathe::LatheFileOperation::*;
        let location = match &operation {
            CreateFile { path, .. } | CreateFolder { path } => Some(Self::fake_location(path)),
            CopyFile { target, .. } | Rename { target, .. } => Some(Self::fake_location(target)),
            Delete { .. } => None,
        };
        self.file_operations.lock().push(operation);
        gpui::Task::ready(Ok(location))
    }
}

/// An in-memory stand-in for an editor, enforcing the same version and range
/// rules the real editor delegate does.
struct FakeLatheEditor {
    state: Mutex<(u64, String, Vec<std::ops::Range<usize>>, usize)>,
    decorations: Mutex<Vec<(String, Vec<crate::wasm_host::lathe::LatheDecoration>)>>,
}

impl FakeLatheEditor {
    fn new(text: &str, selections: Vec<std::ops::Range<usize>>) -> Self {
        Self {
            state: Mutex::new((1, text.to_string(), selections, 0)),
            decorations: Mutex::default(),
        }
    }

    fn text(&self) -> String {
        self.state.lock().1.clone()
    }

    fn edit_count(&self) -> usize {
        self.state.lock().3
    }
}

impl crate::wasm_host::lathe::LatheEditorDelegate for FakeLatheEditor {
    fn snapshot(
        &self,
        _cx: &mut gpui::AsyncApp,
    ) -> anyhow::Result<Option<crate::wasm_host::lathe::ActiveBufferSnapshot>> {
        let state = self.state.lock();
        Ok(Some(crate::wasm_host::lathe::ActiveBufferSnapshot {
            version: state.0,
            path: Some("dir/file.txt".into()),
            abs_path: Some("/project/dir/file.txt".into()),
            worktree_root: Some("/project".into()),
            language: Some("Plain Text".into()),
            text: state.1.clone(),
            selections: state.2.clone(),
        }))
    }

    fn edit(
        &self,
        version: u64,
        mut edits: Vec<(std::ops::Range<usize>, String)>,
        _cx: &mut gpui::AsyncApp,
    ) -> anyhow::Result<()> {
        let mut state = self.state.lock();
        anyhow::ensure!(version == state.0, "buffer changed since it was read");
        crate::wasm_host::lathe::validate_ranges(&state.1, edits.iter().map(|edit| &edit.0), true)?;
        edits.reverse();
        for (range, text) in edits {
            state.1.replace_range(range, &text);
        }
        state.0 += 1;
        state.3 += 1;
        Ok(())
    }

    fn select(
        &self,
        version: u64,
        ranges: Vec<std::ops::Range<usize>>,
        _cx: &mut gpui::AsyncApp,
    ) -> anyhow::Result<()> {
        let mut state = self.state.lock();
        anyhow::ensure!(version == state.0, "buffer changed since it was read");
        state.2 = ranges;
        state.0 += 1;
        Ok(())
    }

    fn set_decorations(
        &self,
        version: u64,
        _extension_id: Arc<str>,
        layer: Arc<str>,
        decorations: Vec<crate::wasm_host::lathe::LatheDecoration>,
        _cx: &mut gpui::AsyncApp,
    ) -> anyhow::Result<()> {
        let state = self.state.lock();
        anyhow::ensure!(version == state.0, "buffer changed since it was read");
        crate::wasm_host::lathe::validate_ranges(
            &state.1,
            decorations.iter().map(|decoration| &decoration.range),
            false,
        )?;
        self.decorations
            .lock()
            .push((layer.to_string(), decorations));
        Ok(())
    }
}

/// Identifies the currently loaded instance of the Lathe test extension: each
/// load produces a new command list. Holding the returned `Arc` keeps its
/// address from being reused by a later load.
fn lathe_instance(
    store: &Entity<ExtensionStore>,
    cx: &mut TestAppContext,
) -> Option<Arc<[crate::wasm_host::lathe::LatheCommand]>> {
    store.read_with(cx, |store, _| {
        store
            .wasm_extensions
            .iter()
            .find(|(manifest, _)| manifest.id.as_ref() == "test-lathe-extension")
            .map(|(_, extension)| extension.lathe_commands.clone())
    })
}

/// Drives the debounced reload until the extension has been loaded afresh.
/// Reload requests reach the store's reload loop asynchronously and index
/// rebuilding touches the real filesystem, so this polls rather than assuming
/// a fixed number of clock advances.
fn wait_for_new_lathe_instance(
    store: &Entity<ExtensionStore>,
    instance_before: Option<Arc<[crate::wasm_host::lathe::LatheCommand]>>,
    cx: &mut TestAppContext,
) {
    // Up to ~15 s of real time, for when the whole suite runs in parallel.
    for _ in 0..1500 {
        cx.run_until_parked();
        cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
        cx.run_until_parked();
        let is_new = match (lathe_instance(store, cx), &instance_before) {
            (Some(instance), Some(before)) => !Arc::ptr_eq(&instance, before),
            (Some(_), None) => true,
            (None, _) => false,
        };
        if is_new {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the Lathe test extension was not reloaded");
}

#[gpui::test]
async fn test_disabled_extensions_stay_installed_but_unloaded(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/extensions/installed",
        json!({
            "gruvbox": {
                "extension.toml": "id = \"gruvbox\"\nname = \"Gruvbox\"\nversion = \"1.0.0\"\nschema_version = 1\nthemes = [\"themes/gruvbox.json\"]\n",
                "themes": {
                    "gruvbox.json": r#"{
                        "name": "Gruvbox",
                        "author": "Someone",
                        "themes": [{ "name": "Gruvbox Dark", "appearance": "dark", "style": {} }]
                    }"#,
                },
            },
        }),
    )
    .await;

    let proxy = Arc::new(ExtensionHostProxy::new());
    let theme_registry = Arc::new(ThemeRegistry::new(Box::new(())));
    theme_extension::init(proxy.clone(), theme_registry, cx.executor());
    let store = create_extension_store_with(fs.clone(), proxy, cx);
    let themes = |store: &Entity<ExtensionStore>, cx: &mut TestAppContext| {
        store.read_with(cx, |store, _| {
            store
                .extension_themes("gruvbox")
                .map(|name| name.to_string())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(themes(&store, cx), vec!["Gruvbox Dark"]);

    let set_disabled = |disabled: bool, cx: &mut TestAppContext| {
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|settings, cx| {
                settings.update_user_settings(cx, |content| {
                    content
                        .extension
                        .disabled_extensions
                        .insert("gruvbox".into(), disabled);
                });
            });
        });
        cx.run_until_parked();
        cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
        cx.run_until_parked();
    };

    set_disabled(true, cx);
    store.read_with(cx, |store, _| {
        assert!(store.is_extension_disabled("gruvbox"));
        assert!(
            store.installed_extensions().contains_key("gruvbox"),
            "a disabled extension still shows as installed"
        );
        assert_eq!(
            store.extension_status("gruvbox"),
            crate::ExtensionStatus::Installed("1.0.0".into())
        );
    });
    assert!(themes(&store, cx).is_empty(), "its theme is unloaded");

    set_disabled(false, cx);
    store.read_with(cx, |store, _| {
        assert!(!store.is_extension_disabled("gruvbox"))
    });
    assert_eq!(themes(&store, cx), vec!["Gruvbox Dark"], "and loaded again");
}

/// Builds an extension from `extensions/<name>`, dev-installs it into a fresh
/// store, and waits until the store has settled with it loaded. Keep the
/// returned `TempTree` alive for as long as the store is used.
/// Tests that use the same fixture at once race: installing one rewrites
/// the fixture's `extension.wasm` in place, while another test's reload may
/// be reading it. A test holds this from installing its fixture until it
/// ends.
static LATHE_FIXTURE_IN_USE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// An installed fixture's extensions directory, and this test's turn with
/// the fixture; both last until the test ends.
struct LatheFixture {
    _extensions_dir: TempTree,
    _in_use: std::sync::MutexGuard<'static, ()>,
}

#[allow(
    clippy::await_holding_lock,
    reason = "each test runs on its own thread, so waiting here blocks no other holder"
)]
async fn install_lathe_test_extension(
    name: &str,
    cx: &mut TestAppContext,
) -> (Entity<ExtensionStore>, LatheFixture) {
    let root_dir = util::dev_repo_root().expect("test extension requires a repository checkout");
    let cache_dir = root_dir.join("target");
    let extension_dir = root_dir.join("extensions").join(name);

    let in_use = LATHE_FIXTURE_IN_USE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Compile the extension with the same cargo invocation the extension
    // builder uses for a dev install (`compile_rust_extension`), before the
    // GPUI part of the test starts. A cold compile can take longer than the
    // test scheduler lets a test sit parked (15 s); this way the builder's own
    // build below only confirms it is up to date. Blocks this thread on
    // purpose, outside the test scheduler.
    let prebuild = smol::block_on(
        util::command::new_command("cargo")
            .args(["build", "--target", "wasm32-wasip2", "--target-dir"])
            .arg(extension_dir.join("target"))
            .env("RUSTC_WRAPPER", "")
            .current_dir(&extension_dir)
            .output(),
    )
    .expect("running cargo to prebuild a Lathe test extension");
    assert!(
        prebuild.status.success(),
        "prebuilding {name} failed:\n{}",
        String::from_utf8_lossy(&prebuild.stderr)
    );

    let fs = RealFs::new(None, cx.executor());
    let extensions_tree = TempTree::new(json!({ "installed": {}, "work": {} }));
    let extensions_dir = extensions_tree.path().canonicalize().unwrap();

    let http_client = FakeHttpClient::with_200_response();
    let user_agent = cx.update(|cx| format!("Lathe/{} test", AppVersion::global(cx)));
    let builder_client =
        Arc::new(ReqwestClient::user_agent(&user_agent).expect("Could not create HTTP client"));
    let store = cx.new(|cx| {
        ExtensionStore::new(
            extensions_dir,
            Some(cache_dir),
            Arc::new(ExtensionHostProxy::new()),
            fs.clone(),
            http_client.clone(),
            builder_client,
            None,
            managed_resources(cx),
            cx,
        )
    });

    let mut events = cx.events(&store);
    let executor = cx.executor();
    cx.executor()
        .spawn(async move {
            while let Some(event) = events.next().await {
                if let Event::StartedReloading = event {
                    executor.advance_clock(RELOAD_DEBOUNCE_DURATION);
                }
            }
        })
        .detach();

    store
        .update(cx, |store, cx| {
            store.install_dev_extension(extension_dir.clone(), cx)
        })
        .await
        .unwrap_or_else(|error| panic!("building and installing {name}: {error:#}"));
    cx.run_until_parked();

    // Installing creates a symlink in the watched installed directory. The
    // watcher reports it on real time and queues a debounced reload on the
    // test clock, which would otherwise fire later and unload the extension
    // mid-test. Let the watcher report it, then wait for a reload queued
    // after it to finish.
    std::thread::sleep(Duration::from_millis(500));
    settle_reload(&store, cx).await;
    (
        store,
        LatheFixture {
            _extensions_dir: extensions_tree,
            _in_use: in_use,
        },
    )
}

#[gpui::test]
async fn test_store_notifies_when_extensions_load(cx: &mut TestAppContext) {
    init_test(cx);
    cx.executor().allow_parking();
    let (store, _extensions_dir) =
        install_lathe_test_extension("test-lathe-extension-v2", cx).await;
    store.update(cx, |store, _| store.wasm_extensions.clear());
    // Whether the extension was loaded at each notification: a notification
    // that comes before loading finishes doesn't help a waiting observer.
    let notified = Arc::new(Mutex::new(Vec::new()));
    let _subscription = cx.update(|cx| {
        let notified = notified.clone();
        cx.observe(&store, move |store, cx| {
            let loaded = store
                .read(cx)
                .wasm_extensions
                .iter()
                .any(|(manifest, _)| manifest.id.as_ref() == "test-lathe-extension-v2");
            notified.lock().push(loaded);
        })
    });

    store
        .update(cx, |store, cx| {
            store.reload(Some("test-lathe-extension-v2".into()), cx)
        })
        .await;
    cx.run_until_parked();
    let loaded = store.read_with(cx, |store, _| {
        store
            .wasm_extensions
            .iter()
            .any(|(manifest, _)| manifest.id.as_ref() == "test-lathe-extension-v2")
    });
    assert!(loaded);
    assert!(
        notified.lock().last() == Some(&true),
        "notified: {:?}",
        notified.lock()
    );
    assert!(
        notified.lock().contains(&true),
        "observers learn that extensions loaded, so a preview restored at \
         startup stops waiting"
    );
}

#[gpui::test]
async fn test_lathe_extension_v0_2_workspace(cx: &mut TestAppContext) {
    use crate::wasm_host::lathe::{LatheFileChange, LatheFileChangeKind};
    use crate::wasm_host::lathe_views::NodeKind;

    init_test(cx);
    cx.executor().allow_parking();
    let (store, _extensions_dir) =
        install_lathe_test_extension("test-lathe-extension-v2", cx).await;
    let ui = Arc::new(FakeLatheUi::default());
    store.read_with(cx, |store, _| store.wasm_host.set_lathe_ui(ui.clone()));
    *ui.files.lock() = [
        ("a.rs", "fn a() {}\n// TODO: a\n"),
        ("b.rs", "// TODO: b\n"),
        ("notes.md", "TODO: not code\n"),
    ]
    .into_iter()
    .map(|(path, text)| (path.to_string(), text.to_string()))
    .collect();

    let view_texts = |view_id: &str| {
        let views = ui.views.lock();
        let Some(view) = views.get(&(
            Arc::<str>::from("test-lathe-extension-v2"),
            Arc::<str>::from(view_id),
        )) else {
            return Vec::new();
        };
        (0..view.len() as u32)
            .filter_map(|index| match &view.node(index).kind {
                NodeKind::Text { text, .. } => Some(text.to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let run = |command: &'static str, cx: &mut TestAppContext| {
        store.update(cx, |store, cx| {
            store.run_lathe_command("test-lathe-extension-v2", command.into(), None, None, cx)
        })
    };

    run("workspace-read", cx).await.expect("reading files");
    assert_eq!(
        view_texts("workspace"),
        vec![
            "read a.rs \"fn a() {}\\n// TODO: a\\n\" dirty=false".to_string(),
            "found a.rs,b.rs".to_string(),
            "match a.rs 13..17 2:4 \"// TODO: a\"".to_string(),
            "match b.rs 3..7 1:4 \"// TODO: b\"".to_string(),
            "match notes.md 0..4 1:1 \"TODO: not code\"".to_string(),
        ]
    );

    // A stale version anywhere means nothing changes.
    let error = run("workspace-edit-stale", cx)
        .await
        .expect_err("editing with a stale version");
    assert!(format!("{error:#}").contains("changed since"), "{error:#}");
    assert_eq!(ui.files.lock()["b.rs"], "// TODO: b\n");

    run("workspace-edit", cx).await.expect("editing two files");
    assert_eq!(ui.files.lock()["a.rs"], "fn a() {}\n// DONE: a\n");
    assert_eq!(ui.files.lock()["b.rs"], "// DONE: b\n");
    run("workspace-save", cx).await.expect("editing and saving");
    assert_eq!(
        ui.applied_edits
            .lock()
            .iter()
            .map(|(save, _)| *save)
            .collect::<Vec<_>>(),
        vec![false, true]
    );

    run("workspace-files", cx)
        .await
        .expect("creating, copying, moving and deleting");
    {
        use crate::wasm_host::lathe::LatheFileOperation::*;
        assert_eq!(
            *ui.file_operations.lock(),
            vec![
                CreateFile {
                    path: "new.rs".into(),
                    text: "fn new() {}\n".into(),
                    overwrite: false,
                },
                CreateFolder { path: "dir".into() },
                CopyFile {
                    source: "a.rs".into(),
                    target: "dir/a.rs".into(),
                    overwrite: true,
                },
                Rename {
                    source: "dir".into(),
                    target: "moved".into(),
                    overwrite: false,
                },
                Delete {
                    path: "moved".into(),
                    permanently: false,
                },
                Delete {
                    path: "new.rs".into(),
                    permanently: true,
                },
            ]
        );
    }
    assert_eq!(
        view_texts("workspace-files"),
        vec!["new.rs", "dir", "dir/a.rs", "moved"]
    );

    // Watched files: only the extension's globs, merged per file.
    assert!(store.read_with(cx, |store, _| store.wants_lathe_file_changes()));
    let change = |path: &str, kind| LatheFileChange {
        location: FakeLatheUi::fake_location(path),
        kind,
    };
    store
        .update(cx, |store, cx| {
            store.dispatch_lathe_files_changed(
                vec![
                    change("a.rs", LatheFileChangeKind::Changed),
                    change("notes.md", LatheFileChangeKind::Changed),
                    change("src/new.rs", LatheFileChangeKind::Created),
                ],
                false,
                cx,
            )
        })
        .await;
    assert_eq!(
        view_texts("files-changed"),
        vec![
            "truncated=false".to_string(),
            "FileChangeKind::Changed a.rs".to_string(),
            "FileChangeKind::Created src/new.rs".to_string(),
        ]
    );

    // Changes dropped upstream reach the extension as a truncated batch,
    // even with nothing of its own listed.
    store
        .update(cx, |store, cx| {
            store.dispatch_lathe_files_changed(
                vec![change("notes.md", LatheFileChangeKind::Deleted)],
                true,
                cx,
            )
        })
        .await;
    assert_eq!(
        view_texts("files-changed"),
        vec!["truncated=true".to_string()]
    );

    // A file change isn't something the user did, so the extension can't
    // edit files from it.
    let edits_before = ui.applied_edits.lock().len();
    store
        .update(cx, |store, cx| {
            store.dispatch_lathe_files_changed(
                vec![change("edit-from-event.rs", LatheFileChangeKind::Created)],
                false,
                cx,
            )
        })
        .await;
    let texts = view_texts("files-changed");
    assert!(
        texts
            .iter()
            .any(|text| text.contains("edit from event: Err")
                && text.contains("something the user did")),
        "{texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|text| text.contains("delete from event: Err")
                && text.contains("something the user did")),
        "{texts:?}"
    );
    assert_eq!(ui.applied_edits.lock().len(), edits_before);
    assert_eq!(ui.file_operations.lock().len(), 6);

    // A handler that runs out of time is interrupted and the extension
    // reloaded. Changes it never handled reach the new instance: those that
    // arrived while it ran, after it timed out, and while it was unloaded.
    let instance = |cx: &mut TestAppContext| {
        store.read_with(cx, |store, _| {
            store
                .wasm_extensions
                .iter()
                .find(|(manifest, _)| manifest.id.as_ref() == "test-lathe-extension-v2")
                .map(|(_, extension)| extension.lathe_commands.clone())
        })
    };
    let is_same = |instance: Option<Arc<_>>, before: &Option<Arc<_>>| match (instance, before) {
        (Some(instance), Some(before)) => Arc::ptr_eq(&instance, before),
        _ => false,
    };
    let is_paused = |cx: &mut TestAppContext| {
        store.read_with(cx, |store, _| {
            store.are_lathe_events_paused("test-lathe-extension-v2")
        })
    };
    let dispatch = |path: &str, cx: &mut TestAppContext| {
        store.update(cx, |store, cx| {
            store.dispatch_lathe_files_changed(
                vec![change(path, LatheFileChangeKind::Changed)],
                false,
                cx,
            )
        })
    };
    let instance_before = instance(cx);
    let hung = dispatch("hang.rs", cx);
    let merged = dispatch("while-running.rs", cx);
    cx.executor().advance_clock(crate::LATHE_EVENT_TIMEOUT);
    hung.await;
    merged.await;
    assert!(!is_paused(cx), "one timeout doesn't pause events");
    for _ in 0..20 {
        store.read_with(cx, |store, _| store.wasm_host.increment_epoch_for_test());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(store.read_with(cx, |store, _| store.has_lathe_files_to_redeliver()));
    // Timed out, not yet reloaded: this must wait for the new instance.
    assert!(is_same(instance(cx), &instance_before));
    dispatch("after-timeout.rs", cx).await;
    // The store unloads the extension and announces `ExtensionsUpdated`
    // before it starts loading the new instance on another thread, so a
    // change sent from there always lands while it's unloaded.
    let sent_while_unloaded = Arc::new(AtomicBool::new(false));
    let _unloaded_subscription = cx.update(|cx| {
        let sent_while_unloaded = sent_while_unloaded.clone();
        cx.subscribe(&store, move |store, event, cx| {
            if !matches!(event, crate::Event::ExtensionsUpdated)
                || sent_while_unloaded.load(Ordering::SeqCst)
            {
                return;
            }
            let unloaded = store
                .read(cx)
                .wasm_extensions
                .iter()
                .all(|(manifest, _)| manifest.id.as_ref() != "test-lathe-extension-v2");
            if !unloaded {
                return;
            }
            assert!(store.read(cx).wants_lathe_file_changes());
            store
                .update(cx, |store, cx| {
                    store.dispatch_lathe_files_changed(
                        vec![LatheFileChange {
                            location: FakeLatheUi::fake_location("while-unloaded.rs"),
                            kind: LatheFileChangeKind::Changed,
                        }],
                        false,
                        cx,
                    )
                })
                .detach();
            sent_while_unloaded.store(true, Ordering::SeqCst);
        })
    });
    for _ in 0..1500 {
        cx.run_until_parked();
        cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
        cx.run_until_parked();
        let current = instance(cx);
        if current.is_some() && !is_same(current, &instance_before) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let current = instance(cx);
    assert!(
        current.is_some() && !is_same(current, &instance_before),
        "the extension was reloaded"
    );
    // A change that reaches the new instance before the redelivery does
    // brings the missed ones along, ahead of it.
    ui.views.lock().clear();
    dispatch("after-reload.rs", cx).await;
    store
        .update(cx, |store, cx| store.redeliver_lathe_files(cx))
        .await;
    assert!(!is_paused(cx));
    assert!(!store.read_with(cx, |store, _| store.has_lathe_files_to_redeliver()));
    assert!(
        sent_while_unloaded.load(Ordering::SeqCst),
        "the test saw the extension unloaded"
    );
    assert_eq!(
        view_texts("files-changed"),
        vec![
            "truncated=false".to_string(),
            "FileChangeKind::Changed after-reload.rs".to_string(),
            "FileChangeKind::Changed after-timeout.rs".to_string(),
            "FileChangeKind::Changed hang.rs".to_string(),
            "FileChangeKind::Changed while-running.rs".to_string(),
            "FileChangeKind::Changed while-unloaded.rs".to_string(),
        ],
        "the reloaded extension got every change it missed"
    );

    // One that times out and is disabled before it comes back takes no
    // missed changes, and nothing keeps collecting them for it.
    let set_disabled = |disabled: bool, cx: &mut TestAppContext| {
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|settings, cx| {
                settings.update_user_settings(cx, |content| {
                    content
                        .extension
                        .disabled_extensions
                        .insert("test-lathe-extension-v2".into(), disabled);
                });
            });
        });
    };
    let hung = dispatch("hang.rs", cx);
    cx.executor().advance_clock(crate::LATHE_EVENT_TIMEOUT);
    hung.await;
    for _ in 0..20 {
        store.read_with(cx, |store, _| store.wasm_host.increment_epoch_for_test());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(store.read_with(cx, |store, _| store.has_lathe_files_to_redeliver()));
    set_disabled(true, cx);
    for _ in 0..1500 {
        cx.run_until_parked();
        cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
        cx.run_until_parked();
        if instance(cx).is_none()
            && !store.read_with(cx, |store, _| store.has_lathe_files_to_redeliver())
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(instance(cx).is_none(), "the extension is unloaded");
    assert!(!store.read_with(cx, |store, _| store.has_lathe_files_to_redeliver()));
    assert!(!store.read_with(cx, |store, _| store.wants_lathe_file_changes()));
    set_disabled(false, cx);
    for _ in 0..1500 {
        cx.run_until_parked();
        cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
        cx.run_until_parked();
        if instance(cx).is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(instance(cx).is_some(), "and loaded again");

    // Revoking workspace:read stops reads and file change deliveries.
    store
        .update(cx, |store, cx| {
            store.revoke_lathe_capabilities("test-lathe-extension-v2".into(), cx)
        })
        .await
        .expect("revoking");
    // The revoke's reload is debounced, and a reload still finishing from
    // re-enabling can release its waiter early, so wait for the new instance.
    let reloaded_without_read = |cx: &mut TestAppContext| {
        store.read_with(cx, |store, _| {
            store.wasm_extensions.iter().any(|(manifest, extension)| {
                manifest.id.as_ref() == "test-lathe-extension-v2"
                    && !extension
                        .lathe_capabilities
                        .contains(&crate::wasm_host::lathe::LatheCapability::WorkspaceRead)
            })
        })
    };
    for _ in 0..1500 {
        cx.run_until_parked();
        if reloaded_without_read(cx) {
            break;
        }
        cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(reloaded_without_read(cx), "reloaded without workspace:read");
    assert!(!store.read_with(cx, |store, _| store.wants_lathe_file_changes()));
    let error = run("workspace-read", cx)
        .await
        .expect_err("reading after revoking");
    assert!(format!("{error:#}").contains("workspace:read"), "{error:#}");
    // Creating, moving and deleting need a capability of their own.
    let error = run("workspace-files", cx)
        .await
        .expect_err("changing files after revoking");
    assert!(
        format!("{error:#}").contains("workspace:manage"),
        "{error:#}"
    );
}

#[gpui::test]
async fn test_lathe_files_timeout_after_uninstall(cx: &mut TestAppContext) {
    use crate::wasm_host::lathe::{LatheFileChange, LatheFileChangeKind};

    init_test(cx);
    cx.executor().allow_parking();
    let (store, _extensions_dir) =
        install_lathe_test_extension("test-lathe-extension-v2", cx).await;
    let ui = Arc::new(FakeLatheUi::default());
    store.read_with(cx, |store, _| store.wasm_host.set_lathe_ui(ui.clone()));
    assert!(store.read_with(cx, |store, _| store.wants_lathe_file_changes()));

    // The handler hangs, and the extension is uninstalled before it times
    // out: nothing is kept for it and nothing is collected for it after.
    let hung = store.update(cx, |store, cx| {
        store.dispatch_lathe_files_changed(
            vec![LatheFileChange {
                location: FakeLatheUi::fake_location("hang.rs"),
                kind: LatheFileChangeKind::Changed,
            }],
            false,
            cx,
        )
    });
    store
        .update(cx, |store, cx| {
            store.uninstall_extension("test-lathe-extension-v2".into(), cx)
        })
        .await
        .expect("uninstalling");
    cx.executor().advance_clock(crate::LATHE_EVENT_TIMEOUT);
    hung.await;
    for _ in 0..20 {
        store.read_with(cx, |store, _| store.wasm_host.increment_epoch_for_test());
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.run_until_parked();
    assert!(!store.read_with(cx, |store, _| store.has_lathe_files_to_redeliver()));
    assert!(!store.read_with(cx, |store, _| store.wants_lathe_file_changes()));
    assert!(
        !store.read_with(cx, |store, _| store
            .lathe_event_strikes
            .contains_key("test-lathe-extension-v2")),
        "an uninstalled extension's timeout isn't held against it"
    );
}

#[gpui::test]
async fn test_lathe_files_finish_after_unload(cx: &mut TestAppContext) {
    use crate::wasm_host::lathe::{LatheFileChange, LatheFileChangeKind};
    use crate::wasm_host::lathe_workspace::PendingFileChanges;

    init_test(cx);
    cx.executor().allow_parking();
    let (store, _extensions_dir) =
        install_lathe_test_extension("test-lathe-extension-v2", cx).await;
    let id: Arc<str> = "test-lathe-extension-v2".into();
    let old = store
        .read_with(cx, |store, _| {
            store
                .wasm_extensions
                .iter()
                .find(|(manifest, _)| manifest.id == id)
                .map(|(_, extension)| extension.clone())
        })
        .expect("loaded");

    // A reload replaced the instance while its handler ran, and the new
    // instance already has a delivery of its own on the way. The old
    // handler finishing, or timing out, leaves all of that alone: the
    // unload already took what it hadn't finished.
    store.update(cx, |store, cx| drop(store.reload(Some(id.clone()), cx)));
    cx.run_until_parked();
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    let replaced = |cx: &mut TestAppContext| {
        store.read_with(cx, |store, _| {
            store.wasm_extensions.iter().any(|(manifest, extension)| {
                manifest.id == id && !extension.lathe_interrupt.is_same(&old.lathe_interrupt)
            })
        })
    };
    for _ in 0..1500 {
        cx.run_until_parked();
        if replaced(cx) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(replaced(cx), "a new instance loaded");
    let mut theirs = PendingFileChanges::default();
    theirs.push(LatheFileChange {
        location: FakeLatheUi::fake_location("theirs.rs"),
        kind: LatheFileChangeKind::Changed,
    });
    store.update(cx, |store, _| {
        store.lathe_files_in_flight.insert(
            id.clone(),
            crate::FilesInFlight {
                delivered: theirs.clone(),
                waiting: Default::default(),
            },
        );
    });
    for outcome in [Some(Ok(())), None] {
        let mut delivered = PendingFileChanges::default();
        delivered.push(LatheFileChange {
            location: FakeLatheUi::fake_location("hang.rs"),
            kind: LatheFileChangeKind::Changed,
        });
        let task = store.update(cx, |store, cx| {
            store.finish_lathe_files_delivery(id.clone(), &old, delivered, outcome, cx)
        });
        assert!(task.is_none());
    }
    store.read_with(cx, |store, _| {
        assert_eq!(
            store.lathe_files_in_flight[&id]
                .delivered
                .clone()
                .into_batch(),
            theirs.into_batch()
        );
        assert!(!store.has_lathe_files_to_redeliver());
        assert!(
            !store.lathe_event_strikes.contains_key(&id),
            "an unloaded instance's timeout isn't held against the extension"
        );
    });
}

#[gpui::test]
async fn test_lathe_files_hang_across_a_reload(cx: &mut TestAppContext) {
    use crate::wasm_host::lathe::{LatheFileChange, LatheFileChangeKind};
    use crate::wasm_host::lathe_views::NodeKind;

    init_test(cx);
    cx.executor().allow_parking();
    let (store, _extensions_dir) =
        install_lathe_test_extension("test-lathe-extension-v2", cx).await;
    let ui = Arc::new(FakeLatheUi::default());
    store.read_with(cx, |store, _| store.wasm_host.set_lathe_ui(ui.clone()));
    let id: Arc<str> = "test-lathe-extension-v2".into();
    let instance = |cx: &mut TestAppContext| {
        store.read_with(cx, |store, _| {
            store
                .wasm_extensions
                .iter()
                .find(|(manifest, _)| manifest.id.as_ref() == "test-lathe-extension-v2")
                .map(|(_, extension)| extension.lathe_interrupt.clone())
        })
    };
    let before = instance(cx).expect("loaded");

    // A handler hangs, and meanwhile something else reloads the extension.
    let hung = store.update(cx, |store, cx| {
        store.dispatch_lathe_files_changed(
            vec![LatheFileChange {
                location: FakeLatheUi::fake_location("hang.rs"),
                kind: LatheFileChangeKind::Changed,
            }],
            false,
            cx,
        )
    });
    // Queued behind the hung delivery.
    store
        .update(cx, |store, cx| {
            store.dispatch_lathe_files_changed(
                vec![LatheFileChange {
                    location: FakeLatheUi::fake_location("queued.rs"),
                    kind: LatheFileChangeKind::Changed,
                }],
                false,
                cx,
            )
        })
        .await;
    // Sent the moment the reload unloads it, before the hung handler
    // times out or the new instance loads.
    let sent_while_unloaded = Arc::new(AtomicBool::new(false));
    let _unloaded_subscription = cx.update(|cx| {
        let sent_while_unloaded = sent_while_unloaded.clone();
        cx.subscribe(&store, move |store, event, cx| {
            if !matches!(event, crate::Event::ExtensionsUpdated)
                || sent_while_unloaded.load(Ordering::SeqCst)
            {
                return;
            }
            let unloaded = store
                .read(cx)
                .wasm_extensions
                .iter()
                .all(|(manifest, _)| manifest.id.as_ref() != "test-lathe-extension-v2");
            if !unloaded {
                return;
            }
            assert!(store.read(cx).wants_lathe_file_changes());
            store
                .update(cx, |store, cx| {
                    store.dispatch_lathe_files_changed(
                        vec![
                            LatheFileChange {
                                location: FakeLatheUi::fake_location("during-hang.rs"),
                                kind: LatheFileChangeKind::Changed,
                            },
                            // The hung handler was given this one changed;
                            // deleted since, which is what must arrive.
                            LatheFileChange {
                                location: FakeLatheUi::fake_location("hang.rs"),
                                kind: LatheFileChangeKind::Deleted,
                            },
                        ],
                        false,
                        cx,
                    )
                })
                .detach();
            sent_while_unloaded.store(true, Ordering::SeqCst);
        })
    });
    store.update(cx, |store, cx| drop(store.reload(Some(id.clone()), cx)));
    // Only the debounce moves the clock, so the hung handler's timeout
    // can't fire before the reload unloads it.
    cx.run_until_parked();
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    for _ in 0..1500 {
        cx.run_until_parked();
        store.read_with(cx, |store, _| store.wasm_host.increment_epoch_for_test());
        let current = instance(cx);
        if current
            .as_ref()
            .is_some_and(|current| !current.is_same(&before))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let current = instance(cx);
    assert!(
        current
            .as_ref()
            .is_some_and(|current| !current.is_same(&before)),
        "the extension reloaded"
    );
    assert!(sent_while_unloaded.load(Ordering::SeqCst));
    // The unload stopped the hung handler; let it wind down.
    cx.executor().advance_clock(crate::LATHE_EVENT_TIMEOUT);
    hung.await;
    for _ in 0..20 {
        store.read_with(cx, |store, _| store.wasm_host.increment_epoch_for_test());
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.run_until_parked();
    store
        .update(cx, |store, cx| store.redeliver_lathe_files(cx))
        .await;
    cx.run_until_parked();
    assert!(!store.read_with(cx, |store, _| store.has_lathe_files_to_redeliver()));
    assert!(
        !store.read_with(cx, |store, _| store.lathe_event_strikes.contains_key(&id)),
        "a handler the unload stopped isn't held against the extension"
    );
    let views = ui.views.lock();
    let view = views
        .get(&(id.clone(), Arc::<str>::from("files-changed")))
        .expect("the new instance drew its changes");
    let texts = (0..view.len() as u32)
        .filter_map(|index| match &view.node(index).kind {
            NodeKind::Text { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        texts,
        vec![
            "truncated=false".to_string(),
            "FileChangeKind::Changed during-hang.rs".to_string(),
            "FileChangeKind::Deleted hang.rs".to_string(),
            "FileChangeKind::Changed queued.rs".to_string(),
        ],
        "the new instance got what the old one didn't finish, then what came after"
    );
}

#[gpui::test]
async fn test_lathe_diagnostics_hang_across_a_reload(cx: &mut TestAppContext) {
    use crate::wasm_host::lathe_views::NodeKind;

    init_test(cx);
    cx.executor().allow_parking();
    let (store, _extensions_dir) =
        install_lathe_test_extension("test-lathe-extension-v2", cx).await;
    let ui = Arc::new(FakeLatheUi::default());
    store.read_with(cx, |store, _| store.wasm_host.set_lathe_ui(ui.clone()));
    let id: Arc<str> = "test-lathe-extension-v2".into();
    let servers = |names: &[&str]| {
        names
            .iter()
            .map(|name| name.to_string())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let instance = |cx: &mut TestAppContext| {
        store.read_with(cx, |store, _| {
            store
                .wasm_extensions
                .iter()
                .find(|(manifest, _)| manifest.id.as_ref() == "test-lathe-extension-v2")
                .map(|(_, extension)| extension.lathe_interrupt.clone())
        })
    };
    let before = instance(cx).expect("loaded");

    // A handler hangs, and meanwhile something else reloads the extension.
    let hung = store.update(cx, |store, cx| {
        store.dispatch_lathe_diagnostics_changed(servers(&["hang"]), cx)
    });
    // Queued behind the hung delivery.
    store
        .update(cx, |store, cx| {
            store.dispatch_lathe_diagnostics_changed(servers(&["queued"]), cx)
        })
        .await;
    // Sent the moment the reload unloads it, before the hung handler times
    // out or the new instance loads.
    let sent_while_unloaded = Arc::new(AtomicBool::new(false));
    let _unloaded_subscription = cx.update(|cx| {
        let sent_while_unloaded = sent_while_unloaded.clone();
        cx.subscribe(&store, move |store, event, cx| {
            if !matches!(event, crate::Event::ExtensionsUpdated)
                || sent_while_unloaded.load(Ordering::SeqCst)
            {
                return;
            }
            let unloaded = store
                .read(cx)
                .wasm_extensions
                .iter()
                .all(|(manifest, _)| manifest.id.as_ref() != "test-lathe-extension-v2");
            if !unloaded {
                return;
            }
            assert!(store.read(cx).wants_lathe_diagnostics());
            store
                .update(cx, |store, cx| {
                    store.dispatch_lathe_diagnostics_changed(
                        ["during".to_string()].into_iter().collect(),
                        cx,
                    )
                })
                .detach();
            sent_while_unloaded.store(true, Ordering::SeqCst);
        })
    });
    store.update(cx, |store, cx| drop(store.reload(Some(id.clone()), cx)));
    // Only the debounce moves the clock, so the hung handler's timeout
    // can't fire before the reload unloads it.
    cx.run_until_parked();
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    for _ in 0..1500 {
        cx.run_until_parked();
        store.read_with(cx, |store, _| store.wasm_host.increment_epoch_for_test());
        let current = instance(cx);
        if current
            .as_ref()
            .is_some_and(|current| !current.is_same(&before))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let current = instance(cx);
    assert!(
        current
            .as_ref()
            .is_some_and(|current| !current.is_same(&before)),
        "the extension reloaded"
    );
    assert!(sent_while_unloaded.load(Ordering::SeqCst));
    // The unload stopped the hung handler; let it wind down.
    cx.executor().advance_clock(crate::LATHE_EVENT_TIMEOUT);
    hung.await;
    for _ in 0..20 {
        store.read_with(cx, |store, _| store.wasm_host.increment_epoch_for_test());
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.run_until_parked();
    store
        .update(cx, |store, cx| store.redeliver_lathe_diagnostics(cx))
        .await;
    cx.run_until_parked();
    assert!(!store.read_with(cx, |store, _| store.has_lathe_diagnostics_to_redeliver()));
    assert!(
        !store.read_with(cx, |store, _| store.lathe_event_strikes.contains_key(&id)),
        "a handler the unload stopped isn't held against the extension"
    );
    assert!(
        !store.read_with(cx, |store, _| store
            .lathe_diagnostics_in_flight
            .contains_key(&id)),
        "the new instance isn't left marked busy"
    );
    let views = ui.views.lock();
    let view = views
        .get(&(id.clone(), Arc::<str>::from("diagnostics")))
        .expect("the new instance drew its changes");
    let first = (0..view.len() as u32).find_map(|index| match &view.node(index).kind {
        NodeKind::Text { text, .. } => Some(text.to_string()),
        _ => None,
    });
    assert_eq!(
        first.as_deref(),
        Some("changed during,hang,queued"),
        "the new instance got what the old one didn't finish, and what came after"
    );
}

#[gpui::test]
async fn test_lathe_diagnostics_wait_for_a_timed_out_instances_reload(cx: &mut TestAppContext) {
    init_test(cx);
    cx.executor().allow_parking();
    let (store, _extensions_dir) =
        install_lathe_test_extension("test-lathe-extension-v2", cx).await;
    let id: Arc<str> = "test-lathe-extension-v2".into();
    let servers = |names: &[&str]| {
        names
            .iter()
            .map(|name| name.to_string())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let instance = |cx: &mut TestAppContext| {
        store.read_with(cx, |store, _| {
            store
                .wasm_extensions
                .iter()
                .find(|(manifest, _)| manifest.id == id)
                .map(|(_, extension)| extension.lathe_interrupt.clone())
        })
    };
    let before = instance(cx).expect("loaded");

    // The handler times out; the stopped instance stays loaded until its
    // reload's debounce runs out.
    let hung = store.update(cx, |store, cx| {
        store.dispatch_lathe_diagnostics_changed(servers(&["hang"]), cx)
    });
    cx.executor().advance_clock(crate::LATHE_EVENT_TIMEOUT);
    hung.await;
    for _ in 0..20 {
        store.read_with(cx, |store, _| store.wasm_host.increment_epoch_for_test());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        instance(cx).is_some_and(|current| current.is_same(&before)),
        "the stopped instance is still loaded"
    );

    // What changes now waits for the new instance instead of going to the
    // stopped one.
    store
        .update(cx, |store, cx| {
            store.dispatch_lathe_diagnostics_changed(servers(&["later"]), cx)
        })
        .await;
    store.read_with(cx, |store, _| {
        assert!(!store.lathe_diagnostics_in_flight.contains_key(&id));
        assert_eq!(
            store.lathe_diagnostics_after_reload[&id].1,
            servers(&["hang", "later"])
        );
        assert!(
            !store
                .lathe_event_strikes
                .get(&id)
                .is_some_and(|strikes| *strikes > 1)
        );
    });
}

#[gpui::test]
async fn test_lathe_diagnostics_finish_after_unload(cx: &mut TestAppContext) {
    init_test(cx);
    cx.executor().allow_parking();
    let (store, _extensions_dir) =
        install_lathe_test_extension("test-lathe-extension-v2", cx).await;
    let id: Arc<str> = "test-lathe-extension-v2".into();
    let old = store
        .read_with(cx, |store, _| {
            store
                .wasm_extensions
                .iter()
                .find(|(manifest, _)| manifest.id == id)
                .map(|(_, extension)| extension.lathe_interrupt.clone())
        })
        .expect("loaded");

    // A reload replaced the instance while its handler ran, and the new
    // instance already has a delivery of its own on the way. The old
    // handler finishing, or timing out, leaves that alone and counts no
    // strike.
    store.update(cx, |store, cx| drop(store.reload(Some(id.clone()), cx)));
    cx.run_until_parked();
    cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
    let replaced = |cx: &mut TestAppContext| {
        store.read_with(cx, |store, _| {
            store.wasm_extensions.iter().any(|(manifest, extension)| {
                manifest.id == id && !extension.lathe_interrupt.is_same(&old)
            })
        })
    };
    for _ in 0..1500 {
        cx.run_until_parked();
        if replaced(cx) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(replaced(cx), "a new instance loaded");
    let theirs: std::collections::BTreeSet<String> = ["theirs".to_string()].into_iter().collect();
    store.update(cx, |store, _| {
        store.lathe_diagnostics_in_flight.insert(
            id.clone(),
            crate::DiagnosticsInFlight {
                delivered: theirs.clone(),
                waiting: Default::default(),
            },
        );
    });
    for outcome in [Some(Ok(())), None] {
        let task = store.update(cx, |store, cx| {
            store.finish_lathe_diagnostics_delivery(
                id.clone(),
                &old,
                ["hang".to_string()].into_iter().collect(),
                outcome,
                cx,
            )
        });
        assert!(task.is_none());
    }
    store.read_with(cx, |store, _| {
        assert_eq!(store.lathe_diagnostics_in_flight[&id].delivered, theirs);
        assert!(!store.has_lathe_diagnostics_to_redeliver());
        assert!(
            !store.lathe_event_strikes.contains_key(&id),
            "an unloaded instance's timeout isn't held against the extension"
        );
    });
}

#[gpui::test]
async fn test_lathe_extension_v0_2_diagnostics(cx: &mut TestAppContext) {
    use crate::wasm_host::lathe::{LatheDiagnostic, LatheDiagnosticSeverity, LatheFileDiagnostics};
    use crate::wasm_host::lathe_views::NodeKind;

    init_test(cx);
    cx.executor().allow_parking();
    let (store, _extensions_dir) =
        install_lathe_test_extension("test-lathe-extension-v2", cx).await;
    let ui = Arc::new(FakeLatheUi::default());
    store.read_with(cx, |store, _| store.wasm_host.set_lathe_ui(ui.clone()));

    let file = |server: &str, path: &str, message: &str| LatheFileDiagnostics {
        path: path.to_string(),
        abs_path: format!("/project/{path}"),
        project: "project".to_string(),
        server: server.to_string(),
        diagnostics: vec![LatheDiagnostic {
            line: 2,
            column: 5,
            end_line: 2,
            end_column: 9,
            severity: LatheDiagnosticSeverity::Error,
            message: message.to_string(),
            source: Some("ESLint".to_string()),
            code: Some("no-unused-vars".to_string()),
            code_url: None,
        }],
    };
    *ui.diagnostics.lock() = vec![
        file("codacy", "src/app.js", "unused"),
        file("rust-analyzer", "src/main.rs", "mismatched types"),
    ];

    assert!(store.read_with(cx, |store, _| store.wants_lathe_diagnostics()));
    let servers = |names: &[&str]| {
        names
            .iter()
            .map(|name| name.to_string())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let is_paused = |cx: &mut TestAppContext| {
        store.read_with(cx, |store, _| {
            store.are_lathe_events_paused("test-lathe-extension-v2")
        })
    };
    store
        .update(cx, |store, cx| {
            store.dispatch_lathe_diagnostics_changed(servers(&["codacy"]), cx)
        })
        .await;
    assert!(!is_paused(cx));
    let view_texts = || {
        let views = ui.views.lock();
        let view = views
            .get(&(
                Arc::<str>::from("test-lathe-extension-v2"),
                Arc::<str>::from("diagnostics"),
            ))
            .expect("the handler draws a diagnostics view");
        (0..view.len() as u32)
            .filter_map(|index| match &view.node(index).kind {
                NodeKind::Text { text, .. } => Some(text.to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        view_texts(),
        vec![
            "changed codacy".to_string(),
            "codacy src/app.js 2:5 Severity::Error unused".to_string(),
        ]
    );

    // Dropping the task doesn't cancel the delivery. A cancelled one would
    // leave the extension marked busy and deaf to every later change.
    ui.views.lock().clear();
    drop(store.update(cx, |store, cx| {
        store.dispatch_lathe_diagnostics_changed(servers(&["rust-analyzer"]), cx)
    }));
    let diagnostics_view = (
        Arc::<str>::from("test-lathe-extension-v2"),
        Arc::<str>::from("diagnostics"),
    );
    for _ in 0..1500 {
        cx.run_until_parked();
        if ui.views.lock().contains_key(&diagnostics_view) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        view_texts(),
        vec![
            "changed rust-analyzer".to_string(),
            "rust-analyzer src/main.rs 2:5 Severity::Error mismatched types".to_string(),
        ]
    );
    // If the dropped delivery hasn't finished yet, this change is merged
    // and follows it, so wait for it rather than for this task.
    drop(store.update(cx, |store, cx| {
        store.dispatch_lathe_diagnostics_changed(servers(&["codacy"]), cx)
    }));
    for _ in 0..1500 {
        cx.run_until_parked();
        let in_flight = store.read_with(cx, |store, _| {
            store
                .lathe_diagnostics_in_flight
                .contains_key("test-lathe-extension-v2")
        });
        if view_texts()[0] == "changed codacy" && !in_flight {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        view_texts()[0],
        "changed codacy",
        "later changes still arrive"
    );
    assert!(
        !store.read_with(cx, |store, _| store
            .lathe_diagnostics_in_flight
            .contains_key("test-lathe-extension-v2")),
        "the extension isn't left marked busy"
    );

    // An extension may command its own language servers, and only those.
    let run = |command: &'static str, cx: &mut TestAppContext| {
        store.update(cx, |store, cx| {
            store.run_lathe_command("test-lathe-extension-v2", command.into(), None, None, cx)
        })
    };
    run("command-own-server", cx)
        .await
        .expect("commanding the extension's own server");
    assert_eq!(
        ui.server_commands.lock().clone(),
        vec![(
            Arc::<str>::from("test-lathe-extension-v2"),
            "test-lathe-server".to_string(),
            "test.run".to_string(),
            vec![serde_json::json!("a"), serde_json::json!(1)]
        )],
        "the delegate learns which extension asked, to skip servers it didn't start"
    );
    let error = run("command-other-server", cx)
        .await
        .expect_err("commanding a server the extension doesn't declare");
    assert!(
        format!("{error:#}").contains("not one of this extension's language servers"),
        "{error:#}"
    );
    assert_eq!(ui.server_commands.lock().len(), 1);

    // A command may start an agent thread; the delegate learns which
    // extension asked, so the picker can say so.
    run("ask-agent", cx)
        .await
        .expect("starting an agent thread");
    assert_eq!(
        ui.agent_threads.lock().clone(),
        vec![(
            Arc::<str>::from("Test Lathe Extension v2"),
            "Fix the TODOs".to_string(),
            "Find and fix every TODO.".to_string()
        )]
    );
    let error = run("ask-agent-badly", cx)
        .await
        .expect_err("starting a thread without a title");
    assert!(format!("{error:#}").contains("needs a title"), "{error:#}");
    assert_eq!(ui.agent_threads.lock().len(), 1);

    // A command may open a pull request in Lathe's pull request view.
    run("open-pull-request", cx)
        .await
        .expect("opening a pull request");
    assert_eq!(
        ui.opened_pull_requests.lock().clone(),
        vec![crate::wasm_host::lathe::LathePullRequestLocation {
            folder: "/work/lathe".to_string(),
            number: 67,
            path: Some("crates/pr_ui/src/pr_ui.rs".to_string()),
            line: Some(12),
        }]
    );
    // Locations Lathe can't use are refused before it looks for the pull
    // request, and failures to find it reach the extension as errors.
    for (command, expected) in [
        ("open-pull-request-relative", "isn't an absolute path"),
        ("open-pull-request-line-zero", "lines start at 1"),
        ("open-pull-request-elsewhere", "isn't in a git repository"),
    ] {
        let error = run(command, cx)
            .await
            .expect_err("opening a pull request Lathe can't open");
        assert!(
            format!("{error:#}").contains(expected),
            "{command}: {error:#}"
        );
    }
    assert_eq!(ui.opened_pull_requests.lock().len(), 1);

    // The thread starts in the window the command ran from, which the user
    // may have left by the time the extension asks.
    let window = cx
        .add_empty_window()
        .update(|window, _| window.window_handle());
    store
        .update(cx, |store, cx| {
            store.run_lathe_command(
                "test-lathe-extension-v2",
                "ask-agent".into(),
                None,
                Some(window),
                cx,
            )
        })
        .await
        .expect("starting an agent thread from a window");
    assert_eq!(
        ui.agent_thread_windows.lock().clone(),
        vec![None, Some(window)]
    );

    // Switching windows tells the extension, which reads the new window's
    // folders.
    *ui.window_folders.lock() = vec!["/work/app".to_string(), "/work/lib".to_string()];
    let deliveries = store.update(cx, |store, cx| store.dispatch_lathe_window_changed(cx));
    assert_eq!(
        deliveries
            .iter()
            .map(|(extension_id, _)| extension_id.as_ref())
            .collect::<Vec<_>>(),
        vec!["test-lathe-extension-v2"]
    );
    for (_, delivery) in deliveries {
        delivery.await;
    }
    let window_text = ui
        .views
        .lock()
        .get(&(
            Arc::<str>::from("test-lathe-extension-v2"),
            Arc::<str>::from("window"),
        ))
        .and_then(|view| match &view.node(1).kind {
            NodeKind::Text { text, .. } => Some(text.to_string()),
            _ => None,
        });
    assert_eq!(window_text.as_deref(), Some("/work/app, /work/lib"));

    let error = run("listen-late", cx)
        .await
        .expect_err("listening after initializing");
    assert!(
        format!("{error:#}").contains("while the extension initializes"),
        "{error:#}"
    );

    // Calls run one at a time. A change that waits behind a slow command
    // doesn't count toward the handler's time, and changes that pile up
    // meanwhile arrive together once the first one returns.
    let instance = |cx: &mut TestAppContext| {
        store.read_with(cx, |store, _| {
            store
                .wasm_extensions
                .iter()
                .find(|(manifest, _)| manifest.id.as_ref() == "test-lathe-extension-v2")
                .map(|(_, extension)| extension.lathe_commands.clone())
        })
    };
    // Unloaded counts as not the same: reloading unloads first.
    let is_same = |instance: Option<Arc<_>>, before: &Option<Arc<_>>| match (instance, before) {
        (Some(instance), Some(before)) => Arc::ptr_eq(&instance, before),
        _ => false,
    };
    let instance_before = instance(cx);
    let (release_command, gate) = futures::channel::oneshot::channel();
    *ui.server_command_gate.lock() = Some(gate);
    let slow_command = run("command-own-server", cx);
    for _ in 0..1500 {
        if ui.server_commands.lock().len() == 2 {
            break;
        }
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(ui.server_commands.lock().len(), 2, "the command is waiting");
    let first_change = store.update(cx, |store, cx| {
        store.dispatch_lathe_diagnostics_changed(servers(&["codacy"]), cx)
    });
    let merged_change = store.update(cx, |store, cx| {
        store.dispatch_lathe_diagnostics_changed(servers(&["rust-analyzer"]), cx)
    });
    cx.executor().advance_clock(crate::LATHE_EVENT_TIMEOUT * 3);
    release_command.send(()).ok();
    slow_command.await.expect("the slow command finishes");
    first_change.await;
    merged_change.await;
    assert!(!is_paused(cx));
    assert!(
        is_same(instance(cx), &instance_before),
        "waiting behind the command didn't time the extension out"
    );
    assert_eq!(
        view_texts(),
        vec![
            "changed rust-analyzer".to_string(),
            "rust-analyzer src/main.rs 2:5 Severity::Error mismatched types".to_string(),
        ],
        "the change that arrived while one was on its way followed it"
    );

    // A handler that runs out of time is interrupted and the extension
    // reloaded. Changes it never handled, including any that arrived while it
    // ran, reach the new instance, not the trapped one.
    let instance_before = instance(cx);
    let hung = store.update(cx, |store, cx| {
        store.dispatch_lathe_diagnostics_changed(servers(&["hang"]), cx)
    });
    let merged = store.update(cx, |store, cx| {
        store.dispatch_lathe_diagnostics_changed(servers(&["codacy"]), cx)
    });
    cx.executor().advance_clock(crate::LATHE_EVENT_TIMEOUT);
    hung.await;
    merged.await;
    assert!(!is_paused(cx), "one timeout doesn't pause events");
    for _ in 0..20 {
        store.read_with(cx, |store, _| store.wasm_host.increment_epoch_for_test());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(store.read_with(cx, |store, _| store.has_lathe_diagnostics_to_redeliver()));
    for _ in 0..1500 {
        cx.run_until_parked();
        cx.executor().advance_clock(RELOAD_DEBOUNCE_DURATION);
        cx.run_until_parked();
        let current = instance(cx);
        if current.is_some() && !is_same(current, &instance_before) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let current = instance(cx);
    assert!(
        current.is_some() && !is_same(current, &instance_before),
        "the extension was reloaded"
    );
    ui.views.lock().clear();
    store
        .update(cx, |store, cx| store.redeliver_lathe_diagnostics(cx))
        .await;
    assert!(!is_paused(cx));
    assert!(!store.read_with(cx, |store, _| store.has_lathe_diagnostics_to_redeliver()));
    assert_eq!(
        view_texts(),
        vec![
            "changed codacy,hang".to_string(),
            "codacy src/app.js 2:5 Severity::Error unused".to_string(),
        ],
        "the reloaded extension got both changes it missed"
    );

    // Without the capability, the extension neither hears changes nor reads.
    store
        .update(cx, |store, cx| {
            store.revoke_lathe_capabilities("test-lathe-extension-v2".into(), cx)
        })
        .await
        .expect("revoking capabilities");
    settle_reload(&store, cx).await;
    assert!(!store.read_with(cx, |store, _| store.wants_lathe_diagnostics()));
    let error = run("list-diagnostics", cx)
        .await
        .expect_err("reading diagnostics without the capability");
    assert!(
        format!("{error:#}").contains("diagnostics:read"),
        "{error:#}"
    );
}

/// Extensions built with `lathe_extension_api` 0.2.0-alpha.1 don't export
/// `diagnostics-handler`. They must keep loading and working, and never be
/// sent diagnostics changes, even with `diagnostics:read` granted.
#[gpui::test]
async fn test_lathe_extension_v0_2_alpha1_still_loads(cx: &mut TestAppContext) {
    init_test(cx);
    cx.executor().allow_parking();
    let (store, _extensions_dir) =
        install_lathe_test_extension("test-lathe-extension-v2-alpha1", cx).await;
    let ui = Arc::new(FakeLatheUi::default());
    store.read_with(cx, |store, _| store.wasm_host.set_lathe_ui(ui.clone()));

    let loaded = |cx: &mut TestAppContext| {
        store.read_with(cx, |store, _| {
            store
                .wasm_extensions
                .iter()
                .find(|(manifest, _)| manifest.id.as_ref() == "test-lathe-extension-v2-alpha1")
                .map(|(_, extension)| {
                    (
                        extension.lathe_commands.clone(),
                        extension.lathe_listens_for_diagnostics,
                        extension
                            .lathe_capabilities
                            .contains(&crate::wasm_host::lathe::LatheCapability::DiagnosticsRead),
                    )
                })
                .expect("the alpha.1 extension loads")
        })
    };
    let (commands, listens, can_read) = loaded(cx);
    assert!(can_read, "dev extensions get what they declare");
    assert!(!listens, "alpha.1 has no diagnostics handler");
    assert!(!store.read_with(cx, |store, _| store.wants_lathe_diagnostics()));

    store
        .update(cx, |store, cx| {
            store.dispatch_lathe_diagnostics_changed(
                std::iter::once("codacy".to_string()).collect(),
                cx,
            )
        })
        .await;
    assert!(
        Arc::ptr_eq(&loaded(cx).0, &commands),
        "a diagnostics change neither reaches nor reloads it"
    );

    store
        .update(cx, |store, cx| {
            store.run_lathe_command(
                "test-lathe-extension-v2-alpha1",
                "say-hello".into(),
                None,
                None,
                cx,
            )
        })
        .await
        .expect("running an alpha.1 command");
    assert_eq!(
        ui.status_text("test-lathe-extension-v2-alpha1"),
        Some(("hello from alpha.1".to_string(), None))
    );
    // Its `update-view` predates the `image` node, so it only links through
    // the legacy binding.
    let views = ui.views.lock();
    let view = views
        .get(&(
            Arc::<str>::from("test-lathe-extension-v2-alpha1"),
            Arc::<str>::from("hello"),
        ))
        .expect("the alpha.1 view arrives");
    assert!(matches!(
        &view.node(1).kind,
        crate::wasm_host::lathe_views::NodeKind::Text { text, .. } if text.as_ref() == "hello from alpha.1"
    ));
}

#[gpui::test]
async fn test_lathe_extension_v0_2_views(cx: &mut TestAppContext) {
    use crate::wasm_host::lathe::{LatheDockSide, LatheSurfaceEvent};
    use crate::wasm_host::lathe_views::{NodeKind, ViewEvent};

    init_test(cx);
    cx.executor().allow_parking();
    let (store, _extensions_dir) =
        install_lathe_test_extension("test-lathe-extension-v2", cx).await;
    let ui = Arc::new(FakeLatheUi::default());
    store.read_with(cx, |store, _| store.wasm_host.set_lathe_ui(ui.clone()));

    let api_version = store.read_with(cx, |store, _| {
        store
            .wasm_extensions
            .iter()
            .find(|(manifest, _)| manifest.id.as_ref() == "test-lathe-extension-v2")
            .and_then(|(_, extension)| extension.lathe_api_version.clone())
    });
    assert_eq!(
        api_version.map(|version| (version.major, version.minor)),
        Some((0, 2))
    );

    let key = (
        Arc::<str>::from("test-lathe-extension-v2"),
        Arc::<str>::from("counter"),
    );
    let texts = |ui: &FakeLatheUi| -> Vec<String> {
        let views = ui.views.lock();
        let Some(view) = views.get(&key) else {
            return Vec::new();
        };
        (0..view.len() as u32)
            .filter_map(|index| match &view.node(index).kind {
                NodeKind::Text { text, .. } => Some(text.to_string()),
                _ => None,
            })
            .collect()
    };
    let status = |ui: &FakeLatheUi| texts(ui).last().cloned().unwrap_or_default();
    let run = |command: &'static str, cx: &mut TestAppContext| {
        store.update(cx, |store, cx| {
            store.run_lathe_command("test-lathe-extension-v2", command.into(), None, None, cx)
        })
    };
    let send = |element: &'static str, event: ViewEvent, cx: &mut TestAppContext| {
        store.update(cx, |store, cx| {
            store.dispatch_lathe_view_event(
                "test-lathe-extension-v2",
                "counter".into(),
                element.into(),
                event,
                None,
                cx,
            )
        })
    };

    let surface = |event: LatheSurfaceEvent, cx: &mut TestAppContext| {
        store.update(cx, |store, cx| {
            store.dispatch_lathe_surface_event("test-lathe-extension-v2", event, None, None, cx)
        })
    };

    store.read_with(cx, |store, _| {
        let panels = store
            .lathe_panels()
            .map(|(_, panel)| (panel.id.to_string(), panel.dock))
            .collect::<Vec<_>>();
        assert_eq!(panels, vec![("counter".to_string(), LatheDockSide::Right)]);
        let previews = store
            .lathe_previews()
            .map(|(_, preview)| preview)
            .collect::<Vec<_>>();
        assert_eq!(previews.len(), 1);
        assert!(previews[0].matches("data.tsv") && !previews[0].matches("data.json"));
    });

    run("show-counter", cx)
        .await
        .expect("a 0.2 extension still runs 0.1 commands, and sends a view");
    assert_eq!(texts(&ui)[1], "Clicked 0 times");
    assert_eq!(
        ui.status_items
            .lock()
            .get("test-lathe-extension-v2")
            .map(|item| item.label.to_string()),
        Some("Counter".to_string())
    );

    surface(LatheSurfaceEvent::ViewShown("counter".into()), cx)
        .await
        .unwrap();
    assert!(
        status(&ui).ends_with("shown=true open_from_event=refused"),
        "a view-shown event is not something the user did, so it can't open files: {}",
        status(&ui)
    );
    assert!(ui.opened.lock().is_empty());

    surface(LatheSurfaceEvent::StatusItemClicked, cx)
        .await
        .expect("a status item click may open files");
    send("open", ViewEvent::Clicked, cx).await.unwrap();
    assert_eq!(
        ui.opened
            .lock()
            .iter()
            .map(|location| (location.path.clone(), location.row, location.column))
            .collect::<Vec<_>>(),
        vec![
            ("src/main.rs".to_string(), Some(2), Some(1)),
            ("/abs/notes.md".to_string(), None, None),
        ],
        "1-based lines and columns arrive 0-based"
    );

    send("todo", ViewEvent::MenuChosen("done".into()), cx)
        .await
        .unwrap();
    send("sort", ViewEvent::Selected("size".into()), cx)
        .await
        .unwrap();
    assert!(
        status(&ui).contains("menu=done sort=size"),
        "{}",
        status(&ui)
    );
    {
        let views = ui.views.lock();
        let view = views.get(&key).unwrap();
        let kinds = (0..view.len() as u32)
            .map(|index| &view.node(index).kind)
            .collect::<Vec<_>>();
        assert!(kinds.iter().any(|kind| matches!(kind, NodeKind::Select { selected: Some(value), .. } if value.as_ref() == "size")));
        assert!(
            kinds
                .iter()
                .any(|kind| matches!(kind, NodeKind::Progress { fraction: None, .. }))
        );
        assert!(
            kinds
                .iter()
                .any(|kind| matches!(kind, NodeKind::Markdown(_)))
        );
        assert!(kinds.iter().any(|kind| matches!(
            kind,
            NodeKind::Image { image, alt: Some(alt) }
                if image.format() == gpui::ImageFormat::Svg && alt.as_ref() == "A box"
        )));
        assert!(
            kinds
                .iter()
                .any(|kind| matches!(kind, NodeKind::ListItem { menu, .. } if menu.len() == 2))
        );
    }

    let csv = Arc::new(FakeLatheEditor::new("a,b\n1,2\n3,4\n", Vec::new()));
    store
        .update(cx, |store, cx| {
            store.dispatch_lathe_surface_event(
                "test-lathe-extension-v2",
                LatheSurfaceEvent::PreviewOpened {
                    preview_id: "csv".into(),
                    view_id: "preview-1".into(),
                    path: Some("data/a.csv".into()),
                    abs_path: None,
                },
                Some(csv),
                None,
                cx,
            )
        })
        .await
        .unwrap();
    let preview_key = (
        Arc::<str>::from("test-lathe-extension-v2"),
        Arc::<str>::from("preview-1"),
    );
    assert!(matches!(
        &ui.views.lock().get(&preview_key).map(|view| view.node(1).kind.clone()),
        Some(NodeKind::Text { text, .. }) if text.as_ref() == "csv data/a.csv 3 rows"
    ));
    let edited = Arc::new(FakeLatheEditor::new(
        "a,b\n1,2\n3,4\n5,6\n7,8\n",
        Vec::new(),
    ));
    store
        .update(cx, |store, cx| {
            store.dispatch_lathe_surface_event(
                "test-lathe-extension-v2",
                LatheSurfaceEvent::PreviewChanged("preview-1".into()),
                Some(edited),
                None,
                cx,
            )
        })
        .await
        .expect("preview-changed reaches the extension with the file readable");
    assert!(matches!(
        &ui.views.lock().get(&preview_key).map(|view| view.node(1).kind.clone()),
        Some(NodeKind::Text { text, .. }) if text.as_ref() == "csv data/a.csv 5 rows"
    ));
    surface(LatheSurfaceEvent::PreviewClosed("preview-1".into()), cx)
        .await
        .unwrap();
    surface(LatheSurfaceEvent::ViewHidden("counter".into()), cx)
        .await
        .unwrap();
    assert!(status(&ui).contains("shown=false"), "{}", status(&ui));

    send("increment", ViewEvent::Clicked, cx).await.unwrap();
    send("increment", ViewEvent::Clicked, cx).await.unwrap();
    assert_eq!(texts(&ui)[1], "Clicked 2 times");

    send("filter", ViewEvent::InputChanged("rs".into()), cx)
        .await
        .unwrap();
    send("filter", ViewEvent::Submitted("rs".into()), cx)
        .await
        .unwrap();
    send("hidden", ViewEvent::Toggled(true), cx).await.unwrap();
    assert!(
        status(&ui).starts_with("filter=rs submitted=rs hidden=true "),
        "{}",
        status(&ui)
    );
    {
        let views = ui.views.lock();
        let view = views.get(&key).unwrap();
        let input_value = (0..view.len() as u32).find_map(|index| match &view.node(index).kind {
            NodeKind::TextInput { value, .. } => Some(value.to_string()),
            _ => None,
        });
        assert_eq!(
            input_value.as_deref(),
            Some("rs"),
            "the input value round-trips"
        );
    }

    let error = send("filter", ViewEvent::Clicked, cx)
        .await
        .expect_err("the extension rejects an event it doesn't expect");
    assert!(
        format!("{error:#}").contains("unexpected event"),
        "{error:#}"
    );

    // Virtual list rows come from the extension, a page at a time.
    let rows = |start: u32, count: u32, cx: &mut TestAppContext| {
        store.update(cx, |store, cx| {
            store.lathe_provide_rows(
                "test-lathe-extension-v2",
                "counter".into(),
                "files".into(),
                start,
                count,
                cx,
            )
        })
    };
    let row_ids = |rows: Vec<NodeKind>| {
        rows.into_iter()
            .filter_map(|row| match row {
                NodeKind::ListItem { id, .. } => Some(id.to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let first = row_ids(rows(0, 100, cx).await.unwrap());
    assert_eq!((first.len(), first[0].as_str()), (100, "file-0"));
    let last = row_ids(rows(200, 100, cx).await.unwrap());
    assert_eq!(last.len(), 50, "fewer rows at the end of a 250-row list");
    assert_eq!(
        rows(0, 5_000, cx).await.unwrap().len(),
        100,
        "Lathe never asks for more than 100 rows at once"
    );
    let error = rows(0, 1, cx)
        .await
        .expect_err("returning more rows than asked for is refused");
    assert!(format!("{error:#}").contains("asked for 1"), "{error:#}");

    // Decorations go to the buffer the command was run from.
    let editor = Arc::new(FakeLatheEditor::new("a TODO b TODO", Vec::new()));
    store
        .update(cx, |store, cx| {
            store.run_lathe_command(
                "test-lathe-extension-v2",
                "decorate".into(),
                Some(editor.clone()),
                None,
                cx,
            )
        })
        .await
        .expect("decorating the active buffer");
    {
        let decorations = editor.decorations.lock();
        assert_eq!(decorations.len(), 1);
        let (layer, decorations) = &decorations[0];
        assert_eq!(layer, "todos");
        assert_eq!(
            decorations
                .iter()
                .map(|decoration| (
                    decoration.range.clone(),
                    decoration.message.as_deref().map(str::to_string)
                ))
                .collect::<Vec<_>>(),
            vec![
                (2..6, Some("todo".to_string())),
                (9..13, Some("todo".to_string()))
            ]
        );
    }
    let error = run("decorate", cx)
        .await
        .expect_err("decorations need a buffer");
    assert!(
        format!("{error:#}").contains("decorations need a buffer"),
        "{error:#}"
    );

    // File events reach a 0.2 extension with the file's path. A tab opening
    // has its buffer readable; a closed file has nothing to read.
    struct ClosedFile;
    impl crate::wasm_host::lathe::LatheEditorDelegate for ClosedFile {
        fn snapshot(
            &self,
            _cx: &mut gpui::AsyncApp,
        ) -> anyhow::Result<Option<crate::wasm_host::lathe::ActiveBufferSnapshot>> {
            Ok(None)
        }
        fn edit(
            &self,
            _version: u64,
            _edits: Vec<(std::ops::Range<usize>, String)>,
            _cx: &mut gpui::AsyncApp,
        ) -> anyhow::Result<()> {
            anyhow::bail!("closed")
        }
        fn select(
            &self,
            _version: u64,
            _ranges: Vec<std::ops::Range<usize>>,
            _cx: &mut gpui::AsyncApp,
        ) -> anyhow::Result<()> {
            anyhow::bail!("closed")
        }
        fn file_paths(&self, _cx: &mut gpui::AsyncApp) -> (Option<String>, Option<String>) {
            (
                Some("src/todo.rs".into()),
                Some("/project/src/todo.rs".into()),
            )
        }
    }
    let file_events_key = (
        Arc::<str>::from("test-lathe-extension-v2"),
        Arc::<str>::from("file-events"),
    );
    let file_event_text = |ui: &FakeLatheUi| {
        ui.views
            .lock()
            .get(&file_events_key)
            .and_then(|view| match &view.node(1).kind {
                NodeKind::Text { text, .. } => Some(text.to_string()),
                _ => None,
            })
    };
    use crate::wasm_host::lathe::LatheBufferEvent;
    for (event, buffer, expected) in [
        (
            LatheBufferEvent::BufferClosed,
            Arc::new(ClosedFile) as Arc<dyn crate::wasm_host::lathe::LatheEditorDelegate>,
            "FileEvent::BufferClosed src/todo.rs active_buffer=false",
        ),
        (
            LatheBufferEvent::TabClosed,
            Arc::new(ClosedFile),
            "FileEvent::TabClosed src/todo.rs active_buffer=false",
        ),
        (
            LatheBufferEvent::TabOpened,
            Arc::new(FakeLatheEditor::new("// TODO: x", Vec::new())),
            // The fake editor reports no paths; the buffer is readable.
            "FileEvent::TabOpened - active_buffer=true",
        ),
    ] {
        store
            .update(cx, |store, cx| {
                store.dispatch_lathe_buffer_event(event, buffer, cx)
            })
            .await;
        assert_eq!(file_event_text(&ui).as_deref(), Some(expected));
        // File events aren't something the user did.
        let agent_from_event =
            ui.views
                .lock()
                .get(&file_events_key)
                .and_then(|view| match &view.node(2).kind {
                    NodeKind::Text { text, .. } => Some(text.to_string()),
                    _ => None,
                });
        assert_eq!(
            agent_from_event.as_deref(),
            Some("agent_from_event=refused")
        );
        let pull_request_from_event =
            ui.views
                .lock()
                .get(&file_events_key)
                .and_then(|view| match &view.node(3).kind {
                    NodeKind::Text { text, .. } => Some(text.to_string()),
                    _ => None,
                });
        assert_eq!(
            pull_request_from_event.as_deref(),
            Some("pull_request_from_event=refused")
        );
    }
    assert!(ui.agent_threads.lock().is_empty());
    assert!(ui.opened_pull_requests.lock().is_empty());

    run("hide-counter", cx)
        .await
        .expect("removing a view, twice, succeeds");
    assert!(!ui.views.lock().contains_key(&key), "the view is gone");
    assert!(ui.status_items.lock().is_empty(), "the status item is gone");

    let error = run("bad-view", cx)
        .await
        .expect_err("a view with a cycle is refused");
    assert!(format!("{error:#}").contains("more than once"), "{error:#}");

    store
        .update(cx, |store, cx| {
            store.revoke_lathe_capabilities("test-lathe-extension-v2".into(), cx)
        })
        .await
        .unwrap();
    let error = send("increment", ViewEvent::Clicked, cx)
        .await
        .expect_err("views need the ui:views permission");
    assert!(
        format!("{error:#}").contains("allowed to show views"),
        "{error:#}"
    );
}
