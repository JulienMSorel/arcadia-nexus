//! The Minecraft screens' pinger (P2-06): one background thread that takes
//! a round of addresses, asks every server at once with
//! [`nexus_ports::ping`] (each on its own short-lived thread, with the
//! default [`PingOptions`] timeouts: 3 s to connect, 3 s for the answer),
//! and sends all the results back together. The window never waits.

use std::net::SocketAddrV4;
use std::sync::mpsc::{channel, Receiver, Sender};

use nexus_ports::{OfflineReason, PingOptions, PingReply, ServerAddress};

/// One server's answer.
pub type Answer = (SocketAddrV4, Result<PingReply, OfflineReason>);

/// Asks one server.
pub fn ask(at: SocketAddrV4, options: &PingOptions) -> Result<PingReply, OfflineReason> {
    let address = ServerAddress::new(at.ip().to_string(), at.port())
        .map_err(|_| OfflineReason::Unresolved)?;
    nexus_ports::ping(&address, options).map_err(|e| e.reason())
}

/// Asks every server of a round in parallel; answers in the round's order.
pub fn ask_all(round: &[SocketAddrV4], options: &PingOptions) -> Vec<Answer> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = round
            .iter()
            .map(|at| (*at, scope.spawn(move || ask(*at, options))))
            .collect();
        handles
            .into_iter()
            .map(|(at, h)| (at, h.join().unwrap_or(Err(OfflineReason::Network))))
            .collect()
    })
}

/// The thread and its two channels.
pub struct Pinger {
    rounds: Sender<Vec<SocketAddrV4>>,
    answers: Receiver<Vec<Answer>>,
}

impl Pinger {
    /// Starts the thread; `wake` is called after every round (to repaint
    /// the window).
    pub fn start(wake: Box<dyn Fn() + Send>) -> Pinger {
        let (rounds, round_rx) = channel::<Vec<SocketAddrV4>>();
        let (answer_tx, answers) = channel();
        std::thread::spawn(move || {
            let options = PingOptions::default();
            for round in round_rx {
                let _ = answer_tx.send(ask_all(&round, &options));
                wake();
            }
        });
        Pinger { rounds, answers }
    }

    pub fn send(&self, round: Vec<SocketAddrV4>) {
        let _ = self.rounds.send(round);
    }

    /// Rounds answered since the last call.
    pub fn poll(&self) -> Vec<Vec<Answer>> {
        self.answers.try_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpListener};
    use std::time::Duration;

    /// A fake server that answers one status request (and the ping).
    fn fake_server() -> SocketAddrV4 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut buf = [0u8; 512];
            let _ = s.read(&mut buf);
            let json = r#"{"version":{"name":"1.21.1","protocol":767},
                "players":{"online":1,"max":10,"sample":[{"name":"Greg","id":"0"}]},
                "description":"Hola"}"#;
            // Status response: packet id 0, then the JSON as a string.
            let mut body = vec![0u8];
            write_varint(&mut body, json.len() as u32);
            body.extend_from_slice(json.as_bytes());
            let mut packet = Vec::new();
            write_varint(&mut packet, body.len() as u32);
            packet.extend(body);
            let _ = s.write_all(&packet);
            // Echo the ping back as the pong.
            let n = s.read(&mut buf).unwrap_or(0);
            let _ = s.write_all(&buf[..n]);
        });
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)
    }

    fn write_varint(out: &mut Vec<u8>, mut v: u32) {
        loop {
            let byte = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }

    #[test]
    fn a_round_answers_every_address_in_order() {
        let online = fake_server();
        // A port nothing listens on.
        let closed = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let p = l.local_addr().unwrap().port();
            drop(l);
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, p)
        };
        let (tx, rx) = channel();
        let pinger = Pinger::start(Box::new(move || {
            let _ = tx.send(());
        }));
        pinger.send(vec![closed, online]);
        rx.recv_timeout(Duration::from_secs(30)).unwrap();
        let rounds = pinger.poll();
        assert_eq!(rounds.len(), 1);
        let round = &rounds[0];
        assert_eq!(round.len(), 2);
        assert_eq!(round[0], (closed, Err(OfflineReason::Refused)));
        assert_eq!(round[1].0, online);
        let reply = round[1].1.as_ref().expect("the fake server answers");
        assert_eq!(reply.status.version.name, "1.21.1");
        assert_eq!(reply.status.players.as_ref().unwrap().sample, ["Greg"]);
        assert_eq!(reply.status.motd, "Hola");
        assert!(pinger.poll().is_empty());
    }
}
