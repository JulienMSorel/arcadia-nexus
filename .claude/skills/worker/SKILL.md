---
name: worker
description: How a worker thread of Arcadia Nexus does one task from docs/TASKS.md - own branch, code with tests, en + es texts, local build and test on Greg's PC, push and report to the coordinator. Use when the coordinator (or Greg) hands you a task id.
---

# Worker: one task, one branch

1. **Read first**: `CLAUDE.md`, the task in `docs/TASKS.md`,
   `docs/ONBOARDING.md` sections for the crates you touch.
2. **Branch**: `claude/<task-id>-<short-name>` from `origin/main`
   (in your worktree: `git fetch origin && git switch -c <branch> origin/main`).
3. **Scope**: change only the crates/files the task lists. Need something
   outside it? Stop and report to the coordinator instead.
4. **Write**:
   - Logic in pure functions with unit tests; I/O at the edges.
   - Every user-visible text in `i18n/en.json` and `i18n/es.json`.
   - Update the crate's section in `docs/ONBOARDING.md` and anything in
     `README.md` that changed.
   - No secrets, real IPs, DuckDNS names or tokens anywhere (CLAUDE.md rule 1).
5. **Check on the PC** (never skip, never in the cloud):
   ```
   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\build-windows.ps1 -Root . -NoDeploy
   ```
   It runs `cargo fmt --check`, `clippy -D warnings`, `cargo test` and a
   release build. Fix until it passes. (Cloud session without the PC: only
   `cargo fmt --all`, and say the build is pending.)
6. **Commit and push**: small commits in English;
   `git push -u origin <branch>`.
7. **Report** to the coordinator: branch, last commit, the command you ran
   and its result, anything untested, and what Greg should try by hand.
   Do not open the PR, do not merge.
