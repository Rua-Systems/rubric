# Architecture

Rubric is a Cargo workspace with two crates:

| Crate | What it holds | Depends on the UI |
| --- | --- | --- |
| `rubric-core` (`crates/core`) | Files, documents, config, search, SSH, language servers, profiles, trust, completion sources, AI completion | No |
| `rubric-app` (`crates/app`) | The window: workspace, tabs, file tree, find bars, pickers, dialogs, status bar, output panel; the `rubric` binary | Yes (`gpui-kit`) |

The core has no UI dependency, so nearly all logic is tested without a window. The app crate's tests open real (headless) GPUI windows.

## Threads and async work

GPUI runs the UI on its own executor. Everything that touches disk, network or a process runs on one shared tokio runtime (`rubric_core::runtime`): `runtime::spawn` starts a task there and returns a future the UI can await from any executor. The UI thread never waits on I/O. The one exception is shutdown, which blocks up to five seconds to stop language servers so no child process outlives the editor.

## Locations and the file system interface

A file is identified by a `Location`: a `Host` (`Local` or `Ssh(alias)`) plus a path string. Remote paths are POSIX strings and never become `std::path::PathBuf`. Path logic (`join`, `parent`, `relative_to`) follows the host's flavor: Windows rules for local paths on Windows, POSIX for everything else.

`rubric_core::fs::FileSystem` is the only way the rest of the code reaches files:

- `list`, `stat`, `exists`, `read`, `write`, `rename`, `create_file`, `create_dir`, `delete` (to the trash where the host has one), `search`, `files` (for quick open), `spawn`, `home_dir`.
- `LocalFs` implements it with `tokio::fs` and local processes. `RemoteFs` (`ssh::remote`) implements it with SFTP and commands over SSH.
- `spawn` returns a `Process` with stdin, stdout, stderr and a control handle that can wait for it and kill its whole process tree.

Callers ask the workspace for the file system of a location's host, and never branch on local versus remote.

## Documents and saving

`rubric_core::document` turns bytes into editable text and back:

- Detects binary files (refused), UTF-8 with or without BOM (editable), UTF-16 with BOM (read-only), anything else (read-only, lossy).
- Records line endings, BOM and the final newline, and restores them on save.
- Saves through a temporary file and a rename next to the target, keeps permissions, and writes through symlinks to their target. When that is impossible (no rename support, folder not writable), it writes in place and says so.
- Before saving, compares the file's size and modification time with what was loaded and asks if it changed.

`rubric_core::recovery` keeps unsaved text in a per-instance folder under the local data folder, locked while the instance runs, and finds the folders of instances that crashed.

## The workspace

`rubric_app::workspace::Workspace` is the window's root view. It owns:

- the buffers (`buffer::Buffer`: the editor state, the document format, the location, the version counter, the buffer's tools),
- the file tree, the find bar, project search, pickers (quick open, command palette, host picker),
- the SSH hosts (`workspace/ssh.rs`),
- the profiles, trust, language servers and output panel (`workspace/language.rs`),
- the config and the recovery writer.

Actions (`actions.rs`) are GPUI actions bound to keys in the `Workspace` key context. The command palette lists the same actions plus the active profile's named commands.

## Markdown preview

`rubric_core::markdown` knows the document, without a UI:

- `drawings` finds the formulas and diagrams, `headings` the outline with GitHub's slugs, `resolve_link` decides what a link or image points to (a place in the document, a file on the document's host, the web, or refused).
- `drawing` turns LaTeX (RaTeX) and Mermaid (mermaid-rs-renderer) into SVG, on its own thread with a time limit. `image` reads, fetches and checks image files.

`rubric_app::preview::Preview` is one view per buffer, around the text view of gpui-kit. `extensions.rs` adds formulas, diagrams, frontmatter and alerts to it; `media.rs` holds the bitmaps. An edit is followed after 200 ms: the drawings that are new are made first, in the background, then text and drawings appear together. `workspace/previews.rs` holds the mode of each buffer (editor, side, preview). The buffer's editor stays the only owner of the text; a task click in the preview is an edit there.

In the preview-only mode the editor is not in the window, so the preview takes the focus. Commands that need the editor (find, go to line, undo) bring it back beside the preview first.

## Completion

One interface serves the completion menu and ghost text: `rubric_core::completion::CompletionSource`.

```text
editor component ──> BufferTools (app/tools.rs) ──┬─> LspCompletion (one per language server)
   one provider slot                              ├─> SnippetSource (the profile's snippets)
                                                  └─> AiCompletion (ghost text)
```

- Every request is a `CompletionRequest` with the buffer version, the text and the cursor's byte offset.
- `RequestSlot` gives each request a `CancelToken`; a newer request cancels the older one, which aborts the language server request (`$/cancelRequest`) or the HTTP request.
- `settle` drops results for an outdated buffer version.
- Sources return items with byte ranges. `BufferTools` converts them to the editor's character positions and expands snippet syntax.

The editor component draws ghost text itself, accepts it with Tab and dismisses it with Escape, and never asks for ghost text while the completion menu is open.

## Language servers

`rubric_core::lsp`:

- `transport`: `Content-Length` framing.
- `client`: one server process over stdio. Requests with cancellation and a 30 second timeout, answers to server requests (`workspace/configuration` from the config's `settings`), notifications out as `ServerMessage`s, shutdown with `shutdown`/`exit` and then a process tree kill.
- `manager`: `LspManager` keeps one `Server` per (host, project folder, server name). A `Server` is an actor that owns the client, the open documents and the restart policy (three restarts with 1, 2, 4 second backoff, then it stops and says so). Restarted servers get their open documents back. A missing program becomes a `Missing` status with the install hint.
- `position`: conversions between byte offsets, UTF-16 units and characters.
- `uri`: `file://` URIs for local and remote paths.

The workspace attaches servers to each buffer from the user's `[lsp.*]` config and, once trusted, the active profile.

## Profiles and trust

`rubric_core::profile` reads profiles (built in, from the config folder's `profiles/`, from the project's `.rubric/`) and detects the active one by walking up from the file. `rubric_core::trust` stores trusted folders outside the project with a fingerprint of everything the profile would run. See [PROFILES.md](PROFILES.md).

## SSH

`rubric_core::ssh`:

- `config`: the `~/.ssh/config` reader.
- `known_hosts`: host key checks and learning.
- `session`: connecting (with `ProxyJump`), authentication, keepalive. Prompts for host keys, passphrases and passwords go through a `Prompter` the UI implements.
- `host`: one `SshHost` per alias: a shared connection, reconnect with backoff, a state the status bar watches, the login shell environment resolved once per connection.
- `remote`: `RemoteFs`, the file system interface over SFTP and remote commands.
- `testing`: an in-process SSH and SFTP server built on the same crates, for tests.

## AI completion

`rubric_core::ai`:

- `endpoint`: HTTPS anywhere, plain HTTP only for local and private addresses.
- `adapter`: request formats behind the `Adapter` trait; `fim` (`prompt` and `suffix`) is the only one.
- `context`: the window of text around the cursor and cleanup of answers.
- `policy`: which files may be sent (credential files, secret folders, private keys, git ignored files, user patterns).
- `AiCompletion`: the `CompletionSource` for ghost text. The HTTP client is `reqwest` with rustls.
- `testing`: a mock endpoint for tests.

## Tests

- `crates/core/src/**`: unit tests.
- `crates/core/tests/lsp.rs`: protocol tests against a fake server (`tests/fixtures/fake-lsp.js`).
- `crates/core/tests/real_servers.rs`: one test per profile with the real servers from `tests/servers`.
- `crates/core/tests/profiles.rs`: detection on the four stack fixture (`tests/fixtures/stacks`).
- `crates/core/tests/ai.rs`: AI completion against the mock endpoint.
- `crates/core/src/ssh/tests.rs`: SSH and SFTP against the in-process server.
- `crates/app/tests/gates.rs`: the Phase 1 foundation gates.
- `crates/app/tests/markdown.rs`: the Markdown preview end to end.
- `crates/app/tests/workspace.rs`, `remote.rs`, `profiles.rs`, `ai.rs`: the editor window end to end.
