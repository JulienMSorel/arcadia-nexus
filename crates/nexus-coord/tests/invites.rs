//! Invite codes and management end to end (P2-02): the real HTTPS server
//! on 127.0.0.1 with a temporary data folder. An owner device creates,
//! lists and revokes invites and removes devices over the API; a new
//! device joins with nothing but the decoded code; expired, revoked and
//! reused invites are refused with their own codes; guests get 403 on
//! every management call; a removed guest leaves every peers list, its
//! secret stops working and its relay connection is closed. An owner
//! device changes a guest's ports per device (P3-05) and the guest's next
//! peers answer follows; bad changes are refused and change nothing.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexus_coord::relay::{CloseReason, RelayEvent, RelayLog};
use nexus_coord::server::{InviteAddress, OutsidePorts};
use nexus_coord::store::{self, Store};
use nexus_coord::{cli, server, settings, tls};
use nexus_core::device::{DeviceId, Role};
use nexus_core::identity::PrivateKey;
use nexus_core::invite::InviteCode;
use nexus_core::proto::relay::UPGRADE;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;

const WAIT: Duration = Duration::from_secs(5);

struct Coord {
    addr: SocketAddr,
    fingerprint: String,
    store: Arc<Store>,
    events: Arc<Mutex<Vec<RelayEvent>>>,
    handle: axum_server::Handle<SocketAddr>,
    dir: tempfile::TempDir,
}

impl Drop for Coord {
    fn drop(&mut self) {
        self.handle.shutdown();
    }
}

/// A device registered through the API.
struct Dev {
    id: DeviceId,
    secret: String,
}

/// Starts a coordinator on `dir` (a fresh one if `None`); invite codes
/// carry `address` (`None`: the listener's own address).
async fn start_with(dir: Option<tempfile::TempDir>, address: Option<InviteAddress>) -> Coord {
    let dir = dir.unwrap_or_else(|| tempfile::tempdir().unwrap());
    let material = tls::load_or_create(dir.path()).unwrap();
    let store = Arc::new(Store::open(&dir.path().join(cli::DB_FILE)).unwrap());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = axum_server::Handle::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let log: RelayLog = Arc::new(move |e| sink.lock().unwrap().push(e));
    let ports = OutsidePorts::for_listener(&listener);
    let address = address.unwrap_or_else(|| InviteAddress::for_listener(&listener));
    let serving = server::serve_with_options(
        listener,
        store.clone(),
        &material,
        handle.clone(),
        log,
        ports,
        address,
    )
    .unwrap();
    tokio::spawn(serving);
    Coord {
        addr,
        fingerprint: material.fingerprint,
        store,
        events,
        handle,
        dir,
    }
}

async fn start() -> Coord {
    start_with(None, None).await
}

impl Coord {
    async fn tls(&self) -> TlsStream<tokio::net::TcpStream> {
        let tcp = tokio::net::TcpStream::connect(self.addr).await.unwrap();
        let connector = TlsConnector::from(tls::pinned_client_config(&self.fingerprint).unwrap());
        let name = ServerName::try_from("arcadia-nexus-coordinator").unwrap();
        connector.connect(name, tcp).await.unwrap()
    }

    /// One HTTPS request; the status and the JSON body (or Null).
    async fn call(
        &self,
        method: &str,
        path: &str,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut stream = self.tls().await;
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
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        match stream.read_to_end(&mut raw).await {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && !raw.is_empty() => {}
            Err(e) => panic!("{e}"),
        }
        let text = String::from_utf8(raw).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").expect("http response");
        let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
        let json = if body.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(body).unwrap_or(Value::String(body.to_string()))
        };
        (status, json)
    }

    async fn register(&self, invite: &str, name: &str) -> (u16, Value) {
        let key = PrivateKey::generate().public_key().to_base64();
        let body = json!({ "invite": invite, "public_key": key, "name": name });
        self.call("POST", "/v1/register", None, Some(body)).await
    }

    /// Joins with an invite made directly in the store.
    async fn join(&self, role: &Role, name: &str) -> Dev {
        let invite = self.store.create_invite(role).unwrap();
        let (status, reg) = self.register(&invite, name).await;
        assert_eq!(status, 200, "{reg}");
        dev(&reg)
    }

    async fn create_invite(&self, by: &Dev, role: Value) -> (u16, Value) {
        self.call(
            "POST",
            "/v1/invites",
            Some(&by.secret),
            Some(json!({ "role": role })),
        )
        .await
    }

    async fn peer_names(&self, of: &Dev) -> Vec<String> {
        let (status, peers) = self.call("GET", "/v1/peers", Some(&of.secret), None).await;
        assert_eq!(status, 200, "{peers}");
        let mut names: Vec<String> = peers["peers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap().to_string())
            .collect();
        names.sort();
        names
    }

    fn events(&self) -> Vec<RelayEvent> {
        self.events.lock().unwrap().clone()
    }
}

fn dev(reg: &Value) -> Dev {
    Dev {
        id: DeviceId(reg["device_id"].as_u64().unwrap()),
        secret: reg["secret"].as_str().unwrap().to_string(),
    }
}

fn error(body: &Value) -> &str {
    body["error"].as_str().unwrap_or("")
}

/// The token inside a code, as `POST /v1/register` takes it.
fn token_of(code: &Value) -> String {
    InviteCode::parse(code.as_str().unwrap())
        .unwrap()
        .token_text()
}

#[tokio::test]
async fn an_owner_invites_a_guest_who_joins_with_the_code_alone() {
    let coord = start().await;
    let pc = coord.join(&Role::Owner, "PC").await;
    let _laptop = coord.join(&Role::Owner, "Laptop").await;

    let (status, created) = coord
        .create_invite(
            &pc,
            json!({"kind": "guest", "access": [{"device": 1, "ports": [25565]}]}),
        )
        .await;
    assert_eq!(status, 200, "{created}");
    let now = store::now();
    let expires_at = created["expires_at"].as_i64().unwrap();
    assert!((now + 86_400 - 5..=now + 86_400 + 5).contains(&expires_at));

    // The code alone says where to go, which certificate to pin and the
    // token: what a friend's app does with it.
    let code = InviteCode::parse(created["code"].as_str().unwrap()).unwrap();
    assert_eq!(code.coordinator(), coord.addr.to_string());
    assert_eq!(code.fingerprint_text(), coord.fingerprint);
    let (status, friend) = coord.register(&code.token_text(), "Friend").await;
    assert_eq!(status, 200, "{friend}");
    assert_eq!(
        friend["role"],
        json!({"kind": "guest", "access": [{"device": 1, "ports": [25565]}]})
    );
    assert_eq!(coord.peer_names(&dev(&friend)).await, ["PC"]);

    // An owner invite works the same way.
    let (status, created) = coord.create_invite(&pc, json!({"kind": "owner"})).await;
    assert_eq!(status, 200, "{created}");
    let (status, phone) = coord.register(&token_of(&created["code"]), "Phone").await;
    assert_eq!(status, 200, "{phone}");
    assert_eq!(phone["role"], json!({"kind": "owner"}));

    // The list shows both as used, by whom, and never a token or code.
    let (status, list) = coord
        .call("GET", "/v1/invites", Some(&pc.secret), None)
        .await;
    assert_eq!(status, 200, "{list}");
    let text = list.to_string();
    assert!(!text.contains(&code.token_text()) && !text.contains("nexus1:"));
    let used: Vec<&Value> = list["invites"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["state"] == "used")
        .collect();
    let by: Vec<&str> = used
        .iter()
        .filter_map(|i| i["used_by_name"].as_str())
        .collect();
    assert!(by.contains(&"Friend") && by.contains(&"Phone"), "{list}");
}

#[tokio::test]
async fn expired_revoked_and_reused_invites_are_refused_with_their_own_codes() {
    let coord = start().await;
    let pc = coord.join(&Role::Owner, "PC").await;
    let guest = json!({"kind": "guest", "access": [{"device": 1, "ports": [25565]}]});

    // Expired: made a day and a second ago.
    let (_, old) = coord.create_invite(&pc, guest.clone()).await;
    let conn = rusqlite::Connection::open(coord.dir.path().join(cli::DB_FILE)).unwrap();
    conn.execute(
        "UPDATE invites SET created_at = created_at - 86401, expires_at = expires_at - 86401
         WHERE id = ?1",
        [old["id"].as_i64().unwrap()],
    )
    .unwrap();
    let (status, body) = coord.register(&token_of(&old["code"]), "Late").await;
    assert_eq!((status, error(&body)), (403, "invite_expired"), "{body}");

    // Revoked.
    let (_, revoked) = coord.create_invite(&pc, guest.clone()).await;
    let path = format!("/v1/invites/{}", revoked["id"]);
    let (status, _) = coord.call("DELETE", &path, Some(&pc.secret), None).await;
    assert_eq!(status, 204);
    let (status, _) = coord.call("DELETE", &path, Some(&pc.secret), None).await;
    assert_eq!(status, 204, "revoking twice is fine");
    let (status, body) = coord.register(&token_of(&revoked["code"]), "Nope").await;
    assert_eq!((status, error(&body)), (403, "invite_revoked"), "{body}");

    // Reused.
    let (_, once) = coord.create_invite(&pc, guest.clone()).await;
    let (status, _) = coord.register(&token_of(&once["code"]), "Friend").await;
    assert_eq!(status, 200);
    let (status, body) = coord.register(&token_of(&once["code"]), "Again").await;
    assert_eq!((status, error(&body)), (403, "invite_used"), "{body}");
    // A used invite cannot be revoked; unknown ones are not found.
    let path = format!("/v1/invites/{}", once["id"]);
    let (status, body) = coord.call("DELETE", &path, Some(&pc.secret), None).await;
    assert_eq!((status, error(&body)), (403, "invite_used"));
    for path in ["/v1/invites/999", "/v1/invites/abc", "/v1/invites/-1"] {
        let (status, body) = coord.call("DELETE", path, Some(&pc.secret), None).await;
        assert_eq!((status, error(&body)), (404, "not_found"), "{path}");
    }

    // Unknown token.
    let (status, body) = coord.register(&"z".repeat(43), "Who").await;
    assert_eq!((status, error(&body)), (403, "invite_unknown"));

    // The list: the revoked and the used one; the expired one too.
    let (_, list) = coord
        .call("GET", "/v1/invites", Some(&pc.secret), None)
        .await;
    let state = |id: &Value| {
        list["invites"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == *id)
            .map(|i| i["state"].as_str().unwrap().to_string())
    };
    assert_eq!(state(&old["id"]).as_deref(), Some("expired"));
    assert_eq!(state(&revoked["id"]).as_deref(), Some("revoked"));
    assert_eq!(state(&once["id"]).as_deref(), Some("used"));
}

#[tokio::test]
async fn bad_invite_requests_are_refused() {
    let coord = start().await;
    let pc = coord.join(&Role::Owner, "PC").await;
    let friend = coord
        .join(&Role::guest([(DeviceId(1), [25565])]), "Friend")
        .await;
    for role in [
        json!({"kind": "guest", "access": []}),
        json!({"kind": "guest", "access": [{"device": 1, "ports": []}]}),
        json!({"kind": "guest", "access": [{"device": 1, "ports": [0]}]}),
        json!({"kind": "guest", "access": [{"device": 99, "ports": [25565]}]}),
        json!({"kind": "guest", "access": [{"device": friend.id.0, "ports": [25565]}]}),
    ] {
        let (status, body) = coord.create_invite(&pc, role.clone()).await;
        assert_eq!((status, error(&body)), (400, "invalid_access"), "{role}");
    }
    let (status, body) = coord
        .call(
            "POST",
            "/v1/invites",
            Some(&pc.secret),
            Some(json!({"role": "admin"})),
        )
        .await;
    assert_eq!((status, error(&body)), (400, "bad_json"));
    // Nothing was written.
    let (_, list) = coord
        .call("GET", "/v1/invites", Some(&pc.secret), None)
        .await;
    assert!(list["invites"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["state"] == "used"));
}

#[tokio::test]
async fn guests_get_403_on_every_management_call() {
    let coord = start().await;
    let pc = coord.join(&Role::Owner, "PC").await;
    let friend = coord
        .join(&Role::guest([(DeviceId(1), [25565])]), "Friend")
        .await;
    let (_, pending) = coord.create_invite(&pc, json!({"kind": "owner"})).await;
    let invite_path = format!("/v1/invites/{}", pending["id"]);
    let calls = [
        (
            "POST",
            "/v1/invites",
            Some(json!({"role": {"kind": "owner"}})),
        ),
        ("GET", "/v1/invites", None),
        ("DELETE", invite_path.as_str(), None),
        ("DELETE", "/v1/devices/1", None),
        ("DELETE", "/v1/devices/2", None),
        (
            "PUT",
            "/v1/devices/2/access",
            Some(json!({"access": [{"device": 1, "ports": [25565, 3389]}]})),
        ),
    ];
    for (method, path, body) in &calls {
        let (status, answer) = coord
            .call(method, path, Some(&friend.secret), body.clone())
            .await;
        assert_eq!(
            (status, error(&answer)),
            (403, "forbidden"),
            "{method} {path}"
        );
        let (status, answer) = coord.call(method, path, None, body.clone()).await;
        assert_eq!(
            (status, error(&answer)),
            (401, "unauthorized"),
            "{method} {path}"
        );
    }
    // Nothing changed: the invite still works, both devices are there, the
    // guest kept its one port.
    let (status, _) = coord.register(&token_of(&pending["code"]), "Laptop").await;
    assert_eq!(status, 200);
    assert_eq!(coord.store.devices().unwrap().len(), 3);
    assert_eq!(
        coord.store.devices().unwrap()[1].role,
        Role::guest([(DeviceId(1), [25565])])
    );
}

/// The `reach` the guest gets for each peer, by name.
async fn reach_of(coord: &Coord, guest: &Dev) -> Vec<(String, Value)> {
    let (status, peers) = coord
        .call("GET", "/v1/peers", Some(&guest.secret), None)
        .await;
    assert_eq!(status, 200, "{peers}");
    let mut out: Vec<(String, Value)> = peers["peers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["name"].as_str().unwrap().to_string(), p["reach"].clone()))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[tokio::test]
async fn an_owner_changes_a_guests_ports_per_device() {
    let coord = start().await;
    let pc = coord.join(&Role::Owner, "PC").await;
    let laptop = coord.join(&Role::Owner, "Laptop").await;
    let friend = coord.join(&Role::guest([(pc.id, [25565])]), "Friend").await;
    let ports = |p: &[u16]| json!({"kind": "ports", "ports": p});
    assert_eq!(
        reach_of(&coord, &friend).await,
        [("PC".to_string(), ports(&[25565]))]
    );
    let path = format!("/v1/devices/{}/access", friend.id);

    // The laptop (an owner device, not the one that invited) gives the
    // guest a second port on the PC and one on the laptop.
    let both = json!({"access": [
        {"device": pc.id.0, "ports": [25565, 25575]},
        {"device": laptop.id.0, "ports": [8080]}
    ]});
    let (status, answer) = coord
        .call("PUT", &path, Some(&laptop.secret), Some(both))
        .await;
    assert_eq!((status, &answer), (204, &Value::Null));
    // The guest's next peers answer shows it, and its own role too.
    assert_eq!(
        reach_of(&coord, &friend).await,
        [
            ("Laptop".to_string(), ports(&[8080])),
            ("PC".to_string(), ports(&[25565, 25575])),
        ]
    );
    let (_, peers) = coord
        .call("GET", "/v1/peers", Some(&friend.secret), None)
        .await;
    assert_eq!(
        peers["me"]["role"],
        json!({"kind": "guest", "access": [
            {"device": 1, "ports": [25565, 25575]},
            {"device": 2, "ports": [8080]}
        ]})
    );
    // Owners see the guest's new role (their port filter follows it).
    let (_, peers) = coord.call("GET", "/v1/peers", Some(&pc.secret), None).await;
    let entry = peers["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Friend")
        .unwrap()
        .clone();
    assert_eq!(
        entry["role"]["access"][1],
        json!({"device": 2, "ports": [8080]})
    );

    // Down to the laptop only: the PC leaves the guest's list. An empty
    // entry next to one with ports is fine.
    let laptop_only = json!({"access": [
        {"device": pc.id.0, "ports": []},
        {"device": laptop.id.0, "ports": [8080]}
    ]});
    let (status, _) = coord
        .call("PUT", &path, Some(&pc.secret), Some(laptop_only))
        .await;
    assert_eq!(status, 204);
    assert_eq!(
        reach_of(&coord, &friend).await,
        [("Laptop".to_string(), ports(&[8080]))]
    );
}

#[tokio::test]
async fn bad_access_changes_are_refused_and_change_nothing() {
    let coord = start().await;
    let pc = coord.join(&Role::Owner, "PC").await;
    let laptop = coord.join(&Role::Owner, "Laptop").await;
    let friend = coord.join(&Role::guest([(pc.id, [25565])]), "Friend").await;
    let other = coord.join(&Role::guest([(pc.id, [80])]), "Other").await;
    let path = format!("/v1/devices/{}/access", friend.id);
    let good = json!({"access": [{"device": pc.id.0, "ports": [25566]}]});
    let many: Vec<u16> = (1..=33).collect();

    let cases: Vec<(String, Value, u16, &str)> = vec![
        // Unknown device, an owner device as target.
        (
            "/v1/devices/99/access".into(),
            good.clone(),
            404,
            "not_found",
        ),
        (
            "/v1/devices/x/access".into(),
            good.clone(),
            404,
            "not_found",
        ),
        (
            format!("/v1/devices/{}/access", laptop.id),
            good.clone(),
            409,
            "not_a_guest",
        ),
        (
            format!("/v1/devices/{}/access", pc.id),
            good.clone(),
            409,
            "not_a_guest",
        ),
        // Invalid access: nothing, no port, port 0, too many, an unknown
        // device, a guest device.
        (path.clone(), json!({"access": []}), 400, "invalid_access"),
        (
            path.clone(),
            json!({"access": [{"device": pc.id.0, "ports": []}]}),
            400,
            "invalid_access",
        ),
        (
            path.clone(),
            json!({"access": [{"device": pc.id.0, "ports": [0]}]}),
            400,
            "invalid_access",
        ),
        (
            path.clone(),
            json!({"access": [{"device": pc.id.0, "ports": many}]}),
            400,
            "invalid_access",
        ),
        (
            path.clone(),
            json!({"access": [{"device": pc.id.0, "ports": [25566]}, {"device": 99, "ports": [1]}]}),
            400,
            "invalid_access",
        ),
        (
            path.clone(),
            json!({"access": [{"device": other.id.0, "ports": [1]}]}),
            400,
            "invalid_access",
        ),
        // Not the request's shape.
        (path.clone(), json!({"ports": [25566]}), 400, "bad_json"),
        (
            path.clone(),
            json!({"access": [{"device": pc.id.0, "ports": [70000]}]}),
            400,
            "bad_json",
        ),
    ];
    for (path, body, want_status, want_code) in cases {
        let (status, answer) = coord
            .call("PUT", &path, Some(&pc.secret), Some(body.clone()))
            .await;
        assert_eq!(
            (status, error(&answer)),
            (want_status, want_code),
            "{path} {body}"
        );
    }
    // Nothing changed for anyone.
    let roles: Vec<Role> = coord
        .store
        .devices()
        .unwrap()
        .into_iter()
        .map(|d| d.role)
        .collect();
    assert_eq!(
        roles,
        [
            Role::Owner,
            Role::Owner,
            Role::guest([(pc.id, [25565])]),
            Role::guest([(pc.id, [80])]),
        ]
    );
}

/// Opens a relay connection for `secret`; the stream after the `101`.
async fn open_relay(coord: &Coord, secret: &str) -> TlsStream<tokio::net::TcpStream> {
    let mut stream = coord.tls().await;
    let req = format!(
        "GET /v1/relay HTTP/1.1\r\nHost: coordinator\r\nAuthorization: Bearer {secret}\r\n\
         Connection: Upgrade\r\nUpgrade: {UPGRADE}\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut b = [0u8; 1];
        let n = tokio::time::timeout(WAIT, stream.read(&mut b))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(n, 1);
        head.push(b[0]);
    }
    assert!(head.starts_with(b"HTTP/1.1 101"), "{head:?}");
    stream
}

#[tokio::test]
async fn a_removed_guest_disappears_everywhere_and_its_relay_closes() {
    let coord = start().await;
    let pc = coord.join(&Role::Owner, "PC").await;
    let laptop = coord.join(&Role::Owner, "Laptop").await;
    let friend = coord
        .join(
            &Role::guest([(DeviceId(1), vec![25565]), (DeviceId(2), vec![8080])]),
            "Friend",
        )
        .await;
    assert_eq!(coord.peer_names(&pc).await, ["Friend", "Laptop"]);
    let mut relay = open_relay(&coord, &friend.secret).await;

    let path = format!("/v1/devices/{}", friend.id);
    let (status, _) = coord
        .call("DELETE", &path, Some(&laptop.secret), None)
        .await;
    assert_eq!(status, 204);

    // Gone from every peers list; its secret no longer works.
    assert_eq!(coord.peer_names(&pc).await, ["Laptop"]);
    assert_eq!(coord.peer_names(&laptop).await, ["PC"]);
    let (status, body) = coord
        .call("GET", "/v1/peers", Some(&friend.secret), None)
        .await;
    assert_eq!((status, error(&body)), (401, "unauthorized"));
    // Its relay connection is closed at once.
    let mut buf = [0u8; 64];
    let read = tokio::time::timeout(WAIT, relay.read(&mut buf))
        .await
        .expect("the relay connection closes");
    assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
    let removed = |events: Vec<RelayEvent>| {
        events.iter().any(|e| {
            matches!(
                e,
                RelayEvent::Disconnected { device, reason: CloseReason::Removed, .. }
                    if *device == friend.id
            )
        })
    };
    let deadline = tokio::time::Instant::now() + WAIT;
    while !removed(coord.events()) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{:?}",
            coord.events()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Removing it again: not found.
    let (status, body) = coord.call("DELETE", &path, Some(&pc.secret), None).await;
    assert_eq!((status, error(&body)), (404, "not_found"));
}

#[tokio::test]
async fn nobody_removes_itself_and_the_last_owner_stays() {
    let coord = start().await;
    let pc = coord.join(&Role::Owner, "PC").await;
    let laptop = coord.join(&Role::Owner, "Laptop").await;
    let (status, body) = coord
        .call("DELETE", "/v1/devices/1", Some(&pc.secret), None)
        .await;
    assert_eq!((status, error(&body)), (409, "remove_self"));
    // The laptop removes the PC; then it is the last owner device and
    // still cannot remove itself.
    let (status, _) = coord
        .call("DELETE", "/v1/devices/1", Some(&laptop.secret), None)
        .await;
    assert_eq!(status, 204);
    let (status, body) = coord
        .call("DELETE", "/v1/devices/2", Some(&laptop.secret), None)
        .await;
    assert_eq!((status, error(&body)), (409, "remove_self"));
    // The store refuses the last owner for anyone (the command line).
    assert!(matches!(
        coord.store.remove_device(laptop.id, None),
        Err(store::StoreError::LastOwner)
    ));
}

#[tokio::test]
async fn codes_carry_the_configured_address_or_none_is_made() {
    // Listening on every interface without settings: no address.
    let unknown = start_with(None, Some(InviteAddress::Unknown)).await;
    let pc = unknown.join(&Role::Owner, "PC").await;
    let (status, body) = unknown.create_invite(&pc, json!({"kind": "owner"})).await;
    assert_eq!((status, error(&body)), (503, "no_public_address"));

    // From the data folder, as `serve` does: nothing set, then DuckDNS,
    // then `address set`, each picked up without a restart.
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_path_buf();
    let coord = start_with(Some(dir), Some(InviteAddress::DataDir(data.clone()))).await;
    let pc = coord.join(&Role::Owner, "PC").await;
    let (status, body) = coord.create_invite(&pc, json!({"kind": "owner"})).await;
    assert_eq!((status, error(&body)), (503, "no_public_address"));
    assert!(coord
        .store
        .invites(store::now())
        .unwrap()
        .iter()
        .all(|i| i.used_by.is_some()));

    write_duckdns(&data);
    let (status, body) = coord.create_invite(&pc, json!({"kind": "owner"})).await;
    assert_eq!(status, 200, "{body}");
    let code = InviteCode::parse(body["code"].as_str().unwrap()).unwrap();
    assert_eq!(
        code.coordinator(),
        format!("example.duckdns.org:{}", coord.addr.port())
    );

    let s = settings::Settings {
        public_address: "203.0.113.5:443".into(),
        ..settings::Settings::default()
    };
    settings::save_settings(&data, &s).unwrap();
    let (_, body) = coord.create_invite(&pc, json!({"kind": "owner"})).await;
    let code = InviteCode::parse(body["code"].as_str().unwrap()).unwrap();
    assert_eq!(code.coordinator(), "203.0.113.5:443");
    assert_eq!(code.fingerprint_text(), coord.fingerprint);
}

fn write_duckdns(dir: &Path) {
    let d = settings::DuckDns {
        domains: vec!["example".into()],
        token: "00000000-0000-0000-0000-000000000000".into(),
    };
    settings::save_duckdns(dir, &d).unwrap();
}

/// A schema 3 database (before invites expired): an invite made an hour
/// ago still works, one made two days ago is refused as expired.
#[tokio::test]
async fn schema_3_invites_expire_24_hours_after_they_were_made() {
    let dir = tempfile::tempdir().unwrap();
    let (fresh, stale) = ("f".repeat(43), "s".repeat(43));
    {
        let conn = rusqlite::Connection::open(dir.path().join(cli::DB_FILE)).unwrap();
        for sql in &store::MIGRATIONS[..3] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 3).unwrap();
        for (token, age) in [(&fresh, 3600), (&stale, 2 * 86_400)] {
            conn.execute(
                "INSERT INTO invites (token_hash, role, created_at) VALUES (?1, 'owner', ?2)",
                rusqlite::params![nexus_coord::token::hash(token), store::now() - age],
            )
            .unwrap();
        }
    }
    let coord = start_with(Some(dir), None).await;
    assert_eq!(coord.store.version().unwrap(), store::schema_version());
    let (status, body) = coord.register(&stale, "Old").await;
    assert_eq!((status, error(&body)), (403, "invite_expired"));
    let (status, pc) = coord.register(&fresh, "PC").await;
    assert_eq!(status, 200, "{pc}");
    let pc = dev(&pc);
    let (_, list) = coord
        .call("GET", "/v1/invites", Some(&pc.secret), None)
        .await;
    let states: Vec<&str> = list["invites"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["used", "expired"]);
}
