# Profiles

A profile gives a folder the tools of its stack: language servers, a formatter, snippets and named commands. A profile is a plain TOML file, not a plugin.

## Which profile is active

The active file decides. Rubric looks at the file's folder, then each parent folder up to the opened folder, and the nearest folder that matches a profile wins. If nothing matches, no profile is active.

Inside one folder, the most specific profile wins, in this order:

1. Project profiles (`.rubric/*.toml` in the opened folder), by file name.
2. User profiles (`profiles/*.toml` in the config folder), by file name.
3. Built-in profiles: Angular, SvelteKit, React, Node.js.

A user or project profile with the same file name as a built-in one (such as `react.toml`) replaces it.

Switching files changes the profile name in the status bar, the profile's commands in the command palette, the snippets and the language servers the file uses. Language servers that are no longer used keep running, so switching back is instant.

### Built-in profiles

| Profile | Matches a folder with | Language servers | Commands |
| --- | --- | --- | --- |
| Angular | `angular.json` | `typescript-language-server`, `ngserver` | `ng serve`, `ng build`, `ng test` |
| SvelteKit | `svelte.config.js` or `svelte.config.ts` | `svelteserver`, `typescript-language-server` | `npm run dev`, `npm run build`, `npm run check` |
| React | a `package.json` that depends on `react` | `typescript-language-server` | `npm run dev`, `npm start`, `npm run build`, `npm test` |
| Node.js | a `package.json` | `typescript-language-server` | `npm start`, `npm test`, `npm run dev` |

All four use `prettier` as their formatter. Angular templates are highlighted as HTML.

### Overriding the profile of a folder

In `config.toml`:

```toml
[profile_overrides]
"C:\\work\\shop\\admin" = "react"
"devbox:/home/me/api" = "none"
```

The key is a local path, or `host:/path` for a folder on an SSH host. The value is a profile's file name, or `none` to turn profiles off. An override covers the folder and everything below it, but a nearer folder that matches a profile still wins.

## Trust

Opening a folder never runs code from it. Until you trust the folder that owns the active profile:

- the profile's language servers do not start,
- the formatter does not run,
- named commands ask for trust before they run,
- tools in the project's `node_modules/.bin` are not used, and
- project profiles' snippets are not offered.

The status bar shows the profile as "Angular (not trusted)". Click it, or run "Profile: Trust This Folder..." from the command palette. The prompt lists exactly what would run: the language server commands, the formatter, the named commands and the folder's `package.json` scripts.

Trust is stored in `trust.toml` in the config folder, never in the project. Each entry records the host, the folder and a fingerprint of the listed commands. If any of them changes (for example a teammate edits `.rubric/*.toml` or a script in `package.json`), the folder is no longer trusted and Rubric asks again.

Language servers from your own `config.toml` (`[lsp.*]`) are yours, so they start in any folder. They are looked up on `PATH`, and in `node_modules/.bin` only when the folder is trusted.

## Writing a profile

```toml
# .rubric/vite.toml (in the project) or profiles/vite.toml (in the config folder)
name = "Vite"

[detect]
# Every rule given must hold; a profile with no rules never matches.
files = ["vite.config.ts", "vite.config.js"]  # any of these files
dependencies = ["vite"]                        # any of these in package.json
package_json = true                            # a package.json exists

[lsp.typescript]
command = ["typescript-language-server", "--stdio"]
languages = ["typescript", "tsx", "javascript"]
install = "npm install --save-dev typescript-language-server typescript"
# root_markers, initialization_options, settings and env work as in config.toml

[formatter]
# Reads the file on stdin, writes the result on stdout. {file} is the path.
command = ["prettier", "--stdin-filepath", "{file}"]
languages = ["typescript", "tsx", "javascript", "css", "json"]

[[commands]]
name = "dev server"
command = ["npm", "run", "dev"]

[[snippets]]
prefix = "comp"
description = "Component"
languages = ["tsx"]
body = """
export function ${1:Name}() {
	return <div>$0</div>;
}
"""
```

- Language ids: `javascript`, `typescript`, `tsx`, `svelte`, `html`, `css`, `json`, `markdown`, `toml`, `yaml`, `sql`, `bash`, `c`, `cpp`, `rust`, `python`.
- Named commands run in the folder that owns the profile, on the machine that holds the files (over SSH for a remote folder). Output goes to the output panel, which has a Stop button that ends the whole process tree.
- Snippets use LSP snippet syntax. The editor inserts the default text of each placeholder; it has no tab stops, so the cursor ends after the inserted text.
- A broken profile file is skipped, and a notice names the file and the reason.

## Language servers

A server starts when the first file it handles opens. There is one server per host, project folder and server name, so the four folders of a monorepo get four servers. A server for a remote folder runs on the remote machine and sees remote paths.

If a server is missing, Rubric shows one quiet notice with the install command and never installs it. If a server crashes, Rubric restarts it up to three times, waiting 1, 2 and 4 seconds, and then stops and says so. Closing the window stops every server and the processes they started.
