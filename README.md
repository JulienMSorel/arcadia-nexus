# Arcadia Nexus

Your devices on one private network, from any network: a Rust app for
Windows (Android later) with a mesh of encrypted tunnels, a small
coordinator that introduces the devices, file access to the folders you
choose, ports for your own Minecraft server, and an own remote screen.

Status: planning (phase 0). See [docs/HANDOFF.md](docs/HANDOFF.md).

## Try the tunnel

Phase 1 has a first WireGuard tunnel between two Windows devices on the
same LAN, from a static config file (no coordinator yet):

```
cargo run -p nexus-net --example keygen
cargo run -p nexus-net --example tunnel --release -- path\to\config.toml
```

It needs an administrator terminal and `wintun.dll` (from
<https://www.wintun.net/>, never committed) next to the exe. Full steps:
[docs/ONBOARDING.md, section 6.1](docs/ONBOARDING.md#61-nexus-net-try-the-tunnel-p1-03-no-coordinator-yet).

## Join a network (agent)

`ArcadiaNexus.exe` joins the network through the
coordinator with a one-time invite and keeps WireGuard tunnels to the
other devices in sync. Each peer is reached directly over UDP when
possible; when two devices cannot reach each other (both behind NAT),
their already-encrypted traffic goes through the relay inside the
coordinator, on the same TCP port 8443. `status` shows `direct` or
`relay` per peer:

```
ArcadiaNexus.exe join --coordinator example.duckdns.org:8443 --fingerprint <sha256> --invite <token> --name Laptop
ArcadiaNexus.exe run      # administrator, wintun.dll next to the exe
ArcadiaNexus.exe status
```

The device's private key and secret stay in
`%ProgramData%\Arcadia Nexus\Agent` (`--data-dir` to change it), readable
only by you, administrators and SYSTEM. Details and the two-network test:
[docs/ONBOARDING.md, section 6.2](docs/ONBOARDING.md#62-agent-across-two-networks-p1-04-coordinator--direct-path);
two devices away from home through the relay:
[section 6.3](docs/ONBOARDING.md#63-two-devices-away-from-home-through-the-relay-p1-05).

## Window, tray icon and service

`ArcadiaNexus.exe` with no arguments opens the window: your devices and
guests with their virtual IP, path (direct or relay) and latency or last
seen, a detail panel with "Copy IP", and Settings with three themes
(Oro arcano, Grafito, Claro) and the language, remembered for your
Windows user. Closing the window hides it to the tray icon. The network
itself runs as a Windows service:

```
ArcadiaNexus.exe service install   # administrator, after join
ArcadiaNexus.exe service start     # also: stop, uninstall
```

The service runs the same agent as `run` and writes `status.json`
(public data only) for the window. Details:
[docs/ONBOARDING.md, section 6.4](docs/ONBOARDING.md#64-window-tray-icon-and-service-p1-07).

Fonts: Cinzel, Inter, Space Grotesk, Sofia Sans Condensed and Instrument
Sans are bundled assets from google/fonts under the SIL Open Font
License 1.1 (`crates/nexus-app/assets/fonts/`, each with its licence
text).

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
