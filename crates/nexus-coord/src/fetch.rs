//! Outbound HTTP GET for the DuckDNS updater and the port check: one short
//! HTTP/1.1 request per call, blocking, with timeouts.
//!
//! HTTPS checks the server's certificate against the operating system's
//! trusted roots (`rustls-native-certs`, *ring* provider). Plain `http://`
//! is accepted only for loopback hosts (tests run fake services on
//! `127.0.0.1`); anything else is refused, so a token never travels in
//! clear.
//!
//! URLs may carry secrets (the DuckDNS token is a query parameter), so a
//! [`FetchError`] names only the host, never the URL.
//!
//! [`Fetch`] is the seam for tests: the updater takes any implementation.
//! URL and response parsing are pure functions with unit tests.

use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

/// Time allowed to connect, and for each read or write.
pub const TIMEOUT: Duration = Duration::from_secs(15);
/// Largest answer accepted (DuckDNS and port checks answer a few bytes).
pub const MAX_RESPONSE: usize = 64 * 1024;

/// An HTTP answer: status and body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    /// The body as text (lossy).
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Why a GET failed. Names the host only: URLs may hold tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// Not an `http://` or `https://` URL with a host.
    BadUrl,
    /// `http://` to a host that is not loopback.
    Insecure {
        host: String,
    },
    /// No trusted root certificates could be loaded from the system.
    NoRoots,
    Resolve {
        host: String,
        error: String,
    },
    Connect {
        host: String,
        error: String,
    },
    Tls {
        host: String,
        error: String,
    },
    Io {
        host: String,
        error: String,
    },
    BadResponse {
        host: String,
        error: String,
    },
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FetchError::BadUrl => f.write_str("not an http(s) URL"),
            FetchError::Insecure { host } => {
                write!(f, "{host}: plain http is only allowed to this machine")
            }
            FetchError::NoRoots => f.write_str("no trusted root certificates on this system"),
            FetchError::Resolve { host, error } => write!(f, "cannot resolve {host}: {error}"),
            FetchError::Connect { host, error } => write!(f, "cannot connect to {host}: {error}"),
            FetchError::Tls { host, error } => write!(f, "TLS error with {host}: {error}"),
            FetchError::Io { host, error } => write!(f, "connection error with {host}: {error}"),
            FetchError::BadResponse { host, error } => {
                write!(f, "unexpected answer from {host}: {error}")
            }
        }
    }
}

impl std::error::Error for FetchError {}

/// Something that can GET a URL. The real one is [`HttpFetch`]; tests use
/// fakes.
pub trait Fetch: Send + Sync {
    fn get(&self, url: &str) -> Result<Response, FetchError>;
}

/// A parsed URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    pub https: bool,
    /// Host without brackets.
    pub host: String,
    pub port: u16,
    /// Path and query, starting with `/`.
    pub target: String,
}

impl Url {
    /// The `Host` header value.
    pub fn host_header(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let default = if self.https { 443 } else { 80 };
        if self.port == default {
            host
        } else {
            format!("{host}:{}", self.port)
        }
    }
}

/// True for `localhost` and loopback IP addresses.
pub fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Parses `http(s)://host[:port][/path][?query]`. Plain `http` only to a
/// loopback host ([`FetchError::Insecure`] otherwise).
pub fn parse_url(url: &str) -> Result<Url, FetchError> {
    let url = url.trim();
    let (https, rest) = if let Some(rest) = strip_prefix_ci(url, "https://") {
        (true, rest)
    } else if let Some(rest) = strip_prefix_ci(url, "http://") {
        (false, rest)
    } else {
        return Err(FetchError::BadUrl);
    };
    let split = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(split);
    let tail = tail.split('#').next().unwrap_or_default();
    let target = if tail.starts_with('/') {
        tail.to_string()
    } else {
        format!("/{tail}")
    };
    if authority.contains('@') {
        return Err(FetchError::BadUrl);
    }
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let (host, after) = inner.split_once(']').ok_or(FetchError::BadUrl)?;
        let port = match after.strip_prefix(':') {
            Some(p) => Some(p),
            None if after.is_empty() => None,
            None => return Err(FetchError::BadUrl),
        };
        (host, port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    let port = match port {
        Some(p) => p
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0)
            .ok_or(FetchError::BadUrl)?,
        None if https => 443,
        None => 80,
    };
    if host.is_empty() || host.chars().any(|c| c.is_whitespace()) {
        return Err(FetchError::BadUrl);
    }
    if !https && !is_loopback_host(host) {
        return Err(FetchError::Insecure {
            host: host.to_string(),
        });
    }
    Ok(Url {
        https,
        host: host.to_string(),
        port,
        target,
    })
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

/// The request bytes for a GET of `url`.
pub fn build_request(url: &Url) -> Vec<u8> {
    format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: ArcadiaNexusCoord/{}\r\n\
         Accept: application/json, text/plain\r\nConnection: close\r\n\r\n",
        url.target,
        url.host_header(),
        nexus_core::version()
    )
    .into_bytes()
}

/// Parses an HTTP/1.x response from the bytes read so far. `Ok(None)`
/// means "need more bytes"; at `eof` an incomplete response is an error.
/// Handles `Content-Length`, `Transfer-Encoding: chunked` and bodies that
/// end with the connection.
pub fn parse_response(raw: &[u8], eof: bool) -> Result<Option<Response>, String> {
    let Some(head_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if eof {
            Err("connection closed before the response headers".into())
        } else {
            Ok(None)
        };
    };
    let head = std::str::from_utf8(&raw[..head_end]).map_err(|_| "headers are not text")?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let mut parts = status_line.splitn(3, ' ');
    if !parts.next().unwrap_or_default().starts_with("HTTP/1.") {
        return Err("not an HTTP/1.x response".into());
    }
    let status: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("no status code")?;

    let mut content_length = None;
    let mut chunked = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        if name.eq_ignore_ascii_case("content-length") {
            content_length = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| "bad Content-Length".to_string())?,
            );
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value.to_ascii_lowercase().contains("chunked");
        }
    }

    let body = &raw[head_end + 4..];
    if chunked {
        return match decode_chunked(body)? {
            Some(body) => Ok(Some(Response { status, body })),
            None if eof => Err("connection closed inside a chunked body".into()),
            None => Ok(None),
        };
    }
    match content_length {
        Some(n) if body.len() >= n => Ok(Some(Response {
            status,
            body: body[..n].to_vec(),
        })),
        Some(_) if eof => Err("connection closed before the end of the body".into()),
        Some(_) => Ok(None),
        None if eof => Ok(Some(Response {
            status,
            body: body.to_vec(),
        })),
        None => Ok(None),
    }
}

/// Decodes a complete chunked body; `Ok(None)` when more bytes are needed.
fn decode_chunked(mut data: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut body = Vec::new();
    loop {
        let Some(line_end) = data.windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let size_text = std::str::from_utf8(&data[..line_end]).map_err(|_| "bad chunk size")?;
        let size_text = size_text.split(';').next().unwrap_or_default().trim();
        let size =
            usize::from_str_radix(size_text, 16).map_err(|_| "bad chunk size".to_string())?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Ok(Some(body));
        }
        if data.len() < size + 2 {
            return Ok(None);
        }
        body.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

/// The real HTTP(S) client.
#[derive(Clone)]
pub struct HttpFetch {
    /// `None` when the system gave no usable root certificate: every
    /// HTTPS call then fails with [`FetchError::NoRoots`].
    tls: Option<Arc<ClientConfig>>,
    timeout: Duration,
}

impl HttpFetch {
    /// A client trusting the operating system's root certificates.
    pub fn new() -> Self {
        Self {
            tls: native_tls_config(),
            timeout: TIMEOUT,
        }
    }

    fn read_answer(&self, stream: &mut impl Read, host: &str) -> Result<Response, FetchError> {
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let eof = match stream.read(&mut chunk) {
                Ok(0) => true,
                Ok(n) => {
                    raw.extend_from_slice(&chunk[..n]);
                    if raw.len() > MAX_RESPONSE {
                        return Err(FetchError::BadResponse {
                            host: host.to_string(),
                            error: "answer too large".into(),
                        });
                    }
                    false
                }
                // Servers may close without a TLS close_notify.
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => true,
                Err(e) => {
                    return Err(FetchError::Io {
                        host: host.to_string(),
                        error: e.to_string(),
                    })
                }
            };
            let parsed = parse_response(&raw, eof).map_err(|error| FetchError::BadResponse {
                host: host.to_string(),
                error,
            })?;
            match parsed {
                Some(response) => return Ok(response),
                None if eof => {
                    return Err(FetchError::BadResponse {
                        host: host.to_string(),
                        error: "empty answer".into(),
                    })
                }
                None => {}
            }
        }
    }
}

impl Default for HttpFetch {
    fn default() -> Self {
        Self::new()
    }
}

/// Client config with the system's roots and the *ring* provider.
fn native_tls_config() -> Option<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    let loaded = rustls_native_certs::load_native_certs();
    let (added, _ignored) = roots.add_parsable_certificates(loaded.certs);
    if added == 0 {
        return None;
    }
    let mut config = ClientConfig::builder_with_provider(crate::tls::provider())
        .with_safe_default_protocol_versions()
        .ok()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Some(Arc::new(config))
}

impl Fetch for HttpFetch {
    fn get(&self, url: &str) -> Result<Response, FetchError> {
        let url = parse_url(url)?;
        let host = url.host.clone();
        let addrs: Vec<_> = (url.host.as_str(), url.port)
            .to_socket_addrs()
            .map_err(|e| FetchError::Resolve {
                host: host.clone(),
                error: e.to_string(),
            })?
            .collect();
        let mut last = String::from("no address");
        let mut tcp = None;
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, self.timeout) {
                Ok(s) => {
                    tcp = Some(s);
                    break;
                }
                Err(e) => last = e.to_string(),
            }
        }
        let tcp = tcp.ok_or(FetchError::Connect {
            host: host.clone(),
            error: last,
        })?;
        let io = |e: std::io::Error| FetchError::Io {
            host: host.clone(),
            error: e.to_string(),
        };
        tcp.set_read_timeout(Some(self.timeout)).map_err(io)?;
        tcp.set_write_timeout(Some(self.timeout)).map_err(io)?;
        let request = build_request(&url);

        if !url.https {
            let mut tcp = tcp;
            tcp.write_all(&request).map_err(io)?;
            return self.read_answer(&mut tcp, &host);
        }
        let tls = self.tls.clone().ok_or(FetchError::NoRoots)?;
        let name = ServerName::try_from(url.host.clone()).map_err(|e| FetchError::Tls {
            host: host.clone(),
            error: e.to_string(),
        })?;
        let conn = ClientConnection::new(tls, name).map_err(|e| FetchError::Tls {
            host: host.clone(),
            error: e.to_string(),
        })?;
        let mut stream = StreamOwned::new(conn, tcp);
        stream
            .write_all(&request)
            .and_then(|_| stream.flush())
            .map_err(|e| {
                // Certificate problems surface on the first write.
                if e.kind() == ErrorKind::InvalidData {
                    FetchError::Tls {
                        host: host.clone(),
                        error: e.to_string(),
                    }
                } else {
                    io(e)
                }
            })?;
        self.read_answer(&mut stream, &host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_parse_and_plain_http_is_loopback_only() {
        let u = parse_url("https://www.duckdns.org/update?domains=example&token=x").unwrap();
        assert!(u.https);
        assert_eq!(u.host, "www.duckdns.org");
        assert_eq!(u.port, 443);
        assert_eq!(u.target, "/update?domains=example&token=x");
        assert_eq!(u.host_header(), "www.duckdns.org");

        let u = parse_url("HTTPS://ifconfig.co/port/8443").unwrap();
        assert_eq!(
            (u.host.as_str(), u.target.as_str()),
            ("ifconfig.co", "/port/8443")
        );
        let u = parse_url("https://example.org").unwrap();
        assert_eq!(u.target, "/");
        let u = parse_url("https://example.org?x=1#frag").unwrap();
        assert_eq!(u.target, "/?x=1");

        let u = parse_url("http://127.0.0.1:5000/update").unwrap();
        assert!(!u.https);
        assert_eq!(u.port, 5000);
        assert_eq!(u.host_header(), "127.0.0.1:5000");
        let u = parse_url("http://[::1]:8080/p").unwrap();
        assert_eq!(u.host, "::1");
        assert_eq!(u.host_header(), "[::1]:8080");
        assert!(parse_url("http://localhost/x").is_ok());

        assert_eq!(
            parse_url("http://www.duckdns.org/update?token=secret"),
            Err(FetchError::Insecure {
                host: "www.duckdns.org".into()
            })
        );
        for bad in [
            "ftp://x/",
            "https://",
            "https://:443/",
            "https://host:0/",
            "https://host:99999/",
            "https://user@host/",
            "www.duckdns.org/update",
            "https://[::1/",
        ] {
            assert!(parse_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn errors_never_show_the_url() {
        let e = parse_url("http://www.duckdns.org/update?token=00000000-secret").unwrap_err();
        assert!(!e.to_string().contains("secret"));
        assert!(!e.to_string().contains("token"));
    }

    #[test]
    fn request_is_a_plain_get() {
        let u = parse_url("https://ifconfig.co/port/8443").unwrap();
        let text = String::from_utf8(build_request(&u)).unwrap();
        assert!(text.starts_with("GET /port/8443 HTTP/1.1\r\nHost: ifconfig.co\r\n"));
        assert!(text.contains("Connection: close\r\n"));
        assert!(text.contains("User-Agent: ArcadiaNexusCoord/"));
        assert!(text.ends_with("\r\n\r\n"));
    }

    #[test]
    fn responses_with_length_chunks_or_eof() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOKextra";
        assert_eq!(
            parse_response(raw, false).unwrap(),
            Some(Response {
                status: 200,
                body: b"OK".to_vec()
            })
        );
        let part = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nOK";
        assert_eq!(parse_response(part, false).unwrap(), None);
        assert!(parse_response(part, true).is_err());

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nOK\r\n3\r\n\nx\n\r\n0\r\n\r\n";
        assert_eq!(
            parse_response(chunked, false).unwrap().unwrap().body,
            b"OK\nx\n"
        );
        let eof = b"HTTP/1.0 429 Too Many Requests\r\n\r\nslow down";
        assert_eq!(parse_response(eof, false).unwrap(), None);
        let r = parse_response(eof, true).unwrap().unwrap();
        assert_eq!((r.status, r.text().as_str()), (429, "slow down"));
        assert!(parse_response(b"garbage", true).is_err());
        assert!(parse_response(b"SSH-2.0\r\n\r\n", true).is_err());
    }
}
