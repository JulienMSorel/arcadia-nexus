//! Asks a Minecraft Java Edition server for its status and prints it.
//!
//! ```text
//! cargo run -p nexus-ports --example mcstatus -- 127.0.0.1:25565
//! ```
//!
//! The port defaults to 25565. Developer tool: texts are English only.

use std::process::ExitCode;

use nexus_ports::{ping, ModLoader, PingOptions, ServerAddress};

fn main() -> ExitCode {
    let arg = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let address = match ServerAddress::parse(&arg) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("bad address {arg:?}: {e}");
            return ExitCode::from(2);
        }
    };
    println!("Pinging {address} ...");
    match ping(&address, &PingOptions::default()) {
        Ok(reply) => {
            let s = &reply.status;
            let loader = match s.mod_loader {
                Some(ModLoader::NeoForge) => " NeoForge",
                Some(ModLoader::Forge) => " Forge",
                Some(ModLoader::Unknown) => " (modded)",
                None => "",
            };
            println!("online, {} ms", reply.latency_ms);
            println!(
                "version: {}{loader} (protocol {})",
                s.version.name, s.version.protocol
            );
            match &s.players {
                Some(p) => {
                    println!("players: {}/{}", p.online, p.max);
                    if !p.sample.is_empty() {
                        println!("sample:  {}", p.sample.join(", "));
                    }
                }
                None => println!("players: not reported"),
            }
            for (i, line) in s.motd.lines().enumerate() {
                println!("{} {line}", if i == 0 { "motd:   " } else { "        " });
            }
            println!("favicon: {}", if s.has_favicon { "yes" } else { "no" });
            ExitCode::SUCCESS
        }
        Err(e) => {
            println!("offline ({:?}): {e}", e.reason());
            ExitCode::FAILURE
        }
    }
}
