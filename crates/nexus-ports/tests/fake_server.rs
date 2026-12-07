//! `ping` against fake servers on 127.0.0.1 (random ports). No internet.

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nexus_ports::codec::{
    frame_packet, parse_handshake, parse_ping, read_packet, write_string, write_varint,
    DecodeError, PACKET_PING, PACKET_STATUS,
};
use nexus_ports::{
    ping, ModLoader, OfflineReason, PingError, PingOptions, ServerAddress, DEFAULT_PORT,
};

const NEOFORGE_JSON: &str = r#"{
    "version": {"name": "1.21.1", "protocol": 767},
    "players": {"max": 8, "online": 2, "sample": [{"name": "Alex", "id": "x"}, {"name": "Steve", "id": "y"}]},
    "description": {"text": "", "extra": [{"text": "§6Arcadia "}, {"text": "server"}]},
    "favicon": "data:image/png;base64,AAAA",
    "isModded": true,
    "forgeData": {"channels": [], "mods": [{"modId": "neoforge", "modmarker": "21.1.77"}], "fmlNetworkVersion": 4}
}"#;

/// Accepts one connection on a random port and hands it to `handler`.
fn serve<F>(handler: F) -> (ServerAddress, JoinHandle<()>)
where
    F: FnOnce(TcpStream) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        handler(stream);
    });
    (ServerAddress::new("127.0.0.1", port).unwrap(), handle)
}

/// Reads and checks the handshake and the status request.
fn read_request(stream: &mut TcpStream, port: u16) {
    let body = read_packet(stream, 1024).unwrap();
    let hs = parse_handshake(&body).unwrap();
    assert_eq!(hs.protocol, -1);
    assert_eq!(hs.host, "127.0.0.1");
    assert_eq!(hs.port, port);
    assert_eq!(hs.next_state, 1);
    let body = read_packet(stream, 1024).unwrap();
    assert_eq!(body, vec![PACKET_STATUS as u8]);
}

fn status_packet(json: &str) -> Vec<u8> {
    let mut payload = Vec::new();
    write_string(&mut payload, json);
    frame_packet(PACKET_STATUS, &payload)
}

fn options(timeout_ms: u64) -> PingOptions {
    PingOptions {
        connect_timeout: Duration::from_secs(5),
        timeout: Duration::from_millis(timeout_ms),
        ..PingOptions::default()
    }
}

#[test]
fn full_exchange_with_pong() {
    let (addr, server) = serve(|mut s| {
        let port = s.local_addr().unwrap().port();
        read_request(&mut s, port);
        s.write_all(&status_packet(NEOFORGE_JSON)).unwrap();
        let body = read_packet(&mut s, 64).unwrap();
        let payload = parse_ping(&body).unwrap();
        thread::sleep(Duration::from_millis(30));
        s.write_all(&frame_packet(PACKET_PING, &payload.to_be_bytes()))
            .unwrap();
    });
    let reply = ping(&addr, &options(3000)).unwrap();
    server.join().unwrap();

    let st = &reply.status;
    assert_eq!(st.version.name, "1.21.1");
    assert_eq!(st.version.protocol, 767);
    let players = st.players.as_ref().unwrap();
    assert_eq!((players.online, players.max), (2, 8));
    assert_eq!(
        players.sample,
        vec!["Alex".to_string(), "Steve".to_string()]
    );
    assert_eq!(st.motd, "Arcadia server");
    assert_eq!(st.mod_loader, Some(ModLoader::NeoForge));
    assert!(st.has_favicon);
    assert!(
        (25..3000).contains(&reply.latency_ms),
        "latency {}",
        reply.latency_ms
    );
}

#[test]
fn server_without_pong_still_counts_as_online() {
    let (addr, server) = serve(|mut s| {
        let port = s.local_addr().unwrap().port();
        read_request(&mut s, port);
        s.write_all(&status_packet(
            r#"{"version": {"name": "1.21.1", "protocol": 767}, "description": "hi"}"#,
        ))
        .unwrap();
        // Read the ping, then close without answering.
        let _ = read_packet(&mut s, 64);
    });
    let reply = ping(&addr, &options(3000)).unwrap();
    server.join().unwrap();
    assert_eq!(reply.status.motd, "hi");
    assert!(reply.latency_ms < 3000);
}

#[test]
fn refused_when_nothing_listens() {
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let addr = ServerAddress::new("127.0.0.1", port).unwrap();
    let err = ping(&addr, &options(1000)).unwrap_err();
    assert!(matches!(err, PingError::Refused), "{err:?}");
    assert_eq!(err.reason(), OfflineReason::Refused);
}

#[test]
fn timeout_when_server_never_answers() {
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let (addr, server) = serve(move |mut s| {
        let port = s.local_addr().unwrap().port();
        read_request(&mut s, port);
        // Hold the connection open until the client gave up.
        let _ = done_rx.recv_timeout(Duration::from_secs(10));
    });
    let start = Instant::now();
    let err = ping(&addr, &options(300)).unwrap_err();
    let elapsed = start.elapsed();
    done_tx.send(()).unwrap();
    server.join().unwrap();
    assert!(matches!(err, PingError::Timeout), "{err:?}");
    assert_eq!(err.reason(), OfflineReason::Timeout);
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
}

#[test]
fn timeout_bounds_a_trickling_server() {
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let (addr, server) = serve(move |mut s| {
        let port = s.local_addr().unwrap().port();
        read_request(&mut s, port);
        // Announce 1000 bytes, then send one every 50 ms.
        let mut prefix = Vec::new();
        write_varint(&mut prefix, 1000);
        s.write_all(&prefix).unwrap();
        for _ in 0..200 {
            if done_rx.try_recv().is_ok() || s.write_all(&[0]).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
    });
    let start = Instant::now();
    let err = ping(&addr, &options(400)).unwrap_err();
    let elapsed = start.elapsed();
    done_tx.send(()).unwrap();
    server.join().unwrap();
    assert!(matches!(err, PingError::Timeout), "{err:?}");
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
}

#[test]
fn malformed_json_and_wrong_packets() {
    type Check = fn(&PingError) -> bool;
    let cases: Vec<(Vec<u8>, Check)> = vec![
        (status_packet("not json"), |e| {
            matches!(e, PingError::Malformed(DecodeError::Json(_)))
        }),
        (
            status_packet(r#"{"players": {"online": 1, "max": 2}}"#),
            |e| {
                matches!(
                    e,
                    PingError::Malformed(DecodeError::MissingField("version"))
                )
            },
        ),
        (frame_packet(PACKET_PING, &7i64.to_be_bytes()), |e| {
            matches!(
                e,
                PingError::Malformed(DecodeError::UnexpectedPacket { .. })
            )
        }),
        (vec![0xff, 0xff, 0xff, 0xff, 0xff, 0x01], |e| {
            matches!(e, PingError::Malformed(DecodeError::VarIntTooLong))
        }),
    ];
    for (answer, check) in cases {
        let (addr, server) = serve(move |mut s| {
            let port = s.local_addr().unwrap().port();
            read_request(&mut s, port);
            s.write_all(&answer).unwrap();
            // Wait for the client to close.
            let _ = read_packet(&mut s, 64);
        });
        let err = ping(&addr, &options(2000)).unwrap_err();
        server.join().unwrap();
        assert!(check(&err), "{err:?}");
        assert_eq!(err.reason(), OfflineReason::Malformed);
    }
}

#[test]
fn oversized_response_is_refused_without_reading_it() {
    let (addr, server) = serve(|mut s| {
        let port = s.local_addr().unwrap().port();
        read_request(&mut s, port);
        let mut prefix = Vec::new();
        write_varint(&mut prefix, 10 * 1024 * 1024);
        s.write_all(&prefix).unwrap();
        let _ = read_packet(&mut s, 64);
    });
    let opts = PingOptions {
        max_response_bytes: 64 * 1024,
        ..options(2000)
    };
    let err = ping(&addr, &opts).unwrap_err();
    server.join().unwrap();
    match err {
        PingError::TooLarge { length, limit } => {
            assert_eq!(length, 10 * 1024 * 1024);
            assert_eq!(limit, 64 * 1024);
        }
        other => panic!("expected TooLarge, got {other:?}"),
    }
}

#[test]
fn closed_before_answer_is_a_network_error() {
    let (addr, server) = serve(|mut s| {
        let port = s.local_addr().unwrap().port();
        read_request(&mut s, port);
        // Drop the connection without a word.
    });
    let err = ping(&addr, &options(2000)).unwrap_err();
    server.join().unwrap();
    assert_eq!(err.reason(), OfflineReason::Network, "{err:?}");
}

#[test]
fn default_port_is_minecraft() {
    assert_eq!(DEFAULT_PORT, 25565);
    assert_eq!(ServerAddress::parse("127.0.0.1").unwrap().port, 25565);
}
