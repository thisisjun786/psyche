// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Replaces one installation and takes the change back unless the new one works.
//!
//! An installation is an unpacked archive (see [`bundle`]) or one executable.
//! The caller holds a lock that serializes both entry points, and only trusted
//! programs can write to the installation folder. `.NAME.update` beside the
//! installation exists only while an update is unfinished:
//!
//! - `pending` holds the old and new checksums before anything else is staged.
//! - `old` and `new` are the earlier executable and the private candidate copy.
//!   A folder is exchanged with `new`, which then holds the earlier one.
//! - `done` replaces `pending` once the installed executable passes its check.
//!
//! Each step is synced before the next one relies on it. State that does not
//! match the recorded checksums is an error and stays in place for a person.
use crate::bundle;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fmt::Display,
    fs::{self, File, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

const PROBE_LIMIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(10);

/// Install `candidate` if it has this SHA-256 and answers `--version`, both
/// before and after it takes the installed name. A failed update restores the
/// earlier executable. If that also fails, the state stays for `recover`.
pub(crate) fn install(installed: &Path, candidate: &Path, sha256: &str) -> Result<(), String> {
    let sha256 = sha256.to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("the expected SHA-256 must be 64 hexadecimal digits".into());
    }
    let update = Update::at(installed)?;
    update.resolve()?;
    let Err(cause) = update.attempt(candidate, &sha256) else {
        return Ok(());
    };
    Err(match update.resolve() {
        Ok(false) => format!("update failed, the earlier executable is in place: {cause}"),
        Ok(true) => format!("the new executable is in place, but finishing failed: {cause}"),
        Err(error) => format!("update failed: {cause}; recovery also failed: {error}"),
    })
}

/// Resolve an interrupted install. Keep the new executable only if its check in
/// place was recorded as passed. Otherwise restore the earlier one. Success means
/// that a regular file is installed and nothing is left unfinished.
pub(crate) fn recover(installed: &Path) -> Result<(), String> {
    Update::at(installed)?.resolve().map(drop)
}

struct Update {
    folder: PathBuf,
    installed: PathBuf,
    stage: PathBuf,
}

impl Update {
    fn at(installed: &Path) -> Result<Self, String> {
        let name = installed
            .file_name()
            .ok_or("the installed path must name a file")?;
        let folder = match installed.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let folder = folder.canonicalize().map_err(at(folder))?;
        let mut stage = OsString::from(".");
        stage.push(name);
        stage.push(".update");
        Ok(Self {
            installed: folder.join(name),
            stage: folder.join(stage),
            folder,
        })
    }

    fn attempt(&self, candidate: &Path, sha256: &str) -> Result<(), String> {
        let earlier = digest(&self.installed)?;
        let folder = self.installed.is_dir();
        if candidate.is_dir() != folder {
            return Err(at(candidate)(if folder {
                "expected the folder of an unpacked archive"
            } else {
                "expected an executable, because no archive is installed here"
            }));
        }
        let mode = self.installed.metadata().map_err(at(&self.installed))?;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&self.stage)
            .map_err(at(&self.stage))?;
        reached();
        sync(&self.folder)?;

        let draft = self.stage.join("draft");
        let record = serde_json::to_vec(&[earlier.as_str(), sha256]).map_err(at(&draft))?;
        let mut file = File::create_new(&draft).map_err(at(&draft))?;
        file.write_all(&record).map_err(at(&draft))?;
        file.sync_all().map_err(at(&draft))?;
        reached();
        rename(&draft, &self.stage.join("pending"))?;
        sync(&self.stage)?;

        let old = self.stage.join("old");
        if !folder {
            fs::hard_link(&self.installed, &old).map_err(at(&old))?;
            reached();
        }
        let new = self.stage.join("new");
        copy(candidate, &new, sha256, mode.permissions().mode() & 0o777)?;
        sync(&self.stage)?;

        // The next start may run the new executable to recover from an
        // interruption, so it must have answered once before it is installed.
        probe(&new, PROBE_LIMIT)?;
        if folder {
            bundle::exchange(&new, &self.installed)?;
        } else {
            rename(&new, &self.installed)?;
        }
        sync(&self.folder)?;
        sync(&self.stage)?;
        probe(&self.installed, PROBE_LIMIT)?;

        rename(&self.stage.join("pending"), &self.stage.join("done"))?;
        sync(&self.stage)?;
        self.clear()
    }

    /// Returns whether a finished update was kept.
    fn resolve(&self) -> Result<bool, String> {
        let kind = self
            .installed
            .symlink_metadata()
            .map_err(at(&self.installed))?;
        if !kind.is_file() && !kind.is_dir() {
            return Err(at(&self.installed)("not a regular file"));
        }
        match self.stage.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Ok(found) if found.is_dir() => {}
            Ok(_) => return Err(at(&self.stage)("not an update folder")),
            Err(error) => return Err(at(&self.stage)(error)),
        }
        let current = digest(&self.installed)?;
        let mut found = Vec::new();
        for entry in self.stage.read_dir().map_err(at(&self.stage))? {
            let name = entry.map_err(at(&self.stage))?.file_name();
            match name.to_str() {
                Some(known @ ("draft" | "pending" | "old" | "new" | "done")) => {
                    found.push(known.to_owned());
                }
                _ => return Err(at(&self.stage)("contains an unrelated file")),
            }
        }
        let has = |name: &str| found.iter().any(|known| known == name);
        let finished = has("done");
        match (has("pending"), finished) {
            // Nothing else is staged until the record is durable.
            (false, false) if !has("old") && !has("new") => {}
            (true, false) => {
                let [earlier, new] = self.record("pending")?;
                if current == new && current != earlier {
                    let old = self.stage.join(if kind.is_dir() { "new" } else { "old" });
                    if digest(&old)? != earlier {
                        return Err(at(&old)("does not match the recorded checksum"));
                    }
                    if kind.is_dir() {
                        bundle::exchange(&old, &self.installed)?;
                    } else {
                        rename(&old, &self.installed)?;
                    }
                } else if current != earlier {
                    return Err(at(&self.installed)("matches neither recorded checksum"));
                }
                sync(&self.folder)?;
            }
            (false, true) => {
                if self.record("done")?[1] != current {
                    return Err(at(&self.installed)("does not match the finished update"));
                }
            }
            _ => return Err(at(&self.stage)("the update record is missing or ambiguous")),
        }
        self.clear()?;
        Ok(finished)
    }

    fn record(&self, name: &str) -> Result<[String; 2], String> {
        let path = self.stage.join(name);
        serde_json::from_slice(&fs::read(&path).map_err(at(&path))?).map_err(at(&path))
    }

    /// The record goes last, so an interrupted cleanup is still understood.
    fn clear(&self) -> Result<(), String> {
        for group in [&["draft", "new", "old"][..], &["pending", "done"]] {
            for name in group {
                let path = self.stage.join(name);
                let removed = if path.symlink_metadata().is_ok_and(|found| found.is_dir()) {
                    fs::remove_dir_all(&path)
                } else {
                    fs::remove_file(&path)
                };
                match removed {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => {
                        return Err(at(&path)(error));
                    }
                    _ => reached(),
                }
            }
            sync(&self.stage)?;
        }
        fs::remove_dir(&self.stage).map_err(at(&self.stage))?;
        reached();
        sync(&self.folder)
    }
}

/// Marks a point where tests can end the process.
pub(crate) fn reached() {
    #[cfg(test)]
    tests::crash_point();
}

pub(crate) fn at<E: Display>(path: &Path) -> impl Fn(E) -> String {
    move |error| format!("{}: {error}", path.display())
}

pub(crate) fn sync(folder: &Path) -> Result<(), String> {
    File::open(folder)
        .and_then(|folder| folder.sync_all())
        .map_err(at(folder))?;
    reached();
    Ok(())
}

pub(crate) fn rename(from: &Path, to: &Path) -> Result<(), String> {
    fs::rename(from, to).map_err(at(to))?;
    reached();
    Ok(())
}

pub(crate) fn hash(mut from: impl Read, mut to: impl Write) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return Ok(base16ct::lower::encode_string(&hasher.finalize())),
            Ok(count) => {
                hasher.update(&buffer[..count]);
                to.write_all(&buffer[..count])?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// The checksum of an archive folder, or of a regular file whose contents are
/// durable. Links are refused because replacing one would leave its target behind.
pub(crate) fn digest(path: &Path) -> Result<String, String> {
    let found = path.symlink_metadata().map_err(at(path))?;
    if found.is_dir() {
        return bundle::digest(path);
    }
    if !found.is_file() {
        return Err(at(path)("not a regular file"));
    }
    let file = File::open(path).map_err(at(path))?;
    file.sync_all().map_err(at(path))?;
    hash(file, io::sink()).map_err(at(path))
}

/// Copy an archive folder, or an executable with the given mode.
pub(crate) fn copy(candidate: &Path, to: &Path, sha256: &str, mode: u32) -> Result<(), String> {
    let found = candidate.metadata().map_err(at(candidate))?;
    if found.is_dir() {
        return bundle::copy(candidate, to, sha256);
    }
    if !found.is_file() || found.permissions().mode() & 0o111 == 0 {
        return Err(at(candidate)("not an executable file"));
    }
    verified_copy(candidate, to, sha256, mode)
}

/// The checksum covers the bytes written here, so later changes to the
/// candidate cannot reach the installation.
pub(crate) fn verified_copy(
    candidate: &Path,
    to: &Path,
    sha256: &str,
    mode: u32,
) -> Result<(), String> {
    let from = File::open(candidate).map_err(at(candidate))?;
    let file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)
        .map_err(at(to))?;
    reached();
    if hash(from, &file).map_err(at(candidate))? != sha256 {
        return Err(at(candidate)("does not match the expected SHA-256"));
    }
    file.set_permissions(Permissions::from_mode(mode))
        .and_then(|()| file.sync_all())
        .map_err(at(to))?;
    reached();
    Ok(())
}

/// Run `--version` without settings, input or a project folder and require the
/// exact answer. The pipe bounds the output, and the answer is read without
/// waiting for descendants that may still hold it open.
fn probe(unit: &Path, limit: Duration) -> Result<(), String> {
    let program = &bundle::program(unit);
    let started = Instant::now();
    let mut child = loop {
        let spawned = Command::new(program)
            .arg("--version")
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        match spawned {
            // Another thread's new process can briefly hold the copy open.
            Err(error)
                if error.kind() == io::ErrorKind::ExecutableFileBusy
                    && started.elapsed() < limit =>
            {
                sleep(POLL);
            }
            spawned => break spawned.map_err(at(program))?,
        }
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < limit => sleep(POLL),
            outcome => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(at(program)(match outcome {
                    Err(error) => format!("health check failed: {error}"),
                    _ => "health check timed out".into(),
                }));
            }
        }
    };
    let mut output = child.stdout.take().ok_or("health check has no output")?;
    rustix::fs::fcntl_setfl(&output, rustix::fs::OFlags::NONBLOCK).map_err(at(program))?;
    let mut answer = [0; 256];
    let count = output.read(&mut answer).unwrap_or(0);
    let healthy = std::str::from_utf8(&answer[..count])
        .ok()
        .and_then(|text| text.strip_prefix("psyche ")?.strip_suffix('\n'))
        .is_some_and(|version| !version.is_empty() && !version.contains(char::is_whitespace));
    if !status.success() || !healthy {
        return Err(at(program)(format!("health check failed ({status})")));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::{
        cell::Cell,
        fs,
        os::unix::fs::{PermissionsExt, symlink},
        panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
        thread,
        time::{Duration, Instant},
    };

    thread_local!(static CRASH: Cell<Option<usize>> = const { Cell::new(None) });

    /// Unwinds like a sudden death. The module has no cleanup on drop to hide it.
    pub(super) fn crash_point() {
        match CRASH.get() {
            Some(0) => {
                CRASH.set(None);
                resume_unwind(Box::new("crash"));
            }
            left => CRASH.set(left.map(|n| n - 1)),
        }
    }

    /// Returns `None` if the action died at its nth step.
    pub(crate) fn crash_at<T>(step: usize, action: impl FnOnce() -> T) -> Option<T> {
        CRASH.set(Some(step));
        let result = catch_unwind(AssertUnwindSafe(action));
        CRASH.set(None);
        result.ok()
    }

    const OLD: &str = "#!/bin/sh\necho 'psyche 1.0.0'\n";
    const NEW: &str = "#!/bin/sh\necho 'psyche 2.0.0'\n";
    /// Passes in the staging folder and fails once it is installed.
    const FAILS_IN_PLACE: &str =
        "#!/bin/sh\ncase \"$0\" in */new) echo 'psyche 2.0.0' ;; *) exit 1 ;; esac\n";

    struct Fixture {
        root: tempfile::TempDir,
        installed: PathBuf,
        candidate: PathBuf,
        stage: PathBuf,
    }

    fn program(path: &Path, text: &str) {
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn sum(text: &str) -> String {
        hash(text.as_bytes(), std::io::sink()).unwrap()
    }

    /// Pack a folder the way the release script does.
    pub(crate) fn seal(folder: &Path) -> String {
        fn walk(folder: &Path, inside: &Path, files: &mut serde_json::Map<String, Value>) {
            for entry in fs::read_dir(folder.join(inside)).unwrap() {
                let entry = entry.unwrap();
                let name = inside.join(entry.file_name());
                let kind = entry.file_type().unwrap();
                if kind.is_dir() {
                    walk(folder, &name, files);
                    continue;
                }
                let value = if kind.is_symlink() {
                    json!({"link": fs::read_link(entry.path()).unwrap()})
                } else {
                    json!({
                        "sha256": hash(File::open(entry.path()).unwrap(), io::sink()).unwrap(),
                        "executable": entry.metadata().unwrap().permissions().mode() & 0o111 != 0,
                    })
                };
                files.insert(name.to_str().unwrap().into(), value);
            }
        }
        let _ = fs::remove_file(folder.join(bundle::LIST));
        let mut files = serde_json::Map::new();
        walk(folder, Path::new(""), &mut files);
        let list = json!({"format": 1, "files": files}).to_string();
        fs::write(folder.join(bundle::LIST), &list).unwrap();
        sum(&list)
    }

    /// An archive with a program, its helper, a library with a second name and
    /// a file that a product added.
    fn archive(folder: &Path, text: &str, mark: &str) -> String {
        fs::create_dir_all(folder.join("postgres/lib")).unwrap();
        fs::create_dir_all(folder.join("product")).unwrap();
        program(&folder.join("psyche"), text);
        program(&folder.join("psyche-worker"), mark);
        fs::write(folder.join("postgres/lib/library.5"), mark).unwrap();
        symlink("library.5", folder.join("postgres/lib/library")).unwrap();
        fs::write(folder.join("product/settings"), mark).unwrap();
        seal(folder)
    }

    struct Archives {
        root: tempfile::TempDir,
        earlier: String,
        later: String,
    }

    impl Archives {
        fn new(candidate: &str) -> Self {
            let root = tempfile::tempdir().unwrap();
            fs::create_dir(root.path().join("place")).unwrap();
            Self {
                earlier: archive(&root.path().join("place/home"), OLD, "old"),
                later: archive(&root.path().join("download"), candidate, "new"),
                root,
            }
        }

        fn installed(&self) -> PathBuf {
            self.root.path().join("place/home")
        }

        fn candidate(&self) -> PathBuf {
            self.root.path().join("download")
        }

        fn install(&self) -> Result<(), String> {
            install(&self.installed(), &self.candidate(), &self.later)
        }

        /// All of one archive is in place, and nothing else beside it.
        fn settled(&self, expected: &str) {
            assert_eq!(digest(&self.installed()).unwrap(), expected);
            assert_eq!(
                fs::read_dir(self.root.path().join("place"))
                    .unwrap()
                    .count(),
                1
            );
        }
    }

    #[test]
    fn an_archive_is_replaced_as_a_whole() {
        let f = Archives::new(NEW);
        fs::write(f.candidate().join(".DS_Store"), "noise").unwrap();
        fs::write(f.candidate().join("unlisted"), "noise").unwrap();
        for _ in 0..2 {
            f.install().unwrap();
            f.settled(&f.later);
        }
        for file in ["psyche-worker", "postgres/lib/library", "product/settings"] {
            assert_eq!(fs::read_to_string(f.installed().join(file)).unwrap(), "new");
        }
        assert!(!f.installed().join("unlisted").exists());
        let unit = bundle::unit(&f.installed().join("psyche"));
        assert_eq!(unit, f.installed().canonicalize().unwrap());
        let link = f.root.path().join("link");
        symlink(f.installed().join("psyche"), &link).unwrap();
        assert_eq!(bundle::unit(&link), unit);
        assert_eq!(bundle::program(&unit), unit.join("psyche"));

        let f = Archives::new(FAILS_IN_PLACE);
        // It passes only below a folder named `new`.
        program(
            &f.candidate().join("psyche"),
            "#!/bin/sh\ncase \"$0\" in */new/*) echo 'psyche 2.0.0' ;; *) exit 1 ;; esac\n",
        );
        let later = seal(&f.candidate());
        let error = install(&f.installed(), &f.candidate(), &later).unwrap_err();
        assert!(error.contains("earlier executable is in place"), "{error}");
        f.settled(&f.earlier);
    }

    /// Runs `check` for step 0, 1, ... in several threads until it reports that
    /// nothing was left to interrupt. Returns the number of interrupted steps.
    pub(crate) fn every_step(check: impl Fn(usize) -> bool + Sync) -> usize {
        let next = AtomicUsize::new(0);
        let end = AtomicUsize::new(usize::MAX);
        thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    loop {
                        let step = next.fetch_add(1, Ordering::Relaxed);
                        if step >= end.load(Ordering::Relaxed) {
                            return;
                        }
                        if !check(step) {
                            end.fetch_min(step, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        end.into_inner()
    }

    #[test]
    fn an_archive_interrupted_at_any_step_is_never_a_mixture() {
        let (taken_back, finished) = (AtomicUsize::new(0), AtomicUsize::new(0));
        every_step(|step| {
            let f = Archives::new(NEW);
            if let Some(result) = crash_at(step, || f.install()) {
                result.unwrap();
                return false;
            }
            // Even before recovery, one whole archive is in place.
            let found = digest(&f.installed()).unwrap();
            let pending = f.root.path().join("place/.home.update/pending").exists();
            let expected = if found == f.later && !pending {
                finished.fetch_add(1, Ordering::Relaxed);
                &f.later
            } else {
                taken_back.fetch_add(1, Ordering::Relaxed);
                &f.earlier
            };
            for step in 0.. {
                if let Some(result) = crash_at(step, || recover(&f.installed())) {
                    result.unwrap();
                    break;
                }
                digest(&f.installed()).unwrap();
            }
            f.settled(expected);
            f.install().unwrap();
            f.settled(&f.later);
            true
        });
        let (taken_back, finished) = (taken_back.into_inner(), finished.into_inner());
        assert!(taken_back > 10 && finished > 1, "{taken_back} {finished}");
    }

    #[test]
    fn a_damaged_or_foreign_archive_changes_nothing() {
        type Damage = fn(&Path);
        let cases: [Damage; 8] = [
            |f| fs::write(f.join("psyche-worker"), "changed").unwrap(),
            |f| fs::remove_file(f.join("product/settings")).unwrap(),
            |f| fs::write(f.join(bundle::LIST), "{}").unwrap(),
            |f| fs::remove_file(f.join(bundle::LIST)).unwrap(),
            |f| {
                let list = f.join(bundle::LIST);
                let text = fs::read_to_string(&list).unwrap();
                fs::write(&list, text.replace("\"format\":1", "\"format\":2")).unwrap();
            },
            |f| {
                let list = f.join(bundle::LIST);
                let text = fs::read_to_string(&list).unwrap();
                fs::write(&list, text.replace("product/settings", "../../escaped")).unwrap();
            },
            |f| {
                fs::set_permissions(f.join("psyche"), fs::Permissions::from_mode(0o644)).unwrap();
                seal(f);
            },
            |f| {
                fs::remove_file(f.join("postgres/lib/library")).unwrap();
                symlink("/etc/hosts", f.join("postgres/lib/library")).unwrap();
                seal(f);
            },
        ];
        for (case, damage) in cases.into_iter().enumerate() {
            let f = Archives::new(NEW);
            damage(&f.candidate());
            // Even a checksum of the damaged list does not help.
            let list = fs::read_to_string(f.candidate().join(bundle::LIST));
            let later = list.map_or(f.later.clone(), |text| sum(&text));
            let result = install(&f.installed(), &f.candidate(), &later);
            assert!(result.is_err(), "case {case}");
            f.settled(&f.earlier);
        }

        // What a person put into the installed folder would vanish with it.
        let f = Archives::new(NEW);
        fs::write(f.installed().join("notes"), "mine").unwrap();
        let error = f.install().unwrap_err();
        assert!(error.contains("not part of the archive"), "{error}");
        assert_eq!(
            fs::read_to_string(f.installed().join("notes")).unwrap(),
            "mine"
        );

        // Neither kind of installation can become the other.
        let f = Archives::new(NEW);
        let alone = f.candidate().join("psyche");
        install(&f.installed(), &alone, &sum(NEW)).unwrap_err();
        f.settled(&f.earlier);
        let single = Fixture::new(NEW);
        install(&single.installed, &f.candidate(), &f.later).unwrap_err();
        single.settled(OLD);
    }

    impl Fixture {
        fn new(candidate: &str) -> Self {
            let root = tempfile::tempdir().unwrap();
            fs::create_dir(root.path().join("bin")).unwrap();
            let fixture = Self {
                installed: root.path().join("bin/psyche"),
                candidate: root.path().join("candidate"),
                stage: root.path().join("bin/.psyche.update"),
                root,
            };
            program(&fixture.installed, OLD);
            program(&fixture.candidate, candidate);
            fs::write(fixture.root.path().join("bin/neighbour"), "keep").unwrap();
            fixture
        }

        fn install(&self) -> Result<(), String> {
            let text = fs::read_to_string(&self.candidate).unwrap();
            install(&self.installed, &self.candidate, &sum(&text))
        }

        fn text(&self) -> String {
            fs::read_to_string(&self.installed).unwrap()
        }

        /// The expected program is in place with nothing else added or removed.
        fn settled(&self, expected: &str) {
            assert_eq!(self.text(), expected);
            let mut names: Vec<_> = fs::read_dir(self.root.path().join("bin"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            names.sort();
            assert_eq!(names, ["neighbour", "psyche"]);
        }

        /// Dies right after the new executable takes the installed name.
        fn die_after_publishing(&self) {
            for step in 0.. {
                assert!(crash_at(step, || self.install()).is_none());
                if self.text() != OLD {
                    assert!(self.stage.join("pending").exists());
                    return;
                }
                recover(&self.installed).unwrap();
            }
        }
    }

    #[test]
    fn a_verified_candidate_replaces_the_executable_and_can_be_repeated() {
        let f = Fixture::new(NEW);
        fs::set_permissions(&f.installed, fs::Permissions::from_mode(0o750)).unwrap();
        for _ in 0..2 {
            f.install().unwrap();
            f.settled(NEW);
            let mode = f.installed.metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o7777, 0o750);
        }
        assert_eq!(fs::read_to_string(&f.candidate).unwrap(), NEW);
        recover(&f.installed).unwrap();
        f.settled(NEW);
    }

    #[test]
    fn a_failed_check_in_place_restores_the_earlier_executable() {
        let f = Fixture::new(FAILS_IN_PLACE);
        let error = f.install().unwrap_err();
        assert!(error.contains("earlier executable is in place"), "{error}");
        f.settled(OLD);
    }

    #[test]
    fn a_bad_candidate_never_replaces_the_executable() {
        for text in [
            "",
            "not a program",
            "#!/bin/sh\nexit 0\n",
            "#!/bin/sh\necho 'psyche 2.0.0'\nexit 1\n",
            "#!/bin/sh\necho 'another 2.0.0'\n",
            "#!/bin/sh\necho 'psyche 2.0.0'\necho more\n",
        ] {
            let f = Fixture::new(text);
            f.install().unwrap_err();
            f.settled(OLD);
        }

        let f = Fixture::new(NEW);
        for wrong in ["", "abc", &sum(OLD), &format!("{}\n", sum(NEW))] {
            install(&f.installed, &f.candidate, wrong).unwrap_err();
            f.settled(OLD);
        }
        fs::set_permissions(&f.candidate, fs::Permissions::from_mode(0o644)).unwrap();
        f.install().unwrap_err();
        f.settled(OLD);
        install(&f.installed, f.root.path(), &sum(NEW)).unwrap_err();
        f.settled(OLD);
    }

    #[test]
    fn a_missing_or_linked_installation_is_an_error() {
        let f = Fixture::new(NEW);
        fs::remove_file(&f.installed).unwrap();
        recover(&f.installed).unwrap_err();
        f.install().unwrap_err();
        assert!(!f.installed.exists() && !f.stage.exists());

        symlink(&f.candidate, &f.installed).unwrap();
        recover(&f.installed).unwrap_err();
        f.install().unwrap_err();
        assert!(f.installed.is_symlink());
    }

    #[test]
    fn every_interruption_is_taken_back_or_finished_by_running_again() {
        let (mut taken_back, mut finished) = (0, 0);
        for step in 0.. {
            let f = Fixture::new(NEW);
            if let Some(result) = crash_at(step, || f.install()) {
                result.unwrap();
                break;
            }
            // Only a recorded, passed health check may keep the new executable.
            let expected = if f.text() == NEW && !f.stage.join("pending").exists() {
                finished += 1;
                NEW
            } else {
                taken_back += 1;
                OLD
            };
            // Recovery itself may die at each of its steps before one succeeds.
            for step in 0.. {
                if let Some(result) = crash_at(step, || recover(&f.installed)) {
                    result.unwrap();
                    break;
                }
            }
            f.settled(expected);
            f.install().unwrap();
            f.settled(NEW);
        }
        assert!(taken_back > 5 && finished > 1, "{taken_back} {finished}");
    }

    #[test]
    fn an_interrupted_rollback_still_restores_the_earlier_executable() {
        for step in 0.. {
            let f = Fixture::new(FAILS_IN_PLACE);
            let done = crash_at(step, || f.install());
            recover(&f.installed).unwrap();
            f.settled(OLD);
            if let Some(result) = done {
                result.unwrap_err();
                break;
            }
        }
    }

    #[test]
    fn a_new_install_first_resolves_an_interrupted_one() {
        let f = Fixture::new(NEW);
        f.die_after_publishing();
        program(&f.candidate, FAILS_IN_PLACE);
        f.install().unwrap_err();
        f.settled(OLD);
    }

    #[test]
    fn damaged_or_missing_recovery_state_is_reported_and_left_alone() {
        type Damage = fn(&Fixture);
        let cases: [Damage; 7] = [
            |f| fs::write(f.stage.join("old"), "damaged").unwrap(),
            |f| fs::remove_file(f.stage.join("old")).unwrap(),
            |f| fs::write(f.stage.join("pending"), "damaged").unwrap(),
            |f| fs::remove_file(f.stage.join("pending")).unwrap(),
            |f| fs::write(f.stage.join("unrelated"), "keep").unwrap(),
            |f| {
                fs::copy(f.stage.join("pending"), f.stage.join("done"))
                    .map(drop)
                    .unwrap()
            },
            |f| program(&f.installed, "#!/bin/sh\necho 'psyche 3.0.0'\n"),
        ];
        for damage in cases {
            let f = Fixture::new(NEW);
            f.die_after_publishing();
            damage(&f);
            let read = || {
                let mut files: Vec<_> = fs::read_dir(&f.stage)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .chain([f.installed.clone()])
                    .map(|path| (path.clone(), fs::read(path).unwrap()))
                    .collect();
                files.sort();
                files
            };
            let before = read();
            recover(&f.installed).unwrap_err();
            f.install().unwrap_err();
            assert_eq!(read(), before);
        }
    }

    #[test]
    fn the_health_check_is_bounded_and_isolated() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("program");
        let check = |text: &str, limit| {
            program(&path, text);
            let started = Instant::now();
            let result = probe(&path, limit);
            assert!(started.elapsed() < Duration::from_secs(20));
            result
        };
        let short = Duration::from_millis(300);
        let long = Duration::from_secs(10);
        check("#!/bin/sh\nexec sleep 60\n", short).unwrap_err();
        check("#!/bin/sh\nwhile :; do echo flood; done\n", short).unwrap_err();
        // A descendant that keeps the output open cannot delay the answer.
        check("#!/bin/sh\nsleep 30 &\necho 'psyche 2.0.0'\n", long).unwrap();
        check(
            "#!/bin/sh\n[ -z \"$HOME$CARGO_MANIFEST_DIR\" ] || exit 1\nread line && exit 1\n\
             echo noise >&2\necho 'psyche 2.0.0'\n",
            long,
        )
        .unwrap();
    }
}
