// SPDX-License-Identifier: AGPL-3.0-only
//! Without an argument this prints the contract of this build, the text of `contracts/outlets.json`. With the path of
//! an earlier contract file it prints what changed since, and which part of the release number rises.
mod file;

use psyche_outlets::contract::{Bump, bump, compare, live};

fn main() -> Result<(), String> {
    let Some(path) = std::env::args().nth(1) else {
        print!("{}", file::write(&live()));
        return Ok(());
    };
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    let changes = compare(&file::read(&text)?, &live());
    for change in &changes {
        println!("{:?}: {}", change.bump, change.what);
    }
    println!(
        "The {} part of the release number rises.",
        match bump(&changes) {
            Bump::None => "third",
            Bump::Minor => "second",
            Bump::Major => "first",
        }
    );
    Ok(())
}
