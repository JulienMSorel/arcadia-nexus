//! Sends what the [`crate::engine::Engine`] produced: UDP datagrams on the
//! WireGuard socket, relay datagrams on the relay connection. Used by the
//! Windows tunnel and by the end-to-end tests, so both run the same code.

use std::net::UdpSocket;
use std::sync::Arc;

use crate::engine::Output;
use crate::relay_client::RelayClient;

/// The ways out of this device: the UDP socket, and the relay when the
/// device has a coordinator.
#[derive(Debug, Clone)]
pub struct Transport {
    socket: Arc<UdpSocket>,
    relay: Option<RelayClient>,
}

impl Transport {
    pub fn new(socket: Arc<UdpSocket>, relay: Option<RelayClient>) -> Self {
        Transport { socket, relay }
    }

    pub fn socket(&self) -> &Arc<UdpSocket> {
        &self.socket
    }

    pub fn relay(&self) -> Option<&RelayClient> {
        self.relay.as_ref()
    }

    /// Sends `out.to_network` over UDP and `out.to_relay` through the
    /// relay (taking them out of `out`); returns a warning per failed UDP
    /// send. Relay datagrams without a relay are dropped (a static test
    /// tunnel never produces them).
    pub fn send(&self, out: &mut Output) -> Vec<String> {
        let mut warnings = Vec::new();
        for (dst, bytes) in out.to_network.drain(..) {
            if let Err(e) = self.socket.send_to(&bytes, dst) {
                warnings.push(format!("send to {dst} failed: {e}"));
            }
        }
        for (to, bytes) in out.to_relay.drain(..) {
            if let Some(relay) = &self.relay {
                relay.send(to, bytes);
            }
        }
        warnings
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::device::DeviceId;
    use std::time::Duration;

    #[test]
    fn sends_udp_and_keeps_the_rest() {
        let a = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
        let b = UdpSocket::bind("127.0.0.1:0").unwrap();
        b.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let transport = Transport::new(a, None);
        let mut out = Output {
            to_network: vec![(b.local_addr().unwrap(), b"hello".to_vec())],
            to_relay: vec![(DeviceId(2), b"dropped".to_vec())],
            to_tunnel: vec![b"packet".to_vec()],
            events: vec![],
        };
        assert!(transport.send(&mut out).is_empty());
        let mut buf = [0u8; 16];
        let (n, _) = b.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"hello");
        assert!(out.to_network.is_empty() && out.to_relay.is_empty());
        assert_eq!(out.to_tunnel, [b"packet".to_vec()]);
        assert!(transport.relay().is_none());
    }
}
