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
| `nexus-core` | lib | identity, config with `defaults_version` upgrades, permissions, virtual IPs (`vip`), protocol types; no I/O |
| `nexus-net` | lib | boringtun tunnels, wintun adapter, endpoint discovery, hole punching, relay client (now: static test-config tunnel, section 6.1) |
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

### 6.1 `nexus-net`: try the tunnel (P1-03, no coordinator yet)

Two devices on the same LAN get a WireGuard tunnel from a static TOML
config and ping each other's `100.64.0.x`.

How it is built:

| Module | Pure? | Holds |
|--------|-------|-------|
| `keys` | yes | base64 keys, key generation, private key that never prints |
| `test_config` | yes | parse + validate the test config (local to `nexus-net`; unified with the `nexus-core` config in wave 2) |
| `routing` | yes | peer for a destination IP, peer for a UDP datagram (receiver index or handshake key), "may this decrypted packet reach the adapter" |
| `engine` | yes (no I/O) | one boringtun `Tunn` per peer: adapter packet -> datagrams, datagram -> adapter packets, timer ticks, events, status |
| `adapter` | yes | adapter name/GUID, `netsh` commands, where `wintun.dll` must be, setup error messages |
| `windows_tunnel` | Windows I/O | loads `wintun.dll`, creates the `ArcadiaNexus` adapter, sets the IP (`netsh`), UDP socket on port 41641, three loops |

Unit tests (`cargo test -p nexus-net`) cover the config, routing, a full
handshake and a ping-sized packet both ways between two in-memory `Tunn`s
and between two in-memory engines, spoofed sources, strangers' handshakes
and endpoint changes. The adapter part needs admin and is tested by hand.

**wintun.dll** is not in the repo and is never committed. Get it from the
official site <https://www.wintun.net/> (the "Download Wintun" zip, e.g.
`wintun-0.14.1.zip`), take `wintun\bin\amd64\wintun.dll` out of it and put
it **next to the exe** that runs the tunnel. If it is missing, the tunnel
stops with a message that names the exact path it looked in.

**Config** (examples with placeholder keys:
`crates/nexus-net/examples/configs/pc.toml` and `laptop.toml`):

```toml
private_key = "<this device, from keygen>"
address = "100.64.0.1"          # this device, 100.64.0.0/16
listen_port = 41641             # optional

[[peer]]
public_key = "<the other device, from keygen>"
address = "100.64.0.2"
endpoint = "192.168.1.20:41641" # other device's LAN IPv4 : port
persistent_keepalive = 25       # optional, seconds
```

Keep filled-in configs **outside the repo**: they hold private keys.

**Steps** (both devices on the same LAN; build once, copy to the other):

1. Build (any device with the repo, in the repo folder):
   ```
   git fetch origin
   git switch --detach origin/claude/P1-03-tunnel
   cargo build -p nexus-net --release --examples
   ```
2. Make `D:\Development\Arcadia Nexus\tunnel-test` and copy into it:
   `target\release\examples\tunnel.exe`, `target\release\examples\keygen.exe`,
   `crates\nexus-net\examples\configs\pc.toml` and `laptop.toml`, and the
   amd64 `wintun.dll` (above).
3. In that folder run `.\keygen.exe` twice: the first pair is the PC's,
   the second the laptop's.
4. Run `ipconfig` on each device and note its LAN "IPv4 Address".
5. Edit `pc.toml`: `private_key` = PC private key; under `[[peer]]`,
   `public_key` = laptop public key and `endpoint` = laptop LAN IP`:41641`.
   Edit `laptop.toml` the other way round (laptop private key, PC public
   key, PC LAN IP).
6. Copy the whole `tunnel-test` folder to the same path on the laptop.
7. On **both** devices, in PowerShell **as administrator**, allow the
   tunnel port and ping from the virtual network:
   ```
   New-NetFirewallRule -DisplayName "Arcadia Nexus tunnel test UDP" -Direction Inbound -Protocol UDP -LocalPort 41641 -Action Allow
   New-NetFirewallRule -DisplayName "Arcadia Nexus tunnel test ping" -Direction Inbound -Protocol ICMPv4 -IcmpType 8 -RemoteAddress 100.64.0.0/16 -Action Allow
   ```
8. PC, terminal **as administrator**:
   `cd "D:\Development\Arcadia Nexus\tunnel-test"` then `.\tunnel.exe pc.toml`.
   It prints its address and public key, `adapter ArcadiaNexus is up with
   100.64.0.1/16` and `listening on UDP port 41641`.
9. Laptop, terminal as administrator, same folder: `.\tunnel.exe laptop.toml`.
   Within a few seconds both print `handshake with 100.64.0.x complete:
   tunnel is up`; every 10 s a status line shows bytes sent/received.
10. In another (normal) terminal: on the PC `ping 100.64.0.2`, on the
    laptop `ping 100.64.0.1`. Replies = done.
11. Stop with Ctrl+C on both (the adapter goes away with the process).
    Remove the firewall rules (admin PowerShell):
    `Remove-NetFirewallRule -DisplayName "Arcadia Nexus tunnel test*"`.

Instead of steps 2 and 8 you can run from the repo with
`cargo run -p nexus-net --example tunnel --release -- <path>\pc.toml`
in an admin terminal; then `wintun.dll` must be in `target\release\examples\`.

If it does not work:

| Symptom | Check |
|---------|-------|
| `wintun.dll not found at ...` | the DLL is not next to `tunnel.exe` (step 2) |
| `could not load ... wintun.dll` | use the amd64 DLL from the official zip |
| `could not create the ArcadiaNexus adapter` | terminal not run as administrator |
| `could not open UDP port 41641` | another `tunnel.exe` still running |
| Status stays `waiting for handshake` | endpoint IPs (step 4/5), keys swapped, UDP firewall rule, Wi-Fi "client isolation" on the router |
| Handshake done, ping times out | ping firewall rule on the device being pinged; `Get-NetIPAddress -InterfaceAlias ArcadiaNexus` shows the 100.64.0.x address |

## 7. Libraries planned (all MIT/Apache/BSD compatible)

boringtun (WireGuard), wintun (adapter; its DLL is redistributable),
tokio, axum, rusqlite (bundled SQLite), rustls, serde, egui/eframe,
tray-icon, windows (Win32 APIs). Check each new dependency's licence.
