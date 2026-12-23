# Handoff: where the project stands (2026-12-22)

Read this before starting any work, and update it when you finish one.

## 1. State

- Phase 0 is merged into `main` (PR #1): rules (`CLAUDE.md`), skills
  (`coordinate`, `worker`, `share-project-memory`), docs, PC scripts and the
  Cargo workspace. Built and tested on Greg's laptop (2026-12-04).
- **Phase 1 wave 1 is merged into `main`** (2026-12-04, by the coordinator
  under the new merge rule). Each branch passed `build-windows.ps1 -NoDeploy`
  (fmt, clippy, test, release build) on Greg's computer after `main` was
  merged into it:
  - P1-01 PR #2 `claude/P1-01-identity-config`: `nexus-core` gets
    `identity` (X25519, WireGuard base64), `device`, `config`
    (`defaults_version` upgrade) and `permissions`.
  - P1-02 PR #3 `claude/P1-02-coordinator-api`: the coordinator API
    (`/v1/register`, `peers`, `endpoint`, `whoami`, `info`), with a SQLite
    store, a pinned self-signed TLS certificate, and `invite`/`serve` CLI
    commands in en + es.
  - P1-03 PR #4 `claude/P1-03-tunnel`: a wintun + boringtun tunnel from a
    static config, with `tunnel` and `keygen` examples. **Untested:** the real
    LAN ping between PC and laptop (needs admin and `wintun.dll`; steps in
    ONBOARDING 6.1).
- The workspace says `rust-version = 1.89` since P3-05 (rusqlite 0.43,
  rcgen 0.14, sha2 0.11 and time need it). The app's real minimum is
  higher: egui/eframe 0.38 declare 1.95, tray-icon/muda 1.92. The
  toolchain is `stable`, so builds work; raising it again is a minor open
  follow-up.
- **P1-08 merged** (PR #6, 2026-12-04):
  - The coordinator uses `nexus-core` types, including the new
    `nexus_core::proto` for the `/v1` wire types.
  - Guest ports are per owner device: `invite --role guest --device <id>
    --ports 25565`. The new `devices` command lists the ids.
  - Schema v2 migrates old global guest ports onto every owner device that
    exists at upgrade time.
- **P1-04 merged** (PR #8, 2026-12-04): `ArcadiaNexus.exe` is now a headless
  agent.
  - Commands `join`, `run` and `status`.
  - It syncs peers every 15 s and reports its endpoint (`--advertise` for the
    PC that hosts the coordinator).
  - The coordinator certificate is pinned by its fingerprint.
  - Its data is in `%ProgramData%\Arcadia Nexus\Agent`; `device.toml` holds
    the private key and is locked with icacls.
  - The duplicate key and config types are gone: `nexus-net` uses
    `nexus-core` and `nexus_core::proto`.
  - **Untested:** the real adapter, and the laptop on a phone hotspot
    reaching the PC (ONBOARDING 6.2). This needs router forwards for
    8443/TCP and 41641/UDP. If the home line is behind carrier NAT, it
    cannot work before the relay (P1-05).
- **P1-05 merged** (PR #10): a relay inside `ArcadiaNexusCoord.exe`, on
  TLS 8443, so the router still needs only two forwarded ports.
  - It uses an HTTP/1.1 upgrade on `/v1/relay`, then binary frames.
  - It forwards only already-encrypted WireGuard datagrams, and only
    between devices where `may_see` holds both ways.
  - Agents try direct first, move to the relay after 12 s, and probe
    direct every 60 s.
  - **Untested:** two real devices on two outside networks
    (ONBOARDING 6.3).
- **P1-07 merged** (PR #11): the window (eframe/egui), three themes with a
  contrast test, five bundled OFL fonts (egui's default fonts are off),
  the tray icon, and `service install|uninstall|start|stop`.
  - The agent writes `status.json` for the window.
  - Theme and language are saved per user in `%APPDATA%`.
  - **Untested:** the service as admin, the tray icon, and the window with a
    live agent (ONBOARDING 6.4). Latency is not measured yet.
- **P1-06 merged** (PR #13):
  - DuckDNS: `ArcadiaNexusCoord.exe duckdns set|clear|status`. The token
    is masked and locked with icacls. The updater runs every 5 min in
    `serve`.
  - TCP 8443 is checked through ifconfig.co every 30 min; the check is
    configurable and can be turned off.
  - UDP 41641 shows open on evidence of a direct handshake from one of
    Greg's devices outside the LAN, otherwise "not verified yet".
  - `GET /v1/server` (owners only) feeds the window's status band.
  - **Untested:** real calls to DuckDNS and ifconfig.co, and the band with a
    live agent (ONBOARDING 6.5).
- **All phase 1 code is merged.** Phase 1 closes when Greg's manual tests
  pass: 6.1 (LAN ping), 6.2 (hotspot), 6.3 (relay), 6.4 (window, tray,
  service) and 6.5 (DuckDNS and ports). After that: share project memory.
- **Phase 2 is planned** (TASKS.md, 2026-12-07).
- **P2-01 merged** (PR #19, 2026-12-07): the guest port filter in
  `nexus-net::filter`, on every device. An owner device lets a guest in
  only on TCP/UDP ports from `role.access[this device]`, plus replies to
  flows the owner opened; everything else from a guest is dropped (direct
  and relayed). A guest device also refuses to send anything else (defence
  in depth). Rules swap at every sync; before the first sync every peer is
  closed (only replies), so a device that cannot reach the coordinator at
  start accepts no new inbound connections until it syncs. The status line
  counts "N by the port filter".
  **Untested:** the real adapter: from a guest,
  `Test-NetConnection 100.64.0.1 -Port 25565` succeeds and `-Port 3389` /
  `-Port 445` fail. Follow-up: keep role/reach in `peers.json` so the
  cached peers get their rules before the first sync.
- **P2-03 merged** (PR #16, 2026-12-07): `nexus_ports::ping` asks a
  Minecraft Java server for its status (Server List Ping): version, players,
  plain-text MOTD, mod loader (NeoForge/Forge from explicit markers only).
  Blocking, 3 s connect timeout and one 3 s deadline. Example:
  `cargo run -p nexus-ports --example mcstatus -- 127.0.0.1:25565`.
  **Untested:** a real server (Greg's NeoForge 1.21.1); no SRV lookup.
- **P2-02 merged** (PR #17, 2026-12-07): invite codes `nexus1:...`
  (address, certificate fingerprint, one-time token, CRC-32) in
  `nexus_core::invite`; invites expire after 24 h.
  - Owner-only API: `POST/GET /v1/invites`, `DELETE /v1/invites/{id}`,
    `DELETE /v1/devices/{id}`. Coordinator CLI: `invites [list|revoke]`,
    `devices [list|remove]`, `address [show|set|clear]`.
  - The DB migrates v3 → v4 on start; `coordinator.toml` gains
    `public_address` (defaults_version 2). Codes carry `public_address`,
    else the DuckDNS name and the API port.
  - App: `ArcadiaNexus.exe join --code <code> [--name N]`; on the PC that
    runs the coordinator add `--coordinator 127.0.0.1:8443`.
  - A CLI `devices remove` closes the device's relay connection only within
    about 30 s (the API closes it at once); its secret stops at once.
  - **Untested:** a real join with a code from outside, and codes pasted
    through chat apps. The window does not use the invite API yet (P2-04).
- Phase 2 mockups (P2-00) are on the canvas artifact "Maquetas de Arcadia
  Nexus" (row "Fase 2"); Greg approved them on 2026-12-07.
- P2-05 may embed the official unmodified `wintun.dll` (Greg, 2026-12-07,
  exception in CLAUDE.md); the DLL is never committed.
- **P2-04 merged** (PR #21, 2026-12-07): the Invites screen (owner devices
  only): pending invites with time left and Revoke, invited people with
  Remove, new invite for a friend (ports per owner device, Minecraft
  preset) or an own device, code card with Copy. The window, running as the
  user that joined, reads `device.toml`/`config.toml` read-only and calls
  the coordinator on a background thread (no IPC). Lists refresh every
  30 s while open. **Untested:** ONBOARDING 6.6 with the real service.
- **P2-05 merged** (PR #22, 2026-12-07): a downloaded `ArcadiaNexus.exe`
  started on a PC with no joined device opens the "Join a network" window;
  one admin prompt joins first, then installs to
  `%ProgramFiles%\Arcadia Nexus` (exe + embedded `wintun.dll`), installs
  and starts the service and adds a Start menu shortcut. Uninstall is in
  Settings (installed copy only; device data kept unless ticked).
  - The code reaches the elevated step through a `%TEMP%` file restricted
    to the user, Administrators and SYSTEM, deleted once read.
  - `wintun.dll` is embedded only when `NEXUS_WINTUN_DLL` points at the
    official DLL (`build-windows.ps1` requires a Valid WireGuard LLC
    signature). Without it the exe has no DLL and the installer says so.
    `Build-Nexus.cmd` runs the build script of its own checkout first, so
    the check applies from builds of `main` onwards.
  - Every build is version 0.1.0: bump the version per release, or the
    "update installed exe" offer never shows.
  - A joined PC with no service (like Greg's laptop) now shows "Install
    Arcadia Nexus" when the exe starts without arguments.
  - **Untested:** ONBOARDING 6.7 (UAC, SmartScreen, real wintun, service,
    shortcut, uninstall, visuals).
- **P2-06 merged** (PR #24, 2026-12-09): the Minecraft screens.
  - Owner screen (owner devices only): status of the server found on
    127.0.0.1:25565 or another owner device, players, the address for
    guests with Copy, who has access with "Remove access" (removes the whole
    guest device), "Invite to play" (opens Invites with 25565 ticked).
  - Guest view: a guest device sees only this view: one card per reachable
    port, "Copy address", how to join, the reach note, Settings, and "Leave
    the network" (installed copy: uninstall with the identity deleted; the
    device stays on the coordinator until the owner removes it).
  - Pings every 10 s only while a Minecraft view is visible.
  - **Untested:** ONBOARDING 6.8: nobody has looked at the window yet
    (three themes, two languages), a real server, a real guest over the
    tunnel.
- **All phase 2 code is merged.** Phase 2 closes when Greg's manual tests
  pass (ONBOARDING 6.6, 6.7, 6.8, plus the guest filter check) and a friend
  on another network plays on `100.64.0.1:25565` while
  `Test-NetConnection 100.64.0.1 -Port 3389` fails from the friend's PC.
  Phase 1's manual tests 6.1–6.5 are still open too.
- **Phase 3 is under way** (TASKS.md, planned 2026-12-09): shared folders
  and the explorer, file service on TCP 41642 on the virtual IP, owner
  devices only. Greg approved the mockups (P3-00) on 2026-12-09.
- **P3-05 merged** (PR #29, 2026-12-20): the phase 2 follow-ups.
  - `PUT /v1/devices/{id}/access` (owners only) replaces a guest's ports
    per owner device; CLI `devices access ID --device D --ports ...`;
    client `CoordClient::set_guest_access`. Devices apply it at their next
    sync (about 15 s), the relay within 30 s. A guest cannot be left with
    no ports: remove the device instead.
  - `peers.json` keeps each peer's role and reach, so a restarted device
    filters cached guests before its first sync. The first restart after
    updating still starts closed (the old file has no roles). A device that
    was off when a guest's ports changed uses the old rules until it syncs.
  - Workspace version 0.2.0; bump it for every build handed to friends
    (ONBOARDING, "Release versions").
  - **Untested:** ONBOARDING 6.9 (real adapter, service, two machines).
- **P3-01 merged** (PR #31, 2026-12-20): `nexus_core::files` and the
  `nexus-files` server, TCP 41642 on the virtual IP, owner devices only.
  Protocol table in ONBOARDING.
  - Deleted items go to an app trash per share in the agent data folder,
    kept 30 days. The agent data folder and the trash are never served.
  - Nothing starts the server until P3-03. Not tested: the real tunnel,
    running as SYSTEM, multi-GB files, OneDrive folders.
- **P3-06 merged** (PR #32, 2026-12-21): one guest port at a time can be
  taken away (Minecraft and Invites screens) or given (Invites). The last
  port is never removed alone: the window offers to remove the device.
  `status.json` carries each peer's reach.
  - Known: `PUT .../access` replaces the whole access without a version
    check, so two owner devices changing the same guest at almost the same
    moment can lose one change.
  - Small open points: with the coordinator down, Invites shows the network
    notice twice; the guest view calls every port a Minecraft server.
  - **Untested:** ONBOARDING 6.6 and 6.8 with a real guest.
- **P3-03 merged** (PR #34, 2026-12-21): the file server runs inside the
  agent (owner devices only) and the window has "Files" > "This device
  shares".
  - The service serves files as SYSTEM, so only an administrator may write
    `shares.toml`: the agent data folder is locked down, the service
    refuses a file anybody else could have written, and each change goes
    through an elevated helper (`ArcadiaNexus.exe shares ...`, one Windows
    prompt).
  - Windows blocks incoming TCP and never asks for a service, so
    `service install` adds a firewall rule (TCP 41642, virtual range only).
    **A service installed before this needs `service uninstall`,
    `service install` and `service start` once.**
  - With the data folder locked, `join` needs an administrator terminal.
  - Known: a shared folder swapped for a junction is noticed within about
    2 s (system folders stay blocked meanwhile). Possible follow-up in
    `nexus-files`: refuse a share whose real path changed.
  - **Untested:** ONBOARDING 6.10 (permission prompt, real ProgramData and
    firewall, folder picker, the port over the tunnel).
- **P3-02 merged** (PR #35, 2026-12-22): `FileClient` and the transfer
  queue `TransferManager` in `nexus-files` (ONBOARDING has the API).
  - A replaced file does not go to the trash, so the app must ask first.
  - The queue is lost when the app closes: uploads go on from the server's
    partial when added again, downloads start over. Possible follow-up:
    keep the queue on disk.
  - **Untested:** a real tunnel or relay, files of several GB, a full disk.
- **P3-04 merged** (PR #37, 2026-12-22): the explorer, "Files" > "Browse":
  folders of the owner's other devices, transfers, trash. The queue lives
  with the app process (also in the tray); quitting with transfers asks.
  - **Untested:** ONBOARDING 6.11 (real window, Windows' pickers and drag,
    tunnel and relay, large files).
- **All phase 3 code is merged.** Phase 3 closes when 6.10 and 6.11 pass
  and a guest cannot reach TCP 41642.
- **No phase was tried on two real machines yet**: manual tests 6.1 to
  6.11 are all open. Phase 4 builds on the same tunnel and service, so try
  them before its wave 2.
- **Phase 4, wave 1 is running** (Greg, 2026-12-22): P4-01 (branch
  `claude/P4-01-screen-probe`) and P4-02 (`claude/P4-02-screen-protocol`)
  with workers. Greg approved the P4-00 mockups ("Fase 4" row of the
  mockup canvas: PantallaRemota, Sesion, AvisoControl). Waves 2 and 3 are
  not approved yet.
- Tests: never wait for a UDP datagram with a short `set_read_timeout` on
  Windows; one that arrives as the receive times out is lost (measured: 11
  of 12,000 with 20 ms). Use `recv_within` in `nexus-net/tests/common`.
- Not planned yet: an owner person name for the guest header (P2-06).

## 2. Decisions (grill, 2026-12-04)

| Topic | Decision |
|-------|----------|
| Repo | `JulienMSorel/arcadia-nexus`, public, `MIT OR Apache-2.0`, unrelated to Arcadia Tools |
| Coordination | One coordinator thread launches up to 3 worker threads, one branch each |
| Where work runs | Everything on Greg's computer, PC or laptop (`D:\Development\Arcadia Nexus`): coordinator session and workers there, local builds; cloud only as fallback |
| Network server | Coordinator + relay on Greg's PC, two forwarded ports, DuckDNS, outside port check; movable to a VPS later |
| Minecraft | Friends install the app and accept an invite; they see only port 25565. No public address without the app |
| Guest ports | Per owner device: a guest with 25565 on the PC does not see or reach the laptop (decided 2026-12-04) |
| Relay | Inside the coordinator on TLS 8443 (no third forwarded port); direct first, relay after 12 s (coordinator, 2026-12-04) |
| Outside port check | TCP 8443 through a public service (ifconfig.co, configurable, can be turned off); UDP 41641 from evidence of Greg's own outside devices, since no public service can verify WireGuard's UDP port (Greg, 2026-12-06) |
| Invite delivery | One text code to paste (`nexus1:…`) carrying the coordinator address, the certificate fingerprint and the token; no link (Greg, 2026-12-07) |
| Invite expiry | An unused invite expires after 24 h, and it works once (Greg, 2026-12-07) |
| Friend install | One `ArcadiaNexus.exe` that installs itself on first run with a single administrator prompt (service and `wintun.dll` included); unsigned, so SmartScreen warns (Greg, 2026-12-07) |
| Guest app | A simple view: Greg's Minecraft server status and `100.64.0.1:25565` to copy, nothing else (Greg, 2026-12-07) |
| wintun.dll | Embedded unmodified in `ArcadiaNexus.exe` at build time, extracted on install; never committed; licence exception in CLAUDE.md (Greg, 2026-12-07) |
| Phase 2 mockups | Invites, Minecraft (owner), Unirme, guest view: approved as published (Greg, 2026-12-07) |
| Platforms | Windows first; Android in phase 5 |
| Files | Explorer inside the app |
| Who sees shared folders | Only Greg's own (owner) devices; guests see none and cannot reach the file service (Greg, 2026-12-09) |
| Explorer actions | Full file manager: browse, download and upload with resume, new folder; in read-write shares also rename, move and delete (deleted items recoverable on the sharing device). Shares are read-only by default (Greg, 2026-12-09) |
| Phase 2 follow-ups | Done in phase 3, in parallel (P3-05, P3-06) (Greg, 2026-12-09) |
| File service | TCP 41642 on the virtual IP only, inside the tunnel; caller identified by source virtual IP, owners only; shares stored on the sharing device, never on the coordinator (coordinator, 2026-12-09) |
| Phase 3 mockups | Archivos (Explorar; Este equipo comparte) and Borrar y papelera: approved as published; deleted items go to a per-share trash on the sharing device, restorable for 30 days (Greg, 2026-12-09) |
| Remote screen | Own implementation (works on Windows Home), phase 4 |
| Remote screen: permission | Off by default; turned on once per device with administrator rights, then no one has to accept. The controlled device shows a visible notice with "Disconnect" (Greg, 2026-12-22) |
| Remote screen: who | Only Greg's own devices; guests never (Greg, 2026-12-22) |
| Remote screen: lock screen | Test first (P4-01) whether Windows lets the service show it and type there, then decide (Greg, 2026-12-22) |
| Remote screen: extras | Monitor choice, text clipboard and sound are in phase 4 (Greg, 2026-12-22) |
| App look | Three themes the user picks in Settings: **Oro arcano** (default; dark violet `#17131f`, gold `#e2b33c`, Cinzel titles, Inter text), **Grafito** (graphite `#121518`, steel blue `#5aa9e6`, Space Grotesk), **Claro** (white, vermilion `#e23d12`, Sofia Sans Condensed, Instrument Sans). Mockups: https://claude.ai/artifact/FPZ5ubjUyBPgnwHU8yr4Fv |

## 3. How Greg works

- Spanish (Latin American) with Greg; code, commits, PRs and docs in English.
- "Grill me": multiple choice, a recommended option, one decision each;
  mockups before anything visual.
- The coordinator merges PRs once reviewed and green on Greg's computer
  (Greg, 2026-12-04; conditions in CLAUDE.md "Git"). Manual tests stay
  Greg's. Nobody force-pushes or deletes branches without Greg.

## 4. Keeping this page current

Whoever finishes work updates section 1 (and 2 when a decision changes),
and the task rows in TASKS.md.
