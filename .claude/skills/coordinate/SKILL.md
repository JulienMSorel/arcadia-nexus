---
name: coordinate
description: Run Arcadia Nexus as the coordinator thread - plan a phase into tasks, launch up to 3 worker threads (sub-agents in git worktrees on Greg's PC), review and build their branches, open PRs and keep docs/TASKS.md and docs/HANDOFF.md current. Use when Greg says "coordina", "coordinate phase N", "siguiente tarea", "lanza los hilos" or asks what is next.
---

# Coordinate Arcadia Nexus

The coordinator is one Claude Code session **on Greg's PC**, in
`D:\Development\Arcadia Nexus\repo`. It does not write feature code
itself: it plans, launches workers, reviews, builds and reports.

## 1. Load the state

1. `git fetch origin` and `git switch main && git pull --ff-only`.
2. Read `docs/HANDOFF.md`, `docs/TASKS.md`, `docs/project-memory/INDEX.md`.
3. Check open PRs: `gh pr list`. A task whose PR was merged becomes
   `done` in TASKS.md.

## 2. Plan

1. Take the phase Greg named (or the next one in TASKS.md). Split it into
   tasks that **do not touch the same crate or file**. Each task in
   TASKS.md has: id (`P1-03`), goal, crates/files it may change,
   "done when" (tests and visible result), depends on.
2. Anything Greg must decide: ask with "Grill me" rules (multiple choice,
   recommended option, one decision each; mockups first for anything
   visual). Never start a visual task before Greg picked its mockup.
3. Show Greg the wave (up to 3 tasks) in Spanish, one line each, and start
   unless he says to wait.

## 3. Launch workers (up to 3 at a time)

On the PC, launch each task as a sub-agent with the Agent tool and
`isolation: "worktree"`, all in one message so they run in parallel.
Prompt for each (in English):

```
You are a worker for Arcadia Nexus. Follow .claude/skills/worker/SKILL.md.
Task <id>: <goal>
You may change: <crates/files>. Do not change anything else.
Done when: <tests/result>.
Branch: claude/<id>-<short-name> from origin/main.
Report: branch, last commit, what you ran and its result, what Greg should try.
```

Rules for the wave:
- Only one task may add or bump workspace dependencies (root
  `Cargo.toml`); others add dependencies only in their own crate's
  `Cargo.toml`. `Cargo.lock` conflicts are fixed by the coordinator.
- Builds are heavy: if the PC is slow, launch 2 instead of 3.
- If the Agent tool has no worktree isolation, run tasks one at a time
  in `git worktree add ..\wt-<id> -b claude/<id>-<name> origin/main`.

**Fallback without the PC** (Greg in a claude.ai cloud session): launch
each task with `create_session` (source_url = this repo, prompt as above
plus "cloud session: no cargo build/test, only cargo fmt; push the
branch"), then ask Greg to run `Build-Nexus.cmd -Ref <branch>` on the PC.

## 4. Review and build

For each finished worker:
1. Read its diff (`git diff origin/main...<branch>`): scope respected, tests
   added, no secrets (rule 1 in CLAUDE.md), en + es texts, docs updated.
2. Build and test it on the PC:
   `powershell -NoProfile -ExecutionPolicy Bypass -File scripts\build-windows.ps1 -Root <worktree> -NoDeploy`.
   On failure, send the error back to that worker (SendMessage) or fix it
   in a follow-up worker; never hand Greg a red branch.
3. Push and open the PR: `gh pr create --base main --head <branch>` with
   a summary, how it was tested and what Greg should try.
4. Merge it yourself when the merge conditions in CLAUDE.md ("Git") hold:
   one PR at a time; before each, merge the latest `origin/main` into the
   branch, fix conflicts (`Cargo.lock`: re-resolve with
   `CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS=fallback cargo update -w`),
   rebuild with `build-windows.ps1 -NoDeploy`, push, then
   `gh pr merge <n> --merge`. Red build or Greg said "espera": do not merge.
   Never force-push or delete branches.
5. Update `docs/TASKS.md` (status `done` with PR link once merged; `review`
   while a manual test of Greg's is pending) in the coordinator's own
   small PR or in the next task's branch.

## 5. Report to Greg (Spanish)

- Which tasks finished, their PRs, test results, what to try.
- When Greg wants to try it: `Build-Nexus.cmd -Ref <branch>` deploys it to
  `D:\Development\Arcadia Nexus` (`ArcadiaNexus.exe`, `ArcadiaNexusCoord.exe`).
- What was merged, and which manual tests are still Greg's.
- Then launch the next wave. Never force-push or delete branches.

## 6. Close the phase

When every task of the phase is merged: update `docs/HANDOFF.md`
(versions, what works, what is untested), save new knowledge with the
`share-project-memory` skill, and propose the next phase.
