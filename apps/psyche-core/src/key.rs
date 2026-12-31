// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche key`: provider keys in the system keychain. No command shows a key,
//! so a shell tool that runs Psyche cannot print one.
use crate::{calls::Calls, cli::Exit, config, program::Failure, subscription::Row};
use psys_model::keychain::{Entry, KeychainError};
use std::io::{self, BufRead, IsTerminal, Read, Write};

const USAGE: &str = "use psyche key set|check|delete ACCOUNT or SERVICE/ACCOUNT. Give the key on standard input, never as an argument";
/// Longer than any key, so an oversized one is refused instead of cut.
const LIMIT: u64 = 8192;

/// # Errors
/// Names a wrong argument, or why the keychain did not answer as asked.
pub fn execute(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let [_, action, name] = args else {
        return Err(Failure::new(Exit::Usage, USAGE));
    };
    if !matches!(action.as_str(), "set" | "check" | "delete") {
        return Err(Failure::new(Exit::Usage, USAGE));
    }
    let entry = Entry::parse(name).map_err(failed)?;
    match action.as_str() {
        "set" => {
            entry.set(&typed()?).map_err(failed)?;
            if name == crate::telegram::ACCOUNT {
                writeln!(out, "stored\nStart the bot with psyche telegram")?;
            } else {
                writeln!(
                    out,
                    "stored\nWith PSYCHE_GATEWAY=RIYA, set ICARUS_API_KEY={}",
                    entry.reference()
                )?;
            }
        }
        "check" => {
            entry.key().map_err(failed)?;
            writeln!(out, "ready")?;
        }
        _ => {
            entry.delete().map_err(failed)?;
            writeln!(out, "deleted")?;
        }
    }
    Ok(Exit::Success)
}

/// The stored keys that the settings name, with their state. A session has
/// read these keys already. No other entry of the keychain is looked at.
pub(crate) fn rows() -> Vec<Row> {
    let shared = config::gateway().ok().flatten();
    let mut named = shared.map(config::Gateway::into_hidden).unwrap_or_default();
    named.extend(
        Calls::from_env()
            .map(|calls| calls.hidden())
            .unwrap_or_default(),
    );
    let entries = named
        .iter()
        .filter_map(|value| Entry::from_reference(value)?.ok());
    let mut seen = Vec::new();
    for entry in entries {
        if !seen.contains(&entry) {
            seen.push(entry);
        }
    }
    let row = |entry: Entry| Row {
        provider: "key".into(),
        account: entry.name(),
        state: match entry.key() {
            Ok(_) => "ready, in the system keychain".into(),
            Err(why) => why.to_string(),
        },
    };
    seen.into_iter().map(row).collect()
}

fn failed(error: KeychainError) -> Failure {
    let exit = match error {
        KeychainError::Name | KeychainError::Key => Exit::Usage,
        _ => Exit::Failed,
    };
    Failure::new(exit, error.to_string())
}

/// Restores the terminal on every return.
struct Raw;

impl Drop for Raw {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
        let _ = writeln!(io::stderr());
    }
}

fn typed() -> Result<String, Failure> {
    let input = io::stdin().lock();
    if !input.is_terminal() {
        let mut text = String::new();
        input.take(LIMIT).read_to_string(&mut text)?;
        return Ok(text);
    }
    write!(io::stderr(), "Key (not shown): ")?;
    crossterm::terminal::enable_raw_mode()?;
    let _raw = Raw;
    line(input)?.ok_or_else(|| Failure::new(Exit::Stopped, "nothing stored"))
}

/// One line from a raw terminal, or `None` after Ctrl-C or Ctrl-D.
fn line(input: impl BufRead) -> io::Result<Option<String>> {
    let mut typed = Vec::new();
    for byte in input.take(LIMIT).bytes() {
        match byte? {
            b'\r' | b'\n' => return Ok(Some(String::from_utf8_lossy(&typed).into_owned())),
            3 | 4 => return Ok(None),
            8 | 127 => drop(typed.pop()),
            other => typed.push(other),
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::line;

    #[test]
    fn a_typed_key_ends_at_return_and_can_be_corrected_or_abandoned() {
        let read = |keys: &[u8]| line(keys).unwrap();
        assert_eq!(
            read(b"secret-kez\x7fy\rrest").as_deref(),
            Some("secret-key")
        );
        for abandoned in [&b"secret\x03\r"[..], b"secret\x04", b"secret"] {
            assert_eq!(read(abandoned), None);
        }
    }
}
