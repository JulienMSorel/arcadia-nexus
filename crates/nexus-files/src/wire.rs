//! Frames over a byte stream: 4-byte big-endian length + JSON (see
//! `nexus_core::files` for the protocol). Used by the server and by
//! clients (the tests now, the P3-02 client later).

use std::io::{self, Read, Write};

use nexus_core::files::{decode_frame_len, encode_frame, FrameError, MAGIC};
use serde::de::DeserializeOwned;
use serde::Serialize;

/// Why a frame could not be read.
#[derive(Debug)]
pub enum ReadError {
    /// The stream ended cleanly before a new frame.
    Closed,
    /// I/O error or timeout (also a stream cut inside a frame).
    Io(io::Error),
    /// Bad length prefix; the stream is out of step and must be closed.
    Frame(FrameError),
    /// The frame arrived but is not the expected JSON (the stream is still
    /// in step).
    Json(serde_json::Error),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::Closed => write!(f, "connection closed"),
            ReadError::Io(e) => write!(f, "{e}"),
            ReadError::Frame(e) => write!(f, "{e}"),
            ReadError::Json(e) => write!(f, "bad JSON: {e}"),
        }
    }
}

impl std::error::Error for ReadError {}

/// Reads one frame's JSON. A clean end of stream before the first byte is
/// [`ReadError::Closed`].
pub fn read_frame<T: DeserializeOwned>(r: &mut impl Read, max: usize) -> Result<T, ReadError> {
    let mut prefix = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match r.read(&mut prefix[got..]) {
            Ok(0) if got == 0 => return Err(ReadError::Closed),
            Ok(0) => return Err(ReadError::Io(io::ErrorKind::UnexpectedEof.into())),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(ReadError::Io(e)),
        }
    }
    let len = decode_frame_len(prefix, max).map_err(ReadError::Frame)?;
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload).map_err(ReadError::Io)?;
    serde_json::from_slice(&payload).map_err(ReadError::Json)
}

/// Writes one frame of JSON.
pub fn write_frame<T: Serialize>(w: &mut impl Write, value: &T, max: usize) -> io::Result<()> {
    let json = serde_json::to_vec(value).map_err(io::Error::other)?;
    let frame = encode_frame(&json, max).map_err(io::Error::other)?;
    w.write_all(&frame)?;
    w.flush()
}

/// Reads the 4-byte [`MAGIC`]; false when the peer sent something else.
pub fn read_magic(r: &mut impl Read) -> io::Result<bool> {
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic)?;
    Ok(magic == MAGIC)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::files::{Request, MAX_REQUEST_FRAME};

    #[test]
    fn frames_round_trip_on_a_stream() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &Request::Shares, MAX_REQUEST_FRAME).unwrap();
        write_frame(
            &mut buf,
            &Request::UploadCancel {
                share: "a".into(),
                path: "b".into(),
            },
            100,
        )
        .unwrap();
        let mut r = &buf[..];
        let a: Request = read_frame(&mut r, MAX_REQUEST_FRAME).unwrap();
        let b: Request = read_frame(&mut r, MAX_REQUEST_FRAME).unwrap();
        assert_eq!(a, Request::Shares);
        assert_eq!(
            b,
            Request::UploadCancel {
                share: "a".into(),
                path: "b".into()
            }
        );
        assert!(matches!(
            read_frame::<Request>(&mut r, MAX_REQUEST_FRAME),
            Err(ReadError::Closed)
        ));
    }

    #[test]
    fn bad_frames() {
        let mut r: &[u8] = &[0, 0, 1];
        assert!(matches!(
            read_frame::<Request>(&mut r, 10),
            Err(ReadError::Io(_))
        ));
        let mut r: &[u8] = &[0, 1, 0, 0];
        assert!(matches!(
            read_frame::<Request>(&mut r, 10),
            Err(ReadError::Frame(FrameError::TooLarge { .. }))
        ));
        let mut r: &[u8] = &[0, 0, 0, 2, b'{', b'}'];
        assert!(matches!(
            read_frame::<Request>(&mut r, 10),
            Err(ReadError::Json(_))
        ));
        assert!(write_frame(&mut Vec::new(), &Request::Shares, 3).is_err());
        assert!(read_magic(&mut &b"NXF1"[..]).unwrap());
        assert!(!read_magic(&mut &b"GET "[..]).unwrap());
    }
}
