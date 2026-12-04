//! End to end: the real HTTPS server on 127.0.0.1 with a random port and a
//! temporary data folder, called by a tiny HTTP/1.1 client that pins the
//! certificate fingerprint like the agent will.

use std::net::SocketAddr;
use std::sync::Arc;

use nexus_coord::api::Role;
use nexus_coord::store::Store;
use nexus_coord::{cli, server, tls};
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

#[tokio::test]
async fn register_list_update_and_whoami() {
    let coord = start(None).await;
    let owner_invite = coord.store.create_invite(Role::Owner, &[]).unwrap();
    let laptop_invite = coord.store.create_invite(Role::Owner, &[]).unwrap();
    let guest_invite = coord.store.create_invite(Role::Guest, &[25565]).unwrap();

    let (status, info) = coord.call("GET", "/v1/info", None, None).await;
    assert_eq!(status, 200);
    assert_eq!(info["api"], 1);

    // Register the PC (owner), a friend (guest) and the laptop (owner).
    let (status, pc) = coord.register(&owner_invite, KEY_PC, "PC").await;
    assert_eq!(status, 200, "{pc}");
    assert_eq!(pc["virtual_ip"], "100.64.0.1");
    assert_eq!(pc["role"], "owner");
    let pc_secret = pc["secret"].as_str().unwrap().to_string();

    let (status, friend) = coord.register(&guest_invite, KEY_FRIEND, "Friend").await;
    assert_eq!(status, 200, "{friend}");
    assert_eq!(friend["virtual_ip"], "100.64.0.2");
    assert_eq!(friend["role"], "guest");
    assert_eq!(friend["ports"], json!([25565]));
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
    let spare = coord.store.create_invite(Role::Owner, &[]).unwrap();
    let (status, err) = coord.register(&spare, "not-a-key", "X").await;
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

    // Owners see every other device; guests see only owner devices.
    let (status, peers) = coord.call("GET", "/v1/peers", Some(&pc_secret), None).await;
    assert_eq!(status, 200, "{peers}");
    assert_eq!(peers["me"]["name"], "PC");
    assert_eq!(names(&peers), ["Friend", "Laptop", "Spare"]);
    let friend_seen = peers["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Friend")
        .unwrap();
    assert_eq!(friend_seen["ports"], json!([25565]));
    assert_eq!(friend_seen["public_key"], KEY_FRIEND);
    assert!(friend_seen.get("secret").is_none());

    let (status, peers) = coord
        .call("GET", "/v1/peers", Some(&friend_secret), None)
        .await;
    assert_eq!(status, 200);
    assert_eq!(peers["me"]["role"], "guest");
    assert_eq!(names(&peers), ["Laptop", "PC", "Spare"]);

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
    let pc_seen = peers["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "PC")
        .unwrap();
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
    let invite = first.store.create_invite(Role::Owner, &[]).unwrap();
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

#[test]
fn invite_command_creates_a_token_that_registers() {
    let dir = tempfile::tempdir().unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_nexus-coord"))
        .args([
            "invite",
            "--role",
            "guest",
            "--ports",
            "25565",
            "--lang",
            "en",
            "--data-dir",
        ])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains("Certificate fingerprint (SHA-256): "),
        "{stdout}"
    );
    assert!(stdout.contains("25565"), "{stdout}");
    let token = stdout
        .lines()
        .map(str::trim)
        .find(|l| nexus_coord::token::is_well_formed(l))
        .expect("token line");

    let store = Store::open(&dir.path().join(cli::DB_FILE)).unwrap();
    let reg = store.register(token, KEY_FRIEND, "Friend").unwrap();
    assert_eq!(reg.role, Role::Guest);
    assert_eq!(reg.ports, vec![25565]);

    // Guests without ports are refused, in the chosen language.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_nexus-coord"))
        .args(["invite", "--role", "guest", "--lang", "es", "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("puertos"));
}
