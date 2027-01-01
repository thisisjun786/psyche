// SPDX-License-Identifier: AGPL-3.0-only
//! Provider keys kept by the operating system.
//!
//! macOS uses the login keychain through Security.framework, which ties an item
//! to the program that stored it. Elsewhere `secret-tool` speaks to the Secret
//! Service, so the build needs no D-Bus library.
#[cfg(not(target_os = "macos"))]
use secret_tool as store;
use std::{
    collections::BTreeMap,
    fmt,
    sync::{Mutex, MutexGuard, PoisonError},
};

/// The service name for keys that Psyche stores itself.
const SERVICE: &str = "psyche";
/// Hosts mask a key by its exact text. Shorter ones could be ordinary words.
const SHORTEST: usize = 8;
const LONGEST: usize = 4096;

/// Keys already read by this process. One read keeps every retry on the same
/// key and asks a person at most once.
static READ: Mutex<BTreeMap<Entry, String>> = Mutex::new(BTreeMap::new());
/// Held while the keychain is asked, which can wait for a person. `READ` is
/// never held that long, so a known key can always be looked up. Take this
/// one first.
static ASKING: Mutex<()> = Mutex::new(());

fn asking() -> MutexGuard<'static, ()> {
    ASKING.lock().unwrap_or_else(PoisonError::into_inner)
}

fn read() -> MutexGuard<'static, BTreeMap<Entry, String>> {
    READ.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Fixed reasons that never repeat a name, a key or the system's own message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeychainError {
    Name,
    Key,
    Missing,
    Denied,
    Unavailable,
}

impl fmt::Display for KeychainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Name => {
                "a keychain name is ACCOUNT or SERVICE/ACCOUNT, without control characters or a leading hyphen"
            }
            Self::Key => "a keychain key is one line of 8 to 4096 visible ASCII characters",
            Self::Missing => "the system keychain has no key under this name",
            Self::Denied => {
                "the system keychain did not release the key. Unlock it, or store the key again with this program"
            }
            Self::Unavailable => {
                "no system keychain answered. Linux needs secret-tool and a running Secret Service"
            }
        })
    }
}

impl std::error::Error for KeychainError {}

/// Names one key in the system keychain. It never holds the key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Entry {
    service: String,
    account: String,
}

impl Entry {
    /// Read `ACCOUNT` or `SERVICE/ACCOUNT`.
    ///
    /// # Errors
    /// Fails if either part cannot name an entry on every system.
    pub fn parse(name: &str) -> Result<Self, KeychainError> {
        let (service, account) = name.split_once('/').unwrap_or((SERVICE, name));
        Self::new(service, account)
    }

    /// The entry Psyche uses for a `RIYA_ACCOUNT` label.
    ///
    /// # Errors
    /// Fails if the label cannot name an entry.
    pub fn for_account(account: &str) -> Result<Self, KeychainError> {
        Self::new(SERVICE, account)
    }

    fn new(service: &str, account: &str) -> Result<Self, KeychainError> {
        let valid = |part: &str| {
            !part.trim().is_empty()
                && part.len() <= 255
                // secret-tool would read it as an option.
                && !part.starts_with('-')
                && !part.contains(char::is_control)
        };
        if !valid(service) || !valid(account) {
            return Err(KeychainError::Name);
        }
        Ok(Self {
            service: service.into(),
            account: account.into(),
        })
    }

    /// `None` when the text is not a `RIYA_KEYCHAIN:` reference.
    #[must_use]
    pub fn from_reference(reference: &str) -> Option<Result<Self, KeychainError>> {
        reference
            .strip_prefix("RIYA_KEYCHAIN:")
            .or_else(|| reference.strip_prefix("riya-keychain:"))
            .map(Self::parse)
    }

    /// The form that `ICARUS_API_KEY` accepts. It is not secret.
    #[must_use]
    pub fn reference(&self) -> String {
        format!("RIYA_KEYCHAIN:{}/{}", self.service, self.account)
    }

    /// The name that [`Self::parse`] reads. It is not secret.
    #[must_use]
    pub fn name(&self) -> String {
        if self.service == SERVICE {
            self.account.clone()
        } else {
            format!("{}/{}", self.service, self.account)
        }
    }

    /// The key itself, for the host to mask and RIYA to send. Never log it,
    /// record it or pass it to another process.
    ///
    /// # Errors
    /// Fails if the keychain has no usable key or does not release it.
    pub fn key(&self) -> Result<String, KeychainError> {
        if let Some(key) = self.known() {
            return Ok(key);
        }
        let _asking = asking();
        // Another thread may have asked for it in the meantime.
        if let Some(key) = self.known() {
            return Ok(key);
        }
        let bytes = store::get(&self.service, &self.account)?;
        let key = String::from_utf8(bytes).map_err(|_| KeychainError::Key)?;
        let key = usable(&key)?;
        read().insert(self.clone(), key.into());
        Ok(key.into())
    }

    /// The key if this process has already read it. It never asks the keychain
    /// or waits for someone who does.
    pub(crate) fn known(&self) -> Option<String> {
        read().get(self).cloned()
    }

    /// Store a key, replacing an earlier one. One final newline is dropped.
    ///
    /// # Errors
    /// Fails if the key is unusable or the keychain refuses it.
    pub fn set(&self, key: &str) -> Result<(), KeychainError> {
        let key = usable(key)?;
        let _asking = asking();
        self.forget();
        store::set(&self.service, &self.account, key)
    }

    /// # Errors
    /// Fails if the keychain has no such key or does not answer.
    pub fn delete(&self) -> Result<(), KeychainError> {
        let _asking = asking();
        self.forget();
        store::delete(&self.service, &self.account)
    }

    fn forget(&self) {
        read().remove(self);
    }
}

/// Whether the login keychain lists an item that another program stored. This
/// reads no secret, so it never opens a dialog, also while the keychain is
/// locked. Always `false` where such a question could wait for a person.
#[must_use]
pub fn listed(service: &str, account: &str) -> bool {
    #[cfg(target_os = "macos")]
    return store::listed(service, account);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (service, account);
        false
    }
}

fn usable(key: &str) -> Result<&str, KeychainError> {
    let key = key.strip_suffix('\n').unwrap_or(key);
    let key = key.strip_suffix('\r').unwrap_or(key);
    let valid =
        (SHORTEST..=LONGEST).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_graphic());
    valid.then_some(key).ok_or(KeychainError::Key)
}

/// Whether a person can answer a system dialog about this command.
fn attended() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal() || std::io::stderr().is_terminal()
}

#[cfg(target_os = "macos")]
mod store {
    use super::KeychainError;
    use security_framework::{
        base::Error,
        item::{ItemClass, ItemSearchOptions},
        os::macos::keychain::{KeychainUserInteractionLock, SecKeychain},
        passwords::{delete_generic_password, get_generic_password, set_generic_password},
    };

    // `errSec...` codes from Security/SecBase.h.
    const NOT_AVAILABLE: i32 = -25291;
    const ITEM_NOT_FOUND: i32 = -25300;
    const NO_DEFAULT_KEYCHAIN: i32 = -25307;

    fn why(error: Error) -> KeychainError {
        match error.code() {
            ITEM_NOT_FOUND => KeychainError::Missing,
            NOT_AVAILABLE | NO_DEFAULT_KEYCHAIN => KeychainError::Unavailable,
            _ => KeychainError::Denied,
        }
    }

    /// A dialog nobody sees would block the process. Without a terminal the
    /// same request fails at once.
    fn quiet() -> Result<Option<KeychainUserInteractionLock>, KeychainError> {
        if super::attended() {
            return Ok(None);
        }
        SecKeychain::disable_user_interaction()
            .map(Some)
            .map_err(why)
    }

    /// Asks for neither the data nor a reference, only whether there is a match.
    pub fn listed(service: &str, account: &str) -> bool {
        // Someone who answers a dialog right now keeps it.
        let asking = super::ASKING.try_lock();
        let _quiet = asking
            .is_ok()
            .then(|| SecKeychain::disable_user_interaction().ok());
        ItemSearchOptions::new()
            .class(ItemClass::generic_password())
            .service(service)
            .account(account)
            .search()
            .is_ok()
    }

    pub fn get(service: &str, account: &str) -> Result<Vec<u8>, KeychainError> {
        let _quiet = quiet()?;
        get_generic_password(service, account).map_err(why)
    }

    pub fn set(service: &str, account: &str, key: &str) -> Result<(), KeychainError> {
        let _quiet = quiet()?;
        set_generic_password(service, account, key.as_bytes()).map_err(why)
    }

    pub fn delete(service: &str, account: &str) -> Result<(), KeychainError> {
        let _quiet = quiet()?;
        delete_generic_password(service, account).map_err(why)
    }
}

#[cfg(any(not(target_os = "macos"), test))]
mod secret_tool {
    use super::{KeychainError, LONGEST};
    use std::{
        io::{Read, Write},
        process::{Child, Command, Stdio},
        sync::mpsc,
        time::{Duration, Instant},
    };

    #[cfg(not(target_os = "macos"))]
    mod system {
        use super::{Duration, KeychainError, Tool};

        fn tool() -> Tool {
            // Unlocking a keyring can wait for a person.
            let seconds = if super::super::attended() { 60 } else { 10 };
            Tool {
                program: "secret-tool".into(),
                limit: Duration::from_secs(seconds),
            }
        }

        pub fn get(service: &str, account: &str) -> Result<Vec<u8>, KeychainError> {
            tool().get(service, account)
        }

        pub fn set(service: &str, account: &str, key: &str) -> Result<(), KeychainError> {
            tool().set(service, account, key)
        }

        pub fn delete(service: &str, account: &str) -> Result<(), KeychainError> {
            tool().delete(service, account)
        }
    }
    #[cfg(not(target_os = "macos"))]
    pub use system::{delete, get, set};

    pub struct Tool {
        pub program: std::path::PathBuf,
        pub limit: Duration,
    }

    /// Ends the client on every path, including a timeout.
    struct Running(Child);

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    impl Tool {
        pub fn get(&self, service: &str, account: &str) -> Result<Vec<u8>, KeychainError> {
            self.run(&["lookup"], (service, account), None)
        }

        pub fn set(&self, service: &str, account: &str, key: &str) -> Result<(), KeychainError> {
            let action = ["store", "--label=Psyche provider key"];
            match self.run(&action, (service, account), Some(key)) {
                Ok(_) => Ok(()),
                // Storing has no reason to miss an entry.
                Err(KeychainError::Missing) => Err(KeychainError::Unavailable),
                Err(error) => Err(error),
            }
        }

        pub fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            self.run(&["clear"], (service, account), None).map(drop)
        }

        /// The key goes through standard input. Any user can read arguments.
        fn run(
            &self,
            action: &[&str],
            (service, account): (&str, &str),
            key: Option<&str>,
        ) -> Result<Vec<u8>, KeychainError> {
            let unavailable = |_| KeychainError::Unavailable;
            let deadline = Instant::now() + self.limit;
            let stdin = if key.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            };
            let mut child = Running(
                Command::new(&self.program)
                    .args(action)
                    .args(["service", service, "account", account])
                    .stdin(stdin)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(unavailable)?,
            );
            if let (Some(key), Some(mut stdin)) = (key, child.0.stdin.take()) {
                // The longest key fits in a pipe, so this never waits.
                stdin.write_all(key.as_bytes()).map_err(unavailable)?;
            }
            let output = drain(child.0.stdout.take());
            let problem = drain(child.0.stderr.take());
            // Both streams end when the client does. A receive that times out
            // leaves only a reader of a pipe that closes with the client.
            let left = || deadline.saturating_duration_since(Instant::now());
            let output = output
                .recv_timeout(left())
                .map_err(|_| KeychainError::Unavailable)?;
            let problem = problem
                .recv_timeout(left())
                .map_err(|_| KeychainError::Unavailable)?;
            let status = loop {
                if let Some(status) = child.0.try_wait().map_err(unavailable)? {
                    break status;
                }
                if left().is_zero() {
                    return Err(KeychainError::Unavailable);
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            match status.code() {
                Some(0) => Ok(output),
                // The client reports every other failure in words.
                Some(1) if problem.is_empty() => Err(KeychainError::Missing),
                _ => Err(KeychainError::Unavailable),
            }
        }
    }

    fn drain(stream: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(stream) = stream {
                // One byte more than any key shows that the text is too long.
                let _ = stream.take(LONGEST as u64 + 3).read_to_end(&mut bytes);
            }
            let _ = send.send(bytes);
        });
        receive
    }
}

#[cfg(test)]
mod tests;
