//! Embeds the theme fonts that exist in `assets/fonts/*.ttf` (see
//! `src/fonts.rs`). A missing file is simply left out, so the app still
//! builds and falls back to egui's default font.
//!
//! Also embeds the official `wintun.dll` when the environment variable
//! `NEXUS_WINTUN_DLL` names it (CLAUDE.md exception, Greg 2026-12-07): the
//! DLL is never in the repo and never downloaded by the build. With the
//! variable set, this sets the cfg `nexus_wintun`, the path to embed
//! (`NEXUS_WINTUN_PATH`) and the file's SHA-256 (`NEXUS_WINTUN_SHA256`),
//! which the installer checks after extracting it and the About page
//! shows. Without it the app builds without an embedded DLL (tests,
//! clippy, CI) and keeps using a `wintun.dll` next to the exe.

use std::fmt::Write as _;
use std::path::Path;

use sha2::{Digest, Sha256};

/// `IMAGE_FILE_MACHINE_AMD64`.
const MACHINE_AMD64: u16 = 0x8664;

fn main() {
    embed_fonts();
    embed_wintun();
}

fn embed_fonts() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join("fonts");
    println!("cargo::rerun-if-changed={}", dir.display());

    let mut fonts: Vec<(String, String)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("ttf"))
        })
        .filter_map(|path| {
            let stem = path.file_stem()?.to_str()?.to_string();
            Some((stem, path.display().to_string()))
        })
        .collect();
    fonts.sort();

    let mut code = String::from(
        "/// Font files found in `assets/fonts` at build time: (file stem, bytes).\n\
         pub static EMBEDDED: &[(&str, &[u8])] = &[\n",
    );
    for (stem, path) in &fonts {
        println!("cargo::rerun-if-changed={path}");
        writeln!(code, "    ({stem:?}, include_bytes!({path:?})),").unwrap();
    }
    code.push_str("];\n");

    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("embedded_fonts.rs");
    std::fs::write(out, code).unwrap();
}

fn embed_wintun() {
    println!("cargo::rustc-check-cfg=cfg(nexus_wintun)");
    println!("cargo::rerun-if-env-changed=NEXUS_WINTUN_DLL");
    let Some(path) = std::env::var_os("NEXUS_WINTUN_DLL").filter(|p| !p.is_empty()) else {
        return;
    };
    let path = std::path::PathBuf::from(path);
    let path = std::fs::canonicalize(&path).unwrap_or_else(|e| {
        panic!(
            "NEXUS_WINTUN_DLL is set to {}, which cannot be read ({e}). Point it at the \
             official amd64 wintun.dll (wintun\\bin\\amd64\\wintun.dll from wintun.net) or \
             unset it to build without an embedded DLL.",
            path.display()
        )
    });
    println!("cargo::rerun-if-changed={}", path.display());
    let bytes = std::fs::read(&path)
        .unwrap_or_else(|e| panic!("cannot read NEXUS_WINTUN_DLL {}: {e}", path.display()));
    if pe_machine(&bytes) != Some(MACHINE_AMD64) {
        panic!(
            "NEXUS_WINTUN_DLL {} is not an amd64 DLL. Use wintun\\bin\\amd64\\wintun.dll \
             from the official wintun zip.",
            path.display()
        );
    }
    let sha256: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    // `include_bytes!` wants a plain path; the `\\?\` prefix canonicalize
    // adds on Windows is fine for it.
    println!("cargo::rustc-env=NEXUS_WINTUN_PATH={}", path.display());
    println!("cargo::rustc-env=NEXUS_WINTUN_SHA256={sha256}");
    println!("cargo::rustc-cfg=nexus_wintun");
}

/// The machine field of a PE file's COFF header, if `bytes` is a PE file.
/// (Same check as `install::pe_machine`, which is unit-tested.)
fn pe_machine(bytes: &[u8]) -> Option<u16> {
    if bytes.get(..2)? != b"MZ" {
        return None;
    }
    let at = u32::from_le_bytes(bytes.get(0x3c..0x40)?.try_into().ok()?) as usize;
    if bytes.get(at..at.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    let m = bytes.get(at + 4..at + 6)?;
    Some(u16::from_le_bytes([m[0], m[1]]))
}
