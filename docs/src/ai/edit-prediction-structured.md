---
title: Structured Edit Prediction Requests
description: Request and reply formats for the structured prompt format of OpenAI-compatible edit prediction servers.
---

# Structured Edit Prediction Requests

With `"prompt_format": "structured"`, Zed sends an `open_ai_compatible_api` server the same structured context its hosted model receives, instead of a text prompt, and accepts a unified diff in reply. The diff can edit any existing file in the project, not just the area around the cursor, so the editor can offer to jump to a prediction elsewhere. This is meant for an adapter that builds its own prompt for a model of its choice. Neither `model` nor `max_output_tokens` is sent in this mode, but `model` must still be set to a non-empty name: Zed ignores `open_ai_compatible_api` settings without one.

```json [settings]
{
  "edit_predictions": {
    "provider": "open_ai_compatible_api",
    "open_ai_compatible_api": {
      "api_url": "http://localhost:8080/predict",
      "model": "my-adapter",
      "prompt_format": "structured"
    }
  }
}
```

Zed sends a `POST` to `api_url` with an uncompressed JSON body, an `Authorization: Bearer <key>` header when an API key is set, and `X-Zed-Predict-Edits-Mode` (`eager` or `subtle`) and `X-Zed-Predict-Edits-Trigger` headers:

```json
{
  "cursor_path": "my-project/src/main.rs",
  "cursor_position": { "row": 1, "column": 14 },
  "events": [
    {
      "event": "BufferChange",
      "path": "my-project/src/main.rs",
      "old_path": "my-project/src/main.rs",
      "diff": "@@ -1,3 +1,3 @@\n...",
      "old_range": { "start": 12, "end": 20 },
      "new_range": { "start": 12, "end": 24 },
      "predicted": false,
      "in_open_source_repo": false
    }
  ],
  "editable_context": [
    {
      "path": "my-project/src/main.rs",
      "max_row": 3,
      "excerpts": [
        {
          "row_range": { "start": 0, "end": 3 },
          "text": "fn main() {\n    let total = add(1, 2);\n}\n",
          "order": 0,
          "context_source": "current_file"
        }
      ],
      "in_open_source_repo": false
    }
  ],
  "related_files": [
    {
      "path": "my-project/src/math.rs",
      "max_row": 40,
      "excerpts": [
        {
          "row_range": { "start": 12, "end": 13 },
          "text": "fn add(a: i32, b: i32) -> i32 {\n    a + b",
          "order": 1,
          "context_source": "lsp"
        }
      ],
      "in_open_source_repo": false
    }
  ],
  "syntax_ranges": [{ "start": 0, "end": 40 }],
  "active_buffer_diagnostics": [
    {
      "severity": 1,
      "message": "cannot find function `add`",
      "snippet": "    let total = add(1, 2);",
      "snippet_buffer_row_range": { "start": 1, "end": 2 },
      "diagnostic_range_in_snippet": { "start": 16, "end": 19 }
    }
  ],
  "in_open_source_repo": false,
  "can_collect_data": false
}
```

- Paths start with the worktree's name. Rows and columns are zero-based, and `column` counts UTF-8 bytes from the start of the line. `row_range` ends are exclusive, except in `related_files`.
- `events` lists recent edits, oldest first, as unified diffs; `old_range` and `new_range` are byte offsets.
- `editable_context` holds excerpts of files the model may edit: the cursor's file and recently edited files.
- `related_files` holds definitions of symbols near the cursor, found by the language server in other files. They are for reference: base patches on `editable_context`. `row_range` ends are inclusive here. A lower `order` means closer to the cursor. A file can appear in both lists. The definitions are looked up in the background, so they can lag behind the cursor, and the field is left out when there are none.
- `in_open_source_repo` and `can_collect_data` are Zed's data-collection flags. `can_collect_data` is `true` only when you have allowed edit prediction data collection and every file involved is in an open-source repository; then the request also includes `repo_url`, the repository's remote URL. With a custom server, these go to that server, not to Zed.
- `syntax_ranges` are byte offsets in the cursor's file of the syntax nodes containing the cursor, innermost first. `active_buffer_diagnostics` are diagnostics near the cursor, with LSP severity numbers (1 is an error). Both are left out when empty.

The server must reply with a 2xx status and this JSON body:

```json
{
  "request_id": "any-unique-id",
  "patch": "--- a/my-project/src/math.rs\n+++ b/my-project/src/math.rs\n@@ -1,3 +1,3 @@\n-fn add(a: i32, b: i32) -> i32 {\n+fn add(a: i64, b: i64) -> i64 {\n     a + b\n }\n",
  "model_version": "optional-version-label"
}
```

- `patch` is a unified diff that modifies one existing file, which can differ from the cursor's file. Use the paths from the request, prefixed with `a/` on the `---` line and `b/` on the `+++` line, as `git diff` writes them. Without the prefixes, a path in a worktree named `a` or `b` is misread. Wrap a path that contains whitespace, `"` or `\` (as Windows paths do) in double quotes, escaping `"` and `\` with a backslash, as in `--- "a/my project/main.rs"`.
- Zed finds each hunk by its context and removed lines, so include enough of them to be unique; line numbers in `@@` headers only break ties. A hunk with neither (such as an insertion from `diff -U0`) is refused unless the file is empty or the hunk inserts before the first line (`@@ -0,0 ...`).
- If the file has no trailing newline, follow its last line with `\ No newline at end of file`, on the old side, the new side or both, as `diff -u` does.
- Added text may contain `<|user_cursor|>` to place the cursor after the prediction is accepted.
- An empty `patch` means no prediction. A non-2xx status or invalid JSON is reported as an error.
