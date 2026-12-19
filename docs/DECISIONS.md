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
