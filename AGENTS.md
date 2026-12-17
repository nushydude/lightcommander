# Agent instructions

This repository implements **LightCommander**, a portable, self-contained Windows 11 x64 native Win32 file browser written in Rust (`edition = "2024"`, `windows = "0.62"`). Repository helper scripts run on Node.js 24+ (there is no root `package.json`). Read only the scoped guidance and canonical document needed for the task.

## Non-negotiable policy

- Work cleanly in the primary checkout at `C:\Users\CDAND\Projects\lightcommander`. Preserve unrelated working-tree changes and never run destructive git resets or broad deletes.
- Keep the Win32 UI thread (STA) responsive (`WM_NULL` p95 `<= 50 ms`) and never perform blocking disk or COM calls while holding `RefCell` borrows. Queue context menus, modal dialogs, drag-and-drop, and shell launches via `DeferredUiAction`.
- Preserve file safety invariants (`src/shell/file_ops.rs`, `src/shell/transfer.rs`): no silent permanent delete, no recursive junction/symlink traversal, atomic staged replace, and `FileIdentity` verification before transfers or renames.
- Never mutate the user's real taskbar jump list, Default File Explorer registry keys, or `%LocalAppData%\LightCommander\settings.json` during tests.
- Never bump versions (`scripts/bump-version.mjs`), push to `origin`, or trigger releases unless the user explicitly asks.
- Use Conventional Commit subjects (`feat(scope): ...`, `fix(scope): ...`, `perf(scope): ...`, `refactor(scope): ...`, `chore(scope): ...`, `docs(scope): ...`) explaining **why** the change was made, because `scripts/generate-release-notes.mjs` builds release notes from commit subjects.

## Routing

Run `powershell -File scripts/agent-context.ps1 -Area <area>` (or `-All`) for bounded entry points, canonical docs, tests, generated folders, and verification commands.

| Area | Read next |
|---|---|
| Architecture & threading model | `ARCHITECTURE.md` |
| Features, shortcuts & integrations | `README.md` |
| Backlog / deferred work | `BACKLOG.md`, `scripts/backlog.js` |
| Area context index | `docs/agent-context.json`, `scripts/agent-context.ps1` |
| CI & release pipelines | `.github/workflows/ci.yml`, `.github/workflows/release.yml` |

Record new deferred improvements, audit findings, and future feature/cleanup items in [`BACKLOG.md`](BACKLOG.md) via `node scripts/backlog.js add` rather than creating standalone backlog docs. When implementing a `BL-###` backlog item, follow the **Agent Execution Contract** in [`BACKLOG.md`](BACKLOG.md): inspect `scripts/agent-context.ps1 -Area <area>` and the item's `Ref / Notes`, mark `in-progress` before editing, verify with the area's tests and workspace checks, and close via `node scripts/backlog.js status BL-NNN done --note "..."` + `node scripts/backlog.js check` in the same commit.

## Verification

```powershell
node scripts/backlog.js check
node --test test/backlog.test.js test/agent-context.test.js
node scripts/bump-version.mjs --check
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace -- --test-threads=1
```
