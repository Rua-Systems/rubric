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

