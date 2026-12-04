# Handoff: where the project stands (2026-12-04)

Read this before starting any work, and update it when you finish one.

## 1. State

- Phase 0 is on branch `claude/phase-0-coordinator` (PR to `main`): rules
  (`CLAUDE.md`), skills (`coordinate`, `worker`, `share-project-memory`),
  docs, PC scripts (`scripts/Check-Setup.ps1`, `scripts/build-windows.ps1`,
  `scripts/Build-Nexus.cmd`) and a Cargo workspace with seven placeholder
  crates. Only `nexus-core::vip` has real logic (virtual IP allocation).
- **Built and tested on Greg's laptop** (2026-12-04, commit `446e202`):
  `Check-Setup.ps1` all OK except `gh auth login` (pending), and
  `Build-Nexus.cmd -Ref claude/phase-0-coordinator` passed fmt, clippy,
  test and release build, and deployed both exe files. The PC has not
  been set up yet.
- Next: phase 1 wave 1 (P1-01, P1-02, P1-03 in [TASKS.md](TASKS.md)).

## 2. Decisions (grill, 2026-12-04)

| Topic | Decision |
|-------|----------|
| Repo | `JulienMSorel/arcadia-nexus`, public, `MIT OR Apache-2.0`, unrelated to Arcadia Tools |
| Coordination | One coordinator thread launches up to 3 worker threads, one branch each |
| Where work runs | Everything on Greg's computer, PC or laptop (`D:\Development\Arcadia Nexus`): coordinator session and workers there, local builds; cloud only as fallback |
| Network server | Coordinator + relay on Greg's PC, two forwarded ports, DuckDNS, outside port check; movable to a VPS later |
| Minecraft | Friends install the app and accept an invite; they see only port 25565. No public address without the app |
| Platforms | Windows first; Android in phase 5 |
| Files | Explorer inside the app |
| Remote screen | Own implementation (works on Windows Home), phase 4 |
| App look | Three themes the user picks in Settings: **Oro arcano** (default; dark violet `#17131f`, gold `#e2b33c`, Cinzel titles, Inter text), **Grafito** (graphite `#121518`, steel blue `#5aa9e6`, Space Grotesk), **Claro** (white, vermilion `#e23d12`, Sofia Sans Condensed, Instrument Sans). Mockups: https://claude.ai/artifact/FPZ5ubjUyBPgnwHU8yr4Fv |

## 3. How Greg works

- Spanish (Latin American) with Greg; code, commits, PRs and docs in English.
- "Grill me": multiple choice, a recommended option, one decision each;
  mockups before anything visual.
- Greg merges PRs; nobody else merges, force-pushes or deletes branches.

## 4. Keeping this page current

Whoever finishes work updates section 1 (and 2 when a decision changes),
and the task rows in TASKS.md.
