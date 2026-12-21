//! End to end: the real HTTPS server on 127.0.0.1 with a random port and a
//! temporary data folder, called by a tiny HTTP/1.1 client that pins the
//! certificate fingerprint like the agent will.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use nexus_coord::store::{self, Store};
use nexus_coord::{cli, server, tls, token};
use nexus_core::device::{DeviceId, Role};
use nexus_core::identity::PublicKey;
use nexus_core::invite::InviteCode;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;

const KEY_PC: &str = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=";
const KEY_FRIEND: &str = "ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8=";
const KEY_LAPTOP: &str = "QEFCQ0RFRkdISUpLTE1OT1BRUlNUVVZXWFlaW1xdXl8=";
const KEY_OTHER: &str = "YGFiY2RlZmdoaWprbG1ub3BxcnN0dXZ3eHl6e3x9fn8=";

struct Coord {
    addr: SocketAddr,
    fingerprint: String,
    store: Arc<Store>,
    handle: axum_server::Handle<SocketAddr>,
    /// The data folder; deleted when the coordinator is dropped.
    dir: Option<tempfile::TempDir>,
}

impl Drop for Coord {
    fn drop(&mut self) {
        self.handle.shutdown();
    }
}

/// Starts a coordinator on a fresh data folder (or `dir`, if given).
async fn start(dir: Option<tempfile::TempDir>) -> Coord {
    let dir = dir.unwrap_or_else(|| tempfile::tempdir().unwrap());
    let material = tls::load_or_create(dir.path()).unwrap();
    let store = Arc::new(Store::open(&dir.path().join(cli::DB_FILE)).unwrap());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = axum_server::Handle::new();
    let serving = server::serve(listener, store.clone(), &material, handle.clone()).unwrap();
    tokio::spawn(serving);
    Coord {
        addr,
        fingerprint: material.fingerprint,
        store,
        handle,
        dir: Some(dir),
    }
}

/// One HTTPS request; returns the status and the JSON body (or Null).
async fn call_pinned(
    addr: SocketAddr,
    fingerprint: &str,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> std::io::Result<(u16, Value)> {
    let tcp = tokio::net::TcpStream::connect(addr).await?;
    let connector = TlsConnector::from(tls::pinned_client_config(fingerprint)?);
    let name = ServerName::try_from("arcadia-nexus-coordinator").unwrap();
    let mut stream = connector.connect(name, tcp).await?;

    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: coordinator\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    if !body.is_empty() {
        req.push_str("Content-Type: application/json\r\n");
    }
    if let Some(secret) = bearer {
        req.push_str(&format!("Authorization: Bearer {secret}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(&body);
    stream.write_all(req.as_bytes()).await?;

    let mut raw = Vec::new();
    match stream.read_to_end(&mut raw).await {
        Ok(_) => {}
        // The server may close without a TLS close_notify; we have the data.
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && !raw.is_empty() => {}
        Err(e) => return Err(e),
    }
    let text = String::from_utf8(raw).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").expect("http response");
    let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
    let json = if body.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).unwrap_or(Value::String(body.to_string()))
    };
    Ok((status, json))
}

/// A device registered through the API.
struct Dev {
    id: DeviceId,
    secret: String,
}

impl Coord {
    async fn call(
        &self,
        method: &str,
        path: &str,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> (u16, Value) {
        call_pinned(self.addr, &self.fingerprint, method, path, bearer, body)
            .await
            .unwrap()
    }

    async fn register(&self, invite: &str, key: &str, name: &str) -> (u16, Value) {
        let body = json!({ "invite": invite, "public_key": key, "name": name });
        self.call("POST", "/v1/register", None, Some(body)).await
    }

    /// Invites and registers a device with `role`.
    async fn join(&self, role: &Role, key: &str, name: &str) -> Dev {
        let invite = self.store.create_invite(role).unwrap();
        let (status, reg) = self.register(&invite, key, name).await;
        assert_eq!(status, 200, "{reg}");
        Dev {
            id: DeviceId(reg["device_id"].as_u64().unwrap()),
            secret: reg["secret"].as_str().unwrap().to_string(),
        }
    }

    async fn peers(&self, dev: &Dev) -> Value {
        let (status, peers) = self.call("GET", "/v1/peers", Some(&dev.secret), None).await;
        assert_eq!(status, 200, "{peers}");
        peers
    }
}

fn names(peers: &Value) -> Vec<String> {
    let mut v: Vec<String> = peers["peers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap().to_string())
        .collect();
    v.sort();
    v
}

fn peer<'a>(peers: &'a Value, name: &str) -> &'a Value {
    peers["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == name)
        .unwrap_or_else(|| panic!("{name} not in {peers}"))
}

#[tokio::test]
async fn register_list_update_and_whoami() {
    let coord = start(None).await;
    let owner_invite = coord.store.create_invite(&Role::Owner).unwrap();
    let laptop_invite = coord.store.create_invite(&Role::Owner).unwrap();

    let (status, info) = coord.call("GET", "/v1/info", None, None).await;
    assert_eq!(status, 200);
    assert_eq!(
        info,
        json!({"service": "arcadia-nexus-coordinator", "version": nexus_core::version(), "api": 1})
    );

    // Register the PC (owner), then a friend (guest with 25565 on the PC)
    // and the laptop (owner).
    let (status, pc) = coord.register(&owner_invite, KEY_PC, "PC").await;
    assert_eq!(status, 200, "{pc}");
    assert_eq!(pc["device_id"], 1);
    assert_eq!(pc["virtual_ip"], "100.64.0.1");
    assert_eq!(pc["role"], json!({"kind": "owner"}));
    let pc_secret = pc["secret"].as_str().unwrap().to_string();

    let guest_role = Role::guest([(DeviceId(1), [25565])]);
    let guest_invite = coord.store.create_invite(&guest_role).unwrap();
    let (status, friend) = coord.register(&guest_invite, KEY_FRIEND, "Friend").await;
    assert_eq!(status, 200, "{friend}");
    assert_eq!(friend["virtual_ip"], "100.64.0.2");
    assert_eq!(
        friend["role"],
        json!({"kind": "guest", "access": [{"device": 1, "ports": [25565]}]})
    );
    assert!(friend["secret"].as_str().is_some());
    let friend_secret = friend["secret"].as_str().unwrap().to_string();

    let (status, laptop) = coord.register(&laptop_invite, KEY_LAPTOP, "Laptop").await;
    assert_eq!(status, 200, "{laptop}");
    assert_eq!(laptop["virtual_ip"], "100.64.0.3");
    let laptop_secret = laptop["secret"].as_str().unwrap().to_string();

    // A used invite cannot be reused, an unknown one is refused.
    let (status, err) = coord.register(&guest_invite, KEY_OTHER, "Again").await;
    assert_eq!((status, err["error"].as_str()), (403, Some("invite_used")));
    let (status, err) = coord.register(&"x".repeat(43), KEY_OTHER, "Nobody").await;
    assert_eq!(
        (status, err["error"].as_str()),
        (403, Some("invite_unknown"))
    );
    let (status, err) = coord.register("short", KEY_OTHER, "Nobody").await;
    assert_eq!(
        (status, err["error"].as_str()),
        (400, Some("invalid_invite"))
    );

    // Bad input is refused before the invite is spent.
    let spare = coord.store.create_invite(&Role::Owner).unwrap();
    let (status, err) = coord.register(&spare, "not-a-key", "X").await;
    assert_eq!(
        (status, err["error"].as_str()),
        (400, Some("invalid_public_key"))
    );
    let zeros = PublicKey::from_bytes([0; 32]).to_base64();
    let (status, err) = coord.register(&spare, &zeros, "X").await;
    assert_eq!(
        (status, err["error"].as_str()),
        (400, Some("invalid_public_key"))
    );
    let (status, err) = coord.register(&spare, KEY_OTHER, "  ").await;
    assert_eq!((status, err["error"].as_str()), (400, Some("invalid_name")));
    let (status, err) = coord.register(&spare, KEY_PC, "Copy").await;
    assert_eq!(
        (status, err["error"].as_str()),
        (409, Some("public_key_taken"))
    );
    let (status, err) = coord
        .call("POST", "/v1/register", None, Some(json!({"invite": 1})))
        .await;
    assert_eq!((status, err["error"].as_str()), (400, Some("bad_json")));
    let (status, _) = coord.register(&spare, KEY_OTHER, "Spare").await;
    assert_eq!(status, 200);

    // Owners see every other device and reach every port; they see each
    // guest's access so they can enforce it.
    let (status, peers) = coord.call("GET", "/v1/peers", Some(&pc_secret), None).await;
    assert_eq!(status, 200, "{peers}");
    assert_eq!(peers["me"]["name"], "PC");
    assert_eq!(peers["me"]["device_id"], 1);
    assert_eq!(names(&peers), ["Friend", "Laptop", "Spare"]);
    let friend_seen = peer(&peers, "Friend");
    assert_eq!(friend_seen["role"], friend["role"]);
    assert_eq!(friend_seen["public_key"], KEY_FRIEND);
    assert_eq!(friend_seen["virtual_ip"], "100.64.0.2");
    assert_eq!(friend_seen["endpoint"], Value::Null);
    assert_eq!(friend_seen["reach"], json!({"kind": "all"}));
    assert!(friend_seen.get("secret").is_none());

    // The guest sees only the PC, with its port.
    let (status, peers) = coord
        .call("GET", "/v1/peers", Some(&friend_secret), None)
        .await;
    assert_eq!(status, 200);
    assert_eq!(peers["me"]["role"], friend["role"]);
    assert_eq!(names(&peers), ["PC"]);
    assert_eq!(
        peer(&peers, "PC")["reach"],
        json!({"kind": "ports", "ports": [25565]})
    );

    // Auth is required and checked.
    let (status, err) = coord.call("GET", "/v1/peers", None, None).await;
    assert_eq!((status, err["error"].as_str()), (401, Some("unauthorized")));
    let (status, _) = coord
        .call("GET", "/v1/peers", Some(&"y".repeat(43)), None)
        .await;
    assert_eq!(status, 401);

    // Endpoint update shows up for peers.
    let ep = json!({ "endpoint": "203.0.113.7:41641" });
    let (status, _) = coord
        .call("PUT", "/v1/endpoint", Some(&pc_secret), Some(ep))
        .await;
    assert_eq!(status, 204);
    let bad = json!({ "endpoint": "0.0.0.0:0" });
    let (status, err) = coord
        .call("PUT", "/v1/endpoint", Some(&pc_secret), Some(bad))
        .await;
    assert_eq!(
        (status, err["error"].as_str()),
        (400, Some("invalid_endpoint"))
    );
    let (_, peers) = coord
        .call("GET", "/v1/peers", Some(&laptop_secret), None)
        .await;
    let pc_seen = peer(&peers, "PC");
    assert_eq!(pc_seen["endpoint"], "203.0.113.7:41641");
    assert!(pc_seen["endpoint_updated"].as_i64().is_some());

    // whoami reports the TCP source address the server sees.
    let (status, me) = coord
        .call("GET", "/v1/whoami", Some(&laptop_secret), None)
        .await;
    assert_eq!(status, 200);
    assert_eq!(me["device_id"], laptop["device_id"]);
    let seen: SocketAddr = me["address"].as_str().unwrap().parse().unwrap();
    assert_eq!(seen.ip().to_string(), "127.0.0.1");
    assert_ne!(seen.port(), coord.addr.port());

    let (status, err) = coord.call("GET", "/v1/nothing", None, None).await;
    assert_eq!((status, err["error"].as_str()), (404, Some("not_found")));
}

#[tokio::test]
async fn guest_with_25565_on_the_pc_sees_and_gets_only_the_pc() {
    let coord = start(None).await;
    let pc = coord.join(&Role::Owner, KEY_PC, "PC").await;
    let laptop = coord.join(&Role::Owner, KEY_LAPTOP, "Laptop").await;
    let minecraft = Role::guest([(pc.id, [25565])]);
    let friend = coord.join(&minecraft, KEY_FRIEND, "Friend").await;
    let other = coord.join(&minecraft, KEY_OTHER, "Other friend").await;

    for guest in [&friend, &other] {
        let peers = coord.peers(guest).await;
        // Not the laptop, not the other guest.
        assert_eq!(names(&peers), ["PC"], "{peers}");
        let seen = peer(&peers, "PC");
        assert_eq!(seen["device_id"], pc.id.0);
        assert_eq!(seen["public_key"], KEY_PC);
        assert_eq!(seen["virtual_ip"], "100.64.0.1");
        assert_eq!(seen["reach"], json!({"kind": "ports", "ports": [25565]}));
    }

    // Both owner devices still see everyone, with every port.
    for owner in [&pc, &laptop] {
        let peers = coord.peers(owner).await;
        assert_eq!(peers["peers"].as_array().unwrap().len(), 3, "{peers}");
        for p in peers["peers"].as_array().unwrap() {
            assert_eq!(p["reach"], json!({"kind": "all"}));
        }
    }
}

#[tokio::test]
async fn guest_with_ports_on_both_owner_devices_sees_both() {
    let coord = start(None).await;
    let pc = coord.join(&Role::Owner, KEY_PC, "PC").await;
    let laptop = coord.join(&Role::Owner, KEY_LAPTOP, "Laptop").await;
    let role = Role::guest([(pc.id, vec![25565]), (laptop.id, vec![8080, 8081])]);
    let friend = coord.join(&role, KEY_FRIEND, "Friend").await;
    let _other = coord
        .join(&Role::guest([(pc.id, [25565])]), KEY_OTHER, "Other friend")
        .await;

    let peers = coord.peers(&friend).await;
    assert_eq!(names(&peers), ["Laptop", "PC"]);
    assert_eq!(
        peer(&peers, "PC")["reach"],
        json!({"kind": "ports", "ports": [25565]})
    );
    assert_eq!(
        peer(&peers, "Laptop")["reach"],
        json!({"kind": "ports", "ports": [8080, 8081]})
    );
}

/// Writes a version 1 database (P1-02 schema): PC and laptop (owners), two
/// guests with the global port list 25565, and an unused guest invite.
fn write_v1_database(dir: &Path, secrets: &[&str; 4], invite: &str) {
    let conn = rusqlite::Connection::open(dir.join(cli::DB_FILE)).unwrap();
    conn.execute_batch(store::MIGRATIONS[0]).unwrap();
    conn.pragma_update(None, "user_version", 1).unwrap();
    let rows = [
        (1, "PC", KEY_PC, "owner", ""),
        (2, "Friend", KEY_FRIEND, "guest", "25565"),
        (3, "Laptop", KEY_LAPTOP, "owner", ""),
        (4, "Other friend", KEY_OTHER, "guest", "25565,25575"),
    ];
    for ((id, name, key, role, ports), secret) in rows.into_iter().zip(secrets) {
        conn.execute(
            "INSERT INTO devices (id, name, public_key, virtual_ip, role, ports, secret_hash, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
            rusqlite::params![
                id,
                name,
                key,
                format!("100.64.0.{id}"),
                role,
                ports,
                token::hash(secret)
            ],
        )
        .unwrap();
    }
    // Made an hour ago, so still valid once invites expire after 24 h
    // (schema 4).
    conn.execute(
        "INSERT INTO invites (token_hash, role, ports, created_at) VALUES (?1, 'guest', '25565', ?2)",
        rusqlite::params![token::hash(invite), store::now() - 3600],
    )
    .unwrap();
}

#[tokio::test]
async fn version_1_database_upgrades_guests_to_every_owner_device() {
    let dir = tempfile::tempdir().unwrap();
    let secrets = ["a", "b", "c", "d"].map(|c| c.repeat(43));
    let invite = "i".repeat(43);
    write_v1_database(
        dir.path(),
        &[&secrets[0], &secrets[1], &secrets[2], &secrets[3]],
        &invite,
    );

    let coord = start(Some(dir)).await;
    assert_eq!(coord.store.version().unwrap(), store::schema_version());
    let dev = |i: usize| Dev {
        id: DeviceId(i as u64 + 1),
        secret: secrets[i].clone(),
    };

    // The old guest keeps 25565 on both owner devices, and still does not
    // see the other guest.
    let peers = coord.peers(&dev(1)).await;
    assert_eq!(names(&peers), ["Laptop", "PC"]);
    assert_eq!(
        peers["me"]["role"],
        json!({"kind": "guest", "access": [
            {"device": 1, "ports": [25565]},
            {"device": 3, "ports": [25565]}
        ]})
    );
    for name in ["PC", "Laptop"] {
        assert_eq!(
            peer(&peers, name)["reach"],
            json!({"kind": "ports", "ports": [25565]})
        );
    }
    let peers = coord.peers(&dev(3)).await;
    assert_eq!(
        peer(&peers, "PC")["reach"],
        json!({"kind": "ports", "ports": [25565, 25575]})
    );

    // Owners are unchanged.
    let peers = coord.peers(&dev(0)).await;
    assert_eq!(names(&peers), ["Friend", "Laptop", "Other friend"]);

    // The unused v1 invite still registers, with 25565 on both owners.
    let key = PublicKey::from_bytes([77; 32]).to_base64();
    let (status, reg) = coord.register(&invite, &key, "New friend").await;
    assert_eq!(status, 200, "{reg}");
    assert_eq!(
        reg["role"],
        json!({"kind": "guest", "access": [
            {"device": 1, "ports": [25565]},
            {"device": 3, "ports": [25565]}
        ]})
    );
}

#[tokio::test]
async fn wrong_fingerprint_is_refused() {
    let coord = start(None).await;
    let wrong = "AB:".repeat(31) + "AB";
    let result = call_pinned(coord.addr, &wrong, "GET", "/v1/info", None, None).await;
    assert!(
        result.is_err(),
        "a client pinning another fingerprint must not connect"
    );
}

#[tokio::test]
async fn data_survives_a_restart_with_the_same_certificate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_path_buf();
    let first = start(Some(dir)).await;
    let invite = first.store.create_invite(&Role::Owner).unwrap();
    let (status, pc) = first.register(&invite, KEY_PC, "PC").await;
    assert_eq!(status, 200);
    let fingerprint = first.fingerprint.clone();
    // Keep the folder: take it out of the first coordinator, then stop it.
    let mut first = first;
    let dir = first.dir.take().unwrap();
    drop(first);
    assert_eq!(dir.path(), path);

    let second = start(Some(dir)).await;
    assert_eq!(second.fingerprint, fingerprint);
    let secret = pc["secret"].as_str().unwrap();
    let (status, peers) = second.call("GET", "/v1/peers", Some(secret), None).await;
    assert_eq!(status, 200);
    assert_eq!(peers["me"]["virtual_ip"], "100.64.0.1");
}

/// Runs the coordinator binary on `dir`; returns exit code, stdout, stderr.
fn run_coord(dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_nexus-coord"))
        .args(args)
        .arg("--data-dir")
        .arg(dir)
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

#[test]
fn invite_and_devices_commands() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(cli::DB_FILE);
    let key = |s: &str| PublicKey::from_base64(s).unwrap();

    // No address for the codes yet: refused with how to set it, and no
    // invite is written.
    let (code, _, stderr) = run_coord(dir.path(), &["invite", "--role", "owner", "--lang", "en"]);
    assert_eq!(code, Some(1));
    assert!(
        stderr.contains("address set example.duckdns.org:8443"),
        "{stderr}"
    );
    let (code, stdout, _) = run_coord(dir.path(), &["address", "--lang", "en"]);
    assert_eq!(code, Some(0));
    assert!(stdout.contains("none is set"), "{stdout}");
    let (code, stdout, stderr) = run_coord(
        dir.path(),
        &["address", "set", "Example.DuckDNS.org:8443", "--lang", "en"],
    );
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stdout.contains("example.duckdns.org:8443"), "{stdout}");
    let (_, stdout, _) = run_coord(dir.path(), &["address", "show", "--lang", "es"]);
    assert!(
        stdout.contains("example.duckdns.org:8443") && stdout.contains("address set"),
        "{stdout}"
    );

    // No devices yet: a hint, and a guest invite naming device 1 fails.
    let (code, stdout, _) = run_coord(dir.path(), &["devices", "--lang", "en"]);
    assert_eq!(code, Some(0));
    assert!(stdout.contains("No devices registered yet"), "{stdout}");
    let (code, _, stderr) = run_coord(
        dir.path(),
        &[
            "invite", "--role", "guest", "--device", "1", "--ports", "25565", "--lang", "en",
        ],
    );
    assert_eq!(code, Some(1));
    assert!(stderr.contains("There is no device 1"), "{stderr}");

    // An owner invite from the command line registers the PC: the code
    // carries the address, the fingerprint and the token.
    let (code, stdout, stderr) = run_coord(dir.path(), &["invite", "--role", "owner"]);
    assert_eq!(code, Some(0), "{stderr}");
    let code_in = |out: &str| {
        let line = out
            .lines()
            .map(str::trim)
            .find(|l| l.starts_with("nexus1:"))
            .expect("code line");
        let code = InviteCode::parse(line).unwrap();
        assert_eq!(code.coordinator(), "example.duckdns.org:8443");
        code
    };
    let owner_code = code_in(&stdout);
    assert!(
        stdout.contains(&owner_code.fingerprint_text()),
        "the fingerprint printed is the one in the code: {stdout}"
    );
    assert!(!stdout.contains(&owner_code.token_text()), "no bare token");
    let pc = Store::open(&db)
        .unwrap()
        .register(&owner_code.token_text(), &key(KEY_PC), "PC")
        .unwrap();
    assert_eq!(pc.role, Role::Owner);

    // A guest invite for 25565 on the PC.
    let (code, stdout, stderr) = run_coord(
        dir.path(),
        &[
            "invite", "--role", "guest", "--device", "1", "--ports", "25565", "--lang", "en",
        ],
    );
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains("Certificate fingerprint (SHA-256): "),
        "{stdout}"
    );
    assert!(
        stdout.contains("PC #1 (100.64.0.1), ports 25565"),
        "{stdout}"
    );
    assert!(
        stdout.contains("Valid until ") && stdout.contains("UTC (in 24 h)"),
        "{stdout}"
    );
    assert!(stdout.contains("join --code"), "{stdout}");
    let friend = Store::open(&db)
        .unwrap()
        .register(&code_in(&stdout).token_text(), &key(KEY_FRIEND), "Friend")
        .unwrap();
    assert_eq!(friend.role, Role::guest([(DeviceId(1), [25565])]));

    // Unknown and guest devices are refused, in the chosen language, and
    // no invite is written.
    let (code, _, stderr) = run_coord(
        dir.path(),
        &[
            "invite", "--role", "guest", "--device", "99", "--ports", "25565", "--lang", "es",
        ],
    );
    assert_eq!(code, Some(1));
    assert!(stderr.contains("No existe el equipo 99"), "{stderr}");
    let friend_id = friend.device_id.to_string();
    let (code, _, stderr) = run_coord(
        dir.path(),
        &[
            "invite", "--role", "guest", "--device", &friend_id, "--ports", "25565", "--lang", "en",
        ],
    );
    assert_eq!(code, Some(1));
    assert!(stderr.contains("(Friend) is a guest"), "{stderr}");

    // Guests without a device are refused by the parser (exit code 2).
    let (code, _, stderr) = run_coord(
        dir.path(),
        &[
            "invite", "--role", "guest", "--ports", "25565", "--lang", "es",
        ],
    );
    assert_eq!(code, Some(2));
    assert!(stderr.contains("--device"), "{stderr}");

    // `devices` lists ids, IPs, roles and access.
    let (code, stdout, _) = run_coord(dir.path(), &["devices", "--lang", "en"]);
    assert_eq!(code, Some(0));
    let pc_line = stdout.lines().find(|l| l.starts_with("1 ")).unwrap();
    assert!(pc_line.contains("PC") && pc_line.contains("100.64.0.1"));
    assert!(pc_line.contains("owner"), "{stdout}");
    let friend_line = stdout.lines().find(|l| l.starts_with("2 ")).unwrap();
    assert!(friend_line.contains("guest"), "{stdout}");
    assert!(friend_line.ends_with("PC #1: 25565"), "{stdout}");
    let (_, stdout, _) = run_coord(dir.path(), &["devices", "--lang", "es"]);
    assert!(stdout.contains("IP virtual"), "{stdout}");
    assert!(stdout.contains("persona invitada"), "{stdout}");

    // `invites` lists them; a pending one can be revoked, a used one not.
    let (code, stdout, stderr) = run_coord(dir.path(), &["invite", "--role", "owner"]);
    assert_eq!(code, Some(0), "{stderr}");
    let laptop_code = code_in(&stdout);
    let (code, stdout, _) = run_coord(dir.path(), &["invites", "--lang", "en"]);
    assert_eq!(code, Some(0));
    assert!(stdout.contains("used by PC #1"), "{stdout}");
    assert!(stdout.contains("used by Friend #2"), "{stdout}");
    let pending = stdout
        .lines()
        .find(|l| l.contains("pending, expires in"))
        .unwrap_or_else(|| panic!("{stdout}"));
    let id = pending.split_whitespace().next().unwrap().to_string();
    assert!(!stdout.contains("nexus1:"), "{stdout}");
    let (code, stdout, _) = run_coord(dir.path(), &["invites", "revoke", &id, "--lang", "en"]);
    assert_eq!(code, Some(0));
    assert!(stdout.contains("no longer works"), "{stdout}");
    assert!(matches!(
        Store::open(&db)
            .unwrap()
            .register(&laptop_code.token_text(), &key(KEY_LAPTOP), "Laptop"),
        Err(store::StoreError::InviteRevoked)
    ));
    let (code, _, stderr) = run_coord(dir.path(), &["invites", "revoke", "1", "--lang", "en"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("already used"), "{stderr}");
    let (code, _, stderr) = run_coord(dir.path(), &["invites", "revoke", "99", "--lang", "es"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("No existe la invitación 99"), "{stderr}");

    // `devices access`: the guest's ports are replaced; the store (and so
    // the next peers answer) has them.
    let (code, stdout, stderr) = run_coord(
        dir.path(),
        &[
            "devices",
            "access",
            &friend_id,
            "--device",
            "1",
            "--ports",
            "25565,25575",
            "--lang",
            "en",
        ],
    );
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains("Friend (device #2) may now reach only:"),
        "{stdout}"
    );
    assert!(
        stdout.contains("PC #1 (100.64.0.1), ports 25565,25575"),
        "{stdout}"
    );
    assert!(stdout.contains("next sync"), "{stdout}");
    let me = Store::open(&db)
        .unwrap()
        .authenticate(&friend.secret)
        .unwrap()
        .unwrap();
    assert_eq!(me.role, Role::guest([(DeviceId(1), [25565, 25575])]));
    let (_, stdout, _) = run_coord(
        dir.path(),
        &[
            "devices", "access", &friend_id, "--device", "1", "--ports", "25565", "--lang", "es",
        ],
    );
    assert!(stdout.contains("ahora solo puede acceder a"), "{stdout}");
    // Refused, with nothing changed: an owner device as target, unknown
    // ids, a guest device in the access, no device at all.
    let refusals: [(&[&str], &str); 5] = [
        (
            &[
                "devices", "access", "1", "--device", "1", "--ports", "80", "--lang", "en",
            ],
            "Device 1 (PC) is one of your own devices",
        ),
        (
            &[
                "devices", "access", "99", "--device", "1", "--ports", "80", "--lang", "en",
            ],
            "There is no device 99",
        ),
        (
            &[
                "devices", "access", "2", "--device", "99", "--ports", "80", "--lang", "es",
            ],
            "No existe el equipo 99",
        ),
        (
            &[
                "devices", "access", "2", "--device", "2", "--ports", "80", "--lang", "en",
            ],
            "(Friend) is a guest",
        ),
        (
            &["devices", "access", "2", "--lang", "en"],
            "--device 1 --ports 25565",
        ),
    ];
    for (args, text) in refusals {
        let (code, _, stderr) = run_coord(dir.path(), args);
        assert_ne!(code, Some(0), "{args:?}");
        assert!(stderr.contains(text), "{args:?}: {stderr}");
    }
    let me = Store::open(&db)
        .unwrap()
        .authenticate(&friend.secret)
        .unwrap()
        .unwrap();
    assert_eq!(me.role, Role::guest([(DeviceId(1), [25565])]));

    // `devices remove`: the guest goes; the last owner device stays.
    let (code, stdout, stderr) = run_coord(
        dir.path(),
        &["devices", "remove", &friend_id, "--lang", "en"],
    );
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains("Friend (device #2) was removed"),
        "{stdout}"
    );
    assert!(Store::open(&db)
        .unwrap()
        .authenticate(&friend.secret)
        .unwrap()
        .is_none());
    let (code, _, stderr) = run_coord(dir.path(), &["devices", "remove", "1", "--lang", "en"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("last own device"), "{stderr}");
    let (code, _, stderr) = run_coord(dir.path(), &["devices", "remove", "2", "--lang", "en"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("There is no device 2"), "{stderr}");
    assert_eq!(Store::open(&db).unwrap().devices().unwrap().len(), 1);

    // `address clear` goes back to DuckDNS (none here).
    let (code, stdout, _) = run_coord(dir.path(), &["address", "clear", "--lang", "en"]);
    assert_eq!(code, Some(0));
    assert!(stdout.contains("none is set"), "{stdout}");
}
