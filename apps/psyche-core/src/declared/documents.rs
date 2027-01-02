// SPDX-License-Identifier: AGPL-3.0-only
//! The documents that a declared space reads: text files in the folder of the conversation that
//! people write for people. Code, data and hidden files are left alone.
use super::folder;
use psys_kit::{exclusions::Exclusions, project};
use psys_model::Clock as _;
use psys_outlets::{At, BoxFuture, run::WorkerError};
use psys_world::space::board::{Materials, Original, Versions};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

const KINDS: [&str; 10] = [
    "md", "markdown", "txt", "rst", "adoc", "org", "tex", "csv", "tsv", "html",
];
const MARKDOWN: [&str; 2] = ["md", "markdown"];
/// The longest beginning of a document that is read.
const BYTES: u64 = 64 * 1024;
/// More documents than these are not followed, the first ones by name are.
const MOST: usize = 1_000;
/// Somebody may still be writing a file that changed since the start.
const SETTLED_MS: u128 = 3_000;

/// Size and time of a file with the version of its text. None for no readable text.
type Known = BTreeMap<String, ((u64, u128), Option<String>)>;

pub(crate) struct Documents {
    at: Arc<Place>,
    known: Arc<Mutex<Known>>,
}

struct Place {
    root: PathBuf,
    /// A file from before this lay there already, however new it is.
    since: u128,
    /// Whether the documents that lay there were read.
    looked: AtomicBool,
    told: AtomicBool,
    exclusions: Exclusions,
    name: String,
}

fn digest(parts: &[&str]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update(part.as_bytes());
        digest.update([0]);
    }
    base16ct::lower::encode_string(&digest.finalize())[..32].into()
}

/// What a document says without how it is laid out, so that only other words make another
/// version: no indents, line breaks, list marks, headings, emphasis or widths of table columns.
/// The cells of a table stay apart, since a value in another column says something else.
/// Only Markdown has emphasis, and only there are `-`, `+` and `>` marks of a list or a quote.
/// In plain text and data they are what the person wrote: `+ 5` is not `- 5`.
fn words(kind: &str, text: &str) -> String {
    let text = text.trim_start_matches('\u{feff}');
    // Every sign of a table may be part of a value. Only the line ends are layout.
    if ["csv", "tsv"].contains(&kind) {
        let rows: Vec<_> = text.trim_end_matches(['\r', '\n']).lines().collect();
        return rows.join("\n");
    }
    let markdown = MARKDOWN.contains(&kind);
    // These mark a list wherever they stand.
    const BULLETS: [char; 4] = ['\u{2022}', '\u{2023}', '\u{25e6}', '\u{b7}'];
    let marks = |c| BULLETS.contains(&c) || markdown && "-*+#>".contains(c);
    let ruler = |line: &str| {
        let marks = if markdown { "-=:|+*_ \t" } else { "-=:|+ \t" };
        line.chars().all(|c| marks.contains(c))
    };
    let mut words = Vec::<String>::new();
    for line in text.lines() {
        let mut line = line.trim();
        if ruler(line) && !line.contains("||") && line.contains(['-', '=', '*', '_']) {
            continue;
        }
        // A mark counts only with a space behind it. `-5` is a number.
        while let Some((mark, rest)) = line.split_once(char::is_whitespace) {
            let number = mark.strip_suffix(['.', ')']).unwrap_or_default();
            // In `3. 15. Meeting` the numbers are a date, so a number never counts before another.
            let counts = (1..=3).contains(&number.len())
                && number.bytes().all(|b| b.is_ascii_digit())
                && !rest.trim_start().starts_with(|c: char| c.is_ascii_digit());
            if !counts && !mark.chars().all(marks) {
                break;
            }
            line = rest.trim_start();
        }
        let table = line.starts_with('|') || line.contains(" | ") || line.contains('\t');
        // A row stays apart from the next, and from the text around the table.
        let row = || table.then(|| "||".to_owned());
        words.extend(row());
        let inner = line.strip_prefix('|').unwrap_or(line);
        let inner = inner.strip_suffix('|').unwrap_or(inner);
        for (at, cell) in inner.split(|c| table && "|\t".contains(c)).enumerate() {
            if at > 0 {
                words.push("|".into());
            }
            words.extend(cell.split_whitespace().map(str::to_owned));
        }
        words.extend(row());
    }
    let words = spaced(&words.join(" "));
    if markdown { unmarked(&words) } else { words }
}

/// The text without spaces behind commas, except before a number: `1, 200` is not `1,200`.
fn spaced(text: &str) -> String {
    let mut parts = text.split(", ");
    let mut whole = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let number = part.starts_with(|c: char| c.is_ascii_digit());
        whole.push_str(if number { ", " } else { "," });
        whole.push_str(part);
    }
    whole
}

/// The text without the marks of emphasis and code around words. A mark counts only as one of a
/// pair, so the signs of `2*3*4`, `snake_case` and a lone `*` stay.
fn unmarked(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut runs = Vec::<(usize, usize)>::new();
    for (at, c) in chars.iter().enumerate() {
        match runs.last_mut() {
            Some((from, to)) if *to == at && chars[*from] == *c => *to += 1,
            _ if "*_`".contains(*c) => runs.push((at, at + 1)),
            _ => {}
        }
    }
    let before = |at: usize| at.checked_sub(1).map(|at| chars[at]);
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let space = |c: Option<char>| c.is_none_or(char::is_whitespace);
    let opens = |&(from, to): &(usize, usize)| {
        let (mark, was) = (chars[from], before(from));
        let apart = match mark {
            '_' => !word(was),
            _ => !was.is_some_and(|c| c.is_ascii_alphanumeric()),
        };
        apart && was != Some('\\') && (mark == '`' || !space(chars.get(to).copied()))
    };
    let closes = |&(from, to): &(usize, usize)| {
        let (mark, was) = (chars[from], before(from));
        mark == '`'
            || !space(was) && was != Some('\\') && (mark != '_' || !word(chars.get(to).copied()))
    };
    // From the end, so that every mark knows the next one that may close it.
    let mut next = BTreeMap::<(char, usize), usize>::new();
    let mut closing = vec![None; runs.len()];
    for (at, run) in runs.iter().enumerate().rev() {
        let kind = (chars[run.0], run.1 - run.0);
        closing[at] = next.get(&kind).copied();
        if closes(run) {
            next.insert(kind, at);
        }
    }
    let mut gone = vec![false; chars.len()];
    for (at, run) in runs.iter().enumerate() {
        if let Some(end) = closing[at].filter(|_| !gone[run.0] && opens(run)) {
            for (from, to) in [*run, runs[end]] {
                gone[from..to].fill(true);
            }
        }
    }
    let left = chars.iter().zip(gone).filter(|(_, gone)| !gone);
    left.map(|(c, _)| c).collect()
}

fn kind(name: &str) -> String {
    let kind = Path::new(name).extension().unwrap_or_default();
    kind.to_string_lossy().to_lowercase()
}

/// The project that a place on a board belongs to, which is where its memories may be used.
pub(crate) fn project_of(place: &str) -> &str {
    place.split('/').next().unwrap_or(place)
}

/// Whether bytes that CP949 can read are Korean. `Ärger` or `20°C` of a western program look
/// like one of its rare syllables, and real text is mostly made of the common ones.
fn korean(bytes: &[u8]) -> bool {
    let (mut common, mut other, mut at) = (0, 0, 0);
    while let Some(lead) = bytes.get(at) {
        if lead.is_ascii() {
            at += 1;
            continue;
        }
        match (lead, bytes.get(at + 1)) {
            (0xb0..=0xc8, Some(0xa1..)) => common += 1,
            // Signs such as `·` and `※` say nothing.
            (0xa1..=0xaf, Some(0xa1..)) | (_, None) => {}
            _ => other += 1,
        }
        at += 2;
    }
    common > other
}

/// Text in the encodings that Korean and older Windows programs save: UTF-16 with its mark, and
/// CP949, which holds EUC-KR. None for anything else.
fn decoded(bytes: &[u8]) -> Option<String> {
    let (encoding, bytes) = match encoding_rs::Encoding::for_bom(bytes) {
        Some((encoding, mark)) => (encoding, &bytes[mark..]),
        None if korean(bytes) => (encoding_rs::EUC_KR, bytes),
        None => return None,
    };
    let read = |bytes| encoding.decode_without_bom_handling_and_without_replacement(bytes);
    // The limit may have cut the last character.
    let cut = match bytes.len() as u64 + 2 >= BYTES {
        true => bytes.split_last().and_then(|(_, rest)| read(rest)),
        false => None,
    };
    let text = read(bytes).or(cut)?;
    (!text.contains('\0')).then(|| text.into_owned())
}

impl Place {
    fn id(&self, name: &str) -> String {
        digest(&[&self.name, name])
    }

    fn version(name: &str, text: &str) -> String {
        digest(&[&words(&kind(name), text)])
    }

    /// The text as it may be kept, without what the person excluded. None for what nobody can
    /// read as text. An error says nothing about the document, such as while it is locked.
    fn text(&self, name: &str) -> io::Result<Option<String>> {
        let file = std::fs::File::open(self.root.join(name))?;
        let mut bytes = vec![];
        file.take(BYTES).read_to_end(&mut bytes)?;
        let text = match std::str::from_utf8(&bytes) {
            Ok(text) => text.into(),
            // The limit may have cut the last character.
            Err(e) if bytes.len() as u64 == BYTES && e.valid_up_to() + 4 > bytes.len() => {
                String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned()
            }
            Err(_) => match decoded(&bytes) {
                Some(text) => text,
                None => {
                    self.unknown(name, &bytes);
                    return Ok(None);
                }
            },
        };
        let text = self.exclusions.receipt(text);
        Ok(text.filter(|text| !text.trim().is_empty()))
    }

    /// Say once that a document which changed here is text that nobody can read.
    fn unknown(&self, name: &str, bytes: &[u8]) {
        if self.looked.load(Ordering::Relaxed)
            && !bytes.contains(&0)
            && !self.told.swap(true, Ordering::Relaxed)
        {
            crate::report()(&format!(
                "{name} changed, but its text encoding is unknown, so only its name is followed. Save it as UTF-8 to have it read."
            ));
        }
    }

    /// Names, sizes and times of the documents that may be named.
    fn list(&self, now: At) -> Option<folder::Files> {
        let may = |name: &str| self.exclusions.receipt(name.into()).as_deref() == Some(name);
        let settled =
            |time: u128| time <= self.since || u128::from(now.0).saturating_sub(time) >= SETTLED_MS;
        let files = folder::list(&self.root).ok()?.files.into_iter();
        let files = files.filter(|(name, _)| KINDS.contains(&&*kind(name)) && may(name));
        let files = files.take(MOST);
        Some(files.filter(|(_, (_, time))| settled(*time)).collect())
    }
}

impl Documents {
    pub fn new(root: &Path, exclusions: Exclusions) -> Self {
        // Two worktrees of one project hold different versions of the same file at once.
        let folder = root.to_string_lossy();
        let name = format!("{}/{}", project::id(&folder), digest(&[&folder]));
        Self {
            at: Arc::new(Place {
                root: root.into(),
                since: crate::live::Wall.now().0.into(),
                looked: AtomicBool::new(false),
                told: AtomicBool::new(false),
                exclusions,
                name,
            }),
            known: Arc::default(),
        }
    }

    async fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Place, &mut Known) -> Option<T> + Send + 'static,
    ) -> Result<Option<T>, WorkerError> {
        let (at, known) = (self.at.clone(), self.known.clone());
        let read = tokio::task::spawn_blocking(move || {
            read(
                &at,
                &mut known.lock().unwrap_or_else(PoisonError::into_inner),
            )
        });
        read.await
            .map_err(|_| WorkerError("cannot read the documents".into()))
    }
}

impl Materials for Documents {
    fn place(&self) -> String {
        // Versions were once those of the whole text, later lost the signs of plain text and
        // then the dates that begin a line.
        // Under a name of its own the folder begins anew with these, and nothing looks changed.
        format!("{}/dates", self.at.name)
    }

    fn versions(&self, now: At) -> BoxFuture<'_, Result<Option<Versions>, WorkerError>> {
        Box::pin(self.read(move |at, known| {
            let files = at.list(now)?;
            let mut versions = Versions::new();
            let mut next = Known::new();
            for (name, is) in files {
                let old = known.remove(&name).filter(|(was, _)| *was == is);
                let version = match old {
                    Some((_, version)) => version,
                    None => match at.text(&name) {
                        Ok(text) => text.map(|text| Place::version(&name, &text)),
                        // It may be readable again without another size or time, so look anew
                        // the next time.
                        Err(_) => continue,
                    },
                };
                if let Some(version) = &version {
                    versions.insert(at.id(&name), version.clone());
                }
                next.insert(name, (is, version));
            }
            *known = next;
            at.looked.store(true, Ordering::Relaxed);
            Some(versions)
        }))
    }

    fn open<'a>(
        &'a self,
        id: &'a str,
        version: &'a str,
    ) -> BoxFuture<'a, Result<Option<Original>, WorkerError>> {
        let (id, version) = (id.to_owned(), version.to_owned());
        Box::pin(self.read(move |at, known| {
            let (name, ((_, time), _)) = known.iter().find(|(name, _)| at.id(name) == id)?;
            let text = at
                .text(name)
                .ok()
                .flatten()
                .filter(|text| Place::version(name, text) == version)?;
            let title = Path::new(name).file_stem()?.to_string_lossy().into_owned();
            Some(Original {
                address: name.clone(),
                title,
                text,
                at: At(u64::try_from(*time).unwrap_or(u64::MAX)),
            })
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn documents_are_read_as_they_settle_and_everything_else_is_left_alone() {
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let owner = crate::index::owner();
        let exclusions = Exclusions::open_with_log(home.path(), &owner, None).unwrap();
        let write = |name: &str, text: &[u8]| {
            let path = root.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("notes/plan.md", b"The launch is in May.");
        for (name, text) in [
            ("src/main.rs", "fn main() {}"),
            (".env.md", "KEY=1"),
            ("node_modules/a/README.md", "x"),
            ("empty.md", " "),
        ] {
            write(name, text.as_bytes());
        }
        write("picture.txt", &[0xff, 0x00, 0x00]);
        let documents = Documents::new(root.path(), exclusions.clone());
        let soon = crate::live::Wall.now();
        let later = At(soon.0 + 60_000);
        // What was saved right before the start lay there already.
        let first = documents.versions(soon).await.unwrap().unwrap();
        assert_eq!(first.len(), 1);
        // Somebody may still be writing what came later.
        let path = root.path().join("notes/new.md");
        write("notes/new.md", b"Not done");
        let time = std::time::SystemTime::now() + std::time::Duration::from_secs(1);
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(time).unwrap();
        assert_eq!(documents.versions(soon).await.unwrap().unwrap(), first);
        assert_eq!(documents.versions(later).await.unwrap().unwrap().len(), 2);
        std::fs::remove_file(path).unwrap();
        let first = documents.versions(later).await.unwrap().unwrap();
        let [(id, version)] = &first.iter().collect::<Vec<_>>()[..] else {
            panic!("{first:?}")
        };
        let plan = documents.open(id, version).await.unwrap().unwrap();
        assert_eq!(plan.address, "notes/plan.md");
        assert_eq!(
            (&*plan.title, &*plan.text),
            ("plan", "The launch is in May.")
        );
        assert!(!id.contains('/') && !version.contains('/'));
        // The same words saved again are the same version, and others are another.
        write("notes/plan.md", b"The launch is in May.");
        assert_eq!(documents.versions(later).await.unwrap().unwrap(), first);
        write("notes/plan.md", b"The launch is in June.");
        let second = documents.versions(later).await.unwrap().unwrap();
        assert_ne!(second[*id], first[*id]);
        assert_eq!(documents.open(id, version).await.unwrap(), None);
        // The same folder is the same place, and its project is known.
        let again = Documents::new(root.path(), exclusions);
        assert_eq!(again.place(), documents.place());
        let project = project::id(&root.path().to_string_lossy());
        assert_eq!(project_of(&again.place()), project);
        // The longest part that is read ends with a whole character.
        write("long.md", "\u{ac00}".repeat(40_000).as_bytes());
        let all = documents.versions(later).await.unwrap().unwrap();
        assert_eq!(all.len(), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_document_that_could_not_be_read_once_is_read_as_soon_as_it_can_be() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let owner = crate::index::owner();
        let exclusions = Exclusions::open_with_log(home.path(), &owner, None).unwrap();
        let path = root.path().join("plan.md");
        std::fs::write(&path, "The launch is in May.").unwrap();
        let may = |mode| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&path, mode).unwrap();
        };
        let documents = Documents::new(root.path(), exclusions);
        let later = At(crate::live::Wall.now().0 + 60_000);
        may(0o000);
        if std::fs::File::open(&path).is_ok() {
            // Nothing is locked for the superuser.
            return;
        }
        let locked = documents.versions(later).await.unwrap().unwrap();
        assert!(locked.is_empty());
        // Neither its size nor its time tells that it can be read now.
        may(0o600);
        let read = documents.versions(later).await.unwrap().unwrap();
        assert_eq!(read.len(), 1);
        // What was read stays known while it is locked, and opens again after that.
        may(0o000);
        assert_eq!(documents.versions(later).await.unwrap().unwrap(), read);
        let (id, version) = read.iter().next().unwrap();
        assert_eq!(documents.open(id, version).await.unwrap(), None);
        may(0o600);
        assert!(documents.open(id, version).await.unwrap().is_some());
    }

    #[test]
    fn another_layout_is_no_other_version_and_other_words_are() {
        let plain = "# Ferry\n\n- Leaves on Monday\n- Costs 5 euro, dogs half\n\n| Day | Berth |\n|---|---|\n| Mon | 4 |\n| Tue | |\n";
        for other in [
            "# Ferry\r\n\r\n- Leaves on Monday\r\n- Costs 5 euro, dogs half\r\n\r\n| Day | Berth |\r\n|---|---|\r\n| Mon | 4 |\r\n| Tue | |",
            "Ferry\n=====\n\n* Leaves on\n  Monday  \n* Costs 5 euro,dogs half\n\n\n|  Day  | Berth |\n|:-----:|------:|\n|  Mon  |     4 |\n|  Tue  |       |\n",
            "## Ferry\n1. Leaves on **Monday**\n2. Costs `5` euro, _dogs_ half\n***\nDay | Berth\n--- | ---\n| Mon | 4 |\n| Tue | |\n",
        ] {
            assert_eq!(words("md", other), words("md", plain), "{other}");
        }
        for (one, other) in [
            ("Leaves on Monday", "Leaves on Tuesday"),
            ("- 5 degrees", "- -5 degrees"),
            ("- [ ] Book it", "- [x] Book it"),
            ("| a | | 3 |", "| a | 3 | |"),
            ("a\t\t3", "a\t3\t"),
            ("| 1 | 23 |", "| 12 | 3 |"),
            ("| A | 1 B |\n| C | 2 |", "| A | 1 |\n| B C | 2 |"),
            ("| A | 1 B |", "| A | 1 |\nB"),
            ("Keep it", "~~Keep it~~"),
            ("a,1\nb,2", "a,2\nb,1"),
        ] {
            for kind in ["md", "txt"] {
                assert_ne!(words(kind, one), words(kind, other), "{one}");
            }
        }
        for (kind, one, other, same) in [
            ("md", "Dose: 2*3 mg", "Dose: 23 mg", false),
            ("md", "2*3*4", "234", false),
            ("md", "2 * 3", "2 3", false),
            ("md", "a_b_c", "abc", false),
            ("md", "5 \\*a\\*", "5 a", false),
            ("md", "**월요일**에 (*곧*) `x*y`", "월요일에 (곧) x*y", true),
            ("md", "**Very _big_\ndog**, ok", "Very big dog, ok", true),
            ("txt", "+ 5\u{c810}", "- 5\u{c810}", false),
            ("txt", "> 50 \u{b0}C", "50 \u{b0}C", false),
            ("txt", "> 50 \u{b0}C", "- 50 \u{b0}C", false),
            ("org", "- 5", "5", false),
            ("txt", "\u{2022} Milk", "Milk", true),
            ("md", "+ Milk", "- Milk", true),
            (
                "md",
                "3. 15. \u{d68c}\u{c758}",
                "3. 22. \u{d68c}\u{c758}",
                false,
            ),
            ("md", "- 3. 15. Ferry", "- 4. 15. Ferry", false),
            ("txt", "3. 15. Ferry", "3. 22. Ferry", false),
            ("txt", "3. 15 Ferry", "4. 15 Ferry", false),
            ("md", "3. Ferry", "4. Ferry", true),
            ("md", "2. 2027 was good", "3. 2027 was good", false),
            ("txt", "Stars: **", "Stars: ***", false),
            ("txt", "Hotel\n***", "Hotel\n****", false),
            ("txt", "*a*", "a", false),
            ("csv", "rate,2*3", "rate,23", false),
            ("csv", "a,1\nb,2", "a,1,b,2", false),
            ("csv", "a,1\r\nb,2\r\n", "a,1\nb,2", true),
            ("csv", "a,\"York, NY\"", "a,\"York,NY\"", false),
            ("md", "1, 200", "1,200", false),
            ("csv", "- ,1", ",1", false),
            ("tsv", "a\t\t3", "a\t3\t", false),
        ] {
            assert_eq!(words(kind, one) == words(kind, other), same, "{one}");
        }
    }

    #[test]
    fn korean_text_from_older_programs_is_read_and_other_bytes_are_not() {
        let words = "이름,금액\n홍길동,3000\n똠방각하,10\n";
        let (cp949, _, unmapped) = encoding_rs::EUC_KR.encode(words);
        assert!(!unmapped && std::str::from_utf8(&cp949).is_err());
        assert_eq!(decoded(&cp949).as_deref(), Some(words));
        let utf16: Vec<u8> = "\u{feff}이름"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(decoded(&utf16).as_deref(), Some("이름"));
        // A long table is cut in the middle of a character.
        let long = "가".repeat(BYTES as usize);
        let (long, ..) = encoding_rs::EUC_KR.encode(&long);
        let cut = [b"a", &long[..BYTES as usize - 1]].concat();
        let read = decoded(&cut).unwrap();
        assert_eq!(read.chars().count(), 1 + (BYTES as usize - 2) / 2);
        for other in [
            &b"caf\xe9 noir"[..],
            b"\xc4rger",
            b"20\xb0C",
            b"cr\xe9\xe9e",
            b"\xff\x00\x00",
            b"\x80\x81 \xfe",
        ] {
            assert_eq!(decoded(other), None, "{other:?}");
        }
    }
}
