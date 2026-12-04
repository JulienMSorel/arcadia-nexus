//! Prints a new WireGuard key pair for a tunnel test config.
//!
//! ```text
//! cargo run -p nexus-net --example keygen
//! ```
//!
//! Put the private key in this device's config (`private_key`) and the
//! public key in the OTHER device's config (`[[peer]] public_key`). Never
//! commit either.

use nexus_net::keys::{encode_key, PrivateKey};

fn main() {
    let private = PrivateKey::generate();
    println!("private_key = \"{}\"", private.to_base64());
    println!("public_key  = \"{}\"", encode_key(&private.public_key()));
    println!();
    println!("private_key goes in THIS device's config.");
    println!("public_key goes in the OTHER device's config, under [[peer]].");
}
