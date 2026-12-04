---
name: share-project-memory
description: Copy Claude's notes for Arcadia Nexus between a Claude account's memory and docs/project-memory/ in the repo, so every account and machine shares the same knowledge. Use when Greg asks to sync or share memory, at the end of a thread or phase that learned something, or when starting in an account that has no notes for this project.
---

# Share project memory through the repo

The repo is the one thing every Claude account and machine sees, so shared
knowledge lives in git:

| What | Where |
|------|-------|
| Standing rules | `CLAUDE.md` |
| Current state | `docs/HANDOFF.md` |
| Task board | `docs/TASKS.md` |
| Notes and decisions, one file per subject | `docs/project-memory/*.md`, index `INDEX.md` |
| Procedures | `.claude/skills/<name>/SKILL.md` |

## Export: memory -> repo

1. Branch from `main` (`claude/memory-<date>`) or use the current task branch.
2. Copy each note about Arcadia Nexus into `docs/project-memory/<name>.md`
   (frontmatter `name`, `description`, `type`; then the fact with
   **Why:** and **How to apply:**) and add or update its line in `INDEX.md`.
3. Remove anything that must not be public: IPs, DuckDNS names, tokens,
   keys, e-mail addresses, invite codes.
4. Commit "Refresh project-memory (YYYY-MM-DD)", push, PR to `main`.

## Import: repo -> memory

1. `git fetch origin main` and read `docs/project-memory/INDEX.md`.
2. Merge each note that memory lacks or has older (one note per subject).
3. Read `docs/HANDOFF.md` before building on anything.

## Rules

- Notes are point-in-time: code and `docs/HANDOFF.md` win where they disagree.
- Notes about Arcadia Tools do not belong here.
