# Onboarding

What Arcadia Nexus is, how it is built and where each piece lives. Read
[CLAUDE.md](../CLAUDE.md) for the rules and [HANDOFF.md](HANDOFF.md) for
the current state.

## 1. What it does

Arcadia Nexus joins your devices in one private network from any network
(Hamachi-like) and adds services on top (AirDroid-like):

| Phase | What works at the end of it |
|-------|-----------------------------|
| 0 | Repo, rules, coordinator and worker skills, PC build scripts |
| 1 | PC and laptop reach each other by virtual IP from different networks; relay when a direct path fails |
| 2 | Invites; friends who install the app join the PC's Minecraft server and see only port 25565 |
| 3 | Shared folders: browse, download, upload, resume, inside the app |
| 4 | Own remote screen between Windows devices (works on Windows Home) |
| 5 | Android app: network, files, remote screen |

## 2. Architecture

```
            Greg's PC (ports forwarded, example.duckdns.org)
  +------------------------------------------------------------+
  | ArcadiaNexusCoord.exe: coordinator API (TCP) + relay (UDP)  |
  | ArcadiaNexus.exe: agent (service) + window + tray           |
  | Minecraft :25565, shared folders                            |
  +------------------------------------------------------------+
        ^ WireGuard tunnels (UDP), registration over TLS
        |
  Laptop / phone / invited friend, each running ArcadiaNexus.exe,
  each with a virtual IP in 100.64.0.0/16
```

- **Coordinator** (`nexus-coord`): stores devices (public key, virtual IP,
  name, owner or guest, last endpoint) and permissions; hands each device
  the list of peers it may see; answers "what is my public address"
  (STUN-like); never sees user data.
- **Relay** (`nexus-coord`, same binary): forwards already-encrypted
  WireGuard packets between two devices that cannot reach each other.
- **Agent** (`nexus-net` inside `nexus-app`): creates the wintun adapter,
  runs WireGuard (boringtun), keeps peers in sync with the coordinator,
  tries direct paths first, falls back to the relay.
- **Services** (`nexus-files`, `nexus-ports`, `nexus-screen`) listen only on
  the virtual IP and check permissions from the coordinator's list.

## 3. Ports and names (defaults, all configurable)

| Port | Protocol | What |
|------|----------|------|
| 41641 | UDP | WireGuard on every device; relay on the PC |
| 8443 | TCP | Coordinator API (TLS) on the PC |

Only the PC forwards these two ports on the router. The coordinator keeps
a DuckDNS name pointed at the PC's public IP and checks from outside that
both ports answer. Never commit the real name or token.

## 4. Invites and trust

An invite code carries: the coordinator address, the fingerprint of its
TLS certificate (self-signed, pinned, so no domain certificate is needed),
a one-time token, the role (owner device or guest) and, for guests, the
ports they may reach. The new device creates its key pair locally; the
private key never leaves it.

## 5. Crates

| Crate | Kind | Holds |
|-------|------|-------|
| `nexus-core` | lib | `identity` (X25519 key pair, WireGuard base64, private key redacted in `Debug`), `device` (id, name, public key, virtual IP, role owner, or guest with ports per owner device), `config` (TOML text with `defaults_version`; `parse`/`upgrade` fill new keys from defaults, keep unknown keys, reset wrong types), `permissions` (`may_see`, `may_reach`, `visible_peers`), virtual IPs (`vip`), protocol types (later); no I/O |
| `nexus-net` | lib | boringtun tunnels, wintun adapter, endpoint discovery, hole punching, relay client |
| `nexus-coord` | bin `ArcadiaNexusCoord.exe` | coordinator API, SQLite store, relay, DuckDNS updater, outside port check |
| `nexus-files` | lib | shared folder list, browse/download/upload with resume |
| `nexus-ports` | lib | per-guest port sharing, Minecraft server status |
| `nexus-screen` | lib | screen capture, video, input (phase 4) |
| `nexus-app` | bin `ArcadiaNexus.exe` | egui window, tray icon, Windows service, i18n |

Texts: `i18n/en.json` and `i18n/es.json` (same keys in both).

### `nexus-coord` (coordinator API, P1-02)

Library + binary (`nexus-coord.exe`, deployed as `ArcadiaNexusCoord.exe`).
Pure modules with unit tests: `api` (wire types, roles, who sees whom,
request validation), `token` (invite tokens, device secrets, SHA-256
hashes, fingerprints), `cli` (command line), `i18n` (console texts from
`i18n/*.json`, keys `coord.*`, embedded at build time). I/O: `store`
(SQLite via rusqlite, bundled), `tls` (self-signed certificate via
rcgen, rustls with *ring*, pinned client config), `server` (axum +
axum-server). The wire types live here until they move to `nexus-core`.

```
ArcadiaNexusCoord.exe serve [--port 8443 | --listen 0.0.0.0:8443] [--data-dir DIR] [--lang en|es]
ArcadiaNexusCoord.exe invite --role owner
ArcadiaNexusCoord.exe invite --role guest --ports 25565
ArcadiaNexusCoord.exe fingerprint
```

- **Data folder**: `--data-dir`, else `%ProgramData%\Arcadia Nexus\Coordinator`,
  else `coordinator-data` next to the exe. Holds `coordinator.db`,
  `coordinator.crt` and `coordinator.key`; never inside the repo, never
  committed. The certificate is created on first run and its SHA-256
  fingerprint printed; clients pin it. Losing a lone file is an error,
  not a new certificate (that would break every pinned client).
- **Language**: `--lang`, else `ARCADIA_NEXUS_LANG`, else the system locale.
- **Database**: tables `devices`, `invites` (one-time, `used` flag),
  `endpoints`; schema version in SQLite `user_version`, upgraded by the
  `MIGRATIONS` list in `store.rs` (add entries, never edit old ones).
  Invite tokens and device secrets are stored only as SHA-256 hashes.
- **API** (JSON, HTTP/1.1 over TLS; errors are `{"error": "<code>"}`):

| Method | Path | Auth | Body | Answer |
|--------|------|------|------|--------|
| GET | `/v1/info` | none | - | `{service, version, api}` |
| POST | `/v1/register` | invite | `{invite, public_key, name}` | `{device_id, virtual_ip, role, ports, secret}` |
| GET | `/v1/peers` | bearer | - | `{me, peers: [{device_id, name, public_key, virtual_ip, role, ports, endpoint, endpoint_updated}]}` |
| PUT | `/v1/endpoint` | bearer | `{endpoint: "ip:port"}` | 204 |
| GET | `/v1/whoami` | bearer | - | `{device_id, address}` (TCP source as seen) |

  Bearer = `Authorization: Bearer <secret>` from register. Owner devices
  see every other device; guests see only owner devices. `ports` on a
  guest lists the ports it may reach. Error codes: `bad_json`,
  `invalid_invite`, `invalid_public_key`, `invalid_name`,
  `invalid_endpoint` (400), `unauthorized` (401), `invite_unknown`,
  `invite_used` (403), `not_found` (404), `public_key_taken` (409),
  `address_space_full` (503), `internal` (500).
- **Tests**: `cargo test -p nexus-coord`; `tests/api.rs` runs the real
  HTTPS server on `127.0.0.1:0` with a temporary data folder and a
  fingerprint-pinning client.

Themes (`nexus-app`): Oro arcano (default), Grafito, Claro, picked in
Settings and stored in the app config. Colours and fonts are in
HANDOFF section 2; all three must keep text contrast at 4.5:1.

## 6. Build and test

Everything is built and tested on Greg's PC (see CLAUDE.md):

```
scripts\Check-Setup.ps1                     # once: is this PC ready?
scripts\build-windows.ps1 -Root . -NoDeploy # fmt, clippy, test, release build
Build-Nexus.cmd -Ref <branch>               # same + deploy to D:\Development\Arcadia Nexus
```

Needed on the PC: Git, GitHub CLI (logged in), Rust stable MSVC with
rustfmt and clippy, Visual Studio 2022 Build Tools (C++ workload + Windows
SDK), about 15 GB free. `Check-Setup.ps1 -Install` installs them.
Running the network (not building) needs admin once, to install the
service and the virtual adapter.

## 7. Libraries planned (all MIT/Apache/BSD compatible)

boringtun (WireGuard), wintun (adapter; its DLL is redistributable),
tokio, axum, rusqlite (bundled SQLite), rustls, serde, egui/eframe,
tray-icon, windows (Win32 APIs). Check each new dependency's licence.
