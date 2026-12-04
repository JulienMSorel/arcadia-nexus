//! Arcadia Nexus networking: WireGuard tunnels (boringtun) over a wintun
//! virtual adapter. Phase 1 step P1-03: two devices from a static test
//! config, no coordinator yet (see docs/ONBOARDING.md, "Try the tunnel").
//!
//! Pure modules (tested everywhere): [`keys`], [`test_config`],
//! [`routing`], [`engine`], [`adapter`]. Windows I/O: [`run_tunnel`].

pub mod adapter;
pub mod engine;
pub mod keys;
pub mod routing;
pub mod test_config;

#[cfg(windows)]
mod windows_tunnel;

pub use adapter::TunnelError;
pub use engine::Engine;
pub use test_config::TestConfig;

/// Creates the virtual adapter and runs the tunnels of `config` until the
/// process is stopped. Windows only; needs admin and `wintun.dll` next to
/// the exe. Returns only on an error.
pub fn run_tunnel(config: &TestConfig) -> Result<(), TunnelError> {
    #[cfg(windows)]
    {
        windows_tunnel::run(config)
    }
    #[cfg(not(windows))]
    {
        let _ = config;
        Err(TunnelError::NotWindows)
    }
}

/// Crate version, for the build summary and the About page.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_matches_workspace() {
        assert_eq!(super::version(), nexus_core::version());
    }
}
