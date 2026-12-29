// SPDX-License-Identifier: AGPL-3.0-only
//! Exercise the private worker protocol independently of OS cleanup races.
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::time::Duration;

fn main() {
    assert!(std::env::args_os().any(|arg| arg == "--handshake"));
    std::io::stderr()
        .write_all(psyche_tools::catalog::WORKER_HELLO)
        .unwrap();
    let mut request = Vec::new();
    std::io::stdin().read_to_end(&mut request).unwrap();
    if request.windows(7).any(|part| part == b"no-mark") {
        print!("early");
        std::io::stdout().flush().unwrap();
        // Lose the marker before timeout so the supervisor must refuse
        // to signal this process. It exits independently.
        panic!(
            "{}",
            std::process::Command::new("/bin/sleep")
                .env_remove("PSYCHE_LAUNCH")
                .arg("3")
                .exec()
        );
    }
    print!("early");
    std::io::stdout().flush().unwrap();
    eprint!("\n[psyche: cleanup ");
    std::thread::sleep(Duration::from_millis(30));
    eprintln!("unconfirmed]");
    std::thread::sleep(Duration::from_secs(5));
    std::process::exit(1);
}
