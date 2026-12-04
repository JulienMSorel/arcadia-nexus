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

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
