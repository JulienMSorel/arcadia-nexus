# CLAUDE.md

Guidance for Claude (and any contributor) working in this repo.
Read **[docs/ONBOARDING.md](docs/ONBOARDING.md)** first (crates, protocol,
ports, build, tests), then **[docs/HANDOFF.md](docs/HANDOFF.md)** (current
state, open work, what is untested) and **[docs/TASKS.md](docs/TASKS.md)**
(the coordinator's board). Notes from earlier sessions:
[docs/project-memory/](docs/project-memory/INDEX.md).

Arcadia Nexus has **nothing to do with Arcadia Tools**: separate repo,
separate Claude project, separate memory. Do not copy code, rules or
notes from there unless Greg asks.

## Quick facts

- Rust workspace in `crates/` (Windows first, Android in phase 5):
  `nexus-core` (identity, config, permissions, logic without I/O),
  `nexus-net` (WireGuard via boringtun, wintun adapter, NAT traversal,
  relay client), `nexus-coord` (coordinator + relay server),
  `nexus-files` (shared folders), `nexus-ports` (Minecraft port
  sharing), `nexus-screen` (own remote screen, phase 4), `nexus-app`
  (egui window, tray icon, Windows service).
- The coordinator and relay run on **Greg's PC** with two forwarded ports
  and a DuckDNS name; the binary must also run unchanged on a VPS later.
- Public repo, `MIT OR Apache-2.0`. Only add dependencies with licences
  compatible with both (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode).
  Exception: fonts under SIL OFL 1.1 may be bundled as assets, each with
  its licence file next to it (Greg, 2026-12-04; the five theme fonts in
  `crates/nexus-app/assets/fonts/`). No other font licences.
  Exception: the official amd64 `wintun.dll` (Wintun prebuilt-binaries
  licence) may be embedded unmodified in `ArcadiaNexus.exe` at build time
  and extracted on install (Greg, 2026-12-07). The DLL itself is never
  committed; the build takes it from outside the repo and checks its hash.

## Rules

1. **Never commit** Greg's IP, DuckDNS name or token, device keys, invite
   codes, coordinator database or logs with addresses. Examples use
   `100.64.0.x` and `example.duckdns.org`.
2. The coordinator never sees user data: it stores public keys, virtual
   IPs, endpoints and permissions only. Data is end-to-end encrypted.
3. Least access by default: an invited friend sees only the ports Greg
   shares with them; a folder is shared read-only unless Greg chooses
   otherwise.
4. Every text a user sees exists in English and Latin American Spanish in
   the same change (`i18n/en.json` + `i18n/es.json`).
5. Config files upgrade themselves (`defaults_version`); never ask users
   to delete config.
6. Keep `README.md` and the relevant `docs/*.md` updated in the same change.
7. Logic goes in `nexus-core` or the crate's pure modules with unit tests;
   I/O at the edges. Every crate change comes with tests.

## Working with Greg

- Greg writes in Spanish: answer in Latin American Spanish, gender-neutral.
  Code, commits, PRs and docs stay in English.
- "Grill me" = multiple-choice questions with a recommended option, one
  decision each, never open questions; show visual mockups before
  building anything visual.
- The coordinator merges PRs into `main` itself (Greg, 2026-12-04), see
  "Git" below. Never force-push or delete branches without Greg.

## Where work runs: on Greg's computer

**Everything runs on Greg's computer (PC or laptop)** (`D:\Development\Arcadia Nexus`): the
coordinator session is a Claude Code session started there (Claude
desktop app → Code, folder `D:\Development\Arcadia Nexus\repo`, or
`claude` in a terminal in that folder). Workers are sub-agents in git
worktrees on the same PC, so they build and test locally with no upload
or Remote Control hop. Skills: [coordinate](.claude/skills/coordinate/SKILL.md),
[worker](.claude/skills/worker/SKILL.md).

- Check the PC once with `scripts\Check-Setup.ps1` (`-Install` installs
  what is missing).
- Build and test a checkout: `scripts\build-windows.ps1 -Root <folder> -NoDeploy`.
- Build, test and deploy a branch to `D:\Development\Arcadia Nexus`:
  `D:\Development\Arcadia Nexus\Build-Nexus.cmd -Ref <branch>` (nothing is
  deployed if anything fails; old files go to `Old`; `BUILD-INFO.txt`).
- **Cloud sessions** (claude.ai, no PC attached) are a fallback only:
  they write code and run `cargo fmt`, never `cargo build`/`test`; they
  push the branch and the PC builds it.

## Git

- `main` is the base. One branch per task, `claude/<task-id>-<short-name>`,
  from `main`, PR to `main`.
- Before handing out a build, the branch must contain the latest `main`
  (`git merge-base --is-ancestor origin/main HEAD`).
- Commit messages: imperative, English, one change per commit.
- **Merging** (only the coordinator; workers never merge). The coordinator
  merges a PR into `main` with a merge commit (`gh pr merge <n> --merge`)
  when all of these hold:
  1. the diff was reviewed: scope respected, tests added, no secrets
     (rule 1), en + es texts, docs updated;
  2. the branch contains the latest `main` (merge `main` into it and fix
     conflicts first);
  3. `scripts\build-windows.ps1 -NoDeploy` passed on Greg's computer on the
     branch's last commit;
  4. Greg has not said to hold it ("espera").
  Manual tests (admin rights, two machines, anything visual) stay Greg's:
  the code may be merged, but the task stays `review` in TASKS.md until he
  confirms. A cloud session never merges (it cannot build).
