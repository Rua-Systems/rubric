# Rubric

Rubric is a small, fast, open source code editor for Windows and Linux. By default it opens files and colors code, nothing more. Everything smarter stays off until you turn it on:

- **SSH:** open and edit a project on a remote Linux machine, without installing anything there.
- **Language servers:** attach external language servers through the config file.
- **Profiles:** in one window, each subfolder gets the tools of its own stack (Angular, React, SvelteKit, Node.js), switching with the active file.
- **AI completion:** optional ghost text from an HTTP endpoint you configure.

Markdown files also have a [preview](#markdown-preview), beside the editor or in its place.

With an empty config Rubric starts no language server, opens no network connection and runs no background service.

"Rubric" is a working name. The display name lives in one constant, `APP_NAME` in `crates/core/src/lib.rs`.

## Install on Windows

Download `rubric-<version>-windows-x64-setup.exe` from the [releases page](https://github.com/Rua-Systems/rubric/releases) and run it. It installs for your user only and needs no administrator rights. It can add "Open with Rubric" to the right-click menu of folders, drives and Markdown files. Running a newer installer updates Rubric, and Windows Settings uninstalls it; your config stays.

The installer is not signed, so Windows SmartScreen may warn about an unknown publisher: choose "More info", then "Run anyway". With Smart App Control on, Windows blocks it.

On Windows 11 the right-click entry is under "Show more options"; Shift+right-click opens that menu directly. To open Markdown files in Rubric with a double click, right-click one, choose Open with, Choose another app, Rubric, Always. Windows lets only the user set that.

There is no package for Linux yet; build it from source.

## Build

You need Rust (stable, with `rustfmt` and `clippy`) and a C/C++ toolchain.

- **Windows:** Visual Studio Build Tools with the "Desktop development with C++" workload and a Windows 10/11 SDK. Windows Smart App Control must be off, because it blocks the build scripts cargo compiles.
- **Linux:** gcc or clang, make, pkg-config, CMake, and the development packages for fontconfig, freetype, Wayland, X11, xcb, xkbcommon and Vulkan, plus a Vulkan driver at run time. On Debian 12 or Ubuntu: `sudo apt install build-essential clang cmake pkg-config libfontconfig-dev libfreetype-dev libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libx11-dev libx11-xcb-dev libxcb1-dev libvulkan-dev`. This list built Rubric and passed its tests in a Debian 12 container; the window itself was not opened on Linux.

```sh
cargo build --release
```

The program is `target/release/rubric` (`rubric.exe` on Windows). On Windows it carries its icon and opens no console window.

The Windows installer needs [Inno Setup 6](https://jrsoftware.org/isinfo.php) (`winget install JRSoftware.InnoSetup`) and PowerShell 7. It ends up in `target\installer`:

```powershell
pwsh -File tools\build-installer.ps1
```

Tests:

```sh
cargo test --workspace
```

Some tests need more: the SSH tests need `sh` (Git for Windows provides it on Windows), the language server tests need Node.js, and the real server tests need `npm ci --prefix crates/core/tests/servers` first (pinned versions, installed only in that folder).

## Run

```sh
rubric                 # an empty window
rubric path/to/folder  # a folder in the sidebar
rubric path/to/file.rs # one file
```

You can also open files and folders from the File menu or by dragging them onto the window.

### Right-click menu without the installer

For a build of your own, this copies the release build to `%LOCALAPPDATA%\Programs\Rubric` and adds the same right-click entries. `-Remove` takes everything out again.

```powershell
powershell -ExecutionPolicy Bypass -File tools\explorer-menu.ps1
```

### Keys

| Key | Command |
| --- | --- |
| Ctrl+P | Quick open a file by name |
| Ctrl+Shift+P, F1 | Command palette |
| Ctrl+N, Ctrl+O, Ctrl+K Ctrl+O | New file, open file, open folder |
| Ctrl+S, Ctrl+Shift+S, Ctrl+Alt+S | Save, save as, save all |
| Ctrl+W | Close tab |
| Ctrl+Tab, Ctrl+Shift+Tab | Next and previous tab |
| Ctrl+F, Ctrl+H, F3, Shift+F3 | Find, replace, next and previous match |
| Ctrl+Shift+F | Find in project |
| Ctrl+G | Go to line |
| Ctrl+/ | Toggle comment (Ctrl+Shift+7 on a Turkish Q keyboard, where `/` is Shift+7) |
| F12, Ctrl+click | Go to definition |
| Ctrl+Space | Completions |
| Shift+Alt+F | Format document |
| Ctrl+Shift+V | Markdown preview in place of the editor, and back |
| Ctrl+K V | Markdown preview beside the editor, and back |
| Ctrl+Shift+O | Go to a heading (Markdown) |
| Ctrl+B | Show or hide the sidebar |
| Ctrl+, | Open the config file |
| Ctrl+Z, Ctrl+Y | Undo, redo |

Shortcuts follow the character a key types, not its position, so on other keyboard layouts a shortcut with a symbol is pressed the way that symbol is typed.

Everything else (connect to host, trust folder, run a profile command, toggle the output panel) is in the command palette.

## Markdown preview

For `.md`, `.markdown` and `.mdx` files (`.mdx` is read as plain Markdown). The preview follows the text as you type, and the editor and the preview beside it scroll together.

- GitHub's Markdown: tables, task lists, footnotes, strikethrough, links, and alerts (`> [!NOTE]`, `TIP`, `IMPORTANT`, `WARNING`, `CAUTION`).
- Code blocks with syntax colors and a copy button.
- LaTeX formulas: `$...$`, `$$...$$` and ` ```math ` blocks.
- Mermaid diagrams in ` ```mermaid ` blocks.
- YAML frontmatter.
- Images from the document's folder, also on an SSH host. Images from the web are loaded only after you click "Load images" or set `web_images = true`, and only over HTTPS.
- A click on a task's box changes the text in the editor.
- Links to other files open in Rubric (`#heading` and `#L12` work), and web links open in the browser.

Everything is drawn inside Rubric. There is no web view, no JavaScript runs and nothing is sent anywhere. Raw HTML is supported only in part.

## Languages

Syntax highlighting through Tree-sitter for JavaScript, TypeScript, TSX, Svelte, HTML, CSS, JSON, Markdown, TOML, YAML, SQL, Bash, C, C++, Rust and Python.

There is no Tree-sitter grammar for Angular templates in the editor component, so Angular templates (`*.component.html`) use HTML highlighting. The Angular language server still gives them completions and diagnostics.

## Config reference

The config is one TOML file:

- Windows: `%APPDATA%\rubric\config.toml`
- Linux: `~/.config/rubric/config.toml`

Run "Preferences: Open Config File" (Ctrl+,) to open it; Rubric creates a commented template the first time. Saving it applies it. A broken config shows the line and the reason, and Rubric keeps running with the defaults.

```toml
[editor]
font_family = ""        # empty: the platform's monospace font
font_size = 14.0
tab_width = 4           # 1 to 16
insert_spaces = true    # for files whose indentation cannot be detected
soft_wrap = false
show_sidebar = true

# The Markdown preview.
[preview]
open = "editor"         # how Markdown files open: "editor", "side" or "preview"
font_size = 15.0
scroll_sync = true      # the editor and the preview scroll together
web_images = false      # load images from the web without asking

# A language server. It starts when the first file of one of its languages
# opens, once per host, project folder and server.
[lsp.typescript]
command = ["typescript-language-server", "--stdio"]
languages = ["typescript", "tsx", "javascript"]
root_markers = ["tsconfig.json", "package.json"]  # optional: nearest folder with one of these
install = "npm install -g typescript typescript-language-server"  # shown if it is missing
initialization_options = { preferences = { quotePreference = "single" } }  # optional
settings = { typescript = { format = { semicolons = "insert" } } }         # optional
env = { NODE_OPTIONS = "--max-old-space-size=4096" }                       # optional

# AI completion, off by default.
[ai]
enabled = true
endpoint = "http://localhost:11434/api/generate"  # the full URL
model = "qwen2.5-coder:1.5b"
api_key_env = "RUBRIC_AI_KEY"  # the NAME of the variable holding the key; empty for none
format = "fim"                 # the only format: prompt and suffix
debounce_ms = 300
max_prefix_chars = 3000        # sent before the cursor
max_suffix_chars = 1000        # sent after the cursor
max_tokens = 64
timeout_ms = 10000
exclude = ["*.secret.ts", "internal/**"]  # never sent, besides the built-in rules

[ssh]
keepalive_secs = 15
connect_timeout_secs = 15

# Force a profile for a folder ("host:/path" for a remote folder), or "none".
[profile_overrides]
"C:/work/shop/admin" = "react"
"devbox:/home/me/api" = "none"
```

Language ids: `javascript`, `typescript`, `tsx`, `svelte`, `html`, `css`, `json`, `markdown`, `toml`, `yaml`, `sql`, `bash`, `c`, `cpp`, `rust`, `python`.

Other files in the config folder:

- `profiles/*.toml`: your own profiles (see [docs/PROFILES.md](docs/PROFILES.md)).
- `trust.toml`: the folders you trusted, with a fingerprint of their commands.

Unsaved changes are kept in `%LOCALAPPDATA%\rubric\recovery` (Linux: `~/.local/share/rubric/recovery`) and offered for restore after a crash.

### SSH

"Connect to Host..." lists the hosts in `~/.ssh/config` and also accepts `user@host:port`. Supported options: `Host` patterns (with `!` negation), `Include`, `HostName`, `User`, `Port`, `IdentityFile`, `IdentitiesOnly`, `IdentityAgent none`, `ProxyJump` and `UserKnownHostsFile`. Options that change how a connection works but are not supported (such as `ProxyCommand`, `CertificateFile` or port forwarding) are shown as a warning when you connect. `Match` blocks are skipped.

Authentication tries the SSH agent (the Windows OpenSSH agent on Windows, `SSH_AUTH_SOCK` on Linux), then key files (asking for a passphrase), then keyboard-interactive and password. Passwords and passphrases are never stored or logged. Host keys are checked against `known_hosts`; an unknown key shows its fingerprint and asks, and a changed key blocks the connection.

Files go through SFTP. Search runs on the remote machine (`rg` if present, else `git grep` or `grep`). Language servers and profile commands also run there. Nothing is installed on the remote machine.

### AI completion

Only a window around the cursor is sent. Never sent: `.env` files, private keys and certificate files, credential files such as `.npmrc` and `.netrc`, files in `.ssh` and similar folders, any text containing a private key, files git ignores, and files matching `ai.exclude`. Plain HTTP is accepted only for `localhost` and private network addresses; anything else needs HTTPS. The key is read from the environment variable you name and is never written to the config or logs.

Ghost text appears after a short pause. Tab accepts it and Escape dismisses it. When the completion menu is open, the menu wins.

The `fim` format sends `{"model", "prompt", "suffix", "max_tokens", "stream": false}` and reads the answer from `choices[0].text`, `choices[0].message.content`, `response` or `content`. That covers OpenAI compatible completion endpoints, Ollama's `/api/generate`, Mistral's FIM endpoint and llama.cpp.

## Performance

Measured on a laptop (Windows 11, Core i7-14650HX, 16 GB RAM, release build):

| What | Result |
| --- | --- |
| Start to window, empty window | 0.27 to 0.41 s (five runs) |
| Start to window, with a folder or a file | 0.27 to 0.36 s |
| First start of a newly built executable | 2.3 to 4.0 s (Windows scans the new file once) |
| Memory, empty window | 61 MB working set, 84 MB private |
| Memory, four project fixture folder open | 63 MB working set, 85 MB private |
| Memory, one TypeScript file open | 67 to 74 MB working set, 86 to 88 MB private |
| Typing in a 100,000 line file, work per frame | 1.5 ms median, 2.3 ms p95 |
| Opening a 100,000 line file, to first frame | 0.40 s |

These figures are from before the Markdown preview was added. Typing was measured with `cargo run --release -p rubric-app --example large_file_bench -- --bench --no-folding` (the editor component with Rubric's settings, without language servers).

## Documents

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): how the code is organized.
- [docs/PROFILES.md](docs/PROFILES.md): profiles, trust and language servers.
- [docs/DECISIONS.md](docs/DECISIONS.md): choices made along the way, and why.
- [docs/MANUAL-CHECKLIST.md](docs/MANUAL-CHECKLIST.md): what to check by hand.

## License

Apache-2.0. See [LICENSE](LICENSE).

Rubric is built on [gpui-kit](https://github.com/longbridge/gpui-kit) (GPUI, `gpui-component` and its code editor), [russh](https://github.com/Eugeny/russh) and other crates under their own licenses.
