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
