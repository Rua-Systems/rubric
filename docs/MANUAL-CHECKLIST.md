# Manual checklist

Things that could not be checked automatically, or that need a person. Try the items marked **first** before the others.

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
- [ ] Right click in the tree: New File, New Folder, Rename, Delete. Delete moves the file to the Recycle Bin.
- [ ] Close the window with unsaved changes: the dialog offers Save All, Don't Save and Cancel.
- [ ] End the process with Task Manager while a file has unsaved changes, start Rubric again and restore them.
- [ ] Brackets next to the cursor are framed; the current line is highlighted.
- [ ] Save As shows the native save dialog.

## SSH

- [ ] "Connect to Host" (File menu or palette) lists the aliases from `~/.ssh/config`, and typing `user@host:port` offers to connect to it.
- [ ] Agent login works with the Windows OpenSSH agent (`ssh-agent` service running, key added with `ssh-add`), and with `SSH_AUTH_SOCK` on Linux. Not tested yet.
- [ ] A real host behind `ProxyJump` opens.
- [ ] Against a real Linux host (inside a new `~/rubric-test` folder only): open, edit and save a file, find in project with and without `rg`, quick open, create, rename and delete in the tree. Remove the folder at the end.
- [ ] Pull the network cable or turn off Wi-Fi while a remote file is open: the status bar shows "reconnecting", the edits stay, and saving after the network returns works (or asks, if the file changed on the server).
- [ ] An unknown host key dialog shows the same SHA256 fingerprint as `ssh-keygen -lf` on the server.

## Language servers and profiles

- [ ] Open `crates/core/tests/fixtures/stacks` with Rubric. Open a file in each of the four folders and watch the profile name in the status bar change with the tab, without the layout moving.
- [ ] Click "Angular (not trusted)" in the status bar: the prompt lists the exact commands. Trust it, then check that typing in `app.component.ts` shows completions, hovering shows types and Ctrl+click goes to definitions (needs the servers installed in the project, or on `PATH`).
- [ ] Run "Angular: ng serve" from the palette in a real Angular project, then press Stop: the dev server and its children end (check Task Manager).
- [ ] Format a file with Shift+Alt+F, once with prettier in a trusted folder and once with a language server only.
- [ ] Go to definition into another file opens it at the right line, including after emoji or Turkish letters earlier on the line.
- [ ] A language server on a remote host (over SSH) starts on the remote machine and shows diagnostics.
- [ ] Quit Rubric while servers run: no `node` processes stay behind.

