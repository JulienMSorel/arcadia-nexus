//! Virtual adapter settings and setup errors, without I/O. The Windows
//! code that uses them lives in `windows_tunnel`.

use std::fmt;
use std::io::ErrorKind;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

/// Name of the wintun adapter as Windows shows it (no spaces, so it needs
/// no quoting on the `netsh` command line).
pub const ADAPTER_NAME: &str = "ArcadiaNexus";
/// Wintun "tunnel type" shown in the adapter's description.
pub const TUNNEL_TYPE: &str = "ArcadiaNexus";
/// Fixed adapter GUID, so Windows keeps one network profile for it instead
/// of a new "Unidentified network N" on every start.
pub const ADAPTER_GUID: u128 = 0x6a1e_3c52_9d4b_4f7e_8b20_5c1d_a7e4_0f93;
/// Prefix of the Nexus network, `100.64.0.0/16`.
pub const PREFIX_LEN: u8 = 16;
/// WireGuard's usual MTU: 1500 minus IPv4/UDP/WireGuard overhead.
pub const MTU: u16 = 1420;
/// The wintun driver library, loaded at runtime from next to the exe.
pub const WINTUN_DLL: &str = "wintun.dll";

/// Subnet mask for a prefix length, e.g. 16 -> 255.255.0.0.
pub fn netmask(prefix_len: u8) -> Ipv4Addr {
    let bits = match prefix_len {
        0 => 0,
        n if n >= 32 => u32::MAX,
        n => u32::MAX << (32 - n),
    };
    Ipv4Addr::from(bits)
}

/// `netsh` arguments that give the adapter its static virtual IP.
pub fn set_address_args(adapter: &str, address: Ipv4Addr, prefix_len: u8) -> Vec<String> {
    vec![
        "interface".into(),
        "ipv4".into(),
        "set".into(),
        "address".into(),
        format!("name={adapter}"),
        "source=static".into(),
        format!("address={address}"),
        format!("mask={}", netmask(prefix_len)),
    ]
}

/// `netsh` arguments that set the adapter's IPv4 MTU until the next reboot.
pub fn set_mtu_args(adapter: &str, mtu: u16) -> Vec<String> {
    vec![
        "interface".into(),
        "ipv4".into(),
        "set".into(),
        "subinterface".into(),
        adapter.into(),
        format!("mtu={mtu}"),
        "store=active".into(),
    ]
}

/// Where `wintun.dll` must be: in the same folder as the running exe.
pub fn wintun_dll_path(exe: &Path) -> PathBuf {
    exe.parent()
        .unwrap_or_else(|| Path::new("."))
        .join(WINTUN_DLL)
}

/// UDP receive errors to skip instead of stopping. Windows reports an ICMP
/// "port unreachable" for an earlier send as `ConnectionReset` on the next
/// receive, e.g. while the other device is not running yet.
pub fn is_transient_udp_error(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::ConnectionReset
            | ErrorKind::ConnectionRefused
            | ErrorKind::Interrupted
            | ErrorKind::WouldBlock
            | ErrorKind::TimedOut
    )
}

/// Why the tunnel could not start or stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelError {
    /// `wintun.dll` is not next to the exe.
    WintunMissing(PathBuf),
    /// `wintun.dll` is there but could not be loaded.
    WintunLoad {
        path: PathBuf,
        error: String,
    },
    /// Creating or starting the adapter failed (usually: not admin).
    Adapter(String),
    /// `netsh` could not set the virtual IP.
    SetAddress(String),
    /// The UDP port is taken or not allowed.
    Bind {
        port: u16,
        error: String,
    },
    Io(String),
    /// Built for another OS.
    NotWindows,
}

impl fmt::Display for TunnelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TunnelError::WintunMissing(path) => write!(
                f,
                "{WINTUN_DLL} not found at {}. Download the wintun zip from \
                 https://www.wintun.net/, take wintun\\bin\\amd64\\wintun.dll \
                 out of it and put it in that folder, next to the exe.",
                path.display()
            ),
            TunnelError::WintunLoad { path, error } => write!(
                f,
                "could not load {} ({error}). Use the amd64 wintun.dll from the \
                 official zip at https://www.wintun.net/.",
                path.display()
            ),
            TunnelError::Adapter(e) => write!(
                f,
                "could not create the {ADAPTER_NAME} adapter ({e}). Run the terminal \
                 as administrator."
            ),
            TunnelError::SetAddress(e) => {
                write!(f, "could not set the adapter's virtual IP with netsh: {e}")
            }
            TunnelError::Bind { port, error } => write!(
                f,
                "could not open UDP port {port} ({error}). Is another tunnel \
                 already running?"
            ),
            TunnelError::Io(e) => write!(f, "{e}"),
            TunnelError::NotWindows => {
                write!(f, "the tunnel test runs on Windows only for now")
            }
        }
    }
}

impl std::error::Error for TunnelError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netmasks() {
        assert_eq!(netmask(16), Ipv4Addr::new(255, 255, 0, 0));
        assert_eq!(netmask(24), Ipv4Addr::new(255, 255, 255, 0));
        assert_eq!(netmask(0), Ipv4Addr::new(0, 0, 0, 0));
        assert_eq!(netmask(32), Ipv4Addr::new(255, 255, 255, 255));
        assert_eq!(netmask(40), Ipv4Addr::new(255, 255, 255, 255));
    }

    #[test]
    fn netsh_commands() {
        assert_eq!(
            set_address_args(ADAPTER_NAME, Ipv4Addr::new(100, 64, 0, 2), PREFIX_LEN).join(" "),
            "interface ipv4 set address name=ArcadiaNexus source=static \
             address=100.64.0.2 mask=255.255.0.0"
        );
        assert_eq!(
            set_mtu_args(ADAPTER_NAME, MTU).join(" "),
            "interface ipv4 set subinterface ArcadiaNexus mtu=1420 store=active"
        );
        assert!(!ADAPTER_NAME.contains(' '));
    }

    #[test]
    fn dll_sits_next_to_the_exe() {
        let exe = Path::new("D:/tunnel-test/tunnel.exe");
        assert_eq!(
            wintun_dll_path(exe),
            Path::new("D:/tunnel-test").join("wintun.dll")
        );
        assert_eq!(
            wintun_dll_path(Path::new("tunnel.exe")),
            Path::new("").join("wintun.dll")
        );
    }

    #[test]
    fn missing_dll_error_says_where_to_get_it() {
        let msg = TunnelError::WintunMissing(PathBuf::from("D:/x/wintun.dll")).to_string();
        assert!(msg.contains("https://www.wintun.net/"));
        assert!(msg.contains("amd64"));
        assert!(msg.contains("D:/x/wintun.dll"));
        assert!(TunnelError::Adapter("denied".into())
            .to_string()
            .contains("administrator"));
    }

    #[test]
    fn transient_udp_errors() {
        assert!(is_transient_udp_error(ErrorKind::ConnectionReset));
        assert!(is_transient_udp_error(ErrorKind::Interrupted));
        assert!(!is_transient_udp_error(ErrorKind::PermissionDenied));
        assert!(!is_transient_udp_error(ErrorKind::AddrInUse));
    }
}
