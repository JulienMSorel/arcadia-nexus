//! The outside TCP port check, pure part: the request URL from the
//! configured template and reading the service's answer. No I/O.
//!
//! The default service is ifconfig.co (`https://ifconfig.co/port/{port}`):
//! it is the public instance of echoip (BSD-3-Clause), documents a JSON
//! port lookup that tries a TCP connection back to the address the request
//! comes from, and its page allows automated use at up to one request per
//! minute. Only the port is sent; the service sees the PC's public IP as
//! the request's source. The coordinator asks at start, every 30 minutes
//! and on demand (`status --check`), never more than once a minute.
//!
//! The template may use `{port}` and `{ip}` (the public IP, for services
//! that take it as a parameter); the answer must be JSON with a boolean
//! `reachable` (echoip) or `open`, or a `status` of `open`/`closed`.

use std::net::IpAddr;

use serde_json::Value;

/// The default port-check URL template.
pub const DEFAULT_URL: &str = "https://ifconfig.co/port/{port}";

/// The URL for `port`, or `None` when the template needs `{ip}` and the
/// public IP is not known yet.
pub fn check_url(template: &str, port: u16, ip: Option<IpAddr>) -> Option<String> {
    let url = template.trim().replace("{port}", &port.to_string());
    if url.contains("{ip}") {
        let ip = ip?;
        let text = match ip {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => v6.to_string(),
        };
        Some(url.replace("{ip}", &text))
    } else {
        Some(url)
    }
}

/// What the service said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub reachable: bool,
    /// The address the service tested, when it says.
    pub ip: Option<IpAddr>,
}

/// Reads the service's JSON answer for `port`. An answer for another port,
/// or without a verdict, is an error.
pub fn parse_answer(body: &str, port: u16) -> Result<Answer, String> {
    let value: Value =
        serde_json::from_str(body.trim()).map_err(|_| "the answer is not JSON".to_string())?;
    let obj = value.as_object().ok_or("the answer is not a JSON object")?;
    if let Some(p) = obj.get("port").and_then(Value::as_u64) {
        if p != u64::from(port) {
            return Err(format!("the answer is for port {p}"));
        }
    }
    let reachable = match (obj.get("reachable"), obj.get("open"), obj.get("status")) {
        (Some(Value::Bool(b)), _, _) | (None, Some(Value::Bool(b)), _) => *b,
        (None, None, Some(Value::String(s))) if s.eq_ignore_ascii_case("open") => true,
        (None, None, Some(Value::String(s))) if s.eq_ignore_ascii_case("closed") => false,
        _ => return Err("the answer has no verdict".into()),
    };
    let ip = obj
        .get("ip")
        .and_then(Value::as_str)
        .and_then(|s| s.parse().ok());
    Ok(Answer { reachable, ip })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_from_the_template() {
        assert_eq!(
            check_url(DEFAULT_URL, 8443, None).unwrap(),
            "https://ifconfig.co/port/8443"
        );
        let ip: IpAddr = "203.0.113.7".parse().unwrap();
        let t = "https://checker.example/api?host={ip}&port={port}";
        assert_eq!(
            check_url(t, 8443, Some(ip)).unwrap(),
            "https://checker.example/api?host=203.0.113.7&port=8443"
        );
        assert_eq!(check_url(t, 8443, None), None, "needs the IP first");
    }

    #[test]
    fn echoip_answers() {
        let open = parse_answer(r#"{"ip":"203.0.113.7","port":8443,"reachable":true}"#, 8443);
        assert_eq!(
            open.unwrap(),
            Answer {
                reachable: true,
                ip: Some("203.0.113.7".parse().unwrap())
            }
        );
        let closed = parse_answer(
            r#"{"ip":"203.0.113.7","port":8443,"reachable":false,"status":"refused"}"#,
            8443,
        )
        .unwrap();
        assert!(!closed.reachable);
        assert!(parse_answer(r#"{"port":80,"reachable":true}"#, 8443).is_err());
    }

    #[test]
    fn other_shapes_and_garbage() {
        assert!(parse_answer(r#"{"open": true}"#, 1).unwrap().reachable);
        assert!(parse_answer(r#"{"status": "OPEN"}"#, 1).unwrap().reachable);
        assert!(
            !parse_answer(r#"{"status": "closed"}"#, 1)
                .unwrap()
                .reachable
        );
        for bad in [
            "",
            "<html>",
            "[]",
            r#"{"status":"maybe"}"#,
            r#"{"reachable":"yes"}"#,
        ] {
            assert!(parse_answer(bad, 1).is_err(), "{bad}");
        }
    }
}
