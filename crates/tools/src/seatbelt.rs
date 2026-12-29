// SPDX-License-Identifier: AGPL-3.0-only
//! Only the child enters Seatbelt. The worker still needs to identify and
//! stop descendants, using the same cleanup pipe as an ordinary shell.
use std::path::Path;
use std::process::Command;

const PROFILE: &str = include_str!("shell.sb");

pub(super) fn shell(root: &Path) -> Result<Command, String> {
    let root = root
        .to_str()
        .filter(|path| path.starts_with('/') && *path != "/")
        .ok_or("shell confinement requires a private session directory")?;
    // Keep both paths and shell input out of the policy language. Never
    // retry without the sandbox if the launcher or the policy fails.
    let mut sandbox = Command::new("/usr/bin/sandbox-exec");
    sandbox.env("PATH", "/usr/bin:/bin").args([
        "-D",
        &format!("SESSION={root}"),
        "-p",
        PROFILE,
        "/bin/sh",
    ]);
    Ok(sandbox)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn even_an_executable_with_socket_support_cannot_connect() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        let args = ["-n", "-v", "-z", "-w", "1", "127.0.0.1", &port];
        let nc = "/usr/bin/nc";
        assert!(Command::new(nc).args(args).status().unwrap().success());

        // Grant just the test probe's executable, keeping the network policy intact.
        let profile = format!(
            r#"{PROFILE}
            (allow file-read* file-map-executable process-exec* (literal "{nc}"))"#
        );
        let output = Command::new("/usr/bin/sandbox-exec")
            .env("LC_ALL", "C")
            .args(["-D", "SESSION=/nonexistent", "-p", &profile, nc])
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("nc:") && error.contains("Operation not permitted"),
            "{output:?}"
        );
    }

    #[test]
    fn paths_and_commands_cannot_change_the_profile() {
        let root = Path::new("/private/tmp/a \"quote\" (allow network*)");
        let mut cmd = shell(root).unwrap();
        cmd.args(["-c", "echo 'hello world'"]);
        assert_eq!(cmd.get_program(), "/usr/bin/sandbox-exec");
        assert!(cmd.get_args().eq([
            "-D",
            "SESSION=/private/tmp/a \"quote\" (allow network*)",
            "-p",
            PROFILE,
            "/bin/sh",
            "-c",
            "echo 'hello world'",
        ]));
        assert!(PROFILE.contains("(deny default)"));
        assert!(PROFILE.contains(r#"(subpath (param "SESSION"))"#));
        assert!(!PROFILE.contains("(allow network"));
        for invalid in ["/", ".", "relative"] {
            assert!(shell(Path::new(invalid)).is_err());
        }
    }
}
