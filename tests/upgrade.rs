//! `galpi upgrade` against a release in a folder on this disk (`GALPI_BASE_URL=file://...`, read by curl). Nothing here uses the network, and `gh` is a script of ours.
#![cfg(unix)]

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// A folder with our binary in `bin`, an agent that uses `home`, a project, and a release whose archive holds `new`.
fn scratch(name: &str, version: &str, new: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("galpi-upgrade-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    for folder in ["bin", "tools", "home/.codex", "release", "project"] {
        fs::create_dir_all(dir.join(folder)).unwrap();
    }
    let dir = fs::canonicalize(dir).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_galpi"), dir.join("bin/galpi")).unwrap();
    executable(&dir.join("tools/gh"), "exit 1");
    fs::write(dir.join("release/version.txt"), format!("{version}\n")).unwrap();
    executable(&dir.join("release/galpi"), new);
    let system = if cfg!(target_os = "macos") { "apple-darwin" } else { "unknown-linux-musl" };
    let archive = format!("galpi-{}-{system}.tar.gz", std::env::consts::ARCH);
    let pack = format!("tar -czf {archive} galpi && rm galpi && {{ shasum -a 256 {archive} 2>/dev/null || sha256sum {archive}; }} > {archive}.sha256");
    assert!(Command::new("sh").args(["-c", &pack]).current_dir(dir.join("release")).status().unwrap().success());
    dir
}

fn executable(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Runs a binary of `dir` in its home. Returns whether it succeeded and all it printed.
fn galpi(dir: &Path, binary: &str, args: &[&str]) -> (bool, String) {
    let done = Command::new(dir.join(binary))
        .args(args)
        .current_dir(&dir)
        .env_clear()
        .env("HOME", dir.join("home"))
        .env("PATH", format!("{}:{}", dir.join("tools").display(), std::env::var("PATH").unwrap()))
        .env("GALPI_BASE_URL", format!("file://{}/release", dir.display()))
        .output()
        .unwrap();
    (done.status.success(), String::from_utf8_lossy(&done.stdout).into_owned() + &String::from_utf8_lossy(&done.stderr))
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

#[test]
fn the_newest_release_and_an_older_one_change_nothing() {
    for (nth, version) in [format!("v{CURRENT}"), "v0.0.9".into()].iter().enumerate() {
        let dir = scratch(&format!("same-{nth}"), version, "echo galpi new");
        // Only the version may be asked for: the archive is not there.
        for name in names_in(&dir.join("release")).iter().filter(|name| *name != "version.txt") {
            fs::remove_file(dir.join("release").join(name)).unwrap();
        }
        assert_eq!(galpi(&dir, "bin/galpi", &["upgrade"]), (true, format!("galpi {CURRENT} is the newest release\n")));
        assert_eq!(galpi(&dir, "bin/galpi", &["--version"]).1, format!("galpi {CURRENT}\n"));
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn check_only_tells() {
    let dir = scratch("check", "v99.0.0", "echo galpi 99.0.0");
    let (ok, said) = galpi(&dir, "bin/galpi", &["upgrade", "--check"]);
    assert!(ok && said.contains("v99.0.0 is out") && !said.contains("downloading"), "{said}");
    assert_eq!(galpi(&dir, "bin/galpi", &["--version"]).1, format!("galpi {CURRENT}\n"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_newer_release_replaces_the_binary_and_a_running_server_still_answers() {
    // The new binary writes down what it was asked, except for its version.
    let dir = scratch("newer", "v99.0.0", "[ \"$1\" = --version ] || echo \"$@\" >> \"$HOME/ran\"\necho galpi 99.0.0");
    // `gh` writes down what it was asked.
    executable(&dir.join("tools/gh"), &format!("[ \"$4\" != \"\" ] || {{ echo --hostname; exit; }}\necho \"$@\" >> '{}'", dir.join("asked").display()));
    fs::write(dir.join("project/a.ts"), "export function first() {}\n").unwrap();
    assert!(Command::new("git").args(["init", "-q"]).current_dir(dir.join("project")).status().unwrap().success());
    let mut server = Command::new(dir.join("bin/galpi"))
        .args(["serve", "--root"])
        .arg(dir.join("project"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut stdin, mut lines) = (server.stdin.take().unwrap(), BufReader::new(server.stdout.take().unwrap()).lines());
    let hello = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#;
    writeln!(stdin, "{hello}\n{}", r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).unwrap();
    lines.next().unwrap().unwrap();

    let (ok, said) = galpi(&dir, "bin/galpi", &["upgrade"]);
    assert!(ok && said.contains("gh verified the build attestation"), "{said}");
    assert_eq!(galpi(&dir, "bin/galpi", &["--version"]).1, "galpi 99.0.0\n");
    assert_eq!(names_in(&dir.join("bin")), ["galpi"], "nothing is left next to it");
    assert!(names_in(&dir.join("home/.codex")).is_empty(), "no agent config is touched");
    assert_eq!(fs::read_to_string(dir.join("home/ran")).unwrap(), "install --refresh\n", "the new version brings the instructions up to date");
    let asked = fs::read_to_string(dir.join("asked")).unwrap();
    assert!(asked.starts_with("attestation verify /") && asked.contains(" --repo beenchangseo/galpi --signer-workflow beenchangseo/galpi/.github/workflows/release.yml"), "{asked}");

    // On a slow machine the first index is still being built. The server says so, and a client asks again.
    let answer = loop {
        writeln!(stdin, r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"find_symbol","arguments":{{"name":"first"}}}}}}"#).unwrap();
        let answer = lines.next().unwrap().unwrap();
        if !answer.contains("error not_ready") {
            break answer;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert!(answer.contains("export function first"), "{answer}");
    server.kill().unwrap();
    server.wait().unwrap();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_release_that_fails_a_check_is_not_installed() {
    let help = "[ \"$4\" != \"\" ] || { echo --hostname; exit; }\n";
    let cases = [
        // The archive is not the one the checksum was made of.
        ("checksum", "echo galpi 99.0.0", "exit 1".to_string(), "checksum mismatch"),
        // `gh` says that our workflow did not build it.
        ("attestation", "echo galpi 99.0.0", format!("{help}echo no attestation found; exit 1"), "no attestation found"),
        // A binary for another machine.
        ("broken", "exit 126", "exit 1".to_string(), "does not run on this machine"),
    ];
    for (name, new, gh, reason) in cases {
        let dir = scratch(name, "v99.0.0", new);
        executable(&dir.join("tools/gh"), &gh);
        if name == "checksum" {
            let file = names_in(&dir.join("release")).into_iter().find(|name| name.ends_with(".sha256")).unwrap();
            fs::write(dir.join("release").join(file), format!("{}  x\n", "0".repeat(64))).unwrap();
        }
        let (ok, said) = galpi(&dir, "bin/galpi", &["upgrade"]);
        assert!(!ok && said.contains(reason), "{name}: {said}");
        assert_eq!(galpi(&dir, "bin/galpi", &["--version"]).1, format!("galpi {CURRENT}\n"), "{name}");
        assert_eq!(names_in(&dir.join("bin")), ["galpi"], "{name}");
        let _ = fs::remove_dir_all(dir);
    }

    // Not logged in to `gh`: the checksum alone decides, and that is said.
    let dir = scratch("logged-out", "v99.0.0", "echo galpi 99.0.0");
    executable(&dir.join("tools/gh"), &format!("{help}exit 4"));
    let (ok, said) = galpi(&dir, "bin/galpi", &["upgrade"]);
    assert!(ok && said.contains("gh is not logged in"), "{said}");
    let _ = fs::remove_dir_all(dir);

    // What is not a version is not used as a part of an address.
    let dir = scratch("odd", "v1/../../x", "echo galpi 99.0.0");
    let (ok, said) = galpi(&dir, "bin/galpi", &["upgrade"]);
    assert!(!ok && said.contains("not a version") && !said.contains("downloading"), "{said}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_binary_of_a_package_manager_is_left_to_it() {
    let dir = scratch("brew", "v99.0.0", "echo galpi 99.0.0");
    let keg = "Cellar/galpi/1.0/bin";
    fs::create_dir_all(dir.join(keg)).unwrap();
    fs::rename(dir.join("bin/galpi"), dir.join(keg).join("galpi")).unwrap();
    std::os::unix::fs::symlink(dir.join(keg).join("galpi"), dir.join("bin/galpi")).unwrap();
    let (ok, said) = galpi(&dir, "bin/galpi", &["upgrade"]);
    assert!(!ok && said.contains("brew upgrade galpi"), "{said}");
    let _ = fs::remove_dir_all(dir);
}
