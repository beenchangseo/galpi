// 빌드 스크립트다. 돌면 안 된다. 돌았다면 shape/ran-build 가 남는다.
use std::path::Path;

fn main() {
    let here = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    std::fs::write(Path::new(&here).join("ran-build"), "").unwrap();
    let out = std::env::var("OUT_DIR").unwrap();
    let table = "pub fn generated_len() -> usize { 3 }\n";
    std::fs::write(Path::new(&out).join("table.rs"), table).unwrap();
}
