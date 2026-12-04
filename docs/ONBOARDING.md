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
