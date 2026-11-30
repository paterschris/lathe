use std::{collections::BTreeMap, collections::HashSet, path::PathBuf, sync::Arc};

use anyhow::{Context as _, Result};
use gpui::{AppContext, DismissEvent, Entity, EventEmitter, Focusable, SharedString, Task};
use picker::Picker;
use remote::{DockerConnectionOptions, RemoteConnectionOptions};
use ui::{
    App, Color, Context, HighlightedLabel, Icon, IconName, IconSize, InteractiveElement, Label,
    LabelCommon, LabelSize, ListItem, ParentElement, Render, Styled, StyledExt, Toggleable, Window,
    div, h_flex, rems, v_flex,
};
use util::ResultExt as _;
use workspace::{ModalView, MultiWorkspace};

use crate::open_remote_project;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RunningContainer {
    pub id: String,
    pub name: String,
    pub image: String,
    pub use_podman: bool,
}

impl RunningContainer {
    fn cli(&self) -> &'static str {
        container_cli(self.use_podman)
    }
}

fn container_cli(use_podman: bool) -> &'static str {
    if use_podman { "podman" } else { "docker" }
}

const PS_FORMAT: &str = "{{.ID}}\t{{.Names}}\t{{.Image}}";
const INSPECT_FORMAT: &str = "{{.Config.User}}\t{{.Config.WorkingDir}}";

fn parse_ps_output(output: &str, use_podman: bool) -> Vec<RunningContainer> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let id = fields.next()?.trim();
            if id.is_empty() {
                return None;
            }
            // Podman can render multiple names as `[a b]`; the first one is enough to label it.
            let name = fields
                .next()
                .unwrap_or_default()
                .trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .split([' ', ','])
                .next()
                .unwrap_or_default()
                .to_string();
            let image = fields.next().unwrap_or_default().trim().to_string();
            Some(RunningContainer {
                id: id.to_string(),
                name: if name.is_empty() {
                    id.to_string()
                } else {
                    name
                },
                image,
                use_podman,
            })
        })
        .collect()
}

/// Merges container lists from both CLIs. On Linux the `docker` command is often
/// podman's compatibility shim, so the same container can show up twice; the
/// podman entry wins because it was listed first.
fn merge_containers(lists: Vec<Vec<RunningContainer>>) -> Vec<RunningContainer> {
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    for container in lists.into_iter().flatten() {
        let short_id: String = container.id.chars().take(12).collect();
        if seen.insert(short_id) {
            merged.push(container);
        }
    }
    merged
}

async fn list_containers_with(use_podman: bool) -> Result<Vec<RunningContainer>> {
    let cli = container_cli(use_podman);
    let output = util::command::new_command(cli)
        .args(["ps", "--format", PS_FORMAT])
        .output()
        .await
        .with_context(|| format!("running `{cli} ps`"))?;
    anyhow::ensure!(
        output.status.success(),
        "`{cli} ps` failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(parse_ps_output(
        &String::from_utf8_lossy(&output.stdout),
        use_podman,
    ))
}

/// Lists running containers from podman and docker. A missing or broken CLI is
/// only an error when neither one works, since most machines have just one.
async fn list_running_containers() -> Result<Vec<RunningContainer>> {
    let (podman, docker) = futures::join!(list_containers_with(true), list_containers_with(false));
    match (podman, docker) {
        (Err(podman_error), Err(docker_error)) => Err(anyhow::anyhow!(
            "Could not list containers with podman ({podman_error:#}) or docker ({docker_error:#})"
        )),
        (podman, docker) => {
            let lists = [podman, docker]
                .into_iter()
                .filter_map(|result| result.log_err())
                .collect();
            Ok(merge_containers(lists))
        }
    }
}

/// Picks the folder to open: the image's working directory when it sets one,
/// otherwise the user's home, since opening `/` would index the whole filesystem.
fn choose_starting_dir(working_dir: &str, home: &str) -> String {
    let working_dir = working_dir.trim();
    if !working_dir.is_empty() && working_dir != "/" {
        return working_dir.to_string();
    }
    let home = home.trim();
    if home.is_empty() {
        "/".to_string()
    } else {
        home.to_string()
    }
}

async fn resolve_attach_target(
    container: &RunningContainer,
) -> Result<(DockerConnectionOptions, PathBuf)> {
    let cli = container.cli();
    let inspect = util::command::new_command(cli)
        .args(["inspect", "--format", INSPECT_FORMAT, &container.id])
        .output()
        .await
        .with_context(|| format!("running `{cli} inspect`"))?;
    anyhow::ensure!(
        inspect.status.success(),
        "`{cli} inspect` failed: {}",
        String::from_utf8_lossy(&inspect.stderr).trim()
    );
    let inspect_output = String::from_utf8_lossy(&inspect.stdout);
    let mut fields = inspect_output.trim_end_matches(['\r', '\n']).split('\t');
    let configured_user = fields.next().unwrap_or_default().trim();
    let working_dir = fields.next().unwrap_or_default().trim().to_string();
    // An image with no USER runs as root, and `exec -u` needs an explicit value.
    let remote_user = if configured_user.is_empty() {
        "root".to_string()
    } else {
        configured_user.to_string()
    };

    let home = util::command::new_command(cli)
        .args([
            "exec",
            "-u",
            &remote_user,
            &container.id,
            "sh",
            "-c",
            "printf %s \"$HOME\"",
        ])
        .output()
        .await
        .with_context(|| format!("running `{cli} exec` to find the home directory"))?;
    let home = if home.status.success() {
        String::from_utf8_lossy(&home.stdout).to_string()
    } else {
        log::warn!(
            "could not read $HOME in container {}: {}",
            container.name,
            String::from_utf8_lossy(&home.stderr).trim()
        );
        String::new()
    };

    let options = DockerConnectionOptions {
        name: container.name.clone(),
        container_id: container.id.clone(),
        remote_user,
        upload_binary_over_docker_exec: false,
        use_podman: container.use_podman,
        remote_env: BTreeMap::new(),
    };
    Ok((
        options,
        PathBuf::from(choose_starting_dir(&working_dir, &home)),
    ))
}

#[derive(Clone, Debug)]
struct ContainerSelected {
    secondary: bool,
    container: RunningContainer,
}

#[derive(Clone, Debug)]
struct ContainerPickerDismissed;

enum ContainerList {
    Loading,
    Loaded(Vec<RunningContainer>),
    Failed(SharedString),
}

pub(crate) struct ContainerPickerDelegate {
    selected_index: usize,
    containers: ContainerList,
    matches: Vec<fuzzy_nucleo::StringMatch>,
}

impl ContainerPickerDelegate {
    fn new() -> Self {
        Self {
            selected_index: 0,
            containers: ContainerList::Loading,
            matches: Vec::new(),
        }
    }

    fn loaded_containers(&self) -> &[RunningContainer] {
        match &self.containers {
            ContainerList::Loaded(containers) => containers,
            ContainerList::Loading | ContainerList::Failed(_) => &[],
        }
    }
}

impl EventEmitter<ContainerSelected> for Picker<ContainerPickerDelegate> {}

impl EventEmitter<ContainerPickerDismissed> for Picker<ContainerPickerDelegate> {}

impl picker::PickerDelegate for ContainerPickerDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "running-container-picker"
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        ix: usize,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = ix;
        cx.notify();
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        Arc::from("Attach to a running container…")
    }

    fn no_matches_text(&self, _window: &mut Window, _cx: &mut App) -> Option<SharedString> {
        Some(match &self.containers {
            ContainerList::Loading => "Looking for running containers…".into(),
            ContainerList::Failed(message) => message.clone(),
            ContainerList::Loaded(containers) if containers.is_empty() => {
                "No running podman or docker containers".into()
            }
            ContainerList::Loaded(_) => "No matches".into(),
        })
    }

    fn update_matches(
        &mut self,
        query: String,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        use fuzzy_nucleo::StringMatchCandidate;
        use ordered_float::OrderedFloat;

        let candidates = self
            .loaded_containers()
            .iter()
            .enumerate()
            .map(|(id, container)| StringMatchCandidate::new(id, &container.name))
            .collect::<Vec<_>>();

        self.matches = fuzzy_nucleo::match_strings(
            &candidates,
            query.trim_start(),
            fuzzy_nucleo::StringMatchOptions {
                max_results: fuzzy_nucleo::MaxResults::limit::<100>(),
                ..Default::default()
            },
        );
        self.matches.sort_unstable_by_key(|m| m.candidate_id);

        self.selected_index = self
            .matches
            .iter()
            .enumerate()
            .rev()
            .max_by_key(|(_, m)| OrderedFloat(m.score))
            .map(|(index, _)| index)
            .unwrap_or(0);

        Task::ready(())
    }

    fn confirm(&mut self, secondary: bool, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(container) = self
            .matches
            .get(self.selected_index)
            .and_then(|matched| self.loaded_containers().get(matched.candidate_id))
        else {
            return;
        };
        cx.emit(ContainerSelected {
            secondary,
            container: container.clone(),
        });
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        cx.emit(ContainerPickerDismissed);
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let matched = self.matches.get(ix)?;
        let container = self.loaded_containers().get(matched.candidate_id)?;
        let short_id: String = container.id.chars().take(12).collect();
        Some(
            ListItem::new(ix)
                .toggle_state(selected)
                .inset(true)
                .spacing(ui::ListItemSpacing::Sparse)
                .child(
                    h_flex()
                        .flex_grow_1()
                        .gap_3()
                        .child(Icon::new(IconName::Box).color(Color::Muted))
                        .child(
                            v_flex()
                                .child(HighlightedLabel::new(
                                    matched.string.clone(),
                                    matched.positions.clone(),
                                ))
                                .child(
                                    Label::new(format!(
                                        "{} · {} · {short_id}",
                                        container.cli(),
                                        container.image
                                    ))
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                                ),
                        ),
                )
                .end_slot(
                    Icon::new(IconName::ArrowRight)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                ),
        )
    }
}

pub(crate) struct ContainerAttachModal {
    create_new_window: bool,
    picker: Entity<Picker<ContainerPickerDelegate>>,
    _subscriptions: [gpui::Subscription; 2],
    _load_containers: Task<()>,
}

impl ContainerAttachModal {
    pub fn new(create_new_window: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let picker = cx
            .new(|cx| Picker::uniform_list(ContainerPickerDelegate::new(), window, cx).embedded());

        let selected = cx.subscribe_in(
            &picker,
            window,
            |this, _, event: &ContainerSelected, window, cx| {
                this.confirm(event.container.clone(), event.secondary, window, cx);
            },
        );
        let dismissed = cx.subscribe_in(
            &picker,
            window,
            |this, _, _: &ContainerPickerDismissed, window, cx| {
                this.cancel(&menu::Cancel, window, cx);
            },
        );

        let load_containers = cx.spawn_in(window, {
            let picker = picker.downgrade();
            async move |_, cx| {
                let containers = cx.background_spawn(list_running_containers()).await;
                picker
                    .update_in(cx, |picker, window, cx| {
                        picker.delegate.containers = match containers {
                            Ok(containers) => ContainerList::Loaded(containers),
                            Err(error) => {
                                log::error!("{error:#}");
                                ContainerList::Failed(
                                    "Could not run podman or docker. Is either installed and on your PATH?"
                                        .into(),
                                )
                            }
                        };
                        picker.refresh(window, cx);
                    })
                    .log_err();
            }
        });

        Self {
            create_new_window,
            picker,
            _subscriptions: [selected, dismissed],
            _load_containers: load_containers,
        }
    }

    fn confirm(
        &mut self,
        container: RunningContainer,
        secondary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let app_state = workspace::AppState::global(cx);
        let replace_current_window = if self.create_new_window {
            secondary
        } else {
            !secondary
        };
        let open_options = workspace::OpenOptions {
            requesting_window: window.window_handle().downcast::<MultiWorkspace>(),
            open_mode: if replace_current_window {
                workspace::OpenMode::Activate
            } else {
                workspace::OpenMode::NewWindow
            },
            ..Default::default()
        };

        cx.emit(DismissEvent);
        cx.spawn_in(window, async move |_, cx| {
            let result = async {
                let (options, starting_dir) = cx
                    .background_spawn(async move { resolve_attach_target(&container).await })
                    .await?;
                open_remote_project(
                    RemoteConnectionOptions::Docker(options),
                    vec![starting_dir],
                    app_state,
                    open_options,
                    cx,
                )
                .await
            }
            .await;
            if let Err(error) = result {
                log::error!("Failed to attach to container: {error:#}");
                cx.prompt(
                    gpui::PromptLevel::Critical,
                    "Failed to attach to container",
                    Some(&format!("{error:#}")),
                    &["OK"],
                )
                .await
                .ok();
            }
        })
        .detach();
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl ModalView for ContainerAttachModal {}

impl Focusable for ContainerAttachModal {
    fn focus_handle(&self, cx: &App) -> gpui::FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl EventEmitter<DismissEvent> for ContainerAttachModal {}

impl Render for ContainerAttachModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl ui::IntoElement {
        div()
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(Self::cancel))
            .elevation_3(cx)
            .w(rems(34.))
            .flex_1()
            .overflow_hidden()
            .child(self.picker.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_docker_ps_output() {
        let output = "065b131ecb71\tlocalstack\tlocalstack/localstack-pro:3\n\
                      294ca4f844d6\tbackend-redis-1\tredis:7-alpine\n\n";
        let containers = parse_ps_output(output, false);
        assert_eq!(
            containers,
            vec![
                RunningContainer {
                    id: "065b131ecb71".into(),
                    name: "localstack".into(),
                    image: "localstack/localstack-pro:3".into(),
                    use_podman: false,
                },
                RunningContainer {
                    id: "294ca4f844d6".into(),
                    name: "backend-redis-1".into(),
                    image: "redis:7-alpine".into(),
                    use_podman: false,
                },
            ]
        );
    }

    #[test]
    fn parses_bracketed_podman_names_and_missing_name() {
        let containers = parse_ps_output("abc123\t[web proxy]\tnginx\ndef456\t\talpine\n", true);
        assert_eq!(containers[0].name, "web");
        assert_eq!(containers[1].name, "def456");
        assert!(containers.iter().all(|container| container.use_podman));
    }

    #[test]
    fn merge_drops_docker_shim_duplicates() {
        let podman = parse_ps_output("0123456789abcdef\tweb\tnginx\n", true);
        let docker = parse_ps_output(
            "0123456789ab\tweb\tnginx\nfedcba987654\tdb\tpostgres\n",
            false,
        );
        let merged = merge_containers(vec![podman, docker]);
        assert_eq!(merged.len(), 2);
        assert!(merged[0].use_podman);
        assert_eq!(merged[1].name, "db");
    }

    #[test]
    fn starting_dir_prefers_working_dir_then_home() {
        assert_eq!(choose_starting_dir("/app", "/root"), "/app");
        assert_eq!(choose_starting_dir("/", "/home/dev"), "/home/dev");
        assert_eq!(choose_starting_dir("", "/root\n"), "/root");
        assert_eq!(choose_starting_dir("", ""), "/");
    }
}
