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
coordinator with an invite code and keeps WireGuard tunnels to the
other devices in sync. Each peer is reached directly over UDP when
possible; when two devices cannot reach each other (both behind NAT),
their already-encrypted traffic goes through the relay inside the
coordinator, on the same TCP port 8443. `status` shows `direct` or
`relay` per peer:

```
ArcadiaNexus.exe join --code <nexus1:...> --name Laptop
ArcadiaNexus.exe run      # administrator, wintun.dll next to the exe
ArcadiaNexus.exe status
```

## Invites

An invite is one line of text, `nexus1:...`, to paste on the new device
(chat, mail, anything). It carries the coordinator's address, the
fingerprint of its certificate and a one-time token, with a checksum
that catches copying mistakes; the role (your own device, or a guest
with only the ports you choose) stays on the coordinator. It works once,
within 24 hours. On the PC that runs the coordinator:

```
ArcadiaNexusCoord.exe invite --role owner
ArcadiaNexusCoord.exe invite --role guest --device 1 --ports 25565
ArcadiaNexusCoord.exe invites                 # pending, and used/expired/revoked last week
ArcadiaNexusCoord.exe invites revoke 3
ArcadiaNexusCoord.exe devices remove 4        # it can no longer connect
ArcadiaNexusCoord.exe devices access 4 --device 1 --ports 25565,25575   # a guest's new ports
ArcadiaNexusCoord.exe address set example.duckdns.org:8443   # only without DuckDNS
```

`devices access` replaces the ports a guest may reach on each of your
devices (`--device`/`--ports` pairs as in a guest invite); every device
applies it at its next sync, within about 15 seconds.
The same is available to your own devices over the coordinator API
(`PUT /v1/devices/{id}/access` for the ports) and in the window's
Invites screen (below).
Details: [docs/ONBOARDING.md, section 4](docs/ONBOARDING.md#4-invites-and-trust).

The device's private key and secret stay in
`%ProgramData%\Arcadia Nexus\Agent` (`--data-dir` to change it), readable
only by you, administrators and SYSTEM. Details and the two-network test:
[docs/ONBOARDING.md, section 6.2](docs/ONBOARDING.md#62-agent-across-two-networks-p1-04-coordinator--direct-path);
two devices away from home through the relay:
[section 6.3](docs/ONBOARDING.md#63-two-devices-away-from-home-through-the-relay-p1-05).

## How a friend joins

Send your friend two things: `ArcadiaNexus.exe` and an invite code
(`ArcadiaNexusCoord.exe invite --role guest --device 1 --ports 25565`).
They:

1. Double click `ArcadiaNexus.exe`. The file is not signed, so Windows
   SmartScreen may warn: "More info" → "Run anyway".
2. Paste the code into "Join a network" (it is checked as they type) and
   keep or change the computer's name.
3. Click "Join and install" and answer **Yes** to the one administrator
   prompt.

The app installs itself in `C:\Program Files\Arcadia Nexus` with
`wintun.dll`, joins with the code, starts the network service and opens.
Running the downloaded file again just opens the installed app (or
offers an update when the file is newer). To remove it: Settings →
Uninstall (the device's identity is kept unless they tick "Also
delete"). The release build embeds the official `wintun.dll` when
`NEXUS_WINTUN_DLL` points at it (never committed). Details:
[docs/ONBOARDING.md, the friend installer](docs/ONBOARDING.md#nexus-app-friend-installer-p2-05)
and [section 6.7](docs/ONBOARDING.md#67-a-friend-installs-with-one-exe-p2-05).

## Window, tray icon and service

`ArcadiaNexus.exe` with no arguments opens the window on a PC that has
joined (`ArcadiaNexus.exe window` always does): your devices and guests
with their virtual IP, path (direct or relay) and latency or last seen, a
detail panel with "Copy IP", and Settings with three themes (Oro arcano,
Grafito, Claro) and the language, remembered for your Windows user. On
your own devices, Invites lists pending invites (with the time left and
"Revoke") and invited people with their ports (add or remove one at a
time, or "Remove" the person), and makes a new code for a friend (only
the ports you tick, Minecraft 25565 ready) or for another device of
yours, with "Copy code"; the code is shown only there, once. Minecraft
(own devices) finds your server on 25565 on this PC or another of your
devices and shows whether it is online, the version (with
NeoForge/Forge), MOTD, who is playing, the address for your guests with
"Copy", who has access ("Remove access" closes only that port) and
"Invite to play". A friend's device shows only a simple view: one card
per server they may reach with its status and address, how to join from
Minecraft, Settings and "Leave the network". Closing the window hides it
to the tray icon. The network itself runs as a Windows service:

```
ArcadiaNexus.exe service install   # administrator, after join
ArcadiaNexus.exe service start     # also: stop, uninstall
```

The service runs the same agent as `run` and writes `status.json`
(public data only) for the window. Details:
[docs/ONBOARDING.md, section 6.4](docs/ONBOARDING.md#64-window-tray-icon-and-service-p1-07);
trying the Invites screen:
[section 6.6](docs/ONBOARDING.md#66-invites-screen-in-the-window-p2-04);
the Minecraft screens:
[section 6.8](docs/ONBOARDING.md#68-minecraft-screens-in-the-window-p2-06).

## Shared folders

In **Files** (your own devices only), "This computer shares" lists the
folders this PC lets your other devices use. Pick a folder, give it a
name and keep it read-only (recommended) or allow changes; deleted files
go to a trash on this PC for 30 days. Invited people never see them.
Windows asks for permission at each change, because only an administrator
may decide what the PC shares; Windows folders, program folders, AppData
and whole drives or user folders are refused. `service install` adds a
Windows Firewall rule for this, open only inside the private network.

"Browse" shows the folders your other devices share. Download files and
folders, and where changes are allowed also upload (or drag from
Windows), create folders, rename, move and delete. Transfers go on after
a network cut and keep running with the window closed to the tray.
Nothing is replaced without asking, and a replaced file does **not** go to
the trash. Details: docs/ONBOARDING.md, sections
[6.10](docs/ONBOARDING.md#610-share-folders-from-the-window-p3-03) and
[6.11](docs/ONBOARDING.md#611-browse-another-devices-folders-p3-04).

## DuckDNS name and outside port check

The coordinator keeps a DuckDNS name pointed at the PC's public IP
(every 5 min) and checks from outside that TCP 8443 answers (a public
port-check service, ifconfig.co by default, at start and every 30 min;
configurable or off in `coordinator.toml`). UDP 41641 cannot be tested
by a public service: it shows open once one of your devices has
connected directly from outside. The window's status band shows the
name, the public IP and the ports on your own devices:

```
ArcadiaNexusCoord.exe duckdns set --domain example --token 00000000-0000-0000-0000-000000000000
ArcadiaNexusCoord.exe status [--check]
ArcadiaNexusCoord.exe duckdns status | clear
```

The token stays in `duckdns.toml` in the coordinator's data folder,
readable only by you, administrators and SYSTEM, and is never printed in
full. Steps:
[docs/ONBOARDING.md, section 6.5](docs/ONBOARDING.md#65-duckdns-name-and-outside-port-check-p1-06).

Fonts: Cinzel, Inter, Space Grotesk, Sofia Sans Condensed and Instrument
Sans are bundled assets from google/fonts under the SIL Open Font
License 1.1 (`crates/nexus-app/assets/fonts/`, each with its licence
text).

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
