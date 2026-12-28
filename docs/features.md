# What makes Lathe different

Lathe is a fork of [Zed](https://zed.dev). This page is the full list of what the fork changes or adds on top of upstream. The [README](../README.md) just carries the summary.

There's a second reason this page exists. Every entry below is fork code sitting right next to upstream code, and an upstream merge resolved the wrong way can quietly delete one: it still compiles, nothing fails, the feature is just gone. That's happened three times now. So when I sync upstream, this is the checklist of what to go verify.

Roughly ordered by how far each one is from stock Zed. One caveat on the git entry: upstream already has a commit graph, a tabbed git panel, worktree support, and single-file history, so that section only covers what Lathe puts on top of them.

1. [Mobile development](#mobile-development-expo--react-native) - a panel for Expo and bare React Native projects
2. [Extensions](#extensions) - an extension API past Zed's (commands, buffer edits, file events, terminal tasks, and in the 0.2 alpha, panels, previews and editor highlights) behind per-extension permissions, more registries, install from a URL, disable and recommend extensions. [Build your own](#build-your-own) from the template
3. [Merge conflicts and interactive rebase](#merge-conflicts-and-interactive-rebase) - a conflict resolution tab, a three-way merge editor with checkboxes that also merges files without conflict markers, a rebase dialog you can reorder, drag-and-drop rebase
4. [Pull request reviews](#pull-request-reviews) - GitHub, GitLab, Bitbucket, in the editor, with several accounts per host
5. [Code navigation](#code-navigation) - definitions and references open in a peek instead of a new tab
6. [AI agent integration](#ai-agent-integration) - sign into several accounts, control approval levels, per-workspace thread history, Keep/Reject review for edits external agents write to disk, and the Inline Assistant that Zed removed
7. [Lathe Companion](#lathe-companion) - follow and answer your agents, terminals and pull requests from your phone
8. [Theme and syntax highlighting](#theme-and-syntax-highlighting) - the default theme, plus a live customizer for all 200+ colors
9. [Git additions](#git-additions) - explorer tab, branch tree, rename the current branch, compare any two commits, graph context menus, multi-select, undo, Git Flow
10. [Jupyter notebooks](#jupyter-notebooks) - saving keeps your outputs, cells share one document, and the kernel picker finds your project's venv
11. [Docks and panels](#docks-and-panels) - two panels per dock, drag panels to any dock, every panel allowed in the bottom dock
12. [Terminal, windows, and workspaces](#terminal-windows-and-workspaces) - extra windows for editors and terminals, an awaiting-input indicator, workspace groups, per-window zoom
13. [Editor additions](#editor-additions) - color swatches and a color picker, Search Everywhere, Open Recent File, VS Code style file comparison, change marks outside git, project panel refresh
14. [AWS profiles](#aws-profiles) - a per-window profile selector
15. [Separate data from Zed](#separate-data-from-zed) - Lathe's own settings and data folders, imported from Zed on first launch

---

## Mobile development (Expo / React Native)

Lathe has a Mobile panel that works out what kind of project you opened, Expo or bare React Native, and shows only the workflows that apply to it.

For bare React Native it reads the project's own package scripts plus whatever run hints are in its README, then gives you iOS scheme and Android variant dropdowns that feed into those scripts. Android installs go through `gradlew :app:install<Variant>` and an `adb` launch, which sidesteps the React Native CLI's flavored-APK bug. Anything long-running (Metro, builds, any script you kick off) opens as an interactive terminal tab with its own scrollback.

The panel will also create Pixel phone, Pixel Tablet, and Pixel Fold AVDs without Android Studio, keep a live device list with per-app logcat, drive one-click debug build & run and EAS cloud builds, and install the entire Android toolchain for you: JDK 17, the Android SDK, licenses accepted, all into a directory Lathe manages. On macOS it does iOS too. There's a drop-in `.zed/tasks.json` template and a full setup walkthrough in [docs/mobile-development.md](mobile-development.md).

![Mobile Panel, iOS](../assets/screenshots/mobile-panel-ios.png)

Both toolchain sections report their own state, so you hear about a missing JDK or an unaccepted SDK license before a build fails instead of after. The action row follows whichever platform you're targeting: iOS gets **Boot simulator** and **Install pods**, Android swaps those out for **adb reverse** and builds against the emulator or device you've selected. Targets aren't exclusive either. An Android emulator and an iOS simulator can both be running, and both can take a build and deploy in the same pass. Physically connected devices show up in that same list, so live testing on real hardware doesn't mean leaving the editor either.

![Mobile Panel, Android](../assets/screenshots/mobile-panel-android.png)

---

## .NET debugging

Open a C# file and start the debugger: Lathe lists a `dotnet run` entry for every app in your solution (one per launch profile), a `dotnet test` entry for every test project, and one for the test under your cursor. You don't have to write a `debug.json`. Launch profiles from `launchSettings.json` are applied the way `dotnet run` applies them (environment variables, URLs, arguments). Debugging a test starts the test host paused and attaches to it. Lathe downloads [netcoredbg](https://github.com/Samsung/netcoredbg) on first use, and `.vscode/launch.json` files with `coreclr` configurations work too. Details are in [docs/src/languages/csharp.md](src/languages/csharp.md#debugging).

---

## Extensions

Zed extensions run in Lathe exactly as they do in Zed. On top of that, Lathe has its own extension API that lets an extension do things Zed's won't: add commands, read and edit the file you're in, react to files being opened or saved, and run commands in a terminal. It's an extra crate, [`lathe_extension_api`](https://crates.io/crates/lathe_extension_api) on crates.io ([API docs](https://docs.rs/lathe_extension_api)), that sits next to `zed_extension_api` in the same extension, so one extension can use both.

### Build your own

Start from **[lathe-extension-template](https://github.com/paterschris/lathe-extension-template)**. Click **Use this template** on GitHub and you've got a working Rust extension: a language-server starter, and in `examples/lathe-command`, a Lathe-only command built on the API. Install the folder with **Install Dev Extension** on the Extensions page; dev extensions get their permissions without asking, since that folder's yours.

- Every call and permission is in the crate's [README](../crates/lathe_extension_api/README.md). [docs.rs](https://docs.rs/lathe_extension_api) has the API reference.
- The sections below cover what an extension can do and which permission each part needs.
- Finished? Get it into Lathe's registry with a pull request to [lathe-extensions](https://github.com/paterschris/lathe-extensions). I review those. Steps are in its [CONTRIBUTING.md](https://github.com/paterschris/lathe-extensions/blob/main/CONTRIBUTING.md).

### What an extension can do

- **Commands.** Registered commands show up in the command palette under the extension's name. Bind one to a key with `["extension::RunCommand", { "extension_id": "...", "command": "..." }]`.
- **Read and edit the active file.** An extension gets a snapshot of the buffer (text, path, language, selections) and can apply edits as a single undo step or move the cursor. Every snapshot has a version, and an edit made against an older one is rejected, so an extension can't overwrite text it hasn't seen.
- **File events.** Run something when a file is opened, saved, or changed (after typing pauses). A handler gets two seconds. One that hangs is interrupted and the extension reloaded, and after three timeouts in a row its events pause until you reinstall or rebuild it.
- **Status bar text, notifications, text prompts, and pick lists.** Prompts can only come from a command you ran, never from an event, so nothing pops up on its own.
- **Terminal tasks.** Commands run as ordinary Lathe tasks in a terminal tab. Starting one with the same label as a task that's still running waits for it and reuses its tab, so saving three times doesn't stack up three terminals.
- **Settings.** `extension_settings.<extension id>` holds an extension's own settings, which it reads as JSON. A project's `.zed/settings.json` can set them too, but only once you've trusted the project.

API 0.2 is in Lathe 1.20 beta and 1.22 stable onward. It's still an alpha that can change between releases, so pin it exactly with `lathe_extension_api = "=0.2.0-alpha.7"`. It adds:

- **Views**: an extension describes a small UI (text, buttons, list items and trees, text inputs, checkboxes, dropdowns, right-click menus, progress, markdown, images (SVG, PNG, JPEG and WebP, new in 0.2.0-alpha.6), and virtual lists that load rows as you scroll) and Lathe draws it with its own components so it follows the theme.
- **File previews**: an extension can register a preview for file types (say `package.json`). On a matching file, click the extension button in the editor toolbar (or run "<Extension>: <Preview>" from the command palette) and the preview opens in a tab beside the editor, which stays open for editing. It redraws as you type, and comes back after a restart.
- **Panels**: extensions can add panels to the left, right or bottom dock. Each extension panel gets its own dock button and a "<Extension>: Toggle <Panel>" palette entry, and can be moved to any dock like a built-in panel. Drop one extension panel's button on another's to combine them into one panel with tabs; drag a tab out onto a dock to give it its own panel again.
- **Status bar items** that you can click.
- **Opening files**: an extension can open a file at a line, but only while handling something you did (a command, a click in its view, or a click on its status item).
- **Decorations**: highlights, underlines, gutter marks and short end-of-line messages in the editor, anchored to the text so they move with your edits.
- **Agent threads**: an extension can hand a task to an agent. Lathe asks which agent to use (the same picker as reviewing a pull request with an agent), then opens a new thread with it that starts with the extension's prompt. Only from something you did, and nothing starts if you dismiss the picker.
- **Diagnostics**: an extension can read the errors and warnings language servers report in your projects (all of them, or only from servers it names, such as its own) and hear when they change. It can also send commands to the language servers it provides itself, but not to anyone else's. Extensions built with `lathe_extension_api` 0.2.0-alpha.2 or newer get this; ones built with alpha.1 keep working without it.
- **Workspace files**: an extension can read, find and search files across the folders you have open, and hear when files change on disk. With your permission it can also edit several files at once, all or nothing, but only while handling something you did. Edits it doesn't save open in background tabs so you can see them. Private files (the `private_files` setting, like `.env`) and anything outside your open folders are off limits, and so is reading or changing the contents of files with more than one name (hard links). New in 0.2.0-alpha.4. From 0.2.0-alpha.5, with a separate permission you're asked for, it can also create, rename, move and delete files and folders, and copy files, again only while handling something you did. It never replaces a file with unsaved changes or a folder, only replaces a file at all when it asks to, and can delete to the trash or for good.

### Permissions

Each of those abilities is a separate capability the extension has to declare in `lathe_capabilities` in its `extension.toml`: `buffer:read`, `buffer:write`, `events:open`, `events:save`, `events:change`, `ui:status`, `ui:prompt`, and `tasks:spawn`, plus `ui:views`, `ui:decorations`, `diagnostics:read`, `agent:threads`, `workspace:read`, `workspace:write` and `workspace:manage` for API 0.2. Lathe 1.19 and older won't load an extension that asks for `ui:views` or `ui:decorations`, Lathe 1.28 and older won't load one that asks for `diagnostics:read`, builds before agent threads won't load one that asks for `agent:threads`, and builds before workspace files won't load one that asks for `workspace:read` or `workspace:write`, nor one that asks for `workspace:manage` before file operations. Installing from a registry or a URL asks you to allow them first, and the extension's card lists them with **Allow** and **Revoke** buttons, one at a time. Dev extensions are allowed automatically, since that folder is yours. Grants are kept in `lathe-grants.json`.

### Where extensions come from

- **More registries.** `extension_registries` lists static `index.json` registries to search next to Zed's. Lathe's own registry is on the list by default. Results are merged by extension id, and if Zed's API is down the list still fills from the others. Indexes are cached, so the Extensions page works offline, and downloads are checked against the sha256 in the index.
- **Install from a URL.** Paste a `.tar.gz` or a git URL into the Extensions page's search box to install from it.
- **Lathe-only extensions** declare `requires = ["lathe"]` and get a **Lathe** chip on their card. Registry cards leave out the download count, since static registries don't have one.
- **Your own.** See [Build your own](#build-your-own) above.

### Managing installed extensions

- **Disable without uninstalling.** An extension's menu on its card has **Disable**, which keeps it installed but stops loading it. It shows a **Disabled** chip and an **Enable** button. The setting behind it is `disabled_extensions`.
- **Auto-update per extension.** The same menu has **Turn Off Auto-Update** / **Turn On Auto-Update**. `extension_auto_update` sets the default for everything, and `auto_update_extensions` overrides it per extension.
- **Recommended extensions.** A project can list extension ids under `recommended_extensions` in `.zed/settings.json`. Opening the project offers to install whichever ones are missing (**Install**, or **Install All** for several). Dismiss it and it stays quiet until the list changes. Like other project settings, it only applies to trusted projects.

---

## Merge conflicts and interactive rebase

### Conflict reporting and resolution

A merge, rebase, cherry-pick, revert, pull, or stash pop that stops on conflicts gets you a notification naming the conflicted files, with a **Resolve** button on it. That opens a tab listing every conflicted file beside the merge editor for whichever one is selected. Resolve a whole file as ours or theirs, stage files as you finish them, abort, continue, or skip the commit being applied, all from the same header. No dropping to a terminal. The same tab is reachable any time from the git panel's Conflicts section, or `git: resolve conflicts`.

Conflicts that have no markers get handled too. One side deleted the file and the other changed it, both sides renamed it differently, or it's binary: you get a panel that says which of those happened and offers only the choices that make sense (keep ours, keep theirs, delete). A `.gitattributes` rule like `-merge` makes git skip the line merge for text files and leave ours in place. Lathe merges those itself so they open like any other conflict, and nothing hits the disk until you save.

![Deleted File Conflict](../assets/screenshots/conflict-deleted-file.png)

### Three-way merge editor

Ours and theirs side by side, the file you're actually resolving in an editable **Result** pane across the bottom. Check the box above a conflict in ours or theirs to take it. Check both and you get both, ours first. Uncheck to change your mind, and with neither checked the markers come back. A checkbox in each pane's header takes that side for the whole file, and **Reset** undoes all the checkbox picks at once. Or just type in the result; it's a real editor with the usual language features.

The selected conflict gets a stripe in every pane's gutter, the others fade back in the two sides, and the Result header says which one you're on and where ("Conflict 1 of 2, lines 11-15"). All the panes scroll together. Outside the conflicts, the side panes color whatever differs from the result, down to the changed words, and **Ignore whitespace** hides reindents.

The versions come from git's index, not from parsing the markers, so the base is always there whatever `merge.conflictStyle` says. Files in other encodings read in that encoding. The **View** menu has the rest: show the base as a fourth pane, put the result between the two sides IntelliJ-style, or switch to per-conflict cards.

![Merge Editor](../assets/screenshots/conflict-merge-editor.png)

### Merging files without conflict markers

`lathe --merge` makes the merge editor work as an external merge tool. Some tools, chezmoi for one, hand it a plain file with no `<<<<<<<` markers in it. Lathe then compares the incoming, current and base versions itself, like VS Code's merge editor, and leaves the rest of the file alone. A change only one side made gets a checkbox in that side's pane, already checked if the file has it. Unchecking puts the file's own lines back, so a chezmoi template keeps its template code. Lines both sides changed differently get conflict markers, resolved like any git conflict. Close the tab with markers still in it, or with unsaved changes, and `lathe --merge` exits 1 so the calling tool knows the merge isn't done. Setup for `chezmoi merge` is in [Using Lathe as your merge tool](src/git.md#using-lathe-as-your-merge-tool).

![Merging a chezmoi-managed zshrc with checkboxes on each side's changes](../assets/screenshots/merge-without-markers.png)

### Interactive rebase with drag-and-drop

The interactive rebase dialog lists the commits oldest first, the way git's own todo file does, with pick / reword / squash / fixup / drop / edit on each row. Reorder them by dragging a row by its sha and subject, or with the up and down arrows on the row. Reword edits the message inline, and a message you've typed moves with its commit when you reorder. Reordering on its own is enough to run the rebase. If the first commit you're keeping is a squash or fixup, which git would refuse partway in, **Start rebase** is disabled and the dialog says why.

Drag a commit or a branch onto another one in the commit graph and you get a confirmation modal previewing what the rebase will do before anything runs. Select a range of commits in the graph and the context menu offers **Squash N commits into one** and **Interactive rebase N commits onto here**, so a history cleanup pass starts from the graph you were already reading. Not from `git rebase -i` and an editor session.

---

## Pull request reviews

A pull request panel for GitHub, GitLab, and Bitbucket, including GitHub Enterprise and self-hosted GitLab. Remotes on `ssh.bitbucket.org` count as Bitbucket Cloud too. Browse PRs, read and leave review comments, check reviewers and CI status, approve or request changes, all without leaving the editor. GitHub and Bitbucket Cloud sign in through the browser; enterprise hosts and GitLab want a personal access token. Verdict buttons toggle, so hitting Approve a second time retracts your approval. A checks chip sums up the host's CI for the branch, passed or failed or still running with counts, which tells you whether a PR is even worth opening yet.

Every git repository in the workspace gets its own collapsible section, headed by the repo name and its open count. So a workspace holding a backend and a frontend shows you both at once instead of whichever one happens to be active.

Past reviewing: request reviewers, merge or squash and merge, flip a PR between draft and ready, close it or reopen it. On a pull request you didn't open, those author-only actions live under a **More** menu instead of in the button row, so a merge or a decline is never one stray click away from a review verdict. There's a separate section for PRs you authored, with reviewer roll-ups showing where each one stands. Sections can be dragged to whatever height you want; double-click a divider to reset it. `pull_request_panel.button` hides the panel button if you don't want it.

Picking reviewers is a checklist, not a one-click send: clicking a person ticks them, and the footer's **Request** button sends the whole batch (**Clear** unticks everyone).

![Pull request overview, inline review comments, and draft status in Lathe](../assets/screenshots/pull-request-review.gif)

![Pull request review with inline comments and the terminal closed](../assets/screenshots/pull-request-comments.png)

### Several accounts per git host

Add a second GitHub, GitLab, or Bitbucket account from the account menu and pick which one each workspace uses. Pull requests, reviews, and the reviewer picker all follow that choice, so a work repo and a personal repo can sit on different identities in side-by-side windows. An existing connection carries over as the first account without signing in again.

---

## Code navigation

Go to Definition, Declaration, Implementation, Type Definition, and Find All References all open a peek: an inline block below the cursor line holding the list of locations beside a preview of the selected one, in the manner of VS Code's peek view. These used to open a multibuffer in a new tab, which took you out of the file you were reading in order to answer a question about it. Peek is now the default for all five, and cmd-click and alt-cmd-click route through it as well. You can drag the divider between the list and the preview; where you leave it carries to later peeks and survives a restart.

The list is virtualized, so a symbol with thousands of references doesn't lay out thousands of rows on every frame. The peek also takes a `menu` key context, which keeps Vim's normal-mode `j` and `k` on the peek list and off the editor behind it.

Want the old behavior back? `lsp_results_location` set to `multi_buffer` or `picker` gets you a tab or a filterable picker instead.

![Definition peek opens inline below the current code](../assets/screenshots/peek-definition.gif)

---

## AI agent integration

### Prompt history in the composer

Up and down in the agent panel's composer walk back through prompts you've already sent, the way a shell walks its command history. History is scoped per thread and per workspace, so switching threads switches which prompts you're walking instead of pooling every prompt you've ever typed. The keys only take over at the edges of the text, on the first display row for up and the last for down, so the cursor still moves normally inside a multi-line prompt. Editors for past and queued messages keep plain cursor movement on purpose: swapping their content out from under an edit would be a nasty surprise.

### Per-workspace thread history

Archived agent threads show up in Thread History for the current workspace, sorted chronologically. Restoring one puts it back in that workspace's thread list.

### Agent accounts and approval control

Sign into multiple subscription accounts for the external agents in the Agent Panel (Claude Code, Codex, Gemini) and switch between them from the panel's account chip. Account selection is per-workspace and switching takes effect at runtime, so a work project and a personal project can each sit on their own identity and their own subscription, which keeps plan usage and rate limits from bleeding between them. An approval selector picks each agent's approval / sandbox level; that level is applied when the agent process spawns, so a change lands on the next thread. Agents with their own native approval control keep it and skip the selector.

**Manage AI Accounts** lists every account for each agent alongside its connection status, lets you nominate a default per agent, and can import existing logins from `claude-account-switcher`. A workspace binds its own account per agent through `ai_accounts` in `.zed/settings.json`, though you rarely need to open that file. The account chip's menu covers the same ground: switch to another account, clear the binding for the current workspace, add an account, open the manager.

![Manage AI Accounts](../assets/screenshots/ai-accounts-manager.png)

### Agent settings in the composer

Each agent's own settings sit inline in the composer, and the row adapts to the agent instead of showing some lowest-common-denominator set. Codex gets sandbox access, model, reasoning effort, and a fast-mode toggle. Claude Agent gets permission mode, model, thinking level, and its own fast-mode toggle.

When approval and sandbox level take effect depends on the agent, because the two paths are genuinely different. Codex and Gemini receive theirs as launch arguments (`-c approval_policy=` and `-c sandbox_mode=` for Codex, `--approval-mode` for Gemini), so **Full access** and its siblings bind when the thread's agent process spawns and a change applies to the next thread. Claude Agent has native mode support and goes over ACP `session/set_mode`, so **Bypass permissions** takes effect on the thread you're already in. Model, thinking level, and fast mode apply as you go, no new thread needed.

### Inline Assistant

Zed removed the Inline Assistant in December 2026 ([zed#68032](https://github.com/zed-industries/zed/pull/68032)) and pointed people at the Agent Panel instead. Lathe keeps it. Starting a whole agent thread to rewrite one function, or to remember a `git` command, is a lot.

Press `ctrl-enter` in an editor, type what you want, and the selection (or the current line) gets rewritten in place as a diff you accept or throw away. Works with several cursors at once. Same key in the terminal, where it writes the command for you (`ctrl-i` on Windows). There's also a button in the editor toolbar and an entry in the terminal's right-click menu.

It uses your configured LLM providers, not the external agents. `agent.inline_assistant_model` picks the model, and `agent.inline_alternatives` runs the same prompt on more than one so you can flip between the answers. A project with `"disable_ai": true` doesn't get any of it.

Lathe had 1.33.0-beta without it for a day. It's been back since 1.34.0-beta, and it's fork code now, so an upstream merge will try to delete it again.

### Review edits from external agents

External agents like Claude Code, Codex and T3 Code write files with their own tools and only tell the editor afterwards, so normally their changes look like any other file reload and skip the Keep/Reject review the built-in agent gets. Turn on `"review_external_agent_edits": true` under `agent` in your settings (it's off by default) and they don't. When an agent finishes an edit, Lathe waits for the write to land, works out what the file looked like before it, and puts the change up for review: step through it in the review tab, reject a hunk or the whole thing, or keep it. Rejecting a file the agent created deletes it.

Lathe only reviews what it can trace exactly. A write it can't match back to the text from before the agent touched it is left out rather than shown wrong, and so is replayed history when you reopen an old thread.

![An external agent's edit up for Keep/Reject review](../assets/screenshots/agent-edit-review.png)

### Using Lathe without AI

Set `"disable_ai": true` in your settings, or turn off **AI Features** on the Onboarding page, and every AI feature goes away: the agent panel and threads sidebar, edit predictions, the inline assistant, and the AI commands in the command palette. Lathe's own additions follow the same switch. **Review with agent** leaves the pull request view and the pull request panel's menu, the Companion stops listing agent threads on your phone (terminals and pull requests stay), and an extension that asks to start an agent thread gets an error instead.

The same line in a project's `.zed/settings.json` turns AI off for that project only, and your other projects keep it.

---

## Lathe Companion

Lathe Companion is a phone app for keeping an eye on your agents when you're not at your desk. Approve a tool call from the couch, answer a question from the grocery store, get pinged when a long run finishes. It's on the [App Store](https://apps.apple.com/us/app/lathe-companion/id6825627989) and [Google Play](https://play.google.com/store/apps/details?id=com.lathe.companion). 7-day free trial, then $1.99 a month on either.

### Pairing

It's off until you turn it on. Run **lathe companion: open companion** from the command palette, choose **Turn on**, and scan the QR code with the app. Lathe asks you to **Allow** a phone before it pairs, so someone else scanning your code doesn't get in. **New code** replaces an expired one and kills the old one. **Copy link** gives you something to open on the phone instead of scanning. Once it's on, a phone icon in the title bar opens the same dialog, which also lists your paired phones.

### What the phone can do

- **Agent threads.** See every thread in your open projects and follow them live. Approve or deny tool calls, answer questions, send messages, start a new thread with any agent the project has, and rename, cancel or close threads. Closing archives, same as Lathe's archive. You can change a thread's model and effort from the phone. Modes stay on the desktop, since some of them skip permission prompts.
- **Terminals**, including Claude Code, Codex and other CLI agents running in the agent panel. Open one to watch its screen live with scrollback and colors. Typing into them is off until you turn on "Allow typing into terminals from the phone" (or `companion.terminal_input`), since it can run anything.
- **Pull requests** per workspace, including the ones waiting on your review. Read the diff and comments, reply, leave inline comments and submit a review. It all goes through the git accounts you've connected in Lathe, so no host token ever leaves your computer.
- **Mute a workspace** to stop its threads and terminals notifying you.

### Notifications

Pushes go out when a thread needs you or finishes, or a terminal starts waiting for input, titled with the thread or terminal. Not while you're at Lathe, though. Phones only get notified once you've been away 5 minutes, and the title bar says **Idle** once they would. `companion.idle_minutes` changes the wait, 0 means always. Answering a terminal from the phone clears its waiting-for-input marker, same as typing at the desktop.

### Privacy and power

Everything between Lathe and the phone is end-to-end encrypted. The relay in the middle (`companion.lathe-ide.com`) only sees enough to route messages, not what's in them, and Lathe's pairing identity lives in the system keychain. While an agent writes, Lathe sends just the new text in batches rather than the whole message on every change. Your Mac stays awake while an agent is running and a phone is paired, so a long run doesn't stall with nobody touching the machine; `companion.keep_awake_while_agents_run` turns that off.

---

## Theme and syntax highlighting

### Custom theme and syntax palette

Lathe ships its own default theme, plus a refined syntax highlighting palette applied across every supported language. It's tuned for long coding sessions: balanced contrast, accent colors for keywords, strings, and types that are distinct without being loud, and deliberate choices for the diagnostic and git-status colors so the editor stays readable when things go wrong.

![Default Theme](../assets/screenshots/default-theme-code.png)

### Theme Customizer

A built-in panel for editing all 200+ theme colors, syntax token colors included, with HSLA sliders and live preview. Category filters, Lathe-specific color badges, per-color reset. Open it from the command palette: `theme customizer: open theme customizer`.

![Command Palette](../assets/screenshots/theme-customizer-command-palette.png)

![Theme Customizer](../assets/screenshots/theme-customizer.gif)

![Theme Customizer syntax filters and HSLA color controls](../assets/screenshots/theme-syntax-controls.gif)

---

## Git additions

Zed already ships the commit graph, the tabbed git panel, worktree support, and the `git: file history` action. Everything below is what Lathe layers on top.

### Explorer tab and hierarchical branch folder tree

Lathe adds a third **Explorer** tab to the git panel, next to upstream's Changes and History. It lists the repository's branches, worktrees, and stashes in one filterable tree, and renders Local and Remote branches as a collapsible folder tree that splits names on `/`. So `feature/auth/login` and `feature/auth/signup` fold up under a single `feature/auth/` folder. Folders show counts of the branches they contain and remember their open/closed state per section. Local branches that also exist on the remote get an on-remote indicator. Turn on the filter input and the tree flattens, which keeps filter results legible. Clicking a branch opens the commit graph and navigates to that branch, so the tree and the graph stay in step. A multi-repo strip keeps every repository in the workspace one click away, with fetch-all and pull-all actions, plus any external repositories you pin via `repository_dashboard_pinned_repos`.

![Git Explorer with local and remote branches arranged in folders](../assets/screenshots/branch-explorer.png)

### Branch and commit context menus

Right-click a branch: checkout, **Branch from here**, copy branch name, merge into the current branch, rebase the current branch onto it, delete. Right-click the current branch in the Explorer and you get **Rename…** instead of checkout and delete; it renames the local branch only, so a branch already pushed keeps its old name on the remote. Right-click a commit and you additionally get tag creation, cherry-pick onto the current branch, drop, revert, the three reset modes, rebase onto that commit, and copy of the full or short SHA. Menu labels name the branch they're about to act on instead of saying "the current branch", so a reset reads as **Reset main to here (hard, discard changes)** before you click it. Not after.

![Lathe commit context menu with branch, tag, reset, and rebase actions](../assets/screenshots/commit-actions.png)

### Compare any two commits

In the git graph, Cmd-click a second commit, then right-click and choose **Compare Commits** to see everything that changed between them. They don't have to be adjacent or even on the same branch. The diff has a button to swap which side is old and which is new. The single-commit entry is labeled **View Diff Against Parent** so the two are easy to tell apart.

![Select two commits and open their comparison](../assets/screenshots/compare-commits.gif)

### Multi-select in the git panel

Shift-click and Cmd-click to mark several files in the Changes list, then stage, unstage, discard, stash, or open them together.

### Undo for destructive operations

Branch resets, deletes, renames, and tag creation all record an undo entry, and the toast you get afterward has a one-click **Undo** on it. Discards stash defensively first, so those can be restored too. 50 entries kept per repository.

### Git Flow commands

Start and finish feature, release, and hotfix branches from the command palette. Finishing merges with `--no-ff` into the right target, tags releases and hotfixes, merges back into `develop`, and deletes the local branch. If something fails it surfaces as an error instead of half-completing quietly.

- `git flow: start feature` / `git flow: finish feature`
- `git flow: start release` / `git flow: finish release`
- `git flow: start hotfix` / `git flow: finish hotfix`

### Branch from commit

Create a new branch off any commit in the history view or the graph without checking it out first. Handy for forking experimental work off a specific point.

### Detached HEAD checkout from history

Check out any commit SHA from the history view into detached HEAD, for poking at old state without losing your place on the current branch. This works on remote and collab projects now as well as local ones, though the collab path ships without a test, since the fork has no remote-git test harness.

### Worktrees that start up to date

Creating a worktree from a remote branch fetches the latest origin state first, so the new worktree starts at the current remote tip and not a stale local ref.

### Git status colors on tabs by default

Upstream colors tab labels by git status behind `tabs.git_status`, off by default. Lathe turns it on, and keeps the label readable once the row is selected: a selected tab or project panel entry falls back to the default label color instead of tinting into its own selection background.

![Git Tab Styling](../assets/screenshots/git-aware-editor-tabs.png)

### Inline hunk staging

Expand a file row in the Changes list to get its individual hunks, and stage or unstage them one at a time without opening a diff view.

### Branch status indicator and git activity panel

The status bar shows the active repository's branch and its push/pull state. A separate git activity panel (docked bottom by default) shows git commands as they run, so a long fetch or clone isn't invisible.

---

## Jupyter notebooks

Upstream gates its notebook editor behind the server-side `notebooks` feature flag, so stock Zed will only open `.ipynb` files for accounts that flag has been enabled for. Lathe swaps that gate for an ordinary setting, `jupyter.notebook_enabled`, and puts it in the settings UI under **Languages and Tools > Jupyter Notebooks** as **Enable Notebook Editor**. So turning it on doesn't mean hand-editing JSON or waiting to get flagged.

Turning it back off needs a restart.

Past the setting, Lathe fixes things in the editor itself. The ones worth knowing about:

**Saving no longer eats your notebook.** Upstream rebuilt each cell's outputs from whatever it had rendered, which meant images, tables, JSON and markdown outputs were dropped on every save, and widgets went with them. Opening a notebook and saving it now reproduces the file. Cell source round-trips exactly too, so an untouched notebook produces an empty `git diff` instead of a whole-file rewrite.

**More outputs actually render.** SVG (matplotlib's svg backend, graphviz), GIF, and LaTeX used to come out as the literal text "Unsupported media type". Plotly and Bokeh were worse: they send HTML whose content lives in a `<script>` tag, the markdown converter strips scripts, and you got an empty box even though the kernel had also sent a perfectly good PNG. That PNG now wins.

**Cells share one document.** Every cell used to be an island with no project attached, which is why nothing in a cell had completions. They're now excerpts over a single buffer holding the whole notebook as a script, so a name defined in cell 1 is in scope in cell 2. Zed only attaches language servers to buffers backed by a real file, so completions need `jupyter.language_server_sidecar` turned on as well; that writes a hidden `.yourfile.lathe.py` next to the notebook and deletes it on close. Add `.*.lathe.*` to your `.gitignore` if you use it.

**A source view.** `notebook::ToggleSourceView` (`cmd-shift-y`) flips between the cells and the whole notebook as one `# %%`-separated script, the jupytext format. Both views edit the same document, so there's nothing to sync and no second file to get stale. Editing the script and switching back rebuilds the cell list; cells that still line up keep their ids and outputs.

**Diffs you can read.** `.ipynb` is JSON, so a one-line change hides among escaped strings and re-running a cell rewrites kilobytes of base64. Both sides are converted to source before diffing, so outputs never reach the comparison and re-running a notebook shows nothing at all. Hunks appear in each cell's own gutter. If you'd rather not commit outputs in the first place, `jupyter.clear_outputs_on_save` strips them on the way out.

**The rest.** `cmd-f` works. `cmd-shift-o` lists cells by their markdown heading or first definition. Breadcrumbs tell you which cell you're on out of how many. Go-back returns to the cell you were on rather than the top. Moving a cell actually redraws.

It's still experimental, and honestly so: none of it has been through a proper visual pass, the kernel status icon doesn't spin while a kernel is busy, and the sidecar hasn't been checked against a real language server. It's off by default for a reason. If you hit something, file it.

![Jupyter Notebook Setting](../assets/screenshots/jupyter-notebook-setting.png)

### Notebook views and outputs

![Switch between notebook cells and the shared source view](../assets/screenshots/notebook-source-view.gif)

![Find a notebook cell by heading and jump to its SVG output](../assets/screenshots/notebook-navigation.gif)

![SVG output rendered inside a notebook cell](../assets/screenshots/notebook-svg.png)

![PNG fallback for script-based HTML output, followed by a rendered table](../assets/screenshots/notebook-html-fallback.png)

---

## Docks and panels

### Two panels per dock

Cmd-click a second panel's button and it opens under the first (or beside it, in the bottom dock), with a divider you can drag. Double-click the divider for 50/50. Clicking the button of a panel that's sharing a dock closes just that panel, and clicking it again puts it back where it was, same divider and all. The split is saved per workspace.

![Two panels share one dock; closing and reopening restores the second panel](../assets/screenshots/shared-dock.gif)

### Drag panels where you want them

Drag a panel's button off the status bar and drop zones show up for each half of each dock. Right-click a button and **Move to** does the same thing without the drag. Every panel can go in the bottom dock, including Project, Git, Outline, Pull Requests, Collab, and Agent. Mobile Dev is the exception in the other direction: it only goes in the bottom dock, because device logs need the width.

![Drag panels between dock halves using the visible drop targets](../assets/screenshots/panel-drag-and-drop.gif)

![Right-click a panel button and choose its destination from Move to](../assets/screenshots/panel-move-menu.png)

### Closing a whole dock

Each open dock gets a close button next to its panel buttons, and every panel button's right-click menu has **Close Left Panels** (or Right, or Bottom). Reopening brings back the same panels at the same sizes.

Panels can't go in the editor area as tabs yet.

---

## Terminal, windows, and workspaces

### Additional windows for editors and terminals

Send an editor tab or a terminal into a second window from its tab context menu. With no second window open the entry is flat: **Open in New Window** for editors, **Move to New Window** for terminals. Once one exists, both turn into submenus (**Open in Window** and **Move to Window**) listing every open window on the same project, so a tab can be aimed at a specific one instead of always spawning another.

The two surfaces move differently, on purpose. An editor opens as another view of the same buffer, so both windows stay in sync. A terminal is transferred, not copied: the same view moves, which means the same process, scrollback, and input state. It leaves its source pane before it's added anywhere else, so it's never mounted in two windows at once.

These windows sit outside workspace persistence deliberately. They claim no database id, don't save bounds, and don't serialize their items, so they never come back as ghost windows on restart. `FloatingWindowManager` owns the close path: closing a window hands its terminals back to the panes they came from instead of killing them. One window can hold terminals drawn from several panes, so each transfer records its own source and a close returns them one at a time.

A few edge cases worth knowing about. A pane a terminal vacates closes if that empties it, because an empty pane draws no tab bar and would otherwise sit in the surviving window as a blank region with no way to dismiss it. A returning terminal only reveals the terminal panel if it belongs there, and skips a source pane the workspace no longer lays out, so a center terminal can't reopen an empty dock. A new window doesn't raise itself and an existing target might be behind the current one, so the destination gets activated either way. And activating an item no longer takes focus in `TerminalView`, leaving that to the pane, so a terminal finishing startup in the background can't pull you out of an open modal.

### Awaiting-input indicator

A return icon appears in the terminal tab and title bar when Claude Code or another interactive prompt is waiting on you, with the tooltip distinguishing a general prompt from a confirmation from a multiple-choice selection. The agent panel shows the same indicator when a thread is waiting, so an approval request doesn't sit unnoticed while you're working in another tab.

![Awaiting Input Indicator](../assets/screenshots/awaiting-input-indicator.gif)

### Active terminal tab tint

Terminal tabs get a subtle green background when active, which makes them easy to pick out among editor tabs.

### Terminal focus fix

Switching to a terminal tab with ctrl+tab activates the cursor properly. No click into the terminal needed.

### Workspace groups with account binding

Save the set of projects you currently have open as a named **workspace group**, then reopen the whole thing in a new window later. A group can be bound to a saved collab account, in which case opening the group switches to that account first. Groups can also be written out to a portable `.lathe-workspace` file that travels with the project.

Commands (via the command palette):

- `workspace groups: save workspace group`
- `workspace groups: open workspace group`
- `workspace groups: update current workspace group`
- `workspace groups: rename current workspace group`
- `workspace groups: bind workspace group account`
- `workspace groups: unbind workspace group account`

![Save a named workspace group and find it in the group picker](../assets/screenshots/workspace-groups.gif)

### Per-window zoom

`Cmd +`, `Cmd -`, and `Cmd 0` zoom every piece of text in the active Lathe window together: editor, terminal, project panel, git panel, git graph, pull requests, agent panel, git commit editor, markdown preview. The zoom is scoped to that window, so two windows side by side can be zoomed independently. "Reset Zoom" in the menu and `Cmd +scroll-wheel` (when mouse-wheel zoom is enabled) behave the same way. Upstream Zed only zooms the editor with these keys and gives the agent panel and markdown preview their own independent zoom; Lathe folds all of that into the single window zoom. The persisted variants (the menu's `… (persisted)` items) still write to `settings.json` and apply globally.

![Zoom changes text throughout the active Lathe window](../assets/screenshots/window-zoom.gif)

### Multi-account collab switcher

Sign into more than one Zed Cloud account and switch between them from the avatar menu. Saved accounts are listed under **Accounts** by their GitHub username, with **Add Account…** and **Sign Out** actions.

---

## Editor additions

### Color swatches and a color picker

Hex, `0x` hex, `rgb()`, and `hsl()` values get a small swatch in front of them, with or without a language server. Click the swatch (or right-click and choose **Pick Color**) to adjust the color; the new value is written back in the same notation as one undo step. An all-digit `#123` in Markdown or a commit message is left alone, since that's usually an issue number.

![Color swatches open a picker that updates the source color](../assets/screenshots/color-picker.gif)

### Search Everywhere

`search everywhere: toggle` opens one picker that searches files, symbols, and actions together, so you don't have to remember whether you wanted the file finder, the symbol picker, or the command palette. Results come in sections, a few from each source, with a **Show all** row when there's more; tabs across the top (All, Types, Files, Symbols, Actions) narrow it to one kind, and Tab cycles through them. Types are the classes, structs, interfaces, and enums from the symbol results. Files and actions show up as you type, and symbols fill in as each language server answers, so a slow server doesn't hold up the rest. Picking a result does what its own picker would: files open the way the file finder opens them, symbols jump to their definition, actions run. Press `shift shift` (tap Shift twice) to open it, in every keymap. In the JetBrains keymap that used to open the command palette.

![Search Everywhere opened with Shift Shift](../assets/screenshots/search-everywhere.gif)

### Open Recent File

**Open Recent File** in the File menu and on the welcome page (`alt-cmd-shift-o` on macOS) reopens files you've had open recently, not just projects.

### Compare files

The same ways to compare files that VS Code has. Each one opens a diff tab. The split/unified buttons switch its layout, edits to the right side are live, and the diff updates as you type.

From the command palette, with a file open:

- **`file: compare active file with`** opens a file picker. Recent files show first, and typing searches the whole project. The last row, **Browse for a file outside the project…**, opens the system file dialog. The file you pick goes on the left and the active file on the right, scrolled to where your cursor was.
- **`file: compare active file with clipboard`** (`cmd-k c` on macOS, `ctrl-k c` elsewhere) diffs the clipboard against the whole file, whatever is selected. For just the selection, upstream's `editor: diff clipboard with selection` is still there.
- **`file: compare active file with saved`** (`cmd-k d` / `ctrl-k d`) diffs the copy on disk against your unsaved edits. When you save, the left side updates to the new saved copy.

From the project panel's right-click menu:

- **Select for Compare** on one file, then **Compare with "<name>"** on another. The first file goes on the left. The picked file shows a compare icon in its row until you right-click it and choose **Deselect for Compare**.
- **Compare Marked Files** (upstream) still works when you've marked two files.

`zed --diff old new` from a terminal (after `cli: install`) opens the same diff.

Limits: comparing only works in local projects, not over SSH or collab, and "with saved" needs a file that's been saved at least once. VS Code's **Compare New Untitled Text Files** isn't here, because the left side of the diff view can't be edited.

### Change marks outside git

Set `"git_gutter": "all_files"` under `git` and the gutter's change marks show up everywhere, not just in files git tracks. A saved file outside a repository is compared against its last save, and a scratch buffer against what it held when you opened or restored it. Saving resets the comparison, and reverting a hunk works the same as in a git file. Files inside a repository keep comparing against git. The default, `"tracked_files"`, is upstream's behavior.

![Change marks in a Python file that isn't in a git repository](../assets/screenshots/change-marks-outside-git.png)

`"all_files_with_history"` marks the same files the way Notepad++'s change history does instead. Edits are orange until you save, then turn green and stay until you close the file. Undoing past a save marks the line cyan if it's back to the original text, or yellow-green if it's back to an earlier edit. Reloading the file from disk clears the history. The marks come from a port of Scintilla's change history, tested against Scintilla itself.

### Project panel refresh

**Refresh** in the project panel's right-click menu re-reads the tree from disk, for the times a file watcher misses something.

---

## AWS profiles

A status-bar AWS profile selector, scoped per window, so two windows can target different accounts at once. Everything Lathe spawns (terminals, tasks) inherits the selected `AWS_PROFILE`. The menu only lists profiles you've used in this workspace and puts the rest behind **Show All Profiles**, and it polls SSO session status so an expired login is visible before a command fails on you. A project-local `.aws/config` takes over from the global one when there is one. The whole selector stays hidden unless the machine actually has AWS profiles configured.

That same menu creates a new SSO profile through a wizard, opens the AWS config file for editing, appends a `credential_process` wrapper profile for tooling that still expects SDK v2 credentials, and deactivates the current selection.

---

## Separate data from Zed

Lathe used to share Zed's folders, so the two apps overwrote each other's settings, databases, and language server downloads. As of 1.12 Lathe keeps its own: `~/.config/lathe` and `~/Library/Application Support/Lathe` on macOS, the `lathe` equivalents on Windows, and `~/.local/share/lathe-data` on Linux (not `~/.local/share/lathe`, which is the install folder and gets wiped on every update).

First launch copies settings, keymaps, themes, extensions, history, and accounts over from Zed's folders. It takes about a second and shouldn't require signing in to anything again; if an account's credentials can't be carried over, Lathe names which one. After that the two apps don't see each other's changes. AI accounts added before 1.11 keep their files in Zed's folder and keep working from there.
