# Decisions

Choices that the build prompt did not cover, newest last. Each entry: what was chosen and why.

## Phase 0

- **Node.js.** The existing Node.js 24 (managed by nvm4w) is kept as is. It is an LTS line, and Phase 0 forbids upgrading tools that already work.
- **ssh-agent.** Agent authentication has no automated test. It is on the manual checklist.
- **agy.** The `agy` command is not installed, so no work is delegated.

## Phase 1

- **Smart App Control.** Windows Smart App Control blocks the build scripts cargo compiles, so it must be off on a machine that builds Rubric.
- **Code folding is off.** The editor's folding recomputes on every edit and cost 18 ms per keystroke in a 100,000 line file. Folding is not in the requirements, so Rubric leaves it off and typing stays near 2 ms.
- **One composite completion provider.** The editor has a single provider slot. Rubric installs one provider that routes menu completions to language servers and ghost text to the AI source.
- **`russh-config` is not used.** It resolves one host but cannot list the aliases in `~/.ssh/config` or report options it ignores, both of which the connect dialog needs. Rubric parses the file itself (only the options it supports, see the README).
- **One shared tokio runtime.** The UI runs GPUI's executor. Files, SSH, language servers and HTTP run on one tokio runtime (`rubric_core::runtime`), and the UI awaits the returned futures.
- **Local program lookup.** Programs are resolved on `PATH` with `PATHEXT` on Windows (so `npm` finds `npm.cmd`), plus extra folders such as a trusted project's `node_modules/.bin`.
- **Killing process trees.** Windows uses `taskkill /T /F`. Linux starts each child in its own process group and kills the group.
- **Mixed line endings.** A file with mixed line endings is shown with its most used style, and saving writes that style on every line. The status bar marks such files.
- **Encodings.** Only UTF-8, with or without BOM, is editable. UTF-16 with a BOM is decoded and shown read-only. Anything else is shown read-only with lossy decoding. Files with NUL bytes or many control characters count as binary and do not open.

## Phase 2

- **Own find bar.** The editor's built-in search has no regex mode, so Rubric turns it off and draws its own find and replace bar (case, whole word, regex, `$1` in regex replacements). Matches are highlighted with editor decorations, up to 20,000 per file.
- **Own bracket matching and comment toggle.** The editor has neither. Bracket matching scans up to 200 KB around the cursor and skips string literals. The comment toggle uses each language's line comment, or wraps the lines in a block comment when the language has none (HTML, CSS). JSON has no comment syntax, so the command only shows a note there.
- **Quick open.** A fuzzy subsequence match on the relative path, with bonuses for the file name, word starts and consecutive characters. The file list (up to 200,000 files, `.gitignore` respected) is cached per folder and dropped when the tree changes.
- **Clean buffers follow the disk.** When the window gets focus again, buffers without unsaved changes reload if their file changed on disk. Buffers with unsaved changes are left alone until they are saved, and then the conflict dialog asks.
- **Deleted files keep their tabs.** Deleting a file in the tree leaves an open tab open, so its text is not lost; saving it writes the file again.
- **A file argument opens no folder.** `rubric file.rs` opens only the file. `rubric folder` opens the folder in the sidebar.
- **Recovery folders.** Each running instance has its own recovery folder with an exclusively locked `lock` file. At start, any folder whose lock can be taken belongs to an instance that ended without closing, and its buffers are offered for restore. Unsaved text is written 1.5 seconds after the last edit. A clean exit empties the folder.
- **Palette actions run after the dialog closes.** The palette closes first and then dispatches the action to the editor, so commands act on the file, not on the palette.
- **No title bar menu on Windows.** Windows has no global menu bar, so the File, Edit, Go and View menus are drawn in Rubric's own title bar.

## Phase 3

- **Own ssh_config parser.** It supports `Host` patterns with negation, `Include` with globs, `HostName`, `User`, `Port`, `IdentityFile`, `IdentitiesOnly`, `ProxyJump`, `UserKnownHostsFile` and `IdentityAgent none`. The first value wins, as in OpenSSH. `Match` blocks are skipped with a note. Options that change how a connection works but are not supported (such as `ProxyCommand`, `CertificateFile`, `LocalForward`) are shown as a warning when connecting.
- **ProxyJump.** Every jump host is resolved through the same config, but the jump host's own `ProxyJump` is not followed.
- **Host keys.** A host is checked against every `known_hosts` file in its settings. A recorded key of another type counts as a changed key, so the connection is blocked rather than asking again. Recorded key types are offered first, so a server with several keys shows the one already trusted. New keys are written as plain lines (the host name is not hashed).
- **Secrets.** Passwords and passphrases live only in a zeroed-on-drop `Secret` while they are used. Decrypted private keys stay in memory for the life of the connection so reconnects need no prompt; password logins ask again on reconnect.
- **Authentication order.** `none`, then the agent, then key files (up to three passphrase tries per key), then keyboard-interactive, then password (three tries). With `IdentitiesOnly`, only agent keys that match the configured `.pub` files are offered.
- **Every remote command runs as `sh -c '<script>'`.** The login shell can be bash, zsh or fish, so Rubric never relies on its syntax. All arguments are quoted with single quotes.
- **Login environment.** Once per connection, Rubric runs `$SHELL -i -l -c env` (and `$SHELL -l -c env` if that fails), between markers, and keeps an allowlist: `PATH`, locale variables and the variables of common version managers and runtimes (nvm, fnm, volta, asdf, mise, pnpm, bun, deno, pyenv, rbenv, sdkman, conda and others). Anything else, such as tokens, is dropped. Commands then start with these exported.
- **Remote search.** `rg` if present, else `git grep` inside a repository, else `grep -r`. The pattern is applied again locally to compute columns and apply the whole word option, so results do not depend on the tool. The file list for quick open uses `rg --files`, `git ls-files` or `find`.
- **Remote saves.** Write a temporary file next to the target (`.<name>.rubric-<pid>-<n>.tmp`), copy the mode, then `posix-rename@openssh.com` over the target. Symlinks are resolved first so the link stays a link. If the server lacks posix-rename or the folder is not writable, the file is written in place and the status shows it.
- **Remote deletes are permanent.** There is no trash on a remote host; the confirmation says so. Folders are removed with `rm -rf --`. The home folder and `/` are refused.
- **Stopping remote commands.** The command prints its shell PID first, Rubric strips that line, and stopping kills the process tree found with `pgrep -P` or `ps`, then the process group, then closes the channel.
- **Reconnect.** A lost connection is noticed through the transport (and a 2 second check), then retried with doubling backoff from 1 to 30 seconds. Host key, authentication and cancellation errors stop the loop. Buffers are not touched; the save conflict check runs on the next save, so remote changes during the outage are caught.
- **The test server is real.** The in-process server uses the same crates as the client, serves a temporary folder over SFTP, and runs commands with `sh`. On Windows it maps POSIX paths to Git's `/c/...` form and needs Git for Windows' `sh.exe`.

## Phase 4

- **Built-in profiles are inert until trusted.** "With an empty config, no language server may start" and "opening a folder must never run code" together mean a built-in profile only shows its name, commands and snippets until the user trusts its folder. Then its language servers start. Servers in the user's own `config.toml` start anywhere, because the user wrote them.
- **Trust is per profile folder.** The folder that owns the active profile is trusted, not the whole opened folder, so trusting the React app of a monorepo does not trust its Node.js API. The fingerprint covers the profile's language servers, formatter, named commands and the folder's `package.json` scripts, because `npm run dev` runs those.
- **Project profiles live in `.rubric/` of the opened folder only.** They are always read (reading runs nothing) so detection and the trust prompt can show them, but nothing they define is used until their folder is trusted.
- **Full document sync.** Rubric sends the whole text on change (allowed for every server), 150 ms after the last edit, and at once before a request. Incremental sync would need edit ranges from the editor component, which it does not report.
- **Positions.** Rubric offers only UTF-16 positions, which every server supports, and converts between byte offsets, UTF-16 units and the editor's character columns in one place (`rubric_core::lsp::position`).
- **Completion items are normalized.** The editor component inserts an item's text edit as given (in character columns) and inserts `insertText` without replacing the typed word, so every item is turned into a text edit with converted positions. Snippet syntax is expanded to the placeholders' default text, because the component has no snippet session.
- **Go to definition in another file** goes through the editor's show document hook: Rubric opens the file in its own tab and places the cursor, converting the server's position once the text is loaded.
- **Server lifetime.** One server per host, project folder and server name. A server keeps its documents, so a restarted server gets every open file back. After three crashes it stops; a server that ran for two minutes gets its attempts back. Missing programs are detected from the spawn error, from `command not found`, and from exit code 127 on SSH hosts.
- **Server requests.** `workspace/configuration` is answered from the server's `settings` (by section), `workspace/applyEdit` is refused, and progress and registration requests are acknowledged.
- **Formatting.** "Format Document" (Shift+Alt+F) uses the profile's formatter when the folder is trusted and the formatter handles the language, and otherwise the first language server that can format. The formatter's output replaces the text in one undoable edit, unless the buffer changed meanwhile.
- **Output panel.** It shares the bottom area with find in project; one is visible at a time. It keeps the last 10,000 lines and drops terminal color codes.
- **Real servers for tests are installed in `crates/core/tests/servers`.** `npm ci --prefix crates/core/tests/servers` installs pinned versions there; nothing is installed globally. The Angular server is pointed at that folder for its TypeScript and Angular language service, since the fixture has no `node_modules`.

## Phase 5

- **One completion path.** The editor component has one provider slot. Rubric's buffer tools fill it and forward menu requests to every `CompletionSource` (each language server through `LspCompletion`, then the profile's snippets through `SnippetSource`) and ghost text requests to `AiCompletion`. All three implement the same interface in `rubric-core`; the editor never knows where a suggestion came from. Every request carries the buffer version, a newer request cancels the older one, and results for an outdated version are dropped.
- **HTTP client.** `reqwest` 0.12.28 (pinned), with rustls on the `ring` backend (as `russh`) and the operating system's certificate store, so a self-hosted endpoint with a company certificate works. Redirects are not followed, since one could lead to plain HTTP or another host.
- **Plain HTTP rule.** HTTP is allowed for `localhost`, `*.localhost`, loopback, RFC 1918 private, link-local and IPv6 unique local addresses, written as such. A host name such as `gpu-box` is refused over HTTP even if it resolves to a private address, because the name could resolve elsewhere tomorrow; use its IP address or HTTPS.
- **The FIM format.** One adapter, `fim`: `{"model", "prompt", "suffix", "max_tokens", "stream": false}`. `model` is left out when empty. The answer is read from `choices[0].text`, `choices[0].message.content`, `response` (Ollama) or `content` (llama.cpp), so OpenAI compatible servers, Ollama's `/api/generate`, Mistral's FIM endpoint and llama.cpp work without more formats.
- **The key.** Read once from the environment variable named by `ai.api_key_env` when the config loads, held in memory that is zeroed on drop, sent only as `Authorization: Bearer`, and marked sensitive so it never shows in debug output. Error messages name the variable, never the value. If the variable is named but not set, nothing is sent and the status bar says so.
- **What is sent.** At most `max_prefix_chars` before and `max_suffix_chars` after the cursor, cut at line boundaries. Never sent: `.env` files (`.env`, `.env.*`, `*.env`), key and certificate files (`*.pem`, `*.key`, `*.p12`, `*.pfx`, `*.jks`, `*.ppk`, `id_*` except `.pub`, and others), `.npmrc`, `.netrc` and similar credential files, files under `.ssh`, `.gnupg`, `.aws`, `.azure`, `.kube` or `.docker`, any text containing a private key block, files git ignores, and files matching `ai.exclude`. A file is checked when it opens (and again when `.gitignore` or the config changes); nothing is sent until the check passes.
- **Git ignore check.** Rubric reads `.gitignore` files from the repository root down to the file, plus `.git/info/exclude`, through the file system interface, so it works the same on SSH hosts. The user's global git excludes file is not read. A file outside a git repository is never treated as ignored.
- **Answers.** At most 16 lines are shown. Text the model repeats from the rest of the current line is removed. An answer that is only whitespace, or that the text after the cursor already starts with, shows nothing. Responses over 1 MB are refused.
- **Status bar.** "AI" when configured, "AI: off for this file" when the active file may not be sent, and "AI: <reason>" in the warning color after a failed request, until the next success.

## Phase 6

- **Icon.** The RUA star in white on a dark rounded square (it replaced a red bar with lines of text), drawn by `tools/make_icon.py` without image libraries. `crates/app/build.rs` embeds it as resource 1 on Windows, where GPUI loads the window icon from.
- **Linux check.** A throwaway Debian 12 container ran fmt, clippy, the tests and a release build. The package list in the README is the one that container needed.
- **Start time.** Measured as the time until the window exists (`MainWindowHandle`), five runs each. The first start of a newly built executable takes 2 to 4 seconds because Windows scans the new file; a fresh copy of the same file showed the same delay once and not again.

## Window test pass

The release build was driven in its real window with synthetic input (Win32 messages to Rubric's own window), on a git copy of the four-stack fixture. What it found and how it was settled:

- **Completion menu while typing.** The editor asks for completions while it applies an edit, before the buffer hears of it, so the request carried the old version, the server never got the new text and the answer was dropped as outdated. `BufferVersion::observe` now ties a version to the text itself (length and hash): whoever sees a new text first bumps it, the other side gets the same number.
- **Menu filtering.** Language servers answer with every member and leave filtering to the client, and the editor component does not filter. `completion::refine` keeps the items whose filter text or label holds the typed word in order (fuzzy, case ignored), prefix matches first, then closer matches, then the source's sort text, at most 200.
- **Quick open ranking.** The matcher took the leftmost placement of the query, so "app" ranked `package.json` above `App.tsx`. It now finds the best placement (word starts and the file name count more, gaps count against).
- **Undo with nothing to undo** from the menu or the palette made the workspace send the action to the editor, which passed it back, forever. An editing action that already went through the focused editor is not sent again.
- **Dialogs and Enter.** The dialog component maps Enter to its own confirm action, which closed the dialog without choosing anything (the recovery prompt then reappeared at every start). Enter now takes the focused button, which is the first one when the dialog opens; every question puts the choice that loses nothing first (Cancel, or Restore in the recovery prompt).
- **Tree menu and focus.** A command from the tree's context menu opened its dialog while the menu still had the focus; when the dialog closed, the focus went back to the closed menu and the keyboard did nothing until a click. Menu commands now run after the menu closes, with the focus on the tree.
- **Deleting from the tree** closes the tabs of deleted files that have no unsaved changes. Tabs with changes stay open, and saving recreates the file.
- **Version control folders** (`.git`, `.hg`, `.svn`) are left out of the tree, as quick open and find in project already did.
- **Recovery** offers each file once, with the newest kept text, when several ended sessions kept the same file.
- **F12 goes to definition.** The editor component only had Ctrl+click.
- **Config errors** name the kind of value ("expected a number") instead of the Rust type ("expected f32").
- **Ghost text before a closing brace.** The answer cleanup removed every trailing line break, so a suggestion accepted between `{` and `}` pulled the brace onto its last line, inside a trailing comment. A final line break (and the indent after it) now stays when text follows the cursor on the line.
- **Shortcuts with symbols** follow the typed character: on a Turkish Q keyboard, Ctrl+/ is Ctrl+Shift+7. Kept, and noted in the README.

## Markdown preview

- **No web view.** The preview uses gpui-kit's own Markdown text view, so it starts with the window, adds no browser process and cannot run scripts from a document. The price is that raw HTML is supported only in part.
- **Formulas** are drawn by RaTeX (KaTeX's layout in Rust, fonts embedded) and **diagrams** by mermaid-rs-renderer, both pinned. Both give SVG, which GPUI's own renderer turns into bitmaps. Mermaid's layout is a reimplementation, so a diagram can look different from GitHub's. The Mermaid crate keeps a font cache in `$XDG_CACHE_HOME/mmdr` or `$HOME/.cache/mmdr` when one of these variables is set.
- **Money is not math.** `$` follows GitHub's rule: no space inside the dollars and no digit after the closing one, so "costs $5 and $10" stays text.
- **Documents are not trusted.** Formulas and diagrams have size limits and five seconds per update. Files whose name is not an image's are not read as images, SVGs that refer to other files are refused, and so are network paths (`\\server\share`), because Windows sends the user's credentials to the server when it looks at one. Links with schemes other than web and mail are refused.
- **Web images are off by default**, to keep the promise that an empty config opens no network connection, and because an image can tell its server who reads the document. The button allows them for one preview until it is closed.
- **`.mdx` is read as plain Markdown.** Its components are shown as text. Emoji shortcodes (`:smile:`) stay text too.
- **Explorer's menu is a script** (`tools/explorer-menu.ps1`), since there is no installer. It works on a copy of the program, so a rebuild or `cargo clean` does not break the menu. Folder paths are passed as `"%V\."`: a drive's path ends with a backslash, which would escape the closing quote. An entry in the first level of the Windows 11 menu needs a signed package and was left out.

## Windows installer

- **Inno Setup, for the current user.** One file, English and Turkish, no administrator rights. `installer/rubric.iss` describes it and `tools/build-installer.ps1` builds it.
- **The C runtime is linked in** (`.cargo/config.toml`). Without that, Rubric does not start on a Windows that lacks the Visual C++ Redistributable.
- **The version** comes from `Cargo.toml` through the resource in the executable, so it is written in one place.
- **Same folder and registry keys as `tools/explorer-menu.ps1`,** so the installer takes over what the script set up. The script refuses to touch an installed copy.
- **Licenses.** The build collects the license texts of every crate in the program into `THIRD-PARTY-LICENSES.txt`, since most of them must accompany a binary.
- **No builder paths.** The build shortens source paths in the program, which would show the Windows user name of whoever built it, and warns if any is left.
- **Not signed.** A certificate costs money every year; SmartScreen warns until then.
