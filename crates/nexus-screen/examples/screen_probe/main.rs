//! `screen_probe`: the feasibility test of the own remote screen (P4-01).
//! Not product code. It answers, on a real PC, whether a helper that our
//! Windows service starts as SYSTEM in the session on the screen can
//! capture and control the normal desktop, a UAC prompt and the lock
//! screen, and how fast capture and H.264 encoding are.
//!
//! How to run and read it: docs/ONBOARDING.md, section 6.12.
//!
//! Processes: the terminal (`win::guide`, administrator) installs a
//! temporary service (`win::service`), which starts the helper
//! (`win::helper`) with its own LocalSystem token. They talk through small
//! text files (`facts`) in a folder only SYSTEM and administrators can
//! open. No network anywhere.
#![cfg_attr(not(windows), allow(dead_code))]

mod cli;
mod facts;
mod keys;
mod picture;
mod report;
mod texts;
#[cfg(windows)]
mod win;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match cli::parse(&args) {
        Ok(cli) => run(cli),
        Err(bad) => {
            let t = texts::Texts::new(cli::Lang::from_system());
            eprintln!("{}: {bad}\n\n{}", t.unknown_argument, t.usage);
            2
        }
    };
    std::process::exit(code);
}

#[cfg(windows)]
fn run(cli: cli::Cli) -> i32 {
    win::run(cli)
}

#[cfg(not(windows))]
fn run(_: cli::Cli) -> i32 {
    eprintln!("screen_probe: Windows only");
    1
}
