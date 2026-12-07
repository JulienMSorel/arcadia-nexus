//! Blocking Server List Ping client (the I/O edge of the crate).
//!
//! One call opens a TCP connection, sends the handshake (next state 1) and
//! the status request, reads the status response, then sends a ping and
//! times the pong. Call it from a background thread: it blocks for at most
//! `connect_timeout` per resolved address plus `timeout`, plus the time the
//! system takes to resolve a host name (not bounded here).

use std::fmt;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::address::ServerAddress;
use crate::codec::{
    handshake_packet, parse_ping, parse_status_response, ping_packet, read_packet,
    status_request_packet, DecodeError, ReadError, STATUS_PROTOCOL_VERSION,
};
use crate::status::{parse_status, ServerStatus};

/// Limits for one [`ping`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PingOptions {
    /// Per resolved address, for the TCP connect.
    pub connect_timeout: Duration,
    /// For everything after the connect (handshake, status, ping), in total.
    pub timeout: Duration,
    /// Largest packet accepted from the server, in bytes. Vanilla caps the
    /// status JSON at 32767 characters (about 96 KiB in UTF-8).
    pub max_response_bytes: usize,
}

impl Default for PingOptions {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(3),
            timeout: Duration::from_secs(3),
            max_response_bytes: 256 * 1024,
        }
    }
}

/// A server that answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PingReply {
    pub status: ServerStatus,
    /// Round trip of the ping/pong in milliseconds; if the server did not
    /// answer the ping, the round trip of the status request instead.
    pub latency_ms: u32,
}

/// Why a server counts as offline. Developer-facing; the app maps
/// [`PingError::reason`] to its own texts.
#[derive(Debug)]
pub enum PingError {
    /// The host name did not resolve.
    Resolve(io::Error),
    /// Nothing listens on the port (connection refused).
    Refused,
    /// No connection or no answer in time.
    Timeout,
    /// Another network error (unreachable, reset, closed early...).
    Network(io::Error),
    /// Something answered, but not a valid status response.
    Malformed(DecodeError),
    /// The server announced a packet larger than the limit.
    TooLarge { length: usize, limit: usize },
}

/// Coarse reason for [`PingError`], for the app's texts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfflineReason {
    Unresolved,
    Refused,
    Timeout,
    Network,
    /// Malformed or oversized answer: something listens, but it does not
    /// speak the status protocol (or not one we understand).
    Malformed,
}

impl PingError {
    pub fn reason(&self) -> OfflineReason {
        match self {
            Self::Resolve(_) => OfflineReason::Unresolved,
            Self::Refused => OfflineReason::Refused,
            Self::Timeout => OfflineReason::Timeout,
            Self::Network(_) => OfflineReason::Network,
            Self::Malformed(_) | Self::TooLarge { .. } => OfflineReason::Malformed,
        }
    }

    fn from_io(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::ConnectionRefused => Self::Refused,
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Self::Timeout,
            _ => Self::Network(e),
        }
    }
}

impl From<ReadError> for PingError {
    fn from(e: ReadError) -> Self {
        match e {
            ReadError::Io(e) => Self::from_io(e),
            ReadError::Decode(e) => Self::Malformed(e),
            ReadError::TooLarge { length, limit } => Self::TooLarge { length, limit },
        }
    }
}

impl From<DecodeError> for PingError {
    fn from(e: DecodeError) -> Self {
        Self::Malformed(e)
    }
}

impl fmt::Display for PingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Resolve(e) => write!(f, "host name did not resolve: {e}"),
            Self::Refused => write!(f, "connection refused"),
            Self::Timeout => write!(f, "timed out"),
            Self::Network(e) => write!(f, "network error: {e}"),
            Self::Malformed(e) => write!(f, "not a valid status response: {e}"),
            Self::TooLarge { length, limit } => {
                write!(f, "response of {length} bytes exceeds the limit of {limit}")
            }
        }
    }
}

impl std::error::Error for PingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Resolve(e) | Self::Network(e) => Some(e),
            Self::Malformed(e) => Some(e),
            _ => None,
        }
    }
}

/// Asks a Minecraft Java Edition server for its status. Blocking.
pub fn ping(address: &ServerAddress, options: &PingOptions) -> Result<PingReply, PingError> {
    let targets: Vec<SocketAddr> = (address.host.as_str(), address.port)
        .to_socket_addrs()
        .map_err(PingError::Resolve)?
        .collect();
    if targets.is_empty() {
        return Err(PingError::Resolve(io::Error::new(
            io::ErrorKind::NotFound,
            "no address for host",
        )));
    }
    let mut last_error = None;
    for target in targets {
        match TcpStream::connect_timeout(&target, options.connect_timeout) {
            Ok(stream) => return exchange(&stream, address, options),
            Err(e) => last_error = Some(e),
        }
    }
    Err(PingError::from_io(
        last_error.expect("at least one address"),
    ))
}

/// The protocol on a connected stream.
fn exchange(
    stream: &TcpStream,
    address: &ServerAddress,
    options: &PingOptions,
) -> Result<PingReply, PingError> {
    let start = Instant::now();
    let mut conn = DeadlineStream {
        stream,
        deadline: start + options.timeout,
    };
    // Best effort: small packets should leave at once.
    let _ = stream.set_nodelay(true);

    let mut request = handshake_packet(STATUS_PROTOCOL_VERSION, &address.host, address.port);
    request.extend_from_slice(&status_request_packet());
    conn.write_all(&request).map_err(PingError::from_io)?;
    let body = read_packet(&mut conn, options.max_response_bytes)?;
    let status = parse_status(&parse_status_response(&body)?)?;
    let status_rtt = start.elapsed();

    let latency = measure_ping(&mut conn, options).unwrap_or(status_rtt);
    Ok(PingReply {
        status,
        latency_ms: duration_ms(latency),
    })
}

/// Ping/pong round trip, or `None` if the server does not answer it
/// properly (some servers close after the status).
fn measure_ping(conn: &mut DeadlineStream<'_>, options: &PingOptions) -> Option<Duration> {
    let payload = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(1);
    let sent = Instant::now();
    conn.write_all(&ping_packet(payload)).ok()?;
    let body = read_packet(conn, options.max_response_bytes.min(64)).ok()?;
    let elapsed = sent.elapsed();
    (parse_ping(&body).ok()? == payload).then_some(elapsed)
}

fn duration_ms(d: Duration) -> u32 {
    u32::try_from(d.as_millis()).unwrap_or(u32::MAX)
}

/// A stream whose reads and writes all end by one deadline, so a server
/// that trickles bytes cannot hold the caller longer than `timeout`.
struct DeadlineStream<'a> {
    stream: &'a TcpStream,
    deadline: Instant,
}

impl DeadlineStream<'_> {
    fn remaining(&self) -> io::Result<Duration> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            Err(io::Error::new(io::ErrorKind::TimedOut, "deadline passed"))
        } else {
            Ok(left)
        }
    }
}

impl Read for DeadlineStream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        let mut s = self.stream;
        s.read(buf)
    }
}

impl Write for DeadlineStream<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        let mut s = self.stream;
        s.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut s = self.stream;
        s.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_io_errors_to_reasons() {
        let r = |k| PingError::from_io(io::Error::from(k)).reason();
        assert_eq!(r(io::ErrorKind::ConnectionRefused), OfflineReason::Refused);
        assert_eq!(r(io::ErrorKind::TimedOut), OfflineReason::Timeout);
        assert_eq!(r(io::ErrorKind::WouldBlock), OfflineReason::Timeout);
        assert_eq!(r(io::ErrorKind::ConnectionReset), OfflineReason::Network);
        assert_eq!(r(io::ErrorKind::UnexpectedEof), OfflineReason::Network);
        assert_eq!(
            PingError::from(ReadError::TooLarge {
                length: 10,
                limit: 5
            })
            .reason(),
            OfflineReason::Malformed
        );
        assert_eq!(
            PingError::from(DecodeError::VarIntTooLong).reason(),
            OfflineReason::Malformed
        );
    }

    #[test]
    fn default_options() {
        let o = PingOptions::default();
        assert_eq!(o.connect_timeout, Duration::from_secs(3));
        assert_eq!(o.timeout, Duration::from_secs(3));
        assert!(o.max_response_bytes >= 100 * 1024);
    }
}
