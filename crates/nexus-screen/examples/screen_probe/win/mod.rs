//! Everything that talks to Windows.

pub mod capture;
pub mod desktop;
pub mod encode;
pub mod guide;
pub mod helper;
pub mod input;
pub mod service;
pub mod system;
pub mod window;

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::cli::{Cli, Command, Lang};
use crate::facts::Facts;
use crate::texts::Texts;

/// Nothing of the probe lives longer than this, whatever hangs.
pub const LONGEST_RUN: Duration = Duration::from_secs(15 * 60);

pub fn run(cli: Cli) -> i32 {
    system::see_real_pixels();
    let lang = cli.lang.unwrap_or_else(Lang::from_system);
    match cli.command {
        Command::Help => {
            println!("{}", Texts::new(lang).usage);
            0
        }
        Command::Run => guide::run(lang),
        Command::Local => guide::local(lang),
        Command::Clean => guide::clean(lang),
        Command::Service { .. } => service::dispatch(),
        Command::Helper { folder } => helper::run(&folder),
    }
}

/// An error as its Windows number only: Windows' own sentences are in the
/// PC's language and could name files.
pub fn code(e: &windows::core::Error) -> String {
    format!("0x{:08X}", e.code().0)
}

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// The folder the processes share.
#[derive(Clone)]
pub struct Shared(pub PathBuf);

impl Shared {
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// Writes a file so that nobody ever reads half of it.
    pub fn write(&self, name: &str, facts: &Facts) -> std::io::Result<()> {
        let temporary = self.file(&format!("{name}.new"));
        std::fs::write(&temporary, facts.to_text())?;
        std::fs::rename(temporary, self.file(name))
    }

    pub fn read(&self, name: &str) -> Option<Facts> {
        std::fs::read_to_string(self.file(name))
            .ok()
            .map(|text| Facts::from_text(&text))
    }

    pub fn has(&self, name: &str) -> bool {
        self.file(name).exists()
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}
