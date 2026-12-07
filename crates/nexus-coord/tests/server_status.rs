//! End to end for P1-06: the real HTTPS coordinator on 127.0.0.1 with a
//! temporary data folder, a fake DuckDNS and port-check service on
//! 127.0.0.1 (plain HTTP, allowed only to loopback), the updater's real
//! HTTP client, `GET /v1/server` for an owner and a guest, UDP evidence
//! through `PUT /v1/endpoint`, and `duckdns set` / `status` as the real
//! binary. Nothing here reaches the internet.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::sync::{Arc, Mutex};

use nexus_coord::fetch::HttpFetch;
use nexus_coord::settings::{self, Settings};
use nexus_coord::store::Store;
use nexus_coord::updater::{OutsideEvent, Updater};
use nexus_coord::{cli, server, tls};
use nexus_core::device::{DeviceId, Role};
use nexus_core::proto::server::PortState;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;

const TOKEN: &str = "00000000-0000-0000-0000-000000000000";
const KEY_PC: &str = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=";
const KEY_LAPTOP: &str = "QEFCQ0RFRkdISUpLTE1OT1BRUlNUVVZXWFlaW1xdXl8=";
const KEY_FRIEND: &str = "ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8=";

/// A fake of both outside services: answers `/update?...` like DuckDNS
/// and `/port/<n>` like ifconfig.co; remembers the request lines.
struct FakeServices {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<String>>>,
}

fn fake_services(public_ip: &'static str, reachable: bool) -> FakeServices {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            // Skip the headers.
            let mut header = String::new();
            while reader.read_line(&mut header).is_ok() && header != "\r\n" {
                header.clear();
            }
            seen.lock().unwrap().push(line.trim().to_string());
            let target = line.split(' ').nth(1).unwrap_or_default().to_string();
            let body = if target.starts_with("/update?") {
                format!("OK\n{public_ip}\n\nUPDATED")
            } else if let Some(port) = target.strip_prefix("/port/") {
                format!(r#"{{"ip":"{public_ip}","port":{port},"reachable":{reachable}}}"#)
            } else {
                String::new()
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    FakeServices { addr, requests }
}

struct Coord {
    addr: SocketAddr,
    fingerprint: String,
    store: Arc<Store>,
    handle: axum_server::Handle<SocketAddr>,
    dir: tempfile::TempDir,
}

impl Drop for Coord {
    fn drop(&mut self) {
        self.handle.shutdown();
    }
}

async fn start() -> Coord {
    let dir = tempfile::tempdir().unwrap();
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
        dir,
    }
}

impl Coord {
    async fn call(
        &self,
        method: &str,
        path: &str,
        bearer: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let tcp = tokio::net::TcpStream::connect(self.addr).await.unwrap();
        let connector = TlsConnector::from(tls::pinned_client_config(&self.fingerprint).unwrap());
        let name = ServerName::try_from("arcadia-nexus-coordinator").unwrap();
        let mut stream = connector.connect(name, tcp).await.unwrap();
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: coordinator\r\nConnection: close\r\n\
             Authorization: Bearer {bearer}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        match stream.read_to_end(&mut raw).await {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && !raw.is_empty() => {}
            Err(e) => panic!("{e}"),
        }
        let text = String::from_utf8(raw).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
        let json = if body.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(body).unwrap()
        };
        (status, json)
    }

    async fn join(&self, role: &Role, key: &str, name: &str) -> (DeviceId, String) {
        let invite = self.store.create_invite(role).unwrap();
        let (status, reg) = self
            .call(
                "POST",
                "/v1/register",
                "",
                Some(json!({"invite": invite, "public_key": key, "name": name})),
            )
            .await;
        assert_eq!(status, 200, "{reg}");
        (
            DeviceId(reg["device_id"].as_u64().unwrap()),
            reg["secret"].as_str().unwrap().to_string(),
        )
    }

    /// Settings pointing both services at the fake.
    fn use_fake(&self, fake: &FakeServices) -> Settings {
        let s = Settings {
            duckdns_update_url: format!("http://{}/update", fake.addr),
            port_check_url: format!("http://{}/port/{{port}}", fake.addr),
            ..Settings::default()
        };
        std::fs::write(
            self.dir.path().join(settings::SETTINGS_FILE),
            settings::settings_to_toml(&s),
        )
        .unwrap();
        s
    }
}

fn run_bin(dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_nexus-coord"))
        .args(args)
        .arg("--data-dir")
        .arg(dir)
        .arg("--lang")
        .arg("en")
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

#[tokio::test]
async fn owners_get_the_server_status_and_guests_are_refused() {
    let coord = start().await;
    let (pc, pc_secret) = coord.join(&Role::Owner, KEY_PC, "PC").await;
    let (_laptop, laptop_secret) = coord.join(&Role::Owner, KEY_LAPTOP, "Laptop").await;
    let (_friend, friend_secret) = coord
        .join(&Role::guest([(pc, [25565])]), KEY_FRIEND, "Friend")
        .await;

    // Before anything ran: every part unknown.
    let (status, body) = coord.call("GET", "/v1/server", &laptop_secret, None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        json!({
            "duckdns_name": null,
            "public_ip": null,
            "duckdns": null,
            "tcp": {"port": coord.addr.port(), "state": "unknown", "checked": null},
            "udp": {"port": 41641, "state": "unknown", "checked": null}
        })
    );
    let (status, body) = coord.call("GET", "/v1/server", &friend_secret, None).await;
    assert_eq!((status, body), (403, json!({"error": "forbidden"})));
    let (status, _) = coord.call("GET", "/v1/server", "nope", None).await;
    assert_eq!(status, 401);

    // DuckDNS set up, the updater runs once against the fake services.
    let fake = fake_services("203.0.113.7", true);
    let s = coord.use_fake(&fake);
    settings::save_duckdns(
        coord.dir.path(),
        &settings::DuckDns {
            domains: vec!["example".into()],
            token: TOKEN.into(),
        },
    )
    .unwrap();
    let mut updater = Updater::new(
        coord.dir.path().to_path_buf(),
        coord.store.clone(),
        Arc::new(HttpFetch::new()),
        coord.addr.port(),
        s,
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let events = tokio::task::spawn_blocking(move || updater.step(now))
        .await
        .unwrap();
    assert_eq!(
        events,
        [
            OutsideEvent::DuckDnsOk {
                name: "example.duckdns.org".into(),
                ip: Some("203.0.113.7".parse().unwrap())
            },
            OutsideEvent::PortChecked {
                port: coord.addr.port(),
                state: PortState::Open
            }
        ]
    );
    let requests = fake.requests.lock().unwrap().clone();
    assert_eq!(
        requests[0],
        format!("GET /update?domains=example&token={TOKEN}&ip=&verbose=true HTTP/1.1")
    );
    assert_eq!(
        requests[1],
        format!("GET /port/{} HTTP/1.1", coord.addr.port())
    );

    // The PC's agent (on loopback) reports the laptop connected directly
    // from a phone hotspot: UDP is open, via the laptop.
    let (status, _) = coord
        .call(
            "PUT",
            "/v1/endpoint",
            &pc_secret,
            Some(json!({"endpoint": "203.0.113.7:41641", "direct_outside":
                {"peer": 2, "address": "198.51.100.9:50000", "handshake_age_secs": 10}})),
        )
        .await;
    assert_eq!(status, 204);

    let (status, body) = coord.call("GET", "/v1/server", &pc_secret, None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["duckdns_name"], "example.duckdns.org");
    assert_eq!(body["public_ip"], "203.0.113.7");
    assert_eq!(body["duckdns"]["result"], "ok");
    assert_eq!(body["tcp"]["state"], "open");
    assert!(body["tcp"]["checked"].as_i64().unwrap() >= now);
    assert_eq!(body["udp"]["state"], "open");
    assert_eq!(body["udp"]["port"], 41641);
    assert_eq!(body["udp"]["via"], "Laptop");
    let seen = body["udp"]["checked"].as_i64().unwrap();
    assert!(seen >= now - 10 && seen <= now + 60, "{seen} vs {now}");
    // The guest still gets nothing.
    assert_eq!(
        coord
            .call("GET", "/v1/server", &friend_secret, None)
            .await
            .0,
        403
    );
}

#[tokio::test]
async fn evidence_from_other_devices_or_the_lan_is_ignored() {
    let coord = start().await;
    let (pc, pc_secret) = coord.join(&Role::Owner, KEY_PC, "PC").await;
    let (_laptop, laptop_secret) = coord.join(&Role::Owner, KEY_LAPTOP, "Laptop").await;
    let (_friend, friend_secret) = coord
        .join(&Role::guest([(pc, [25565])]), KEY_FRIEND, "Friend")
        .await;

    let put = |secret: &str, peer: u64, address: &str| {
        let body = json!({"endpoint": "203.0.113.7:41641", "direct_outside":
            {"peer": peer, "address": address, "handshake_age_secs": 5}});
        let secret = secret.to_string();
        let coord = &coord;
        async move {
            coord
                .call("PUT", "/v1/endpoint", &secret, Some(body))
                .await
                .0
        }
    };
    // A guest, a peer on the LAN, behind carrier NAT, too old: all 204,
    // none counts. (The laptop also talks from loopback here, but it is
    // the guest and the addresses that are refused.)
    assert_eq!(put(&friend_secret, 1, "198.51.100.9:50000").await, 204);
    assert_eq!(put(&pc_secret, 2, "192.168.1.30:41641").await, 204);
    assert_eq!(put(&pc_secret, 2, "100.70.1.2:41641").await, 204);
    let old = json!({"endpoint": "203.0.113.7:41641", "direct_outside":
        {"peer": 2, "address": "198.51.100.9:50000", "handshake_age_secs": 600}});
    assert_eq!(
        coord
            .call("PUT", "/v1/endpoint", &pc_secret, Some(old))
            .await
            .0,
        204
    );
    // An older agent without the field still works.
    let plain = json!({"endpoint": "203.0.113.7:41641"});
    assert_eq!(
        coord
            .call("PUT", "/v1/endpoint", &laptop_secret, Some(plain))
            .await
            .0,
        204
    );
    let (_, body) = coord.call("GET", "/v1/server", &pc_secret, None).await;
    assert_eq!(body["udp"]["state"], "unknown", "{body}");
}

#[test]
fn duckdns_set_status_and_clear_as_the_real_binary() {
    let dir = tempfile::tempdir().unwrap();
    let (code, out, err) = run_bin(
        dir.path(),
        &["duckdns", "set", "--domain", "Example", "--token", TOKEN],
    );
    assert_eq!(code, Some(0), "{out}{err}");
    assert!(out.contains("example.duckdns.org"), "{out}");
    assert!(
        out.contains("********-****-****-****-********0000"),
        "{out}"
    );
    assert!(!out.contains(TOKEN) && !err.contains(TOKEN));
    let file = std::fs::read_to_string(dir.path().join(settings::DUCKDNS_FILE)).unwrap();
    assert!(file.contains(TOKEN));

    let (code, out, _) = run_bin(dir.path(), &["duckdns", "status"]);
    assert_eq!(code, Some(0));
    assert!(
        out.contains("example.duckdns.org") && !out.contains(TOKEN),
        "{out}"
    );

    let (code, out, _) = run_bin(dir.path(), &["status"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("example.duckdns.org"), "{out}");
    assert!(out.contains("not known yet"), "{out}");
    assert!(
        out.contains("TCP 8443") && out.contains("UDP 41641"),
        "{out}"
    );

    // A bad token is refused without being echoed.
    let (code, _, err) = run_bin(
        dir.path(),
        &[
            "duckdns",
            "set",
            "--domain",
            "example",
            "--token",
            "secret-oops",
        ],
    );
    assert_eq!(code, Some(2));
    assert!(!err.contains("secret-oops"), "{err}");

    let (code, out, _) = run_bin(dir.path(), &["duckdns", "clear"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("removed"), "{out}");
    assert!(!dir.path().join(settings::DUCKDNS_FILE).exists());
    let (_, out, _) = run_bin(dir.path(), &["status"]);
    assert!(out.contains("not set up"), "{out}");
}
