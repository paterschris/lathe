use super::*;

pub struct CompareFilePicker {
    pub(super) picker: Entity<Picker<CompareFilePickerDelegate>>,
}

impl CompareFilePicker {
    pub(super) fn new(
        target: CompareTarget,
        recent_matches: Vec<PathMatch>,
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let delegate = CompareFilePickerDelegate {
            compare_file_picker: cx.entity().downgrade(),
            workspace,
            project,
            target,
            recent_matches,
            matches: Vec::new(),
            selected_index: 0,
            cancel_flag: Arc::new(AtomicBool::new(false)),
        };
        let picker = cx.new(|cx| Picker::uniform_list(delegate, window, cx));
        Self { picker }
    }
}

impl ModalView for CompareFilePicker {}

impl EventEmitter<DismissEvent> for CompareFilePicker {}

impl Focusable for CompareFilePicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for CompareFilePicker {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("CompareFilePicker")
            .w(rems(34.))
            .child(self.picker.clone())
    }
}

pub struct CompareFilePickerDelegate {
    compare_file_picker: WeakEntity<CompareFilePicker>,
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    target: CompareTarget,
    recent_matches: Vec<PathMatch>,
    pub(super) matches: Vec<PathMatch>,
    pub(super) selected_index: usize,
    cancel_flag: Arc<AtomicBool>,
}

pub(super) fn recent_matches(
    workspace: &Workspace,
    target: &ProjectPath,
    cx: &App,
) -> Vec<PathMatch> {
    let include_root_name = workspace.visible_worktrees(cx).count() > 1;
    let project = workspace.project().read(cx);
    workspace
        .recent_navigation_history(Some(20), cx)
        .into_iter()
        .filter(|(project_path, _)| project_path != target)
        .map(|(project_path, _)| {
            let path_prefix = include_root_name
                .then(|| {
                    project
                        .worktree_for_id(project_path.worktree_id, cx)
                        .map(|worktree| worktree.read(cx).root_name().into())
                })
                .flatten()
                .unwrap_or_else(RelPath::empty_arc);
            PathMatch {
                score: 0.,
                positions: Vec::new(),
                worktree_id: project_path.worktree_id.to_usize(),
                path: project_path.path,
                path_prefix,
                distance_to_relative_ancestor: 0,
                is_dir: false,
            }
        })
        .collect()
}

impl CompareFilePickerDelegate {
    fn is_browse_row(&self, index: usize) -> bool {
        index >= self.matches.len()
    }

    fn abs_path_for_match(&self, path_match: &PathMatch, cx: &App) -> Option<PathBuf> {
        let worktree = self
            .project
            .read(cx)
            .worktree_for_id(WorktreeId::from_usize(path_match.worktree_id), cx)?;
        Some(worktree.read(cx).absolutize(&path_match.path))
    }

    fn browse_outside_project(&self, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let target_path = self.target.abs_path.clone();
        let cursor = self.target.cursor;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Compare".into()),
        });
        let workspace = self.workspace.clone();
        window
            .spawn(cx, async move |cx| {
                let Some(old_path) = paths
                    .await
                    .log_err()
                    .and_then(|result| result.log_err())
                    .flatten()
                    .and_then(|paths| paths.into_iter().next())
                else {
                    return;
                };
                cx.update(|window, cx| {
                    open_file_diff(old_path, &target_path, cursor, workspace, window, cx);
                })
                .log_err();
            })
            .detach();
    }
}

impl PickerDelegate for CompareFilePickerDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "compare file picker"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        format!("Compare {} with…", self.target.file_name).into()
    }

    fn match_count(&self) -> usize {
        self.matches.len() + 1
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        index: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = index;
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        self.cancel_flag.store(true, atomic::Ordering::Relaxed);
        let query = query.trim().to_string();
        if query.is_empty() {
            self.matches = self.recent_matches.clone();
            self.selected_index = 0;
            cx.notify();
            return Task::ready(());
        }

        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.cancel_flag = cancel_flag.clone();
        let worktrees = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .collect::<Vec<_>>();
        let include_root_name = worktrees.len() > 1;
        let candidate_sets = worktrees
            .into_iter()
            .map(|worktree| {
                let worktree = worktree.read(cx);
                PathMatchCandidateSet {
                    snapshot: worktree.snapshot(),
                    include_ignored: worktree.root_entry().is_some_and(|entry| entry.is_ignored),
                    include_root_name,
                    candidates: project::Candidates::Files,
                }
            })
            .collect::<Vec<_>>();
        let relative_to = Some(self.target.project_path.path.clone());
        let target_project_path = self.target.project_path.clone();
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |picker, cx| {
            let matches = fuzzy::match_path_sets(
                candidate_sets.as_slice(),
                query.as_str(),
                &relative_to,
                false,
                100,
                &cancel_flag,
                executor,
            )
            .await;
            if cancel_flag.load(atomic::Ordering::Relaxed) {
                return;
            }
            picker
                .update(cx, |picker, cx| {
                    picker.delegate.matches = matches
                        .into_iter()
                        .filter(|path_match| {
                            !(WorktreeId::from_usize(path_match.worktree_id)
                                == target_project_path.worktree_id
                                && path_match.path == target_project_path.path)
                        })
                        .collect();
                    picker.delegate.selected_index = 0;
                    cx.notify();
                })
                .log_err();
        })
    }

    fn confirm(&mut self, _secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        if self.is_browse_row(self.selected_index) {
            self.browse_outside_project(window, cx);
        } else if let Some(old_path) = self
            .matches
            .get(self.selected_index)
            .and_then(|path_match| self.abs_path_for_match(path_match, cx))
        {
            open_file_diff(
                old_path,
                &self.target.abs_path,
                self.target.cursor,
                self.workspace.clone(),
                window,
                cx,
            );
        }
        self.dismissed(window, cx);
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.compare_file_picker
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .log_err();
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        if self.is_browse_row(index) {
            return Some(
                ListItem::new(index)
                    .inset(true)
                    .spacing(ListItemSpacing::Sparse)
                    .toggle_state(selected)
                    .start_slot(Icon::new(IconName::FolderOpen).color(Color::Muted))
                    .child(Label::new("Browse for a file outside the project…")),
            );
        }

        let path_match = self.matches.get(index)?;
        let path_style = self.project.read(cx).path_style(cx);
        let full_path = if path_match.path_prefix.is_empty() {
            path_match.path.display(path_style).to_string()
        } else {
            path_match
                .path_prefix
                .join(&path_match.path)
                .display(path_style)
                .to_string()
        };
        let file_name = path_match
            .path
            .file_name()
            .map(|name| name.to_string())
            .unwrap_or_else(|| full_path.clone());
        let name_start = full_path.len().saturating_sub(file_name.len());
        let (directory_positions, name_positions): (Vec<usize>, Vec<usize>) = path_match
            .positions
            .iter()
            .partition(|position| **position < name_start);
        let name_positions = name_positions
            .into_iter()
            .map(|position| position - name_start)
            .collect::<Vec<_>>();
        let directory = full_path.get(..name_start).unwrap_or_default().to_string();
        let icon = FileIcons::get_icon(Path::new(&file_name), cx)
            .map(Icon::from_path)
            .unwrap_or_else(|| Icon::new(IconName::File))
            .color(Color::Muted);

        Some(
            ListItem::new(index)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .start_slot(icon)
                .child(
                    h_flex()
                        .gap_2()
                        .min_w_0()
                        .child(HighlightedLabel::new(file_name, name_positions))
                        .child(
                            HighlightedLabel::new(directory, directory_positions)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                ),
        )
    }
}
