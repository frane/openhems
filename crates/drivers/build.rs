//! Embeds every profile under `profiles/<protocol>/` into the binary.

use std::fmt::Write as _;
use std::path::Path;

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../profiles");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut out = String::new();
    for (konst, dir) in [("MODBUS", "modbus"), ("HTTP", "http"), ("MQTT", "mqtt")] {
        let d = root.join(dir);
        println!("cargo:rerun-if-changed={}", d.display());
        let mut files: Vec<_> = std::fs::read_dir(&d)
            .map(|r| r.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default();
        files.retain(|p| p.extension().is_some_and(|e| e == "toml"));
        files.sort();
        writeln!(out, "pub const {konst}_PROFILES: &[(&str, &str)] = &[").unwrap();
        for p in files {
            let id = p.file_stem().unwrap().to_string_lossy();
            let path = p.canonicalize().unwrap();
            writeln!(
                out,
                "    ({id:?}, include_str!({:?})),",
                path.display().to_string()
            )
            .unwrap();
        }
        writeln!(out, "];").unwrap();
    }
    let dest = Path::new(&std::env::var("OUT_DIR").unwrap()).join("profiles.rs");
    std::fs::write(dest, out).unwrap();
}
