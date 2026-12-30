# Manual checklist

Things that could not be checked automatically, or that need a person. Try the items marked **first** before the others.

Items marked [x] were checked in the release build's real window with synthetic input: Win32 keyboard and mouse messages sent to Rubric's window, with screenshots taken from the window. That exercises the app the way a user would, but not a physical keyboard, the clipboard, native dialogs or drag and drop.

## Input and clipboard

- [ ] **first** With the Turkish Q keyboard layout, type `ğ ü ş ı ö ç Ğ Ü Ş İ Ö Ç` in a file. Every character appears once, nothing else happens.
- [ ] **first** With the Turkish Q layout, type `@ # { } [ ] \ |` with AltGr. The characters appear and no command runs.
- [ ] Copy Turkish text from Rubric and paste it into Notepad, then copy from Notepad and paste into Rubric. Undo the paste. (The automated tests do not use the real clipboard.)
- [ ] Type with an input method editor (for example the Windows emoji panel, `Win+.`).

## Files

- [ ] Save through a symbolic link on Windows (needs Developer Mode or admin rights to create the link). The link stays a link and the target changes. (The automated test is skipped without that right.)

## Editor window

The tests drive the same views in headless windows.

- [ ] **first** Start `rubric <folder>`. The sidebar shows the folder, files open with one click, and the dark theme looks consistent (title bar, tabs, editor, status bar).
- [ ] Drag a file and a folder from Explorer onto the window.
- [ ] Open the File menu in the title bar and use Open File and Open Folder (the native dialogs).
- [x] Right click in the tree: New File, Rename, Delete. Delete moves the file to the Recycle Bin. (New Folder not tried.)
- [ ] Close the window with unsaved changes: the dialog offers Save All, Don't Save and Cancel.
- [x] End the process while a file has unsaved changes, start Rubric again and restore them (Enter restores).
- [x] Brackets next to the cursor are framed; the current line is highlighted.
- [ ] Save As shows the native save dialog.

## Markdown preview

Tested only in headless windows; nobody has looked at it yet.

- [ ] **first** Open `README.md`, press Ctrl+K V and Ctrl+Shift+V: headings, tables, code colors and spacing look right, and the buttons at the end of the tab bar show the mode.
- [ ] **first** Formulas are sharp and sit on the text line, and Mermaid diagrams (flowchart, sequence, pie) are readable on the dark background.
- [ ] Scroll each side of a long file with the mouse wheel: the other side follows without jumping. Drag the divider.
- [ ] Copy text selected in the preview, and use a code block's copy button.
- [ ] A web link opens in the browser. "Load images" loads images from the web.
- [ ] A document with images on an SSH host shows them.

## Installer and Explorer menu

- [ ] **first** Run the installer on a Windows without Visual Studio or the Visual C++ Redistributable. Rubric starts, and Windows Settings uninstalls it.
- [ ] **first** After installing, use "Open with Rubric" on a folder, in the empty space of a folder, on a drive and on a `.md` file. Uninstalling takes the entries away.

## SSH

- [ ] "Connect to Host" (File menu or palette) lists the aliases from `~/.ssh/config`, and typing `user@host:port` offers to connect to it.
- [ ] Agent login works with the Windows OpenSSH agent (`ssh-agent` service running, key added with `ssh-add`), and with `SSH_AUTH_SOCK` on Linux. Not tested yet.
- [ ] A real host behind `ProxyJump` opens.
- [ ] **first** Against a real Linux host (in a new folder, since the automated tests use a server of their own): open, edit and save a file, find in project with and without `rg`, quick open, create, rename and delete in the tree. Remove the folder at the end.
- [ ] Pull the network cable or turn off Wi-Fi while a remote file is open: the status bar shows "reconnecting", the edits stay, and saving after the network returns works (or asks, if the file changed on the server).
- [ ] An unknown host key dialog shows the same SHA256 fingerprint as `ssh-keygen -lf` on the server.

## Language servers and profiles

- [x] Open `crates/core/tests/fixtures/stacks` with Rubric. Open a file in each of the four folders and watch the profile name in the status bar change with the tab, without the layout moving.
- [ ] Click "Angular (not trusted)" in the status bar: the prompt lists the exact commands. Trust it, then check that typing in `app.component.ts` shows completions, hovering shows types and Ctrl+click goes to definitions (needs the servers installed in the project, or on `PATH`).
- [ ] Run "Angular: ng serve" from the palette in a real Angular project, then press Stop: the dev server and its children end (check Task Manager).
- [ ] Format a file with Shift+Alt+F, once with prettier in a trusted folder and once with a language server only. (Prettier in the trusted React folder worked in the window test, CRLF kept; the language server case was not tried.)
- [ ] Go to definition into another file opens it at the right line, including after emoji or Turkish letters earlier on the line.
- [ ] A language server on a remote host (over SSH) starts on the remote machine and shows diagnostics.
- [x] Quit Rubric while servers run: no `node` processes stay behind.

## AI completion

- [ ] With a local Ollama (a local mock endpoint was used in the window test: ghost text, Tab, Escape, one request per pause, the key only in the header, nothing sent from `.env`) (`[ai] enabled = true`, `endpoint = "http://localhost:11434/api/generate"`, `model = "qwen2.5-coder:1.5b"`), typing in a TypeScript file shows gray ghost text after a short pause. Tab accepts it, Escape dismisses it, typing on replaces it.
- [ ] With an HTTPS endpoint and a key in the variable named by `api_key_env`, suggestions arrive. Removing the variable and reloading the config shows "AI: the environment variable ... is not set" in the status bar.
- [ ] `.env`, a gitignored file and a file matching `ai.exclude` show "AI: off for this file" and never get suggestions.
- [ ] With the completion menu open (Ctrl+Space), no ghost text appears.
- [ ] Turning the network off shows the failure in the status bar; the editor stays responsive.

## Finished app

The release build was driven in its window with synthetic input (see the note at the top), and the bugs found were fixed; the details are in `docs/DECISIONS.md` under "Window test pass". A person has still not used it with a physical keyboard and mouse.

- [ ] **first** Start `target\release\rubric.exe` from Explorer: no console window opens, the window and the taskbar show the Rubric icon (a white star on a dark square).
- [ ] **first** Go through the "Editor window" items above with the release build.
- [ ] On a real Linux desktop (X11 and Wayland), build with `cargo build --release` and start it. Only a container build and the headless tests ran on Linux (all passed); no Linux window was opened.

