# Project Backlog

Canonical, git-tracked backlog for deferred enhancements, performance work, bug fixes, tech debt, and cleanups. Record new backlog items here (or via `node scripts/backlog.js add`) instead of creating standalone backlog markdown files.

## Conventions

- **Priority:** `P0` (critical), `P1` (high), `P2` (medium), `P3` (low / structural)
- **Category:** `perf`, `ux`, `cleanup`, `bug`, `feature`, `arch`
- **Area:** matches `docs/agent-context.json` areas (`app`, `bench`, `docs`, `fs`, `model`, `quicklook`, `release`, `scripts`, `shell`, `ui`)
- **Effort:** `S` (< half day), `M` (1-2 days), `L` (multi-day; split before implementing)
- **Status:** `open`, `in-progress`, `blocked`, `done`, `wontfix`

```powershell
node scripts/backlog.js list --priority P1
node scripts/backlog.js add --title "..." --priority P2 --category perf --area ui --effort S --ref "src/ui/window.rs"
node scripts/backlog.js status BL-001 done --note "Shipped in commit ..."
node scripts/backlog.js check
```

## Agent Execution Contract

Follow this lifecycle whenever asked to work one or more `BL-###` items (from any coding agent):

1. **Select & scope:** Pick the requested `BL-###` ID (or the highest-priority `open` item via `node scripts/backlog.js list --priority P1`). Read the item's `Ref / Notes`, any linked docs, and the area's bounded context via `powershell -File scripts/agent-context.ps1 -Area <area>`.
2. **Claim before editing:** Mark the item in progress (`node scripts/backlog.js status BL-NNN in-progress`). Keep one item (or one tightly coupled small batch) per commit. Split `L`-effort items into smaller `S`/`M` items via `node scripts/backlog.js add` before coding.
3. **Hard guardrails:**
   - Work strictly in the primary checkout (`C:\Users\CDAND\Projects\lightcommander`); preserve unrelated working-tree changes and never run destructive git resets or broad deletes.
   - Keep the Win32 UI thread (STA) non-blocking (`WM_NULL` p95 `<= 50 ms`) and never perform blocking disk or COM calls while holding `RefCell` borrows; queue modals, menus, and shell launches via `DeferredUiAction`.
   - Preserve LightCommander's file safety invariants: no silent permanent delete, no recursive junction/symlink traversal, atomic staged replace, and `FileIdentity` verification before destructive or transfer dispatch.
   - Never mutate the user's real taskbar jump list, Default File Explorer registry keys, or `%LocalAppData%\LightCommander\settings.json` in tests.
   - Do not bump versions (`scripts/bump-version.mjs`), push to `origin`, or trigger releases unless explicitly asked.
4. **Implement & verify:** Add or update focused unit/regression tests alongside the change. Run the area's verification commands from `scripts/agent-context.ps1 -Area <area>`, and before committing Rust changes run `cargo fmt --all -- --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, and `cargo test --locked --workspace -- --test-threads=1` (plus `node scripts/bump-version.mjs --check` if version or Cargo files changed).
5. **Close and commit:**
   - Mark the item closed in `BACKLOG.md` with `node scripts/backlog.js status BL-NNN done --note "<short outcome>"` (or `blocked --note "<reason>"` if blocked on user input).
   - Update `README.md` or `ARCHITECTURE.md` if user-facing behavior, shortcuts, menus, or modules changed.
   - Run `node scripts/backlog.js check`.
   - Stage only your changes and commit with a Conventional Commit message (`feat(scope): ...`, `fix(scope): ...`, `perf(scope): ...`, `refactor(scope): ...`, `chore(scope): ...`, `docs(scope): ...`) explaining **why** the change was made (referencing `(BL-NNN)`), since `scripts/generate-release-notes.mjs` builds release notes from commit subjects.
6. **Log discoveries:** Record any newly discovered out-of-scope bugs, cleanups, or follow-ups via `node scripts/backlog.js add ...` instead of expanding the current commit or creating standalone backlog docs.

## Active Backlog

| ID | Priority | Category | Area | Effort | Status | Title | Ref / Notes |
|---|---|---|---|---|---|---|---|

## Completed

| ID | Priority | Category | Area | Effort | Status | Title | Closed / Notes |
|---|---|---|---|---|---|---|---|
| BL-016 | P2 | ux | ui | S | done | Default delete confirmations to Yes and restore pane focus after dialogs or reactivation | 2026-12-18: Defaulted delete confirmations to Yes and restored last focused child (or active list) on reactivation and after modal dialogs. |
