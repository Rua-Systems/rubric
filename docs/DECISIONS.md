# Decisions

Choices that the build prompt did not cover, newest last. Each entry: what was chosen and why.

## Phase 0

- **Node.js.** The existing Node.js 24 (managed by nvm4w) is kept as is. It is an LTS line, and Phase 0 forbids upgrading tools that already work.
- **ssh-agent.** Agent authentication has no automated test. It is on the manual checklist.
- **agy.** The `agy` command is not installed, so no work is delegated.
