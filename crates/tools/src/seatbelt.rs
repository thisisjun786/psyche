// SPDX-License-Identifier: AGPL-3.0-only
//! Only the child enters Seatbelt. The worker still needs to identify and
//! stop descendants, using the same cleanup pipe as an ordinary shell.
use psys_tools::Kept;
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

const PROFILE: &str = include_str!("shell.sb");

/// A shell that reaches only `root`. `None` if that is not a private folder.
pub(super) fn confined(root: &Path, kept: &Kept) -> Option<Command> {
    let root = root
        .to_str()
        .filter(|path| path.starts_with('/') && *path != "/")?;
    let mut sandbox = sandbox(PROFILE, kept, "/bin/sh", &[("SESSION", root.as_ref())]);
    sandbox.env("PATH", "/usr/bin:/bin");
    Some(sandbox)
}

/// An ordinary shell that reaches everything except the kept paths. A
/// sandboxed process cannot start a program that changes its user, so let the
/// two that only show processes leave the sandbox.
#[cfg(target_os = "macos")]
pub(super) fn around(kept: &Kept, program: &str) -> Command {
    const ORDINARY: &str = r#"(version 1)
(allow default)
(allow process-exec* (with no-sandbox) (literal "/bin/ps") (literal "/usr/bin/top"))"#;
    sandbox(ORDINARY, kept, program, &[])
}

// Keep both paths and shell input out of the policy language. Never retry
// without the sandbox if the launcher or the policy fails.
fn sandbox(profile: &str, kept: &Kept, program: &str, params: &[(&str, &Path)]) -> Command {
    let mut command = Command::new("/usr/bin/sandbox-exec");
    let mut define = |name: &str, path: &Path| {
        let mut param = OsString::from(format!("{name}="));
        param.push(path);
        command.arg("-D").arg(param);
    };
    for (name, path) in params {
        define(name, path);
    }
    let mut profile = profile.to_owned();
    // The last matching rule decides.
    let mut rule = |i: usize, kind: &str, path: &Path, text: &dyn Fn(&str) -> String| {
        let name = format!("{kind}{i}");
        define(&name, path);
        profile.push_str(&text(&format!("(param \"{name}\")")));
    };
    // A sandboxed shell reaches nothing outside its own folder anyway.
    if params.is_empty() {
        for (i, path) in kept.frozen().enumerate() {
            rule(i, "FROZEN", path, &|p| {
                format!("\n(deny file-write* (subpath {p}))")
            });
        }
        for (i, path) in kept.free().into_iter().enumerate() {
            rule(i, "FREE", path, &|p| {
                format!("\n(allow file-write* (subpath {p}))")
            });
        }
    }
    for (i, path) in kept.files().enumerate() {
        rule(i, "FILE", path, &|p| {
            format!("\n(deny file-write* (literal {p}))")
        });
    }
    // Moving a folder away would let another take its place.
    for (i, path) in kept.above().into_iter().enumerate() {
        rule(i, "ABOVE", path, &|p| {
            format!("\n(deny file-write-unlink (literal {p}))")
        });
    }
    for (i, path) in kept.folders().enumerate() {
        rule(i, "FOLDER", path, &|p| {
            format!(
                "\n(deny file-read* file-write* (subpath {p}))\n\
                 (allow file-read-metadata (literal {p}))"
            )
        });
    }
    // A copy is a child's workspace even when kept under the host's data folder.
    if let Some(own) = kept.free()
        && kept.folders().any(|folder| own.starts_with(folder))
    {
        let allowed = if params.is_empty() { own } else { params[0].1 };
        rule(0, "COPY", allowed, &|p| {
            format!("\n(allow file-read* file-write* (subpath {p}))")
        });
    }
    command.arg("-p").arg(profile).arg(program);
    command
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
        let mut cmd = confined(root, &Kept::default()).unwrap();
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
            assert!(confined(Path::new(invalid), &Kept::default()).is_none());
        }
    }
}
