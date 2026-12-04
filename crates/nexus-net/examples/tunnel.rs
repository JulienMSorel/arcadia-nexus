//! Runs a WireGuard tunnel from a static test config (P1-03).
//!
//! ```text
//! cargo run -p nexus-net --example tunnel --release -- path\to\config.toml
//! ```
//!
//! Windows only, from a terminal run as administrator, with `wintun.dll`
//! next to the exe. See docs/ONBOARDING.md, "Try the tunnel".

use std::process::ExitCode;

use nexus_net::keys::encode_key;
use nexus_net::{run_tunnel, TestConfig};

fn main() -> ExitCode {
    let Some(path) = std::env::args_os().nth(1) else {
        eprintln!("usage: tunnel <config.toml>");
        return ExitCode::from(2);
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("cannot read {}: {e}", path.to_string_lossy());
            return ExitCode::FAILURE;
        }
    };
    let config = match TestConfig::from_toml_str(&text) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("{}: {e}", path.to_string_lossy());
            return ExitCode::FAILURE;
        }
    };

    println!("this device: {}", config.address);
    println!(
        "this device's public key: {}",
        encode_key(&config.private_key.public_key())
    );
    for peer in &config.peers {
        println!(
            "peer {} at {} (keepalive {})",
            peer.address,
            peer.endpoint,
            peer.persistent_keepalive
                .map_or("off".to_string(), |s| format!("{s} s"))
        );
    }

    match run_tunnel(&config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
