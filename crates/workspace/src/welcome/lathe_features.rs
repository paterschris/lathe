use std::sync::Mutex;

use collections::HashSet;
use db::kvp::KeyValueStore;
use gpui::{
    Action, App, Context, Entity, FocusHandle, Task, WeakEntity, Window, linear_color_stop,
    linear_gradient,
};
use project::Project;
use telemetry::LatheFeature;
use ui::{KeyBinding, prelude::*};
use util::ResultExt;

use crate::{Open, Workspace, theme_customizer::OpenThemeCustomizer};

use super::WelcomePage;

/// Key-value store entry holding the cards whose feature has been used, as a JSON list of
/// card labels. Used cards leave the page so the next feature can take their place.
const USED_CARDS_KEY: &str = "welcome_lathe_cards_used";
const MAX_CARDS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Card {
    AiAccounts,
    GitGraph,
    PullRequests,
    SearchEverywhere,
    ThemeCustomizer,
    GitExplorer,
    MobileDevices,
}

/// What a card's feature needs before its button can open it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Needs {
    Nothing,
    Repository,
}

struct CardSpec {
    card: Card,
    icon: IconName,
    title: &'static str,
    description: &'static str,
    button: &'static str,
    action: CardAction,
    needs: Needs,
}

enum CardAction {
    /// Registered by a crate that depends on this one, so it's built by name.
    Named(&'static str),
    ThemeCustomizer,
}

impl CardAction {
    fn build(&self, cx: &App) -> Option<Box<dyn Action>> {
        match self {
            CardAction::Named(name) => cx.build_action(name, None).log_err(),
            CardAction::ThemeCustomizer => Some(OpenThemeCustomizer.boxed_clone()),
        }
    }
}

/// In the order cards are offered. The first `MAX_CARDS` that apply and haven't been used
/// are shown; using one lets the next take its place.
const CARDS: &[CardSpec] = &[
    CardSpec {
        card: Card::AiAccounts,
        icon: IconName::ZedAssistant,
        title: "Use several AI accounts",
        description: "Sign in to Claude, Codex or Copilot more than once and pick the account per thread.",
        button: "Add an AI Account",
        action: CardAction::Named("agent::AddAiAccount"),
        needs: Needs::Nothing,
    },
    CardSpec {
        card: Card::GitGraph,
        icon: IconName::GitGraph,
        title: "See your repo as a graph",
        description: "Check out, rebase, squash and reset right from the commit graph, with Undo.",
        button: "Open Git Graph",
        action: CardAction::Named("git_graph::Open"),
        needs: Needs::Repository,
    },
    CardSpec {
        card: Card::PullRequests,
        icon: IconName::PullRequest,
        title: "Review pull requests here",
        description: "GitHub, GitLab and Bitbucket pull requests, with comments, in the editor.",
        button: "Open Pull Requests",
        action: CardAction::Named("pull_request_panel::ToggleFocus"),
        needs: Needs::Repository,
    },
    CardSpec {
        card: Card::SearchEverywhere,
        icon: IconName::MagnifyingGlass,
        title: "Search Everywhere",
        description: "Files, symbols and actions from one box.",
        button: "Try Search Everywhere",
        action: CardAction::Named("search_everywhere::Toggle"),
        needs: Needs::Nothing,
    },
    CardSpec {
        card: Card::ThemeCustomizer,
        icon: IconName::Sliders,
        title: "Make the theme yours",
        description: "Change any of the 200+ theme colors and watch the editor update live.",
        button: "Open Theme Customizer",
        action: CardAction::ThemeCustomizer,
        needs: Needs::Nothing,
    },
    CardSpec {
        card: Card::GitExplorer,
        icon: IconName::GitBranch,
        title: "Browse branches, worktrees and stashes",
        description: "The git panel's Explorer tab puts them in one tree.",
        button: "Open the Explorer Tab",
        action: CardAction::Named("git_panel::ActivateExplorerTab"),
        needs: Needs::Repository,
    },
    CardSpec {
        card: Card::MobileDevices,
        icon: IconName::Phone,
        title: "Run your app on a device",
        description: "Build and run on emulators, simulators and real devices from the Mobile panel.",
        button: "Open the Mobile Panel",
        action: CardAction::Named("mobile_dev::ToggleFocus"),
        needs: Needs::Nothing,
    },
];

/// Actions the cards open by name, for a test where every crate has registered its actions.
pub fn card_action_names() -> Vec<&'static str> {
    CARDS
        .iter()
        .filter_map(|spec| match spec.action {
            CardAction::Named(name) => Some(name),
            CardAction::ThemeCustomizer => None,
        })
        .collect()
}

impl Card {
    /// Fixed label for the usage event and the used-cards list.
    fn label(self) -> &'static str {
        match self {
            Card::AiAccounts => "ai_accounts",
            Card::GitGraph => "git_graph",
            Card::PullRequests => "pr_review",
            Card::SearchEverywhere => "search_everywhere",
            Card::ThemeCustomizer => "theme_customizer",
            Card::GitExplorer => "git_explorer",
            Card::MobileDevices => "mobile_devices",
        }
    }

    fn feature(self) -> Option<LatheFeature> {
        match self {
            Card::AiAccounts => None,
            Card::GitGraph => Some(LatheFeature::GitGraph),
            Card::PullRequests => Some(LatheFeature::PullRequestReview),
            Card::SearchEverywhere => Some(LatheFeature::SearchEverywhere),
            Card::ThemeCustomizer => Some(LatheFeature::ThemeCustomizer),
            Card::GitExplorer => Some(LatheFeature::GitExplorer),
            Card::MobileDevices => Some(LatheFeature::MobileDevices),
        }
    }
}

/// Which "What Lathe adds" cards to show on the welcome page.
pub(super) struct LatheFeatureCards {
    used: HashSet<&'static str>,
    /// Filled in after construction: the page is often built while its workspace is
    /// being updated (Help > Show Welcome), when reading the workspace would panic.
    project: Option<Entity<Project>>,
    is_mobile_project: bool,
    _load_project: Task<()>,
}

impl LatheFeatureCards {
    pub(super) fn new(
        workspace: &WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<WelcomePage>,
    ) -> Self {
        let used = KeyValueStore::global(cx)
            .read_kvp(USED_CARDS_KEY)
            .log_err()
            .flatten()
            .and_then(|json| serde_json::from_str::<Vec<String>>(&json).log_err())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|label| {
                CARDS
                    .iter()
                    .map(|spec| spec.card.label())
                    .find(|known| *known == label)
            })
            .collect();
        Self {
            used,
            project: None,
            is_mobile_project: false,
            _load_project: load_project(workspace.clone(), window, cx),
        }
    }

    /// Adds features used anywhere this session, so their cards go even when the feature
    /// wasn't opened from here, and saves the list when it grew.
    fn sync_used_this_session(&mut self, cx: &App) {
        let mut changed = false;
        for feature in telemetry::lathe_features_used_this_session() {
            if let Some(spec) = CARDS
                .iter()
                .find(|spec| spec.card.feature() == Some(feature))
            {
                changed |= self.used.insert(spec.card.label());
            }
        }
        if changed {
            self.save(cx);
        }
    }

    fn mark_used(&mut self, card: Card, cx: &App) {
        if self.used.insert(card.label()) {
            self.save(cx);
        }
    }

    fn save(&self, cx: &App) {
        let mut labels: Vec<&str> = self.used.iter().copied().collect();
        labels.sort_unstable();
        let Some(json) = serde_json::to_string(&labels).log_err() else {
            return;
        };
        let kvp = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            kvp.write_kvp(USED_CARDS_KEY.to_string(), json)
                .await
                .log_err();
        })
        .detach();
    }

    fn visible_cards(&self, ai_enabled: bool) -> Vec<&'static CardSpec> {
        let mut cards: Vec<&'static CardSpec> = CARDS
            .iter()
            .filter(|spec| !self.used.contains(spec.card.label()))
            .filter(|spec| spec.card != Card::AiAccounts || ai_enabled)
            .filter(|spec| spec.card != Card::MobileDevices || self.is_mobile_project)
            .collect();
        // In an Expo or React Native project the Mobile panel is the most relevant card.
        if let Some(index) = cards
            .iter()
            .position(|spec| spec.card == Card::MobileDevices)
        {
            let mobile = cards.remove(index);
            cards.insert(0, mobile);
        }
        cards.truncate(MAX_CARDS);
        cards
    }
}

/// Reads the workspace's project once the caller is done updating the workspace, then
/// looks for `react-native` or `expo` in the `package.json` at the root of each folder.
fn load_project(
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut Context<WelcomePage>,
) -> Task<()> {
    cx.spawn_in(window, async move |this, cx| {
        let Some((project, fs, roots)) = workspace
            .read_with(cx, |workspace, cx| {
                let project = workspace.project().clone();
                let roots: Vec<_> = project
                    .read(cx)
                    .visible_worktrees(cx)
                    .map(|worktree| worktree.read(cx).abs_path())
                    .collect();
                (project, workspace.app_state().fs.clone(), roots)
            })
            .log_err()
        else {
            return;
        };
        this.update(cx, |this, cx| {
            this.lathe_cards.project = Some(project);
            cx.notify();
        })
        .log_err();

        for root in roots {
            let Ok(manifest) = fs.load(&root.join("package.json")).await else {
                continue;
            };
            if manifest.contains("\"react-native\"") || manifest.contains("\"expo\"") {
                this.update(cx, |this, cx| {
                    this.lathe_cards.is_mobile_project = true;
                    cx.notify();
                })
                .log_err();
                return;
            }
        }
    })
}

/// Reports each card's first appearance in an app session, so clicks can be compared with
/// how often the card was offered.
fn report_shown(card: Card) {
    static SHOWN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let Ok(mut shown) = SHOWN.lock() else {
        return;
    };
    if shown.contains(&card.label()) {
        return;
    }
    shown.push(card.label());
    drop(shown);
    telemetry::event!("Welcome Card Shown", card = card.label());
}

impl WelcomePage {
    /// Whether the cards have the project and spotted the mobile project, for tests.
    #[cfg(test)]
    pub(crate) fn lathe_cards_loaded_for_test(&self) -> bool {
        self.lathe_cards.project.is_some() && self.lathe_cards.is_mobile_project
    }

    pub(super) fn render_lathe_cards(
        &mut self,
        first_tab_index: usize,
        ai_enabled: bool,
        cx: &mut Context<Self>,
    ) -> Option<(AnyElement, usize)> {
        self.lathe_cards.sync_used_this_session(cx);
        let has_repository = self
            .lathe_cards
            .project
            .as_ref()
            .is_some_and(|project| !project.read(cx).repositories(cx).is_empty());
        let cards = self.lathe_cards.visible_cards(ai_enabled);
        if cards.is_empty() {
            return None;
        }
        let card_count = cards.len();
        let mut card_elements = Vec::with_capacity(card_count);
        for (index, spec) in cards.into_iter().enumerate() {
            report_shown(spec.card);
            let ready = spec.needs == Needs::Nothing || has_repository;
            card_elements.push(self.render_lathe_card(spec, ready, first_tab_index + index, cx));
        }
        let element = v_flex()
            .w_full()
            .child(super::SectionHeader::new("What Lathe Adds"))
            .child(v_flex().gap_2().children(card_elements))
            .into_any_element();
        Some((element, card_count))
    }

    fn render_lathe_card(
        &self,
        spec: &'static CardSpec,
        ready: bool,
        tab_index: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let action = spec.action.build(cx);
        let key_binding = action.as_ref().filter(|_| ready).map(|action| {
            KeyBinding::for_action_in(action.as_ref(), &self.focus_handle, cx)
                .size(rems_from_px(12_f32))
        });
        let button_label = if ready {
            spec.button
        } else {
            "Open a Git Repository"
        };
        let focus_handle: FocusHandle = self.focus_handle.clone();

        v_flex()
            .w_full()
            .p_2()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(colors.border_variant)
            .bg(linear_gradient(
                360.,
                linear_color_stop(colors.panel_background, 1.0),
                linear_color_stop(colors.editor_background, 0.45),
            ))
            .child(
                h_flex()
                    .gap_1p5()
                    .child(
                        Icon::new(spec.icon)
                            .color(Color::Muted)
                            .size(IconSize::Small),
                    )
                    .child(Label::new(spec.title)),
            )
            .child(
                Label::new(spec.description)
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                Button::new(SharedString::from(spec.card.label()), button_label)
                    .full_width()
                    .tab_index(tab_index as isize)
                    .style(ButtonStyle::Outlined)
                    .when_some(key_binding, |button, key_binding| {
                        button.key_binding(key_binding)
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        telemetry::event!(
                            "Welcome Card Clicked",
                            card = spec.card.label(),
                            ready = ready
                        );
                        if !ready {
                            focus_handle.dispatch_action(&Open::DEFAULT, window, cx);
                            return;
                        }
                        let Some(action) = spec.action.build(cx) else {
                            return;
                        };
                        this.lathe_cards.mark_used(spec.card, cx);
                        cx.notify();
                        focus_handle.dispatch_action(action.as_ref(), window, cx);
                    })),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cards_without_detection(
        used: &[&'static str],
        is_mobile_project: bool,
    ) -> LatheFeatureCards {
        LatheFeatureCards {
            used: used.iter().copied().collect(),
            project: None,
            is_mobile_project,
            _load_project: Task::ready(()),
        }
    }

    fn shown(cards: &LatheFeatureCards, ai_enabled: bool) -> Vec<&'static str> {
        cards
            .visible_cards(ai_enabled)
            .into_iter()
            .map(|spec| spec.card.label())
            .collect()
    }

    #[test]
    fn shows_the_first_five_unused_cards() {
        let cards = cards_without_detection(&[], false);
        assert_eq!(
            shown(&cards, true),
            [
                "ai_accounts",
                "git_graph",
                "pr_review",
                "search_everywhere",
                "theme_customizer"
            ]
        );
    }

    #[test]
    fn used_cards_make_room_for_the_next_feature() {
        let cards = cards_without_detection(&["git_graph", "search_everywhere"], false);
        assert_eq!(
            shown(&cards, true),
            [
                "ai_accounts",
                "pr_review",
                "theme_customizer",
                "git_explorer"
            ]
        );
    }

    #[test]
    fn mobile_card_only_in_mobile_projects_and_first() {
        assert!(!shown(&cards_without_detection(&[], false), true).contains(&"mobile_devices"));
        assert_eq!(
            shown(&cards_without_detection(&[], true), true)[0],
            "mobile_devices"
        );
    }

    #[test]
    fn ai_card_hidden_when_ai_is_off() {
        assert!(!shown(&cards_without_detection(&[], false), false).contains(&"ai_accounts"));
    }

    #[test]
    fn card_labels_are_unique_and_short() {
        let labels: Vec<_> = CARDS.iter().map(|spec| spec.card.label()).collect();
        let unique: HashSet<_> = labels.iter().collect();
        assert_eq!(unique.len(), labels.len());
        // The usage export only keeps short labels.
        assert!(labels.iter().all(|label| label.len() <= 40));
    }
}
