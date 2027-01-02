// SPDX-License-Identifier: AGPL-3.0-only
//! Starts a Chromium of this computer, such as the one Playwright installs.
use psys_surface::Error;
use std::{
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    time::timeout,
};

const PATIENCE: Duration = Duration::from_secs(30);

/// How to start a browser.
#[derive(Clone, Debug, Default)]
pub struct Launch {
    /// The program. Without it, [`chromium`] looks for one.
    pub program: Option<PathBuf>,
    /// The folder that keeps sign-ins and site data. Without it they are gone
    /// once the browser closes. Everybody who launches with the same folder, also
    /// from another process, shares one browser, which keeps the settings of its start.
    pub profile: Option<PathBuf>,
    /// Show a window.
    pub window: bool,
    /// More arguments for the program. They win over the ones set here.
    pub args: Vec<OsString>,
}

/// A browser that this process started.
pub struct Running {
    pub child: Child,
    /// Removed with the browser.
    pub _scratch: Option<TempDir>,
}

/// Find a Chromium: the newest one of Playwright, then the one of the system.
#[must_use]
pub fn chromium() -> Option<PathBuf> {
    playwright().or_else(system)
}

fn playwright() -> Option<PathBuf> {
    let folder = match env::var_os("PLAYWRIGHT_BROWSERS_PATH") {
        Some(folder) => PathBuf::from(folder),
        None => PathBuf::from(env::var_os("HOME")?).join(if cfg!(target_os = "macos") {
            "Library/Caches/ms-playwright"
        } else {
            ".cache/ms-playwright"
        }),
    };
    let mut found: Vec<(u32, PathBuf)> = fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let build = name.to_str()?.strip_prefix("chromium-")?.parse().ok()?;
            Some((build, program(&entry.path())?))
        })
        .collect();
    found.sort();
    found.pop().map(|(_, program)| program)
}

fn program(install: &Path) -> Option<PathBuf> {
    [
        "chrome-linux64/chrome",
        "chrome-linux/chrome",
        "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
        "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
        "chrome-mac/Chromium.app/Contents/MacOS/Chromium",
    ]
    .iter()
    .map(|path| install.join(path))
    .find(|path| path.is_file())
}

fn system() -> Option<PathBuf> {
    let names = [
        "google-chrome-stable",
        "google-chrome",
        "chromium",
        "chromium-browser",
    ];
    let path = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&path)
        .flat_map(|folder| names.map(|name| folder.join(name)))
        .chain([
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
            "/Applications/Chromium.app/Contents/MacOS/Chromium".into(),
        ])
        .find(|path| path.is_file())
}

/// Start it and return the address of its socket.
pub async fn start(launch: &Launch) -> Result<(Running, String), Error> {
    let failed = |error: std::io::Error| Error::Refused(format!("start the browser: {error}"));
    let program = launch.program.clone().or_else(chromium).ok_or_else(|| {
        Error::Refused("no Chromium on this computer. Install one or name its program".into())
    })?;
    let scratch = match launch.profile {
        Some(_) => None,
        None => Some(tempfile::tempdir().map_err(failed)?),
    };
    let mut profile = OsString::from("--user-data-dir=");
    profile.push(match (&launch.profile, &scratch) {
        // A relative folder would depend on where the browser runs.
        (Some(folder), _) => std::path::absolute(folder).map_err(failed)?,
        (None, Some(folder)) => folder.path().into(),
        (None, None) => PathBuf::new(),
    });
    let mut command = Command::new(program);
    command
        .arg("--remote-debugging-port=0")
        .arg(profile)
        .args(["--no-first-run", "--no-default-browser-check"])
        .args((!launch.window).then_some("--headless=new"))
        .args(&launch.args)
        .arg("about:blank")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        // Others may still use one with a profile. `Link` ends it after the last of them.
        .kill_on_drop(launch.profile.is_none());
    // Ctrl+C in the terminal of one user must not end it for the others.
    #[cfg(unix)]
    if launch.profile.is_some() {
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(failed)?;
    let Some(stderr) = child.stderr.take() else {
        return Err(Error::Refused("the browser has no error output".into()));
    };
    let mut lines = BufReader::new(stderr).split(b'\n');
    let mut said = String::new();
    let address = timeout(PATIENCE, async {
        while let Ok(Some(line)) = lines.next_segment().await {
            let line = String::from_utf8_lossy(&line).into_owned();
            if let Some(address) = line.trim().strip_prefix("DevTools listening on ") {
                return Some(address.to_owned());
            }
            said = line;
        }
        None
    })
    .await;
    let address = match address {
        Ok(Some(address)) => address,
        Ok(None) => {
            let said = said.trim();
            return Err(Error::Refused(format!(
                "the browser ended at its start: {said}"
            )));
        }
        Err(_) => {
            // Nobody else can know it yet.
            child.kill().await.ok();
            return Err(Error::Late);
        }
    };
    // Keep reading, or a full pipe would stop the browser.
    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_segment().await {} });
    Ok((
        Running {
            child,
            _scratch: scratch,
        },
        address,
    ))
}
