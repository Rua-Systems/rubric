# Phase 1: foundation gates

Checked on 2026-12-19 on a laptop with Windows 11, a Core i7-14650HX and 16 GB RAM: gpui-kit 1.0.0, Rust 1.100.1, release build.

The throwaway spike was `crates/spike`. Phase 2 removed it: the gate tests now live in `crates/app/tests/gates.rs` and the benchmark in `crates/app/examples/large_file_bench.rs`.

## Gate 1: release build, window opens

**Pass.** `cargo build --release` succeeds and the window opens and draws frames.

The first build failed because Windows Smart App Control blocked the unsigned build scripts that cargo compiles and runs (`os error 4551`). With it on, Rubric cannot be built.

## Gate 2: a 100,000 line file

**Pass.** A generated Rust file of 100,000 lines (3.5 MB, with Turkish text) was opened in the real window. The editor scrolled through the whole file and then took 240 typed characters in the middle line.

Frame pacing depends on the display and the desktop session, so the CPU work per frame was measured: the update plus one full synchronous frame (layout, prepaint, paint, with real DirectWrite text shaping).

| Scenario (100,000 lines, Rust highlighting) | p50 | p95 | max |
| --- | --- | --- | --- |
| Jump through the file, 300 frames | 5.2 ms | 8.5 ms | 12.8 ms |
| Scroll 3 lines per frame, 240 frames | 1.6 ms | 2.6 ms | 6.6 ms |
| Type one character per frame, 240 frames | 1.7 ms | 2.7 ms | 5.9 ms |
| Edit call alone while typing | 0.2 ms | 0.3 ms | 0.5 ms |

Time from process start to the first drawn frame with this file: 0.43 to 1.1 s across runs (the first run after a build is the slow one).

**Finding:** with code folding on (the editor's default), typing in this file cost 18 ms per key, because folding recomputes its ranges on every edit. Rubric turns folding off (see `DECISIONS.md`). The table above was measured with folding off.

## Gate 3: Turkish characters and AltGr

**Pass (automated part).** Headless UI tests type `ğ ü ş ı ö ç Ğ Ü Ş İ Ö Ç` and `@ # { } [ ] \ |` into the editor and read them back.

AltGr on Windows arrives as Ctrl+Alt. GPUI's Windows backend marks such a key down as "prefers character input" when it produces a character, and then skips key bindings if the focused element accepts text. A test binds Ctrl+Alt+Q to an action, sends AltGr+Q (`@` on the Turkish Q layout) and checks that the action did not fire and `@` was typed, and that a real Ctrl+Alt+Q chord still fires the action.

Not automated: a physical keyboard with the Turkish layout. On the manual checklist.

## Gate 4: copy, paste and undo with non-ASCII text

**Pass (automated part).** Headless UI tests copy a selection with `ğ` and `İ`, paste it, undo, redo, and paste outside text with CRLF and an emoji (normalized to one line ending).

The real Windows clipboard was not checked. On the manual checklist.

## Gate 5: custom completion sources and ghost text

**Pass.** The editor component has a provider seam: `EditorState::lsp_mut()` holds a `completion_provider: Rc<dyn CompletionProvider>` (plus hover, definition, code action and other providers).

- `CompletionProvider::completions` feeds the completion menu. The editor calls it on trigger characters, or when the app dispatches `ShowCompletions` (there is no default key binding).
- `CompletionProvider::inline_completion` returns ghost text. The editor calls it after a debounce (`inline_completion_debounce`, 300 ms by default), draws the suggestion after the caret without changing the buffer, accepts it with Tab and dismisses it with Escape or further typing. Results that arrive after the text changed are dropped by the editor.

Tests install our own provider and check the menu request, ghost text acceptance with Tab (including Turkish text in the suggestion) and dismissal with Escape.

**How Rubric uses it:** there is one provider slot, so Rubric installs a single composite provider. It forwards menu requests to the language server source and ghost text requests to the AI source, behind Rubric's own completion interface (`rubric-core`), which adds buffer versions and cancellation. The editor itself draws the ghost text, so Rubric needs no custom drawing.
