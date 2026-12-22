//! See [Telemetry in Zed](https://zed.dev/docs/telemetry) for additional information.
use futures::channel::mpsc;
pub use serde_json;
use std::sync::{Mutex, OnceLock};
pub use telemetry_events::FlexibleEvent as Event;

/// Macro to create telemetry events and send them to the telemetry queue.
///
/// By convention, the name should be "Noun Verbed", e.g. "Keymap Changed"
/// or "Project Diagnostics Opened".
///
/// The properties can be any value that implements serde::Serialize.
///
/// ```
/// # let url = "https://example.com";
/// telemetry::event!("Keymap Changed", version = "1.0.0");
/// telemetry::event!("Documentation Viewed", url, source = "Extension Upsell");
/// ```
///
/// If you want to debug logging in development, export `RUST_LOG=telemetry=trace`
#[macro_export]
macro_rules! event {
    ($name:expr) => {{
        let event = $crate::Event {
            event_type: $name.to_string(),
            event_properties: std::collections::HashMap::new(),
        };
        $crate::send_event(event);
    }};
    ($name:expr, $($key:ident $(= $value:expr)?),+ $(,)?) => {{
        let event = $crate::Event {
            event_type: $name.to_string(),
            event_properties: std::collections::HashMap::from([
                $(
                    (stringify!($key).to_string(),
                        $crate::serde_json::value::to_value(&$crate::serialize_property!($key $(= $value)?))
                            .unwrap_or_else(|_| $crate::serde_json::to_value(&()).unwrap())
                    ),
                )+
            ]),
        };
        $crate::send_event(event);
    }};
}

#[macro_export]
macro_rules! serialize_property {
    ($key:ident) => {
        $key
    };
    ($key:ident = $value:expr) => {
        $value
    };
}

pub fn send_event(event: Event) {
    if let Some(queue) = TELEMETRY_QUEUE.get() {
        queue.unbounded_send(event).ok();
    }
}

pub fn init(tx: mpsc::UnboundedSender<Event>) {
    TELEMETRY_QUEUE.set(tx).ok();
}

static TELEMETRY_QUEUE: OnceLock<mpsc::UnboundedSender<Event>> = OnceLock::new();

/// Lathe-only features whose use is counted. Labels are fixed here, never built from user
/// input, because they're exported to Lathe's usage analytics as-is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LatheFeature {
    GitGraph,
    GitExplorer,
    MergeEditor,
    InteractiveRebase,
    PullRequestReview,
    PeekDefinition,
    ThemeCustomizer,
    MobileDevices,
    ExtraWindow,
    GitUndo,
    SearchEverywhere,
}

impl LatheFeature {
    pub fn label(self) -> &'static str {
        match self {
            Self::GitGraph => "git_graph",
            Self::GitExplorer => "git_explorer",
            Self::MergeEditor => "merge_editor",
            Self::InteractiveRebase => "interactive_rebase",
            Self::PullRequestReview => "pr_review",
            Self::PeekDefinition => "peek_definition",
            Self::ThemeCustomizer => "theme_customizer",
            Self::MobileDevices => "mobile_devices",
            Self::ExtraWindow => "extra_window",
            Self::GitUndo => "git_undo",
            Self::SearchEverywhere => "search_everywhere",
        }
    }
}

static LATHE_FEATURES_USED: Mutex<Vec<LatheFeature>> = Mutex::new(Vec::new());

/// Records that a Lathe feature was used. Only the first use of each feature in an app
/// session is sent, so the event says which features a person uses, not how often, and
/// call sites in hot paths stay cheap.
pub fn lathe_feature_used(feature: LatheFeature) {
    let Ok(mut reported) = LATHE_FEATURES_USED.lock() else {
        return;
    };
    if reported.contains(&feature) {
        return;
    }
    reported.push(feature);
    drop(reported);
    event!("Lathe Feature Used", feature = feature.label());
}

/// The Lathe features used so far in this app session, whether or not telemetry is on.
pub fn lathe_features_used_this_session() -> Vec<LatheFeature> {
    LATHE_FEATURES_USED
        .lock()
        .map(|used| used.clone())
        .unwrap_or_default()
}
