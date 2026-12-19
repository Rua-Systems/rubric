# Manual checklist

Things that could not be checked automatically, or that need a person. Try the items marked **first** before the others.

## Input and clipboard

- [ ] **first** With the Turkish Q keyboard layout, type `ğ ü ş ı ö ç Ğ Ü Ş İ Ö Ç` in a file. Every character appears once, nothing else happens.
- [ ] **first** With the Turkish Q layout, type `@ # { } [ ] \ |` with AltGr. The characters appear and no command runs.
- [ ] Copy Turkish text from Rubric and paste it into Notepad, then copy from Notepad and paste into Rubric. Undo the paste. (The automated tests do not use the real clipboard.)
- [ ] Type with an input method editor (for example the Windows emoji panel, `Win+.`).

## Files

- [ ] Save through a symbolic link on Windows (needs Developer Mode or admin rights to create the link). The link stays a link and the target changes. (The automated test is skipped without that right.)
