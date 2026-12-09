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
