# Task board

Kept by the coordinator thread (skill `coordinate`). One row per task,
one branch per task (`claude/<id>-<short-name>`). Status: `todo`,
`running`, `review`, `pr`, `done`, `blocked`.

## Phase 0: coordinator and repo

| Id | Goal | May change | Done when | Status |
|----|------|------------|-----------|--------|
| P0-01 | Rules, skills, docs, PC build scripts, workspace skeleton | everything | Greg's PC passes `Check-Setup.ps1` and `Build-Nexus.cmd -Ref claude/phase-0-coordinator` (passed on the laptop 2026-12-04) | done ([#1](https://github.com/JulienMSorel/arcadia-nexus/pull/1)) |

## Phase 1: private network between Greg's devices

Wave 1 can run in parallel (no shared crates). Wave 2 waits for it.

| Id | Wave | Goal | May change | Done when | Depends | Status |
|----|------|------|------------|-----------|---------|--------|
| P1-01 | 1 | Identity and config: device key pair type, device record, config file with `defaults_version` upgrade, permission model (owner device, guest with port list) | `nexus-core` | unit tests for config upgrade and permission checks | - | done ([#2](https://github.com/JulienMSorel/arcadia-nexus/pull/2)) |
| P1-02 | 1 | Coordinator API: register with invite token, list peers a device may see, update endpoint, report public address; SQLite store; TLS with self-signed cert and printed fingerprint | `nexus-coord` | integration tests run the server on localhost and register two devices | - | done ([#3](https://github.com/JulienMSorel/arcadia-nexus/pull/3)) |
| P1-03 | 1 | Tunnel: wintun adapter + boringtun between two devices from a static config file (no coordinator yet) | `nexus-net` | PC and laptop ping each other's 100.64.0.x on the same LAN with a test config | - | review ([#4](https://github.com/JulienMSorel/arcadia-nexus/pull/4) merged; waiting for Greg's LAN ping test) |
| P1-04 | 2 | Agent loop: register, fetch peers, keep tunnels in sync, direct first | `nexus-net`, `nexus-app` (headless) | laptop on phone hotspot reaches the PC by virtual IP | P1-01..03 | review ([#8](https://github.com/JulienMSorel/arcadia-nexus/pull/8) merged; waiting for Greg's hotspot test, ONBOARDING 6.2) |
| P1-05 | 2 | Relay: forward between two devices that cannot connect directly | `nexus-coord`, `nexus-net` (relay client) | laptop and a second device both off-LAN reach each other through the PC | P1-04 | review ([#10](https://github.com/JulienMSorel/arcadia-nexus/pull/10) merged; waiting for Greg's two-network relay test, ONBOARDING 6.3) |
| P1-06 | 2 | DuckDNS updater and outside port check | `nexus-coord` | status shows name, public IP and both ports open/closed | P1-02, P1-08 (same crate) | review ([#13](https://github.com/JulienMSorel/arcadia-nexus/pull/13) merged; waiting for Greg's DuckDNS and port test, ONBOARDING 6.5) |
| P1-07 | 3 | App shell: devices list, status, tray icon, Windows service install; three themes (Oro arcano default, Grafito, Claro) chosen in Settings and remembered | `nexus-app`, `i18n` | matches the three mockups; theme switch applies live; en + es | P1-04 | review ([#11](https://github.com/JulienMSorel/arcadia-nexus/pull/11) merged; waiting for Greg's window, tray and service test, ONBOARDING 6.4) |
| P1-08 | 2 | Coordinator on nexus-core types: use `nexus-core` identity, device, role and permissions instead of the local copies; guest invites name the owner device and its ports (`invite --role guest --device <id> --ports 25565`); store and peers list follow | `nexus-coord` | integration tests: a guest with ports on the PC sees and gets only the PC | P1-01, P1-02 | done ([#6](https://github.com/JulienMSorel/arcadia-nexus/pull/6)) |

## Phase 2: invites; friends join the PC's Minecraft server

Goal: a friend on another network installs the app from one `.exe`,
pastes an invite code, and plays on Greg's Minecraft server at
`100.64.0.1:25565`. Every other port on Greg's devices stays unreachable
for that friend. Decisions: HANDOFF section 2 (2026-12-07).

Wave 1 can run in parallel (no shared crates). The mockups (P2-00) are
made by the coordinator while wave 1 runs; wave 2 waits for Greg to pick
them. P2-04 and P2-05 both change `nexus-app`: they work in separate
modules and the coordinator merges them one after the other.

| Id | Wave | Goal | May change | Done when | Depends | Status |
|----|------|------|------------|-----------|---------|--------|
| P2-00 | 1 | Mockups (coordinator, Oro arcano): Invites screen for owners, the "Unirme" join window, the guest's simple Minecraft view, the owner's Minecraft screen | artifact only | Greg picks them | - | done (approved by Greg 2026-12-07) |
| P2-01 | 1 | **Guest port filter on every device** (security, first): the engine drops any packet decrypted from a guest peer unless it is TCP/UDP to a port that guest may reach on this device, or a reply to a flow this device opened; the guest's own device also drops traffic to anything else (defence in depth). Rules come from the peers list (`role.access`, `reach`) | `nexus-net` | unit tests for the filter; e2e: a guest reaches the PC on 25565 and not on 445 or 3389, and never reaches the laptop | - | review (#19, merged; manual guest test pending) |
| P2-02 | 1 | Invite codes and management: one text code (`nexus1:` + base64url of coordinator address, certificate fingerprint and one-time token, with a checksum) in `nexus_core::invite`; invites expire after 24 h; owner-only API to create, list and revoke invites and to remove a device; CLI `invite` prints the code, plus `invites list/revoke` and `devices remove` | `nexus-core` (`invite.rs`, `proto.rs`), `nexus-coord` | codec tests (round trip, typos caught by the checksum); integration tests: an expired, revoked or reused code is refused, a removed guest disappears from every peers list | - | review (#17, merged; manual join with a code pending) |
| P2-03 | 1 | Minecraft status in `nexus-ports`: Server List Ping (online, players, max, version, MOTD) against an address and port, with a timeout | `nexus-ports` | parser tests on captured answers; a test against a fake server on localhost | - | review (#16, merged; a real server pending) |
| P2-04 | 2 | Invites screen (owner): create a guest invite (choose owner devices and ports, Minecraft preset 25565), show the code with Copy and a 24 h countdown, list pending invites and guests, revoke an invite or remove a guest | `nexus-app`, `i18n` | matches the picked mockup; en + es; uses the P2-02 API | P2-00, P2-02 | review (#21, merged; ONBOARDING 6.6 pending) |
| P2-05 | 2 | Single `.exe` for friends: first run opens the "Unirme" window, the code is pasted and checked, then one administrator prompt installs the app, `wintun.dll` (embedded) and the service, and joins; uninstall from Settings | `nexus-app`, `i18n` | a clean Windows user with only the `.exe` joins with a code; matches the picked mockup | P2-00, P2-02 | review (#22, merged; ONBOARDING 6.7 pending) |
| P2-06 | 3 | Minecraft screens: the guest's simple view (server online, players, version, `100.64.0.1:25565` with Copy) and the owner's Minecraft screen (status, who has access) | `nexus-app`, `i18n` | matches the picked mockups; status refreshes; a guest sees only this view | P2-01, P2-03, P2-04, P2-05 | review (#24, merged; ONBOARDING 6.8 pending) |

Phase 2 is done when a friend on another network joins with a code and
plays on Greg's server, and `Test-NetConnection 100.64.0.1 -Port 3389`
from the friend's PC fails.

## Phase 3: shared folders and the explorer

Goal: from any of Greg's own devices, open a folder another of his devices
shares, in the app's own explorer: browse, download and upload with
resume, create folders, and in read-write shares rename, move and delete
(deleted items stay recoverable on the sharing device). Shares are
read-only unless Greg marks them read-write (CLAUDE.md rule 3). Guests see
no shares and cannot reach the file service. Decisions: HANDOFF section 2
(2026-12-09).

Design (coordinator): the file service listens on **TCP 41642 on the
virtual IP only**, inside the WireGuard tunnel, and serves only callers
whose source virtual IP belongs to an **owner** device in the current
peers list (the tunnel binds source IP to the peer's key). Shares and
their settings live on the sharing device (`shares.toml` in the agent data
folder, `defaults_version`, ACL like `device.toml`); the coordinator
never sees folder names or files (rule 2). The guest port filter already
drops 41642 from guests.

Wave 1 can run in parallel: P3-01 adds `nexus_core::files` (its own file)
and fills `nexus-files`; P3-05 changes `nexus_core::proto`, `nexus-coord`,
`nexus-net` and the root `Cargo.toml` (the only task of the wave that may
touch it). Wave 2 tasks P3-03 and P3-06 both change `nexus-app` in
separate modules and are merged one after the other, as is P3-04 in
wave 3.

| Id | Wave | Goal | May change | Done when | Depends | Status |
|----|------|------|------------|-----------|---------|--------|
| P3-00 | 1 | Mockups (coordinator, Oro arcano): "Carpetas" screen (folders this device shares: add, read-only / read-write, remove) and the explorer (device → share → path, list, transfers with progress and resume, new folder, rename, move, delete with confirmation, restore deleted) | artifact only | Greg picks them | - | done (approved by Greg 2026-12-09) |
| P3-01 | 1 | File protocol and server: `nexus_core::files` (wire types, share config with `defaults_version`, path validation: no `..`, no absolute paths, no drive or UNC, no alternate data streams, no reserved device names, no escape through links or junctions) and the `nexus-files` server on TCP 41642 bound to the virtual IP: owner callers only (source virtual IP checked against the peers list), list, stat, download with ranges, upload with resume offset, new folder, rename, move, delete to a recoverable place on the sharing device (Windows Recycle Bin if reachable from the service, else an app trash with restore), read-only enforced on every write; size and rate limits | `nexus-core` (`files.rs`, one line in `lib.rs`), `nexus-files` | path-validation unit tests (traversal, links, ADS, reserved names); integration tests on localhost: owner allowed, guest and unknown refused, read-only refuses every write, ranged download and resumed upload give identical SHA-256, delete then restore | - | done (#31, merged; tried by hand with P3-03) |
| P3-05 | 1 | Phase 2 follow-ups: owner API and CLI to change a guest's ports per device (`PUT /v1/devices/{id}/access`, takes effect on the next sync); `peers.json` keeps role and reach so cached peers get filter rules before the first sync (old files upgrade); `rust-version = 1.89`; workspace version 0.2.0 and a "bump the version per release" note in ONBOARDING | `nexus-core` (`proto.rs`), `nexus-coord`, `nexus-net`, root `Cargo.toml`, `Cargo.lock`, docs | API tests: owner changes ports, guest gets 403, empty access refused; agent test: restart with cached peers applies the guest rules before any sync; build green on 1.89 | - | review (#29, merged; ONBOARDING 6.9 pending) |
| P3-02 | 2 | File client and transfer manager in `nexus-files`: browse, download and upload queue with resume after a dropped tunnel, SHA-256 check at the end, cancel, progress events; transfer state machine without I/O | `nexus-files` | state-machine unit tests; integration test: a transfer cut halfway resumes and matches the source hash | P3-01 | done (#35, merged; tried by hand with P3-04) |
| P3-03 | 2 | Run the file server inside the agent service and the "Carpetas" screen: add a folder (Windows folder picker), read-only or read-write, remove; who can use it (all owner devices); status of the service | `nexus-app`, `i18n` | matches the picked mockup; en + es; shares survive a restart; the server stops serving a removed share at once | P3-00, P3-01 | review (#34, merged; ONBOARDING 6.10 pending) |
| P3-06 | 2 | Per-port guest access in the window: "Quitar acceso" in the Minecraft and Invites screens takes away one port (P3-05 API) instead of removing the device; `status.json` carries each peer's reach | `nexus-app`, `i18n` | en + es; view-model tests; removing the last port offers to remove the device | P3-05 | review (#32, merged; ONBOARDING 6.6, 6.8 pending) |
| P3-04 | 3 | Explorer screen: owner devices and their shares, breadcrumbs, list with size and date, download and upload (drag and drop from Windows), new folder, rename, move, delete with confirmation and restore, transfer list with progress, pause, resume and cancel | `nexus-app`, `i18n` | matches the picked mockup; en + es; works over the relay as well as direct | P3-00, P3-02, P3-03 | review (#37, merged; ONBOARDING 6.11 pending) |

Phase 3 is done when, from the laptop on a phone hotspot, Greg opens a
folder the PC shares, downloads a file of several GB that resumes after
the network is cut, uploads, renames, moves and deletes in a read-write
share and restores the deleted file; a read-only share refuses every
write; and from a guest device `Test-NetConnection 100.64.0.1 -Port 41642`
fails.

## Phase 4: own remote screen (started 2026-12-22)

See and control one of Greg's own Windows devices from another, also on
Windows Home. Decisions: HANDOFF section 2 (2026-12-22).

Design (coordinator): the host listens on **TCP 41643 on the virtual IP
only**, for owner devices only, and only when remote screen was turned on
at that device (off by default; turning it on asks for administrator
rights, like the shares). The service runs in session 0 and cannot see the
desktop, so it starts a helper as SYSTEM in the session on the screen; the
helper captures (DXGI Desktop Duplication, which gives the secure desktop
only to SYSTEM) and injects input. Video is H.264 through Windows' own
Media Foundation, hardware encoder first, so no codec ships with the app.
Picture and input travel inside the WireGuard tunnel, never through the
coordinator in the clear (rule 2).

Open risk: since the January 2026 updates Windows' credential dialogs take
input only from trusted local sources (Microsoft KB5080542). The article
names elevated and UIAccess apps as trusted, not SYSTEM services, so
typing the password on the lock screen may not work. P4-01 finds out
before anything is built on it.

| Id | Wave | Goal | May change | Done when | Depends | Status |
|----|------|------|------------|-----------|---------|--------|
| P4-00 | 1 | Mockups (coordinator, Oro arcano): choosing a device, the session window (monitor, quality, sound, clipboard, disconnect), the switch "Allow remote screen", the notice on the controlled device | artifact only | Greg approves them | - | done (approved 2026-12-22) |
| P4-01 | 1 | Feasibility test: a small example that, started as SYSTEM in the user's session, captures and types on the normal desktop, a UAC prompt and the lock screen, and measures capture and encoding | `nexus-screen` (examples), docs | Greg runs it once on the PC and the laptop; the result table is in ONBOARDING; Greg decides whether the lock screen is in the phase | - | running |
| P4-02 | 1 | Protocol and rules without I/O: messages, versions, limits, input events, who may connect, one session at a time, quality that adapts to the connection | `nexus-core` (`screen.rs`, one line in `lib.rs`) | unit tests: guest, unknown and switched-off device refused, hostile messages, quality steps | - | running |
| P4-03 | 2 | Video: capture of a chosen monitor, H.264 encode and decode, only what changed, newest picture first when the connection is slow | `nexus-screen` | tests encode and decode made-up pictures; measured delay and CPU in the report | P4-01, P4-02 | proposed |
| P4-04 | 2 | The controlled device: the service starts and watches the helper, mouse and keyboard, text clipboard, the switch with its elevated helper, the firewall rule, the visible notice with "Disconnect" | `nexus-app` (host modules), `i18n` | off by default; the notice cannot be hidden by the caller; keys are released when the connection ends; en + es | P4-00, P4-01, P4-02 | proposed |
| P4-05 | 3 | The session window on the controlling device: picture, scaling, monitor choice, keyboard capture with a way out, clipboard switch, quality, reconnect | `nexus-app` (viewer modules), `i18n` | matches the approved mockup; en + es; works direct and over the relay | P4-03, P4-04 | proposed |
| P4-06 | 3 | Sound of the controlled device: capture, compression, playback, mute | `nexus-screen` | tests with made-up sound; stays in step with the picture; off without a sound device | P4-03 | proposed |

Phase 4 is done when, from the laptop on a phone hotspot, Greg turns to the
PC at home with nobody there, sees the chosen monitor, works with mouse and
keyboard, copies text both ways and hears its sound; the PC shows the
notice; a device with the switch off refuses; and from a guest device
`Test-NetConnection 100.64.0.1 -Port 41643` fails.

Not in this phase: guests, waking a sleeping PC, several viewers at once,
file transfer inside the session (the explorer does it), Android (phase 5).
