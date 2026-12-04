//! Embeds the theme fonts that exist in `assets/fonts/*.ttf` (see
//! `src/fonts.rs`). A missing file is simply left out, so the app still
//! builds and falls back to egui's default font.

use std::fmt::Write as _;
use std::path::Path;

fn main() {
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
