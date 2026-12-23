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
  | ArcadiaNexusCoord.exe: coordinator API + relay (TCP 8443)   |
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
- **Relay** (`nexus-coord`, same binary, same TLS port 8443): forwards
  already-encrypted WireGuard packets between two devices that cannot
  reach each other directly (DERP-style, over TCP).
- **Agent** (`nexus-net` inside `nexus-app`): creates the wintun adapter,
  runs WireGuard (boringtun), keeps peers in sync with the coordinator,
  tries direct paths first, falls back to the relay.
- **Services** (`nexus-files`, `nexus-ports`, `nexus-screen`) listen only on
  the virtual IP and check permissions from the coordinator's list.

## 3. Ports and names (defaults, all configurable)

| Port | Protocol | What |
|------|----------|------|
| 41641 | UDP | WireGuard on every device (direct paths only; never the relay) |
| 8443 | TCP | Coordinator API and relay (TLS, `/v1/relay`) on the PC |
| 41642 | TCP | File service (shared folders, P3-01, P3-03) on every owner device, bound to its virtual IP only, inside the tunnel; never forwarded. `service install` adds the Windows Firewall rule |

Only the PC forwards these two ports on the router. The coordinator keeps
a DuckDNS name pointed at the PC's public IP, checks TCP 8443 from
outside with a public port-check service, and reports UDP 41641 open
only when one of Greg's devices connected directly from outside (P1-06,
see "Outside checks" in the `nexus-coord` section). Never commit the real
name or token.

## 4. Invites and trust

An invite is **one line of text** to paste (no link; decision
2026-12-07), made on the PC with `ArcadiaNexusCoord.exe invite` or on
any owner device in the window's Invites screen (P2-04), and used with
`ArcadiaNexus.exe join --code <code>`. It works **once**, and only
within **24 hours**; an owner can revoke it before that (`invites revoke
<id>`, "Revoke" in the window, or `DELETE /v1/invites/{id}`).

The code carries only what the new device needs to find and trust the
coordinator: its address (`host:port`), the SHA-256 fingerprint of its
TLS certificate (self-signed, pinned, so no domain certificate is
needed) and the one-time token. **The role is not in the code**: the
coordinator stores it with the invite (owner device, or guest with the
owner devices it may reach and the ports on each one, so a guest with
25565 on the PC does not see the laptop), so a changed code cannot ask
for more access. The new device creates its key pair locally; the
private key never leaves it.

**Format** (`nexus_core::invite`): `nexus1:` followed by base64url
without padding (`A-Z a-z 0-9 - _`) of these bytes:

| Bytes | Field |
|-------|-------|
| 1 | version, `1` |
| 1 | host kind: `1` DNS name, `4` IPv4, `6` IPv6 |
| 1 + n, 4 or 16 | the host: name length (1..=253) and the name in lowercase ASCII, or the address bytes |
| 2 | port, big endian, not 0 |
| 32 | certificate fingerprint (SHA-256) |
| 32 | invite token |
| 4 | CRC-32 (IEEE) of all the bytes before it, big endian |

For `example.duckdns.org:8443` that is 92 bytes, a 130-character code.
Reading is tolerant of what chat apps and copying do: spaces, line
breaks and zero-width characters anywhere, quotes, backticks or `<>`
around it, and `NEXUS1:` in capitals are all accepted. Every
single-character change is caught by the checksum (one base64 character
is at most 6 changed bits, which CRC-32 always detects), and the app
says what is wrong: not a code, a newer version (`nexus2:`), cut off,
extra characters, or damaged. The CRC only catches copying mistakes;
the pinned fingerprint and the one-time token are the security.

## 5. Crates

| Crate | Kind | Holds |
|-------|------|-------|
| `nexus-core` | lib | `identity` (X25519 key pair, WireGuard base64, private key redacted in `Debug`), `device` (id, name, public key, virtual IP, role owner, or guest with ports per owner device), `config` (TOML text with `defaults_version`; `parse`/`upgrade` fill new keys from defaults, keep unknown keys, reset wrong types), `permissions` (`may_see`, `may_reach`, `visible_peers`), virtual IPs (`vip`), `invite` (the one-line `nexus1:` invite code: encode, tolerant parse, CRC-32), `proto` (the coordinator API's `/v1` request/answer types and error codes, shared by coordinator and agent; `PeersResponse::for_device` applies `permissions`), `files` (the file protocol's wire types and frames, `shares.toml` with `defaults_version`, `RelPath` path checks, `allowed_callers`; P3-01, section on `nexus-files`); no I/O |
| `nexus-net` | lib | boringtun tunnels with a peer set that changes at runtime, wintun adapter, coordinator client (HTTPS, pinned certificate), agent loop (peers and endpoint kept in sync), per-peer direct/relay path and the relay client, guest port filter on every device (P2-01), static test-config tunnel (section 6.1); later hole punching |
| `nexus-coord` | bin `ArcadiaNexusCoord.exe` | coordinator API, SQLite store, relay (TCP 8443), DuckDNS updater, outside port check |
| `nexus-files` | lib | the file service on TCP 41642 (owner devices only): list, stat, hash, ranged download, upload with resume, new folder, rename, move, delete to a per-share trash with restore and purge; `shares.toml` load/save; limits (P3-01, section below); the client `FileClient` and the transfer queue `TransferManager` (P3-02, section below) |
| `nexus-ports` | lib | Minecraft Java server status (Server List Ping: `ping`, `ServerStatus`; P2-03, section below); later per-guest port sharing |
| `nexus-screen` | lib | screen capture, video, input (phase 4); so far only the feasibility test `screen_probe` (P4-01, section below and 6.12) |
| `nexus-app` | bin `ArcadiaNexus.exe` | `join`, `run`, `status` (section 6.2), data folder, console texts `agent.*`; egui window with three themes, tray icon, Windows service, `status.json` (P1-07, section 6.4); friend installer: "Join a network" window, one administrator prompt, embedded `wintun.dll`, uninstall in Settings (P2-05, section 6.7); runs the file service and has the Files screen (P3-03, section 6.10) with the explorer for the other devices' folders (P3-04, section 6.11) |

Texts: `i18n/en.json` and `i18n/es.json` (same keys in both).

### `nexus-coord` (coordinator API, P1-02, P1-08; relay, P1-05; DuckDNS and outside checks, P1-06)

Library + binary (`nexus-coord.exe`, deployed as `ArcadiaNexusCoord.exe`).
Wire types, roles and who-sees-whom come from `nexus-core` (`proto`,
`device`, `identity`, `permissions`); nothing is duplicated here. Pure
modules with unit tests: `api` (coordinator-only checks: device name,
reported endpoint, port lists), `token` (invite tokens, device secrets,
SHA-256 hashes, fingerprints), `cli` (command line), `console` (the
`devices` table and invite summary), `i18n` (console texts from
`i18n/*.json`, keys `coord.*`, embedded at build time; `relay_line`
prints relay connections), `relay` (pure: who a connection may relay
to, refusal rate limit, the hub of live connections; I/O: one task pair
per relay connection), `duckdns` (domain and token checks, token
redaction, update URL, answer parser), `portcheck` (check URL from the
template, answer parser), `outside` (records, schedule with backoff, the
UDP evidence rule, the `/v1/server` answer), `settings` (pure:
`coordinator.toml` and `duckdns.toml` parse/write and upgrade; I/O: load,
save with locked-down permissions), `fetch` (pure: URL, HTTP/1.1 request
and response parsing; I/O: `HttpFetch` behind the mockable `Fetch`
trait). I/O: `store` (SQLite via rusqlite, bundled),
`tls` (self-signed certificate via rcgen, rustls with *ring*, pinned
client config), `server` (axum + axum-server, HTTP/1.1 only, with
upgrades for the relay), `updater` (DuckDNS and port-check loop; one
`step` is testable with a fake `Fetch`).

```
ArcadiaNexusCoord.exe serve [--port 8443 | --listen 0.0.0.0:8443] [--data-dir DIR] [--lang en|es]
ArcadiaNexusCoord.exe invite --role owner
ArcadiaNexusCoord.exe invite --role guest --device 1 --ports 25565 [--device 3 --ports 8080,8081]
ArcadiaNexusCoord.exe invites [list]
ArcadiaNexusCoord.exe invites revoke ID
ArcadiaNexusCoord.exe devices [list]
ArcadiaNexusCoord.exe devices remove ID
ArcadiaNexusCoord.exe devices access ID --device 1 --ports 25565[,25575] [--device 3 --ports 8080]
ArcadiaNexusCoord.exe address [show] | set HOST:PORT | clear
ArcadiaNexusCoord.exe fingerprint
ArcadiaNexusCoord.exe status [--check] [--port 8443]
ArcadiaNexusCoord.exe duckdns set --domain example --token 00000000-0000-0000-0000-000000000000
ArcadiaNexusCoord.exe duckdns clear | status
```

- **Guest invites** name each owner device with `--device <id>` and the
  ports on it with the `--ports` right after; repeat the pair for more
  devices. The ids come from `devices` (id, name, virtual IP, role,
  access). An unknown id, a guest's id, `--ports` without `--device` or
  `--device` without `--ports` is refused and nothing is written. A guest
  with 25565 on the PC neither sees nor reaches the laptop (decision
  2026-12-04).
- **Invite codes** (P2-02, format in section 4). `invite` prints the
  role, the code alone on its own line (`nexus1:...`), `Valid until
  <YYYY-MM-DD HH:MM> UTC (in 24 h), and only once.`, the invite id and
  the address the code sends devices to. The address is, in order:
  `public_address` in `coordinator.toml` (`address set HOST:PORT`), else
  the DuckDNS name with the API port (`tcp_port`, else the port `serve`
  listens on; 8443 for the CLI). With neither, `invite` refuses and
  explains how to set one (`address set example.duckdns.org:8443`);
  nothing is written. The address is checked before the invite is
  created, so a refusal never leaves an orphan invite. The fingerprint is
  the coordinator's own certificate.
- **Invites list** (`invites`): every pending invite plus those used,
  expired or revoked in the last 7 days, with id, state (`pending`, with
  the time left; `used` by which device; `expired`; `revoked`), role and
  access. `invites revoke ID` stops an unused code (a used one cannot be
  revoked: remove the device instead; revoking twice is fine).
- **Removing a device** (`devices remove ID`): the device row goes,
  with its endpoints and guest access (foreign keys cascade; an invite it
  used keeps the history with no device). Its secret then gets
  `unauthorized` (401), every peer drops it at its next sync (15 s), and
  its relay connection closes: at once through the API, within about
  30 s from the CLI (the relay refreshes its device list on the next
  keepalive). The last owner device cannot be removed, nor (through the
  API) the calling device itself.
- **Changing a guest's ports** (P3-05; `devices access ID` or
  `PUT /v1/devices/{id}/access`): the `--device`/`--ports` pairs (or the
  body's `access`) **replace** what guest `ID` had, in one transaction
  (`Store::set_guest_access`: the guest's `guest_access` rows go and the
  new ones are written, or nothing changes). Same rules as a guest
  invite: at least one port overall, no port 0, at most 32 per device,
  only existing owner devices (an entry with no ports is allowed next to
  one with ports and simply not written). An owner device as `ID` is
  refused (`not_a_guest`, 409; the CLI says it already reaches every
  port); an unknown `ID` is `not_found`. To take every port away, remove
  the device instead. Nothing is pushed: every device picks the change
  up at its next sync (15 s): the guest's peers list and `reach`, and
  the owners' guest port filter (P2-01), which applies a removed port to
  the very next packet. The relay follows within its 30 s policy refresh.
  `devices access` prints the guest's new access per owner device.
- **`address`** shows where codes point and why (`public_address` or
  DuckDNS), `address set HOST:PORT` stores a normalised `public_address`
  (lowercase name, IPv6 in brackets, port required), `address clear`
  goes back to DuckDNS.

- **Data folder**: `--data-dir`, else `%ProgramData%\Arcadia Nexus\Coordinator`,
  else `coordinator-data` next to the exe. Holds `coordinator.db`,
  `coordinator.crt`, `coordinator.key`, `coordinator.toml` (settings,
  below) and `duckdns.toml` (DuckDNS name and **token**, below); never
  inside the repo, never committed (`.gitignore` lists both TOML files). The certificate is created on first run and its SHA-256
  fingerprint printed; clients pin it. Losing a lone file is an error,
  not a new certificate (that would break every pinned client).
- **Language**: `--lang`, else `ARCADIA_NEXUS_LANG`, else the system locale.
- **Database**: tables `devices`, `guest_access` (guest, owner device,
  ports), `invites` (one-time, `used` flag), `invite_access` (invite,
  owner device, ports), `endpoints`; schema version in SQLite
  `user_version`, upgraded by the `MIGRATIONS` list in `store.rs` (add
  entries, never edit old ones). Invite tokens and device secrets are
  stored only as SHA-256 hashes.
  - **Version 1 -> 2** (P1-08, automatic on first start, no manual
    step): version 1 kept one port list per guest for all owner devices.
    Every guest, and every unused guest invite, keeps exactly those ports
    on **every owner device registered at upgrade time**; owner devices
    registered later get nothing for them (least access) until Greg makes
    a new invite. The old `ports` columns are then dropped.
  - **Version 2 -> 3** (P1-06, automatic): adds `server_status` (key,
    JSON value, time) for the last DuckDNS result, TCP check and UDP
    evidence. Public data only (name, public IP, results, the device
    that connected); never the token.
  - **Version 3 -> 4** (P2-02, automatic): `invites` gets `expires_at`
    and `revoked_at` (null until revoked). Every existing invite gets
    `expires_at = created_at + 86400` (24 h after it was made), so old
    unused invites are expired at once and recent ones keep the rest of
    their day; used invites stay used.
- **API** (JSON, HTTP/1.1 over TLS; errors are `{"error": "<code>"}`;
  types in `nexus_core::proto`):

| Method | Path | Auth | Body | Answer |
|--------|------|------|------|--------|
| GET | `/v1/info` | none | - | `{service, version, api}` |
| POST | `/v1/register` | invite | `{invite, public_key, name}` | `{device_id, virtual_ip, role, secret}` |
| GET | `/v1/peers` | bearer | - | `{me: {device_id, name, public_key, virtual_ip, role, endpoint, endpoint_updated}, peers: [{...same fields..., reach}]}` |
| PUT | `/v1/endpoint` | bearer | `{endpoint: "ip:port", direct_outside?: {peer, address, handshake_age_secs}}` | 204 |
| GET | `/v1/whoami` | bearer | - | `{device_id, address}` (TCP source as seen) |
| GET | `/v1/server` | bearer, owner | - | `{duckdns_name, public_ip, duckdns: {result, checked}, tcp: {port, state, checked}, udp: {port, state, checked, via?}}` |
| GET | `/v1/relay` | bearer | `Connection: Upgrade`, `Upgrade: arcadia-relay/1` | `101`, then relay frames (below) |
| POST | `/v1/invites` | bearer, owner | `{role}` (as in register's answer) | `{id, code, expires_at}` |
| GET | `/v1/invites` | bearer, owner | - | `{invites: [{id, role, state, created_at, expires_at, used_at?, used_by?, used_by_name?, revoked_at?}]}` |
| DELETE | `/v1/invites/{id}` | bearer, owner | - | 204 |
| DELETE | `/v1/devices/{id}` | bearer, owner | - | 204 (also closes its relay connection) |
| PUT | `/v1/devices/{id}/access` | bearer, owner | `{access: [{device, ports}]}` (guest `id`'s new ports per owner device) | 204 |

  Bearer = `Authorization: Bearer <secret>` from register. `role` is
  `{"kind": "owner"}` or `{"kind": "guest", "access": [{"device": 1,
  "ports": [25565]}]}` (ports per owner device). Owner devices see every
  other device (with each guest's `role`, so they can enforce it); a
  guest sees only the owner devices it has ports on, never other guests.
  `reach` says what the caller may reach on that peer: `{"kind": "all"}`
  (caller is an owner) or `{"kind": "ports", "ports": [25565]}`.
  `endpoint` is `null` until the peer reports one. Times are Unix
  seconds; invite `state` is `pending`, `used`, `expired` or `revoked`
  (used wins over revoked, revoked over expired; a client reads a state
  it does not know as `unknown`). `code` is the `nexus1:` line of
  section 4 and expires 24 h after the call; the list shows pending
  invites and those that ended in the last 7 days. Error codes:
  `bad_json`, `invalid_invite`, `invalid_public_key`, `invalid_name`,
  `invalid_endpoint`, `invalid_access` (400, a guest invite or access
  change with no ports, port 0, more than 32 ports on a device, an
  unknown or guest device), `unauthorized` (401),
  `invite_unknown`, `invite_used`, `invite_expired`, `invite_revoked`,
  `forbidden` (403, a guest asking for `/v1/server` or any invite or
  device call), `not_found` (404, also an unknown invite or device id),
  `public_key_taken`, `last_owner`, `remove_self`, `not_a_guest` (409,
  an access change for an owner device),
  `upgrade_required` (426, `/v1/relay` without the upgrade headers),
  `address_space_full`, `no_public_address` (503, neither
  `public_address` nor DuckDNS is set), `internal` (500); clients read
  codes they do not know as `unknown`.
- **Relay** (`/v1/relay`, types and codec in `nexus_core::proto::relay`):
  one long-lived connection per device on the same TLS port; after the
  `101` the stream carries frames `kind (u8) | length (u16, big endian) |
  body`. Device to coordinator: `1 Send {to: u64, payload}` and
  `4 KeepAlive` (empty, answered with a keepalive). Coordinator to
  device: `2 Deliver {from: u64, payload}` and `3 Refused {to: u64,
  reason: u8}` (1 not allowed, 2 offline; at most one per target per
  5 s). Payload 1..=2048 bytes: a WireGuard datagram, already encrypted
  end to end (rule 2: the coordinator only copies bytes). A device may
  relay only to a device it may see and that may see it
  (`proto::relay::may_relay`): owners to every device, a guest only to
  owner devices it has ports on; the list is refreshed every 30 s (and
  on a miss after 5 s), so a new device works within seconds. Each
  connection has a 256-frame queue; frames beyond it are dropped (like
  UDP). A new connection of the same device replaces the old one; 90 s
  without a frame closes it; a malformed, oversized, unknown or
  wrong-direction frame closes it. The console prints `Relay: PC (#1)
  connected.` and why a connection closed; never payloads or addresses.
  A plain HTTP upgrade on the existing TLS port was chosen over a new
  port or WebSocket: no extra port to forward, no extra dependency, and
  TCP 8443 already passes every NAT and firewall the API passes.
- **DuckDNS** (P1-06). `duckdns set --domain example --token <uuid>`
  writes `duckdns.toml` (`defaults_version`, `domains`, `token`;
  `--domain` also takes `a,b` or a full `example.duckdns.org`). The token
  is a secret: it is never printed in full (`duckdns status` and `set`
  show `********-****-****-****-********` plus its last 4 characters),
  never logged, never part of an error, and on Windows the file is
  locked with `icacls` to this user, Administrators and SYSTEM like
  `device.toml` (the file is created empty, locked, then filled; on unix
  mode 0600). `duckdns clear` deletes the file and the stored result.
  `serve` reads it every 5 s (no restart needed) and calls
  `https://www.duckdns.org/update?domains=<d>&token=<t>&ip=&verbose=true`
  at start and every `duckdns_interval_mins` (5); the empty `ip` makes
  DuckDNS use the address the call comes from. The answer
  (`OK\n<ipv4>\n<ipv6>\nUPDATED|NOCHANGE` or `KO`) gives the public IP.
  After a failure the wait doubles: 5, 10, 20, 40, 60 min (at most 1 h).
- **Outbound HTTPS** (DuckDNS and the port check): blocking rustls with
  *ring*, real certificate validation against the OS trust store
  (`rustls-native-certs`; on Windows the system store). No webpki-roots,
  aws-lc-rs or OpenSSL. Plain `http://` is accepted only for loopback
  hosts (the tests' fake services). Errors name the host, never the URL
  (it holds the token).
- **Outside checks**. `coordinator.toml` (data folder, created by
  `serve` with `defaults_version` 2, upgraded in place; version 2 adds
  `public_address`, empty = use the DuckDNS name, see "Invite codes"):
  `port_check_enabled` (true), `port_check_url`
  (`https://ifconfig.co/port/{port}`; `{port}` and `{ip}` are filled in),
  `port_check_interval_mins` (30), `duckdns_update_url`,
  `duckdns_interval_mins` (5), `tcp_port` (0 = the port `serve` listens
  on), `udp_port` (41641).
  - **TCP 8443** is checked by a public service: `serve` at start and
    every 30 min (after failures 60, 120 ... min, at most 6 h), and
    `ArcadiaNexusCoord.exe status --check` on demand (first it checks
    that something answers on `127.0.0.1:<port>`). At most one check a
    minute, whatever the trigger. Only the port (and, if the template
    has `{ip}`, the public IP) is sent. Default service: **ifconfig.co**
    (the open-source echoip; its page allows automated use at up to one
    request per minute and documents `GET /port/<n>` with a JSON answer
    `{"ip", "port", "reachable"}`). It tests the address the request
    comes from; when that differs from the DuckDNS IP the result is
    `unknown`, not open. Turn it off with `port_check_enabled = false`;
    point `port_check_url` at another service whose JSON answer has
    `reachable` or `open` (boolean) or `status` (`"open"`/`"closed"`).
  - **UDP 41641** (WireGuard) cannot be tested by any public service: it
    answers only to valid handshakes. It is shown **open** only on
    evidence: the PC's agent reports in `PUT /v1/endpoint`
    (`direct_outside`) a peer with a direct (not relayed) handshake less
    than 180 s old from an **outside** address. The coordinator accepts
    it only if all hold: the caller is an owner device; the caller is
    the PC (it connects from loopback, or its reported endpoint IP is the
    public IP); the peer is another registered device; the peer's IP is
    public (not private, loopback, link-local, CGNAT `100.64.0.0/10`,
    multicast, benchmarking or reserved; IPv6 unique-local and
    link-local too; `proto::server::is_outside_ip`)
    and is not the PC's own public IP (that would be the LAN via
    hairpin). The evidence counts for 24 h. Otherwise UDP is
    **unknown** ("not verified yet"), never "closed". Caveat: a direct
    session is strong but not absolute proof of the forward (a router
    with full-cone NAT that the PC punched open could also carry it).
    Older agents send no `direct_outside` and keep working.
- **Status**: `ArcadiaNexusCoord.exe status` prints the DuckDNS name and
  last result, the public IP, TCP 8443 (open/closed/unknown and when) and
  UDP 41641 (open with the device and when, or not verified yet) from the
  database; `serve` prints a line for each DuckDNS update and port check.
  `GET /v1/server` returns the same to owner devices (guests get
  `forbidden`); types in `nexus_core::proto::server`.
- **Tests**: `cargo test -p nexus-coord`; `tests/api.rs` runs the real
  HTTPS server on `127.0.0.1:0` with a temporary data folder and a
  fingerprint-pinning client: guest with 25565 on the PC gets only the
  PC, guest with ports on both owner devices gets both, a version 1
  database upgrades, and `invite`/`devices` run as the real binary
  (unknown or guest `--device` refused). `tests/relay.rs` runs the relay
  over real TLS: authorization and `426`, two owners exchanging frames
  byte for byte, keepalive answers, guest permissions, offline targets
  and a device registered after the connection, malformed frames, and
  a replaced connection. `tests/server_status.rs` runs fake DuckDNS and
  port-check services on `127.0.0.1`: `/v1/server` for an owner (200),
  a guest (403) and a bad secret (401); the full answer after an updater
  step over the real `HttpFetch`; UDP evidence from the PC accepted and
  ignored (guest, LAN, CGNAT, too old, older agent); `duckdns
  set/status/clear` and `status` as the real binary, checking the token
  never appears in full. `tests/invites.rs` (P2-02, real HTTPS server):
  an owner device invites a guest who joins with the code alone;
  expired, revoked and reused codes each get their own error; bad invite
  requests; a guest gets 403 on every management call; a removed guest
  disappears from the peer lists, its secret gets 401 and its relay
  connection closes; nobody removes itself and the last owner stays;
  codes carry `public_address` or none is made; a version 3 database
  gives its invites 24 h from when they were made; an owner device
  changes a guest's ports and the guest's next peers answer shows them;
  owner targets, unknown ids and bad access are refused and change
  nothing. `tests/api.rs` also runs `invite`, `invites`, `invites
  revoke`, `devices remove`, `devices access` (en and es, refusals
  included) and `address set/clear` as the real binary. Unit tests cover
  the parsers, the schedule and backoff, settings upgrade, the evidence
  rule, invite expiry and revocation in the store, access changes in the
  store (replaced in place, all or nothing), and the invites table.

### `nexus-net` agent and `nexus-app` (agent loop, P1-04)

`ArcadiaNexus.exe` (`nexus-app`; the window, tray and service are below
in "`nexus-app` window, tray icon and service") joins the network
and runs the agent from `nexus-net`:

```
ArcadiaNexus.exe join --code nexus1:... [--coordinator HOST:8443]
                      [--name NAME] [--advertise HOST:PORT] [--port 41641]
                      [--data-dir DIR] [--lang en|es]
ArcadiaNexus.exe join --coordinator HOST:8443 --fingerprint SHA256 --invite TOKEN [...same options]
ArcadiaNexus.exe run    [--data-dir DIR] [--lang en|es]   # admin, wintun.dll next to the exe
ArcadiaNexus.exe status [--data-dir DIR] [--lang en|es]
```

- **join** generates the device key pair locally, redeems the invite
  (`/v1/register`) and writes the data folder. `--code` is the one-line
  invite code (section 4); the older form gives its three parts one by
  one and still works. With `--code`, `--coordinator` only overrides the
  address (the PC that runs the coordinator joins through
  `127.0.0.1:8443`), and `--fingerprint`/`--invite` are refused. A bad
  code is explained (not a code, newer version, cut off, extra
  characters, damaged) and never echoed. `--name` defaults to the
  computer name. `--advertise` sets `advertised_endpoint` (see below).
  Client calls for the owner-only invite API are in
  `nexus_net::coord_client` (`create_invite`, `invites`,
  `revoke_invite`, `remove_device`, `set_guest_access` (P3-05),
  `CoordClient::for_code`); the window's Invites screen uses them
  (P2-04, see the window section).
- **run** creates the `ArcadiaNexus` adapter with the device's virtual
  IP, opens UDP `wireguard_port`, starts with the peers of the last run
  (`peers.json`) and then, every `sync_interval_secs` (15 s): fetches
  `/v1/peers`, applies the difference to the running engine (peers that
  did not change keep their sessions) and reports its endpoint
  (`PUT /v1/endpoint`). Every coordinator peer gets a 25 s keepalive, so
  tunnels come up at once and NAT mappings stay open. When the
  coordinator fails, the tunnels keep running with the last known peers
  and the agent retries after 15, 15, 30, 60 ... s (at most 5 min).
- **Endpoint reported**: `advertised_endpoint` from `config.toml` if set
  (`host:port`, resolved by DNS to an IPv4 `ip:port` before sending), else
  the IP `/v1/whoami` sees plus `wireguard_port`. A loopback whoami answer
  is never reported: the PC that runs the coordinator is seen as
  `127.0.0.1`, so it must set `advertised_endpoint` to its public name or
  IP and the forwarded UDP port. Behind a NAT the reported port may be
  wrong; the other side then learns the real one from the first
  authenticated packet (roaming), and a later coordinator report does not
  override an endpoint with a live session ("the path that works wins").
- **Direct or relay, per peer** (P1-05). A laptop behind a phone hotspot
  (carrier NAT) reaches the PC directly because the PC's UDP port is
  forwarded and the laptop calls first. Two devices that are both behind
  NATs (laptop and phone, each on a hotspot) cannot: then the traffic
  goes through the relay on the PC (TCP 8443). Each peer starts
  **direct** (or on the relay when no endpoint is known); when no direct
  handshake or data arrives within 12 s, the peer moves to the **relay**
  and a fresh handshake goes through it. Every 60 s a handshake is tried
  over UDP again (probe); when the answer comes back over UDP the peer
  moves back to direct. Answers always go back the way the packet came.
  The relay connection opens only when the first datagram needs it,
  keeps itself alive every 25 s and reconnects after 1, 2, 4 ... 60 s;
  direct peers do not depend on it. Guests may relay only to owner
  devices they have ports on; static test-config peers never use it.
  `run` prints `<ip> is not reachable directly: using the relay ...`,
  `... is reached directly again`, `Connected to the relay.` and
  relay losses; the status lines and `status` show `direct` or `relay`
  per peer (`status` shows the path of the last sync).
- **Server status and UDP evidence** (P1-06). On each sync the agent
  looks in its engine for a peer with a direct handshake under 180 s old
  from a public address (`agent::outside_evidence`, the freshest wins)
  and adds it to `PUT /v1/endpoint` as `direct_outside`; the coordinator
  decides whether it counts (see "Outside checks" above; only the PC's
  report can). After a successful sync an owner device fetches
  `GET /v1/server` and hands it on as `AgentEvent::Server`; `run` and the
  service write it into `status.json` (`server`). Guests never ask.
- **Data folder** (`--data-dir`, else `%ProgramData%\Arcadia Nexus\Agent`,
  else `agent-data` next to the exe; never in the repo):
  `config.toml` (`nexus_core::config`, `defaults_version` 2 adds
  `advertised_endpoint` and `sync_interval_secs`), `device.toml` (device
  id, virtual IP, **private key and device secret**; never printed or
  logged; on Windows `icacls` limits it to this user, Administrators and
  SYSTEM), `peers.json` (last peers with their `role` and `reach` as the
  coordinator last said (P3-05), last sync and handshake times; public
  data only). A `peers.json` written before P3-05 has no `role`/`reach`:
  it loads as it is, those peers stay closed until the first sync (see
  the filter below), and the next sync writes the new fields.
- **Language**: `--lang`, else `ARCADIA_NEXUS_LANG`, else the system locale.

`nexus-net` modules: `engine` (peers added, removed, endpoint changed at
runtime; peer indices are never reused while fresh ones exist),
`peer_sync` (`diff`: current peers vs the coordinator's list ->
`Add`/`Remove`/`SetEndpoint`, removals first), `coord_client` (HTTP/1.1
over rustls with *ring*, accepts only the certificate with the pinned
SHA-256 fingerprint, no CA check; request and answer types are
`nexus_core::proto`; pure HTTP request/response parsing), `agent`
(pure: `desired_peers`, `endpoint_from_advertised`,
`endpoint_from_whoami`, `retry_delay`; I/O: `Agent::step`/`run`),
`path` (pure per-peer direct/relay state machine, `PathTiming`),
`filter` (pure guest port filter, below),
`relay_client` (pure: upgrade request, `101` parsing, backoff; I/O:
`RelayClient`, one TLS connection with a 512-datagram queue and a reader
thread), `transport` (sends an engine `Output` over UDP or the relay),
`notice` (what a running tunnel reports), `windows_tunnel` (adapter, UDP
socket, relay inbound, timer, agent thread). Keys are
`nexus_core::identity` keys.
`nexus-app` modules: `cli`, `i18n` (`agent.*`, `app.*`, `nav.*`,
`settings.*`, `theme.*`, `devices.*`, `invites.*`, `tray.*`, `service.*`, `join.*`, `uninstall.*` keys embedded
with `include_str!`), `console` (every printed sentence), `store` (data
folder, `status.json`, window settings), `main` (glue); the window's
modules are listed in the next section.

Tests: `cargo test -p nexus-net` (diff, engine changes keep sessions,
endpoint rules, backoff, HTTP parsing, fingerprint pinning) and
`crates/nexus-net/tests/agent_e2e.rs`: the real coordinator on
`127.0.0.1` with a temp folder, two owner invites, two agents' sync loop
without the adapter; each ends up with the other (key, virtual IP,
endpoint), then the two engines handshake over real UDP sockets on
localhost and carry a ping. `tests/relay_e2e.rs`: two owner devices
whose advertised endpoints swallow every datagram try direct first,
both move to the relay, handshake through the real coordinator and
carry a ping each way; the next sync records `relay` for `status`; a
guest with ports on the PC is refused (`not allowed`) towards the
laptop and reaches the PC; a replaced relay connection reconnects with
backoff. `agent_e2e` also checks that an owner device gets the server
status after a sync, `relay_e2e` that a guest does not, and a unit test
picks the outside evidence from an engine status. Unit tests cover the frame codec (`nexus-core`), the path
state machine and the engine on the relay (switch, probe back, failed
probe, relayed packets only from the peer's own device).
`tests/filter_e2e.rs` checks the guest port filter (below).
`cargo test -p nexus-app` covers the command
line, the data folder files, the config upgrade on load and every text
in en and es.

#### Guest port filter (P2-01)

The coordinator's peers list is not the only guard: every device's
engine filters packets per peer (`nexus_net::filter`), so a guest with
a tunnel to the PC still reaches only its ports (CLAUDE.md rule 3).

- **Owner device, from a guest** (after decryption, direct or relayed,
  before the adapter): only IPv4 TCP/UDP to this device's virtual IP on
  a port in `role.access[this device id]`, or replies to a flow this
  device opened towards the guest (TCP, UDP, ICMP echo reply to our own
  ping). Dropped: other ports, ICMP the guest starts (and ICMP errors),
  IPv4 fragments, IPv6, broadcast/multicast, other destinations,
  malformed packets. To the guest: not limited (owners may reach guests).
- **Guest device, to an owner** (from the adapter, before encryption;
  defence in depth): only TCP/UDP to that owner's virtual IP on a port in
  its `reach`, or replies to a flow the owner opened. From owners: not
  limited.
- **Owner to owner** and static test-config peers (section 6.1): no
  filter.
- **Before the first sync** (P3-05) the cached peers of `peers.json` get
  the rules of the last sync from their stored `role` and `reach`
  (`agent::cached_policy`, the same `Policy::from_peers` a sync uses), so
  after a restart without the coordinator a guest still reaches its
  ports and nothing else, and owners reach each other. This device's own
  role is not stored: a cached `all` counts as seen by an owner, any
  `ports` as seen by a guest (a guest never gets `all`; if one did, it
  would get nothing out). A peer cached without `role` or `reach` (a
  file from before P3-05) and any device not in the cache may only
  answer flows this device opened (fail closed) until the first sync.
- **Live**: the agent hands the engine new rules (`Policy::from_peers`)
  at every sync, before applying peer changes, under the same lock. A
  removed port applies to the next packet; flows a guest opened are never
  tracked, so they stop at once.
- **Flows** this device opens towards a filtered peer are tracked by
  5-tuple: TCP opens with a SYN (60 s until answered, 2 h 5 min idle once
  answered, 30 s after FIN/RST), UDP 180 s idle, ICMP echo 30 s. A packet
  from a port the peer may reach anyway (an answer to its own allowed
  traffic) opens nothing. At most 4096 flows: expired ones go first, then
  the one idle longest. Flows of a removed peer are forgotten.
- **Counters**: `DropCounts::filtered` (total, in the status line) and
  `Engine::filter_drops()` (inbound/outbound per peer) for the app to
  show later. Packet contents are never logged.

Tests: unit tests in `filter` (parser: options, truncation, bad lengths,
fragments, random input; policy per direction and per device, live
update; flow tracker: replies, timeouts, table bound) and in `engine`
(direct and relayed). `tests/filter_e2e.rs`: the real coordinator, PC
and laptop (owners) and a guest with 25565 on the PC over UDP on
localhost. The guest's SYN to PC:25565 arrives; 445 and 3389 are stopped
by the guest itself and, with the guest's filter off, by the PC; nothing
reaches the laptop (no route, and a tunnel the guest builds itself is
filtered by the laptop); the PC opens a TCP flow and pings the guest and
gets the answers; after the PC's access for the guest is removed,
25565 is dropped too; PC to laptop is untouched. A second test restarts
the PC from its cached peers (through JSON, like `peers.json`) with a
coordinator nobody answers: before any sync it delivers the guest's
25565, drops 3389 and still reaches the guest. Unit tests in `agent`
check the cached rules for an owner and a guest device and that a
`peers.json` entry without `role`/`reach` loads and stays closed.

### `nexus-app` window, tray icon and service (P1-07)

```
ArcadiaNexus.exe                    # the window; on a PC without a device, "Join a network" (P2-05, below)
ArcadiaNexus.exe window [--data-dir DIR] [--lang en|es]   # always the normal window
ArcadiaNexus.exe service install    # administrator; registers it (starts with Windows)
ArcadiaNexus.exe service start|stop|uninstall   # administrator
```

- **Service** `ArcadiaNexus` ("Arcadia Nexus"): automatic start, runs as
  LocalSystem, restarts after a failure (10 s, 30 s, 60 s). It runs the
  same agent loop as `run` with the data folder (and `--data-dir`, if
  given at install) it was installed with, and writes its lines to
  `agent.log` in the data folder (moved to `agent.log.old` past 1 MB).
  `install` prints the command line the service will run; on a data
  folder with no device yet it adds that `join` must run first. Every
  `service` command needs an administrator terminal and says so in a
  sentence (en/es) otherwise, as it does for the other Windows errors
  (already installed, not installed, already running, not running,
  being removed). Stop is answered at once (the process exits; the
  adapter goes away with it).
- **`status.json`** (data folder, format 1): written by the agent after
  every sync and every engine status (`run` and the service). Public data
  only: this device (id, name, virtual IP, role), the coordinator
  (address, reachable, last success and attempt), the server block
  (owner devices only, from `/v1/server`, P1-06: `duckdns_name`,
  `public_ip`, `duckdns` {`result`, `checked`}, `tcp` and `udp`
  {`port`, `state` open/closed/unknown, `checked`, `via`}, plus the
  summary `ports_open`, `ports_total` (2) and `checked` (the oldest known
  check); `null` on guests and before the first answer, and the window
  hides it; files without `tcp`/`udp` still read) and per peer: id, name, virtual
  IP, role (owner, or guest with ports) and `reach` (what this device
  may use on it, P3-06), both from every sync (`KnownPeer`; `null` in
  files from before P3-06; this device's own role comes from an extra
  `/v1/peers` read when missing or older than 10 min), endpoint, `path`
  (`direct`/`relay` from the engine while the last handshake is under
  180 s old, else `null`), last handshake, bytes sent and received,
  `latency_ms` (`null`: not measured yet). The file is rewritten in place
  and `icacls` grants `Users` read once per run, so the window (running
  as the user) can read it while `device.toml` stays locked. With no
  write for 120 s the window says the service is stopped.
- **Window** (eframe/egui, glow renderer, no Windows frame: own 36 px
  title bar, drag to move, double click to maximize, resize at the
  edges): left navigation (Devices, Minecraft, Files, Remote screen,
  Invites, Settings) with the status band at its bottom (service and
  coordinator state; on owner devices "Server active", the DuckDNS name
  and public IP, a DuckDNS problem if any, and "2 ports open, checked 5
  min ago", or one line per port when not all are known open: "TCP 8443
  open/closed, checked ...", "UDP 41641 ..."; unknown parts are hidden,
  and a closed TCP port turns the dot to a warning);
  Devices lists "Your devices" (this device first) and "Guests" (or
  "Shared with you" on a guest's device) with virtual IP, path and
  latency or last seen; the detail panel shows connection (path,
  latency, transferred, encryption) and device cards and "Copy IP".
  Remote screen shows "Coming in phase N"; Minecraft (P2-06) and Files
  (P3-03, P3-04) are below.
  The window reads `status.json` every 2 s and never writes the agent's
  files. Starting the exe again brings the running window forward (one
  window per Windows session). Started by a double click, it closes its
  own console window.
- **Invites** (P2-04, owner devices only): the nav item and the
  Devices "Invite" button appear only when this device is an owner
  (role from `status.json`; with no role there, the window asks the
  coordinator once). Middle column: "Pending" lists each unused invite
  (for a friend with its ports per device, or for an own device) with
  the time left of its 24 h, updated live, and "Revoke"
  (`DELETE /v1/invites/{id}`); used, expired and revoked invites are
  left out. "Invited people" lists guest devices with virtual IP and,
  per owner device, a chip for each of their ports ("no access" when
  they have none there). Clicking a chip asks in the row to take away
  only that port and says what the person keeps; "+ Other port" gives
  one more (P3-06, `PUT /v1/devices/{id}/access`). The call replaces a
  guest's whole access, so `invite_worker::change_port` reads the
  guest's current ports right before it and changes just the one; a
  guest or port that is gone only refreshes the lists. The last port on
  every device cannot be taken away (the coordinator refuses an empty
  access): the row says so and offers "Remove from network" instead.
  "Remove" asks for confirmation in the row, then removes the whole
  device (`DELETE /v1/devices/{id}`). Right column, "New
  invite": a friend (per owner device, this one first, port chips: a
  Minecraft 25565 chip, on for this device only, and "+ Other port";
  ports 1-65535, at most 32 per device as the coordinator allows, at
  least one in all) or a device of mine (full access). "Create code"
  calls `POST /v1/invites`; the `nexus1:` code then shows in that card
  only (monospace, selectable, "Copy code", "Expires in 24 h · works
  only once"); the form stays locked until "New" and the card goes
  when the invite stops being pending. The code lives only in memory:
  never logged, never written to disk (`Created`'s `Debug` hides it).
  Coordinator errors (`no_public_address` with the `address set`
  command, `invalid_access`, `not_a_guest`, `forbidden`, network,
  certificate, a coordinator older than 0.2.0 that cannot change ports,
  unknown device, used invite, last owner, ...) are en/es sentences,
  never raw codes. The window reads `device.toml` (id, secret) and
  `config.toml` (coordinator, fingerprint) from the data folder as the
  signed-in user, without writing them and without IPC to the service:
  `device.toml` is readable by the account that ran `join`,
  administrators and SYSTEM, so another Windows account gets "This
  window cannot read this device's identity"; a device that has not
  joined, or a damaged file, gets its own notice. Every call runs on a
  background thread (`invite_worker`) and is followed by a refresh; the
  lists also refresh when the screen opens and every 30 s while it is
  open.
- **Minecraft** (P2-06, owner devices only, like Invites): finds the
  server by pinging (`nexus_ports::ping`, 3 s timeouts) port 25565 on
  `127.0.0.1` for this device, then on the virtual IP of every other
  owner device (by name); the first that answers is the host. The
  status card shows "Online on <device>", version (with the mod loader:
  "1.21.1 NeoForge"; "(modded)" when unknown) · port · answer time, the
  MOTD and "players online / max"; while no answer is in it says
  "Looking for the server...", and with none "Server offline" with
  a hint and one line per device with the reason (refused, timed out,
  network, unresolved, not a Minecraft answer). Clicking the card asks
  again at once. Side cards: "Playing now" (chips from the server's
  player sample, "+N more", or why nobody is listed) and "Address for
  your guests" (`<host VIP>:25565`, "Copy"). "Who has access" lists the
  guest devices that may reach that port on the host (from the
  Invites lists, else `status.json`), each with "Remove access" behind a
  confirmation in the row: only 25565 on the host goes and the row
  lists what the person keeps; when it is their last port anywhere it
  offers "Remove from network", which removes the device as Invites'
  "Remove" does (P3-06); "Your devices: full access" closes the list. "Invite to
  play" opens Invites with a friend invite for the host on 25565.
- **Guest view** (P2-06): on a guest device (role guest in
  `status.json`, or from the coordinator when the file has none) the
  window is only this view, 900 x 620, no navigation, no maximize.
  Header: "Connected to <owner device>'s network · guest access" (the
  device name when only one owner device is reachable, else a neutral
  line), "Settings" (the normal Settings with "Back") and "Leave the
  network". One server card per port the guest may reach (each peer's
  `reach` in `status.json`, refreshed at every sync; without it, this
  device's own role; 25565 first, any other reachable port is pinged
  too): online/offline, players,
  MOTD, version ("use the same one in your Minecraft"), the address
  `<owner VIP>:<port>` large with "Copy address", "Playing now", or the
  offline reason and "Check now". Right column: "How to join"
  (Multiplayer › Add server › paste) and a note that only that port of
  that device is reachable. "Leave the network" asks first; on an
  installed copy it runs the P2-05 uninstall with "Also delete" on (the
  device's identity goes; it stays listed on the coordinator until the
  owner removes it), else it explains how to leave. Pings run on a
  background thread (`mc_worker`, one round at a time, all addresses in
  parallel) every 10 s while a Minecraft view is visible and the window
  is not hidden or minimized.
- **Tray icon**: click opens the window; menu: Open, a status line,
  "Close the window" (the service keeps the network running). Closing
  the window (X) only hides it to the tray.
- **Settings**: theme (applies at once) and language (Same as Windows,
  English, Español), stored per Windows user in
  `%APPDATA%\Arcadia Nexus\config.toml` (same `nexus_core::config`
  format, `defaults_version` 3 adds `theme` and `language`; the service's
  data folder is not writable by a user). Language order: `--lang`, else
  `ARCADIA_NEXUS_LANG`, else the saved language, else the system locale.
- **Themes**: Oro arcano (default; #17131f / #e2b33c, Cinzel titles,
  Inter text), Grafito (#121518 / #5aa9e6, Space Grotesk titles, Inter
  text), Claro (white / #e23d12, Sofia Sans Condensed titles, Instrument
  Sans text). Colours, sizes, spacing and radii come from the mockups
  (`theme.rs`). Every text/background pair keeps WCAG contrast of at
  least 4.5:1 (unit test); for that Claro's filled buttons use #d6390f
  and its accent text #c4340d (#e23d12 with white text is 4.28:1), and
  #e23d12 stays for decoration.
- **Fonts** (bundled, `crates/nexus-app/assets/fonts/`): variable TTFs
  from the official google/fonts repository (`ofl/<family>/`), each
  under the SIL Open Font License 1.1 with its `OFL-<Name>.txt` next to
  it: `Cinzel-Variable.ttf`, `Inter-Variable.ttf`,
  `SpaceGrotesk-Variable.ttf`, `SofiaSansCondensed-Variable.ttf`,
  `InstrumentSans-Variable.ttf`. `build.rs` embeds the files present
  with `include_bytes!`. Weights are set on the `wght` axis (titles
  700, text 400, semibold 600). These are the only fonts: eframe's
  `default_fonts` feature is off (egui's default fonts include
  Ubuntu-Light under the Ubuntu Font Licence, not on CLAUDE.md's list).
  Every family (body, semibold, titles, and egui's monospace, which uses
  the body face) lists the theme face and then Inter for any glyph the
  face lacks; a unit test checks that every character of the window's
  en/es texts, plus "…", "·", "≈", arrows and the no-break space, has a
  glyph in every family of every theme. Icons and title-bar buttons are
  drawn shapes, not glyphs.

Modules: `theme` (tokens, WCAG contrast), `fonts`, `icons` (the
mockups' line icons, rasterized for the window and tray icons),
`status` (file format, `Tracker`), `view` (pure view models and texts
for the list, detail panel, status band and tray), `invites_view`
(pure: time left, port chips and the new-invite form, the Pending and
Invited people rows, error and notice texts), `invite_worker` (reads
the device and coordinator settings, calls the coordinator on a
background thread, answers over a channel), `minecraft_view` (pure:
guest targets from `status.json` or the peers list, owner host
candidates and choice, guest-view decision, version/MOTD/players/offline
texts, who-has-access rows), `mc_worker` (pings on a background
thread), `gui` (`mod`: app state; `screens`; `invites`: the Invites
screen; `minecraft`: the owner Minecraft screen; `guest`: the guest
view; `paint`), `tray`, `service`,
`platform` (single instance, console). Tests: theme contrast for every
pair (including the Invites danger buttons, chips and code box), mockup
colours, fonts on the `wght` axis, status file round trip and tracker
(including the server block), view models on the mockup network (owner
and guest) and the band with the server status, config upgrade
2 -> 3, CLI (`window`, `service ...`), service error texts; for
Invites: time-left wording, port parsing (1-65535, digits only) and the
32-per-device limit, the form's role and summary, the Pending and
Invited people rows on the mockup network in en and es, expiry, nav
visibility, every coordinator error and file problem to its en/es text
(no raw codes), reading the settings without rewriting an old config,
an unreachable coordinator giving a network message, the code never
showing in `Debug`, and a guest's access after removing or adding one
port (others kept, last port, already gone, refused calls) with its
confirmation texts; for Minecraft: guest cards from status and peers
(sorting, 25565 first, full reach, `reach` over an older role), the guest-view decision, host
candidates and choice, version with mod loader, MOTD, players and
"+N more", every offline reason in en and es, who-has-access rows, and
the pinger against a fake server and a closed port. Not covered by
tests: the window itself, the tray and the service under Windows
(section 6.4), the Invites screen against a real network (section 6.6),
the Minecraft screens against a real server and guest (section 6.8).

### `nexus-app` friend installer (P2-05)

One `ArcadiaNexus.exe` that a friend downloads, runs, pastes an invite
code into, and is joined, with a single administrator prompt.

- **First run** (`install::decide`, pure): started with no arguments at
  all, the exe looks at the data folder (`device.toml` exists?),
  `%ProgramFiles%\Arcadia Nexus\ArcadiaNexus.exe` and the service:

  | This PC | Opens |
  |---------|-------|
  | any arguments, or this is the installed copy | the normal window (or the command) |
  | no device | "Join a network" (mockup `Unirme`, 560 x 660) |
  | device + installed copy, this file not newer | starts the installed copy |
  | device + installed copy, this file newer (`version` of the installed copy, compared part by part) | "Update Arcadia Nexus": Update / Open the installed app |
  | device, nothing installed, no service | "Install Arcadia Nexus" (after an uninstall that kept the data): Install / Open without installing |
  | device, nothing installed, a service (Greg's deploy folder) | the normal window |

  `ArcadiaNexus.exe window` always opens the normal window.
- **The window**: the code field checks the code as it is typed
  (`nexus_core::invite`): "Valid code · network at <host>" with a green
  border, or what is wrong (not a code, other version, cut off, extra
  characters, damaged); the code is never echoed or logged. "Name of this
  computer" starts with the computer name and follows `join --name`'s
  rule (1 to 64 characters, no control characters). The note says that
  Windows asks for administrator permission once and what to pick on
  SmartScreen. Uses the user's theme (default Oro arcano) and language.
- **Handover**: "Join and install" writes the code and the name to
  `%TEMP%\ArcadiaNexus-join-<pid>-<n>.toml`: created empty, limited with
  `icacls` to this user, Administrators and SYSTEM (`store::restrict_access`,
  as `device.toml`), then filled. An empty
  `%TEMP%\ArcadiaNexus-result-<pid>-<n>.json` receives the progress. The
  exe starts itself elevated (`ShellExecuteExW`, verb `runas`, hidden) as
  `ArcadiaNexus.exe install-elevated --handover <file> --result <file>
  --lang es`: the code is never on a command line. The elevated step
  reads and deletes the handover file first; the window deletes both
  files when the step ends, and the handover file at once when the
  prompt is refused (nothing is left behind). The elevated step only
  touches files named like these.
- **Install plan** (`install::install_plan`, pure; every step can be
  repeated, so "Try again" continues where it stopped):
  1. no `wintun.dll` anywhere (not embedded, none next to the exe, none
     installed): stop before joining, "this copy was built without
     wintun.dll";
  2. join with the code: the same function as `join --code`
     (`main::join_device`), same data folder
     (`%ProgramData%\Arcadia Nexus\Agent`) and ACLs; skipped when the
     device exists. A refused invite removes a data folder this step
     created;
  3. stop the service if it runs (updates);
  4. copy the exe to `%ProgramFiles%\Arcadia Nexus\ArcadiaNexus.exe` (an
     exe in use is renamed to `ArcadiaNexus.exe.old`, deleted at the next
     restart);
  5. `wintun.dll` next to it: the embedded bytes written unchanged and
     their SHA-256 checked against the one recorded at build time (an
     identical file is kept), or a `wintun.dll` found next to the
     downloaded exe copied;
  6. `ArcadiaNexus.exe service install` and `service start`, run from the
     installed copy so the service points at Program Files (an update of
     an existing service adds the firewall rule instead, P3-03);
  7. Start menu shortcut for all users
     (`%ProgramData%\Microsoft\Windows\Start Menu\Programs\Arcadia Nexus.lnk`,
     made by a hidden `powershell.exe` with `WScript.Shell`; a failure
     here does not fail the install).
  The window shows each stage, then starts the installed copy as the
  user (not elevated) and closes. Failures, in en/es: prompt refused,
  invite used/expired/revoked/unknown (no "Try again": a new code is
  needed), coordinator unreachable (with the detail), other certificate,
  name refused, no `wintun.dll`, anything else with its detail.
- **Uninstall** (Settings, only in the installed copy; elsewhere it says
  where the installed copy would be): a confirmation with "Also delete
  this computer's network identity" (off by default: kept, a reinstall
  reconnects without a new code), then one prompt for
  `ArcadiaNexus.exe uninstall-elevated [--delete-data] --result <file>`:
  stop and delete the service (the wintun adapter goes away with the
  service's process; nexus-net has no separate "remove adapter"), delete
  the shortcut, `wintun.dll` and a leftover `.old`, the data folder when
  asked (and `%ProgramData%\Arcadia Nexus` when empty), then the exe and
  its folder. **The running exe cannot delete itself**: it is marked for
  deletion at the next restart (`MoveFileExW` with
  `MOVEFILE_DELAY_UNTIL_REBOOT`, file first, then the folder), and a
  short-lived hidden `powershell.exe` retries deleting it every 0.5 s for
  up to 60 s and then removes the folder; the window closes 4 s after
  success so that can happen. Window settings in `%APPDATA%\Arcadia Nexus`
  stay. The device stays on the coordinator's list until the owner
  removes it (`devices remove`).
- **Embedded `wintun.dll`** (CLAUDE.md exception, Greg 2026-12-07): see
  section 6, "Embedding wintun.dll". `install::WINTUN` holds the bytes
  and their SHA-256; Settings → About shows the hash or "No wintun.dll
  built into this copy".

Modules: `install` (pure: paths, first-run decision, version
comparison, code-field state, handover/result names and format, internal
command lines and Windows quoting, install and uninstall plans,
PowerShell helpers, progress format, failure kinds), `install::exec`
(I/O), `install::elevate` (Win32: `ShellExecuteExW`, `MoveFileExW`),
`gui::join` (the window), `gui::uninstall` (the Settings section). Texts:
`join.*`, `uninstall.*`, `settings.about.wintun*`. Tests: every pure part
above, plus the handover file being created, limited, read back and
removed. Not covered by tests: elevation, the copy, the service, the
shortcut and the uninstall on a real PC (section 6.7).

### `nexus-files` file service (P3-01)

Shared folders live on the device that shares them. Only Greg's own
(owner) devices may use them; guests cannot even connect. Library only:
P3-03 runs the server inside the agent service and edits the share list,
the client is in the next section.

**Who may connect.** The server listens on TCP **41642** bound to the
device's **virtual IP** (`start` refuses any address outside
100.64.0.0/16, except loopback for tests), so it is reachable
only inside the WireGuard tunnel, which binds each source virtual IP to a
peer's key. A connection is accepted only if its source IP is in the
`AllowedCallers` handle; the agent fills it at every sync with
`nexus_core::files::allowed_callers(me, peers)`: every **owner** peer,
never this device's own IP, nothing at all when this device is a guest.
Everyone else (guests, unknown addresses, this device itself, IPv6) is
disconnected before any byte is read. Every request, and every 64 KiB of
a running transfer, checks the set, the share and the server again: a
removed device, a removed or changed share, or a stopped server cuts
even a long download at once. (The
guest port filter, P2-01, also drops 41642 from guests.)

**Shares** (`shares.toml` in the agent data folder; its ACL and the
Files screen: P3-03, below):

```toml
defaults_version = 1

[[shares]]
id = "fotos"            # 1..=32 of a-z 0-9 - _ ; used on the wire
name = "Fotos"          # shown to other devices
path = 'D:\Fotos'       # never leaves this device
read_only = true        # default (CLAUDE.md rule 3)
```

`nexus_core::files::parse_shares` upgrades any version (unknown keys
kept, missing `read_only` = read-only, wrong types reset, entries without
a valid id or path or with a repeated id left out and listed in
`dropped`); `nexus_files::shares_file::{load, save}` read it (rewriting it
when upgraded, unless entries were left out: then the file stays as it
is, so P3-03 must show `dropped` before saving over it) and write it
atomically. The running server takes the list
through a `SharedShares` handle.

**Protocol** (version 1, `nexus_core::files`; no HTTP: a blocking server
with a thread per connection, like the agent, and nothing to parse but
small JSON frames):

1. Client sends the 4 bytes `NXF1`; server answers `NXF1`.
2. Then requests one at a time. Every message is a frame: 4-byte
   big-endian length + JSON. Requests at most 16 KiB, answers at most
   4 MiB.
3. Request: `{"op": "<op>", "share": "<id>", ...}`. Answer:
   `{"ok": {"kind": "<kind>", ...}}` or
   `{"error": {"code": "<code>", "message": "<for developers>"}}`.

| `op` | Fields | Answer `kind` | Write? |
|------|--------|---------------|--------|
| `shares` | - | `shares` {`protocol`, `shares`: [{`id`, `name`, `read_only`}]} | |
| `list` | `path`, `start` (0), `limit` (≤ 1000) | `entries` {`path`, `total`, `start`, `entries`: [{`name`, `kind` file/dir, `size`, `modified`, `hidden`}]} sorted by name ignoring case | |
| `stat` | `path` | `entry` {`entry`} | |
| `hash` | `path` | `hash` {`size`, `sha256`} | |
| `read` | `path`, `offset` (0), `length` (to the end) | `data` {`offset`, `length`, `size`, `modified`} **then `length` raw bytes** | |
| `upload_status` | `path` | `upload_status` {`partial`} bytes already held | yes |
| `write` | `path`, `offset`, `length`, `finish`, `overwrite`, `sha256` | `ready` {`offset`}; **client sends `length` raw bytes**; then `written` {`size`, `finished`, `sha256`} | yes |
| `upload_cancel` | `path` | `done` | yes |
| `mkdir` | `path` (parent must exist) | `done` | yes |
| `rename` | `path`, `name` (same folder) | `done` | yes |
| `move` | `from`, `to` (same share, target must not exist) | `done` | yes |
| `delete` | `path` | `deleted` {`trash_id`} | yes |
| `trash_list` | `start` (0), `limit` (≤ 1000) | `trash` {`total`, `start`, `items`: [{`id`, `path`, `kind`, `size`, `deleted_at`, `expires_at`, `deleted_by`: {`device_id`, `name`}}]} newest first | |
| `trash_restore` | `id`, `to` (optional other path) | `restored` {`path`} | yes |
| `trash_purge` | `id` (none: empty the trash) | `purged` {`count`} | yes |

Error codes: `bad_request`, `invalid_path`, `unknown_share`,
`share_missing`, `not_found`, `already_exists`, `not_a_directory`,
`is_a_directory`, `read_only`, `link_refused`, `offset_mismatch`,
`hash_mismatch`, `busy`, `rate_limited`, `too_large`, `protected`, `io`.
After an error the connection stays usable, except when the stream can
no longer be kept in step (a bad frame length, a failure in the middle of
raw bytes): then the server closes it. A read-only share answers
`read_only` to every request marked "Write?" above.

**Uploads and resume.** Bytes go to a hidden partial file
`.<name>.nexus-part` in the target folder (same volume, so the final
rename is atomic), appended as they arrive: a cut connection keeps what
arrived. The client asks `upload_status` and sends a `write` at that
`offset` (`offset` 0 starts again; any other offset must equal the
partial size, else `offset_mismatch`). With `finish` the server hashes
the whole partial file, compares it with `sha256` if given (a mismatch
drops the partial file: `hash_mismatch`), and renames it over the target
(only with `overwrite` if the target exists; without it a finishing
`write` is refused before any byte is sent). `written` and `hash` answers
come only after the whole file was read: clients need a long timeout
there for big files. One upload per path at a
time (`busy`). Names ending in `.nexus-part` are never listed nor
accepted. An abandoned partial file stays until the same upload restarts
or is cancelled. A name over 243 UTF-16 units leaves no room for the
suffix and cannot be uploaded directly (`io`).

**Paths** (`RelPath::parse`): relative to the share, `/` or `\`, `""`
for the share's folder. Refused: a leading separator (absolute, UNC,
`\\?\`, `\\.\`), `..` and `.`, any `:` (drive letters, alternate data
streams), `<>"|?*`, control characters, reserved device names (CON, PRN,
AUX, NUL, CONIN$, CONOUT$, COM0-9, LPT0-9, COM¹²³/LPT¹²³, with any
extension or trailing spaces before it), names ending in `.` or space,
names over 255 UTF-16 units, paths over 1024 units or 64 levels.
Then, on disk, every component is checked: a symbolic link, junction or
mount point anywhere refuses the request (`link_refused`; `std` reports
these name-surrogate reparse points as links on Windows), and the path
as resolved by the OS must still be inside the share's (resolved)
folder. Other reparse points (OneDrive placeholders, deduplicated files)
do not redirect names and are served. Links are not listed. A share's
own folder may itself be a junction. Files are only reached through
these checks; a local user who swaps a folder for a junction between the
check and the open is out of scope (that needs local write access).

**Protected folders.** `ServerOptions::protected` (always the agent data
folder, which holds `device.toml`) and the trash are never listed or
served, and a folder containing them cannot be deleted, moved or
renamed (`protected`), even if Greg shares `C:\`.

**Trash (decision P3-01).** Deleted items go to an app trash per share,
`<agent data>\trash\<share id>\<id>` plus `<id>.json` (original path,
kind, size, when, the deleting device's id and name), outside the shared
folder, so it never shows in listings. Not the Windows Recycle Bin: the
service runs as SYSTEM, whose recycle bin (`$Recycle.Bin\S-1-5-18`) Greg
never sees in Explorer, and putting items into Greg's own bin would mean
impersonating his logon session, which does not exist when he is logged
off. Items are restored to their path (missing parent folders are made
again) or to `to`; an existing entry there gives `already_exists` (the
app then offers "<name> (restored)" with its own localised text). A
restore never goes outside the share (`to` is a checked `RelPath`). Items
older than 30 days are purged when the server starts and every hour (also
those of removed shares), and on `trash_list`. The trash follows the share
id: a new share that reuses an id sees the old share's trash. Moving into the trash is a rename on the same volume; when
the share is on another drive than the agent data folder it is a copy and
then a delete (made under a partial name and renamed when complete; links
inside a copied folder are left out, never followed), so deleting a big folder on another drive takes time and
space on the system drive.

**Limits** (`Limits::default()`): 32 connections in all, 8 per caller,
4 transfers (`read`, `write`, `hash`) per caller at once (`busy`), 50
requests per second per caller with bursts of 200 (`rate_limited`; the
budget survives reconnecting), 10 s to send the greeting, 120 s idle
between requests, 30 s without progress inside a transfer. Over the
connection limit the server greets, answers the first request `busy` and
closes.

**Logs.** `ServerEvent`s go to a `Notify` callback: listening, refused
callers (IP and reason), connection errors, failed requests (op and error
code), purges; `Request` events (caller, op, share id, relative path) are
debug level (`is_debug()`). No file contents or local paths, ever.

Modules: `server` (accept loop, handles, limits, events), `fsops`
(share-confined operations, trash), `wire` (frames on a stream),
`limits` (counters, token bucket), `shares_file`. Tests: path rules
(traversal, ADS, drive letters, UNC and `\\?\`, device names, trailing
dot/space, lengths), frames and JSON shapes, `shares.toml` upgrade from
version 0, limits; on a temp folder: list/stat/read ranges/hash, upload
with resume and SHA-256 check, mkdir/rename/move, delete/restore/purge
and 30-day expiry, a move between volumes (a real one when the temp
folder and the repo are on different drives), a junction (`mklink /J`) out of the share refused for
every operation, protected folders. `tests/server.rs` runs the server
on 127.0.0.1 with test clients bound to 127.0.0.2 (owner laptop),
127.0.0.3 (guest) and 127.0.0.4 (unknown): owner served, guest, unknown
and own address refused, a caller removed while connected cut off,
read-only refuses every write, a 1.5 MB download in three ranges and an
upload cut after 400 KB then resumed both match the SHA-256, concurrent
upload `busy`, rename/move/mkdir, delete, restore and purge with the
deleting device recorded, a running download cut by removing the share or
the caller or by stopping the server, bad paths and frames, connection, rate and idle
limits. Not covered: the real virtual IP and tunnel, multi-GB files,
file symlinks when Windows refuses to create
them (needs Developer Mode; the test says SKIPPED), OneDrive folders.

### `nexus-files` file client and transfer queue (P3-02)

The other side of the file service: what the explorer (P3-04) uses. No
window code here, and no texts: errors are codes with a stable
`as_str()` name for the i18n keys.

**`FileClient`** (module `client`): blocking calls for every request of
the protocol, one device per client. Use it from a background thread
(like the window's coordinator calls).

```rust
let mut c = FileClient::new(
    SocketAddrV4::new(virtual_ip, files::DEFAULT_PORT),
    ClientOptions { local_ip: Some(my_virtual_ip), ..Default::default() },
);
let shares = c.shares()?;
let entries = c.list_all("fotos", "2026")?;   // or list(share, path, start, limit)
let id = c.delete("fotos", "2026/x.jpg")?;    // trash id
```

- It connects at the first request, keeps the connection and connects
  again by itself when the server closed an idle one. A `rate_limited`
  request is repeated after 250 ms (up to 20 times).
- Set `local_ip` to this device's virtual IP: without the tunnel the
  connection then fails instead of going out to whoever holds
  `100.64.0.x` on the network around (carrier NAT uses that range).
- `cancel_token().cancel()`, from any thread, ends a waiting call at once
  (only a connection attempt runs to its 10 s timeout); give the client a
  new token with `set_cancel_token` to go on. Timeouts: connect 10 s,
  answers and pauses inside a stream 30 s, `hash`, the end of an upload,
  delete, restore and purge 2 h (the server reads or copies whole files);
  TCP keepalive ends those after about a minute and a half if the device
  is gone.
- `ClientError`: `Server { code, message }` (`message` only for logs),
  `Network(Connect | NotAccepted | TimedOut | Closed)`,
  `Protocol(Greeting | BadFrame | Unexpected | BadName |
  TooManyEntries)`, `InvalidPath`, `Local(..)`, `SourceTooShort`,
  `Cancelled`. `NotAccepted` means the device closed the connection
  before greeting: this device is not in its list of owners (yet).
- The server is not trusted: frames over `MAX_RESPONSE_FRAME`, listings
  over 100 000 entries, names, paths and ids that break the protocol's
  rules, and lengths that do not fit are `Protocol` errors. No name
  reaches a local path unchecked.

**`TransferManager`** (module `transfer`): the queue. Every method
returns at once; the work happens in threads.

```rust
let transfers = TransferManager::start(ManagerOptions { client, ..Default::default() },
    Arc::new(move |_event| ctx.request_repaint()))?;
let id = transfers.download(Download { device, share, path, kind, into, conflict })?;
let id = transfers.upload(Upload { device, share, into, local, conflict })?;
for t in transfers.snapshot() { /* TransferView: state, done, total, speed, time_left... */ }
transfers.pause(id); // resume, cancel, retry, resolve, remove, remove_finished, pause_all, resume_all
```

- States: `Queued`, `Running`, `Verifying`, `Paused`, `Retrying(code)`
  (with `retry_in`), `Done` (`skipped` if nothing was done),
  `Failed(code)`, `Cancelled`. A command changes the state at once; the
  worker stops a moment later and its slot is free then.
- A folder is one entry with the totals of its files (`files`,
  `children(id)`); commands on it act on all its files. Its folders are
  created first, also the empty ones. `left_out` counts what could not be
  included (links, names the protocol does not allow, unreadable
  folders). At most 100 000 entries.
- `Conflict` says what to do when the target exists, here or on the
  server: `Ask` (fails with `AlreadyExists`; ask, then
  `resolve(id, choice)`, on a folder for all its files at once),
  `Replace`, `KeepBoth` (`photo (2).jpg`; a folder gets a new name as a
  whole), `Skip`. Folders are merged otherwise. The last look is atomic:
  a file that appears during the transfer is not replaced either.
- Downloads go to a hidden `.<name>.nexus-part` next to the target, are
  flushed, compared with the server's `hash` and renamed. They go on
  after a cut by range, after checking that size and time of the remote
  file are the same; otherwise they start again. A mismatch removes the
  partial: `HashMismatch`.
- Uploads go on from `upload_status` (also after closing the app), hash
  the local file while sending, check that its size and time did not
  change, and finish with an empty `write` that carries the SHA-256. On
  `hash_mismatch` they start from 0 once. If the answer to that last
  request is lost, the next try recognises its own file by its hash.
- A file that keeps changing is started again 3 times
  (`RemoteChanging`, `LocalChanging`).
- Network errors: 1, 2, 4... 30 s, for ever if the device cannot be
  reached; ten failures in a row that connected but moved nothing are
  final. The pause holds the whole device, so a long queue does not fail
  file by file. `busy` is retried too.
- 2 transfers per device at once, one connection each.
- Cancel (and removing a failed transfer) deletes the local partial and
  calls `upload_cancel`, for about a minute if the device cannot be
  reached; after that the server's hidden partial stays until the same
  upload is made again. Cancelling in the last moment of an upload may
  come too late: then the file is there.
- The callback gets `TransferEvent::Changed(view)` at every new state and
  at most 5 times per second for progress, `Removed(id)`; it runs on the
  queue's thread, so it should only wake the window.
- The queue lives as long as the `TransferManager`. Dropping it stops
  everything (it may take up to 3 s if a worker is just connecting) and
  removes local partials. After a crash a hidden partial can stay; the
  same download overwrites it.

Two Windows findings, for whoever writes socket code here: `shutdown`
from another thread does not wake a blocked `recv` or `send`
(`CancelIoEx` does), and on a `try_clone` of a socket that connected with
a timeout it sometimes fails with "not connected" (share the stream in an
`Arc` instead).

The server changed in one point: after an error answer in the middle of
an upload (disk full) or to an unreadable frame, it reads on for up to
2 s before it closes. Closing with unread bytes reset the connection, and
the client lost the reason.

Tests: `transfer/machine_tests.rs` (every transition with a made-up
clock), `speed`, `local`; `tests/client.rs` (every request on the real
server, cancel, hostile servers); `tests/transfers.rs` (the queue through
a TCP proxy that cuts, holds or corrupts at an exact byte: resume with
bytes counted, changed files, mismatches, folders, conflicts, cancel,
closing, hostile servers). Not covered: a real tunnel, files of several
GB, a full disk, two drives.

### `nexus-app` shared folders: service and screen (P3-03)

The agent (service or `run`) runs the `nexus-files` server, and the
window's **Files** screen (owner devices only) edits what it shares. The
code is in `crates/nexus-app/src/files/`, the screen in `gui/files.rs`.

**Service** (`files::service`, its own thread). It opens TCP 41642 on the
virtual IP once the adapter is up and only while this device is an owner;
a failed bind is tried again every 3 s, and nothing here stops the agent.
Every sync sets `AllowedCallers` to the owner peers. Before the first
sync the roles come from `peers.json`, only if no normal user could have
written it; otherwise nobody may connect. `shares.toml` is looked at
twice a second, so a removed share stops at once, also in the middle of a
download. The folders of the shares are checked again every 2 s.
`ServerOptions.protected` always has the agent data folder, both Arcadia
Nexus folders in ProgramData and Program Files, Windows, Program Files,
ProgramData and every profile's AppData.

**Who may change the list.** The service runs as SYSTEM, so whoever
writes `shares.toml` can expose any folder. ProgramData lets every user
create files and hands the creator full control. Therefore:

- The service and the helper lock the agent data folder: owner
  Administrators, no inheritance, SYSTEM and Administrators full control,
  Users read and execute. `trash` is SYSTEM and Administrators only. A
  link in place of the folder is refused.
- `shares.toml` is written to a new temporary file **created with its own
  access list** (owner Administrators; SYSTEM and Administrators full;
  read for the accounts that can read `device.toml`) and then renamed, so
  it never gets the folder's list.
- Reading checks the open handle: a file whose owner is not
  Administrators or SYSTEM, or that anybody else may write, is not used.
  Nothing is shared then, and the reason is in `status.json` and in the
  screen.
- The window never writes. Each change starts
  `ArcadiaNexus.exe shares add|set|remove|repair ...` with the `runas`
  verb: one Windows permission prompt per change. The helper refuses to
  work without elevation, uses only the data folder of the registered
  service, resolves and checks the folder again, makes the id itself and
  answers with its exit code. There is no pipe or control port.
- Entries that could not be read block every change until "Clean up the
  list" (`shares repair`), which keeps the old file as
  `shares.toml.old-<time>`. After a file that anybody could have written,
  the new list starts empty.
- Re-running `join` needs an administrator terminal once the folder is
  locked.

**Folders that are refused** (`files::policy`, pure; run in the window,
the helper and the service): drive roots, Windows, both Program Files,
ProgramData, the app's own folders, `C:\Users`, a whole profile, AppData,
anything that contains one of these, network paths and mapped drives,
links and junctions anywhere in the path, files, and a folder that is
already shared. A folder inside another share is allowed with a warning.

**Ids.** A new id is the name's slug plus 6 random characters, never one
in the list or in `trash`, so a new share never shows an old trash.

**`status.json`** has a `files` block: `running` (`yes`, `guest`,
`waiting`, `bind_failed`, `unprotected`), `detail`, `problem`, `dropped`,
`firewall` and the shares (id, name, read-only, why one is not served).
Every local user can read that file, so it has **no local paths**. The
window reads those from `shares.toml`; an account that may not open it
sees the names only.

**Windows Firewall.** Inbound TCP is blocked by default on every profile,
and a service never gets the "allow access" question, so 41642 needs a
rule. `service install` adds "Arcadia Nexus file service" (inbound, allow,
this exe, TCP 41642, local and remote address 100.64.0.0/16, any
profile), `service uninstall` and the app's uninstall remove it, and the
installer's update step adds it to a service from an older version. A
service in another folder (Greg's deploy folder) from before P3-03 needs
`service uninstall`, `service install` and `service start` once; the
screen says when the rule is missing.

**Screen.** "Browse" is the explorer (P3-04, below). "This computer
shares" has the list ("Change", "Stop sharing" with a confirmation in the
row, missing folders marked) and "Share a folder" (Windows' folder picker
on its own thread, name, read-only preselected). Going from read-only to
read and write asks first. A closed permission prompt changes nothing and
keeps what was typed.

Tests: the policy with known folders passed in, access lists (real ones
on temp folders), the helper on temp folders, the service on 127.0.0.1,
rows, form and texts. Not covered: elevation, the real ProgramData, the
firewall rule and the folder picker (section 6.10).

### `nexus-app` explorer (P3-04)

**Files > Browse** shows the folders the owner's other devices share. The
logic is in `crates/nexus-app/src/files/explorer/` and knows nothing of
egui; the screen is in `gui/explorer/`.

- `state`: the controller, `Explorer`. Where the person is, what is
  loaded, the open question. `tick` runs every frame, also while the
  window is hidden.
- `worker`: calls to the devices. Each has its own thread and a
  connection from a small pool. `ask` returns a `Call`; dropping it (the
  person left the folder) cancels the call, and an answer whose ticket
  nothing waits for is ignored. A read on a kept connection that the
  device had closed is asked once more on a new one; a change always
  starts on a new one and is never repeated.
- `queue`: the one `TransferManager`, the lines of the list, the
  questions. `devices`, `listing`, `names`, `dates`, `texts`: pure.

**Which devices.** Only peers with role owner in `status.json`, inside
100.64.0.0/16, on `DEFAULT_PORT`. `ClientOptions.local_ip` is always this
device's virtual IP; while that is not known nothing connects. If a
device leaves the network, or its IP becomes another device's, its
transfers are paused. A guest's device has no explorer.

**Names are untrusted.** `names::show` writes invisible and
direction-changing characters as `[U+202E]`, and long names lose their
middle, never the extension. Nothing is ever opened or run: a double
click on a file does nothing.

**Nothing is replaced without an answer.** Everything is added with
`Conflict::Ask`; `Conflict::Replace` exists only as the answer to the
question, which says that the replaced file does not go to the trash. The
question comes up by itself, so "Replace" can be clicked only after
0.6 s. "Decide later" leaves "Answer..." on the row. When a trashed
item's place is taken, restoring as "name (restored)" is offered
(`trash_restore` with `to`).

**Read-only shares** show their write buttons off, with the reason. The
device's refusal is the real check: after `read_only` or
`unknown_share` the list of shares is read again.

**Quitting.** The queue lives in the app, not in the screen. "Quit" in the
tray with unfinished transfers brings the window and asks. Then the
window and the tray icon go at once, the queue is dropped on its own
thread, and the process ends when that is done (6 s at most).
Uninstalling does the same without asking.

**Texts.** Every error code has `files.code.<as_str()>` in both
languages. The test in `texts.rs` matches the enums without a wildcard,
so a new code does not compile until it has a sentence. The device's own
`message` is never shown. `Texts::tf` replaces in one pass, so a file
called `{device}` stays as it is.

Tests: `state_tests.rs` drives the controller and its worker against the
real server on 127.0.0.1 (late answers, trash, restore, conflicts,
read-only, not accepted, offline). `gui/explorer/tests.rs` draws every
state without a window in the three themes, both languages and two
sizes, and sends clicks and keys. Not covered: Windows' pickers, a real
drag from Windows, hiding to the tray, a real tunnel (section 6.11).

### `nexus-ports` Minecraft server status (P2-03)

Library, no I/O except `client`. Asks a Minecraft Java Edition server
for its status with the modern "Server List Ping": handshake (protocol
-1, next state 1), status request, JSON status response, then ping/pong
to time the round trip. No legacy (pre-1.7) ping, no SRV lookup.

```rust
let address = nexus_ports::ServerAddress::parse("100.64.0.1:25565")?; // port defaults to 25565
match nexus_ports::ping(&address, &nexus_ports::PingOptions::default()) {
    Ok(reply) => { /* reply.status: ServerStatus, reply.latency_ms */ }
    Err(e) => { /* e.reason(): Unresolved | Refused | Timeout | Network | Malformed */ }
}
```

- `ping` blocks: call it from a background thread. `PingOptions`:
  `connect_timeout` 3 s per resolved address, `timeout` 3 s for the
  whole exchange after connecting (one deadline, so a server that
  trickles bytes cannot hold it longer), `max_response_bytes` 256 KiB
  (checked against the packet length before reading the body). Host
  name resolution is the system's and is not bounded by these.
- `ServerStatus`: `version` (`name` as sent, for example "1.21.1",
  and `protocol`), `players` (`online`, `max`, `sample` names; `None`
  if the server leaves it out), `motd` (plain text: a string or chat
  component with `text`/`extra`/arrays flattened, `§x` codes removed,
  lines trimmed, may contain `\n`), `mod_loader` (`NeoForge`, `Forge`
  or `Unknown` for `isModded: true`; only from explicit markers:
  `forgeData`, `modinfo.type == "FML"`, a version name with
  "NeoForge"/"Forge", `isModded`), `has_favicon` (not decoded).
  `PingReply::latency_ms` is the pong round trip, or the status round
  trip if the server does not answer the ping.
- `PingError`: `Resolve`, `Refused`, `Timeout`, `Network` (reset,
  closed early, unreachable), `Malformed(DecodeError)`, `TooLarge`.
  Texts are for developers; the app maps `reason()` to its own en/es
  texts (P2-06).

Modules: `codec` (VarInt, strings, packet framing and reading, the
handshake/status/ping packets), `status` (JSON to `ServerStatus`),
`address` (`host`, `host:port`, `[ipv6]:port`), `client` (`ping`).
Tests: VarInt table, 5-byte limit, negative values and overflow,
packets byte for byte, size limit before reading, JSON answers
(vanilla, string description, component with `extra`, NeoForge,
odd and missing fields, malformed), and `tests/fake_server.rs`
against fake servers on 127.0.0.1: full exchange, no pong, refused,
silent and trickling servers (timeout), malformed and oversized
answers, early close. Not covered: real servers (no internet in
tests), name resolution, connect timeouts to unreachable hosts.

Try it against a server:

```
cargo run -p nexus-ports --example mcstatus -- 127.0.0.1:25565
```

It prints online/offline, latency, version and loader, players and
sample, MOTD and whether there is a favicon.

### `nexus-screen` feasibility test `screen_probe` (P4-01)

The crate has no product code yet. `examples/screen_probe` is a program the
owner of a PC runs by hand once (section 6.12), to find out whether the
planned design works on a real PC:

- The terminal (administrator, `win/guide.rs`) installs a temporary service,
  `ArcadiaNexusScreenProbe`. The real service `ArcadiaNexus` is not touched.
- The service (`win/service.rs`) duplicates **its own** LocalSystem token,
  sets the session id to the one on the physical screen and starts the helper
  on `winsta0\default`, in a job that ends with the service.
- The helper (`win/helper.rs`) follows the desktop that has the keyboard
  (`OpenInputDesktop`/`SetThreadDesktop`), captures with DXGI Desktop
  Duplication and sends input with `SendInput`. It has no UIAccess and does
  not try anything else when Windows refuses.
- They talk through small text files in
  `%ProgramData%\ArcadiaNexusScreenProbe`, which only SYSTEM and
  administrators can open. There is no network.

Limits built in: the only keys it knows are `1`, Backspace, Esc and Space
(`keys.rs`, no Enter). On the lock screen it types two characters, so a PIN
field, which submits by itself when full (4 characters at least), never does.
Before every key and click it checks that the screen is still the one the
step is about. A UAC prompt only gets mouse movement and Esc. On the normal
desktop it clicks and types only into its own window.

The service and its folder are removed at the end, on an error and on
Ctrl+C. If the terminal is closed or killed, the service notices, ends the
helper and deletes itself. What then stays, its program file and the pictures
already in the person's folder, goes away with `screen_probe clean`, run from
the same folder. Nothing runs longer than 15 minutes.

The texts are in the example itself (`texts.rs`, en + es), not in `i18n/`:
it is not part of the app. Its dependencies (`windows`, `windows-service`)
are dev-dependencies, so the app does not get them. `cargo test` runs the
tests of its pure parts; two more need an unlocked screen:
`cargo test -p nexus-screen --example screen_probe -- --ignored`.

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

**Toolchain, `rust-version` and `Cargo.lock`** (P3-05). The toolchain is
`stable` (`rust-toolchain.toml`). The workspace declares
`rust-version = "1.89"`: the coordinator's dependencies (rusqlite 0.43,
rcgen 0.14, sha2 0.11, time) need it. The window's dependencies need a
newer one still (egui/eframe 0.38: 1.95, tray-icon 0.28 and muda: 1.92),
so build `nexus-app` with current stable. Since `rust-version` is 1.89,
`Cargo.lock` is in format 4. Re-resolving the lockfile (for example
after a merge conflict) is a plain `cargo update -w`:
`CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS=fallback` is **not needed**.
Checked on 2026-12-09 with cargo 1.100: `cargo update -w` with and
without it gives the same `Cargo.lock` (the workspace's `resolver = "2"`
already allows dependencies newer than `rust-version`, and `-w` only
touches the workspace crates). Leave it out: for a newly added
dependency it would pick the newest version that still supports 1.89,
not the newest.

**Release versions.** Bump `version` in `[workspace.package]` of the
root `Cargo.toml` (0.2.0 now) for **every build handed to friends**,
and commit it with the release. The friend installer (P2-05) offers
"Update Arcadia Nexus" only when the downloaded exe's version is newer
than the installed copy's, compared part by part (`0.2.1` > `0.2.0`,
`0.10.0` > `0.9.0`); two builds with the same version look identical
to it, so a friend's PC would keep starting the old installed copy.
Small fixes: last number (`0.2.1`); a phase or anything visible:
middle number (`0.3.0`).

**Embedding wintun.dll** (friend installer, P2-05). The official amd64
`wintun.dll` may be built into `ArcadiaNexus.exe` (CLAUDE.md exception).
It is never committed and nothing downloads it: get the zip yourself
from <https://www.wintun.net/> (for example `wintun-0.14.1.zip`), take
`wintun\bin\amd64\wintun.dll`, keep it outside the repo and point the
variable at it before building:

```
setx NEXUS_WINTUN_DLL "D:\Development\Arcadia Nexus\wintun\bin\amd64\wintun.dll"
# new terminal, then as usual:
scripts\build-windows.ps1 -Root . -NoDeploy      # or Build-Nexus.cmd -Ref <branch>
```

`build-windows.ps1` checks the file first (Authenticode status `Valid`,
signer subject containing "WireGuard LLC", an amd64 PE file) and stops
with a clear message otherwise; its SHA-256 is printed and written to
`BUILD-INFO.txt` (`Wintun:` line). `crates/nexus-app/build.rs` embeds it
with `include_bytes!` behind `cfg(nexus_wintun)`, set only when the
variable is set (it rebuilds when the variable changes), refuses a
non-amd64 file, and records the SHA-256 for the installer and Settings →
About. Without the variable everything builds and tests as before; the
exe has no embedded DLL, the installer says so (en/es), and `run` and
the service keep using a `wintun.dll` next to the exe. `Build-Nexus.cmd`
(outside the repo, unchanged) inherits the variable; it runs the copy of
`build-windows.ps1` from the checkout it starts in.

### 6.1 `nexus-net`: try the tunnel (P1-03, no coordinator yet)

Two devices on the same LAN get a WireGuard tunnel from a static TOML
config and ping each other's `100.64.0.x`.

How it is built:

| Module | Pure? | Holds |
|--------|-------|-------|
| `test_config` | yes | parse + validate the test config (keys are `nexus_core::identity` keys; the `keygen` example prints them) |
| `routing` | yes | peer for a destination IP, peer for a UDP datagram (receiver index or handshake key), "may this decrypted packet reach the adapter" |
| `engine` | yes (no I/O) | one boringtun `Tunn` per peer: adapter packet -> datagrams, datagram -> adapter packets, timer ticks, events, status |
| `adapter` | yes | adapter name/GUID, `netsh` commands, where `wintun.dll` must be, setup error messages |
| `windows_tunnel` | Windows I/O | loads `wintun.dll`, creates the `ArcadiaNexus` adapter, sets the IP (`netsh`), UDP socket on port 41641, three loops (plus the agent loop under `ArcadiaNexus.exe run`) |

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

### 6.2 Agent across two networks (P1-04, coordinator + direct path)

The PC runs the coordinator and an agent at home; the laptop, on a phone
hotspot (a different network, usually behind carrier NAT), joins with an
invite and pings the PC's `100.64.0.x`. This works directly (no relay)
because the PC's UDP port is forwarded and the laptop calls first; the
status lines show `direct`. Two devices that are both away from home go
through the relay: section 6.3.

Placeholders: `<public>` is the PC's public IPv4 or its DuckDNS name
(written `example.duckdns.org` here); `<fp>` is the coordinator
fingerprint; `<code1>`/`<code2>` are invite codes (`nexus1:...`). Never
paste the real values into the repo, an issue or a PR.

1. **Build and deploy** on the PC (normal terminal):
   `D:\Development\Arcadia Nexus\Build-Nexus.cmd -Ref claude/P1-04-agent-loop`.
   It ends with `Deploy: ArcadiaNexus.exe, ArcadiaNexusCoord.exe ->
   D:\Development\Arcadia Nexus`.
2. **wintun.dll**: put the amd64 `wintun.dll` (section 6.1) next to
   `ArcadiaNexus.exe` in `D:\Development\Arcadia Nexus`. Make a folder
   `D:\Development\Arcadia Nexus` on the laptop and copy `ArcadiaNexus.exe`
   and `wintun.dll` into it (USB stick or LAN share).
3. **Router** (PC's home router): forward **TCP 8443** and **UDP 41641**
   to the PC's LAN IP. Note the public IP (router page or
   `curl.exe https://api.ipify.org`) or use the DuckDNS name that already
   points at it.
4. **Firewall**, PowerShell **as administrator**.
   On the PC:
   ```
   New-NetFirewallRule -DisplayName "Arcadia Nexus agent test TCP 8443" -Direction Inbound -Protocol TCP -LocalPort 8443 -Action Allow
   New-NetFirewallRule -DisplayName "Arcadia Nexus agent test UDP" -Direction Inbound -Protocol UDP -LocalPort 41641 -Action Allow
   New-NetFirewallRule -DisplayName "Arcadia Nexus agent test ping" -Direction Inbound -Protocol ICMPv4 -IcmpType 8 -RemoteAddress 100.64.0.0/16 -Action Allow
   ```
   On the laptop, the UDP and ping rules (the last two lines).
5. **Coordinator** (PC). Terminal 1, as administrator, in
   `D:\Development\Arcadia Nexus`: `.\ArcadiaNexusCoord.exe serve` (leave it
   running). Terminal 2, as administrator, same folder (skip `address
   set` when the DuckDNS name is set, section 6.5):
   ```
   .\ArcadiaNexusCoord.exe address set <public>:8443
   .\ArcadiaNexusCoord.exe invite --role owner
   .\ArcadiaNexusCoord.exe invite --role owner
   ```
   Each `invite` prints one `nexus1:...` line: `<code1>` for the PC,
   `<code2>` for the laptop. Each works once, within 24 hours.
6. **PC agent**, terminal 2 (administrator):
   ```
   .\ArcadiaNexus.exe join --code <code1> --coordinator 127.0.0.1:8443 --name PC --advertise <public>:41641
   .\ArcadiaNexus.exe run
   ```
   The PC talks to its own coordinator on `127.0.0.1` (many routers do not
   loop the public address back; `--coordinator` overrides the address in
   the code), so the coordinator sees it as
   `127.0.0.1` and `--advertise` tells the others where to reach it.
   Expect `Done: this device is "PC" with virtual IP 100.64.0.1.` (the
   first device gets `.1`), then `Adapter ArcadiaNexus is up with
   100.64.0.1.`, `Listening for WireGuard on UDP port 41641.` and `Told
   the coordinator this device is reachable at <public IP>:41641.`
7. **Laptop agent**: connect the laptop to the phone hotspot only (Wi-Fi
   off from the home network). Terminal as administrator, in its
   `D:\Development\Arcadia Nexus`:
   ```
   .\ArcadiaNexus.exe join --code <code2> --name Laptop
   .\ArcadiaNexus.exe run
   ```
   Expect virtual IP `100.64.0.2`, `Peer PC (100.64.0.1) added, reached at
   <public IP>:41641.` and within a few seconds `Tunnel to 100.64.0.1 is
   up.` On the PC, within 15 s: `Peer Laptop (100.64.0.2) added ...` and
   `Tunnel to 100.64.0.2 is up.` (the PC may print `100.64.0.2 is now
   reached at ...` when it learns the laptop's real NAT address).
8. **Ping**, a normal terminal on the laptop: `ping 100.64.0.1`. Replies =
   done. Optional: on the PC `ping 100.64.0.2` (works while the laptop's
   tunnel is up; the 25 s keepalive keeps the NAT mapping open).
9. **Status**: `.\ArcadiaNexus.exe status` on both (administrator) lists
   the coordinator, the virtual IP, and each peer with its endpoint and
   last handshake. The running agent prints a peer status every 30 s.
10. **Resilience (optional)**: stop the coordinator (Ctrl+C in terminal 1)
    and keep pinging: the ping keeps working; both agents print `Could not
    sync with the coordinator ... next try in 15 s` (then 30, 60 ...).
    Start `serve` again: `The coordinator answers again.`
11. **Clean up**: Ctrl+C in each terminal (the adapter goes away with the
    process). Remove the firewall rules (admin PowerShell, both machines):
    `Remove-NetFirewallRule -DisplayName "Arcadia Nexus agent test*"`.
    Remove the router forwards if you do not keep them. The devices stay
    registered (`%ProgramData%\Arcadia Nexus\Agent` and `...\Coordinator`);
    to start over, delete those folders (they hold the device and
    coordinator keys; never copy them into the repo).

If it does not work:

| Symptom | Check |
|---------|-------|
| Laptop `join`: `cannot connect to <public>:8443` | coordinator running? TCP 8443 forward and firewall rule on the PC; is `<public>` the current public IP (DuckDNS updated)? Some ISPs put the home line behind carrier NAT too: then port forwarding cannot work, and neither can the relay (it runs on the same TCP 8443); only a coordinator on a VPS would help. |
| `the coordinator's certificate does not match the fingerprint` | copy `<fp>` again from `ArcadiaNexusCoord.exe fingerprint` (colons and case do not matter) |
| `this invite was already used` / `this invite expired` | one code per device, used within 24 h; make a new one with `invite --role owner` |
| `invite` says no address is set | `address set <public>:8443` or set the DuckDNS name (6.5) |
| `The invite code is cut off` / `was changed while copying` | copy the whole `nexus1:...` line again (one line; spaces and line breaks inside are fine) |
| PC: `The coordinator sees this device as 127.0.0.1 ...` | the PC joined without `--advertise`: set `advertised_endpoint = "<public>:41641"` in `%ProgramData%\Arcadia Nexus\Agent\config.toml` and restart `run` |
| Laptop stays `waiting for handshake` | UDP 41641 forward and the PC's UDP firewall rule; the PC's `run` is up; the endpoint the laptop shows for PC is the public IP |
| Tunnel up, ping times out | ping firewall rule on the pinged device; `Get-NetIPAddress -InterfaceAlias ArcadiaNexus` |
| `wintun.dll not found at ...` / `could not create the network adapter` | DLL next to `ArcadiaNexus.exe` (step 2) / terminal not as administrator |

### 6.3 Two devices away from home, through the relay (P1-05)

The laptop and a second Windows device (another laptop or PC) are both
**off the home network**, each behind its own NAT, so neither can reach
the other directly. Their traffic goes through the relay inside
`ArcadiaNexusCoord.exe` on the PC (TCP 8443, still end-to-end
encrypted). Do section 6.2 first: same placeholders, same PC setup.

1. **Build and deploy** on the PC:
   `D:\Development\Arcadia Nexus\Build-Nexus.cmd -Ref claude/P1-05-relay`.
   Copy the new `ArcadiaNexus.exe` (plus `wintun.dll`) to the laptop and
   to the second device, into `D:\Development\Arcadia Nexus` on each.
2. **PC**: router forward **TCP 8443** (needed for the API and the relay;
   UDP 41641 only matters for direct paths to the PC) and the firewall
   rules of 6.2 step 4. Terminal 1 (admin): `.\ArcadiaNexusCoord.exe
   serve`; expect `Listening on 0.0.0.0:8443 (HTTPS API and relay).`
   Terminal 2 (admin): `.\ArcadiaNexus.exe run` (the PC joined in 6.2).
   For the second device: `.\ArcadiaNexusCoord.exe invite --role owner`
   and note `<code3>`.
3. **Networks**: the laptop on phone hotspot A, the second device on a
   different network: phone hotspot B or a friend's Wi-Fi. Both off the
   home Wi-Fi. (On the same hotspot they may find each other directly.)
4. **Firewall on the second device** (admin PowerShell): the UDP and
   ping lines of 6.2 step 4.
5. **Second device** (admin terminal, in its folder):
   ```
   .\ArcadiaNexus.exe join --code <code3> --name Second
   .\ArcadiaNexus.exe run
   ```
   Expect virtual IP `100.64.0.3` (or the next free one) and `Tunnel to
   100.64.0.1 is up.` (the PC, directly).
6. **Laptop**: `.\ArcadiaNexus.exe run` (admin). Within 15 s it prints
   `Peer Second (100.64.0.3) added ...`.
7. **Watch the switch**: within about 15 s after both see each other,
   each prints `100.64.0.x is not reachable directly: using the relay
   through the coordinator (TCP 8443). ...`, then `Connected to the
   relay.` and `Tunnel to 100.64.0.x is up.` The coordinator (terminal 1)
   prints `Relay: Laptop (device #2) connected.` and `Relay: Second
   (device #3) connected.`
8. **Ping** from the laptop (normal terminal): `ping 100.64.0.3`.
   Replies = the relay works (expect higher latency than direct: the
   packets go through the PC). And from the second device: `ping
   100.64.0.2`.
9. **Status**: wait for the next sync (15 s), then in an admin terminal
   on the laptop: `.\ArcadiaNexus.exe status`. The peer line for the
   second device shows `relay`, e.g. `  Second  100.64.0.3  <ip:port>
   relay  last handshake: 5 s ago`; the PC shows `direct`. The running
   agent's status lines show `(relay)` too.
10. **Back to direct (optional)**: put both devices on the same home
    Wi-Fi (or forward UDP 41641 to one of them). Within about a minute
    the probe succeeds and each prints `100.64.0.x is reached directly
    again (no relay).`
11. **Relay loss (optional)**: stop the coordinator (Ctrl+C). The laptop
    prints `Relay connection lost: ... Direct tunnels keep working; next
    try in 1 s` (then 2, 4 ... 60 s). The ping to the second device stops;
    a ping to the PC (`direct`) keeps working. Start `serve` again:
    `Connected to the relay.` and the ping to the second device resumes.
12. **Clean up** as in 6.2 step 11, on all three machines.

If it does not work:

| Symptom | Check |
|---------|-------|
| Both stay `direct` and `waiting for handshake` | wait 15 s after `Peer ... added`; the agent on both is this build (`BUILD-INFO.txt`) |
| `Relay connection lost: cannot connect ...` | TCP 8443 forward and the PC's firewall rule; coordinator running |
| `The relay refused to forward to device #N: this device may not reach it.` | one side is a guest without ports on the other device: guests relay only to owner devices they have ports on (by design) |
| Coordinator: `Relay: ... may not send to device #N` | same as above |
| Tunnel up through the relay, ping times out | ping firewall rule on the pinged device |
| `status` shows `path unknown` | `run` has not synced since this build; wait 15 s |

### 6.4 Window, tray icon and service (P1-07)

Untested by Claude (needs administrator rights and Greg's desktop):

1. On the PC (joined in 6.2), stop any `run` terminal. In an
   administrator terminal: `.\ArcadiaNexus.exe service install`, then
   `.\ArcadiaNexus.exe service start`. `services.msc` shows "Arcadia
   Nexus" running; `agent.log` in `%ProgramData%\Arcadia Nexus\Agent`
   gets the same lines `run` prints; `status.json` appears next to it.
2. In a normal (not administrator) terminal, `service start` says it
   needs administrator rights.
3. Double click `ArcadiaNexus.exe` in Explorer: the window opens (no
   console stays), the band says "Coordinator reachable", the laptop is
   listed with its path (`direct`/`relay`) and "Copy IP" copies its
   virtual IP. Start it again: the same window comes forward.
4. Settings: switch the three themes and the language; close and open
   the window: both are remembered. Click X: the window hides, the tray
   icon stays; a click on it opens the window; its menu shows the status
   line; "Close the window" ends the window while `ping` to the laptop
   keeps working (the service runs).
5. `service stop`: within 2 minutes the window says the service is
   stopped. `service uninstall` removes it.

### 6.5 DuckDNS name and outside port check (P1-06)

Untested by Claude against the real DuckDNS and ifconfig.co (the tests
use fake services on localhost). Do 6.2 first (PC and laptop joined,
TCP 8443 and UDP 41641 forwarded, firewall rules). Placeholders: the
DuckDNS subdomain is written `example` (`example.duckdns.org`) and the
token `00000000-0000-0000-0000-000000000000`; use your own, but never
paste them into the repo, an issue, a PR or a chat log.

1. **Build and deploy** on the PC:
   `D:\Development\Arcadia Nexus\Build-Nexus.cmd -Ref claude/P1-06-duckdns-port-check`.
   Copy the new `ArcadiaNexus.exe` to the laptop as well (the agents
   report the UDP evidence and fetch the status; older agents keep
   working but report nothing).
2. **DuckDNS name and token**: on <https://www.duckdns.org> (signed in)
   copy your subdomain and the account token. PC, terminal **as
   administrator**, in `D:\Development\Arcadia Nexus`:
   ```
   .\ArcadiaNexusCoord.exe duckdns set --domain example --token 00000000-0000-0000-0000-000000000000
   ```
   Expect `DuckDNS saved: example.duckdns.org, token
   ********-****-****-****-********0000.` (only the last 4 characters of
   the token), the file path and "only this user, Administrators and
   SYSTEM can read it". Check: `.\ArcadiaNexusCoord.exe duckdns status`
   shows the same, never the full token. Tip: type the command in the
   terminal rather than a script file, and clear the terminal history
   afterwards if others use this PC (`Clear-History`; PSReadLine keeps
   `%APPDATA%\Microsoft\Windows\PowerShell\PSReadLine\ConsoleHost_history.txt`).
3. **Start the coordinator**, terminal 1 (administrator):
   `.\ArcadiaNexusCoord.exe serve` (if it was already running it picks up
   the file within 5 s). Within a few seconds expect `Settings:
   ...\coordinator.toml`, `DuckDNS: example.duckdns.org points at <your
   public IP>.` and `Outside check: TCP 8443 answers from the internet.`
4. **Status on the console**, terminal 2 (administrator):
   `.\ArcadiaNexusCoord.exe status`. Expect:
   ```
   DuckDNS name:  example.duckdns.org (updated ... ago)
   Public IP:     <your public IP>
   TCP 8443:     open from the internet (API and relay), checked ... ago
   UDP 41641:    not verified yet: it shows open once one of your devices connects directly from outside ...
   ```
   `.\ArcadiaNexusCoord.exe status --check` runs the TCP check again now
   (at most once a minute).
5. **The window on the PC**: the PC's agent must run this build (`run`
   in an administrator terminal, or the service from 6.4 after
   `service stop`, copying the new exe, `service start`). Open
   `ArcadiaNexus.exe`: within 15 s the band says "Server active",
   `example.duckdns.org · <public IP>` and `TCP 8443 open, checked ...
   ago` (UDP is hidden while unknown).
6. **UDP 41641 from outside**: put the laptop on the phone hotspot only
   (home Wi-Fi off) and run its agent (`run` as administrator, or its
   service). Wait for `Tunnel to 100.64.0.1 is up.` with the path
   `direct` (not `relay`), then up to 15 s for the PC's next sync.
   `.\ArcadiaNexusCoord.exe status` on the PC now shows `UDP 41641:
   open: Laptop connected directly from outside ... ago`, and the band
   on the PC (and on the laptop's window) shows `2 ports open, checked
   ... ago`. The evidence counts for 24 h.
7. **Clean up (optional)**: `.\ArcadiaNexusCoord.exe duckdns clear`
   removes the file and the stored result; the name keeps the last IP at
   DuckDNS. To turn the TCP check off, set `port_check_enabled = false`
   in `%ProgramData%\Arcadia Nexus\Coordinator\coordinator.toml`
   (picked up within 5 s).

If it does not work:

| Symptom | Check |
|---------|-------|
| `DuckDNS refused to update ... (KO)` | wrong subdomain or token: run `duckdns set` again with the values from duckdns.org |
| `DuckDNS could not update ...: ...` | no internet or DNS on the PC, or a proxy; it retries after 5, 10, 20, 40, 60 min |
| `TCP 8443 does not answer from the internet` | router forward to the PC's current LAN IP, the PC's TCP 8443 firewall rule, `serve` running; some ISPs put the line behind carrier NAT (then no forward can work) |
| TCP 8443 `unknown: the check service tested another address` | the PC's outgoing traffic leaves through another IP than the DuckDNS one (VPN, second line): turn the VPN off or check by hand |
| `The port-check service did not answer as expected` | ifconfig.co down or rate limiting; it retries (30 min, doubling up to 6 h) |
| UDP stays `not verified yet` | the laptop's path is `relay` (UDP forward or the PC's UDP firewall rule); the laptop is on the home Wi-Fi (a LAN or hairpin address is no evidence); the PC agent is an older build or not running |
| Band shows no server lines | the device is a guest (only owner devices see it), or its agent is an older build; wait 15 s for a sync |

### 6.6 Invites screen in the window (P2-04)

Claude checked the screen against a throwaway coordinator on
`127.0.0.1` (two owner devices, two guests) in all three themes and both
languages; untested: a real network, another Windows account, a guest
device, and pasting the copied code into `join`. On the PC (joined and
running as in 6.2 or 6.4, coordinator `serve` running):

1. Open `ArcadiaNexus.exe` with the Windows account that ran `join`.
   The nav shows "Invites"; open it. "Invited people" lists the guests
   with a chip per port next to each of your devices ("Minecraft ·
   25565" on <PC>), "Pending" any unused invite
   with "expires in ..." (compare with `ArcadiaNexusCoord.exe invites`).
2. "A friend": the PC has "Minecraft · 25565" ticked, the laptop
   unticked. Click "+ Other port" on the PC, type `70000`, "Add": a
   red line says a port goes from 1 to 65535. Type `8080`, "Add": a
   new chip. Untick everything: "Create code" is greyed and the line
   says to choose at least one port. Tick 25565 again.
3. "Create code": the code card appears with `nexus1:...`, "Copy code"
   shows "Code copied"; paste it into Notepad: the same line. The new
   invite is at the top of "Pending" with "expires in 24 h".
   `ArcadiaNexusCoord.exe invites` lists it as a guest invite with the
   chosen ports.
4. "Revoke" on it: it leaves "Pending" and the code card goes away;
   `invites` shows it revoked.
5. "New", "A device of mine", "Create code": an owner code. Join the
   laptop with it (`join --code`, as in 6.2) if you want to check it;
   the pending row goes and the card closes within 30 s.
6. Make a guest code, join a test guest with it, then "Remove" on that
   guest, confirm: it leaves "Invited people" and can no longer connect
   (`ArcadiaNexusCoord.exe devices` no longer lists it).
7. Stop `serve`, click "Revoke" or "Create code": "Could not reach the
   coordinator at ..." (no raw error). Start it again; the lists come
   back within 30 s or on reopening the screen.
8. On a guest device the nav has no "Invites" and Devices has no
   "Invite" button. With another Windows account the screen says it
   cannot read this device's identity.
9. Switch themes and language in Settings: the screen follows.
10. **One port at a time** (P3-06; the coordinator must be this version
    too). Claude checked this against a throwaway coordinator on
    `127.0.0.1` in the three themes; untested: a real guest losing the
    port. Take a test guest with "Minecraft · 25565" on the PC. "+ Other
    port" on the PC's line, `25575`, "Add": a second chip (the port of
    6.9, step 2, is a harmless one to try from the guest).
11. Click the `25575` chip: "Remove <name>'s access to port 25575 on
    <PC>?" and "They keep: Minecraft on <PC>". "Cancel" changes nothing;
    "Remove" takes only that chip away. Within about 15 s the guest
    fails `Test-NetConnection 100.64.0.1 -Port 25575` and still
    reaches 25565.
12. Click the last chip left: the row asks "Remove <name> from your
    network?", says it is the last port they can use, and the button
    is "Remove from network". "Cancel".

### 6.7 A friend installs with one exe (P2-05)

Untested by Claude (needs a clean PC, the real administrator prompt,
SmartScreen, the real `wintun.dll` and the service). The data folder is
per machine, so the join window only appears on a PC that never joined:
a friend's PC, a Hyper-V virtual machine, or Windows Sandbox (good for
the window, the refused prompt and the error lines).

1. **Build with the DLL**: get `wintun.dll` and set `NEXUS_WINTUN_DLL`
   (section 6, "Embedding wintun.dll"); build. `BUILD-INFO.txt` has a
   `Wintun:` line, and Settings → About in the new exe shows the same
   SHA-256 as `Get-FileHash <the dll>`. Without the variable the About
   line says no DLL is built in.
2. **Regression on your own PC**: double click the deployed
   `ArcadiaNexus.exe` in `D:\Development\Arcadia Nexus`: the normal
   window opens as before (the PC is joined and has its service).
3. On the PC with the coordinator:
   `ArcadiaNexusCoord.exe invite --role guest --device 1 --ports 25565`
   and copy the `nexus1:` line.
4. Put only `ArcadiaNexus.exe` on the clean PC the way a friend gets it
   (a download from Drive or a chat, so Windows marks it as downloaded).
   Double click it: SmartScreen says "Windows protected your PC"; "More
   info" → "Run anyway" (the window's note names exactly these).
5. "Join a network" / "Unirte a una red" opens (560 x 660, Oro arcano):
   compare with the mockup. The name field holds the computer name and
   "Join and install" is greyed out.
6. Type `hello` → "This is not an invite code ..."; paste half the code
   → "cut off"; paste the whole code (also with the chat's quotes or a
   line break) → green border and "Valid code · network at <your DuckDNS
   name>". Clear the name → the hint turns into "Use 1 to 64 characters".
7. Click "Join and install", answer **No** at the administrator prompt:
   "Windows did not get administrator permission, so nothing was
   installed." Check that nothing exists: no
   `C:\Program Files\Arcadia Nexus`, no `C:\ProgramData\Arcadia Nexus`,
   and `dir $env:TEMP\ArcadiaNexus-*` finds nothing.
8. "Try again", answer **Yes**: the card shows "Joining the network",
   "Copying ...", "Installing the private connection", "Starting the
   network service", then "Done"; the window closes and the normal
   window opens. In Task Manager → Details (add the "Elevated" column)
   it is **not** elevated. It lists your PC with `direct` or `relay`.
9. Check the install: `C:\Program Files\Arcadia Nexus` has
   `ArcadiaNexus.exe` and `wintun.dll` (same SHA-256 as in step 1);
   `services.msc` shows "Arcadia Nexus" running, automatic;
   the Start menu has "Arcadia Nexus";
   `icacls "C:\ProgramData\Arcadia Nexus\Agent\device.toml"` lists only
   the user, Administrators and SYSTEM; `dir $env:TEMP\ArcadiaNexus-*`
   finds nothing. From the friend's PC,
   `Test-NetConnection 100.64.0.1 -Port 25565` succeeds (with the server
   running) and `-Port 3389` fails.
10. Double click the downloaded exe again: the installed app's window
    comes forward, no join window.
11. Errors (each on a PC without a device): the code from step 3 again →
    "This invite was already used" (and no "Try again"); a code revoked
    with `ArcadiaNexusCoord.exe invites revoke <id>` → "cancelled";
    with `serve` stopped on the PC → "Could not reach the network ...
    Details: ..." and "Try again" works once `serve` runs again.
12. **No DLL**: build without `NEXUS_WINTUN_DLL`, run that exe on a clean
    PC, paste a code, click: the card says the copy was built without
    `wintun.dll`, **without** an administrator prompt and without using
    the code. Put the official `wintun.dll` next to that exe and try
    again: it installs (the DLL is copied).
13. **Uninstall, keep data**: in the installed app, Settings →
    "Uninstall" → "Uninstall Arcadia Nexus…" → leave "Also delete ..."
    unticked → "Uninstall" → Yes. The section says it was removed and
    the window closes after about 4 s. Within a minute (else after a
    restart) `C:\Program Files\Arcadia Nexus` is gone; the service, the
    Start menu entry and the `ArcadiaNexus` adapter (`Get-NetAdapter`)
    are gone; `C:\ProgramData\Arcadia Nexus\Agent` is still there. Double
    click the downloaded exe: "Install Arcadia Nexus" → "Install" → Yes:
    it is back without a new code.
14. **Uninstall, delete data**: the same with "Also delete ..." ticked:
    `C:\ProgramData\Arcadia Nexus` is gone too, and the downloaded exe
    opens the join window again. On the PC:
    `ArcadiaNexusCoord.exe devices remove <id>`.
15. **Update**: in a scratch checkout (do not commit) set
    `version = "0.2.1"` in the root `Cargo.toml`, build, and run that exe
    on the installed PC with the app's window open: "Update Arcadia
    Nexus ... Version 0.2.0 is installed ... This file is version 0.2.1"
    → "Update" → Yes. The service restarts with the new exe; About shows
    0.2.1; `ArcadiaNexus.exe.old` in Program Files disappears after a
    restart. "Open the installed app" instead just opens it.
16. Languages and themes: `setx ARCADIA_NEXUS_LANG en` (new session) for
    English; the join window uses the theme saved for the Windows user,
    so pick Grafito or Claro in Settings before step 14 and check the
    join window afterwards in that theme.

### 6.8 Minecraft screens in the window (P2-06)

Claude ran the unit tests (view logic and the pinger against a fake
server) and the build; untested: the window against a real Minecraft
server, a real guest device and the uninstall from the guest view. On
the PC (joined, service running, coordinator `serve` running):

1. With no Minecraft server running, open `ArcadiaNexus.exe` →
   "Minecraft": "Looking for the server..." for up to a few seconds,
   then "Server offline" with one line per owner device ("Nothing is
   listening on that port ..." for this PC). "Address for your guests"
   still shows `<PC virtual IP>:25565`.
2. Start the server (vanilla or NeoForge). Within 10 s (or click the
   card) it says "Online on <PC>", the version ("1.21.1 NeoForge" for a
   NeoForge server) · port 25565 · answer time, the MOTD and
   "0 / <max> players". Join with your own Minecraft: within 10 s your
   name is a chip in "Playing now" and the count is 1.
3. "Copy": paste into Notepad: `<PC virtual IP>:25565`.
4. "Who has access" lists every guest with 25565 on the PC
   ("port 25565 on <PC>"), then "Your devices: full access". Give a
   test guest a second port (6.6, step 10). "Remove access" on it asks
   in the row, naming port 25565, the PC and what they keep; "Cancel"
   keeps it, "Remove access" again takes only 25565 away: the guest
   leaves this list, stays in Invites → "Invited people" with the
   other port, and its window drops the 25565 card within about 15 s.
   For a guest with nothing but 25565 the row offers "Remove from
   network" instead.
5. "Invite to play": Invites opens with "A friend", the PC's
   Minecraft 25565 ticked.
6. On the laptop (an owner device) with the server only on the PC: its
   Minecraft screen shows "Online on <PC>" (asked over the tunnel).
7. **Guest**: join a test guest PC (6.7) with a code for 25565 on the
   PC. Its window is only the guest view (900 x 620, no navigation, no
   maximize button): "Connected to <PC>'s network · guest access", the
   server card as on the owner, the address large with "Copy address",
   "How to join" and the note "From here you can only reach port 25565
   on <PC>". In Minecraft (same version) "Multiplayer › Add Server",
   paste: you get in, and your name appears under "Playing now" on both
   screens.
8. Stop the server: within 10 s the guest card says "Offline" with the
   reason and "Check now"; start it again and click "Check now".
9. A guest with two ports (e.g. 25565 and 25566 with a second server)
   sees two cards, 25565 first.
10. Guest "Settings": the normal Settings with "← Back"; switch theme
    and language: the view follows (all three themes, en and es).
11. Guest "Leave the network" → the dialog → "Cancel" changes nothing.
    On the installed copy "Leave and uninstall" → Yes at the
    administrator prompt: the app is removed with its identity (as in
    6.7, step 14) and the window closes. On a copy that is not
    installed (`ArcadiaNexus.exe window` from a build folder) the
    dialog only explains how to leave.
12. Stop the server, minimize the window for a minute, start the
    server, restore the window: it shows "Looking for the server..." or
    the old state for a moment and then "Online" (pings pause while the
    window is hidden or minimized and resume at once).

### 6.9 A guest's ports, and a restart without the coordinator (P3-05)

Needs the PC (coordinator + service) and a guest device (a friend's PC,
or the laptop joined as a guest) with 25565 on the PC, as in 6.7.

1. `ArcadiaNexusCoord.exe devices`: note the guest's id (say 4) and the
   PC's (1).
2. Give the guest a second, harmless port. On the PC, in PowerShell,
   leave a listener open (allow it in the Windows firewall if asked):
   `$l = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Any, 25575); $l.Start()`.
   `ArcadiaNexusCoord.exe devices access 4 --device 1 --ports 25565,25575`
   prints "<name> (device #4) may now reach only:" with the PC and
   `25565,25575`. Within about 15 s, from the guest,
   `Test-NetConnection 100.64.0.1 -Port 25575` succeeds.
3. `ArcadiaNexusCoord.exe devices access 4 --device 1 --ports 25565`:
   within about 15 s 25575 fails from the guest, 25565 still works
   (then `$l.Stop()` on the PC).
   `devices access 1 --device 1 --ports 80` is refused ("one of your own
   devices"); `--lang es` gives the Spanish texts.
4. **Restart without the coordinator**: stop the coordinator
   (`serve`), then restart the guest's service (or reboot it). Before
   the coordinator is back, from the guest: 25565 on the PC works,
   3389 and 445 fail. Do the same with the PC's service restarted
   while the coordinator is stopped (on a PC that hosts both, stop
   `serve` first): the guest still reaches 25565 and nothing else.
   Start `serve` again; nothing changes.
5. The first restart after installing this version starts from a
   `peers.json` without roles: until the first sync the peers only
   answer (fail closed), as before; from the next restart on, step 4
   holds.

### 6.10 Share folders from the window (P3-03)

Needs the PC and the laptop, both your own devices, with the service
installed. Here the laptop only checks that the port answers; browsing
from it is section 6.11.

1. Deploy the build on the PC. If the service was installed before this
   version, in an administrator terminal: `ArcadiaNexus.exe service
   uninstall`, `service install` (it says the firewall rule was added),
   `service start`.
2. `netsh advfirewall firewall show rule name="Arcadia Nexus file service"`
   shows one rule: In, Allow, TCP 41642, both addresses 100.64.0.0/16.
3. Open the window, **Files**. The tab "This computer shares" says that
   no folder is shared, with no warning.
4. "Choose..." opens Windows' picker and the window keeps responding.
   Pick a test folder such as `D:\Test`. "Who will see it" lists your own
   devices and no guest. Press "Share folder" and **decline** the prompt:
   a short note, nothing changes, the form keeps its values. Press it
   again and accept: the folder is in the list and the banner turns green.
5. Type `C:\`, `C:\Windows`, `C:\Users\<you>` and `D:\Test` again: each
   is refused with its reason and the button stays off.
6. From the laptop, `Test-NetConnection 100.64.0.1 -Port 41642` succeeds.
   From a guest it fails. On the PC's LAN address it fails too.
7. "Change": pick "Read and write" and save. It asks first; accept both
   questions and the badge changes. Change the name as well.
8. In a terminal that is **not** elevated:
   `Add-Content "$env:ProgramData\Arcadia Nexus\Agent\shares.toml" "x"` and
   `New-Item "$env:ProgramData\Arcadia Nexus\Agent\test.txt"` both fail
   with "access denied".
   `icacls "$env:ProgramData\Arcadia Nexus\Agent"` shows full control for
   SYSTEM and Administrators only, and read for Users.
9. Rename `D:\Test` in Explorer: within a few seconds the row says the
   folder is not found. Rename it back: it is shared again.
10. As administrator, add an entry with `id = "Bad Id"` to
    `shares.toml`. The screen says that one entry cannot be used and the
    other buttons are off. "Clean up the list" keeps the good entries, and
    `shares.toml.old-...` is next to the file.
11. "Stop sharing", confirm, accept: the row goes away and the folder's
    files are still there. Share the same folder again: its id in
    `shares.toml` is a new one.
12. On a guest's PC there is no "Files" in the navigation.
13. Check the three themes in Settings, in Spanish and English.

### 6.11 Browse another device's folders (P3-04)

Needs the PC and the laptop with this version, both your own devices, the
service running on both, and section 6.10 done. On the **PC** share two
folders: `D:\Test` as "Test" with read and write, and `D:\Fotos` as
"Fotos", read-only. Put a file of at least 5 GB in `D:\Test`:
`fsutil file createnew D:\Test\big.bin 5368709120`. Everything else is done
on the **laptop**, in **Files > Browse**.

1. **Browse.** The PC is in the list with "direct" or "via relay", and
   no guest and not the laptop itself. Open "Test": name, size and date
   are right. Sort by each column. Go into a folder and back with the
   path at the top, then with only the keyboard (Tab to the list, arrows,
   Enter, Backspace).
2. **Large download with Wi-Fi cut.** Choose `big.bin`, "Download", pick a
   folder. At about 30 % turn Wi-Fi off for 30 s: the row says that there
   is no connection and when it tries again. Turn it on: it goes on from
   where it was, not from 0. At the end it says "verified". Compare
   `Get-FileHash` of both files. Meanwhile open Devices, then close the
   window to the tray and open it again: the transfer kept going.
3. **Upload to read-write.** In "Test", "Upload" > "Files..." with two
   files, then "A folder...", then drag a file from Windows onto the
   list. All three appear in the list by themselves and in `D:\Test` on
   the PC.
4. **Refused upload to read-only.** Open "Fotos": Upload, New folder,
   Rename, Move and Delete are off and say why. Drag a file onto it: it
   is refused and nothing is on the PC. Then open "Test" on the laptop,
   change it to read-only on the PC, and at once try "New folder": the
   PC refuses it and the buttons turn off. Change it back.
5. **Existing file.** Upload a file that is already in "Test", with other
   contents. The question says that a replaced file does not go to the
   trash. "Skip": the PC's file is the same. Again, "Keep both": there is
   a `name (2)`. Again, "Replace": the contents are the new ones and
   the trash has no copy. Do the same with a download.
6. **Cancel leaves nothing.** Start downloading `big.bin` again to an
   empty folder and cancel it. `Get-ChildItem -Force` there shows no
   `.nexus-part`. Copy `big.bin` to the laptop, upload it under another
   name, and cancel at about 20 %: `Get-ChildItem -Force D:\Test` on the
   PC shows no `.nexus-part` either.
7. **Trash.** Delete a file and a folder: the question names both.
   "Trash (2)" lists them. Restore the folder: it is back. Create a new
   file with the name of the deleted one, then restore: it offers
   "name (restored)" and the new file is untouched. Delete another file
   and "Delete for good"; then "Empty the trash". Each asks first.
8. **Over the relay.** Connect the laptop through a phone's hotspot (or
   block UDP as in section 6.3) until the PC says "via relay". Repeat
   step 2 with a file of about 500 MB and step 3 with a small file.
9. **Quit with transfers.** During a download choose "Quit" in the tray:
   the window asks and says that downloads start over. "Keep it open"
   changes nothing. "Quit anyway": window and icon go at once, and after
   a few seconds there is no `ArcadiaNexus.exe` window process and no
   `.nexus-part`. Do it with an upload, start the app, upload the same
   file: it goes on from where it was.
10. **Offline.** Turn the PC off, or stop its service. Within about 3 min
    it says "seen ... ago", opening a folder says it is offline, and
    after it is back the folder loads by itself.
11. On a guest's PC there is no "Files" in the navigation.
12. Check the three themes, in Spanish and English, at the smallest
    window size too.

### 6.12 Can the own remote screen work here? (P4-01)

Once on the PC and once on the laptop, sitting in front of it (not over
Remote Desktop). About 5 minutes, plus about 2 to build. Save your work and
close anything private first: the test keeps small pictures of the screen.

1. In a normal terminal, build it:
   ```
   cd "D:\Development\Arcadia Nexus\Repo"
   cargo build --release -p nexus-screen --example screen_probe
   ```
2. Open the Start menu, type `terminal`, choose "Run as administrator" and:
   ```
   cd "D:\Development\Arcadia Nexus\Repo"
   .\target\release\examples\screen_probe.exe
   ```
   It speaks the language of Windows; `--lang en` or `--lang es` changes it.
   It says what it will do and waits for Enter.
3. **Normal desktop.** Press Enter and touch nothing for about 20 s. A small
   window with moving gold bars opens; the mouse moves into it.
4. **UAC prompt.** Press Enter, then Start menu > `cmd` > "Run as
   administrator". Do not answer the prompt: within about 10 s it closes by
   itself. If it is still there after 20 s, choose "No".
5. **Lock screen.** Read the text first, it is not visible while locked. If
   the PC recognizes your face, cover the camera. Press Enter, then Win+L, and
   touch nothing for 40 s: the cover lifts and two characters appear in the
   field and go away. After two beeps, or 40 s, sign in as always.
6. The terminal shows the result and writes it in English to
   `screen-probe-result.txt`. Look at the pictures in
   `screen-probe-pictures` (4, 5 and 6 are the sign-in field before typing,
   after typing and after deleting) and compare them with the answers. Then
   type D (B in Spanish) and Enter to delete them.
7. Check that nothing is left: `sc.exe query ArcadiaNexusScreenProbe` says
   error 1060, and `Test-Path "$env:ProgramData\ArcadiaNexusScreenProbe"` is
   `False`. Otherwise, or if the test was interrupted:
   `.\target\release\examples\screen_probe.exe clean`.
8. Send the contents of `screen-probe-result.txt` to the coordinator. It has
   the Windows build, the graphics card, the answers and the times, and no
   names, paths or addresses. Neither file is ever committed (`.gitignore`).

`screen_probe.exe local` measures only the speed, without administrator,
input or pictures (under 30 s).

What the answers mean for the design:

| Result | Meaning |
|--------|---------|
| Normal desktop: picture, click and keyboard "yes" | The service + helper design works; P4-03 and P4-04 can be built on it |
| Normal desktop: picture "no" | Capture has to change (another card on a laptop with two, or Windows Graphics Capture) before anything else |
| UAC prompt: picture and keyboard "yes" | Prompts can be seen and answered from the other device |
| UAC prompt: picture "yes", keyboard "no" | The session shows the prompt, but someone at the PC has to answer it |
| UAC prompt: "the secure desktop did not appear in time" | Nobody opened a prompt in time (repeat it), or UAC does not use the secure desktop there (line "UAC on the secure desktop: no") |
| Lock screen: field "yes" | The PC can be unlocked from the other device; the lock screen can be in the phase |
| Lock screen: field "no", keyboard "yes" | Windows keeps the sign-in field for local keyboards (KB5080542): only a PC that is already unlocked can be used. We do not work around it |
| Lock screen: field and keyboard "no" | Same for the phase; the lock screen can be shown but not used |
| Lock screen: "unclear" or "not tested" | Look at the notes below the table and at pictures 4 to 6, and repeat it once |
| Capture back in under about 500 ms | A short freeze when Windows switches; no special screen needed. Longer: the session window needs a "Windows is switching" notice |
| Hardware encoder with low latency, worst time under 16 ms | 60 pictures per second at full size |
| No hardware encoder, or it fails | The software encoder is the plan: its average has to stay under 33 ms (30 pictures per second), otherwise smaller pictures |

The encoding times go from the captured picture on the graphics card to
finished H.264, colour conversion included, with the whole picture scrolling:
harder than normal work, easier than a video on the full screen. The first
picture is listed apart because the encoder is still starting.

Limits: only the main screen is tested, and a UAC prompt can open on another
one (the keyboard answer is still right). An answer about the field comes
from comparing pictures, so pictures 4 to 6 decide in case of doubt.

Results:

- PC: pending.
- Laptop: pending.
- Speed only (`local`, no administrator), 2026-12-22, Windows 11 Pro 26H2
  build 26300, AMD Radeon 780M, 1920x1200 at 144 Hz: 144 pictures captured
  per second; hardware `AMDh264Encoder` 7 ms on average, 16 ms worst, low
  latency accepted; software encoder 7 ms on average, 13 ms worst, low
  latency accepted; copy of a picture to memory 4 to 6 ms.

## 7. Libraries planned (all MIT/Apache/BSD compatible)

boringtun (WireGuard), wintun (adapter; its DLL is redistributable),
tokio, axum, rusqlite (bundled SQLite), rustls, serde, egui/eframe,
tray-icon (with muda), windows-service, windows-sys (Win32 APIs). Check
each new dependency's licence. Fonts are assets with their own
licences: the window ships only the bundled theme fonts (SIL OFL 1.1);
egui's default fonts are left out (see the P1-07 section).
