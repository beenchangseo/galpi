// A build script. It must not run. If it ran, shape/ran-build is left behind.
use std::path::Path;

fn main() {
    let here = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    std::fs::write(Path::new(&here).join("ran-build"), "").unwrap();
    let out = std::env::var("OUT_DIR").unwrap();
    let table = "pub fn generated_len() -> usize { 3 }\n";
    std::fs::write(Path::new(&out).join("table.rs"), table).unwrap();
}
