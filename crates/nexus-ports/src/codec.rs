//! Minecraft Java Edition wire format for the status protocol ("Server
//! List Ping"): VarInt, length-prefixed UTF-8 strings and packet framing.
//!
//! Everything here is pure except [`read_packet`], which reads from any
//! [`Read`] (a `TcpStream` in the client, a byte slice in the tests).
//!
//! A packet on the wire is `VarInt length` + `VarInt packet id` + payload,
//! where `length` counts the id and the payload. The status protocol never
//! uses compression or encryption.

use std::fmt;
use std::io::{self, Read};

/// A VarInt is at most 5 bytes (7 data bits per byte, 32 bits in total).
pub const VARINT_MAX_BYTES: usize = 5;

/// Longest server address the handshake carries (vanilla's limit).
pub const MAX_HOST_LEN: usize = 255;

/// Packet id of the handshake, the status request and the status response.
pub const PACKET_STATUS: i32 = 0x00;
/// Packet id of the ping request and the pong response.
pub const PACKET_PING: i32 = 0x01;

/// "Next state" value in the handshake that asks for the status protocol.
pub const NEXT_STATE_STATUS: i32 = 1;

/// Protocol version sent in the handshake. By convention a client that only
/// wants the status (and does not know the server's version) sends -1.
pub const STATUS_PROTOCOL_VERSION: i32 = -1;

/// Why bytes could not be decoded. For developers; the app shows its own
/// texts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// The input ended in the middle of a value.
    UnexpectedEnd,
    /// A VarInt had a continuation bit on its fifth byte.
    VarIntTooLong,
    /// The fifth byte of a VarInt carried more than the 4 bits left of 32.
    VarIntOverflow,
    /// A length (packet or string) was negative.
    NegativeLength(i32),
    /// A packet length of zero (every packet has at least an id).
    EmptyPacket,
    /// A string was not valid UTF-8.
    InvalidUtf8,
    /// The server sent another packet than the one expected.
    UnexpectedPacket { expected: i32, got: i32 },
    /// Bytes left over after the expected fields of a packet.
    TrailingBytes(usize),
    /// The status JSON did not parse; the text is serde_json's message.
    Json(String),
    /// The status JSON parsed but lacks a required field or has a wrong type.
    MissingField(&'static str),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEnd => write!(f, "input ended in the middle of a value"),
            Self::VarIntTooLong => write!(f, "VarInt longer than 5 bytes"),
            Self::VarIntOverflow => write!(f, "VarInt does not fit in 32 bits"),
            Self::NegativeLength(n) => write!(f, "negative length {n}"),
            Self::EmptyPacket => write!(f, "packet of length 0"),
            Self::InvalidUtf8 => write!(f, "string is not valid UTF-8"),
            Self::UnexpectedPacket { expected, got } => {
                write!(f, "expected packet {expected:#04x}, got {got:#04x}")
            }
            Self::TrailingBytes(n) => write!(f, "{n} unexpected bytes after the packet fields"),
            Self::Json(e) => write!(f, "status JSON does not parse: {e}"),
            Self::MissingField(name) => write!(f, "status JSON lacks a valid `{name}`"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Appends `value` as a VarInt (negative numbers take 5 bytes, as the
/// protocol treats the bits as unsigned).
pub fn write_varint(out: &mut Vec<u8>, value: i32) {
    let mut v = value as u32;
    loop {
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Number of bytes [`write_varint`] uses for `value`.
pub fn varint_len(value: i32) -> usize {
    let mut v = value as u32;
    let mut n = 1;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

/// Decodes one VarInt from the start of `input` and advances it.
pub fn read_varint(input: &mut &[u8]) -> Result<i32, DecodeError> {
    let mut result: u32 = 0;
    for i in 0..VARINT_MAX_BYTES {
        let (&byte, rest) = input.split_first().ok_or(DecodeError::UnexpectedEnd)?;
        *input = rest;
        result = add_varint_byte(result, i, byte)?;
        if byte & 0x80 == 0 {
            return Ok(result as i32);
        }
    }
    Err(DecodeError::VarIntTooLong)
}

/// Shared step of both VarInt readers: adds byte number `i` to `acc`.
fn add_varint_byte(acc: u32, i: usize, byte: u8) -> Result<u32, DecodeError> {
    let data = (byte & 0x7F) as u32;
    if i == VARINT_MAX_BYTES - 1 {
        if byte & 0x80 != 0 {
            return Err(DecodeError::VarIntTooLong);
        }
        if data > 0x0F {
            return Err(DecodeError::VarIntOverflow);
        }
    }
    Ok(acc | (data << (7 * i)))
}

/// Appends a string: VarInt byte length + UTF-8 bytes.
pub fn write_string(out: &mut Vec<u8>, s: &str) {
    write_varint(out, s.len() as i32);
    out.extend_from_slice(s.as_bytes());
}

/// Decodes one length-prefixed UTF-8 string and advances `input`.
pub fn read_string(input: &mut &[u8]) -> Result<String, DecodeError> {
    let len = read_varint(input)?;
    let len = usize::try_from(len).map_err(|_| DecodeError::NegativeLength(len))?;
    if input.len() < len {
        return Err(DecodeError::UnexpectedEnd);
    }
    let (bytes, rest) = input.split_at(len);
    *input = rest;
    String::from_utf8(bytes.to_vec()).map_err(|_| DecodeError::InvalidUtf8)
}

/// Frames a packet: VarInt length (of id + payload), VarInt id, payload.
pub fn frame_packet(id: i32, payload: &[u8]) -> Vec<u8> {
    let body_len = varint_len(id) + payload.len();
    let mut out = Vec::with_capacity(VARINT_MAX_BYTES + body_len);
    write_varint(&mut out, body_len as i32);
    write_varint(&mut out, id);
    out.extend_from_slice(payload);
    out
}

/// Handshake packet that switches the connection to the status protocol.
/// `host` is the name or IP as the user typed it (IPv6 without brackets);
/// the caller keeps it to [`MAX_HOST_LEN`] bytes.
pub fn handshake_packet(protocol: i32, host: &str, port: u16) -> Vec<u8> {
    let mut payload = Vec::with_capacity(host.len() + 10);
    write_varint(&mut payload, protocol);
    write_string(&mut payload, host);
    payload.extend_from_slice(&port.to_be_bytes());
    write_varint(&mut payload, NEXT_STATE_STATUS);
    frame_packet(PACKET_STATUS, &payload)
}

/// Status request packet (id 0, no fields).
pub fn status_request_packet() -> Vec<u8> {
    frame_packet(PACKET_STATUS, &[])
}

/// Ping request packet (id 1, an i64 the server echoes back).
pub fn ping_packet(payload: i64) -> Vec<u8> {
    frame_packet(PACKET_PING, &payload.to_be_bytes())
}

/// The fields of a decoded handshake (used by tests and fake servers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handshake {
    pub protocol: i32,
    pub host: String,
    pub port: u16,
    pub next_state: i32,
}

/// Decodes the body (id + payload, without the length) of a handshake.
pub fn parse_handshake(body: &[u8]) -> Result<Handshake, DecodeError> {
    let mut input = body;
    expect_id(&mut input, PACKET_STATUS)?;
    let protocol = read_varint(&mut input)?;
    let host = read_string(&mut input)?;
    let port = read_u16(&mut input)?;
    let next_state = read_varint(&mut input)?;
    expect_end(input)?;
    Ok(Handshake {
        protocol,
        host,
        port,
        next_state,
    })
}

/// Decodes the body of a status response into its JSON text.
pub fn parse_status_response(body: &[u8]) -> Result<String, DecodeError> {
    let mut input = body;
    expect_id(&mut input, PACKET_STATUS)?;
    let json = read_string(&mut input)?;
    expect_end(input)?;
    Ok(json)
}

/// Decodes the body of a ping request or pong response into its payload.
pub fn parse_ping(body: &[u8]) -> Result<i64, DecodeError> {
    let mut input = body;
    expect_id(&mut input, PACKET_PING)?;
    if input.len() < 8 {
        return Err(DecodeError::UnexpectedEnd);
    }
    let (bytes, rest) = input.split_at(8);
    expect_end(rest)?;
    let mut buf = [0u8; 8];
    buf.copy_from_slice(bytes);
    Ok(i64::from_be_bytes(buf))
}

fn expect_id(input: &mut &[u8], expected: i32) -> Result<(), DecodeError> {
    let got = read_varint(input)?;
    if got == expected {
        Ok(())
    } else {
        Err(DecodeError::UnexpectedPacket { expected, got })
    }
}

fn expect_end(input: &[u8]) -> Result<(), DecodeError> {
    if input.is_empty() {
        Ok(())
    } else {
        Err(DecodeError::TrailingBytes(input.len()))
    }
}

fn read_u16(input: &mut &[u8]) -> Result<u16, DecodeError> {
    if input.len() < 2 {
        return Err(DecodeError::UnexpectedEnd);
    }
    let v = u16::from_be_bytes([input[0], input[1]]);
    *input = &input[2..];
    Ok(v)
}

/// Why [`read_packet`] failed.
#[derive(Debug)]
pub enum ReadError {
    /// The reader failed (timeout, reset, end of stream...).
    Io(io::Error),
    /// The length prefix was not a valid VarInt or was negative or zero.
    Decode(DecodeError),
    /// The announced packet is longer than the caller's limit; nothing of
    /// the body was read.
    TooLarge { length: usize, limit: usize },
}

impl From<io::Error> for ReadError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Reads one framed packet and returns its body (id + payload). The length
/// is checked against `max_len` before anything else is read or allocated.
pub fn read_packet<R: Read>(reader: &mut R, max_len: usize) -> Result<Vec<u8>, ReadError> {
    let mut length: u32 = 0;
    let mut done = false;
    for i in 0..VARINT_MAX_BYTES {
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte)?;
        length = add_varint_byte(length, i, byte[0]).map_err(ReadError::Decode)?;
        if byte[0] & 0x80 == 0 {
            done = true;
            break;
        }
    }
    if !done {
        return Err(ReadError::Decode(DecodeError::VarIntTooLong));
    }
    let length = length as i32;
    let length = usize::try_from(length)
        .map_err(|_| ReadError::Decode(DecodeError::NegativeLength(length)))?;
    if length == 0 {
        return Err(ReadError::Decode(DecodeError::EmptyPacket));
    }
    if length > max_len {
        return Err(ReadError::TooLarge {
            length,
            limit: max_len,
        });
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(v: i32) -> Vec<u8> {
        let mut out = Vec::new();
        write_varint(&mut out, v);
        out
    }

    fn dec(bytes: &[u8]) -> Result<i32, DecodeError> {
        let mut input = bytes;
        let v = read_varint(&mut input)?;
        assert!(input.is_empty(), "left over: {input:?}");
        Ok(v)
    }

    #[test]
    fn varint_known_values() {
        // Table from the protocol documentation.
        let cases: &[(i32, &[u8])] = &[
            (0, &[0x00]),
            (1, &[0x01]),
            (2, &[0x02]),
            (127, &[0x7f]),
            (128, &[0x80, 0x01]),
            (255, &[0xff, 0x01]),
            (25565, &[0xdd, 0xc7, 0x01]),
            (2097151, &[0xff, 0xff, 0x7f]),
            (2147483647, &[0xff, 0xff, 0xff, 0xff, 0x07]),
            (-1, &[0xff, 0xff, 0xff, 0xff, 0x0f]),
            (-2147483648, &[0x80, 0x80, 0x80, 0x80, 0x08]),
        ];
        for &(value, bytes) in cases {
            assert_eq!(enc(value), bytes, "encode {value}");
            assert_eq!(varint_len(value), bytes.len(), "len {value}");
            assert_eq!(dec(bytes), Ok(value), "decode {value}");
        }
    }

    #[test]
    fn varint_round_trip_and_max_five_bytes() {
        for v in [0, 1, 300, 767, i32::MAX, i32::MIN, -1, -767, 1 << 28] {
            let bytes = enc(v);
            assert!(bytes.len() <= VARINT_MAX_BYTES);
            assert_eq!(dec(&bytes), Ok(v));
        }
    }

    #[test]
    fn varint_rejects_bad_input() {
        assert_eq!(dec(&[]), Err(DecodeError::UnexpectedEnd));
        assert_eq!(dec(&[0x80]), Err(DecodeError::UnexpectedEnd));
        assert_eq!(dec(&[0xff, 0xff]), Err(DecodeError::UnexpectedEnd));
        // Continuation bit on the fifth byte: a sixth byte would follow.
        assert_eq!(
            dec(&[0xff, 0xff, 0xff, 0xff, 0x8f, 0x01]),
            Err(DecodeError::VarIntTooLong)
        );
        // Fifth byte with bits beyond 32.
        assert_eq!(
            dec(&[0xff, 0xff, 0xff, 0xff, 0x1f]),
            Err(DecodeError::VarIntOverflow)
        );
        assert_eq!(
            dec(&[0x80, 0x80, 0x80, 0x80, 0x70]),
            Err(DecodeError::VarIntOverflow)
        );
    }

    #[test]
    fn varint_stops_at_first_complete_value() {
        let mut input: &[u8] = &[0xdd, 0xc7, 0x01, 0x05];
        assert_eq!(read_varint(&mut input), Ok(25565));
        assert_eq!(input, &[0x05]);
    }

    #[test]
    fn strings_round_trip_and_reject_bad_lengths() {
        let mut out = Vec::new();
        write_string(&mut out, "héllo §a");
        let mut input = out.as_slice();
        assert_eq!(read_string(&mut input).unwrap(), "héllo §a");
        assert!(input.is_empty());

        // Longer than what is left.
        let mut input: &[u8] = &[0x05, b'a', b'b'];
        assert_eq!(read_string(&mut input), Err(DecodeError::UnexpectedEnd));
        // Negative length.
        let mut input: &[u8] = &[0xff, 0xff, 0xff, 0xff, 0x0f];
        assert_eq!(
            read_string(&mut input),
            Err(DecodeError::NegativeLength(-1))
        );
        // Not UTF-8.
        let mut input: &[u8] = &[0x02, 0xc3, 0x28];
        assert_eq!(read_string(&mut input), Err(DecodeError::InvalidUtf8));
    }

    #[test]
    fn frames_handshake_byte_for_byte() {
        let packet = handshake_packet(767, "localhost", 25565);
        let expected: Vec<u8> = [
            &[0x10, 0x00][..], // length 16, id 0
            &[0xff, 0x05],     // protocol 767
            &[0x09],           // host length
            b"localhost",      // host
            &[0x63, 0xdd],     // port 25565, big endian
            &[0x01],           // next state: status
        ]
        .concat();
        assert_eq!(packet, expected);

        let body = read_packet(&mut packet.as_slice(), 64).unwrap();
        assert_eq!(
            parse_handshake(&body),
            Ok(Handshake {
                protocol: 767,
                host: "localhost".into(),
                port: 25565,
                next_state: NEXT_STATE_STATUS,
            })
        );
    }

    #[test]
    fn frames_status_request_and_ping() {
        assert_eq!(status_request_packet(), vec![0x01, 0x00]);
        let ping = ping_packet(0x0102030405060708);
        assert_eq!(ping, vec![0x09, 0x01, 1, 2, 3, 4, 5, 6, 7, 8]);
        let body = read_packet(&mut ping.as_slice(), 16).unwrap();
        assert_eq!(parse_ping(&body), Ok(0x0102030405060708));
        assert_eq!(parse_ping(&body[..5]), Err(DecodeError::UnexpectedEnd));
    }

    #[test]
    fn status_response_round_trip() {
        let mut payload = Vec::new();
        write_string(&mut payload, r#"{"a":1}"#);
        let packet = frame_packet(PACKET_STATUS, &payload);
        let body = read_packet(&mut packet.as_slice(), 1024).unwrap();
        assert_eq!(parse_status_response(&body).unwrap(), r#"{"a":1}"#);

        // Wrong packet id.
        let wrong = frame_packet(PACKET_PING, &payload);
        let body = read_packet(&mut wrong.as_slice(), 1024).unwrap();
        assert_eq!(
            parse_status_response(&body),
            Err(DecodeError::UnexpectedPacket {
                expected: PACKET_STATUS,
                got: PACKET_PING
            })
        );

        // Trailing garbage.
        let mut long = payload.clone();
        long.push(0);
        let packet = frame_packet(PACKET_STATUS, &long);
        let body = read_packet(&mut packet.as_slice(), 1024).unwrap();
        assert_eq!(
            parse_status_response(&body),
            Err(DecodeError::TrailingBytes(1))
        );
    }

    #[test]
    fn read_packet_checks_length_before_reading() {
        // Announces 1 MiB, then nothing: must fail with TooLarge, not wait.
        let mut prefix = Vec::new();
        write_varint(&mut prefix, 1 << 20);
        match read_packet(&mut prefix.as_slice(), 64 * 1024) {
            Err(ReadError::TooLarge { length, limit }) => {
                assert_eq!(length, 1 << 20);
                assert_eq!(limit, 64 * 1024);
            }
            other => panic!("expected TooLarge, got {other:?}"),
        }
    }

    #[test]
    fn read_packet_rejects_bad_lengths_and_short_bodies() {
        let mut neg: &[u8] = &[0xff, 0xff, 0xff, 0xff, 0x0f];
        assert!(matches!(
            read_packet(&mut neg, 100),
            Err(ReadError::Decode(DecodeError::NegativeLength(-1)))
        ));
        let mut zero: &[u8] = &[0x00];
        assert!(matches!(
            read_packet(&mut zero, 100),
            Err(ReadError::Decode(DecodeError::EmptyPacket))
        ));
        let mut long: &[u8] = &[0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
        assert!(matches!(
            read_packet(&mut long, 100),
            Err(ReadError::Decode(DecodeError::VarIntTooLong))
        ));
        let mut short: &[u8] = &[0x05, 0x00, 0x01];
        match read_packet(&mut short, 100) {
            Err(ReadError::Io(e)) => assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof),
            other => panic!("expected EOF, got {other:?}"),
        }
        let mut empty: &[u8] = &[];
        assert!(matches!(
            read_packet(&mut empty, 100),
            Err(ReadError::Io(_))
        ));
    }
}
