//! `galpi upgrade`, the only command that uses the network. The install script carried in this binary does the work, so a release is downloaded and checked in one way only.

use std::{
    fs,
    process::{Command, Stdio},
};

use crate::index::Error;

const SCRIPT: &str = include_str!("../install.sh");
const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// The numbers of a version such as `v0.3.0`.
fn numbers(version: &str) -> Option<Vec<u32>> {
    version.strip_prefix('v').unwrap_or(version).split('.').map(|part| part.parse().ok()).collect()
}

fn script(action: &str) -> Command {
    let mut script = Command::new("sh");
    script.args(["-c", SCRIPT, "install.sh", action]).stdin(Stdio::null());
    script
}

/// Replaces this binary with the newest release if that one is newer. With `check` it only tells.
pub fn run(check: bool) -> Result<(), Error> {
    let exe = fs::canonicalize(std::env::current_exe()?)?;
    // A package manager keeps its own record of the version it put there.
    for (folder, command) in [("Cellar", "brew upgrade galpi"), ("scoop", "scoop update galpi")] {
        if exe.components().any(|part| part.as_os_str() == folder) {
            return Err(format!("{} belongs to a package manager: run `{command}`", exe.display()).into());
        }
    }
    let found = script("newest").env_remove("GALPI_VERSION").stderr(Stdio::inherit()).output()?;
    if !found.status.success() {
        return Err("the newest release is unknown".into());
    }
    let newest = String::from_utf8_lossy(&found.stdout);
    let newest = newest.trim();
    if numbers(newest).ok_or_else(|| format!("not a version: `{newest}`"))? <= numbers(CURRENT).expect("our own version is numbers") {
        println!("galpi {CURRENT} is the newest release");
    } else if check {
        println!("galpi {newest} is out, this is {CURRENT}. `galpi upgrade` installs it.");
    } else {
        let done = script("binary").env("GALPI_VERSION", newest).env("GALPI_BIN_DIR", exe.parent().expect("a file is in a folder")).status()?;
        if !done.success() {
            return Err(format!("{CURRENT} stays").into());
        }
        // The new version may word the instructions differently. They are not worth failing an upgrade that is done.
        if !Command::new(&exe).args(["install", "--refresh"]).stdin(Stdio::null()).status().is_ok_and(|status| status.success()) {
            println!("galpi: the instructions for agents were not updated. `galpi install` does that.");
        }
        println!("galpi: servers that are running stay at {CURRENT} until their agents are restarted");
    }
    Ok(())
}
