use super::*;

/// Builds a read-only multibuffer of per-file diffs, the same kind the git panel
/// renders for staged changes.
///
/// Files without comments are reconstructed cheaply from the unified patch.
/// Files that carry review comments are built from their full head content
/// (fetched from the host) so a comment on an unchanged line still has a real row
/// to anchor to; only the relevant rows are shown (the changed hunks plus a
/// window around each commented line). Comments on files that are not part of the
/// diff at all are surfaced the same way, as content-only windows.
pub(super) async fn build_diff_multibuffer(
    files: &[ParsedDiffFile],
    comments: &[PullRequestReviewComment],
    build_context: &DiffBuildContext,
    project: Entity<Project>,
    cx: &mut AsyncApp,
) -> Result<(Option<Entity<MultiBuffer>>, Vec<DiffFileMap>)> {
    let (language_registry, worktree_id) = cx.update(|cx| {
        let project = project.read(cx);
        (
            project.languages().clone(),
            project
                .worktrees(cx)
                .next()
                .map(|worktree| worktree.read(cx).id()),
        )
    });
    let Some(worktree_id) = worktree_id else {
        return Ok((None, Vec::new()));
    };

    let multibuffer = cx.new(|_| MultiBuffer::new(Capability::ReadOnly));
    let mut file_maps = Vec::new();
    let mut handled_paths: HashSet<String> = HashSet::default();

    for file in files {
        let comments_for_file: Vec<&PullRequestReviewComment> = comments
            .iter()
            .filter(|comment| paths_match(&file.path, comment.path.as_ref()))
            .collect();

        let map = if comments_for_file.is_empty() && file.hunks.is_empty() {
            add_unpatched_file(
                &multibuffer,
                file,
                build_context,
                worktree_id,
                &language_registry,
                cx,
            )
            .await
        } else if comments_for_file.is_empty() {
            add_patch_file(&multibuffer, file, worktree_id, &language_registry, cx).await
        } else {
            handled_paths.insert(file.path.clone());
            // Build from full content so each commented line exists; fall back to
            // the patch reconstruction if the fetch fails.
            match add_changed_file_full(
                &multibuffer,
                file,
                &comments_for_file,
                build_context,
                worktree_id,
                &language_registry,
                cx,
            )
            .await
            {
                Ok(map) => Ok(map),
                Err(error) => {
                    log::warn!(
                        "full content for {} failed: {error:?}; using patch instead",
                        file.path
                    );
                    add_patch_file(&multibuffer, file, worktree_id, &language_registry, cx).await
                }
            }
        };
        match map {
            Ok(Some(map)) => file_maps.push(map),
            Ok(None) => {}
            Err(error) => log::warn!("building diff for {} failed: {error:?}", file.path),
        }
    }

    // Comments on files that are not part of the diff (unchanged code): fetch the
    // file and show only the rows around each comment.
    let mut standalone: HashMap<String, Vec<&PullRequestReviewComment>> = HashMap::default();
    for comment in comments {
        let path = comment.path.as_ref();
        if path.is_empty() || handled_paths.contains(path) {
            continue;
        }
        if files.iter().any(|file| paths_match(&file.path, path)) {
            continue;
        }
        standalone
            .entry(path.to_string())
            .or_default()
            .push(comment);
    }
    for (path, file_comments) in standalone {
        match add_unchanged_file(
            &multibuffer,
            &path,
            &file_comments,
            build_context,
            worktree_id,
            &language_registry,
            cx,
        )
        .await
        {
            Ok(Some(map)) => file_maps.push(map),
            Ok(None) => {}
            Err(error) => log::warn!("content for unchanged {path} failed: {error:?}"),
        }
    }

    let multibuffer = (!file_maps.is_empty()).then_some(multibuffer);
    Ok((multibuffer, file_maps))
}

/// Reconstructs a file's diff buffer from the unified patch (changed hunks plus a
/// few context lines) and adds it to the multibuffer. Cheap; no network.
async fn add_patch_file(
    multibuffer: &Entity<MultiBuffer>,
    file: &ParsedDiffFile,
    worktree_id: WorktreeId,
    language_registry: &Arc<LanguageRegistry>,
    cx: &mut AsyncApp,
) -> Result<Option<DiffFileMap>> {
    let ReconstructedFile {
        base_text: old_text,
        head_text: new_text,
        line_to_row,
        old_line_to_row,
    } = reconstruct_file_texts(file);
    if new_text.is_empty() && old_text.is_none() {
        return Ok(None);
    }
    let Ok(rel_path) = RelPath::from_unix_str(&file.path) else {
        return Ok(None);
    };
    let rel_path: Arc<RelPath> = rel_path.into();
    let blob = pr_diff_file(
        rel_path.clone(),
        worktree_id,
        new_text.is_empty(),
        &file.path,
    );
    let buffer = build_buffer(new_text, blob, language_registry, cx).await?;
    let buffer_diff = build_buffer_diff(old_text, &buffer, language_registry, cx).await?;
    let file_diff = buffer_diff.clone();

    let excerpt_buffer = buffer.clone();
    multibuffer.update(cx, |multibuffer, cx| {
        let snapshot = excerpt_buffer.read(cx).snapshot();
        let excerpt_ranges = vec![Point::zero()..snapshot.max_point()];
        multibuffer.set_excerpts_for_path(
            PathKey::with_sort_prefix(FILE_NAMESPACE_SORT_PREFIX, rel_path.clone()),
            excerpt_buffer,
            excerpt_ranges,
            multibuffer_context_lines(cx),
            cx,
        );
        multibuffer.add_diff(buffer_diff, cx);
    });
    Ok(Some(DiffFileMap {
        path: file.path.clone(),
        buffer,
        diff: Some(file_diff),
        line_to_row,
        old_line_to_row,
        full_content: false,
    }))
}

/// Builds a changed file that arrived without hunks (GitHub omits the patch for
/// a file whose own diff is too large, and for binaries) by diffing its full
/// base and head content. The base is fetched at the target branch's tip, since
/// there is no patch to undo against the head; a pure rename with identical
/// content has nothing to show and is skipped.
async fn add_unpatched_file(
    multibuffer: &Entity<MultiBuffer>,
    file: &ParsedDiffFile,
    build_context: &DiffBuildContext,
    worktree_id: WorktreeId,
    language_registry: &Arc<LanguageRegistry>,
    cx: &mut AsyncApp,
) -> Result<Option<DiffFileMap>> {
    let head_text = if file.deleted {
        String::new()
    } else {
        let head_sha = build_context
            .head_sha
            .as_deref()
            .context("pull request head SHA unavailable")?;
        build_context
            .provider
            .get_file_content(
                &build_context.remote,
                &file.path,
                head_sha,
                build_context.auth.clone(),
                build_context.http_client.clone(),
            )
            .await?
    };
    let base_text = match (file.old_path.as_deref(), build_context.base_sha.as_deref()) {
        (Some(old_path), Some(base_sha)) => Some(
            build_context
                .provider
                .get_file_content(
                    &build_context.remote,
                    old_path,
                    base_sha,
                    build_context.auth.clone(),
                    build_context.http_client.clone(),
                )
                .await?,
        ),
        (Some(_), None) => anyhow::bail!("pull request base SHA unavailable"),
        (None, _) => None,
    };
    if base_text.as_deref() == Some(head_text.as_str()) {
        return Ok(None);
    }

    let Ok(rel_path) = RelPath::from_unix_str(&file.path) else {
        return Ok(None);
    };
    let rel_path: Arc<RelPath> = rel_path.into();
    let blob = pr_diff_file(rel_path.clone(), worktree_id, file.deleted, &file.path);
    let buffer = build_buffer(head_text, blob, language_registry, cx).await?;
    let buffer_diff = build_buffer_diff(base_text, &buffer, language_registry, cx).await?;
    let file_diff = buffer_diff.clone();

    let excerpt_buffer = buffer.clone();
    multibuffer.update(cx, |multibuffer, cx| {
        let snapshot = excerpt_buffer.read(cx).snapshot();
        let excerpt_ranges = vec![Point::zero()..snapshot.max_point()];
        multibuffer.set_excerpts_for_path(
            PathKey::with_sort_prefix(FILE_NAMESPACE_SORT_PREFIX, rel_path.clone()),
            excerpt_buffer,
            excerpt_ranges,
            multibuffer_context_lines(cx),
            cx,
        );
        multibuffer.add_diff(buffer_diff, cx);
    });
    Ok(Some(DiffFileMap {
        path: file.path.clone(),
        buffer,
        diff: Some(file_diff),
        line_to_row: HashMap::default(),
        old_line_to_row: HashMap::default(),
        full_content: true,
    }))
}

/// Builds a changed file from its full head content (so every commented line
/// exists) and diffs it against the base. Shows only the changed hunks plus a
/// window around each commented line.
async fn add_changed_file_full(
    multibuffer: &Entity<MultiBuffer>,
    file: &ParsedDiffFile,
    comments: &[&PullRequestReviewComment],
    build_context: &DiffBuildContext,
    worktree_id: WorktreeId,
    language_registry: &Arc<LanguageRegistry>,
    cx: &mut AsyncApp,
) -> Result<Option<DiffFileMap>> {
    let head_sha = build_context
        .head_sha
        .as_deref()
        .context("pull request head SHA unavailable")?;
    let head_text = build_context
        .provider
        .get_file_content(
            &build_context.remote,
            &file.path,
            head_sha,
            build_context.auth.clone(),
            build_context.http_client.clone(),
        )
        .await?;
    // The base is the file as the PR's patch says it was: the head with the
    // patch's hunks undone. The patch is diffed against the merge base, while
    // `base_sha` is the target branch's tip, so diffing against that would show
    // every change the target gained since the branch was cut as if this PR made
    // it. Only when the patch doesn't fit the head (it went stale under us) does
    // it fall back to fetching the target's copy. A file added in this PR has no
    // base, so a fetch failure there is non-fatal.
    let base_text = match base_from_patch(&head_text, &file.hunks) {
        Some(base) => base,
        None => match build_context.base_sha.as_deref() {
            Some(base_sha) => build_context
                .provider
                .get_file_content(
                    &build_context.remote,
                    &file.path,
                    base_sha,
                    build_context.auth.clone(),
                    build_context.http_client.clone(),
                )
                .await
                .ok(),
            None => None,
        },
    };

    let Ok(rel_path) = RelPath::from_unix_str(&file.path) else {
        return Ok(None);
    };
    let rel_path: Arc<RelPath> = rel_path.into();
    let blob = pr_diff_file(rel_path.clone(), worktree_id, false, &file.path);
    let buffer = build_buffer(head_text, blob, language_registry, cx).await?;
    let buffer_diff = build_buffer_diff(base_text, &buffer, language_registry, cx).await?;
    let file_diff = buffer_diff.clone();

    let excerpt_buffer = buffer.clone();
    multibuffer.update(cx, |multibuffer, cx| {
        let snapshot = excerpt_buffer.read(cx).snapshot();
        let max_point = snapshot.max_point();
        let mut ranges: Vec<Range<Point>> = Vec::new();
        for hunk in &file.hunks {
            if let Some((start, end)) = hunk_new_span(hunk) {
                ranges.push(line_range(start, end, max_point));
            }
        }
        for comment in comments {
            ranges.push(comment_range(comment.line, max_point));
        }
        if ranges.is_empty() {
            ranges.push(Point::zero()..Point::zero());
        }
        multibuffer.set_excerpts_for_path(
            PathKey::with_sort_prefix(FILE_NAMESPACE_SORT_PREFIX, rel_path.clone()),
            excerpt_buffer,
            ranges,
            multibuffer_context_lines(cx),
            cx,
        );
        multibuffer.add_diff(buffer_diff, cx);
    });
    Ok(Some(DiffFileMap {
        path: file.path.clone(),
        buffer,
        diff: Some(file_diff),
        line_to_row: HashMap::default(),
        old_line_to_row: HashMap::default(),
        full_content: true,
    }))
}

/// Fetches a file that is unchanged in the PR but carries comments, and shows
/// just the rows around each comment, with no diff highlighting.
async fn add_unchanged_file(
    multibuffer: &Entity<MultiBuffer>,
    path: &str,
    comments: &[&PullRequestReviewComment],
    build_context: &DiffBuildContext,
    worktree_id: WorktreeId,
    language_registry: &Arc<LanguageRegistry>,
    cx: &mut AsyncApp,
) -> Result<Option<DiffFileMap>> {
    let head_sha = build_context
        .head_sha
        .as_deref()
        .context("pull request head SHA unavailable")?;
    let head_text = build_context
        .provider
        .get_file_content(
            &build_context.remote,
            path,
            head_sha,
            build_context.auth.clone(),
            build_context.http_client.clone(),
        )
        .await?;
    let Ok(rel_path) = RelPath::from_unix_str(path) else {
        return Ok(None);
    };
    let rel_path: Arc<RelPath> = rel_path.into();
    let blob = pr_diff_file(rel_path.clone(), worktree_id, false, path);
    let buffer = build_buffer(head_text, blob, language_registry, cx).await?;

    let excerpt_buffer = buffer.clone();
    multibuffer.update(cx, |multibuffer, cx| {
        let snapshot = excerpt_buffer.read(cx).snapshot();
        let max_point = snapshot.max_point();
        let mut ranges: Vec<Range<Point>> = comments
            .iter()
            .map(|comment| comment_range(comment.line, max_point))
            .collect();
        if ranges.is_empty() {
            ranges.push(Point::zero()..Point::zero());
        }
        multibuffer.set_excerpts_for_path(
            PathKey::with_sort_prefix(FILE_NAMESPACE_SORT_PREFIX, rel_path.clone()),
            excerpt_buffer,
            ranges,
            multibuffer_context_lines(cx),
            cx,
        );
    });
    Ok(Some(DiffFileMap {
        path: path.to_string(),
        buffer,
        diff: None,
        line_to_row: HashMap::default(),
        old_line_to_row: HashMap::default(),
        full_content: true,
    }))
}

/// Builds the synthetic [`language::File`] for a diff buffer from its path.
fn pr_diff_file(
    path: Arc<RelPath>,
    worktree_id: WorktreeId,
    is_deleted: bool,
    full_path: &str,
) -> Arc<dyn File> {
    let display_name = full_path
        .rsplit('/')
        .next()
        .unwrap_or(full_path)
        .to_string();
    Arc::new(PrDiffFile {
        path,
        worktree_id,
        is_deleted,
        display_name,
    }) as Arc<dyn File>
}

/// New-file line span (1-based, inclusive) that a hunk covers, or `None` if it
/// adds no new-side lines (a pure deletion).
fn hunk_new_span(hunk: &ParsedDiffHunk) -> Option<(u32, u32)> {
    let new_len = hunk
        .lines
        .iter()
        .filter(|line| {
            matches!(
                line,
                ParsedDiffLine::Context(_) | ParsedDiffLine::Addition(_)
            )
        })
        .count() as u32;
    (new_len > 0).then(|| (hunk.new_start, hunk.new_start + new_len - 1))
}

/// Converts a 1-based inclusive line span to a `Point` range clamped to the
/// buffer.
fn line_range(start_line: u32, end_line: u32, max_point: Point) -> Range<Point> {
    let start = Point::new(start_line.saturating_sub(1), 0).min(max_point);
    let end = Point::new(end_line.saturating_sub(1), 0).min(max_point);
    start..end
}

/// Single-line `Point` range for a comment's line (or the file top when it pins
/// no line), clamped to the buffer.
fn comment_range(line: Option<u32>, max_point: Point) -> Range<Point> {
    let row = line.unwrap_or(1).saturating_sub(1);
    let point = Point::new(row, 0).min(max_point);
    point..point
}
