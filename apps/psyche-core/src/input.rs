// SPDX-License-Identifier: AGPL-3.0-only
//! Assemble the first message, fixed instructions and opening notes separately.

use crate::cli::{Input, Options};
use crate::guides::Snapshot;
use psys_kit::forget::{Files, Part};
use psys_outlets::media::{self, Attachment};
use psys_types::Instructions;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

const MAX_BYTES: usize = 1024 * 1024;
const TOO_LARGE: &str = "first message exceeds 1 MiB";

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}

fn file_error(path: &Path, cause: io::Error) -> io::Error {
    let path = crate::guides::quoted_path(path);
    io::Error::new(cause.kind(), format!("--file {path}: {cause}"))
}

fn open_input(cwd: &Path, path: &Path) -> io::Result<File> {
    let path = cwd.join(path);
    // Check before opening so a named pipe cannot stall an ordinary file read.
    if !fs::metadata(&path)?.is_file() {
        return Err(invalid("expected a regular file"));
    }
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("expected a regular file"));
    }
    Ok(file)
}

fn append(message: &mut String, source: impl Read) -> io::Result<()> {
    let remaining = MAX_BYTES - message.len();
    let mut limited = source.take(remaining as u64 + 1);
    let result = limited.read_to_string(message);
    // The last excess byte may be only the start of a UTF-8 character.
    if limited.limit() == 0 {
        return Err(invalid(TOO_LARGE));
    }
    result.map(|_| ())
}

/// The words of a first message, and the files that they came with.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct First {
    pub text: String,
    pub files: Vec<Attachment>,
}

/// Enough to tell a document from a text.
const HEAD: u64 = 64;

/// A file that no text can hold becomes an attachment, and the message keeps a
/// line in its place. Any other file is included as the text it is.
fn include(first: &mut First, path: &Path, mut file: File) -> io::Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut bytes = Vec::new();
    file.by_ref().take(HEAD).read_to_end(&mut bytes)?;
    if media::attach(&name, bytes.as_slice()).is_none() {
        let result = append(&mut first.text, bytes.as_slice().chain(file));
        return result.map_err(|cause| match media::promised(&name) {
            Some(kind) if cause.kind() == io::ErrorKind::InvalidData => io::Error::new(
                cause.kind(),
                format!("not a known kind of {} file", kind.label()),
            ),
            _ => cause,
        });
    }
    let attached: u64 = first.files.iter().map(|f| f.bytes.len() as u64).sum();
    let room = media::LIMIT - attached;
    // The head alone can already be more than there is room for.
    file.take((room + 1).saturating_sub(bytes.len() as u64))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > room {
        return Err(invalid("attached files exceed 45 MiB"));
    }
    let attachment =
        media::attach(&name, bytes).ok_or_else(|| invalid("the file changed while it was read"))?;
    let line = format!("[attached: {}]", attachment.name);
    first.files.push(attachment);
    append(&mut first.text, line.as_bytes())
}

/// `None` means chat started without any input arguments. Preserve the exact
/// contents of each part, counting the inserted newlines against the limit.
pub fn first_message(
    parts: &[Input],
    cwd: &Path,
    mut stdin: impl Read,
) -> io::Result<Option<First>> {
    if parts.is_empty() {
        return Ok(None);
    }
    let mut first = First::default();
    for (index, part) in parts.iter().enumerate() {
        if index != 0 {
            if first.text.len() == MAX_BYTES {
                let cause = invalid(TOO_LARGE);
                return Err(match part {
                    Input::File(path) => file_error(path, cause),
                    _ => cause,
                });
            }
            first.text.push('\n');
        }
        match part {
            Input::File(path) => open_input(cwd, path)
                .and_then(|file| include(&mut first, path, file))
                .map_err(|cause| file_error(path, cause))?,
            Input::Stdin => append(&mut first.text, &mut stdin)?,
            Input::Text(text) => append(&mut first.text, text.as_bytes())?,
        }
    }
    if first.text.trim().is_empty() {
        let cause = invalid("first message cannot be blank");
        for part in parts {
            if let Input::File(path) = part {
                return Err(file_error(path, cause));
            }
        }
        return Err(cause);
    }
    Ok(Some(first))
}

/// A message that comes with files, for a session that is open. Returns what it
/// says, and what a later request to forget one of the files can name.
///
/// # Errors
/// Names the file and why it cannot go along.
pub(crate) fn with_files(
    files: &[std::path::PathBuf],
    text: String,
    names: &Files,
) -> Result<First, String> {
    let mut parts: Vec<_> = files.iter().cloned().map(Input::File).collect();
    if !text.trim().is_empty() {
        parts.push(Input::Text(text));
    }
    let mut first = First::default();
    for (index, part) in parts.iter().enumerate() {
        if index != 0 {
            if first.text.len() == MAX_BYTES {
                return Err(format!("{TOO_LARGE}. Nothing was sent."));
            }
            first.text.push('\n');
        }
        match part {
            Input::File(path) => open_input(Path::new("/"), path)
                .and_then(|file| include(&mut first, path, file))
                .map_err(|cause| {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    let cause = match cause.kind() {
                        io::ErrorKind::InvalidData => "this kind of file cannot be read".to_owned(),
                        _ => cause.to_string(),
                    };
                    format!("{}: {cause}. Nothing was sent.", name.escape_debug())
                })?,
            Input::Text(text) => {
                let added = append(&mut first.text, text.as_bytes());
                added.map_err(|cause| format!("{cause}. Nothing was sent."))?;
            }
            Input::Stdin => {}
        }
    }
    names.expect(&named(&parts));
    Ok(first)
}

/// Only CLI options can replace or extend the default fixed instructions.
/// Use once at creation. Resumes reuse the recorded fixed text and tail.
pub fn instructions(options: &Options, default: &str, folder: &str) -> Instructions {
    let mut text = options
        .instructions
        .as_deref()
        .unwrap_or(default)
        .to_owned();
    for addition in &options.append_instructions {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(addition);
    }
    Instructions {
        fixed: text,
        session: if folder.contains(char::is_control) {
            format!("Working directory: \"{}\"", folder.escape_debug())
        } else {
            format!("Working directory: {folder}")
        },
    }
}

pub use psys_kit::assembly::guide_note;

/// What a later request to forget a file can name.
pub(crate) fn files(parts: &[Input]) -> Files {
    Files::new(&named(parts))
}

fn named(parts: &[Input]) -> Vec<Part<'_>> {
    parts
        .iter()
        .map(|part| match part {
            Input::Text(text) => Part::Typed(text),
            Input::File(path) => Part::File(path),
            Input::Stdin => Part::Unnamed,
        })
        .collect()
}

/// Supply `psys_kit::assembly::assemble` with one guide per note, outermost first.
/// Keep paths in the snapshot. On resume use `guides::change_note` instead.
pub fn opening_notes(initial: &Snapshot) -> Vec<String> {
    initial.iter().map(|(_, text)| text.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first_message(parts: &[Input], cwd: &Path, stdin: impl Read) -> io::Result<Option<String>> {
        super::first_message(parts, cwd, stdin).map(|first| first.map(|first| first.text))
    }

    #[test]
    fn a_full_text_file_leaves_no_room_for_words_and_does_not_panic() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        let names = Files::new(&[]);
        for (size, fits) in [
            (MAX_BYTES - 2, true),
            (MAX_BYTES - 1, false),
            (MAX_BYTES, false),
        ] {
            fs::write(&path, "x".repeat(size)).unwrap();
            let read = with_files(std::slice::from_ref(&path), "?".into(), &names);
            assert_eq!(read.is_ok(), fits, "{size}");
            let alone = with_files(std::slice::from_ref(&path), String::new(), &names);
            assert!(alone.is_ok(), "{size}");
        }
    }

    #[test]
    fn a_document_is_attached_and_leaves_its_line_in_the_text() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("report.pdf"), b"%PDF-1.7\n\xff\x00 end").unwrap();
        fs::write(dir.path().join("notes.md"), "%PDF notes").unwrap();
        let parts = [
            Input::File("report.pdf".into()),
            Input::File("notes.md".into()),
            Input::Text("Compare them.".into()),
        ];
        let first = super::first_message(&parts, dir.path(), io::empty());
        let first = first.unwrap().unwrap();
        assert_eq!(
            first.text,
            "[attached: report.pdf]\n%PDF notes\nCompare them."
        );
        let [file] = &first.files[..] else {
            panic!("{first:?}");
        };
        assert_eq!(file.mime, "application/pdf");
        assert_eq!(&*file.bytes, b"%PDF-1.7\n\xff\x00 end");
    }

    #[test]
    fn a_file_that_is_too_large_or_not_what_its_name_says_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.pdf");
        fs::write(&path, b"%PDF-1.7").unwrap();
        let file = File::options().write(true).open(&path).unwrap();
        file.set_len(media::LIMIT + 1).unwrap();
        let read = |name: &str| first_message(&[Input::File(name.into())], dir.path(), io::empty());
        let error = read("large.pdf").unwrap_err().to_string();
        assert!(error.contains("45 MiB"), "{error}");
        file.set_len(media::LIMIT).unwrap();
        assert!(read("large.pdf").is_ok());
        fs::write(dir.path().join("broken.png"), [0xff, 0, 1]).unwrap();
        let error = read("broken.png").unwrap_err().to_string();
        assert!(error.contains("image"), "{error}");
    }

    #[test]
    fn a_second_file_is_refused_when_the_first_leaves_less_than_its_head() {
        let dir = tempfile::tempdir().unwrap();
        for (name, size) in [("full.pdf", media::LIMIT), ("next.pdf", 4096)] {
            let path = dir.path().join(name);
            fs::write(&path, b"%PDF-1.7").unwrap();
            let file = File::options().write(true).open(path).unwrap();
            file.set_len(size).unwrap();
        }
        let parts = ["full.pdf", "next.pdf"].map(|name| Input::File(name.into()));
        let error = super::first_message(&parts, dir.path(), io::empty()).unwrap_err();
        assert!(error.to_string().contains("exceed 45 MiB"), "{error}");
    }

    #[test]
    fn preserves_order_and_whitespace_across_sources() {
        let parts = [
            Input::File("cli.rs".into()),
            Input::Text("  compare ☃\n".into()),
            Input::Stdin,
            Input::File("cli.rs".into()),
        ];
        let file = include_str!("cli.rs");
        let result = first_message(&parts, Path::new("src"), &b"\tlast\r\n"[..]).unwrap();
        assert_eq!(
            result,
            Some(format!("{file}\n  compare ☃\n\n\tlast\r\n\n{file}"))
        );
    }

    #[test]
    fn absolute_files_ignore_the_supplied_working_directory() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/cli.rs");
        let parts = [Input::File(path)];
        let message = first_message(&parts, Path::new("unused"), io::empty()).unwrap();
        assert_eq!(message.as_deref(), Some(include_str!("cli.rs")));
    }

    #[test]
    fn missing_file_reports_the_escaped_argument_and_system_error() {
        let path = Path::new("missing\n\x1b[31m\u{202e}.txt");
        let cwd = Path::new("src");
        let cause = fs::symlink_metadata(cwd.join(path)).unwrap_err();
        let parts = [Input::File(path.into())];
        let error = first_message(&parts, cwd, io::empty()).unwrap_err();
        assert_eq!(error.kind(), cause.kind());
        let report = error.to_string();
        assert!(report.contains("missing\\n"));
        assert!(report.contains(&cause.to_string()));
        assert!(!report.contains(char::is_control));
        assert!(!report.contains('\u{202e}'));
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_file_is_read_and_a_linked_folder_is_not() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("notes.md"), "linked text").unwrap();
        std::os::unix::fs::symlink("notes.md", dir.path().join("link.md")).unwrap();
        std::os::unix::fs::symlink(".", dir.path().join("folder")).unwrap();
        let read = |name: &str| first_message(&[Input::File(name.into())], dir.path(), io::empty());
        assert_eq!(read("link.md").unwrap().as_deref(), Some("linked text"));
        assert!(read("folder").unwrap_err().to_string().contains("regular"));
    }

    #[test]
    fn file_errors_identify_invalid_utf8_blank_content_and_excess_bytes() {
        let path = std::env::temp_dir().join(format!("psyche-core-input-{}", std::process::id()));
        File::create_new(&path).unwrap();
        let file = Input::File(path.clone());
        let read_error = |parts: &[Input]| {
            let error = first_message(parts, Path::new("."), io::empty()).unwrap_err();
            assert!(error.to_string().contains(&format!("{path:?}")));
            error
        };
        fs::write(&path, [0xff]).unwrap();
        let error = read_error(std::slice::from_ref(&file));
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("UTF-8"));

        fs::write(&path, " \n").unwrap();
        let error = read_error(std::slice::from_ref(&file));
        assert!(error.to_string().contains("cannot be blank"));

        fs::write(&path, "é").unwrap();
        for length in [MAX_BYTES - 1, MAX_BYTES] {
            let parts = [Input::Text("x".repeat(length)), Input::File(path.clone())];
            assert!(read_error(&parts).to_string().contains(TOO_LARGE));
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn absent_input_leaves_stdin_available_and_blank_input_fails() {
        let cwd = Path::new(".");
        let mut stdin = " \t\u{2003}\n".as_bytes();
        assert_eq!(first_message(&[], cwd, &mut stdin).unwrap(), None);
        assert!(!stdin.is_empty());
        assert!(first_message(&[Input::Stdin], cwd, stdin).is_err());
        assert!(first_message(&[Input::Stdin], cwd, io::empty()).is_err());
    }

    #[test]
    fn rejects_invalid_utf8_and_nonregular_files() {
        let cwd = Path::new(".");
        let error = first_message(&[Input::Stdin], cwd, &[0xff][..]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        let directory = [Input::File("src".into())];
        let error = first_message(&directory, cwd, io::empty()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("src"));
        assert!(error.to_string().contains("regular file"));
    }

    #[test]
    fn counts_bytes_and_separator_and_stops_after_one_excess_byte() {
        let cwd = Path::new(".");
        let parts = [Input::Text("é".into()), Input::Stdin];
        let remaining = MAX_BYTES - 3;
        let exact = io::repeat(b'x').take(remaining as u64);
        let message = first_message(&parts, cwd, exact).unwrap().unwrap();
        assert_eq!(message.len(), MAX_BYTES);

        let mut excess = io::repeat(b'x').take(MAX_BYTES as u64);
        let error = first_message(&parts, cwd, &mut excess).unwrap_err();
        assert_eq!(error.to_string(), TOO_LARGE);
        assert_eq!(excess.limit(), 2);
        let full = [Input::Text(message), Input::Stdin];
        assert!(first_message(&full, cwd, io::empty()).is_err());
    }

    #[test]
    fn fixed_instructions_keep_only_the_override_and_ordered_cli_additions() {
        let initial = instructions(&Options::default(), "default", "project");
        assert_eq!(initial.fixed, "default");
        assert_eq!(initial.session, "Working directory: project");
        let options = Options {
            instructions: Some("base".into()),
            append_instructions: vec!["first".into(), " second ".into()],
            ..Options::default()
        };
        let front = instructions(&options, "default", "project");
        assert_eq!(front.fixed, "base\nfirst\n second ");
        assert_eq!(front.session, initial.session);
    }

    #[test]
    fn guides_become_separate_opening_notes_in_snapshot_order() {
        let guides = vec![
            ("AGENTS.md".into(), "outer\n".into()),
            ("child/AGENTS.md".into(), "inner".into()),
        ];
        assert_eq!(opening_notes(&guides), ["outer\n", "inner"]);
    }

    #[test]
    fn changed_guides_leave_opening_text_intact_and_add_only_a_public_suffix() {
        let recorded = vec![("AGENTS.md".into(), "original\r\n".into())];
        let current = vec![("AGENTS.md".into(), "updated\n".into())];
        let opening = opening_notes(&recorded);
        let changes = crate::guides::change_note(&recorded, &current).map(guide_note);
        let suffix = changes.unwrap();
        assert_eq!(suffix.seen, psys_types::Seen::Everyone);
        assert!(suffix.from.is_empty());
        assert!(suffix.text.ends_with("updated\n"));
        assert_eq!(opening[0], "original\r\n");
        assert_eq!(crate::guides::change_note(&current, &current), None);
    }

    #[test]
    fn guide_conversion_preserves_empty_files_and_the_full_snapshot_budget() {
        let guides = vec![
            ("AGENTS.md".into(), String::new()),
            ("child/AGENTS.md".into(), "é".repeat(128 * 1024)),
        ];
        let notes = opening_notes(&guides);
        assert_eq!(notes.len(), 2);
        assert!(notes[0].is_empty());
        assert_eq!(notes[1], guides[1].1);
    }
}
