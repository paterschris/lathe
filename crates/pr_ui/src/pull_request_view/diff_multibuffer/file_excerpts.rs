use super::*;

/// Reconstructs a file's diff buffer from the unified patch (changed hunks plus a
/// few context lines) and adds it to the multibuffer. Cheap; no network.
pub(super) async fn add_patch_file(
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

/// Builds a changed file whose patch the host withheld (GitHub does when a single
/// file's diff is too large) by diffing its full base and head content. Shows
/// the changed hunks plus a window around each review comment, like a file
/// built from a patch. The base is read at the merge base when the host reports
/// one (see [`unpatched_base_revision`]).
pub(super) async fn add_unpatched_file(
    multibuffer: &Entity<MultiBuffer>,
    file: &ParsedDiffFile,
    comments: &[&PullRequestReviewComment],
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
    let base_text = match file.old_path.as_deref() {
        Some(old_path) => {
            let base_revision = build_context
                .unpatched_base
                .as_deref()
                .context("pull request base revision unavailable")?;
            Some(
                build_context
                    .provider
                    .get_file_content(
                        &build_context.remote,
                        old_path,
                        base_revision,
                        build_context.auth.clone(),
                        build_context.http_client.clone(),
                    )
                    .await?,
            )
        }
        None => None,
    };
    if base_text.as_deref() == Some(head_text.as_str()) && comments.is_empty() {
        return Ok(None);
    }

    let rel_path: Arc<RelPath> = RelPath::from_unix_str(&file.path)
        .with_context(|| format!("unsupported path {}", file.path))?
        .into();
    let blob = pr_diff_file(rel_path.clone(), worktree_id, file.deleted, &file.path);
    let buffer = build_buffer(head_text, blob, language_registry, cx).await?;
    let buffer_diff = build_buffer_diff(base_text, &buffer, language_registry, cx).await?;
    let file_diff = buffer_diff.clone();

    let excerpt_buffer = buffer.clone();
    multibuffer.update(cx, |multibuffer, cx| {
        let snapshot = excerpt_buffer.read(cx).snapshot();
        let max_point = snapshot.max_point();
        let mut ranges: Vec<Range<Point>> = buffer_diff
            .read(cx)
            .snapshot(cx)
            .hunks(&snapshot)
            .map(|hunk| hunk.range)
            .collect();
        for comment in comments {
            ranges.push(comment_range(comment.line, max_point));
        }
        if ranges.is_empty() {
            ranges.push(Point::zero()..Point::zero());
        }
        ranges.sort_by_key(|range| range.start);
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

/// Builds a changed file from its full head content (so every commented line
/// exists) and diffs it against the base. Shows only the changed hunks plus a
/// window around each commented line.
pub(super) async fn add_changed_file_full(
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
    // A file listed with no hunks and a full patch (a pure rename) is unchanged,
    // so its base is its head.
    let base_from_hunks = if file.hunks.is_empty() {
        Some(Some(head_text.clone()))
    } else {
        base_from_patch(&head_text, &file.hunks)
    };
    let base_text = match base_from_hunks {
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
pub(super) async fn add_unchanged_file(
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
